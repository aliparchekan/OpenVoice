// Computer use (Labs), as the Python prototype's `host/sessions/desktop.py`:
// Agent mode does a task in the apps on this Mac. Here: the request's
// `computer` option, the stop words, and the one-task-at-a-time switch.
// `policy` holds the checks made before every action, `client` the link to
// the engine worker, `reply` and `screen` what the model sends and reads,
// `prompt` the text it is told, `task` the loop itself, `travel` the search
// for a flight or a hotel in the user's words and `agent` what
// Agent mode needs around a task: the engine and the `do_on_mac` tool.
// A listen session sends what is said during its task to the task
// (`say`), and a stop word stops it.
// "Python" in these comments is the Python prototype of computer use (kept in
// tests/fixtures/desktop_prototype), not the Python host in this repository, which has
// none. Each part is compared with the prototype's code itself: its functions
// (tests/fixtures/desktop-parity.json) and whole runs of its loop
// (tests/fixtures/desktop-runs.json).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use regex::Regex;
use serde_json::Value;
use tokio::sync::{mpsc, watch};

pub mod agent;
pub mod client;
pub mod policy;
pub mod prompt;
pub mod reply;
pub mod screen;
pub mod task;
mod travel;

/// Python's `ComputerOptions`: let Agent mode operate Mac apps. Off unless
/// the user turns it on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Computer {
    pub enabled: bool,
    /// `input: "foreground"`: apps may come to the front and text may be
    /// pasted. The default, "background", leaves the user's screen alone.
    pub foreground: bool,
    /// Bundle ids approved "always".
    pub apps: Vec<String>,
}

impl Computer {
    const MAX_APPS: usize = 100;

    /// The `computer` option of a request; `None` for one Python's strict
    /// model refuses (an unknown field, a wrong type, a bad bundle id).
    pub fn parse(given: Option<&Value>) -> Option<Self> {
        let mut out = Self::default();
        let Some(given) = given else {
            return Some(out);
        };
        for (field, value) in given.as_object()? {
            match field.as_str() {
                "enabled" => out.enabled = value.as_bool()?,
                "input" => {
                    out.foreground = match value.as_str()? {
                        "background" => false,
                        "foreground" => true,
                        _ => return None,
                    }
                }
                "apps" => {
                    let apps = value.as_array()?;
                    if apps.len() > Self::MAX_APPS {
                        return None;
                    }
                    out.apps = apps
                        .iter()
                        .map(|app| app.as_str().filter(|id| bundle_id(id)).map(str::to_owned))
                        .collect::<Option<_>>()?;
                }
                _ => return None,
            }
        }
        Some(out)
    }
}

/// The one task this host runs at a time: its number, its stop switch and
/// its ear.
struct Task {
    id: u64,
    stop: watch::Sender<bool>,
    say: mpsc::UnboundedSender<String>,
}

static RUNNING: Mutex<Option<Task>> = Mutex::new(None);

/// A task's place as the one running: dropped, the host is free again.
pub struct Running {
    /// No other task of this host has it: what was meant for one task
    /// (`say`, `stop_own`) never reaches the next.
    pub id: u64,
    /// Turns true when the task is stopped.
    pub stopped: watch::Receiver<bool>,
    /// What the user says while the task runs (`say`).
    pub spoken: mpsc::UnboundedReceiver<String>,
}

impl Running {
    /// Takes the place; `None` while another task runs ("busy").
    pub fn begin() -> Option<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut running = RUNNING.lock().unwrap();
        if running.is_some() {
            return None;
        }
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let (stop, stopped) = watch::channel(false);
        let (say, spoken) = mpsc::unbounded_channel();
        *running = Some(Task { id, stop, say });
        Some(Self {
            id,
            stopped,
            spoken,
        })
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        *RUNNING.lock().unwrap() = None;
    }
}

/// Whether a task runs now.
pub fn busy() -> bool {
    RUNNING.lock().unwrap().is_some()
}

/// Python's `task.say`: what the user said while task `id` runs goes to its
/// next step. False when that task runs no more.
pub fn say(id: u64, text: &str) -> bool {
    let running = RUNNING.lock().unwrap();
    (running.as_ref()).is_some_and(|task| task.id == id && task.say.send(text.to_owned()).is_ok())
}

/// Python's `stop_task`: stops the running task and answers its waiting
/// question no, so it ends now, stopped. MCP confirmations are left alone.
/// Returns whether a task was running.
pub fn stop_task() -> bool {
    stop(|_| true)
}

/// The same for task `id` alone. False when it runs no more.
pub fn stop_own(id: u64) -> bool {
    stop(|running| running == id)
}

fn stop(which: impl Fn(u64) -> bool) -> bool {
    let running = RUNNING.lock().unwrap();
    let Some(task) = running.as_ref().filter(|task| which(task.id)) else {
        return false;
    };
    // First, so the "no" wakes a stopped task.
    task.stop.send_replace(true);
    crate::respond::decline_task_questions();
    true
}

/// Python's `BUNDLE_ID`; the app checks "always" apps against the same rule.
fn bundle_id(id: &str) -> bool {
    (1..=200).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

const STOP_WORDS: &[&str] = &[
    "stop",
    "cancel",
    "nevermind",
    "停",
    "停止",
    "停下",
    "停一下",
    "别做了",
    "算了",
    "取消",
];
const FILLERS: &[&str] = &["um", "uh", "umm", "uhm"];
/// "No, stop" during a question is a stop.
const SOFTENERS: &[&str] = &["it", "that", "please", "now", "okay", "ok", "no"];

/// Python's `is_stop`: an utterance of stop words only, perhaps with fillers
/// (um, 呃, 嗯) and softeners (please, it, now, no) around them: "please stop
/// it" stops, "stop the timer at five" doesn't.
pub fn is_stop(heard: &str) -> bool {
    static PUNCT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\w\s']|_").unwrap());
    static NEVER_MIND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bnever\s+mind\b").unwrap());
    let lower = heard.to_lowercase();
    let text = PUNCT.replace_all(&lower, " ");
    let text = NEVER_MIND.replace_all(&text, "nevermind");
    let words: Vec<&str> = text
        .split_whitespace()
        .map(|w| w.trim_matches(['呃', '嗯']))
        .filter(|w| !w.is_empty())
        .collect();
    words.iter().any(|w| STOP_WORDS.contains(w))
        && words
            .iter()
            .all(|w| STOP_WORDS.contains(w) || FILLERS.contains(w) || SOFTENERS.contains(w))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn one_task_runs_at_a_time_and_stop_reaches_it() {
        let _alone = crate::respond::TASK_QUESTIONS.blocking_lock();
        assert!(!stop_task());
        let task = Running::begin().unwrap();
        assert!(Running::begin().is_none(), "busy");
        assert!(!*task.stopped.borrow());
        assert!(stop_task());
        assert!(*task.stopped.borrow());
        let old = task.id;
        drop(task);
        assert!(!stop_task());
        // What was meant for that task does not reach the next one.
        let mut next = Running::begin().unwrap();
        assert!(!say(old, "the blue one") && !stop_own(old));
        assert!(!*next.stopped.borrow() && next.spoken.try_recv().is_err());
        assert!(say(next.id, "the red one") && stop_own(next.id));
        assert!(*next.stopped.borrow());
        assert_eq!(next.spoken.try_recv().unwrap(), "the red one");
    }

    #[test]
    fn the_computer_option_is_off_by_default_and_strict() {
        assert_eq!(Computer::parse(None), Some(Computer::default()));
        assert_eq!(Computer::parse(Some(&json!({}))), Some(Computer::default()));
        assert_eq!(
            Computer::parse(Some(&json!({
                "enabled": true, "input": "foreground",
                "apps": ["com.apple.mail", "com.example.My-App2"],
            }))),
            Some(Computer {
                enabled: true,
                foreground: true,
                apps: vec!["com.apple.mail".into(), "com.example.My-App2".into()],
            })
        );
        let background = Computer::parse(Some(&json!({"input": "background"})));
        assert_eq!(background, Some(Computer::default()));
        let many = vec!["a.b"; 101];
        for refused in [
            json!(null),
            json!([]),
            json!({"enabled": true, "extra": 1}),
            json!({"enabled": 1}),
            json!({"enabled": "true"}),
            json!({"input": "front"}),
            // The prototype's approval "auto" (ask nothing) is not an option here.
            json!({"approval": "auto"}),
            json!({"approval": "task"}),
            json!({"apps": "com.apple.mail"}),
            json!({"apps": [""]}),
            json!({"apps": ["com.apple.mail\n"]}),
            json!({"apps": ["com apple"]}),
            json!({"apps": ["邮件"]}),
            json!({"apps": [1]}),
            json!({"apps": ["a".repeat(201)]}),
            json!({"apps": many}),
        ] {
            assert_eq!(Computer::parse(Some(&refused)), None, "{refused}");
        }
        assert!(Computer::parse(Some(&json!({"apps": vec!["a.b"; 100]}))).is_some());
        assert!(Computer::parse(Some(&json!({"apps": ["a".repeat(200)]}))).is_some());
    }

    #[test]
    fn stop_words_alone_stop() {
        for heard in ["stop", "嗯 停", "算了", "Never mind.", "um, cancel"] {
            assert!(is_stop(heard), "{heard}");
        }
        for heard in ["stop the timer at five", "", "don't stop"] {
            assert!(!is_stop(heard), "{heard}");
        }
    }

    #[test]
    fn softeners_around_a_stop_word_still_stop() {
        for heard in [
            "stop it",
            "Please stop.",
            "Okay, stop.",
            "cancel that",
            "No, stop.",
            "停下",
            "停一下",
            "stop now please",
            "OK stop",
            "nevermind",
        ] {
            assert!(is_stop(heard), "{heard}");
        }
    }

    #[test]
    fn softeners_alone_or_other_words_do_not_stop() {
        for heard in [
            "no",
            "please",
            "okay now",
            "stop the timer at five",
            "stop by the shop",
            "不要停",
        ] {
            assert!(!is_stop(heard), "{heard}");
        }
    }

    /// `check` and `is_stop` against what the Python functions gave
    /// (tests/fixtures/desktop_parity.py).
    #[test]
    fn checks_and_stop_words_match_python() {
        use super::policy::{Target, Verdict, check};
        use std::collections::HashSet;
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/desktop-parity.json")).unwrap();
        for row in fixture["is_stop"].as_array().unwrap() {
            assert_eq!(is_stop(row[0].as_str().unwrap()), row[1], "{row}");
        }
        let rows = fixture["check"].as_array().unwrap();
        assert!(rows.len() > 1500);
        // The prototype asks about keys only where they can send; this host
        // asks about these in every app.
        let mut stricter = HashSet::new();
        for row in rows {
            let s = |i: usize| row[i].as_str().unwrap();
            let target = Target {
                bundle_id: s(1),
                role: s(2),
                name: s(3),
                identifier: s(4),
                window_title: s(5),
            };
            let approved: HashSet<String> = row[7]
                .as_bool()
                .unwrap()
                .then(|| s(1).to_owned())
                .into_iter()
                .collect();
            let (verdict, reason) = check(s(0), &target, &approved, s(6));
            let verdict = match verdict {
                Verdict::Allow => "allow",
                Verdict::AskApp => "ask_app",
                Verdict::AskAction => "ask_action",
                Verdict::Refuse => "refuse",
            };
            if s(0) == "press_key" && (verdict, s(8)) == ("ask_action", "allow") {
                stricter.insert(s(6));
                continue;
            }
            assert_eq!((verdict, reason), (s(8), s(9)), "{row}");
        }
        let expected = ["⇧⌘D", "⌘Return", "ctrl+s", "control+s", "command+return"];
        assert_eq!(stricter, HashSet::from(expected));
    }
}
