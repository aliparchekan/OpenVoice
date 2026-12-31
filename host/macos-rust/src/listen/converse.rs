// Talking with the Agent (Speak; needs OPENVOICE_LABS=1): `talk: true` on a listen
// session in respond mode. The answers are spoken, and the user can talk
// over them.
//
// This file is the session: the socket, the turns, interruptions, the wait
// before an action, and what is remembered. The models are behind
// `engine::Engine`, which this file asks three things: what was said, the
// answer to a turn, and the voice for a piece of it.
//
// The host thinks ahead: it starts on the answer after THINK ms of quiet,
// but shows, speaks or does nothing before HOLD ms of quiet, so a user who
// only paused is not cut off, and no tool runs for half a request.
//
// The turn rules were worked out in a Python prototype that was never part
// of this repository (its rules that need no model are in
// tests/fixtures/talk_prototype.py). "The prototype" below means that, not
// the Python host. As there, each answer, the voice and each look at what
// was said over the voice is a task of its own; they share `State`, which
// no task holds across a wait. Everything for the client goes through one
// queue with a limit, in the order it was decided. The tasks end with the
// session.
//
// Not ported yet: the tone of voice, and computer use beside the
// conversation.
mod engine;
pub(super) mod live;

use super::{
    BAD, DISCONNECTED, Failure, IDLE, MAX_FRAME, Options, Result, control, event, frame,
    segment::{END_PROB, ONSET, START_PROB},
    send,
    silero::Silero,
};
use crate::{
    diarizer::{self, Labeller},
    noise,
    polish::chinese,
    respond::{self, Turn},
    talk::{
        HOLD_LONG_MS, HOLD_MS, JOIN_MS, THINK_MS, bare, echo, heard_text, is_backchannel,
        is_opener, is_stop, length, question, sounds_unfinished, speakable, split_clause,
    },
    worker::Worker,
};
use axum::extract::ws::{Message, WebSocket};
use engine::Engine;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::{
    sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, watch},
    task::{AbortHandle, JoinHandle},
    time::{Instant, sleep, sleep_until, timeout_at},
};

/// Bytes in one 32 ms chunk, which the voice detector scores.
const CHUNK: usize = 1024;
const CHUNK_MS: usize = 32;
/// Chunks kept from before the voice detector fired (it needs 3).
const PRE_ROLL: usize = 11;
/// Milliseconds of new speech between live texts.
const PARTIAL_MS: usize = 600;
/// Chunks of microphone audio kept: the longest turn, a minute.
const KEEP_AUDIO: usize = 60_000 / CHUNK_MS;
/// The voice sent to the client: 24 kHz, 16-bit mono.
const RATE: u64 = 24000;
/// Milliseconds after the user talks over the voice at which the words are
/// read: first, then how often, and when the voice goes on regardless.
const GATE: usize = 500;
const GATE_STEP: usize = 300;
const GATE_MAX: usize = 3000;
/// Words over the voice before the model is asked whether they are for us,
/// unless the user has stopped: "Can you" could be said to anyone, and
/// from two words on it took half of what was said to others for ours.
const ENOUGH: usize = 5;
/// Chunks (15 s) of long speech that are read again when it ends.
const LONGEST: usize = 15_000 / CHUNK_MS;
/// What was taken for speech to someone else is heard again with what comes
/// within this many chunks (2 s), as long as both are no longer than
/// `LONGEST`: "I ordered something last week" may be the first half of a
/// request.
const GOES_ON: usize = 2000 / CHUNK_MS;
/// Chunks of new speech the speaker labeller is asked about: 0.35 s. Its
/// answer comes 0.9 s after the speech began, at most 1.5 s, the longest it
/// is waited for; asked about 0.7 s, it came up to 1.8 s after.
const WHO: usize = 11;
/// Chunks (2 s) after which speech is too old to be answered.
const GOES_STALE: usize = 2000 / CHUNK_MS;
/// A voice we do not know is background when it is this many decibels
/// below the last person who talked to us: about three times as far away.
/// Not by the label alone, which took a user for someone new 3 times in 60.
const FAR: f64 = 10.0;
/// Milliseconds of quiet before something is let go as not for us. Between
/// two sentences there is 0.2 to 0.3 s, and the second is noticed up to
/// 0.45 s after the first.
const LET_GO_MS: u64 = 600;
/// A tool may take this long in silence before the voice says it is looking.
const WAIT: Duration = Duration::from_millis(200);
/// Characters of conversation kept for the text model.
const LONGEST_PAST: usize = 6000;
const LOOKING: [&str; 2] = ["One moment.", "请稍等。"];
/// After a yes to an action, another one this soon means the same.
const AGREED: Duration = Duration::from_secs(4);
/// The recognizer heard no words: there is nothing to answer.
const NOTHING: &str = "nothing";
/// What may wait for the socket: this many bytes of voice (5 s; the voice
/// then waits for the client), and this many messages (a client that far
/// behind is gone).
const VOICE_QUEUED: usize = 240_000;
const QUEUED: usize = 1024;
/// Pieces of an answer that may wait for the voice; the text model then
/// waits.
const CLAUSES: usize = 32;
/// The user talks over the voice: it is turned down at once, and the words
/// decide whether it stops.
struct Overlap {
    id: u64,
    /// The first chunk of what the user is saying.
    start: usize,
    fired: usize,
    /// Milliseconds after `fired` at which the words are read next.
    next: usize,
    asked: bool,
    /// The voice went on though the user still talks: they are heard out.
    resumed: bool,
}

/// The answer being written.
struct Task {
    generation: u64,
    abort: AbortHandle,
}

struct State {
    /// The conversation as messages, tool calls included.
    history: Vec<Value>,
    /// Microphone chunks kept, how many were dropped before them, and how
    /// many were seen.
    audio: VecDeque<Vec<u8>>,
    base: usize,
    n: usize,
    loud: usize,
    quiet: usize,
    talking: bool,
    /// The first chunk of the turn being heard, and of the turn the voice
    /// has started to answer.
    utt: Option<usize>,
    answered: Option<usize>,
    last_loud: Instant,
    /// The number the client sees, and this try at answering it.
    turn: usize,
    /// The turn that stopped the voice: its words were found to be for us.
    ours: usize,
    /// Where speech began that was taken to be for someone else; where the
    /// new part of what is heard now begins, when it goes on from there;
    /// and where speech ended.
    ignored: Option<usize>,
    new_part: Option<usize>,
    ended: usize,
    /// Who has talked to us, by the labeller's names, and how loud the last
    /// of them was. Who began the speech being heard, once that is known.
    people: Vec<String>,
    loudness: Option<f64>,
    who: Option<String>,
    /// The people before someone much louder took over: perhaps the TV, or
    /// the user further away. Judged as someone new, but never background.
    earlier: Vec<String>,
    /// The labeller has yet to say who that is, and which speech (by
    /// `begun`) was found to be for us before it did.
    asked_who: bool,
    welcome: u64,
    /// It is a voice we do not know: judged by its whole sentence, and in
    /// doubt not for us. Or one we do not know that is much louder than the
    /// people so far: they were the TV, and this is the user.
    new: bool,
    takes_over: bool,
    /// How often speech began, and whether what is heard now is background.
    begun: u64,
    background: bool,
    /// Where that was noticed.
    left_at: usize,
    /// Background was heard before in this talk.
    noisy: bool,
    generation: u64,
    task: Option<Task>,
    /// A tool is running (what the user says waits for it); one ran in
    /// this turn.
    acting: bool,
    acted: bool,
    /// The answer whose tool runs, and when it has ended.
    tool: Option<(u64, watch::Receiver<()>)>,
    /// The user began the next turn while that tool ran: its turn is
    /// closed once the answer has ended, also if that is before the user
    /// has finished.
    unclosed: Option<watch::Receiver<()>>,
    /// The answer not to speak, and how often the voice was thrown away.
    hushed: Option<u64>,
    flushes: u64,
    /// The action this conversation was last asked to confirm, the answer
    /// to it being heard, and when the last yes ended.
    asking: Option<String>,
    /// The answer of this turn is written with the user's notes in the
    /// prompt. Its messages in `history` are then marked `"notes": true`,
    /// which `past` takes out again: it is for the host, not the model.
    noted: bool,
    /// Its question as the voice asks it, and whether the reply being
    /// heard began while that was playing.
    question: String,
    over_question: bool,
    judging: Option<AbortHandle>,
    agreed: Option<Instant>,
    /// What the user asked in this turn, its tool calls and their results
    /// (as messages), and what the voice has said of the answer: (text,
    /// samples of audio).
    user: Option<String>,
    trace: Vec<Value>,
    chunks: Vec<(String, u64)>,
    /// Samples of voice over the whole session: sent, where this reply
    /// began, and played (the client says). Whole samples, as milliseconds
    /// added up piece by piece drift (#390).
    sent: u64,
    start: u64,
    played: u64,
    overlap: Option<Overlap>,
    overlaps: u64,
    partial_at: usize,
    partial: Option<AbortHandle>,
    /// The text model reading them.
    ahead: Option<AbortHandle>,
    /// Every task of this conversation, ended with it.
    jobs: Vec<AbortHandle>,
}

/// How loud the speech in `pcm` is, in decibels: only the 32 ms pieces
/// within 30 dB of the loudest count, so pauses do not.
fn loudness(pcm: &[u8]) -> f64 {
    let power = |chunk: &[u8]| {
        let samples = chunk.as_chunks::<2>().0;
        let sum: f64 = samples
            .iter()
            .map(|b| f64::from(i16::from_le_bytes(*b)).powi(2))
            .sum();
        sum / samples.len().max(1) as f64
    };
    let powers: Vec<f64> = pcm.chunks(CHUNK).map(power).collect();
    let loudest = powers.iter().copied().fold(0.0, f64::max);
    let speech: Vec<f64> = powers
        .into_iter()
        .filter(|p| *p >= loudest / 1000.0)
        .collect();
    10.0 * (speech.iter().sum::<f64>() / speech.len().max(1) as f64)
        .max(1.0)
        .log10()
}

/// What every mode works on: a cough or a hesitation alone is nothing said.
fn spoken(raw: &str) -> bool {
    let words = bare(&noise::without_noise(raw));
    !words.is_empty() && !["um", "uh", "er", "呃", "嗯"].contains(&words.as_str())
}

/// Whether a label names one of `people`, perhaps with others behind them.
fn named(label: &Value, people: &[String]) -> bool {
    let also = label["also"].as_array().into_iter().flatten();
    let mut names = std::iter::once(&label["id"]).chain(also);
    names.any(|name| people.iter().any(|known| name == known.as_str()))
}

fn ms(samples: u64) -> f64 {
    samples as f64 / (RATE as f64 / 1000.0)
}

impl State {
    fn new(history: &[Turn]) -> Self {
        Self {
            history: history
                .iter()
                .map(|t| json!({"role":if t.user { "user" } else { "assistant" },"content":t.content}))
                .collect(),
            asking: None,
            noted: false,
            question: String::new(),
            over_question: false,
            judging: None,
            agreed: None,
            trace: Vec::new(),
            audio: VecDeque::new(),
            base: 0,
            n: 0,
            loud: 0,
            quiet: 0,
            talking: false,
            utt: None,
            answered: None,
            last_loud: Instant::now(),
            turn: 0,
            ours: 0,
            ignored: None,
            new_part: None,
            ended: 0,
            people: Vec::new(),
            earlier: Vec::new(),
            loudness: None,
            who: None,
            asked_who: false,
            welcome: 0,
            new: false,
            takes_over: false,
            begun: 0,
            background: false,
            left_at: 0,
            noisy: false,
            generation: 0,
            task: None,
            acting: false,
            acted: false,
            tool: None,
            unclosed: None,
            hushed: None,
            flushes: 0,
            user: None,
            chunks: Vec::new(),
            sent: 0,
            start: 0,
            played: 0,
            overlap: None,
            overlaps: 0,
            partial_at: 0,
            partial: None,
            ahead: None,
            jobs: Vec::new(),
        }
    }

    fn audible(&self) -> bool {
        ms(self.sent.saturating_sub(self.played)) > 30.0
    }

    /// Milliseconds of this reply played. None while the one before it, or
    /// a word said aside, still plays.
    fn heard(&self) -> f64 {
        ms(self.played.saturating_sub(self.start))
    }

    /// What the user has heard of this reply.
    fn said(&self) -> String {
        let chunks: Vec<(&str, f64)> = self
            .chunks
            .iter()
            .map(|(t, samples)| (t.as_str(), ms(*samples)))
            .collect();
        heard_text(&chunks, self.heard())
    }

    fn busy(&self) -> bool {
        self.task.as_ref().is_some_and(|t| !t.abort.is_finished())
    }

    /// The action waiting for the user's answer, if one is.
    fn confirming(&self) -> Option<String> {
        self.asking.clone().filter(|id| respond::waiting(id))
    }

    fn cut(&self, start: usize) -> Vec<u8> {
        self.between(start, self.n)
    }

    fn between(&self, start: usize, end: usize) -> Vec<u8> {
        let start = start.max(self.base);
        self.audio
            .iter()
            .skip(start - self.base)
            .take(end.saturating_sub(start))
            .flatten()
            .copied()
            .collect()
    }

    /// Whether a voice this loud is so much louder than the people so far
    /// that they were the TV.
    fn takes_over_at(&self, loudness: f64) -> bool {
        self.loudness.is_some_and(|known| loudness > known + FAR)
    }

    /// Who is speaking is one of the people from now on.
    fn join(&mut self) {
        if let Some(who) = self.who.take().filter(|who| !self.people.contains(who)) {
            if self.takes_over {
                self.earlier.append(&mut self.people);
            }
            self.earlier.retain(|earlier| *earlier != who);
            self.people.push(who);
        }
    }

    /// Whether what was heard between two chunks is much quieter than the
    /// last person who talked to us.
    fn far(&self, start: usize, end: usize) -> bool {
        self.loudness
            .is_some_and(|known| loudness(&self.between(start, end)) < known - FAR)
    }

    /// Whether nobody named in a label has talked to us. Never before the
    /// first of the people is known.
    fn stranger(&self, label: &Value) -> bool {
        !self.people.is_empty() && !named(label, &self.people) && !named(label, &self.earlier)
    }

    fn cancel(&mut self) {
        self.generation += 1;
        if let Some(task) = &self.task {
            task.abort.abort();
        }
    }

    /// The turn so far is heard again, with what the user says next.
    fn forget(&mut self) {
        self.cancel();
        if self.unclosed.is_some() {
            self.close_turn(); // the turn before it, not yet kept
        }
        self.user = None;
        self.chunks.clear();
    }

    /// The conversation for the text model, and whether any of it came
    /// from the user's notes. Not by the answers' text: an answer that was
    /// cut off is kept only as far as it was heard.
    fn past(&self) -> (Vec<Value>, bool) {
        let mut past = self.history.clone();
        let mut carried = false;
        for message in &mut past {
            let marked = message.as_object_mut().and_then(|m| m.remove("notes"));
            carried |= marked.is_some();
        }
        (past, carried)
    }

    /// Keeps the last exchange, the answer only as far as the user heard it.
    fn close_turn(&mut self) {
        self.unclosed = None;
        let (noted, kept) = (std::mem::take(&mut self.noted), self.history.len());
        let Some(user) = self.user.take() else {
            return;
        };
        let mut said = self.said();
        if said.is_empty() {
            said = if self.acted { "Done." } else { "..." }.to_owned();
        }
        let cut = |text: &str, most: usize| text.chars().take(most).collect::<String>();
        if !user.is_empty() {
            self.history
                .push(json!({"role":"user","content":cut(&user, 2000)}));
        }
        // The tool calls of this turn, and their results.
        for mut message in self.trace.drain(..) {
            if let Some(content) = message["content"].as_str() {
                message["content"] = json!(cut(content, 600));
            }
            self.history.push(message);
        }
        self.history
            .push(json!({"role":"assistant","content":cut(&said, 2000)}));
        if noted {
            // Each message of the turn, so the mark lasts as long as any
            // of it is still sent to the model, and no longer.
            for message in &mut self.history[kept..] {
                message["notes"] = json!(true);
            }
        }
        let written = |m: &Value| m["content"].as_str().map_or(0, |c| c.chars().count());
        if self.history.len() > 40 || self.history.iter().map(written).sum::<usize>() > LONGEST_PAST
        {
            // The older half at once: the text model keeps its work on an
            // unchanged beginning. From a question on, so no tool result
            // is left without its call.
            let asked: Vec<usize> = (0..self.history.len())
                .filter(|&i| self.history[i]["role"] == "user")
                .collect();
            if let Some(&from) = asked.get(asked.len() / 2) {
                self.history.drain(..from);
            }
        }
        self.chunks.clear();
    }
}

/// Everything for the client, in the order it was decided, with a limit:
/// a client that reads slowly makes the voice wait, and one that does not
/// read ends the session.
#[derive(Clone)]
struct Out {
    queue: mpsc::Sender<(Message, Option<OwnedSemaphorePermit>)>,
    /// The bytes of voice that may still be queued.
    voice: Arc<Semaphore>,
    /// The queue was full: the session ends.
    behind: Arc<Notify>,
}

impl Out {
    fn push(&self, message: Message, room: Option<OwnedSemaphorePermit>) {
        if self.queue.try_send((message, room)).is_err() {
            self.behind.notify_one();
        }
    }

    fn event(&self, event: Value) {
        self.push(Message::Text(event.to_string().into()), None);
    }

    /// Waits until `bytes` more of voice may be queued. The room is given
    /// back when the socket has taken them.
    async fn room(&self, bytes: usize) -> Option<OwnedSemaphorePermit> {
        let bytes = bytes.min(VOICE_QUEUED) as u32;
        self.voice.clone().acquire_many_owned(bytes).await.ok()
    }

    fn voice(&self, pcm: Vec<u8>, room: Option<OwnedSemaphorePermit>) {
        self.push(Message::Binary(pcm.into()), room);
    }
}

/// When an answer may be shown, spoken and acted on: HOLD ms after the user
/// went quiet (longer when the words sound unfinished). What is ready
/// before then is held; if the user goes on talking, it is never shown.
struct Commit {
    ready: Mutex<Instant>,
    /// Whether it is open, and the events held until it is.
    shown: Mutex<(bool, Vec<Value>)>,
    /// True once open: an action waits for it (`respond::Ask::spoken`).
    finished: watch::Sender<bool>,
    out: Out,
}

impl Commit {
    async fn commit(&self) {
        loop {
            let ready = *self.ready.lock().unwrap();
            if ready <= Instant::now() {
                break;
            }
            sleep_until(ready).await;
        }
        let mut shown = self.shown.lock().unwrap();
        if !shown.0 {
            shown.0 = true;
            for event in shown.1.drain(..) {
                self.out.event(event);
            }
            self.finished.send_replace(true);
        }
    }

    async fn show(&self, event: Value) {
        {
            let mut shown = self.shown.lock().unwrap();
            if !shown.0 && Instant::now() < *self.ready.lock().unwrap() {
                shown.1.push(event);
                return;
            }
        }
        self.commit().await;
        self.out.event(event);
    }
}

/// One conversation.
struct Talk {
    engine: Engine,
    /// Tells voices apart, when this host has a speaker model.
    labeller: Option<Labeller>,
    out: Out,
    /// False while the user talks over the voice: it waits.
    flowing: watch::Sender<bool>,
    state: Mutex<State>,
}

/// Ends the conversation's tasks with it, however it ends.
struct Closing(Arc<Talk>);

impl Drop for Closing {
    fn drop(&mut self) {
        for job in &self.0.lock().jobs {
            job.abort();
        }
    }
}

/// However an answer ends, also when it is cancelled: its tool no longer
/// runs, and its voice stops.
struct Ending {
    talk: Arc<Talk>,
    generation: u64,
    speaker: AbortHandle,
}

impl Drop for Ending {
    fn drop(&mut self) {
        self.speaker.abort();
        let mut s = self.talk.lock();
        if s.tool.as_ref().is_some_and(|t| t.0 == self.generation) {
            s.acting = false;
        }
    }
}

impl Talk {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn send(&self, event: Value) {
        self.out.event(event);
    }

    fn spawn<T: Send + 'static>(
        &self,
        s: &mut State,
        job: impl Future<Output = T> + Send + 'static,
    ) -> JoinHandle<T> {
        let handle = tokio::spawn(job);
        s.jobs.retain(|j| !j.is_finished());
        s.jobs.push(handle.abort_handle());
        handle
    }

    // --- the microphone
    fn feed(self: &Arc<Self>, chunk: Vec<u8>, probability: f32) {
        if let Some(labeller) = &self.labeller {
            labeller.feed(&chunk);
        }
        let mut guard = self.lock();
        let s = &mut *guard;
        s.audio.push_back(chunk);
        s.n += 1;
        if s.audio.len() > KEEP_AUDIO {
            s.audio.pop_front();
            s.base = s.n - s.audio.len();
        }
        s.loud = if probability >= START_PROB {
            s.loud + 1
        } else {
            0
        };
        s.quiet = if probability < END_PROB {
            s.quiet + 1
        } else {
            0
        };
        if probability >= START_PROB {
            s.last_loud = Instant::now();
        }
        if !s.talking && s.loud >= ONSET {
            s.talking = true;
            self.speech_start(s, s.n);
        } else if s.talking && s.quiet * CHUNK_MS >= THINK_MS as usize {
            s.talking = false;
            if std::mem::take(&mut s.background) {
                let (at, end) = (s.left_at, s.n);
                let look = self.clone().was_it_one_of_us(at, end);
                self.spawn(s, look);
            } else {
                s.ended = s.n;
                self.speech_end(s);
            }
        }
        if s.overlap.is_some() {
            self.read_overlap(s);
        } else if let Some(utt) = s.utt
            && s.talking
            && s.quiet == 0
            && (s.n - s.partial_at) * CHUNK_MS >= PARTIAL_MS
            && s.partial.as_ref().is_none_or(AbortHandle::is_finished)
        {
            s.partial_at = s.n;
            let (talk, turn, pcm) = (self.clone(), s.turn, s.cut(utt));
            let job = async move {
                let text = talk.engine.hear(pcm).await;
                let mut s = talk.lock();
                if text.is_empty() || s.utt != Some(utt) || !s.talking {
                    return;
                }
                talk.send(json!({"type":"partial","utterance":turn,"text":text}));
                // A job of its own, so that a slow model does not hold up
                // the next words. Still at the last ones: it reads on.
                if s.ahead.as_ref().is_none_or(AbortHandle::is_finished) {
                    let (past, carried) = s.past();
                    let reader = talk.clone();
                    let ahead = async move {
                        let history = said(&past);
                        reader
                            .engine
                            .read_ahead(&text, &history, past, carried)
                            .await;
                    };
                    s.ahead = Some(talk.spawn(&mut s, ahead).abort_handle());
                }
            };
            s.partial = Some(self.spawn(s, job).abort_handle());
        }
    }

    /// `at`: the chunk at which the speech was noticed.
    fn speech_start(self: &Arc<Self>, s: &mut State, at: usize) {
        let start = s.base.max(at.saturating_sub(PRE_ROLL));
        if s.noisy && s.far(start, at) {
            // The TV again, most likely: ours does not wait for its every
            // sentence. If it is one of the people, that is heard below.
            self.leave_to_background(s, at);
            return;
        }
        // After a short pause in what is said over the voice, the answer
        // about its beginning still counts.
        if s.overlap.is_none() || !s.asked_who {
            self.ask_who(s, start, at);
        }
        // Whatever was being read as an answer to a question is read again
        // with what comes now ("Yes," ... "but only this once"), or is no
        // answer any more: it must not end this new speech when it is done.
        if let Some(judging) = s.judging.take() {
            judging.abort();
        }
        let alone = start;
        let goes_on =
            |from: &usize| alone.saturating_sub(s.ended) <= GOES_ON && at - from <= LONGEST;
        let (start, new_part) = match s.ignored.filter(goes_on) {
            Some(from) => (s.base.max(from), Some(alone)),
            None => (alone, None),
        };
        s.ignored = None;
        if s.confirming().is_some() {
            // The answer to "Shall I go ahead?", not an interruption.
            let start = alone;
            if s.utt.is_none() {
                s.over_question = s.audible();
            }
            self.flush(s);
            s.utt = Some(s.utt.map_or(start, |utt| s.base.max(utt)));
        } else if s.audible() && !s.acting || s.overlap.as_ref().is_some_and(|o| o.resumed) {
            // Over the voice: silent at once, then the words decide.
            if s.overlap.is_none() {
                self.flowing.send_replace(false);
                s.new_part = new_part;
                s.overlaps += 1;
                s.overlap = Some(Overlap {
                    id: s.overlaps,
                    start,
                    fired: at,
                    next: GATE,
                    asked: false,
                    resumed: false,
                });
                self.send(json!({"type":"voice_pause"}));
            }
            return;
        } else if s.acting {
            // A tool can't be half done: it finishes, unheard, and then
            // this is answered.
            self.flush(s);
            let tool = s.tool.as_ref().map(|t| t.0);
            if let Some(task) = s.task.as_ref().filter(|t| Some(t.generation) != tool) {
                // The user goes on with what was to be answered next.
                task.abort.abort();
            }
            s.hushed = tool;
            if s.unclosed.is_none() {
                s.unclosed = s.tool.as_ref().map(|t| t.1.clone());
            }
            if s.utt.is_none() {
                (s.utt, s.new_part) = (Some(start), new_part);
                s.turn += 1;
            }
        } else if let Some(utt) = s.utt {
            // Nothing was heard yet: the user simply went on talking.
            s.utt = Some(s.base.max(utt));
            s.forget();
        } else {
            // A new turn, perhaps in a gap of the voice.
            s.cancel();
            s.close_turn();
            (s.utt, s.new_part) = (Some(start), new_part);
            s.turn += 1;
        }
        s.partial_at = s.n;
        let start_ms = s.utt.unwrap_or(start) * CHUNK_MS;
        self.send(json!({"type":"speech_start","utterance":s.turn,"start_ms":start_ms}));
    }

    /// Asks the labeller who began to speak at `start`.
    fn ask_who(self: &Arc<Self>, s: &mut State, start: usize, at: usize) {
        s.begun += 1;
        (s.who, s.asked_who) = (None, false);
        (s.new, s.takes_over) = (false, false);
        if self.labeller.is_none() {
            return;
        }
        let (talk, begun) = (self.clone(), s.begun);
        s.asked_who = true;
        self.spawn(s, async move {
            // Asked once that much was said: the labeller's time limit
            // counts from here, and a busy Mac needs all of it.
            sleep(Duration::from_millis((WHO * CHUNK_MS) as u64)).await;
            let since = Instant::now();
            let mut label = match talk.label(at.saturating_sub(ONSET), at + WHO) {
                Some(mut asked) => asked.get().await,
                None => None,
            };
            // It answered, but with no name: it is slower to notice quiet
            // speech.
            if label.is_none()
                && since.elapsed() < diarizer::WAIT
                && talk.lock().far(start, at + WHO)
                && let Some(mut again) = talk.label(at + WHO, at + 2 * WHO)
            {
                label = again.get().await;
            }
            {
                let mut s = talk.lock();
                if s.begun != begun {
                    return;
                }
                s.asked_who = false;
            }
            if let Some(label) = label {
                talk.heard_who(begun, start, at, &label);
            }
        });
    }

    /// What is heard from `at` until the next quiet is not for us.
    fn leave_to_background(self: &Arc<Self>, s: &mut State, at: usize) {
        s.begun += 1;
        (s.background, s.asked_who, s.left_at) = (true, false, at);
        let watch = self.clone().wait_for_people(s.begun);
        self.spawn(s, watch);
    }

    /// Waits until it is known who began to speak at `start` and said
    /// `text`. "Stop" and "yeah" wait only while they may be background.
    /// The labeller has a time limit of its own.
    async fn know_who(&self, start: usize, text: &str) {
        let quick = is_stop(text) || is_backchannel(text);
        loop {
            {
                let s = self.lock();
                let may_go = s.people.is_empty() || quick && !s.far(start, s.n);
                if !s.asked_who || !s.talking && may_go {
                    return;
                }
            }
            sleep(Duration::from_millis(50)).await;
        }
    }

    /// Whether the user stopped for good: a new voice is judged by its
    /// whole sentence, not at a short pause in it.
    async fn stopped(&self, ms: u64) -> bool {
        let last = self.lock().last_loud;
        sleep_until(last + Duration::from_millis(ms)).await;
        let s = self.lock();
        !s.talking && s.last_loud == last
    }

    /// Looks once more at speech that was left to background, now that it
    /// has ended: a short "stop" from one of the people is over before
    /// `wait_for_people` can find them.
    async fn was_it_one_of_us(self: Arc<Self>, at: usize, end: usize) {
        let mut label = self.label(at.saturating_sub(ONSET), end);
        while label.is_none() && self.labelling() && self.lock().n < end + GOES_STALE {
            sleep(Duration::from_millis(100)).await; // busy
            label = self.label(at.saturating_sub(ONSET), end);
        }
        let Some(label) = (match label {
            Some(mut label) => label.get().await,
            None => None,
        }) else {
            return;
        };
        let mut guard = self.lock();
        let s = &mut *guard;
        let ours = named(&label, &s.people);
        if !ours && !named(&label, &s.earlier) || s.overlap.is_some() || s.utt.is_some() {
            return;
        }
        // As if it had just been heard. More background may have begun.
        s.background = false;
        let noisy = std::mem::take(&mut s.noisy);
        self.speech_start(s, at);
        (s.noisy, s.asked_who, s.new) = (noisy, false, !ours);
        if !s.talking {
            self.speech_end(s);
        }
    }

    /// Whether the labeller still answers.
    fn labelling(&self) -> bool {
        self.labeller.as_ref().is_some_and(|l| !l.stopped())
    }

    /// The labeller's name for who spoke between two chunks, when it has
    /// heard that far.
    fn label(&self, from: usize, to: usize) -> Option<diarizer::Pending> {
        let seconds = |chunk: usize| (chunk * CHUNK_MS) as f64 / 1000.0;
        self.labeller.as_ref()?.label((seconds(from), seconds(to)))
    }

    /// Who began the speech at `start`, which was noticed at `at`. A voice
    /// we do not know, and far away, is background: the voice goes on, or
    /// nothing is answered.
    fn heard_who(self: &Arc<Self>, begun: u64, start: usize, at: usize, label: &Value) {
        let end = at + WHO;
        let mut guard = self.lock();
        let s = &mut *guard;
        if s.begun != begun {
            return;
        }
        if named(label, &s.people) {
            return; // perhaps with the TV behind them
        }
        s.who = label["id"].as_str().map(str::to_owned);
        if s.welcome == begun {
            s.join(); // their request was quicker than their name
            return;
        }
        if named(label, &s.earlier) {
            s.new = true;
            return;
        }
        s.takes_over = s.takes_over_at(loudness(&s.between(start, end)));
        if s.people.is_empty() {
            return;
        }
        if !s.far(start, end) {
            s.new = !s.takes_over;
            return;
        }
        s.noisy = true;
        s.who = None; // not who is answered next
        // The user may have spoken until just before it. Not so when this
        // only goes on from something that was ignored.
        let onset = at.saturating_sub(ONSET);
        let spoke = s.utt.is_some_and(|utt| utt < start) && s.new_part != Some(start);
        if let Some(o) = s.overlap.take() {
            if !o.resumed {
                self.flowing.send_replace(true);
                self.send(json!({"type":"voice_resume","heard":""}));
            }
        } else if let Some(id) = s.confirming() {
            // It is no answer to the question, which keeps waiting.
            if let Some(judging) = s.judging.take() {
                judging.abort();
            }
            match s.utt.take() {
                None => return,
                Some(utt) if spoke => {
                    let pcm = s.between(utt, onset);
                    let job = self.clone().judge(id, pcm, s.last_loud, (utt, onset));
                    s.judging = Some(self.spawn(s, job).abort_handle());
                }
                Some(_) => {}
            }
        } else if let Some(utt) = s.utt {
            s.cancel();
            if spoke {
                // The user had just spoken: that is answered, without this.
                self.send(json!({"type":"speech_end","utterance":s.turn,
                                 "start_ms":utt * CHUNK_MS,"end_ms":onset * CHUNK_MS}));
                let pcm = s.between(utt, onset);
                self.begin(s, pcm);
            } else {
                s.utt = None;
                self.send(json!({"type":"speech_dropped","utterance":s.turn}));
            }
        } else {
            return;
        }
        if s.talking {
            self.leave_to_background(s, at);
        }
    }

    /// While background goes on, the voice detector hears no new speech
    /// begin: looks for one of the people in it.
    async fn wait_for_people(self: Arc<Self>, begun: u64) {
        loop {
            let from = self.lock().n;
            // As in `ask_who`; it also keeps this from asking all the time.
            sleep(Duration::from_millis((WHO * CHUNK_MS) as u64)).await;
            let label = match self.label(from, from + WHO) {
                Some(mut label) => Some(label.get().await),
                None if self.labelling() => Some(None), // busy: ask again
                None => None,
            };
            let mut guard = self.lock();
            let s = &mut *guard;
            if !s.background || s.begun != begun {
                return;
            }
            let person = match label {
                Some(Some(label)) => !s.stranger(&label),
                Some(None) => false, // nobody, or not known in time
                None => true,        // the labeller has stopped: anyone may be meant
            };
            if person {
                s.background = false;
                let noisy = std::mem::take(&mut s.noisy);
                self.speech_start(s, s.n.min(from + PRE_ROLL));
                s.noisy = noisy;
                return;
            }
        }
    }

    fn speech_end(self: &Arc<Self>, s: &mut State) {
        let Some(utt) = s.utt.filter(|_| s.overlap.is_none()) else {
            return;
        };
        // Neither model must still be at half of it.
        for job in [&s.partial, &s.ahead].into_iter().flatten() {
            job.abort();
        }
        let pcm = s.cut(utt);
        if let Some(id) = s.confirming() {
            let job = self.clone().judge(id, pcm, s.last_loud, (utt, s.n));
            s.judging = Some(self.spawn(s, job).abort_handle());
            return;
        }
        self.send(json!({"type":"speech_end","utterance":s.turn,
                         "start_ms":utt * CHUNK_MS,"end_ms":s.n * CHUNK_MS}));
        self.begin(s, pcm);
    }

    /// What the user said while the action `id` waits for their answer: a
    /// yes or no answers it; anything else declines it and is a new turn.
    /// `span`: the first chunk of what was said, and the chunk it ended at.
    async fn judge(
        self: Arc<Self>,
        id: String,
        pcm: Vec<u8>,
        quiet_since: Instant,
        span: (usize, usize),
    ) {
        let text = self.engine.hear(pcm.clone()).await;
        self.know_who(span.0, &text).await;
        let hold = if sounds_unfinished(&text) {
            HOLD_LONG_MS
        } else {
            HOLD_MS
        };
        sleep_until(quiet_since + Duration::from_millis(hold)).await;
        let mut guard = self.lock();
        let s = &mut *guard;
        (s.utt, s.judging) = (None, None);
        if text.is_empty() || s.confirming().as_deref() != Some(&id) {
            return; // a cough: the action keeps waiting
        }
        if s.over_question && echo(&text, &s.question) {
            // The microphone caught the question itself. Its "go ahead"
            // is not the user's yes, and the action keeps waiting.
            return;
        }
        let said = respond::yes_or_no(&text);
        respond::resolve(&id, said == Some(true));
        match said {
            None => {
                s.forget();
                s.turn += 1;
                // A request of its own, so it gets its own number, with the
                // start and end of what was said.
                let (start_ms, end_ms) = (span.0 * CHUNK_MS, span.1 * CHUNK_MS);
                self.send(json!({"type":"speech_start","utterance":s.turn,"start_ms":start_ms}));
                self.send(json!({"type":"speech_end","utterance":s.turn,
                                 "start_ms":start_ms,"end_ms":end_ms}));
                // As after any speech: if the user goes on, or talks over
                // the first second of the answer, it is the same request.
                s.utt = Some(span.0);
                self.begin(s, pcm);
            }
            Some(yes) => {
                s.agreed = yes.then_some(quiet_since);
                self.send(json!({"type":"transcript","utterance":s.turn,"raw":text,
                                 "answer":if yes { "yes" } else { "no" }}));
            }
        }
    }

    fn begin(self: &Arc<Self>, s: &mut State, pcm: Vec<u8>) {
        if s.acting && s.unclosed.is_none() {
            s.unclosed = s.tool.as_ref().map(|t| t.1.clone());
        }
        let before = s.unclosed.clone();
        s.generation += 1;
        let (ended, done) = watch::channel(());
        let answer = Answer {
            talk: self.clone(),
            generation: s.generation,
            turn: s.turn,
            pcm,
            quiet_since: s.last_loud,
            done,
        };
        let job = async move {
            answer.reply(before).await;
            drop(ended);
        };
        let abort = self.spawn(s, job).abort_handle();
        s.task = Some(Task {
            generation: s.generation,
            abort,
        });
    }

    // --- talking over the voice
    fn read_overlap(self: &Arc<Self>, s: &mut State) {
        let (n, talking) = (s.n, s.talking);
        let Some(o) = s.overlap.as_mut() else {
            return;
        };
        let age = (n - o.fired) * CHUNK_MS;
        if o.asked || talking && (age < o.next || o.resumed) {
            return;
        }
        o.asked = true;
        let (id, talk) = (o.id, self.clone());
        let start = o.start.max(n.saturating_sub(LONGEST));
        // The new part by itself first: it may be "stop".
        let part = s.new_part.map_or(start, |at| at.max(start));
        let whole = (part > start).then(|| s.cut(start));
        let pcm = s.cut(part);
        self.spawn(s, async move {
            let mut text = talk.engine.hear(pcm).await;
            talk.know_who(part, &text).await;
            let new = talk.lock().new;
            let talking = talking || new && !talk.stopped(HOLD_MS).await;
            let mut over = !talking;
            let mut asked = false;
            let stop = match talk.words_over(id, &text) {
                None => false,
                Some(_) if is_stop(&text) || is_opener(&text) && !new => true,
                Some(_) if talking && age < GATE_MAX && (new || length(&text) < ENOUGH) => false,
                // Half sentences do not leave this machine.
                Some(_) if talking && !talk.engine.text_is_local() => false,
                Some(so_far) => {
                    asked = true;
                    let mut ours = false;
                    let part = text.clone();
                    if let Some(whole) = whole {
                        text = talk.engine.hear(whole).await;
                        ours = talk.engine.for_us(&so_far, &text, new).await;
                        if ours {
                            talk.lock().new_part = None; // one request, in two parts
                        }
                    }
                    ours || talk.engine.for_us(&so_far, &part, new).await
                }
            };
            if !stop && over && !is_backchannel(&text) {
                // Not for us, or our own voice: the next sentence may
                // belong to it.
                over = talk.stopped(LET_GO_MS).await;
            }
            talk.decide(id, &text, (stop, asked), age, over);
        });
    }

    /// The conversation as heard so far, when `text`, said over the voice,
    /// is more than a "yeah" or the voice itself caught by the microphone.
    /// None too when that speech was found to be background meanwhile.
    fn words_over(&self, id: u64, text: &str) -> Option<Vec<Value>> {
        let s = self.lock();
        s.overlap.as_ref().filter(|o| o.id == id)?;
        let from = s.chunks.len().saturating_sub(3);
        let said: Vec<&str> = s.chunks[from..].iter().map(|c| c.0.as_str()).collect();
        if is_backchannel(text) || echo(text, &said.join(" ")) {
            return None;
        }
        let mut so_far = s.past().0;
        if let Some(user) = &s.user {
            so_far.push(json!({"role":"user","content":user}));
            so_far.push(json!({"role":"assistant","content":s.said()}));
        }
        Some(so_far)
    }

    /// `text`: what was said over the voice, `age` ms after it started.
    /// `stop`: it was words, and for us; and whether the model was asked.
    /// `over`: they had stopped when it was read.
    fn decide(
        self: &Arc<Self>,
        id: u64,
        text: &str,
        (stop, asked): (bool, bool),
        age: usize,
        over: bool,
    ) {
        let mut guard = self.lock();
        let s = &mut *guard;
        if s.overlap.as_ref().is_none_or(|o| o.id != id) {
            return;
        }
        if stop {
            self.interrupt(s);
            if is_opener(text) {
                s.ours = 0; // what follows it says whether it is for us
            }
        } else if let Some(o) = s.overlap.as_mut() {
            let done = over && !s.talking;
            if (done || age >= GATE_MAX) && !std::mem::replace(&mut o.resumed, true) {
                self.flowing.send_replace(true);
                self.send(json!({"type":"voice_resume","heard":text}));
            }
            (o.asked, o.next) = (false, age + GATE_STEP);
            if done {
                s.ignored = asked.then_some(o.start);
                s.overlap = None;
            }
        }
    }

    fn interrupt(self: &Arc<Self>, s: &mut State) {
        let Some(o) = s.overlap.take() else {
            return;
        };
        // Interrupted before JOIN ms of it were played, the reply came too
        // early: both parts are one turn.
        let early = s
            .answered
            .filter(|_| s.user.is_some() && s.heard() < JOIN_MS as f64);
        if early.is_some() {
            s.forget();
        } else {
            s.cancel();
            s.close_turn();
            s.turn += 1;
        }
        s.ours = s.turn;
        if s.sent <= s.played {
            // Nothing is left to drop, but the client is still turned down.
            self.send(json!({"type":"voice_stop"}));
        }
        self.flush(s);
        // Without what was said to someone else just before.
        let start = s.new_part.take().unwrap_or(o.start);
        s.utt = Some(s.base.max(early.unwrap_or(start)));
        s.partial_at = s.n;
        self.send(json!({"type":"interrupted","utterance":s.turn,"joined":early.is_some()}));
        if !s.talking {
            self.speech_end(s);
        }
    }

    fn flush(&self, s: &mut State) {
        self.flowing.send_replace(true);
        s.flushes += 1;
        if s.sent > s.played {
            s.sent = s.played;
            self.send(json!({"type":"voice_stop"}));
        }
    }
}

/// For the notes and the date in the prompt: what was said in `past`,
/// without the tool calls, the last 20 (as the prototype).
fn said(past: &[Value]) -> Vec<Turn> {
    let said: Vec<Turn> = past
        .iter()
        .filter(|m| m["role"] != "tool")
        .filter_map(|m| {
            let content = m["content"].as_str().filter(|c| !c.is_empty())?;
            Some(Turn {
                user: m["role"] == "user",
                content: content.to_owned(),
            })
        })
        .collect();
    said[said.len().saturating_sub(20)..].to_vec()
}

/// One try at answering a turn.
struct Answer {
    talk: Arc<Talk>,
    generation: u64,
    turn: usize,
    pcm: Vec<u8>,
    /// When the user was last heard before this answer began.
    quiet_since: Instant,
    done: watch::Receiver<()>,
}

impl Answer {
    /// `before`: the answer whose tool was running when the user began
    /// this turn; this one waits for it to end, and then keeps its turn.
    async fn reply(self, before: Option<watch::Receiver<()>>) {
        let (talk, generation, turn) = (self.talk.clone(), self.generation, self.turn);
        if let Some(mut before) = before {
            let _ = before.changed().await;
            let mut s = talk.lock();
            if s.unclosed.is_some() {
                s.close_turn();
            }
        }
        let commit = Arc::new(Commit {
            ready: Mutex::new(self.quiet_since + Duration::from_millis(HOLD_MS)),
            shown: Mutex::default(),
            finished: watch::channel(false).0,
            out: talk.out.clone(),
        });
        let (clauses, queue) = mpsc::channel(CLAUSES);
        let ((past, carried), speaker) = {
            let mut s = talk.lock();
            s.acted = false;
            s.answered = None;
            s.noted = false;
            let voice = speak(talk.clone(), generation, queue, commit.clone());
            (s.past(), talk.spawn(&mut s, voice))
        };
        let history = said(&past);
        let _ending = Ending {
            talk: talk.clone(),
            generation,
            speaker: speaker.abort_handle(),
        };
        let mut answering = Answering {
            talk: talk.clone(),
            generation,
            turn,
            loudness: loudness(&self.pcm),
            quiet_since: self.quiet_since,
            done: self.done.clone(),
            history,
            past,
            carried,
            order: Vec::new(),
            commit: commit.clone(),
            clauses,
            buffer: String::new(),
            first: true,
        };
        let outcome = talk.engine.answer(turn, &self.pcm, &mut answering).await;
        let failed = |code: &str, message: &str| {
            let mut s = talk.lock();
            if s.turn == turn {
                s.utt = None; // not what the user began to say meanwhile
            }
            talk.send(json!({"type":"error","utterance":turn,
                             "error":{"code":code,"message":message,"retryable":true}}));
        };
        match outcome {
            Ok(Ok(result)) if result["raw"].as_str().is_some_and(|raw| !raw.is_empty()) => {
                answering.say(false).await;
                let _ = answering.clauses.send(None).await;
                commit
                    .show(json!({"type":"final","utterance":turn,"result":result}))
                    .await;
                commit.commit().await;
                let current = talk.lock().generation == generation;
                if current && !matches!(speaker.await, Ok(true)) {
                    // One answer failed; the conversation goes on.
                    failed("tts_failed", "The answer could not be spoken.");
                }
            }
            Ok(Err(Failure::Recognition(code))) => failed(code, "Recognition failed."),
            _ => {
                let mut s = talk.lock();
                if s.generation == generation {
                    if s.turn == turn {
                        s.utt = None;
                    }
                    talk.send(json!({"type":"speech_dropped","utterance":turn}));
                }
            }
        }
    }
}

/// An answer while it is recognised and written: where `process` sends
/// what it hears and writes (`Waiter::Talk`).
pub(crate) struct Answering {
    talk: Arc<Talk>,
    generation: u64,
    turn: usize,
    loudness: f64,
    quiet_since: Instant,
    done: watch::Receiver<()>,
    /// The conversation before this turn, for the text model: what was
    /// said, and all of it as messages.
    history: Vec<Turn>,
    past: Vec<Value>,
    carried: bool,
    /// The names of what the action about to be asked is given, in order.
    order: Vec<String>,
    commit: Arc<Commit>,
    /// The answer in pieces for the voice; `None` ends it.
    clauses: mpsc::Sender<Option<String>>,
    /// The answer written so far that is not yet a whole clause.
    buffer: String,
    first: bool,
}

impl Answering {
    pub(super) fn history(&self) -> &[Turn] {
        &self.history
    }

    pub(super) fn spoken(&self) -> respond::Spoken {
        respond::Spoken {
            finished: self.commit.finished.subscribe(),
            past: self.past.clone(),
            carried: self.carried,
        }
    }

    /// Queues the clauses that are whole; at the end of the text
    /// (`more` false), what is left too. Waits while CLAUSES of them wait
    /// for the voice.
    async fn say(&mut self, more: bool) {
        while let (Some(clause), rest) = split_clause(&self.buffer, self.first) {
            let _ = self.clauses.send(Some(clause)).await;
            (self.buffer, self.first) = (rest, false);
        }
        let rest = self.buffer.trim().to_owned();
        if !more && !rest.is_empty() {
            let _ = self.clauses.send(Some(rest)).await;
            self.buffer.clear();
        }
    }

    /// What the recognizer heard. `Err` when there is nothing to answer.
    pub(super) async fn transcript(&mut self, raw: &str, language: &str) -> Result<()> {
        if !spoken(raw) {
            return Err(NOTHING);
        }
        // "Yes." ... "Go ahead.": said twice, not a new request.
        let agreed = self.talk.lock().agreed;
        if agreed.is_some_and(|at| self.quiet_since.saturating_duration_since(at) < AGREED)
            && respond::yes_or_no(raw) == Some(true)
        {
            return Err(NOTHING);
        }
        // Said to us, to someone else in the room, or by no person at all?
        let from = self.talk.lock().utt;
        if let Some(from) = from {
            self.talk.know_who(from, raw).await;
        }
        let (ours, new) = {
            let s = self.talk.lock();
            (s.ours == self.turn, s.new)
        };
        let engine = &self.talk.engine;
        let part = self.talk.lock().new_part;
        let quick = |text: &str| is_stop(text) || is_opener(text);
        let mut ours = ours || part.is_none() && quick(raw);
        if !ours {
            ours = engine.for_us(&self.past, raw, new).await;
        }
        if let Some(part) = part.filter(|_| !ours) {
            let pcm = self.talk.lock().cut(part);
            let text = engine.hear(pcm).await;
            if quick(&text) || spoken(&text) && engine.for_us(&self.past, &text, new).await {
                // Answered without what was said to someone else before it.
                let mut s = self.talk.lock();
                if s.generation == self.generation {
                    (s.utt, s.new_part, s.ours) = (Some(part), None, self.turn);
                    let pcm = s.cut(part);
                    self.talk.begin(&mut s, pcm);
                }
                return Err(NOTHING);
            }
        }
        if !ours {
            // Until then this turn is open: if the user goes on, `speech_start`
            // drops this answer, and both parts are heard as one.
            self.talk.stopped(LET_GO_MS).await;
            let mut s = self.talk.lock();
            if s.generation == self.generation {
                s.ignored = from;
            }
            return Err(NOTHING);
        }
        if sounds_unfinished(raw) {
            *self.commit.ready.lock().unwrap() =
                self.quiet_since + Duration::from_millis(HOLD_LONG_MS);
        }
        {
            let mut s = self.talk.lock();
            s.user = Some(raw.to_owned());
            s.trace.clear();
            s.chunks.clear();
            s.start = s.sent;
            // Whoever talks to us is one of the people from now on.
            if s.turn == self.turn {
                s.takes_over = s.takes_over_at(self.loudness);
                s.loudness = Some(self.loudness);
                s.welcome = s.begun;
                s.join();
            }
        }
        let event =
            json!({"type":"transcript","utterance":self.turn,"raw":raw,"language":language});
        self.commit.show(event).await;
        Ok(())
    }

    /// An event of the answer being written.
    pub(super) async fn event(&mut self, kind: &'static str, data: Value) {
        let mut event = json!({"type":kind,"utterance":self.turn});
        if let (Some(out), Value::Object(fields)) = (event.as_object_mut(), &data) {
            out.extend(fields.clone());
        }
        match kind {
            "delta" => {
                self.talk.lock().acting = false;
                self.buffer += data["text"].as_str().unwrap_or_default();
                self.commit.show(event).await;
                self.say(true).await;
            }
            // An action, or a question about one, follows: only once the
            // user has finished.
            "hold" => {
                self.order = serde_json::from_value(data["order"].clone()).unwrap_or_default();
                self.say(false).await;
                self.commit.commit().await;
            }
            "tool_done" => self.talk.send(event),
            "private" => {
                let mut s = self.talk.lock();
                if s.generation == self.generation {
                    s.noted = true;
                }
            }
            "trace" => {
                let rounds = data["messages"].as_array().cloned().unwrap_or_default();
                self.talk.lock().trace = rounds;
            }
            _ => {
                let talk = self.talk.clone();
                let asked = {
                    let mut s = talk.lock();
                    // Never joined with what comes next, which would ask
                    // for the action again. But what the user began to say
                    // while an earlier tool of this answer ran is the next
                    // turn's, and stays.
                    if s.turn == self.turn {
                        s.utt = None;
                    }
                    if kind == "tool" {
                        s.acting = true;
                        s.acted = true;
                        s.tool = Some((self.generation, self.done.clone()));
                        let (generation, sent) = (self.generation, s.sent);
                        let (talk, clauses) = (talk.clone(), self.clauses.clone());
                        // A tool that takes a while: say so, once, rather
                        // than leave the user in silence.
                        self.talk.spawn(&mut s, async move {
                            sleep(WAIT).await;
                            let s = talk.lock();
                            if s.acting && s.generation == generation && s.sent == sent {
                                let zh = s.user.as_deref().is_some_and(chinese);
                                let _ = clauses.try_send(Some(LOOKING[usize::from(zh)].to_owned()));
                            }
                        });
                        None
                    } else {
                        // Asked aloud, with what the action is given, so a
                        // yes is to something the user heard.
                        s.asking = data["id"].as_str().map(str::to_owned);
                        s.question = question(&data, &self.order);
                        Some(s.question.clone())
                    }
                };
                if let Some(asked) = asked {
                    let _ = self.clauses.send(Some(asked)).await;
                }
                self.talk.send(event);
            }
        }
    }
}

/// The voice of one answer: speaks its clauses as they come. False when
/// the speech model failed.
async fn speak(
    talk: Arc<Talk>,
    generation: u64,
    mut clauses: mpsc::Receiver<Option<String>>,
    commit: Arc<Commit>,
) -> bool {
    let mut flowing = talk.flowing.subscribe();
    let mut voiced = false;
    while let Some(Some(clause)) = clauses.recv().await {
        let text = speakable(&clause);
        let flushes = {
            let s = talk.lock();
            if bare(&text).is_empty() || s.hushed == Some(generation) {
                continue;
            }
            s.flushes
        };
        let aside = LOOKING.contains(&clause.as_str());
        let Some(mut voice) = talk.engine.voice(&text).await else {
            return false;
        };
        let (mut said, mut any) = (false, false);
        loop {
            let pcm = match voice.next().await {
                Ok(Some(pcm)) => pcm,
                // A voice that ends without a sound has failed.
                Ok(None) if !any => return false,
                Ok(None) => break,
                Err(()) => return false,
            };
            any = true;
            commit.commit().await;
            if flowing.wait_for(|on| *on).await.is_err() {
                return true;
            }
            // The voice is made faster than it is played and sent: it
            // waits here when the client falls behind.
            let room = talk.out.room(pcm.len()).await;
            let mut s = talk.lock();
            if s.generation != generation {
                return true;
            }
            if s.flushes != flushes {
                break; // the user spoke over this clause
            }
            if !said {
                // The words, as the voice starts on them: a client can
                // show what is said, when it is said.
                said = true;
                let mut event = json!({"type":"say","utterance":s.turn,"text":text});
                if aside {
                    event["aside"] = json!(true);
                }
                talk.send(event);
            }
            if let Some(utt) = s.utt.filter(|_| !voiced) {
                // The turn is answered: what comes next is a new one.
                s.answered = Some(utt);
                s.utt = None;
            }
            voiced = true;
            let samples = (pcm.len() / 2) as u64;
            if aside {
                s.start += samples; // not part of the answer, so not remembered
            } else if let Some(last) = s.chunks.last_mut().filter(|c| c.0 == text) {
                last.1 += samples;
            } else {
                s.chunks.push((text.clone(), samples));
            }
            s.sent += samples;
            talk.out.voice(pcm, room);
        }
    }
    true
}

/// For as long as the conversation lasts (the prototype's `stay_warm`).
async fn stay_warm(talk: Arc<Talk>) {
    let past = talk.lock().past().0;
    talk.engine.prime(past).await;
    loop {
        sleep(Duration::from_secs(5)).await;
        let quiet = {
            let s = talk.lock();
            !s.busy() && !s.talking
        };
        if quiet {
            talk.engine.keep_warm();
        }
    }
}

/// The rest of a listen session with `talk` on.
pub(super) async fn converse(ws: &mut WebSocket, worker: &Worker, options: Options) -> Result<()> {
    let id = options.id.clone();
    let (queue, mut outgoing) = mpsc::channel(QUEUED);
    let behind = Arc::new(Notify::new());
    // Without it a talk goes by the words alone.
    let labeller = if diarizer::available() {
        Labeller::open().await.ok()
    } else {
        None
    };
    let talk = Arc::new(Talk {
        labeller,
        out: Out {
            queue,
            voice: Arc::new(Semaphore::new(VOICE_QUEUED)),
            behind: behind.clone(),
        },
        flowing: watch::channel(true).0,
        state: Mutex::new(State::new(&options.history)),
        engine: Engine::new(worker, options),
    });
    let closing = Closing(talk.clone());
    if talk.engine.warms() {
        let warming = stay_warm(talk.clone());
        talk.spawn(&mut talk.lock(), warming);
    }
    event(
        ws,
        json!({"type":"ready","request_id":id,
               "voice":{"encoding":"pcm_s16le","sample_rate":RATE,"channels":1}}),
    )
    .await?;
    let (mut detector, mut heard) = (Silero::new(), Vec::new());
    let mut until = Instant::now() + IDLE;
    loop {
        let received = tokio::select! {
            Some((message, room)) = outgoing.recv() => {
                send(ws, message).await?;
                // The voice may queue as much again as the socket took.
                drop(room);
                continue;
            }
            // The client reads too slowly to keep the session.
            () = behind.notified() => return Err(DISCONNECTED),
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
                while heard.len() >= CHUNK {
                    let rest = heard.split_off(CHUNK);
                    let probability = detector.probability(&heard);
                    talk.feed(std::mem::replace(&mut heard, rest), probability);
                }
                continue;
            }
            frame => control(frame)?,
        };
        match message["type"].as_str() {
            Some("played") if message["ms"].is_number() => {
                let mut s = talk.lock();
                let ms = message["ms"].as_f64().unwrap_or(0.0);
                let samples = (ms * RATE as f64 / 1000.0).round() as u64;
                s.played = s.sent.min(s.played.max(samples));
            }
            Some("confirm") => respond::take_answer(&message),
            // The Stop button: another session's or request's task, as no
            // task runs inside a talk.
            Some("task_stop") => {
                crate::desktop::stop_task();
            }
            Some("reset") => {
                let mut s = talk.lock();
                // An answer under way must not bring back what is forgotten
                // now: it is dropped. A tool that runs is not cut off, but
                // its turn is not kept.
                if !s.acting {
                    s.cancel();
                    s.utt = None;
                }
                s.unclosed = None;
                (s.ignored, s.new_part) = (None, None);
                s.history.clear();
                s.user = None;
                s.trace.clear();
                s.chunks.clear();
                talk.send(json!({"type":"reset"}));
            }
            // At once: what still waits for the socket is dropped.
            Some("stop") => {
                drop(closing);
                return Ok(());
            }
            _ => return Err(BAD),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_conversation_loses_its_older_half_from_a_question_on() {
        let mut s = State::new(&[]);
        for i in 0..21 {
            s.user = Some(format!("question {i}"));
            s.chunks = vec![("One two three four.".into(), 2 * RATE)];
            (s.start, s.played) = (s.sent, s.sent + RATE);
            s.sent += 2 * RATE;
            s.close_turn();
        }
        // 42 turns were too many: the first 10 exchanges went at once.
        assert_eq!(s.history.len(), 22);
        assert_eq!(
            (
                s.history[0]["role"] == "user",
                s.history[0]["content"].as_str().unwrap()
            ),
            (true, "question 10")
        );
        // Half of each answer was played, so half of it is remembered.
        assert_eq!(
            (
                s.history[1]["role"] == "user",
                s.history[1]["content"].as_str().unwrap()
            ),
            (false, "One two")
        );
        // An answer nobody heard a word of, and one that was an action.
        s.user = Some("stop".into());
        s.close_turn();
        assert_eq!(s.history.last().unwrap()["content"], "...");
        (s.user, s.acted) = (Some("do it".into()), true);
        s.close_turn();
        assert_eq!(s.history.last().unwrap()["content"], "Done.");
    }
}
