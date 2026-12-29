// The host's side of the engine worker (`host/workers/desktop_worker.py`),
// as the prototype's `host/sessions/desktop_client.py`. The worker runs under the
// engine's own Python and answers one JSON line per request line. A call
// that hangs or a worker that dies costs one failed call: the worker is
// killed and the next call starts a fresh one.

use std::{ffi::OsString, path::PathBuf, process::Stdio, time::Duration};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::Mutex,
    time::timeout,
};

/// Replies carry base64 images.
const MAX_REPLY: usize = 64 << 20;
const REAP: Duration = Duration::from_secs(2);

/// What a call failed with: a fixed word (`worker_failed`, or the worker's
/// own code such as `not_found`) and a detail for the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerError {
    pub code: String,
    pub detail: String,
}

fn failed(detail: &str) -> WorkerError {
    WorkerError {
        code: "worker_failed".into(),
        detail: detail.into(),
    }
}

struct Process {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

#[derive(Default)]
struct State {
    process: Option<Process>,
    next: u64,
}

pub struct DesktopWorker {
    python: PathBuf,
    args: Vec<OsString>,
    action_timeout: Duration,
    state: Mutex<State>,
}

/// How much longer than an ordinary action `op` may take. The worker gives
/// these more time (30 s, 60 s; 20 s is an ordinary action's whole time), and
/// ends what it started when that is over. Killed before, it would leave a
/// shortcut running that the user is told has failed.
fn longer(op: &str) -> Duration {
    Duration::from_secs(match op {
        "run_shortcut" | "zip_files" => 50,
        "new_document" => 30, // and 10 s to bring TextEdit forward
        "mail_draft" | "read_file" => 20,
        "list_shortcuts" => 10,
        _ => 0,
    })
}

/// The worker's environment: this process's without the host's own
/// settings. The engine's Python finds its own packages, and PYTHON* would
/// point it at the host's; OPENVOICE_* carries the host's token and API
/// keys, which the engine never needs.
fn environment(
    own: impl Iterator<Item = (OsString, OsString)>,
) -> impl Iterator<Item = (OsString, OsString)> {
    // The engine reads the window after every action (up to 5 s; 2 s per
    // click measured); the task reads after each reply anyway, so the
    // engine's own read only costs time.
    const POSTWRITE: &str = "COMPUTER_USE_POSTWRITE_OBSERVATION_MS";
    let mut kept: Vec<_> = own
        .filter(|(name, _)| {
            let name = name.to_string_lossy();
            !(name.starts_with("PYTHON") || name.starts_with("OPENVOICE_"))
        })
        .collect();
    if !kept.iter().any(|(name, _)| name == POSTWRITE) {
        kept.push((POSTWRITE.into(), "1".into()));
    }
    kept.into_iter()
}

impl DesktopWorker {
    /// `python`: the engine's interpreter (OPENVOICE_CUA_PYTHON). `args`:
    /// what it runs, the worker script. `action_timeout`: how long an
    /// ordinary action's request and reply may take (`longer`: the others).
    pub fn new(python: PathBuf, args: Vec<OsString>, action_timeout: Duration) -> Self {
        Self {
            python,
            args,
            action_timeout,
            state: Mutex::default(),
        }
    }

    fn spawn(&self) -> std::io::Result<Process> {
        let mut child = Command::new(&self.python)
            .args(&self.args)
            .env_clear()
            .envs(environment(std::env::vars_os()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(std::io::Error::other("no pipes"));
        };
        Ok(Process {
            child,
            stdin,
            stdout: BufReader::new(stdout),
        })
    }

    /// Whether the worker that answered last still runs.
    pub async fn alive(&self) -> bool {
        let mut state = self.state.lock().await;
        (state.process.as_mut()).is_some_and(|p| matches!(p.child.try_wait(), Ok(None)))
    }

    /// One request and its reply's `result`. Calls run one at a time.
    pub async fn call(&self, op: &str, args: Value) -> Result<Value, WorkerError> {
        let mut state = self.state.lock().await;
        self.exchange(&mut state, op, args).await
    }

    async fn exchange(
        &self,
        state: &mut State,
        op: &str,
        args: Value,
    ) -> Result<Value, WorkerError> {
        // Taken out for the exchange and put back after a whole reply: a
        // call that is dropped in between takes its worker with it
        // (`kill_on_drop`), so no later call reads the rest of its reply.
        let alive = |p: &mut Process| matches!(p.child.try_wait(), Ok(None));
        let mut process = match state.process.take_if(alive) {
            Some(process) => process,
            None => self.spawn().map_err(|_| {
                eprintln!("desktop worker op={op} spawn failed");
                failed("cannot start worker")
            })?,
        };
        state.next += 1;
        let id = state.next;
        // One limit for the request and its reply.
        let reply = timeout(
            self.action_timeout + longer(op),
            reply(&mut process, id, op, args),
        )
        .await;
        let reply = match reply.unwrap_or(Err("timeout")) {
            Ok(reply) => {
                state.process = Some(process);
                reply
            }
            Err(why) => {
                kill(process).await;
                eprintln!("desktop worker op={op} {why}");
                return Err(failed(if why == "timeout" {
                    "timeout"
                } else {
                    "worker exited"
                }));
            }
        };
        let ok = reply["ok"] == true;
        // A fixed word, never what the screen or the user said.
        let code = reply["error"]["code"].as_str().unwrap_or("error");
        if !ok {
            return Err(WorkerError {
                code: code.into(),
                detail: reply["error"]["detail"].as_str().unwrap_or_default().into(),
            });
        }
        Ok(reply["result"].clone())
    }

    /// Asks the worker to close, then stops it. The host's own worker ends
    /// with the host, when its input closes.
    #[cfg(test)]
    pub async fn close(&self) {
        let mut state = self.state.lock().await;
        if state
            .process
            .as_mut()
            .is_some_and(|p| matches!(p.child.try_wait(), Ok(None)))
        {
            let _ = self.exchange(&mut state, "close", json!({})).await;
        }
        if let Some(process) = state.process.take() {
            kill(process).await;
        }
    }
}

/// Writes the request and reads lines until the reply with its id. A line
/// that is no JSON object means the worker is broken.
async fn reply(
    process: &mut Process,
    id: u64,
    op: &str,
    args: Value,
) -> Result<Value, &'static str> {
    let mut line = json!({"id": id, "op": op, "args": args}).to_string();
    line.push('\n');
    let write = async {
        process.stdin.write_all(line.as_bytes()).await?;
        process.stdin.flush().await
    };
    write.await.map_err(|_| "died")?;
    loop {
        let mut raw = Vec::new();
        let mut limited = (&mut process.stdout).take(MAX_REPLY as u64);
        if !matches!(limited.read_until(b'\n', &mut raw).await, Ok(1..)) {
            return Err("died");
        }
        let reply: Value = serde_json::from_slice(&raw).map_err(|_| "died")?;
        if !reply.is_object() {
            return Err("died");
        }
        if reply["id"] == id {
            return Ok(reply);
        }
    }
}

/// Stops the worker and reaps it, so its pipes close.
async fn kill(mut process: Process) {
    let _ = process.child.start_kill();
    drop(process.stdin);
    let _ = timeout(REAP, process.child.wait()).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    // A stand-in worker in sh, run as `/bin/sh <script>`: "click" hangs,
    // "read" exits, "bad" answers an error, "list" answers no object.
    const FAKE: &str = r#"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/')
  case "$line" in
    *'"op":"click"'*) exec sleep 30 ;;
    *'"op":"read"'*) exit 1 ;;
    *'"op":"scroll"'*) while :; do echo "{\"id\":0,\"ok\":true}"; sleep 0.1; done ;;
    *'"op":"zip_files"'*) sleep 1; echo "{\"id\":$id,\"ok\":true,\"result\":{\"path\":\"~/a.zip\"}}" ;;
    *'"op":"bad"'*) echo "{\"id\":$id,\"ok\":false,\"error\":{\"code\":\"not_found\",\"detail\":\"x\"}}" ;;
    *'"op":"list"'*) echo "[1]" ;;
    *'"op":"noise"'*) echo "{\"id\":0,\"ok\":true}"; echo "{\"id\":$id,\"ok\":true,\"result\":{\"late\":true}}" ;;
    *'"op":"close"'*) echo "{\"id\":$id,\"ok\":true,\"result\":{}}" ;;
    *) echo "{\"id\":$id,\"ok\":true,\"result\":{\"apps\":[{\"id\":1}],\"pid\":$$}}" ;;
  esac
done
"#;

    fn worker(action_timeout: Duration) -> DesktopWorker {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let script = std::env::temp_dir().join(format!(
            "openvoice-desktop-worker-{}-{}.sh",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&script, FAKE).unwrap();
        DesktopWorker::new("/bin/sh".into(), vec![script.into()], action_timeout)
    }

    async fn done(worker: DesktopWorker) {
        worker.close().await;
        let _ = std::fs::remove_file(&worker.args[0]);
    }

    const LONG: Duration = Duration::from_secs(20);

    #[tokio::test]
    async fn a_call_gets_its_result() {
        let w = worker(LONG);
        let result = w.call("list_apps", json!({})).await.unwrap();
        assert_eq!(result["apps"], json!([{"id": 1}]));
        // A line for another request is skipped.
        assert_eq!(
            w.call("noise", json!({})).await.unwrap(),
            json!({"late": true})
        );
        done(w).await;
    }

    #[tokio::test]
    async fn an_error_reply_gives_its_code() {
        let w = worker(LONG);
        let error = w.call("bad", json!({})).await.unwrap_err();
        assert_eq!(
            (error.code.as_str(), error.detail.as_str()),
            ("not_found", "x")
        );
        // The worker itself is fine: the same one answers the next call.
        let first = w.call("list_apps", json!({})).await.unwrap();
        let second = w.call("list_apps", json!({})).await.unwrap();
        assert_eq!(first["pid"], second["pid"]);
        done(w).await;
    }

    #[tokio::test]
    async fn a_hung_or_dead_worker_fails_one_call_and_is_started_again() {
        let w = worker(Duration::from_millis(300));
        let before = w.call("list_apps", json!({})).await.unwrap();
        let started = Instant::now();
        assert_eq!(
            w.call("click", json!({})).await.unwrap_err(),
            failed("timeout")
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        let after = w.call("list_apps", json!({})).await.unwrap();
        assert_ne!(before["pid"], after["pid"]);
        assert_eq!(
            w.call("read", json!({})).await.unwrap_err(),
            failed("worker exited")
        );
        assert_eq!(
            w.call("list", json!({})).await.unwrap_err(),
            failed("worker exited")
        );
        let last = w.call("list_apps", json!({})).await.unwrap();
        assert_ne!(after["pid"], last["pid"]);
        done(w).await;
    }

    #[tokio::test]
    async fn one_limit_holds_for_the_whole_exchange() {
        let limit = Duration::from_secs(5);
        // Replies to another request, one after the other.
        let w = worker(Duration::from_millis(300));
        let chatter = timeout(limit, w.call("scroll", json!({}))).await;
        assert_eq!(chatter.expect("still waiting"), Err(failed("timeout")));
        assert!(w.call("list_apps", json!({})).await.is_ok());
        done(w).await;
        // A worker that reads nothing: the request fills the pipe.
        let args = vec!["30".into()];
        let deaf = DesktopWorker::new("/bin/sleep".into(), args, Duration::from_millis(300));
        let text = json!({"text": "x".repeat(1 << 20)});
        let blocked = timeout(limit, deaf.call("type_text", text)).await;
        assert_eq!(blocked.expect("still writing"), Err(failed("timeout")));
        deaf.close().await;
    }

    #[tokio::test]
    async fn a_dropped_call_leaves_no_worker_in_the_middle_of_it() {
        let w = worker(Duration::from_secs(2));
        let before = w.call("list_apps", json!({})).await.unwrap();
        // The caller goes away while the worker acts.
        let dropped = timeout(Duration::from_millis(200), w.call("click", json!({}))).await;
        assert!(dropped.is_err());
        // The next call has a worker of its own; the click is not sent again.
        let after = w.call("list_apps", json!({})).await.unwrap();
        assert_ne!(before["pid"], after["pid"]);
        done(w).await;
    }

    #[tokio::test]
    async fn an_action_the_worker_gives_more_time_is_waited_for() {
        // Three times what an ordinary action may take here.
        let w = worker(Duration::from_millis(300));
        let zipped = w.call("zip_files", json!({})).await;
        assert_eq!(zipped, Ok(json!({"path": "~/a.zip"})));
        done(w).await;
    }

    // The limits are the worker's own, in Python: one that is raised there
    // must be raised here.
    #[test]
    fn the_host_waits_longer_than_the_worker_does() {
        let worker = include_str!("../../../workers/desktop_worker.py");
        // The function whose limit it is, or whose default: the last `def`.
        let (mut def, mut seen) = ("", Vec::new());
        for line in worker.lines() {
            if let Some(name) = line.strip_prefix("def _") {
                def = name.split('(').next().unwrap();
            } else if line.contains("\"list_shortcuts\":") {
                def = "list_shortcuts"; // in the table of operations
            }
            let limits = line.split("timeout=").skip(1);
            let limits = limits.filter_map(|s| s.split([',', ')']).next()?.parse::<u64>().ok());
            seen.extend(limits.map(|s| (def, s)));
        }
        let most = |op: &str| 20 + longer(op).as_secs();
        for (def, limit) in &seen {
            let op = match *def {
                "shortcuts" => "run_shortcut",
                // The default of every tool the worker runs.
                "tool" => "read_file",
                other => other,
            };
            assert!(most(op) > *limit, "{def}: {limit} s");
        }
        assert!(seen.contains(&("shortcuts", 60)) && seen.contains(&("zip_files", 60)));
        assert!(seen.contains(&("list_shortcuts", 20)));
        // An operation of two steps takes both limits.
        let of = |name: &str| {
            let limits = seen.iter().filter(|(def, _)| *def == name);
            limits.map(|(_, limit)| limit).sum::<u64>()
        };
        assert_eq!((of("new_document"), of("show")), (30, 10));
        assert!(most("new_document") > 30 + 10);
    }

    #[tokio::test]
    async fn a_worker_that_cannot_start_fails_the_call() {
        let missing = DesktopWorker::new("/nonexistent/python".into(), vec!["x.py".into()], LONG);
        assert_eq!(
            missing.call("list_apps", json!({})).await.unwrap_err(),
            failed("cannot start worker")
        );
        missing.close().await;
    }

    #[test]
    fn the_worker_gets_none_of_the_hosts_settings_or_keys() {
        let own = [
            ("PATH", "/usr/bin"),
            ("PYTHONPATH", "/host"),
            ("PYTHONHOME", "/host"),
            ("OPENVOICE_TOKEN", "secret"),
            ("OPENVOICE_LLM_KEY", "sk-secret"),
            ("HOME", "/Users/me"),
        ]
        .map(|(k, v)| (OsString::from(k), OsString::from(v)));
        let mut names: Vec<_> = environment(own.into_iter())
            .map(|(k, v)| format!("{}={}", k.display(), v.display()))
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "COMPUTER_USE_POSTWRITE_OBSERVATION_MS=1",
                "HOME=/Users/me",
                "PATH=/usr/bin"
            ]
        );
        let set = [(
            OsString::from("COMPUTER_USE_POSTWRITE_OBSERVATION_MS"),
            OsString::from("250"),
        )];
        let kept: Vec<_> = environment(set.into_iter()).collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].1, "250");
    }
}
