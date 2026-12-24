// Talking with the Agent (Labs until Converse): `talk: true` on a listen
// session in respond mode. The answers are spoken, and the user can talk
// over them. Ported from the Python prototype's `Talk` and `converse`.
//
// The host thinks ahead: it starts on the answer after THINK ms of quiet,
// but shows, speaks or does nothing before HOLD ms of quiet, so a user who
// only paused is not cut off, and no tool runs for half a request.
//
// As in Python, each answer, the voice and each recognition of what was
// said over the voice is a task of its own; they share `State`, which no
// task holds across a wait. Everything for the client goes through one
// queue, in the order it was decided. The tasks end with the session.
//
// Not ported yet: the tone of voice, and computer use beside the
// conversation.
use super::{
    BAD, Failure, IDLE, MAX_FRAME, Options, Result, Waiter, control, event, frame,
    segment::{END_PROB, ONSET, START_PROB},
    send,
    silero::Silero,
};
use crate::{
    noise,
    polish::chinese,
    respond::{self, Turn},
    talk::{
        HOLD_LONG_MS, HOLD_MS, JOIN_MS, THINK_MS, bare, echo, for_voice, heard_text,
        is_backchannel, question, quiet_start, sounds_unfinished, speakable, split_clause,
    },
    worker::Worker,
};
use axum::extract::ws::{Message, WebSocket};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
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
const RATE: f64 = 24000.0;
/// Milliseconds after the user talks over the voice at which the words are
/// read: first, then how often, and when the voice goes on regardless.
const GATE: usize = 500;
const GATE_STEP: usize = 300;
const GATE_MAX: usize = 3000;
/// A tool may take this long in silence before the voice says it is looking.
const WAIT: Duration = Duration::from_millis(200);
/// Characters of conversation kept for the text model.
const LONGEST_PAST: usize = 6000;
const LOOKING: [&str; 2] = ["One moment.", "请稍等。"];
/// After a yes to an action, another one this soon means the same.
const AGREED: Duration = Duration::from_secs(4);
/// The recognizer heard no words: there is nothing to answer.
const NOTHING: &str = "nothing";
/// The voices the speech model is told by name; others go without a hint.
const VOICES: [(&str, &str); 10] = [
    ("en", "English"),
    ("zh", "Chinese"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("de", "German"),
    ("fr", "French"),
    ("ru", "Russian"),
    ("pt", "Portuguese"),
    ("es", "Spanish"),
    ("it", "Italian"),
];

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
    generation: u64,
    task: Option<Task>,
    /// A tool is running (what the user says waits for it); one ran in
    /// this turn.
    acting: bool,
    acted: bool,
    /// The answer whose tool runs, and when it has ended.
    tool: Option<(u64, watch::Receiver<()>)>,
    /// The answer not to speak, and how often the voice was thrown away.
    hushed: Option<u64>,
    flushes: u64,
    /// The action this conversation was last asked to confirm, the answer
    /// to it being heard, and when the last yes ended.
    asking: Option<String>,
    judging: Option<AbortHandle>,
    agreed: Option<Instant>,
    /// What the user asked in this turn, its tool calls and their results
    /// (as messages), and what the voice has said of the answer: (text,
    /// milliseconds of audio).
    user: Option<String>,
    trace: Vec<Value>,
    chunks: Vec<(String, f64)>,
    /// Milliseconds of voice over the whole session: sent, where this
    /// reply began, and played (the client says).
    sent: f64,
    start: f64,
    played: f64,
    overlap: Option<Overlap>,
    overlaps: u64,
    partial_at: usize,
    partial: Option<AbortHandle>,
    /// Every task of this conversation, ended with it.
    jobs: Vec<AbortHandle>,
}

impl State {
    fn new(history: &[Turn]) -> Self {
        Self {
            history: history
                .iter()
                .map(|t| json!({"role":if t.user { "user" } else { "assistant" },"content":t.content}))
                .collect(),
            asking: None,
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
            generation: 0,
            task: None,
            acting: false,
            acted: false,
            tool: None,
            hushed: None,
            flushes: 0,
            user: None,
            chunks: Vec::new(),
            sent: 0.0,
            start: 0.0,
            played: 0.0,
            overlap: None,
            overlaps: 0,
            partial_at: 0,
            partial: None,
            jobs: Vec::new(),
        }
    }

    fn audible(&self) -> bool {
        self.sent - self.played > 30.0
    }

    fn busy(&self) -> bool {
        self.task.as_ref().is_some_and(|t| !t.abort.is_finished())
    }

    /// The action waiting for the user's answer, if one is.
    fn confirming(&self) -> Option<String> {
        self.asking.clone().filter(|id| respond::waiting(id))
    }

    fn cut(&self, start: usize) -> Vec<u8> {
        self.audio
            .iter()
            .skip(start.saturating_sub(self.base))
            .flatten()
            .copied()
            .collect()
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
        self.user = None;
        self.chunks.clear();
    }

    /// Keeps the last exchange, the answer only as far as the user heard it.
    fn close_turn(&mut self) {
        let Some(user) = self.user.take() else {
            return;
        };
        let heard: Vec<(&str, f64)> = self
            .chunks
            .iter()
            .map(|(t, ms)| (t.as_str(), *ms))
            .collect();
        let mut said = heard_text(&heard, self.played - self.start);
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

/// When an answer may be shown, spoken and acted on: HOLD ms after the user
/// went quiet (longer when the words sound unfinished). What is ready
/// before then is held; if the user goes on talking, it is never shown.
struct Commit {
    ready: Mutex<Instant>,
    /// Whether it is open, and the events held until it is.
    shown: Mutex<(bool, Vec<Value>)>,
    /// True once open: an action waits for it (`respond::Ask::spoken`).
    finished: watch::Sender<bool>,
    out: mpsc::UnboundedSender<Message>,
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
                let _ = self.out.send(Message::Text(event.to_string().into()));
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
        let _ = self.out.send(Message::Text(event.to_string().into()));
    }
}

/// One conversation.
struct Talk {
    worker: Worker,
    options: Options,
    out: mpsc::UnboundedSender<Message>,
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

/// What Python's `reply` does in its `finally`, also when the answer is
/// cancelled: its tool no longer runs, and its voice stops.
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
        let _ = self.out.send(Message::Text(event.to_string().into()));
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

    /// What was said in `pcm`, as a transcription: without coughs, then
    /// with the shortcuts. Empty when nothing was, or recognition failed.
    async fn transcribe(&self, pcm: Vec<u8>) -> String {
        if pcm.iter().all(|&b| b == 0) {
            return String::new();
        }
        let options = &self.options;
        let prompt = options.dictionary.prompt();
        let heard = self
            .worker
            .recognize(&pcm, options.fast, prompt.as_deref(), &options.language)
            .await;
        match heard {
            Ok((raw, _)) => options.replacements.apply(&noise::without_noise(&raw)),
            Err(_) => String::new(),
        }
    }

    // --- the microphone
    fn feed(self: &Arc<Self>, chunk: Vec<u8>, probability: f32) {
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
            self.speech_start(s);
        } else if s.talking && s.quiet * CHUNK_MS >= THINK_MS as usize {
            s.talking = false;
            self.speech_end(s);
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
                let text = talk.transcribe(pcm).await;
                let s = talk.lock();
                if !text.is_empty() && s.utt == Some(utt) && s.talking {
                    talk.send(json!({"type":"partial","utterance":turn,"text":text}));
                }
            };
            s.partial = Some(self.spawn(s, job).abort_handle());
        }
    }

    fn speech_start(self: &Arc<Self>, s: &mut State) {
        let start = s.base.max(s.n.saturating_sub(PRE_ROLL));
        if s.confirming().is_some() {
            // The answer to "Shall I go ahead?", not an interruption.
            self.flush(s);
            if let Some(judging) = s.judging.take() {
                judging.abort(); // "Yes," ... "but only this once": one answer
            }
            s.utt = Some(s.utt.map_or(start, |utt| s.base.max(utt)));
        } else if s.audible() && !s.acting {
            // Over the voice: silent at once, then the words decide.
            if s.overlap.is_none() {
                self.flowing.send_replace(false);
                s.overlaps += 1;
                s.overlap = Some(Overlap {
                    id: s.overlaps,
                    start,
                    fired: s.n,
                    next: GATE,
                    asked: false,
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
            if s.utt.is_none() {
                s.utt = Some(start);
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
            s.utt = Some(start);
            s.turn += 1;
        }
        s.partial_at = s.n;
        let start_ms = s.utt.unwrap_or(start) * CHUNK_MS;
        self.send(json!({"type":"speech_start","utterance":s.turn,"start_ms":start_ms}));
    }

    fn speech_end(self: &Arc<Self>, s: &mut State) {
        let Some(utt) = s.utt.filter(|_| s.overlap.is_none()) else {
            return;
        };
        let pcm = s.cut(utt);
        if let Some(id) = s.confirming() {
            let job = self.clone().judge(id, pcm, s.last_loud);
            s.judging = Some(self.spawn(s, job).abort_handle());
            return;
        }
        self.send(json!({"type":"speech_end","utterance":s.turn,
                         "start_ms":utt * CHUNK_MS,"end_ms":s.n * CHUNK_MS}));
        self.begin(s, pcm);
    }

    /// What the user said while the action `id` waits for their answer: a
    /// yes or no answers it; anything else declines it and is a new turn.
    async fn judge(self: Arc<Self>, id: String, pcm: Vec<u8>, quiet_since: Instant) {
        let text = self.transcribe(pcm.clone()).await;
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
        let said = respond::yes_or_no(&text);
        respond::resolve(&id, said == Some(true));
        match said {
            None => {
                s.forget();
                s.turn += 1;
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
        let before = s.tool.as_ref().filter(|_| s.acting).map(|t| t.1.clone());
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
        if o.asked || (age < o.next && talking) {
            return;
        }
        o.asked = true;
        let (id, start, talk) = (o.id, o.start, self.clone());
        let pcm = s.cut(start);
        self.spawn(s, async move {
            let text = talk.transcribe(pcm).await;
            talk.decide(id, &text, age, !talking);
        });
    }

    /// `text`: what the user said over the voice, `age` ms after starting.
    /// `over`: they had stopped when it was read.
    fn decide(self: &Arc<Self>, id: u64, text: &str, age: usize, over: bool) {
        let mut guard = self.lock();
        let s = &mut *guard;
        if s.overlap.as_ref().is_none_or(|o| o.id != id) {
            return;
        }
        let from = s.chunks.len().saturating_sub(3);
        let said: Vec<&str> = s.chunks[from..].iter().map(|c| c.0.as_str()).collect();
        // The microphone may have caught the voice itself.
        let own = echo(text, &said.join(" "));
        if !is_backchannel(text) && !own {
            self.interrupt(s);
        } else if (over && !s.talking) || age >= GATE_MAX {
            s.overlap = None;
            self.flowing.send_replace(true);
            self.send(json!({"type":"voice_resume","heard":text}));
        } else if let Some(o) = s.overlap.as_mut() {
            o.asked = false;
            o.next = age + GATE_STEP;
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
            .filter(|_| s.user.is_some() && s.played - s.start < JOIN_MS as f64);
        if early.is_some() {
            s.forget();
        } else {
            s.cancel();
            s.close_turn();
            s.turn += 1;
        }
        self.flush(s);
        s.utt = Some(s.base.max(early.unwrap_or(o.start)));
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
    /// `before`: the answer whose tool is still running; this one waits
    /// for it.
    async fn reply(self, before: Option<watch::Receiver<()>>) {
        let (talk, generation, turn) = (self.talk.clone(), self.generation, self.turn);
        if let Some(mut before) = before {
            let _ = before.changed().await;
            talk.lock().close_turn();
        }
        let commit = Arc::new(Commit {
            ready: Mutex::new(self.quiet_since + Duration::from_millis(HOLD_MS)),
            shown: Mutex::default(),
            finished: watch::channel(false).0,
            out: talk.out.clone(),
        });
        let (clauses, queue) = mpsc::unbounded_channel();
        let (past, speaker) = {
            let mut s = talk.lock();
            s.acted = false;
            s.answered = None;
            let voice = speak(talk.clone(), generation, queue, commit.clone());
            (s.history.clone(), talk.spawn(&mut s, voice))
        };
        // As Python: what was said, without the tool calls, the last 20.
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
        let history = said[said.len().saturating_sub(20)..].to_vec();
        let _ending = Ending {
            talk: talk.clone(),
            generation,
            speaker: speaker.abort_handle(),
        };
        let mut answering = Answering {
            talk: talk.clone(),
            generation,
            turn,
            quiet_since: self.quiet_since,
            done: self.done.clone(),
            history,
            past,
            order: Vec::new(),
            commit: commit.clone(),
            clauses,
            buffer: String::new(),
            first: true,
        };
        let outcome = super::process(
            &mut Waiter::Talk(&mut answering),
            &talk.worker,
            turn,
            &self.pcm,
            &talk.options,
        )
        .await;
        let failed = |code: &str, message: &str| {
            talk.lock().utt = None;
            talk.send(json!({"type":"error","utterance":turn,
                             "error":{"code":code,"message":message,"retryable":true}}));
        };
        match outcome {
            Ok(Ok(result)) if result["raw"].as_str().is_some_and(|raw| !raw.is_empty()) => {
                answering.say(false);
                let _ = answering.clauses.send(None);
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
                    s.utt = None;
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
    quiet_since: Instant,
    done: watch::Receiver<()>,
    /// The conversation before this turn, for the text model: what was
    /// said, and all of it as messages.
    history: Vec<Turn>,
    past: Vec<Value>,
    /// The names of what the action about to be asked is given, in order.
    order: Vec<String>,
    commit: Arc<Commit>,
    /// The answer in pieces for the voice; `None` ends it.
    clauses: mpsc::UnboundedSender<Option<String>>,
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
        }
    }

    /// Queues the clauses that are whole; at the end of the text
    /// (`more` false), what is left too.
    fn say(&mut self, more: bool) {
        while let (Some(clause), rest) = split_clause(&self.buffer, self.first) {
            let _ = self.clauses.send(Some(clause));
            (self.buffer, self.first) = (rest, false);
        }
        let rest = self.buffer.trim();
        if !more && !rest.is_empty() {
            let _ = self.clauses.send(Some(rest.to_owned()));
            self.buffer.clear();
        }
    }

    /// What the recognizer heard. `Err` when there is nothing to answer.
    pub(super) async fn transcript(&mut self, raw: &str, language: &str) -> Result<()> {
        let words = bare(raw);
        if words.is_empty() || ["um", "uh", "er", "呃", "嗯"].contains(&words.as_str()) {
            return Err(NOTHING);
        }
        // "Yes." ... "Go ahead.": said twice, not a new request.
        let agreed = self.talk.lock().agreed;
        if agreed.is_some_and(|at| self.quiet_since.saturating_duration_since(at) < AGREED)
            && respond::yes_or_no(raw) == Some(true)
        {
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
                self.say(true);
            }
            // An action, or a question about one, follows: only once the
            // user has finished.
            "hold" => {
                self.order = serde_json::from_value(data["order"].clone()).unwrap_or_default();
                self.say(false);
                self.commit.commit().await;
            }
            "tool_done" => self.talk.send(event),
            "trace" => {
                let rounds = data["messages"].as_array().cloned().unwrap_or_default();
                self.talk.lock().trace = rounds;
            }
            _ => {
                let talk = self.talk.clone();
                let mut s = talk.lock();
                // Never joined with what comes next, which would ask for
                // the action again.
                s.utt = None;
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
                            let _ = clauses.send(Some(LOOKING[usize::from(zh)].to_owned()));
                        }
                    });
                } else {
                    // Asked aloud, with what the action is given, so a yes
                    // is to something the user heard.
                    s.asking = data["id"].as_str().map(str::to_owned);
                    let _ = self.clauses.send(Some(question(&data, &self.order)));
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
    mut clauses: mpsc::UnboundedReceiver<Option<String>>,
    commit: Arc<Commit>,
) -> bool {
    let language = talk.options.output_language.and_then(|code| {
        let code = code.split('-').next().unwrap_or(code).to_lowercase();
        VOICES.iter().find(|v| v.0 == code).map(|v| v.1)
    });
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
        let Some(mut voice) = talk.worker.speak(&for_voice(&text), "", language).await else {
            return false;
        };
        // The voice starts most clauses with up to 0.45 s of silence.
        let (mut lead, mut said, mut odd) = (true, false, Vec::new());
        loop {
            let mut pcm = match voice.chunk().await {
                Ok(Some(piece)) => [odd.as_slice(), &piece].concat(),
                Ok(None) => break,
                Err(_) => return false,
            };
            // Half a sample, when a network piece ends inside one.
            odd = pcm.split_off(pcm.len() - pcm.len() % 2);
            if lead {
                pcm.drain(..quiet_start(&pcm));
            }
            if pcm.is_empty() {
                continue;
            }
            lead = false;
            commit.commit().await;
            if flowing.wait_for(|on| *on).await.is_err() {
                return true;
            }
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
            let ms = pcm.len() as f64 / 2.0 / RATE * 1000.0;
            if aside {
                s.start += ms; // not part of the answer, so not remembered
            } else if let Some(last) = s.chunks.last_mut().filter(|c| c.0 == text) {
                last.1 += ms;
            } else {
                s.chunks.push((text.clone(), ms));
            }
            s.sent += ms;
            let _ = talk.out.send(Message::Binary(pcm.into()));
        }
    }
    true
}

/// Python's `stay_warm`, for as long as the conversation lasts.
async fn stay_warm(talk: Arc<Talk>) {
    // The model reads its instructions and tools now, not after the user's
    // first question (1.4 s with tools). The answer is thrown away, and
    // nothing can be done for it: what an action waits for never comes.
    let mut hello = talk.options.ask("Hello", &[]);
    hello.spoken = Some(respond::Spoken {
        finished: watch::channel(false).1,
        past: talk.lock().history.clone(),
    });
    respond::respond(&talk.worker, &hello, &[], None).await;
    loop {
        sleep(Duration::from_secs(5)).await;
        let quiet = {
            let s = talk.lock();
            !s.busy() && !s.talking
        };
        if quiet {
            talk.worker.keep_warm();
        }
    }
}

/// The rest of a listen session with `talk` on.
pub(super) async fn converse(
    ws: &mut WebSocket,
    worker: &Worker,
    mut options: Options,
) -> Result<()> {
    // As Python: a talk uses the fast speech model whenever there is one.
    options.fast = worker.has_fast();
    let id = options.id.clone();
    let (out, mut outgoing) = mpsc::unbounded_channel();
    let talk = Arc::new(Talk {
        worker: worker.clone(),
        out,
        flowing: watch::channel(true).0,
        state: Mutex::new(State::new(&options.history)),
        options,
    });
    let closing = Closing(talk.clone());
    if worker.warms() {
        let warming = stay_warm(talk.clone());
        talk.spawn(&mut talk.lock(), warming);
    }
    event(
        ws,
        json!({"type":"ready","request_id":id,
               "voice":{"encoding":"pcm_s16le","sample_rate":RATE as u32,"channels":1}}),
    )
    .await?;
    let (mut detector, mut heard) = (Silero::new(), Vec::new());
    let mut until = Instant::now() + IDLE;
    loop {
        let received = tokio::select! {
            Some(message) = outgoing.recv() => {
                send(ws, message).await?;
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
                s.played = s.sent.min(s.played.max(ms));
            }
            Some("confirm") => {
                if let Some(id) = message["id"].as_str() {
                    respond::resolve(id, message["approve"] == true);
                }
            }
            Some("reset") => {
                let mut s = talk.lock();
                s.history.clear();
                s.user = None;
                s.trace.clear();
                s.chunks.clear();
                talk.send(json!({"type":"reset"}));
            }
            Some("stop") => {
                drop(closing);
                // What was decided before the stop still goes out. A task
                // may hold the queue open a moment longer, so not `recv`.
                while let Ok(message) = outgoing.try_recv() {
                    send(ws, message).await?;
                }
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
            s.chunks = vec![("One two three four.".into(), 2000.0)];
            (s.start, s.played) = (s.sent, s.sent + 1000.0);
            s.sent += 2000.0;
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
