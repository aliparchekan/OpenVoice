mod converse;
mod segment;
pub(crate) mod silero;
use crate::{
    context::{self, Context, Style},
    diarizer::{self, Labeller, Pending},
    dictionary::Dictionary,
    noise, polish,
    replacements::Replacements,
    respond::{self, Turn},
    summary, translate,
    worker::Worker,
};
use axum::{
    extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
    response::Response,
};
use segment::{Boundary, Model, Press, Segmenter};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::{
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Semaphore, mpsc},
    time::{Instant, timeout, timeout_at},
};

// As Python (QUEUED_UTTERANCES): with this many utterances waiting for
// recognition, the session stops reading the socket until recognition
// catches up (backpressure); the client's sends then wait. Nothing is
// dropped and the session goes on.
const QUEUED: usize = 4;
// But not while the Agent answers: that can act on the Mac for minutes, and
// a Stop or an answer to its question must not wait behind the audio. Then
// the session reads on, and holds what is not for the Agent until there is
// room: at most a minute of audio, later audio is dropped.
const HELD: usize = 60 * 32_000;
const HELD_FRAMES: usize = 10_000;
// As Python: a session lasts as long as the client keeps sending; only 30 s
// without a frame ends it. Memory stays bounded: one utterance holds at most
// the audio limit, and at most QUEUED wait for recognition, plus what the
// last message read finished.
const IDLE: Duration = Duration::from_secs(30);
const MAX_FRAME: usize = 64000;
// The start message carries the options, a dictionary of up to 500 terms
// included: up to 1 MiB, as /v1/dictate's options. Other controls stay small.
const MAX_START: usize = 1 << 20;
const MAX_CONTROL: usize = 4096;
// About 0.6 s of new utterance audio between live partials, as in Python.
const PARTIAL_BYTES: usize = 19200;
const BAD: &str = "bad_request";
const UNSUPPORTED: &str = "unsupported_option";
const DISCONNECTED: &str = "disconnected";
const SPEAK_OFF: &str = "speak_off";
pub(crate) const INTERNAL: &str = "internal";
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone)]
pub struct Sessions {
    slots: Arc<Semaphore>,
    worker: Option<Worker>,
}

impl Sessions {
    pub fn new(worker: Option<Worker>) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(4)),
            worker,
        }
    }

    pub fn upgrade(self, ws: WebSocketUpgrade, denied: Option<&'static str>) -> Response {
        ws.max_frame_size(MAX_START)
            .max_message_size(MAX_START)
            .on_upgrade(move |mut socket| async move {
                if let Some(code) = denied {
                    finish(&mut socket, Err(code)).await;
                    return;
                }
                let Ok(_permit) = self.slots.try_acquire() else {
                    finish(&mut socket, Err("rate_limited")).await;
                    return;
                };
                let result = capture(&mut socket, self.worker.as_ref()).await;
                finish(&mut socket, result).await;
            })
    }
}

async fn send(ws: &mut WebSocket, message: Message) -> Result<()> {
    timeout(Duration::from_secs(2), ws.send(message))
        .await
        .map_err(|_| DISCONNECTED)?
        .map_err(|_| DISCONNECTED)
}

async fn event(ws: &mut WebSocket, value: Value) -> Result<()> {
    send(ws, Message::Text(value.to_string().into())).await
}

async fn finish(ws: &mut WebSocket, result: Result<()>) {
    let (value, code) = match result {
        Err(DISCONNECTED) => return,
        Ok(()) => (json!({"type":"done"}), 1000),
        // As Python's ws_fail: a host error is retryable and closes with
        // 1011; a rejected request closes with 1008.
        Err(INTERNAL) => (
            json!({"type":"error","error":{
                "code":INTERNAL,"message":"Host error.","retryable":true
            }}),
            1011,
        ),
        Err(reason) => (
            json!({"type":"error","error":{
                "code":reason,"message":"Listen session rejected.","retryable":reason=="rate_limited"
            }}),
            1008,
        ),
    };
    if event(ws, value).await.is_ok() {
        let _ = send(
            ws,
            Message::Close(Some(CloseFrame {
                code,
                reason: "".into(),
            })),
        )
        .await;
    }
}

async fn receive(ws: &mut WebSocket) -> Result<Message> {
    let until = Instant::now() + IDLE;
    loop {
        // A ready socket can win timeout_at even after the deadline.
        if Instant::now() >= until {
            return Err(BAD);
        }
        if let Some(frame) = frame(timeout_at(until, ws.recv()).await.map_err(|_| BAD)?)? {
            return Ok(frame);
        }
    }
}

/// The next frame other than ping or pong, however long it takes.
async fn next_frame(ws: &mut WebSocket) -> Result<Message> {
    loop {
        if let Some(frame) = frame(ws.recv().await)? {
            return Ok(frame);
        }
    }
}

fn frame(received: Option<std::result::Result<Message, axum::Error>>) -> Result<Option<Message>> {
    match received {
        None | Some(Ok(Message::Close(_))) => Err(DISCONNECTED),
        Some(Err(_)) => Err(BAD),
        Some(Ok(Message::Ping(_) | Message::Pong(_))) => Ok(None),
        Some(Ok(frame)) => Ok(Some(frame)),
    }
}

fn control(frame: Message) -> Result<Value> {
    control_within(frame, MAX_CONTROL)
}

fn control_within(frame: Message, limit: usize) -> Result<Value> {
    let Message::Text(data) = frame else {
        return Err(BAD);
    };
    if data.len() > limit {
        return Err(BAD);
    }
    serde_json::from_str(&data).map_err(|_| BAD)
}

#[derive(PartialEq)]
pub(crate) enum Mode {
    Transcribe,
    Polish,
    /// `target`: a code from `translate::LANGUAGES`.
    Translate {
        clean_up: bool,
        target: &'static str,
    },
    Summarize(summary::Form),
    /// The Agent: the text model answers, with tools.
    Respond,
    EmptyOnly,
}

pub(crate) struct Start {
    vad: Option<(Model, usize)>,
    partials: bool,
    /// `speakers: true`: each sentence gets its speaker's label (Labs).
    speakers: bool,
    /// `talk: true`: the answers are spoken, and the user can talk over
    /// them (Labs until Converse).
    talk: bool,
    options: Options,
}

pub(crate) struct Options {
    pub(crate) id: String,
    pub(crate) mode: Mode,
    replacements: Replacements,
    /// `speed: "fast"`: the fast speech model, which this host must have.
    fast: bool,
    pub(crate) dictionary: Dictionary,
    /// The requested language, "auto" by default.
    language: String,
    /// Polish only: where the text goes picks the style.
    style: Style,
    /// Polish only: the request's style, dictionary and context as Python
    /// sends them to the clean-up model (`settings` in its JSON envelope).
    pub(crate) settings: String,
    /// Respond only: earlier turns, the selection and the answer's language.
    history: Vec<Turn>,
    selected_text: String,
    output_language: Option<&'static str>,
    /// Respond only (Labs): whether the model may do tasks in the Mac's apps.
    computer: crate::desktop::Computer,
}

fn start(value: Value, worker: Option<&Worker>) -> Result<Start> {
    if value["type"] != "start"
        || value["audio"] != json!({"encoding":"pcm_s16le","channels":1,"sample_rate":16000})
    {
        return Err(BAD);
    }
    if value.as_object().ok_or(BAD)?.keys().any(|k| {
        !matches!(
            k.as_str(),
            "type" | "audio" | "options" | "vad" | "speakers" | "talk"
        )
    }) {
        return Err(UNSUPPORTED);
    }
    // Like Python (`msg.get("vad") or {}`), an omitted or null `vad` takes
    // the defaults: Silero, partials on, 512 ms.
    let defaults = serde_json::Map::new();
    let vad = match value.get("vad") {
        None | Some(Value::Null) => &defaults,
        Some(given) => given.as_object().ok_or(BAD)?,
    };
    if vad
        .keys()
        .any(|k| !matches!(k.as_str(), "model" | "partials" | "end_silence_ms"))
    {
        return Err(UNSUPPORTED);
    }
    // Like Python, partials are on unless turned off.
    let partials = match vad.get("partials") {
        None => true,
        Some(flag) => flag.as_bool().ok_or(BAD)?,
    };
    let end_ms = match vad.get("end_silence_ms") {
        None => 512,
        Some(ms) => ms
            .as_u64()
            .filter(|n| (200..=4000).contains(n))
            .ok_or(UNSUPPORTED)? as usize,
    };
    // Like the Python host, an omitted model means Silero.
    let vad = match vad.get("model").map(Value::as_str) {
        None | Some(Some("silero")) => Some((Model::Silero, end_ms)),
        Some(Some("level")) => Some((Model::Level, end_ms)),
        Some(Some("off")) => None,
        _ => return Err(UNSUPPORTED),
    };
    let options = options(value.get("options"), worker)?;
    // Talking (converse.rs) needs the voice, the Agent, and its own turn
    // rules. The Python host has no `talk`.
    let talk = match value.get("talk") {
        None | Some(Value::Null) => false,
        Some(flag) => flag.as_bool().ok_or(BAD)?,
    };
    if talk {
        if !worker.is_some_and(Worker::can_speak) {
            return Err(SPEAK_OFF);
        }
        let given = |key: &str| value.get(key).is_some_and(|v| !crate::talk::falsy(v));
        // No computer-use task runs inside a talk yet, so asking for both is
        // refused, not left out in silence.
        let tasks = value["options"]["computer"]["enabled"] == true;
        if options.mode != Mode::Respond || given("vad") || given("speakers") || tasks {
            return Err(BAD);
        }
    }
    // As Python: labels only where the host has them (Labs and a model).
    let speakers = match value.get("speakers") {
        None => false,
        Some(flag) => flag.as_bool().ok_or(BAD)?,
    };
    if speakers && !diarizer::available() {
        return Err(UNSUPPORTED);
    }
    Ok(Start {
        vad,
        partials,
        speakers,
        talk,
        options,
    })
}

impl Options {
    /// What respond mode asks the model about `raw`, after `history`.
    pub(crate) fn ask(&self, raw: &str, history: &[Turn]) -> respond::Ask {
        respond::Ask {
            raw: raw.to_owned(),
            history: history.to_vec(),
            selected_text: self.selected_text.clone(),
            output_language: self.output_language,
            speakers: false,
            spoken: None,
            computer: self.computer.clone(),
        }
    }

    pub(crate) fn history(&self) -> &[Turn] {
        &self.history
    }
}

/// A long recording cut at the pauses Silero hears (see `segment::pieces`).
pub(crate) fn pieces(pcm: &[u8]) -> Vec<&[u8]> {
    segment::pieces(pcm, Model::Silero)
}

/// `DictateOptions` this host supports, shared by /v1/listen and /v1/dictate.
pub(crate) fn options(given: Option<&Value>, worker: Option<&Worker>) -> Result<Options> {
    let can_polish = worker.is_some_and(Worker::can_polish);
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let value = given.unwrap_or(&Value::Null);
    let options = given.map(|v| v.as_object().ok_or(BAD)).transpose()?;
    let summarizing = value["mode"] == "summarize";
    let translating = value["mode"] == "translate";
    let responding = value["mode"] == "respond";
    if options.is_some_and(|opts| {
        opts.keys().any(|k| match k.as_str() {
            "mode" | "request_id" | "replacements" | "speed" | "dictionary" | "language"
            | "history" | "context" | "computer" => false,
            "form" => !summarizing,
            "output_language" => !translating && !responding,
            "clean_up" => !translating,
            _ => true,
        })
    }) {
        return Err(UNSUPPORTED);
    }
    let mode = match value.get("mode") {
        None if can_polish => Mode::Polish,
        None => Mode::EmptyOnly,
        Some(mode) if mode == "polish" && can_polish => Mode::Polish,
        Some(mode) if mode == "transcribe" => Mode::Transcribe,
        _ if summarizing && worker.is_some_and(Worker::can_summarize) => {
            let form = match value.get("form") {
                None => summary::Form::Paragraph,
                Some(v) if v == "paragraph" => summary::Form::Paragraph,
                Some(v) if v == "bullets" => summary::Form::Bullets,
                _ => return Err(BAD),
            };
            Mode::Summarize(form)
        }
        _ if translating && worker.is_some_and(Worker::can_translate) => {
            // As Python: a malformed tag is invalid; a missing, empty or
            // unknown target is a supported option this host lacks.
            let given = match value.get("output_language") {
                None => return Err(UNSUPPORTED),
                Some(tag) => tag.as_str().ok_or(BAD)?,
            };
            if !given.is_empty() && !context::valid_language(given) {
                return Err(BAD);
            }
            let target = translate::LANGUAGES
                .iter()
                .find(|(code, _)| *code == given)
                .map(|(code, _)| *code)
                .ok_or(UNSUPPORTED)?;
            let clean_up = match value.get("clean_up") {
                None => true,
                Some(flag) => flag.as_bool().ok_or(BAD)?,
            };
            Mode::Translate { clean_up, target }
        }
        _ if responding && worker.is_some_and(Worker::has_chat) => Mode::Respond,
        _ => return Err(UNSUPPORTED),
    };
    // Respond may name the answer's language; empty means the request's.
    let output_language = match value.get("output_language") {
        Some(tag) if responding => {
            let given = tag.as_str().ok_or(BAD)?;
            if given.is_empty() {
                None
            } else if !context::valid_language(given) {
                return Err(BAD);
            } else {
                Some(
                    translate::LANGUAGES
                        .iter()
                        .find(|(code, _)| *code == given)
                        .map(|(code, _)| *code)
                        .ok_or(UNSUPPORTED)?,
                )
            }
        }
        _ => None,
    };
    let id = match value.get("request_id") {
        Some(id) => id
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.chars().count() <= 64)
            .ok_or(BAD)?
            .to_owned(),
        None => format!("experimental-{}", NEXT.fetch_add(1, Ordering::Relaxed)),
    };
    let entries = value.get("replacements");
    // As Python, replacements apply after transcription, clean-up or a
    // summary, and before translation; respond accepts and ignores them.
    if entries.is_some()
        && !matches!(
            mode,
            Mode::Transcribe | Mode::Polish | Mode::Translate { .. } | Mode::Respond
        )
        && !summarizing
    {
        return Err(UNSUPPORTED);
    }
    let replacements = Replacements::parse(entries).ok_or(BAD)?;
    let dictionary = Dictionary::parse(value.get("dictionary")).ok_or(BAD)?;
    // As Python: a value outside the two is invalid; "fast" without a fast
    // model is a supported option this host lacks.
    let fast = match value.get("speed") {
        None => false,
        Some(v) if v == "accurate" => false,
        Some(v) if v == "fast" => true,
        _ => return Err(BAD),
    };
    if fast && !worker.is_some_and(Worker::has_fast) {
        return Err(UNSUPPORTED);
    }
    let language = match value.get("language") {
        None => "auto",
        Some(tag) => tag
            .as_str()
            .filter(|t| context::valid_language(t))
            .ok_or(BAD)?,
    };
    let context = Context::parse(value.get("context")).ok_or(BAD)?;
    // Computer use (Labs): checked as the prototype checks it; it has an effect
    // only in respond mode, on a host with the engine.
    let computer = crate::desktop::Computer::parse(value.get("computer")).ok_or(BAD)?;
    let style = context.style();
    // Python infers a style only for polish; translate's clean-up has none.
    let hinted = if mode == Mode::Polish {
        style
    } else {
        Style::Neutral
    };
    let settings = settings(hinted, value.get("dictionary"), value.get("context"));
    if !context::valid_history(value.get("history")) {
        return Err(BAD);
    }
    Ok(Options {
        id,
        mode,
        replacements,
        fast,
        dictionary,
        language: language.to_owned(),
        style,
        settings,
        history: context::history(value.get("history")),
        computer,
        selected_text: context.selected_text,
        output_language,
    })
}

/// Python's `options.model_dump(include={"style", "instructions",
/// "dictionary", "context"}, exclude_unset=True)` as `json.dumps` writes it:
/// fields in the model's order, and only those the request set. The style
/// is there when the context picked casual or formal, as in Python's flow.
/// The values were checked by `options`, so they are strings and lists.
pub(crate) fn settings(
    style: Style,
    dictionary: Option<&Value>,
    context: Option<&Value>,
) -> String {
    fn value(out: &mut String, v: &Value) {
        match v {
            Value::String(s) => polish::py_string(out, s),
            Value::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    value(out, item);
                }
                out.push(']');
            }
            Value::Object(fields) => object(out, fields, &["term", "aliases"]),
            other => out.push_str(&other.to_string()),
        }
    }
    fn object(out: &mut String, fields: &serde_json::Map<String, Value>, order: &[&str]) {
        out.push('{');
        let mut first = true;
        for key in order {
            if let Some(v) = fields.get(*key) {
                if !first {
                    out.push_str(", ");
                }
                first = false;
                polish::py_string(out, key);
                out.push_str(": ");
                value(out, v);
            }
        }
        out.push('}');
    }
    let mut out = String::from("{");
    let field = |out: &mut String, key: &str| {
        if out.len() > 1 {
            out.push_str(", ");
        }
        polish::py_string(out, key);
        out.push_str(": ");
    };
    if let Some(hint) = style.hint() {
        field(&mut out, "style");
        polish::py_string(&mut out, hint);
    }
    if let Some(d) = dictionary {
        field(&mut out, "dictionary");
        value(&mut out, d);
    }
    if let Some(Value::Object(c)) = context {
        field(&mut out, "context");
        let order = [
            "app_id",
            "app_name",
            "field_kind",
            "text_before",
            "selected_text",
            "url_host",
        ];
        object(&mut out, c, &order);
    }
    out.push('}');
    out
}

async fn capture(ws: &mut WebSocket, worker: Option<&Worker>) -> Result<()> {
    let seconds = worker.map_or(0, Worker::seconds);
    let config = start(control_within(receive(ws).await?, MAX_START)?, worker)?;
    if config.options.mode == Mode::Transcribe && worker.is_none() {
        return Err(UNSUPPORTED);
    }
    if let (true, Some(worker)) = (config.talk, worker) {
        worker.warm_session(worker.has_fast(), true, false, true);
        return converse::converse(ws, worker, config.options).await;
    }
    if let Some(worker) = worker {
        let mode = &config.options.mode;
        worker.warm_session(
            config.options.fast,
            matches!(mode, Mode::Polish | Mode::Summarize(_) | Mode::Respond),
            matches!(mode, Mode::Translate { .. }),
            matches!(mode, Mode::Respond),
        );
    }
    // Hears all of the session's audio, labels each utterance by its time span.
    let labeller = if config.speakers {
        Some(Labeller::open().await?)
    } else {
        None
    };
    // Agent with computer use (Labs): the window feed runs for the session.
    let _feed = (config.options.mode == Mode::Respond)
        .then(|| crate::desktop::agent::session_feed(&config.options.computer))
        .flatten();
    event(ws, json!({"type":"ready","request_id":config.options.id})).await?;
    let mut session = Session {
        ws,
        stopped: false,
        segmenter: config
            .vad
            .map(|(model, end_ms)| Segmenter::new(model, end_ms, seconds)),
        pending: VecDeque::new(),
        held: VecDeque::new(),
        press: Press::new(seconds),
        worker,
        partial: None,
        partial_from: 0,
        history: config.options.history.clone(),
        asking: None,
        task: None,
        replies: Vec::new(),
        terms: Arc::default(),
        learning: Learning::default(),
        labeller,
        answers: VecDeque::new(),
    };
    loop {
        if let Some(item) = session.pending.pop_front() {
            match item {
                Item::Utterance(n, pcm, label) => {
                    let worker = worker.ok_or(UNSUPPORTED)?;
                    recognize(&mut session, worker, n, &pcm, label, &config).await?
                }
                // Queued, so it applies after the utterances spoken before it.
                Item::Reset => {
                    session.history.clear();
                    event(session.ws, json!({"type":"reset"})).await?;
                }
            }
        } else if session.stopped {
            // A spoken answer still waiting for its label goes before done.
            while let Some(answer) = session.answers.pop_front() {
                event(session.ws, answer.await).await?;
            }
            return Ok(());
        } else {
            session.idle(&config).await?;
        }
    }
}

/// The next frame to take in: the held ones go first, when they may.
async fn next_input(
    take: bool,
    held: &mut VecDeque<Message>,
    ws: &mut WebSocket,
) -> Result<Message> {
    if take && let Some(frame) = held.pop_front() {
        return Ok(frame);
    }
    receive(ws).await
}

type Request<'a> = Pin<Box<dyn Future<Output = Option<String>> + Send + 'a>>;
/// A recognition, and its speaker's label still to come.
type Heard<'a> = Pin<Box<dyn Future<Output = (Option<String>, Option<Pending>)> + Send + 'a>>;

// One live partial at most: a recognition of the open utterance so far.
struct Partial<'a> {
    n: usize,
    request: Request<'a>,
}

// Pends forever without a partial, so a select can always include it.
async fn partial_done(slot: &mut Option<Partial<'_>>) -> (usize, Option<String>) {
    match slot {
        Some(partial) => (partial.n, (&mut partial.request).await),
        None => std::future::pending().await,
    }
}

// A spoken answer to a waiting action: the utterance, its audio, the
// action's id and the recognition.
struct Reply<'a> {
    n: usize,
    pcm: Vec<u8>,
    /// The action asked about; `None` for speech while this session's
    /// computer-use task runs and nothing is asked.
    id: Option<String>,
    /// The task that ran when this was said.
    task: Option<u64>,
    /// The recognition, and the label it waits for.
    request: Heard<'a>,
}

/// The first spoken answer recognised, taken from `replies`, with what was
/// heard and its speaker's label. Pends forever while none is done, so a
/// select can always include it.
async fn reply_done<'a>(
    replies: &mut Vec<Reply<'a>>,
) -> (Reply<'a>, (Option<String>, Option<Pending>)) {
    std::future::poll_fn(|cx| {
        for i in 0..replies.len() {
            if let std::task::Poll::Ready(heard) = replies[i].request.as_mut().poll(cx) {
                return std::task::Poll::Ready((replies.remove(i), heard));
            }
        }
        std::task::Poll::Pending
    })
    .await
}

/// A yes or no that answered an action, sent once its label is known (or
/// given up on), as Python's reply sends it after `speaker_fields`.
type Answer = Pin<Box<dyn Future<Output = Value> + Send>>;

// The oldest answer waiting for its label; pends forever without one.
async fn answer_done(queue: &mut VecDeque<Answer>) -> Value {
    match queue.front_mut() {
        Some(answer) => {
            let value = answer.await;
            queue.pop_front();
            value
        }
        None => std::future::pending().await,
    }
}

async fn next_event(
    events: &mut Option<(&mut mpsc::UnboundedReceiver<(&'static str, Value)>, usize)>,
) -> (usize, (&'static str, Value)) {
    match events {
        Some((rx, n)) => match rx.recv().await {
            Some(event) => (*n, event),
            None => std::future::pending().await,
        },
        None => std::future::pending().await,
    }
}

pub(crate) enum Item {
    /// An utterance, its audio and, in a labelled session, its label.
    Utterance(usize, Vec<u8>, Option<Pending>),
    /// `{"type":"reset"}`: respond mode forgets the conversation.
    Reset,
}

pub(crate) struct Session<'a> {
    ws: &'a mut WebSocket,
    stopped: bool,
    segmenter: Option<Segmenter>,
    pending: VecDeque<Item>,
    /// Read while the queue was full, for when it has room (`hold`).
    held: VecDeque<Message>,
    press: Press,
    worker: Option<&'a Worker>,
    partial: Option<Partial<'a>>,
    // Utterance bytes, pre-roll included, when the last partial started.
    partial_from: usize,
    /// Respond mode: the conversation so far, each utterance a follow-up.
    history: Vec<Turn>,
    /// The action this session was last asked to confirm.
    asking: Option<String>,
    /// Labs: a computer-use task this session started runs now, as
    /// the prototype's `desk["owner"] is worker`: its number. It lives in this
    /// session's own request, so it ends with the session.
    task: Option<u64>,
    /// Spoken answers to a waiting action, each recognised on its own, as
    /// Python's reply tasks.
    replies: Vec<Reply<'a>>,
    /// Python's `session_terms`: spelling hints from the user's notes,
    /// for the recognizer's next utterances, and the lookups that find
    /// them, ended with the session.
    terms: Arc<std::sync::Mutex<Vec<String>>>,
    learning: Learning,
    /// `speakers: true`: the session's diarizer stream.
    labeller: Option<Labeller>,
    /// Spoken answers to actions, waiting for their labels.
    answers: VecDeque<Answer>,
}

/// The session's term lookups, aborted when it ends.
#[derive(Default)]
struct Learning(Vec<tokio::task::AbortHandle>);

impl Drop for Learning {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

impl<'a> Session<'a> {
    // The open utterance and its audio so far, pre-roll included.
    fn open(&self) -> Option<(usize, &[u8])> {
        match &self.segmenter {
            Some(segmenter) => segmenter.open(),
            None => self.press.open(),
        }
    }

    // Python checks after each 32 ms chunk; this checks after each message
    // and sends everything heard so far.
    fn schedule(&mut self, config: &Start) {
        let Some(worker) = self
            .worker
            .filter(|_| config.partials && self.partial.is_none())
        else {
            return;
        };
        let Some((n, audio)) = self.open() else {
            return;
        };
        if audio.len() < self.partial_from + PARTIAL_BYTES {
            return;
        }
        let heard = audio.len();
        // Silence never reaches the worker, as for final recognition.
        let pcm = audio.iter().any(|&b| b != 0).then(|| audio.to_vec());
        self.partial_from = heard;
        if let Some(pcm) = pcm {
            // As Python, partials use the fast model whenever there is one,
            // with the dictionary's terms and the session's.
            let prompt = config
                .options
                .dictionary
                .prompt_with(&self.terms.lock().unwrap());
            let language = config.options.language.clone();
            self.partial = Some(Partial {
                n,
                request: Box::pin(async move {
                    worker
                        .recognize(&pcm, worker.has_fast(), prompt.as_deref(), &language)
                        .await
                        .ok()
                        .map(|r| r.0)
                }),
            });
        }
    }

    // A missed partial is harmless: the transcript follows.
    async fn deliver(&mut self, n: usize, text: Option<String>, config: &Start) -> Result<()> {
        // As Python, a partial is a transcription: without coughs, then
        // with the shortcuts; a cough alone sends nothing.
        let Some(text) = text
            .map(|raw| noise::without_noise(&raw))
            .map(|raw| config.options.replacements.apply(&raw))
        else {
            return Ok(());
        };
        if text.is_empty() || self.open().map(|open| open.0) != Some(n) {
            return Ok(());
        }
        event(self.ws, json!({"type":"partial","utterance":n,"text":text})).await
    }

    async fn idle(&mut self, config: &Start) -> Result<()> {
        tokio::select! {
            incoming = next_input(true, &mut self.held, self.ws) => self.input(incoming?, config).await,
            (n, text) = partial_done(&mut self.partial) => {
                self.partial = None;
                self.deliver(n, text, config).await
            }
            (reply, heard) = reply_done(&mut self.replies) => self.answered(reply, heard, config).await,
            value = answer_done(&mut self.answers) => event(self.ws, value).await,
        }
    }

    /// A spoken answer to the waiting action: a yes, a no or the name of a
    /// choice it offers answers it. Anything else declines an MCP action and
    /// is processed as a new request; at a question of this session's task
    /// it goes to the task, and the question waits on. Nothing recognised (a
    /// cough) leaves the action waiting.
    async fn answered(
        &mut self,
        Reply {
            n, pcm, id, task, ..
        }: Reply<'_>,
        (heard, mut label): (Option<String>, Option<Pending>),
        config: &Start,
    ) -> Result<()> {
        // As Python, which reads the answer as a transcription: without
        // coughs, then with the shortcuts.
        let heard = noise::without_noise(&heard.unwrap_or_default());
        let heard = config.options.replacements.apply(&heard);
        let heard = heard.as_str();
        if heard.is_empty() {
            return Ok(());
        }
        let is_stop = crate::desktop::is_stop(heard);
        // A stop word stops this session's task, not just its question.
        let said = match &id {
            Some(_) if task.is_some() && is_stop => None,
            Some(id) => respond::hear(id, heard),
            None => None,
        };
        // The prototype's `to_task`: speech while this session's task runs:
        // a stop word stops it, anything else goes to its next step.
        let (key, to) = match (said, task) {
            // The choice the question got: for an app, a yes is "session".
            (Some(choice), _) => ("answer", choice),
            (None, Some(task)) if is_stop && crate::desktop::stop_own(task) => ("task", "stop"),
            (None, Some(task)) if !is_stop && crate::desktop::say(task, heard) => ("task", "said"),
            // The task it was said to ended while this was recognised, or
            // there was none: a new request.
            _ => {
                self.pending.push_back(Item::Utterance(n, pcm, label));
                return Ok(());
            }
        };
        let mut value = json!({"type":"transcript","utterance":n,"raw":heard});
        value[key] = json!(to);
        match label.take() {
            // The session reads on while the label comes.
            Some(mut label) => {
                self.answers.push_back(Box::pin(async move {
                    labelled(&mut value, label.get().await);
                    value
                }));
                Ok(())
            }
            None => event(self.ws, value).await,
        }
    }

    /// An event of the answer being written, for utterance `n`.
    async fn forward(&mut self, n: usize, (kind, data): (&'static str, Value)) -> Result<()> {
        if kind == "confirm" {
            self.asking = data["id"].as_str().map(str::to_owned);
        }
        if kind == "task" {
            self.task = data["id"].as_u64().filter(|_| data["state"] == "started");
        }
        let mut value = json!({"type":kind,"utterance":n});
        if let (Some(out), Value::Object(fields)) = (value.as_object_mut(), data) {
            out.extend(fields);
        }
        event(self.ws, value).await
    }

    async fn input(&mut self, frame: Message, config: &Start) -> Result<()> {
        self.frame(frame, config).await?;
        self.schedule(config);
        Ok(())
    }

    /// A frame read while the queue is full: what the Agent waits for goes
    /// to it at once, the rest is held for its turn.
    async fn hold(&mut self, frame: Message, config: &Start) -> Result<()> {
        if matches!(frame, Message::Text(_)) {
            let message = control(frame.clone())?;
            if message["type"] == "confirm" || message["type"] == "task_stop" {
                return self.input(frame, config).await;
            }
            if let Some(task) = self.task.filter(|_| message == json!({"type":"stop"})) {
                // The session ends in its turn; its task ends now.
                crate::desktop::stop_own(task);
            }
        }
        let size = |frame: &Message| match frame {
            Message::Binary(bytes) => bytes.len(),
            _ => 0,
        };
        let audio = size(&frame);
        if audio > 0 && audio + self.held.iter().map(size).sum::<usize>() > HELD {
            return Ok(());
        }
        if self.held.len() >= HELD_FRAMES {
            return Err(BAD);
        }
        self.held.push_back(frame);
        Ok(())
    }

    async fn frame(&mut self, frame: Message, config: &Start) -> Result<()> {
        let events = match frame {
            Message::Binary(bytes) => {
                if bytes.is_empty() || bytes.len() % 2 != 0 || bytes.len() > MAX_FRAME {
                    return Err(BAD);
                }
                if config.options.mode == Mode::EmptyOnly {
                    return Err(UNSUPPORTED);
                }
                if let Some(labeller) = &self.labeller {
                    labeller.feed(&bytes);
                }
                match &mut self.segmenter {
                    Some(segmenter) => segmenter.feed(&bytes),
                    None => self.press.feed(&bytes),
                }
            }
            frame => {
                let message = control(frame)?;
                if message == json!({"type":"reset"}) {
                    // As Python's queue.put: read only while the queue has
                    // room (backpressure), so it joins the queue.
                    self.pending.push_back(Item::Reset);
                    return Ok(());
                }
                if message["type"] == "confirm" {
                    respond::take_answer(&message);
                    return Ok(());
                }
                if message == json!({"type":"task_stop"}) {
                    // The Stop button: stops the computer-use task, if one runs.
                    crate::desktop::stop_task();
                    return Ok(());
                }
                if message != json!({"type":"stop"}) {
                    return Err(BAD);
                }
                if let Some(task) = self.task {
                    // The session ends: its task stops, then is answered.
                    crate::desktop::stop_own(task);
                }
                self.stopped = true;
                match &mut self.segmenter {
                    Some(segmenter) => segmenter.stop(),
                    None => self.press.stop(),
                }
            }
        };
        for boundary in events {
            match boundary {
                Boundary::Start { n, start_ms } => {
                    self.partial = None;
                    self.partial_from = 0;
                    event(
                        self.ws,
                        json!({"type":"speech_start","utterance":n,"start_ms":start_ms}),
                    )
                    .await?;
                }
                Boundary::Finish {
                    n,
                    start_ms,
                    end_ms,
                    pcm,
                } => {
                    // Cancel a partial still running: none may follow speech_end.
                    self.partial = None;
                    let kind = if let Some(audio) = pcm {
                        let label = self.label(start_ms, end_ms, config);
                        let asked = self.asking.clone().filter(|id| respond::waiting(id));
                        // While this session's task runs, speech goes to it
                        // on a side path: the queue waits for the task.
                        let aside = asked.is_some() || self.task.is_some();
                        if let (true, id, Some(worker)) = (aside, asked, self.worker) {
                            // The action asked about now, not whichever waits
                            // once the reply is recognised.
                            let fast = worker.has_fast();
                            let language = config.options.language.clone();
                            // As Python, with the dictionary's terms.
                            let prompt = config.options.dictionary.prompt();
                            let heard = audio.clone();
                            self.replies.push(Reply {
                                n,
                                pcm: audio,
                                id,
                                task: self.task,
                                request: Box::pin(async move {
                                    let heard = if heard.iter().all(|&b| b == 0) {
                                        None
                                    } else {
                                        worker
                                            .recognize(&heard, fast, prompt.as_deref(), &language)
                                            .await
                                            .ok()
                                            .map(|r| r.0)
                                    };
                                    (heard, label)
                                }),
                            });
                        } else {
                            self.pending.push_back(Item::Utterance(n, audio, label));
                        }
                        "speech_end"
                    } else {
                        "speech_dropped"
                    };
                    event(
                        self.ws,
                        json!({"type":kind,"utterance":n,"start_ms":start_ms,"end_ms":end_ms}),
                    )
                    .await?;
                }
            }
        }
        Ok(())
    }

    /// Python's `start_label`: labels the utterance that just ended while
    /// it is transcribed; `None` when labels are off or busy. Its span is
    /// the speech, without the pause that ended it: none at stop or in
    /// push-to-talk.
    fn label(&self, start_ms: usize, end_ms: usize, config: &Start) -> Option<Pending> {
        let labeller = self.labeller.as_ref()?;
        let trailing = match config.vad {
            Some((_, end_silence)) if !self.stopped => (end_silence / 32).max(1) * 32,
            _ => 0,
        };
        let seconds = |ms: usize| ms as f64 / 1000.0;
        labeller.label((seconds(start_ms), seconds(end_ms.saturating_sub(trailing))))
    }

    // Keep capturing while one request is outstanding, until QUEUED
    // utterances wait: then only the request, as Python's full queue pauses
    // its reader, or for the Agent what `hold` takes. No spawned work survives a disconnect. After stop only
    // transport controls are valid.
    async fn wait<T>(&mut self, config: &Start, request: impl Future<Output = T>) -> Result<T> {
        self.wait_events(config, request, None).await
    }

    /// `wait`, forwarding the events of the answer being written.
    async fn wait_events<T>(
        &mut self,
        config: &Start,
        request: impl Future<Output = T>,
        mut events: Option<(&mut mpsc::UnboundedReceiver<(&'static str, Value)>, usize)>,
    ) -> Result<T> {
        tokio::pin!(request);
        let result = loop {
            if self.stopped {
                // After stop the client has nothing more to send, so silence
                // is no error: the request is bounded by its own timeouts.
                // Only a frame other than ping or pong ends the session.
                tokio::select! {
                    biased;
                    incoming = next_frame(self.ws) => {
                        incoming?;
                        return Err(BAD);
                    }
                    (n, e) = next_event(&mut events) => self.forward(n, e).await?,
                    (reply, heard) = reply_done(&mut self.replies) => self.answered(reply, heard, config).await?,
                    value = answer_done(&mut self.answers) => event(self.ws, value).await?,
                    result = &mut request => break result,
                }
                continue;
            }
            // Spoken answers being recognised count too, so their audio
            // stays bounded; Python's reply tasks are not counted.
            let room = self.pending.len() + self.replies.len() < QUEUED;
            let agent = events.is_some();
            tokio::select! {
                incoming = next_input(room, &mut self.held, self.ws), if room || agent => {
                    let incoming = incoming?;
                    if room {
                        self.input(incoming, config).await?;
                    } else {
                        self.hold(incoming, config).await?;
                    }
                }
                (n, text) = partial_done(&mut self.partial) => {
                    self.partial = None;
                    self.deliver(n, text, config).await?;
                }
                (n, e) = next_event(&mut events) => self.forward(n, e).await?,
                (reply, heard) = reply_done(&mut self.replies) => self.answered(reply, heard, config).await?,
                value = answer_done(&mut self.answers) => event(self.ws, value).await?,
                result = &mut request => break result,
            }
        };
        if let Some((rx, n)) = events {
            while let Ok(e) = rx.try_recv() {
                self.forward(n, e).await?;
            }
        }
        Ok(result)
    }
}

// A valid rule can exceed this host's limit for just one utterance.
// Only a failed send should interrupt the queue drain.
/// Where a session's recognition is waited for and its transcript sent.
pub(crate) enum Waiter<'s, 'a> {
    /// A /v1/listen session keeps capturing while requests run. In a
    /// labelled session, the utterance's speaker.
    Session(&'s mut Session<'a>, &'s Start, Speaker),
    /// /v1/dictate awaits each request and sends no events.
    Direct,
    /// Talking with the Agent: each answer is a task of its own.
    Talk(&'s mut converse::Answering),
}

impl Waiter<'_, '_> {
    async fn wait<T>(&mut self, request: impl Future<Output = T>) -> Result<T> {
        match self {
            Self::Session(session, config, _) => session.wait(config, request).await,
            Self::Direct | Self::Talk(_) => Ok(request.await),
        }
    }

    /// The session's terms from the user's notes, as they are now.
    fn session_terms(&self) -> Vec<String> {
        match self {
            Self::Session(session, ..) => session.terms.lock().unwrap().clone(),
            Self::Direct | Self::Talk(_) => Vec::new(),
        }
    }

    /// The conversation so far: the session's, else the request's.
    fn history<'h>(&'h self, options: &'h Options) -> &'h [Turn] {
        match self {
            Self::Session(session, ..) => &session.history,
            Self::Direct => &options.history,
            Self::Talk(answering) => answering.history(),
        }
    }

    /// See `respond::Ask::spoken`.
    fn spoken_answer(&self) -> Option<respond::Spoken> {
        match self {
            Self::Talk(answering) => Some(answering.spoken()),
            _ => None,
        }
    }

    /// The Agent's answer. A session sees it being written and can confirm
    /// actions; a direct request cannot, so its actions are declined.
    async fn respond(
        &mut self,
        worker: &Worker,
        ask: &respond::Ask,
        notes: &[crate::notes::Hit],
        n: usize,
    ) -> Result<respond::Answer> {
        match self {
            Self::Session(session, config, _) => {
                let (sender, mut receiver) = mpsc::unbounded_channel();
                let answer = respond::respond(worker, ask, notes, Some(&sender));
                let result = session
                    .wait_events(config, answer, Some((&mut receiver, n)))
                    .await;
                drop(sender);
                result
            }
            Self::Direct => Ok(respond::respond(worker, ask, notes, None).await),
            Self::Talk(answering) => {
                let (sender, mut receiver) = mpsc::unbounded_channel();
                let answer = respond::respond(worker, ask, notes, Some(&sender));
                tokio::pin!(answer);
                let result = loop {
                    tokio::select! {
                        biased;
                        Some((kind, data)) = receiver.recv() => answering.event(kind, data).await,
                        result = &mut answer => break result,
                    }
                };
                while let Ok((kind, data)) = receiver.try_recv() {
                    answering.event(kind, data).await;
                }
                Ok(result)
            }
        }
    }

    async fn transcript(&mut self, n: usize, raw: &str, language: &str) -> Result<()> {
        match self {
            Self::Session(session, config, speaker) => {
                // As Python: the transcript waits for its label, which the
                // final and the conversation then reuse.
                if let Some(pending) = &mut speaker.pending {
                    speaker.label = session.wait(config, pending.get()).await?;
                }
                let mut value =
                    json!({"type":"transcript","utterance":n,"raw":raw,"language":language});
                labelled(&mut value, speaker.label.clone());
                event(session.ws, value).await
            }
            Self::Direct => Ok(()),
            Self::Talk(answering) => answering.transcript(raw, language).await,
        }
    }

    /// In a labelled session, the request as respond mode's model sees it:
    /// "[Speaker S1] ...". `None` elsewhere.
    fn spoken(&self, raw: &str) -> Option<String> {
        match self {
            Self::Session(session, _, speaker) if session.labeller.is_some() => {
                Some(spoken_by(raw, speaker.label.as_ref(), "Speaker"))
            }
            _ => None,
        }
    }
}

/// An utterance's speaker: asked for when it ended, known once its
/// transcript is sent.
#[derive(Default)]
pub(crate) struct Speaker {
    pending: Option<Pending>,
    label: Option<Value>,
}

/// Adds `speaker` to a transcript or final, when there is a label.
fn labelled(event: &mut Value, label: Option<Value>) {
    if let Some(label) = label {
        event["speaker"] = label;
    }
}

/// Python's `spoken_by`: a turn as the model sees it in a labelled session,
/// "[Speaker S1] I like pizza", and its reply "[To S1] ...".
fn spoken_by(text: &str, label: Option<&Value>, tag: &str) -> String {
    match label.and_then(|l| l["id"].as_str()) {
        Some(id) => format!("[{tag} {id}] {text}"),
        None => text.to_owned(),
    }
}

/// One utterance's failure, which never ends a session.
pub(crate) enum Failure {
    Recognition(&'static str),
}

async fn recognize(
    session: &mut Session<'_>,
    worker: &Worker,
    n: usize,
    pcm: &[u8],
    pending: Option<Pending>,
    config: &Start,
) -> Result<()> {
    let speaker = Speaker {
        pending,
        label: None,
    };
    let mut waiter = Waiter::Session(session, config, speaker);
    let outcome = process(&mut waiter, worker, n, pcm, &config.options).await?;
    let Waiter::Session(session, _, Speaker { label, .. }) = waiter else {
        unreachable!()
    };
    if let (Ok(result), Mode::Respond) = (&outcome, &config.options.mode) {
        // As Python: in a labelled session the turns keep their tags.
        let said = |key: &str, tag: &str| {
            result[key].as_str().filter(|s| !s.is_empty()).map(|s| {
                spoken_by(s, label.as_ref(), tag)
                    .chars()
                    .take(8000)
                    .collect::<String>()
            })
        };
        if let (Some(raw), Some(text)) = (said("raw", "Speaker"), said("text", "To")) {
            session.history.push(Turn {
                user: true,
                content: raw,
            });
            session.history.push(Turn {
                user: false,
                content: text,
            });
            let extra = session.history.len().saturating_sub(20);
            session.history.drain(..extra);
        }
    }
    let heard = match &outcome {
        Ok(result) => result["raw"].as_str().map(str::to_owned),
        Err(_) => None,
    };
    let value = match outcome {
        Ok(result) => {
            let mut value = json!({"type":"final","utterance":n,"result":result});
            labelled(&mut value, label);
            value
        }
        Err(Failure::Recognition(code)) => json!({"type":"error","utterance":n,
            "error":{"code":code,"message":"Recognition failed.","retryable":true}}),
    };
    event(session.ws, value).await?;
    // As Python's learn_terms, in the background: the next utterance must
    // not wait for the embedding server either.
    if let (Some(raw), Some(notes)) = (heard, respond::notes())
        && matches!(
            config.options.mode,
            Mode::Polish | Mode::Translate { .. } | Mode::Summarize(_)
        )
    {
        let known = config.options.dictionary.all_terms();
        let terms = session.terms.clone();
        let task = tokio::spawn(async move { notes.learn_terms(&raw, &known, &terms).await });
        session.learning.0.retain(|t| !t.is_finished());
        session.learning.0.push(task.abort_handle());
    }
    Ok(())
}

/// Recognition, then the mode's processing: a `DictateResult`, or one
/// utterance's failure. `Err` only when the session itself must end.
pub(crate) async fn process(
    waiter: &mut Waiter<'_, '_>,
    worker: &Worker,
    n: usize,
    pcm: &[u8],
    options: &Options,
) -> Result<std::result::Result<Value, Failure>> {
    let began = Instant::now();
    let silence = pcm.iter().all(|&b| b == 0);
    let (raw, language) = if silence {
        (String::new(), options.language.clone())
    } else {
        let prompt = options.dictionary.prompt_with(&waiter.session_terms());
        let recognition = worker.recognize(pcm, options.fast, prompt.as_deref(), &options.language);
        match waiter.wait(recognition).await? {
            Ok(pair) => pair,
            Err(code) => return Ok(Err(Failure::Recognition(code))),
        }
    };
    let elapsed = began.elapsed().as_millis();
    // As Python: every mode works on the transcript without coughs, sound
    // tags or hesitation alone; `heard` is what the recognizer wrote, which
    // the transcript event and the result's `raw` report.
    let heard = raw;
    let raw = noise::without_noise(&heard);
    let raw = raw.as_str();
    let mut warnings = Vec::new();
    if raw != heard {
        warnings.push("noise_removed");
    }
    // As Python: a recognizer that names no language (vLLM drops
    // Qwen3-ASR's prefix) leaves it to the transcript.
    let mut language = language;
    if !silence && language == "auto" {
        language = context::spoken_language(raw).unwrap_or("auto").to_owned();
    }
    if !silence {
        waiter.transcript(n, &heard, &language).await?;
    }
    let mut text = if options.mode == Mode::Transcribe {
        options.replacements.apply(raw)
    } else {
        raw.to_owned()
    };
    let mut models = if silence {
        json!({})
    } else {
        json!({"asr":worker.asr_model(options.fast)})
    };
    let mut timings = json!({"asr":elapsed});
    let mut tool_calls = None;
    let mut found: Option<Vec<crate::notes::Hit>> = None;
    let mut looked = 0;
    if !silence && language == "auto" {
        warnings.push("language_uncertain");
    }
    let mode = if options.mode == Mode::Polish {
        // Python's flow: the literal style needs no model; otherwise the
        // gate decides, and a failed or refused edit keeps the transcript.
        if raw.is_empty() {
            warnings.push("polish_skipped_empty");
        } else if options.style == Style::Literal {
            text = polish::literal(raw, &options.dictionary);
        } else if !polish::needs_polish(raw, &options.dictionary) {
            warnings.push("polish_not_needed");
        } else {
            let started = Instant::now();
            models["llm"] = json!(worker.models().llm);
            let candidate = waiter
                .wait(worker.clean(raw, &options.settings, &options.dictionary))
                .await?;
            timings["polish"] = json!(started.elapsed().as_millis());
            match candidate {
                Some(edit) => text = edit,
                None => warnings.push("polish_failed"),
            }
        }
        // After clean-up, so the model never sees the expansion.
        text = options.replacements.apply(&text);
        "polish"
    } else if let Mode::Translate { clean_up, target } = options.mode {
        if !raw.is_empty() {
            // Python's flow: the raw transcript is translated, not a cleaned
            // one. Only clear hesitations go first, in English and Chinese
            // ("er" is a German word), and a spoken self-correction is
            // resolved by the guarded clean-up, which may only delete words.
            let started = Instant::now();
            models["mt"] = json!(worker.models().mt);
            let cleanable = clean_up && (language == "en" || language == "zh");
            let mut source = if cleanable {
                summary::unfill(raw)
            } else {
                raw.to_owned()
            };
            if cleanable && polish::corrected(&source) && worker.has_chat() {
                models["llm"] = json!(worker.models().llm);
                let edit = waiter
                    .wait(worker.clean(&source, &options.settings, &options.dictionary))
                    .await?;
                if let Some(edit) = edit {
                    source = edit;
                }
            }
            // The shortcuts next; what they wrote is kept as written, like a
            // dictionary term (an address must not be translated).
            let source = options.replacements.apply(&source);
            let kept = options.replacements.kept(&source);
            let candidate = waiter
                .wait(worker.translate(&source, target, &options.dictionary, &kept))
                .await?;
            timings["translate"] = json!(started.elapsed().as_millis());
            match candidate {
                Some(output) => text = output,
                None => warnings.push("translate_failed"),
            }
        }
        "translate"
    } else if let Mode::Summarize(form) = options.mode {
        if !raw.is_empty() {
            // As Python: hesitations go first in English and Chinese; a
            // short dictation is its own summary.
            text = summary::prepare(raw, &language);
            if summary::worth_summarizing(&text) {
                let started = Instant::now();
                models["llm"] = json!(worker.models().summary);
                let candidate = waiter
                    .wait(worker.summarize(&text, form, &options.dictionary))
                    .await?;
                timings["summarize"] = json!(started.elapsed().as_millis());
                match candidate {
                    Some(output) => text = output,
                    None => warnings.push("summarize_failed"),
                }
            } else {
                warnings.push("summary_not_needed");
            }
            text = options.replacements.apply(&text);
        }
        "summarize"
    } else if options.mode == Mode::Respond {
        if !raw.is_empty() {
            let started = Instant::now();
            models["llm"] = json!(worker.models().llm);
            let mut ask = options.ask(raw, waiter.history(options));
            ask.spoken = waiter.spoken_answer();
            // As Python: the notes are looked up first, inside `respond`'s time.
            found = waiter.wait(respond::notes_for(&ask)).await?;
            // In a labelled session the model is told who spoke.
            if let Some(spoken) = waiter.spoken(raw) {
                ask.raw = spoken;
                ask.speakers = true;
            }
            looked = started.elapsed().as_millis();
            let answer = waiter
                .respond(worker, &ask, found.as_deref().unwrap_or_default(), n)
                .await?;
            text = answer.text.unwrap_or_default();
            if text.is_empty() {
                warnings.push("respond_failed");
            }
            tool_calls = Some(answer.calls);
            timings["respond"] = json!(started.elapsed().as_millis());
        }
        "respond"
    } else {
        "transcribe"
    };
    timings["total"] = json!(began.elapsed().as_millis());
    let mut result = json!({
        "request_id":options.id,"raw":heard,"text":text,"mode":mode,"language":language,
        "warnings":warnings,"models":models,"timings_ms":timings
    });
    if tool_calls.is_some() {
        respond::noted(&mut result, found.as_deref(), looked);
    }
    if let Some(calls) = tool_calls {
        result["tool_calls"] = json!(calls);
    }
    Ok(Ok(result))
}
