// A talk with a live model: one model that hears and speaks by itself, on a
// server of its own (OPENVOICE_LIVE_URL). The first is AmphionLive-1.0, whose
// `/ws/amphionlive` protocol this speaks.
//
// It is a session of its own, not a second `Engine`: the pipeline is asked
// three questions per turn, and converse.rs decides the turns. This model
// gets the microphone without a pause and decides them itself, so these
// rules of converse.rs step aside: when a turn ends (THINK, HOLD, words that
// sound unfinished), whether sounds over the voice are an interruption (the
// pause, the words, the voice's own echo), and joining what came after an
// answer that was too early. What stays is what the client is told, and how
// much of the voice it has played.
//
// The voice detector still runs, but only to show when the user speaks and
// to cut out what was said, which the speech model writes down: this model
// does not say what it heard. It starts once the answer has begun, so as not
// to hold the answer up.
//
// shortcut: no tools, no notes and no `history`: the model only talks, so no
// action can run unasked. Its "delegate" call would be the way to the Agent.
use super::{
    super::{
        BAD, IDLE, INTERNAL, MAX_FRAME, Options, Result, control, event, frame,
        segment::{END_PROB, ONSET, START_PROB},
        send,
        silero::Silero,
    },
    CHUNK, CHUNK_MS, KEEP_AUDIO, PRE_ROLL, RATE,
    engine::Engine,
    ms,
};
use crate::{
    polish::chinese,
    talk::{JOIN_MS, THINK_MS, split_clause},
    worker::Worker,
};
use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{collections::VecDeque, sync::Arc, time::Duration};
use tokio::{
    net::TcpStream,
    task::JoinSet,
    time::{Instant, sleep, timeout, timeout_at},
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite};

type Model = WebSocketStream<MaybeTlsStream<TcpStream>>;
/// The model's server is running another talk.
const TAKEN: &str = "rate_limited";
/// The model reads its instructions before it is ready.
const READY: Duration = Duration::from_secs(30);
/// It reads the microphone all the time: one that does not take a message
/// for this long hangs.
const TAKES: Duration = Duration::from_secs(2);
/// Milliseconds of quiet after which a turn gets no answer any more. The
/// model's own server makes it answer after 1.6 s.
const NO_ANSWER: usize = 5000;
/// The longest answer, in bytes: about an hour of speech. More is a model
/// that does not end.
const MAX_ANSWER: usize = 1 << 16;

/// A new conversation with the model, and how many of its samples make one
/// of the client's.
async fn open(url: &str, language: &str) -> Result<(Model, usize)> {
    let opening = async {
        let (mut model, _) = connect_async(url).await.map_err(|_| INTERNAL)?;
        let start = json!({"type":"session.start","mode":"qa","prompt_language":language,
                           "playback_feedback":true});
        tell(&mut model, start).await?;
        loop {
            let ready = match model.next().await {
                Some(Ok(tungstenite::Message::Text(text))) => parse(&text)?,
                Some(Ok(_)) => continue,
                _ => return Err(INTERNAL),
            };
            if ready["type"] == "session.ready" {
                let rate = ready["output_sample_rate"].as_u64().unwrap_or(0) as usize;
                let step = rate / RATE as usize;
                return if step > 0 && rate.is_multiple_of(RATE as usize) {
                    Ok((model, step))
                } else {
                    Err(INTERNAL)
                };
            }
        }
    };
    timeout(READY, opening).await.map_err(|_| INTERNAL)?
}

/// A message of the model's; its errors end the session.
fn parse(text: &str) -> Result<Value> {
    let message: Value = serde_json::from_str(text).map_err(|_| INTERNAL)?;
    if message["type"] != "error" {
        return Ok(message);
    }
    let taken = message["message"]
        .as_str()
        .is_some_and(|m| m.contains("another session"));
    Err(if taken { TAKEN } else { INTERNAL })
}

async fn tell(model: &mut Model, message: Value) -> Result<()> {
    pass(model, tungstenite::Message::text(message.to_string())).await
}

async fn pass(model: &mut Model, message: tungstenite::Message) -> Result<()> {
    timeout(TAKES, model.send(message))
        .await
        .map_err(|_| INTERNAL)?
        .map_err(|_| INTERNAL)
}

/// A new conversation in place of the last, within `READY` in all. The
/// client is heard meanwhile: what it sends waits in `waiting`, and its
/// `stop` ends this (`None`).
async fn reopen(
    ws: &mut WebSocket,
    url: &str,
    language: &str,
    waiting: &mut VecDeque<Message>,
) -> Result<Option<(Model, usize)>> {
    let opening = timeout(READY, async {
        let mut tries = 0;
        loop {
            match open(url, language).await {
                // The server has not yet let go of the last one.
                Err(TAKEN) if tries < 20 => tries += 1,
                opened => return opened,
            }
            sleep(Duration::from_millis(100)).await;
        }
    });
    tokio::pin!(opening);
    let mut room = 2 * READY.as_secs() as usize * 2 * 16000;
    loop {
        let received = tokio::select! {
            opened = &mut opening => return opened.map_err(|_| INTERNAL)?.map(Some),
            received = ws.recv() => received,
        };
        let Some(frame) = frame(received)? else {
            continue;
        };
        let size = match &frame {
            Message::Binary(bytes) => bytes.len(),
            _ if control(frame.clone())?["type"] == "stop" => return Ok(None),
            _ => 0,
        };
        // Twice what a microphone gives in that time, small messages
        // counted as more than they hold.
        room = room.checked_sub(size + 64).ok_or(BAD)?;
        waiting.push_back(frame);
    }
}

/// What the client is told of the conversation, worked out from the
/// microphone and from what the model says and does.
#[derive(Default)]
struct Turns {
    /// The session's `request_id`.
    id: String,
    out: Vec<Message>,
    /// The last chunks of the microphone, and how many were seen.
    recent: VecDeque<Vec<u8>>,
    n: usize,
    loud: usize,
    quiet: usize,
    talking: bool,
    /// The number the client sees, and whether it still waits for an answer.
    turn: usize,
    open: bool,
    /// What the user says, and its first chunk. `over`: it began over the
    /// voice, so it is a turn only if the model takes it as one.
    said: Vec<u8>,
    start: usize,
    over: bool,
    /// The chunk at which the user last went quiet.
    ended: usize,
    /// What was said, being written down for this turn, and whether the
    /// model has not answered it.
    reading: JoinSet<std::result::Result<String, &'static str>>,
    unanswered: bool,
    /// What was heard of this turn, once the speech model has read it: empty
    /// without words, and then the turn has no `final`.
    raw: Option<String>,
    /// The answer so far, the part no `say` has named yet, whether its voice
    /// has begun, and whether it was all spoken.
    answer: String,
    unsaid: String,
    voiced: bool,
    finished: bool,
    /// Samples of voice over the whole session: sent, and played.
    sent: u64,
    played: u64,
    /// The model's name for the voice that has all been sent: it is told
    /// when that was played. Until then it can be interrupted.
    ending: Option<String>,
}

impl Turns {
    fn event(&mut self, event: Value) {
        self.out.push(Message::Text(event.to_string().into()));
    }

    fn audible(&self) -> bool {
        ms(self.sent - self.played) > 30.0
    }

    fn feed(&mut self, chunk: Vec<u8>, probability: f32) {
        self.n += 1;
        self.loud = if probability >= START_PROB {
            self.loud + 1
        } else {
            0
        };
        self.quiet = if probability < END_PROB {
            self.quiet + 1
        } else {
            0
        };
        if self.talking || self.open || self.over {
            self.said.extend_from_slice(&chunk);
            let extra = self.said.len().saturating_sub(KEEP_AUDIO * CHUNK);
            self.said.drain(..extra);
        }
        self.recent.push_back(chunk);
        if self.recent.len() > PRE_ROLL {
            self.recent.pop_front();
        }
        if !self.talking && self.loud >= ONSET {
            self.talking = true;
            if self.audible() {
                // "Sorry," ... "wait": one thing said over the voice.
                let pause = (self.n - self.ended) * CHUNK_MS;
                if !self.over || pause > JOIN_MS as usize {
                    self.cut_in();
                }
                self.over = true;
            } else {
                self.over = false;
                if !self.open {
                    self.cut_in();
                    self.take();
                }
                self.speech_start();
            }
        } else if self.talking && self.quiet * CHUNK_MS >= THINK_MS as usize {
            self.talking = false;
            self.ended = self.n;
            if !self.over {
                self.speech_end();
            }
        }
    }

    /// What the user says begins here.
    fn cut_in(&mut self) {
        self.start = self.n - self.recent.len();
        self.said = self.recent.iter().flatten().copied().collect();
    }

    /// It is a turn, and waits for an answer.
    fn take(&mut self) {
        if !self.reading.is_empty() {
            // The words of the last one come too late, and are not this
            // one's.
            self.reading = JoinSet::new();
            self.event(json!({"type":"speech_dropped","utterance":self.turn}));
        }
        self.turn += 1;
        self.over = false;
        self.open = true;
    }

    fn speech_start(&mut self) {
        let start_ms = self.start * CHUNK_MS;
        self.event(json!({"type":"speech_start","utterance":self.turn,"start_ms":start_ms}));
    }

    fn speech_end(&mut self) {
        let (start_ms, end_ms) = (self.start * CHUNK_MS, self.n * CHUNK_MS);
        self.event(json!({"type":"speech_end","utterance":self.turn,
                          "start_ms":start_ms,"end_ms":end_ms}));
    }

    /// The model stops for the user.
    fn interrupted(&mut self) {
        self.say(true); // the user heard the voice begin on it
        self.flush();
        if !self.open {
            if !self.over {
                self.cut_in();
            }
            self.take();
            self.event(json!({"type":"interrupted","utterance":self.turn,"joined":false}));
            if !self.talking {
                self.speech_end();
            }
        }
        self.forget();
    }

    /// What the client has not played is dropped.
    fn flush(&mut self) {
        self.ending = None;
        if self.sent > self.played {
            self.sent = self.played;
            self.event(json!({"type":"voice_stop"}));
        }
    }

    /// The model starts to answer. Returns what the user said, to be
    /// written down.
    fn answering(&mut self) -> Option<Vec<u8>> {
        if self.over {
            // Said over the end of the voice, which the model let finish.
            self.take();
            self.speech_start();
            if !self.talking {
                self.speech_end();
            }
        }
        self.forget();
        if !self.open {
            // The model speaks up by itself, goes on, or answers late.
            self.turn = self.turn.max(1);
            self.unanswered = false;
            if self.reading.is_empty() {
                self.raw.get_or_insert_default();
            }
            return None;
        }
        Some(self.close(false))
    }

    /// The last answer is no part of what comes now.
    fn forget(&mut self) {
        self.answer.clear();
        self.unsaid.clear();
        (self.voiced, self.finished) = (false, false);
    }

    /// The turn waits no more. Returns what the user said.
    fn close(&mut self, unanswered: bool) -> Vec<u8> {
        self.forget();
        self.open = false;
        self.unanswered = unanswered;
        self.raw = None;
        std::mem::take(&mut self.said)
    }

    /// What the user said, once it is clear that the model does not answer
    /// it: a noise the voice detector took for speech, or a failure.
    fn ignored(&mut self) -> Option<Vec<u8>> {
        let quiet = (self.n - self.ended) * CHUNK_MS;
        (self.open && !self.talking && quiet >= NO_ANSWER).then(|| self.close(true))
    }

    fn wrote(&mut self, delta: &str) -> Result<()> {
        if self.answer.len() + delta.len() > MAX_ANSWER {
            return Err(INTERNAL);
        }
        self.answer += delta;
        self.unsaid += delta;
        self.event(json!({"type":"delta","utterance":self.turn,"text":delta}));
        Ok(())
    }

    /// The model's voice, one sample in `step` kept: it is made at 24 kHz
    /// and only then stretched to 48 kHz, so nothing is lost.
    fn voice(&mut self, pcm: &[u8], step: usize) {
        let pcm: Vec<u8> = pcm
            .chunks_exact(2 * step)
            .flat_map(|samples| [samples[0], samples[1]])
            .collect();
        self.voiced = true;
        self.say(false);
        self.sent += (pcm.len() / 2) as u64;
        self.out.push(Message::Binary(pcm.into()));
    }

    /// Names what the voice says, in whole clauses: the model writes parts
    /// of words. Not before the client has what the user said: a
    /// `transcript` begins the answer anew.
    /// `all`: no more of the answer comes.
    fn say(&mut self, all: bool) {
        if !self.voiced || self.raw.is_none() {
            return;
        }
        while let (Some(clause), rest) = split_clause(&self.unsaid, false) {
            self.unsaid = rest;
            self.event(json!({"type":"say","utterance":self.turn,"text":clause}));
        }
        let rest = self.unsaid.trim();
        if all && !rest.is_empty() {
            let say = json!({"type":"say","utterance":self.turn,"text":rest});
            self.unsaid.clear();
            self.event(say);
        }
    }

    /// The speech model has written down what the user said, or failed. Each
    /// turn the client was told of ends: with a `final`, or here.
    fn heard(&mut self, text: std::result::Result<String, &'static str>) {
        let turn = self.turn;
        self.event(match &text {
            Ok(text) if text.is_empty() => json!({"type":"speech_dropped","utterance":turn}),
            Ok(text) => json!({"type":"transcript","utterance":turn,"raw":text,
                               "language":if chinese(text) { "zh" } else { "en" }}),
            Err(code) => json!({"type":"error","utterance":turn,
                                "error":{"code":code,"message":"Recognition failed.","retryable":true}}),
        });
        self.raw = Some(text.unwrap_or_default());
        self.finished |= self.unanswered;
        self.say(self.finished || self.ending.is_some());
        self.finish();
    }

    /// The answer is over once it was spoken and what was asked is known.
    fn finish(&mut self) {
        if let (true, Some(raw)) = (self.finished, self.raw.clone()) {
            self.finished = false;
            if raw.is_empty() {
                return;
            }
            let warnings: &[&str] = if self.unanswered {
                &["respond_failed"]
            } else {
                &[]
            };
            let result = json!({"request_id":self.id,"mode":"respond","raw":raw,"text":self.answer.trim(),
                                "language":if chinese(&raw) { "zh" } else { "en" },
                                "warnings":warnings,"timings_ms":{},"models":{}});
            self.event(json!({"type":"final","utterance":self.turn,"result":result}));
        }
    }

    /// The voice the model waits for, once the client has played it.
    fn drained(&mut self) -> Option<Value> {
        let audible = self.audible();
        let id = self.ending.take_if(|_| !audible)?;
        Some(json!({"type":"playback.drained","id":id}))
    }
}

/// The rest of a listen session with `talk` on, where the host has a live
/// model.
pub(crate) async fn converse(
    ws: &mut WebSocket,
    worker: &Worker,
    url: &str,
    options: Options,
) -> Result<()> {
    let zh = [Some(options.language.as_str()), options.output_language]
        .iter()
        .flatten()
        .any(|code| code.starts_with("zh"));
    let language = if zh { "zh" } else { "en" };
    let mut turns = Turns {
        id: options.id.clone(),
        ..Turns::default()
    };
    let engine = Arc::new(Engine::new(worker, options));
    let (mut model, mut step) = open(url, language).await?;
    event(
        ws,
        json!({"type":"ready","request_id":turns.id,
               "voice":{"encoding":"pcm_s16le","sample_rate":RATE,"channels":1}}),
    )
    .await?;
    let (mut detector, mut heard) = (Silero::new(), Vec::new());
    // What the client sent while a new conversation was opened.
    let mut waiting = VecDeque::new();
    let mut until = Instant::now() + IDLE;
    loop {
        for message in turns.out.drain(..) {
            send(ws, message).await?;
        }
        if let Some(played) = turns.drained() {
            tell(&mut model, played).await?;
        }
        if let Some(pcm) = turns.ignored() {
            let engine = engine.clone();
            turns
                .reading
                .spawn(async move { engine.recognize(pcm).await });
        }
        let received = tokio::select! {
            Some(text) = turns.reading.join_next() => {
                turns.heard(text.unwrap_or(Err("asr_failed")));
                continue;
            }
            frame = async { waiting.pop_front() }, if !waiting.is_empty() => frame.map(Ok),
            message = model.next() => {
                let message = match message {
                    Some(Ok(tungstenite::Message::Binary(pcm))) => {
                        turns.voice(&pcm, step);
                        continue;
                    }
                    Some(Ok(tungstenite::Message::Text(text))) => parse(&text)?,
                    Some(Ok(tungstenite::Message::Ping(_) | tungstenite::Message::Pong(_))) => continue,
                    _ => return Err(INTERNAL),
                };
                match message["type"].as_str() {
                    Some("reply.started") => {
                        if let Some(pcm) = turns.answering() {
                            let engine = engine.clone();
                            turns.reading.spawn(async move { engine.recognize(pcm).await });
                        }
                    }
                    Some("reply.text") => turns.wrote(message["delta"].as_str().unwrap_or_default())?,
                    Some("yield") => turns.interrupted(),
                    Some("reply.done") if message["reason"] != "yield" => {
                        turns.finished = true;
                        turns.say(true);
                        turns.finish();
                    }
                    Some("audio.end") => {
                        turns.ending = message["id"].as_str().map(str::to_owned);
                        turns.say(true);
                    }
                    _ => {}
                }
                continue;
            }
            received = timeout_at(until, ws.recv()), if waiting.is_empty() => received.map_err(|_| BAD)?,
        };
        let Some(frame) = frame(received)? else {
            continue;
        };
        until = Instant::now() + IDLE;
        let message = match frame {
            Message::Binary(bytes) => {
                if bytes.len() % 2 != 0 || bytes.len() > MAX_FRAME {
                    return Err(BAD);
                }
                heard.extend_from_slice(&bytes);
                pass(&mut model, tungstenite::Message::Binary(bytes)).await?;
                while heard.len() >= CHUNK {
                    let rest = heard.split_off(CHUNK);
                    let probability = detector.probability(&heard);
                    turns.feed(std::mem::replace(&mut heard, rest), probability);
                }
                continue;
            }
            frame => control(frame)?,
        };
        match message["type"].as_str() {
            Some("played") if message["ms"].is_number() => {
                let ms = message["ms"].as_f64().unwrap_or(0.0);
                let samples = (ms * RATE as f64 / 1000.0).round() as u64;
                turns.played = turns.sent.min(turns.played.max(samples));
            }
            // Nothing is ever asked here.
            Some("confirm") => {}
            // The model can't forget: it is a new conversation with it.
            Some("reset") => {
                drop(model);
                turns.flush();
                turns = Turns {
                    id: std::mem::take(&mut turns.id),
                    out: std::mem::take(&mut turns.out),
                    turn: turns.turn,
                    n: turns.n,
                    sent: turns.sent,
                    played: turns.played,
                    ..Turns::default()
                };
                // Half a chunk of it stays only as time, so that `start_ms`
                // still counts from the session's first sample.
                heard.fill(0);
                detector = Silero::new();
                let Some(opened) = reopen(ws, url, language, &mut waiting).await? else {
                    return Ok(());
                };
                (model, step) = opened;
                until = Instant::now() + IDLE;
                turns.event(json!({"type":"reset"}));
            }
            Some("stop") => return Ok(()),
            _ => return Err(BAD),
        }
    }
}
