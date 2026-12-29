// What Agent mode (respond) needs around a computer-use task, as the Python
// prototype's `host/sessions/app.py` and `prompts`: the engine this host runs
// and a task on it (`do_on_mac`), earlier Mac answers shown to the model as
// tool calls, and the file that remembers them. The pure parts are compared
// with the Python functions themselves (tests/fixtures/desktop-parity.json).

use std::{
    collections::{HashSet, VecDeque},
    ffi::OsString,
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::client::{DesktopWorker, WorkerError};
use super::task::{Desk, Fut, Task};
use super::{Computer, Running};
use crate::notes::{noted_key, py_ascii_string};
use crate::respond::{self, Events};
use crate::worker::Worker;

/// How long one worker reply may take (Python's ACTION_SECONDS); `client`
/// gives slow actions longer.
const ACTION: Duration = Duration::from_secs(20);
/// A task's plan and app questions wait this long; its action questions
/// wait 60 s, as MCP ones do.
const TASK_ASK_SECONDS: u64 = 120;
/// The engine worker, which stays in Python and runs under the engine's
/// own interpreter: this host carries its source and hands it over on the
/// command line, so there is no script to ship or to find.
const WORKER: &str = include_str!("../../../workers/desktop_worker.py");

/// Python's `DO_ON_MAC`: the tool Agent mode is offered while computer use
/// is on.
pub fn do_on_mac_spec() -> Value {
    // The 30B answered "use calculator to work out 23 times 47" itself, and
    // a later task repeated an earlier one.
    json!({"type": "function", "function": {
        "name": "do_on_mac",
        "description": "Do a task in the apps on the user's Mac: open apps, click, type, for example reply to an email or make a folder. Use it whenever the user names an app or asks for something done in one, even when you could answer yourself. Give only the newest request, in the user's words; never repeat an earlier task. Returns what was done: tell the user only what it says, never content it does not give.",
        "parameters": {"type": "object", "properties": {"task": {"type": "string"}}, "required": ["task"]}}})
}

/// The engine and what lasts as long as the host does: one worker, and one
/// "This session" approval set (approvals last until OpenVoice quits).
struct Engine {
    worker: DesktopWorker,
    /// Whether the engine was last started with Foreground input; `None`:
    /// start it before use.
    input: Mutex<Option<bool>>,
    session_apps: Mutex<HashSet<String>>,
    /// Answers a task gave, for follow-ups: kept on disk so a restart
    /// doesn't turn them back into plain sentences, which the 8B copied.
    answers: Mutex<MacAnswers>,
    /// Users of the window feed: capture runs only while Agent does.
    feeds: Mutex<usize>,
}

static ENGINE: OnceLock<Engine> = OnceLock::new();

/// At start-up, as Python: computer use is on when this host has a
/// computer-use model (Labs) and OPENVOICE_CUA_PYTHON names a file, the
/// Python of the user's engine build. Off, the remembered answers go.
pub fn install(worker: Option<&Worker>) {
    let python = std::env::var_os("OPENVOICE_CUA_PYTHON").map(PathBuf::from);
    let python = python.filter(|p| p.is_file() && worker.is_some_and(Worker::has_cua));
    let Some(python) = python else {
        // An unusable data folder must not stop the host.
        let _ = fs::remove_file(MacAnswers::file());
        return;
    };
    // For the tests, and for work on the worker itself: a script to run
    // in place of the one this host carries.
    let args: Vec<OsString> = match std::env::var_os("OPENVOICE_CUA_WORKER") {
        Some(script) => vec![script],
        None => vec!["-I".into(), "-c".into(), WORKER.into()],
    };
    let _ = ENGINE.set(Engine {
        worker: DesktopWorker::new(python, args, ACTION),
        input: Mutex::new(None),
        session_apps: Mutex::default(),
        answers: Mutex::new(MacAnswers::load(MacAnswers::file())),
        feeds: Mutex::new(0),
    });
}

/// Whether this host can do tasks on the Mac.
pub fn on() -> bool {
    ENGINE.get().is_some()
}

/// Earlier turns with the Mac answers among them shown as calls
/// (`as_mac_calls`), and whether a task gave `answer`.
pub fn mac_calls(history: &[Value]) -> Vec<Value> {
    match ENGINE.get() {
        Some(engine) => as_mac_calls(history, &engine.answers.lock().unwrap()),
        None => history.to_vec(),
    }
}

pub fn gave(answer: &str) -> bool {
    ENGINE
        .get()
        .is_some_and(|engine| engine.answers.lock().unwrap().holds(answer))
}

/// Notes an answer that told the user what a task did.
pub fn note_answer(answer: &str) {
    if let Some(engine) = ENGINE.get() {
        engine.answers.lock().unwrap().add(answer);
    }
}

impl Engine {
    /// A worker that died (and restarts on its next call) has no engine:
    /// the next use starts it again.
    fn lost(&self, e: &WorkerError) {
        if e.code == "worker_failed" || e.code == "not_started" {
            *self.input.lock().unwrap() = None;
        }
    }

    /// Python's `engine`: starts the engine only when it isn't running with
    /// this input, so the Computer and its feed are reused; opens the feed
    /// after a start or when asked.
    async fn start(&self, foreground: bool, feed_open: bool) -> Result<(), WorkerError> {
        let fresh = *self.input.lock().unwrap() != Some(foreground);
        if fresh {
            *self.input.lock().unwrap() = None;
            let input = if foreground {
                "foreground"
            } else {
                "background"
            };
            self.worker.call("start", json!({"input": input})).await?;
            *self.input.lock().unwrap() = Some(foreground);
        }
        if (fresh || feed_open)
            && let Err(e) = self.worker.call("feed_open", json!({})).await
        {
            // Without the feed (no Screen Recording), steps wait less precisely.
            self.lost(&e);
            if e.code == "worker_failed" {
                return Err(e);
            }
        }
        Ok(())
    }
}

/// One user of the window feed: when the last one is done, the feed is
/// closed, also when the request that ran the task is dropped.
struct Feed(&'static Engine);

impl Feed {
    /// Joins; true when this user is alone and opens the feed for itself.
    fn join(engine: &'static Engine) -> (Self, bool) {
        let mut feeds = engine.feeds.lock().unwrap();
        *feeds += 1;
        (Self(engine), *feeds == 1)
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        let mut feeds = self.0.feeds.lock().unwrap();
        *feeds -= 1;
        if *feeds == 0 {
            let engine = self.0;
            tokio::spawn(async move {
                if let Err(e) = engine.worker.call("feed_close", json!({})).await {
                    engine.lost(&e);
                }
            });
        }
    }
}

/// A listen session in Agent mode with computer use on, as Python: the
/// window feed runs for the whole session, so a task needs no warm-up.
/// Dropped with the session.
pub struct SessionFeed {
    _feed: Feed,
    starting: tokio::task::JoinHandle<()>,
}

impl Drop for SessionFeed {
    fn drop(&mut self) {
        self.starting.abort();
    }
}

/// `None` on a host without the engine, or for a session that did not ask
/// for computer use.
pub fn session_feed(computer: &Computer) -> Option<SessionFeed> {
    let engine = ENGINE.get().filter(|_| computer.enabled)?;
    let (feed, _) = Feed::join(engine);
    let foreground = computer.foreground;
    let starting = tokio::spawn(async move {
        // A running task has the feed open, on its own Computer.
        if !super::busy()
            && let Err(e) = engine.start(foreground, true).await
        {
            engine.lost(&e);
        }
    });
    Some(SessionFeed {
        _feed: feed,
        starting,
    })
}

/// The task's own side of the host: the engine worker, the computer-use
/// model, the events to the app and the user's answers.
struct Live {
    engine: &'static Engine,
    worker: Worker,
    events: Option<Events>,
    started: Instant,
}

impl Desk for Live {
    fn worker<'a>(&'a self, op: &'a str, args: Value) -> Fut<'a, Result<Value, WorkerError>> {
        Box::pin(self.engine.worker.call(op, args))
    }

    fn model(&self, body: Value) -> Fut<'_, Option<(u16, String)>> {
        Box::pin(self.worker.cua_chat(body))
    }

    fn emit<'a>(&'a self, name: &'a str, data: Value) -> Fut<'a, ()> {
        Box::pin(async move {
            if let (Some(events), "step") = (&self.events, name) {
                let _ = events.send(("step", data));
            }
        })
    }

    fn ask<'a>(
        &'a self,
        kind: &'a str,
        label: &'a str,
        choices: &'static [&'static str],
    ) -> Fut<'a, &'static str> {
        Box::pin(async move {
            // A plain request cannot ask, so its task ends at the plan,
            // refused.
            let Some(events) = &self.events else {
                return "no";
            };
            let wait = if kind == "plan" || kind == "app" {
                TASK_ASK_SECONDS
            } else {
                60
            };
            let task = Some((kind, choices));
            respond::question(
                events,
                "do_on_mac",
                label.to_owned(),
                &json!({}),
                wait,
                task,
            )
            .await
        })
    }

    fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    fn sleep(&self, seconds: f64) -> Fut<'_, ()> {
        Box::pin(tokio::time::sleep(Duration::from_secs_f64(seconds)))
    }

    fn local(&self) -> bool {
        self.worker.cua_local()
    }

    fn images(&self) -> bool {
        std::env::var_os("OPENVOICE_CUA_IMAGES").is_some_and(|v| v == "1")
    }
}

/// Today as (year, month, day) in this Mac's time zone, as `respond`'s
/// date: asked of `date`, off the runtime thread.
async fn today() -> Option<(i64, i64, i64)> {
    let out = tokio::process::Command::new("/bin/date")
        .arg("+%Y %m %d")
        .env("LC_ALL", "C")
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let mut parts = text.split_whitespace().map(|p| p.parse::<i64>().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

/// Python's `do_on_mac`: runs one computer-use task (Labs) and returns its
/// status and its result line, for the model. One task per host at a time.
/// `events`: where the task's events and questions go; without it the task
/// cannot ask.
pub async fn do_on_mac(
    worker: &Worker,
    text: &str,
    computer: &Computer,
    events: Option<&Events>,
) -> (&'static str, String) {
    let Some(engine) = ENGINE.get() else {
        return ("failed", "Failed: not_started".into());
    };
    if text.trim_matches(crate::noise::space).is_empty() {
        return ("empty", "No task was given.".into());
    }
    let Some(mut running) = Running::begin() else {
        return (
            "busy",
            "The Mac is busy with another task. Wait for it or stop it.".into(),
        );
    };
    let (_feed, alone) = Feed::join(engine);
    let emit = |data: Value| {
        if let Some(events) = events {
            let _ = events.send(("task", data));
        }
    };
    emit(json!({"state": "started", "text": text}));
    // Alone: a typed task opens the feed for itself.
    let (status, result, always_apps) = match engine.start(computer.foreground, alone).await {
        Err(e) => {
            engine.lost(&e);
            ("failed", format!("Failed: {}", e.code), Vec::new())
        }
        Ok(()) => {
            let desk = Arc::new(Live {
                engine,
                worker: worker.clone(),
                events: events.cloned(),
                started: Instant::now(),
            });
            // What the user says while the task runs (`desktop::say`).
            let spoken = std::mem::replace(&mut running.spoken, mpsc::unbounded_channel().1);
            let approved = engine.session_apps.lock().unwrap().clone();
            let day = today().await.unwrap_or((1970, 1, 1));
            let task = Task::new(
                text,
                computer.clone(),
                desk,
                running.stopped.clone(),
                spoken,
                approved,
                day,
            );
            let out = task.run().await;
            *engine.session_apps.lock().unwrap() = out.session_apps;
            (out.status, out.result, out.always_apps)
        }
    };
    if status == "failed" {
        // The task reports worker errors as results: start afresh next time.
        *engine.input.lock().unwrap() = None;
    }
    emit(json!({"state": "ended", "text": result, "status": status, "always_apps": always_apps}));
    if status == "done" && worker.screen_stays_from_chat() {
        // The other results are built by code.
        return ("done", "Done.".into());
    }
    (status, result)
}

/// The answers computer-use tasks gave, for follow-ups: only their hashes
/// (`noted_key`), never their text, since an answer can quote the user's
/// files. Kept on disk so a restart doesn't turn them back into plain
/// sentences, which a small model copied instead of running a task.
pub struct MacAnswers {
    file: PathBuf,
    keys: VecDeque<String>,
}

impl MacAnswers {
    const KEPT: usize = 50;

    /// `mac-answers.json` in the data folder (OPENVOICE_DATA_DIR).
    pub fn file() -> PathBuf {
        crate::notes::data_dir().join("mac-answers.json")
    }

    /// What `file` holds; nothing when it is missing or not such a list.
    pub fn load(file: PathBuf) -> Self {
        let read = || serde_json::from_slice::<Value>(&fs::read(&file).ok()?).ok();
        let hash =
            |k: &&str| k.len() == 64 && k.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        let mut keys: VecDeque<String> = read()
            .as_ref()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(hash)
            .map(str::to_owned)
            .collect();
        while keys.len() > Self::KEPT {
            keys.pop_front();
        }
        Self { file, keys }
    }

    /// Whether a task gave this answer.
    pub fn holds(&self, answer: &str) -> bool {
        self.keys.contains(&noted_key(answer))
    }

    /// Notes an answer a task gave and saves the list. A folder that can't
    /// be written only costs follow-ups their marking.
    pub fn add(&mut self, answer: &str) {
        self.keys.push_back(noted_key(answer));
        while self.keys.len() > Self::KEPT {
            self.keys.pop_front();
        }
        let _ = self.save();
    }

    fn save(&self) -> std::io::Result<()> {
        if let Some(dir) = self.file.parent() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&self.file)?;
        file.write_all(json!(self.keys).to_string().as_bytes())?;
        // A file that was already there keeps its old mode otherwise.
        file.set_permissions(fs::Permissions::from_mode(0o600))
    }
}

/// Python's `as_mac_calls`: history messages with each answer a Mac task
/// gave preceded by its `do_on_mac` call and result. Shown as plain
/// sentences, earlier Mac answers were copied by the model; shown as the
/// call and its result, it calls the tool again.
pub fn as_mac_calls(history: &[Value], answers: &MacAnswers) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(history.len());
    for (i, turn) in history.iter().enumerate() {
        let content = turn["content"].as_str().unwrap_or_default();
        let asked = out.last().filter(|before| before["role"] == "user");
        if let Some(asked) = asked
            && turn["role"] == "assistant"
            && answers.holds(content)
        {
            let id = format!("mac-{i}");
            // As `json.dumps({"task": ...})` writes it.
            let mut arguments = String::from("{\"task\": ");
            py_ascii_string(
                &mut arguments,
                asked["content"].as_str().unwrap_or_default(),
            );
            arguments.push('}');
            out.push(json!({"role": "assistant", "content": "", "tool_calls": [
                {"id": id, "type": "function",
                 "function": {"name": "do_on_mac", "arguments": arguments}}]}));
            out.push(json!({"role": "tool", "tool_call_id": id, "content": content}));
        }
        out.push(turn.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Value {
        serde_json::from_str(include_str!("../../tests/fixtures/desktop-parity.json")).unwrap()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "openvoice-mac-answers-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn earlier_mac_answers_become_calls_as_in_python() {
        let cases = fixture();
        let cases = cases["as_mac_calls"].as_array().unwrap();
        assert!(cases.len() > 3);
        for (n, case) in cases.iter().enumerate() {
            let dir = scratch(&format!("calls-{n}"));
            let mut answers = MacAnswers::load(dir.join("mac-answers.json"));
            for answer in case["answers"].as_array().unwrap() {
                answers.add(answer.as_str().unwrap());
            }
            let got = as_mac_calls(case["history"].as_array().unwrap(), &answers);
            assert_eq!(Value::from(got), case["out"], "{case}");
            // A case without answers never made the folder.
            let _ = fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn mac_answers_are_kept_private_and_survive_a_restart() {
        let dir = scratch("kept");
        let file = dir.join("deep").join("mac-answers.json");
        let mut answers = MacAnswers::load(file.clone());
        assert!(!answers.holds("Opened Calculator."));
        for n in 0..=MacAnswers::KEPT {
            answers.add(&format!("Answer {n}."));
        }
        // "[To S1] " and surrounding space are not part of an answer.
        assert!(answers.holds("  [To S1] Answer 50. "));
        assert!(!answers.holds("Answer 0."), "only the newest are kept");
        let mode = |p: &PathBuf| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&file), mode(&dir.join("deep"))), (0o600, 0o700));
        let text = fs::read_to_string(&file).unwrap();
        assert!(!text.contains("Answer"), "hashes only");
        let again = MacAnswers::load(file.clone());
        assert!(again.holds("Answer 1.") && again.holds("Answer 50.") && !again.holds("Answer 0."));
        // A file that is not such a list holds nothing; other entries are dropped.
        for junk in [
            "{}".to_owned(),
            "not json".to_owned(),
            format!(r#"["{}", 1, "xyz", "{}"]"#, "a".repeat(64), "A".repeat(64)),
        ] {
            fs::write(&file, &junk).unwrap();
            let loaded = MacAnswers::load(file.clone());
            assert_eq!(
                loaded.keys.len(),
                usize::from(junk.starts_with('[')),
                "{junk}"
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
