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
    task::JoinHandle,
    time::{Instant, sleep, timeout, timeout_at},
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite};

type Model = WebSocketStream<MaybeTlsStream<TcpStream>>;
/// The model's server is running another talk.
const TAKEN: &str = "rate_limited";
/// The model reads its instructions before it is ready.
const READY: Duration = Duration::from_secs(30);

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
    let message = tungstenite::Message::text(message.to_string());
    model.send(message).await.map_err(|_| INTERNAL)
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
    /// What was heard of this turn, once the speech model has read it.
    raw: Option<String>,
    /// The answer so far, the part no `say` has named yet, whether its voice
    /// has begun, and whether it was all spoken.
    answer: String,
    unsaid: String,
    voiced: bool,
    finished: bool,
    /// Milliseconds of voice over the whole session: sent, and played.
    sent: f64,
    played: f64,
    /// The model's name for the voice that has all been sent: it is told
    /// when that was played. Until then it can be interrupted.
    ending: Option<String>,
}

impl Turns {
    fn event(&mut self, event: Value) {
        self.out.push(Message::Text(event.to_string().into()));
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
            if self.sent - self.played > 30.0 {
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
        self.answer.clear();
        self.unsaid.clear();
        self.finished = false;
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
        self.answer.clear();
        self.unsaid.clear();
        (self.voiced, self.finished) = (false, false);
        if !self.open {
            // The model speaks up by itself, or goes on.
            self.turn = self.turn.max(1);
            self.raw.get_or_insert_default();
            return None;
        }
        self.open = false;
        self.raw = None;
        Some(std::mem::take(&mut self.said))
    }

    fn wrote(&mut self, delta: &str) {
        self.answer += delta;
        self.unsaid += delta;
        self.event(json!({"type":"delta","utterance":self.turn,"text":delta}));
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
        self.sent += pcm.len() as f64 / 2.0 / RATE * 1000.0;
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

    /// The speech model has written down what the user said.
    fn heard(&mut self, text: String) {
        if !text.is_empty() {
            self.event(json!({"type":"transcript","utterance":self.turn,"raw":text,
                              "language":if chinese(&text) { "zh" } else { "en" }}));
        }
        self.raw = Some(text);
        self.say(self.finished || self.ending.is_some());
        self.finish();
    }

    /// The answer is over once it was spoken and what was asked is known.
    fn finish(&mut self) {
        if let (true, Some(raw)) = (self.finished, self.raw.clone()) {
            self.finished = false;
            let result = json!({"request_id":self.id,"mode":"respond","raw":raw,"text":self.answer.trim(),
                                "language":if chinese(&raw) { "zh" } else { "en" },
                                "warnings":[],"timings_ms":{},"models":{}});
            self.event(json!({"type":"final","utterance":self.turn,"result":result}));
        }
    }

    /// The voice the model waits for, once the client has played it.
    fn drained(&mut self) -> Option<Value> {
        let id = self.ending.take_if(|_| self.sent - self.played <= 30.0)?;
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
               "voice":{"encoding":"pcm_s16le","sample_rate":RATE as u32,"channels":1}}),
    )
    .await?;
    let (mut detector, mut heard) = (Silero::new(), Vec::new());
    // What the user said, being written down.
    let mut reading: Option<JoinHandle<String>> = None;
    let mut until = Instant::now() + IDLE;
    loop {
        for message in turns.out.drain(..) {
            send(ws, message).await?;
        }
        if let Some(played) = turns.drained() {
            tell(&mut model, played).await?;
        }
        let received = tokio::select! {
            text = async { reading.as_mut().unwrap().await }, if reading.is_some() => {
                reading = None;
                turns.heard(text.unwrap_or_default());
                continue;
            }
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
                            reading = Some(tokio::spawn(async move { engine.hear(pcm).await }));
                        }
                    }
                    Some("reply.text") => turns.wrote(message["delta"].as_str().unwrap_or_default()),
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
            received = timeout_at(until, ws.recv()) => received.map_err(|_| BAD)?,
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
                model
                    .send(tungstenite::Message::Binary(bytes))
                    .await
                    .map_err(|_| INTERNAL)?;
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
                turns.played = turns.sent.min(turns.played.max(ms));
            }
            // Nothing is ever asked here.
            Some("confirm") => {}
            // The model can't forget: it is a new conversation with it.
            Some("reset") => {
                drop(model);
                if let Some(reading) = reading.take() {
                    reading.abort();
                }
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
                let mut tries = 0;
                (model, step) = loop {
                    match open(url, language).await {
                        // The server has not yet let go of the last one.
                        Err(TAKEN) if tries < 20 => tries += 1,
                        opened => break opened?,
                    }
                    sleep(Duration::from_millis(100)).await;
                };
                turns.event(json!({"type":"reset"}));
            }
            Some("stop") => return Ok(()),
            _ => return Err(BAD),
        }
    }
}
