// Respond mode (the Agent): POST /v1/respond, its SSE stream, MCP tools
// with POST /v1/confirm, and a listen session in respond mode.
use super::*;
use std::thread;

// An MCP server on stdio: `ring` acts (asks first), `clock` is read-only.
// It notes each tool it was told to call in the file `called`, beside it,
// and takes as long as `seconds` in a call's arguments says. With `says`
// it returns that text.
const SERVER: &str = r#"
import json, os, sys, time
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m:
        continue
    if m["method"] == "initialize":
        r = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "stub", "version": "1"}}
    elif m["method"] == "tools/list":
        r = {"tools": [
            {"name": "ring", "description": "Rings someone", "inputSchema": {"type": "object", "properties": {"who": {"type": "string"}}}},
            {"name": "clock", "description": "The time", "inputSchema": {"type": "object", "properties": {}}, "annotations": {"readOnlyHint": True}}]}
    else:
        p = m["params"]
        a = p["arguments"] if isinstance(p["arguments"], dict) else {}
        time.sleep(a.get("seconds", 0))
        with open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "called"), "a") as f:
            f.write(p["name"] + "\n")
        r = {"content": [{"type": "text", "text": a.get("says") or "called " + p["name"] + " " + json.dumps(p["arguments"], sort_keys=True)}]}
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#;

pub(super) struct Agent {
    pub(super) host: Host,
    pub(super) llm: TcpListener,
    _dir: Option<std::path::PathBuf>,
    /// Whether the model's context was looked up: once per host.
    discovered: std::cell::Cell<bool>,
    /// A talk asks whether its first words were for it, before anything
    /// else: they were.
    pub(super) talks: std::cell::Cell<bool>,
}

impl Agent {
    fn launch(mcp: bool) -> Self {
        Self::launch_with(mcp, None)
    }

    /// `labeller`: speaker labels on, with this test labeller.
    fn launch_with(mcp: bool, labeller: Option<&'static str>) -> Self {
        Self::launch_configured(mcp, labeller, |_| ())
    }

    /// `more`: the host's other settings.
    pub(super) fn launch_configured(
        mcp: bool,
        labeller: Option<&'static str>,
        more: impl FnOnce(&mut Command),
    ) -> Self {
        let llm = TcpListener::bind("127.0.0.1:0").unwrap();
        llm.set_nonblocking(true).unwrap();
        let dir = mcp.then(|| {
            let dir = std::env::temp_dir().join(format!(
                "openvoice-mcp-{}-{:?}",
                std::process::id(),
                thread::current().id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("server.py"), SERVER).unwrap();
            let _ = std::fs::remove_file(dir.join("called"));
            let config = json!({"mcpServers": {"stub": {
                "command": "/usr/bin/python3", "args": ["-I", dir.join("server.py")]}}});
            std::fs::write(dir.join("mcp.json"), config.to_string()).unwrap();
            dir
        });
        let host = Host::configured(|cmd, addr| {
            cmd.args(["--contract-asr", "--contract-polish"])
                .env("OPENVOICE_ASR_URL", format!("http://{addr}"))
                .env(
                    "OPENVOICE_LLM_URL",
                    format!("http://{}", llm.local_addr().unwrap()),
                );
            if let Some(dir) = &dir {
                cmd.env("OPENVOICE_MCP", dir.join("mcp.json"));
            }
            if let Some(labeller) = labeller {
                cmd.env("OPENVOICE_LABS", "1")
                    .env("OPENVOICE_EXPERIMENTAL_SPEAKERS", labeller);
            }
            more(cmd);
        });
        Self {
            host,
            llm,
            _dir: dir,
            discovered: Default::default(),
            talks: Default::default(),
        }
    }

    /// The model list, asked once, as Python's `room`: a context far above
    /// what respond asks for.
    fn models(&self, body: &str) {
        let (stream, _) = worker_request(&self.llm, "GET", "/v1/models", 0);
        reply(stream, 200, body);
    }

    /// The tools the MCP server was told to call so far, one a line.
    pub(super) fn called(&self) -> String {
        let file = self._dir.as_ref().unwrap().join("called");
        std::fs::read_to_string(file).unwrap_or_default()
    }

    /// The next chat request, which must be streamed.
    pub(super) fn chat(&self) -> (TcpStream, Value) {
        if self.talks.take() {
            is_for_us(&self.llm, "reply");
        }
        if !self.discovered.replace(true) {
            self.models(r#"{"data":[{"id":"experimental-polish-stub","max_model_len":32768}]}"#);
        }
        let (stream, body) = request(&self.llm, "/v1/chat/completions", 1 << 20);
        let payload: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["stream"], true);
        assert_eq!(payload["temperature"], 0);
        assert_eq!(payload["model"], "experimental-polish-stub");
        (stream, payload)
    }
}

/// The text model is asked whether something was said to the assistant, and
/// answers `word`: the question it got.
pub(super) fn is_for_us(llm: &TcpListener, word: &str) -> String {
    leans(llm, word, Value::Null)
}

/// As `is_for_us`, with how likely each word was.
pub(super) fn leans(llm: &TcpListener, word: &str, top: Value) -> String {
    let (chat, body) = request(llm, "/v1/chat/completions", 1 << 20);
    let asked: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(asked["max_tokens"], 3);
    let answer = json!({"choices":[{"message":{"content":word},"finish_reason":"stop",
                        "logprobs":{"content":[{"top_logprobs":top}]}}]});
    reply(chat, 200, &answer.to_string());
    asked["messages"][1]["content"].as_str().unwrap().to_owned()
}

/// A streamed chat completion: content pieces, or one tool call.
pub(super) fn streamed(pieces: &[&str], call: Option<(&str, &str)>, finish: &str) -> String {
    let mut body = String::new();
    for piece in pieces {
        let chunk = json!({"choices":[{"delta":{"content":piece},"finish_reason":null}]});
        body += &format!("data: {chunk}\n\n");
    }
    if let Some((name, arguments)) = call {
        let chunk = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1",
            "function":{"name":name,"arguments":arguments}}]},"finish_reason":null}]});
        body += &format!("data: {chunk}\n\n");
    }
    let end = json!({"choices":[{"delta":{},"finish_reason":finish}]});
    body + &format!("data: {end}\n\ndata: [DONE]\n\n")
}

fn post(host: &Host, path: &str, body: &str) -> thread::JoinHandle<(u16, Value)> {
    let (addr, path, body) = (host.addr, path.to_owned(), body.to_owned());
    thread::spawn(move || {
        let mut stream = TcpStream::connect_timeout(&addr, WAIT).unwrap();
        deadlines(&stream);
        write!(
            stream,
            "POST {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (head, json) = response.split_once("\r\n\r\n").unwrap();
        (
            head[9..12].parse().unwrap(),
            serde_json::from_str(json).unwrap(),
        )
    })
}

/// An SSE request; its events are read with `next_event`.
fn sse(host: &Host, body: &str) -> BufReader<TcpStream> {
    let mut stream = TcpStream::connect_timeout(&host.addr, WAIT).unwrap();
    deadlines(&stream);
    write!(
        stream,
        "POST /v1/respond?stream=1 HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        host.addr,
        body.len()
    )
    .unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert!(line.starts_with("HTTP/1.1 200"), "{line}");
    let mut sse = false;
    loop {
        line.clear();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" {
            break;
        }
        sse |= line.eq_ignore_ascii_case("content-type: text/event-stream\r\n");
    }
    assert!(sse);
    reader
}

fn next_event(reader: &mut BufReader<TcpStream>) -> (String, Value) {
    let (mut kind, mut data) = (String::new(), Value::Null);
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let line = line.trim_end();
        if let Some(k) = line.strip_prefix("event: ") {
            kind = k.to_owned();
        } else if let Some(d) = line.strip_prefix("data: ") {
            data = serde_json::from_str(d).unwrap();
        } else if line.is_empty() && !kind.is_empty() {
            return (kind, data);
        }
        // Chunk sizes of the chunked body are skipped.
    }
}

#[test]
fn respond_answers_typed_requests_with_history_and_selection() {
    let a = Agent::launch(false);
    let answer = post(
        &a.host,
        "/v1/respond",
        &json!({"request_id": "r1", "text": "Now in French.", "output_language": "fr",
                "history": [{"role": "user", "content": "Say hi."}, {"role": "assistant", "content": "Hi!"}],
                "context": {"selected_text": "See you at 3."},
                // Computer use (Labs) is off on this host: a valid option changes nothing.
                "computer": {"enabled": true, "input": "background", "apps": ["com.apple.mail"]}})
        .to_string(),
    );
    let (stream, payload) = a.chat();
    // No tools without OPENVOICE_TOOLS or MCP servers.
    assert!(payload.get("tools").is_none());
    assert_eq!(payload["max_tokens"], 400 + 2 * "See you at 3.".len());
    let messages = payload["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4);
    let system = messages[0]["content"].as_str().unwrap();
    assert!(system.starts_with("You are OpenVoice, a voice assistant"));
    assert!(system.contains("You have no tools that act on the computer"));
    assert!(system.ends_with("Write the answer in French."));
    assert_eq!(messages[1], json!({"role": "user", "content": "Say hi."}));
    assert_eq!(messages[2], json!({"role": "assistant", "content": "Hi!"}));
    assert_eq!(
        messages[3]["content"],
        "Request: Now in French.\n\nSelected text:\nSee you at 3.\n\n(Write the answer in French.)"
    );
    reply(
        stream,
        200,
        &streamed(&["Bien sûr, voici :\n\n", "\"À **15 h**.\""], None, "stop"),
    );
    let (status, result) = answer.join().unwrap();
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["request_id"], "r1");
    assert_eq!(result["mode"], "respond");
    assert_eq!(result["raw"], "Now in French.");
    // Bold and quotes go; this intro is not one Python removes.
    assert_eq!(result["text"], "Bien sûr, voici :\n\n\"À 15 h.\"");
    assert_eq!(result["warnings"], json!([]));
    assert_eq!(result["tool_calls"], json!([]));
    assert_eq!(result["models"], json!({"llm": "experimental-polish-stub"}));
    assert!(result["timings_ms"]["respond"].is_u64());

    // Cut off, at the length limit or by a content filter: never inserted.
    for reason in ["length", "content_filter"] {
        let answer = post(
            &a.host,
            "/v1/respond",
            r#"{"text":"Write an endless story."}"#,
        );
        let (stream, _) = a.chat();
        reply(stream, 200, &streamed(&["Once upon"], None, reason));
        let (status, result) = answer.join().unwrap();
        assert_eq!(status, 200);
        assert_eq!(
            (result["text"].clone(), result["warnings"].clone()),
            (json!(""), json!(["respond_failed"])),
            "{reason}"
        );
        assert!(
            result["request_id"]
                .as_str()
                .unwrap()
                .starts_with("experimental-")
        );
    }

    // No finish_reason at all, with or without [DONE]: an answer, as in
    // Python. Only "length" and "content_filter" mark a cut-off; servers
    // that leave the reason out would otherwise never answer (#357).
    for end in ["data: [DONE]\n\n", ""] {
        let answer = post(&a.host, "/v1/respond", r#"{"text":"Say hi."}"#);
        let (stream, _) = a.chat();
        let chunk = json!({"choices":[{"delta":{"content":"Hi!"}}]});
        reply(stream, 200, &format!("data: {chunk}\n\n{end}"));
        let (status, result) = answer.join().unwrap();
        assert_eq!(status, 200);
        assert_eq!(
            (result["text"].clone(), result["warnings"].clone()),
            (json!("Hi!"), json!([]))
        );
    }

    for (body, code) in [
        (r#"{"text":""}"#, "bad_request"),
        (
            r#"{"text":"x","history":[{"role":"tool","content":"y"}]}"#,
            "bad_request",
        ),
        (r#"{"text":"x","extra":1}"#, "bad_request"),
        (
            r#"{"text":"x","computer":{"enabled":true,"extra":1}}"#,
            "bad_request",
        ),
        (r#"{"text":"x","computer":{"enabled":1}}"#, "bad_request"),
        // There is no approval that asks nothing.
        (
            r#"{"text":"x","computer":{"approval":"auto"}}"#,
            "bad_request",
        ),
        (
            r#"{"text":"x","computer":{"apps":["not a bundle id"]}}"#,
            "bad_request",
        ),
        (
            r#"{"text":"x","output_language":"xx"}"#,
            "unsupported_option",
        ),
    ] {
        let (status, result) = post(&a.host, "/v1/respond", body).join().unwrap();
        assert_eq!(
            (status, &result["error"]["code"]),
            (400, &json!(code)),
            "{body}"
        );
    }
    let (status, result) = post(&a.host, "/v1/confirm", r#"{"id":"nope","approve":true}"#)
        .join()
        .unwrap();
    assert_eq!(
        (status, &result["error"]["code"]),
        (404, &json!("not_found"))
    );
    // A computer-use task's question takes a choice (Labs); none waits here.
    for (body, status, code) in [
        (r#"{"id":"nope","choice":"always"}"#, 404, "not_found"),
        (r#"{"id":"nope","choice":"maybe"}"#, 400, "bad_request"),
        (r#"{"id":"nope","choice":true}"#, 400, "bad_request"),
        (r#"{"id":"nope"}"#, 400, "bad_request"),
    ] {
        let (got, result) = post(&a.host, "/v1/confirm", body).join().unwrap();
        assert_eq!(
            (got, &result["error"]["code"]),
            (status, &json!(code)),
            "{body}"
        );
    }
    // The Stop button with no task running.
    let (status, result) = post(&a.host, "/v1/task/stop", "").join().unwrap();
    assert_eq!((status, result), (200, json!({"stopped": false})));
    let caps = capabilities(&a.host);
    assert!(
        caps["modes"]
            .as_array()
            .unwrap()
            .contains(&json!("respond"))
    );
    assert_eq!(caps["tools"], json!({"enabled": false, "mcp": []}));
}

#[test]
fn respond_streams_and_asks_before_an_mcp_action() {
    let a = Agent::launch(true);
    let caps = capabilities(&a.host);
    assert_eq!(
        caps["tools"],
        json!({"enabled": false, "mcp": ["clock", "ring"]})
    );

    // A plain request cannot ask: the action is declined, not run.
    let answer = post(&a.host, "/v1/respond", r#"{"text":"Ring Sam."}"#);
    let (stream, payload) = a.chat();
    let names: Vec<&str> = payload["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["ring", "clock"]);
    let system = payload["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains("Today is ") && system.contains("Some tools act on"));
    reply(
        stream,
        200,
        &streamed(&[], Some(("ring", r#"{"who":"Sam"}"#)), "tool_calls"),
    );
    let (stream, payload) = a.chat();
    let messages = payload["messages"].as_array().unwrap();
    assert_eq!(messages[2]["tool_calls"][0]["function"]["name"], "ring");
    assert_eq!(messages[3]["role"], "tool");
    assert!(
        messages[3]["content"]
            .as_str()
            .unwrap()
            .starts_with("Not done")
    );
    reply(
        stream,
        200,
        &streamed(&["I can't do that here."], None, "stop"),
    );
    let (_, result) = answer.join().unwrap();
    assert_eq!(
        result["tool_calls"],
        json!([{"name": "ring", "arguments": {"who": "Sam"}, "ms": 0, "approved": false}])
    );

    // A read-only tool runs without asking; a call written as text counts.
    let answer = post(&a.host, "/v1/respond", r#"{"text":"What time is it?"}"#);
    let (stream, _) = a.chat();
    reply(stream, 200, &streamed(&["clock{}"], None, "stop"));
    let (stream, payload) = a.chat();
    assert_eq!(payload["messages"][3]["content"], "called clock {}");
    reply(stream, 200, &streamed(&["It is noon."], None, "stop"));
    let (_, result) = answer.join().unwrap();
    assert_eq!(result["text"], "It is noon.");
    assert_eq!(result["tool_calls"][0]["name"], "clock");
    assert!(result["tool_calls"][0].get("approved").is_none());

    // Streamed: the action asks, POST /v1/confirm answers, the tool runs.
    let mut events = sse(&a.host, r#"{"text":"Ring Sam."}"#);
    let (chat, _) = a.chat();
    reply(
        chat,
        200,
        &streamed(&[], Some(("ring", r#"{"who":"Sam"}"#)), "tool_calls"),
    );
    let (kind, confirm) = next_event(&mut events);
    assert_eq!(kind, "confirm");
    assert_eq!(confirm["name"], "ring");
    assert_eq!(confirm["label"], "stub: ring");
    assert_eq!(confirm["arguments"], json!({"who": "Sam"}));
    assert_eq!(confirm["timeout_s"], 60);
    let id = confirm["id"].as_str().unwrap();
    assert_eq!(id.len(), 32);
    let (status, answered) = post(
        &a.host,
        "/v1/confirm",
        &json!({"id": id, "approve": true}).to_string(),
    )
    .join()
    .unwrap();
    assert_eq!(status, 200);
    assert_eq!(answered, json!({"id": id, "approve": true}));
    assert_eq!(
        next_event(&mut events),
        (
            "tool".into(),
            json!({"name": "ring", "arguments": {"who": "Sam"}})
        )
    );
    let (chat, payload) = a.chat();
    assert_eq!(
        payload["messages"][3]["content"],
        "Done. called ring {\"who\": \"Sam\"} Tell the user in one short sentence what was done."
    );
    reply(chat, 200, &streamed(&["Ringing ", "Sam."], None, "stop"));
    assert_eq!(
        next_event(&mut events),
        ("delta".into(), json!({"text": "Ringing "}))
    );
    assert_eq!(
        next_event(&mut events),
        ("delta".into(), json!({"text": "Sam."}))
    );
    let (kind, result) = next_event(&mut events);
    assert_eq!(kind, "final");
    assert_eq!(result["text"], "Ringing Sam.");
    assert_eq!(result["tool_calls"][0]["approved"], true);
}

#[test]
fn listen_respond_forwards_the_answer_as_it_is_written() {
    let a = Agent::launch(true);
    let mut ws = a.host.connect("", &[]);
    let mut input = start();
    input["options"] = json!({"mode": "respond", "request_id": "case",
        "history": [{"role": "user", "content": "Hi."}, {"role": "assistant", "content": "Hello!"}]});
    ready(&mut ws, input);
    let mut ws = send_audio(ws, &[vec![3; 640]]);
    reply(
        a.host.upload(&[3; 640]),
        200,
        &json!({"text": "Ring Sam.", "language": "en"}).to_string(),
    );
    assert_eq!(event(&mut ws, "transcript")["raw"], "Ring Sam.");
    let (chat, payload) = a.chat();
    assert_eq!(
        payload["messages"][1],
        json!({"role": "user", "content": "Hi."})
    );
    assert_eq!(
        payload["messages"][3],
        json!({"role": "user", "content": "Ring Sam."})
    );
    reply(
        chat,
        200,
        &streamed(&[], Some(("ring", r#"{"who":"Sam"}"#)), "tool_calls"),
    );
    let confirm = event(&mut ws, "confirm");
    assert_eq!(confirm["utterance"], 1);
    // After stop the socket is not read: the app answers by POST.
    let id = confirm["id"].as_str().unwrap();
    let (status, _) = post(
        &a.host,
        "/v1/confirm",
        &json!({"id": id, "approve": false}).to_string(),
    )
    .join()
    .unwrap();
    assert_eq!(status, 200);
    let (chat, payload) = a.chat();
    assert!(
        payload["messages"][5]["content"]
            .as_str()
            .unwrap()
            .starts_with("The user declined")
    );
    reply(chat, 200, &streamed(&["OK, I won't."], None, "stop"));
    assert_eq!(
        event(&mut ws, "delta"),
        json!({"type": "delta", "utterance": 1, "text": "OK, I won't."})
    );
    let value = event(&mut ws, "final");
    let r = &value["result"];
    assert_eq!(r["mode"], "respond");
    assert_eq!(r["text"], "OK, I won't.");
    assert_eq!(r["tool_calls"][0]["approved"], false);
    assert!(r["timings_ms"]["respond"].is_u64());
    done(&mut ws);
}

/// An MCP server that writes the names of its environment to a file named
/// by its first argument, then serves no tools.
const ENV_SERVER: &str = r#"
import json, os, sys
with open(sys.argv[1], "w") as f:
    json.dump(sorted(os.environ), f)
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m:
        continue
    r = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "env", "version": "1"}} \
        if m["method"] == "initialize" else {"tools": []}
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#;

/// As the MCP SDK: a server gets a few of the host's variables, with or
/// without `env`, then its own; never the rest, such as a model's API key.
/// An `env` that is not an object skips the server, as Python's
/// StdioServerParameters refuses it.
#[test]
fn mcp_servers_get_only_safe_variables_and_their_own() {
    let dir = std::env::temp_dir().join(format!("openvoice-mcp-env-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("server.py"), ENV_SERVER).unwrap();
    let server = |name: &str, env: Option<Value>| {
        let mut config = json!({"command": "/usr/bin/python3",
            "args": ["-I", dir.join("server.py"), dir.join(format!("{name}.json"))]});
        if let Some(env) = env {
            config["env"] = env;
        }
        config
    };
    let config = json!({"mcpServers": {
        "plain": server("plain", None),
        "null": server("null", Some(Value::Null)),
        "empty": server("empty", Some(json!({}))),
        "own": server("own", Some(json!({"OWN": "1"}))),
        "bad": server("bad", Some(json!(["OWN"]))),
    }});
    std::fs::write(dir.join("mcp.json"), config.to_string()).unwrap();
    let llm = TcpListener::bind("127.0.0.1:0").unwrap();
    let _host = Host::configured(|cmd, addr| {
        cmd.args(["--contract-asr", "--contract-polish"])
            .env("OPENVOICE_ASR_URL", format!("http://{addr}"))
            .env("OPENVOICE_MCP", dir.join("mcp.json"))
            .env(
                "OPENVOICE_LLM_URL",
                format!("http://{}", llm.local_addr().unwrap()),
            )
            .env("PATH", "/usr/bin:/bin")
            .env("OPENVOICE_TEST_SECRET", "key")
            .env("TERM", "() { :; }");
    });
    let seen = |name: &str| -> Vec<String> {
        let path = dir.join(format!("{name}.json"));
        for _ in 0..100 {
            if let Ok(text) = std::fs::read_to_string(&path)
                && let Ok(names) = serde_json::from_str(&text)
            {
                return names;
            }
            thread::sleep(Duration::from_millis(50));
        }
        panic!("{name} did not start");
    };
    for name in ["plain", "null", "empty", "own"] {
        let names = seen(name);
        assert!(names.iter().any(|n| n == "PATH"), "{name}: {names:?}");
        assert!(
            !names
                .iter()
                .any(|n| n == "OPENVOICE_TEST_SECRET" || n == "OPENVOICE_MCP"),
            "{name}: {names:?}"
        );
        // A shell function is never passed on.
        assert!(!names.iter().any(|n| n == "TERM"), "{name}: {names:?}");
        assert_eq!(
            names.iter().any(|n| n == "OWN"),
            name == "own",
            "{name}: {names:?}"
        );
    }
    assert!(!dir.join("bad.json").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

// As Python: a spoken answer is read as a transcription, so a cough alone
// leaves the action waiting rather than declining it; "Yes." then approves.
#[test]
fn a_cough_while_an_action_waits_keeps_it_waiting() {
    let a = Agent::launch(true);
    let mut ws = a.host.connect("", &[]);
    let mut input = start();
    input["vad"]["model"] = json!("level");
    input["options"] = json!({"mode": "respond", "request_id": "case"});
    ready(&mut ws, input);
    let say = |ws: &mut Socket, n: u64, text: &str| {
        let audio = [(-6000i16).to_le_bytes().repeat(16 * 300), vec![0; 32 * 600]].concat();
        for part in audio.chunks(64000) {
            ws.send(Message::binary(part.to_vec())).unwrap();
        }
        assert_eq!(event(ws, "speech_start")["utterance"], n);
        assert_eq!(event(ws, "speech_end")["utterance"], n);
        let (asr, _) = request(&a.host.stub, "/v1/audio/transcriptions", 1 << 22);
        reply(
            asr,
            200,
            &json!({"text": text, "language": "en"}).to_string(),
        );
    };
    say(&mut ws, 1, "Ring Sam.");
    assert_eq!(event(&mut ws, "transcript")["raw"], "Ring Sam.");
    let (chat, _) = a.chat();
    reply(
        chat,
        200,
        &streamed(&[], Some(("ring", r#"{"who":"Sam"}"#)), "tool_calls"),
    );
    assert_eq!(event(&mut ws, "confirm")["utterance"], 1);
    say(&mut ws, 2, "Cough.");
    say(&mut ws, 3, "Yes.");
    assert_eq!(
        event(&mut ws, "transcript"),
        json!({"type": "transcript", "utterance": 3, "raw": "Yes.", "answer": "yes"})
    );
    assert_eq!(event(&mut ws, "tool")["name"], "ring");
    let (chat, payload) = a.chat();
    assert!(
        payload["messages"][3]["content"]
            .as_str()
            .unwrap()
            .starts_with("Done. called ring")
    );
    reply(chat, 200, &streamed(&["Ringing Sam."], None, "stop"));
    event(&mut ws, "delta");
    let value = event(&mut ws, "final");
    assert_eq!(value["utterance"], 1);
    assert_eq!(value["result"]["tool_calls"][0]["approved"], true);
    stop(&mut ws);
    done(&mut ws);
}

// As Python, whose reply tasks run side by side: an answer spoken while
// another is still being recognised is a reply too, not a new request
// that waits behind the action.
#[test]
fn answers_to_an_action_are_recognised_side_by_side() {
    let a = Agent::launch(true);
    let mut ws = a.host.connect("", &[]);
    let mut input = start();
    input["vad"]["model"] = json!("level");
    input["options"] = json!({"mode": "respond", "request_id": "case"});
    ready(&mut ws, input);
    // An utterance up to its upload, which is left unanswered.
    let speak = |ws: &mut Socket, n: u64| {
        let audio = [(-6000i16).to_le_bytes().repeat(16 * 300), vec![0; 32 * 600]].concat();
        for part in audio.chunks(64000) {
            ws.send(Message::binary(part.to_vec())).unwrap();
        }
        assert_eq!(event(ws, "speech_start")["utterance"], n);
        assert_eq!(event(ws, "speech_end")["utterance"], n);
        request(&a.host.stub, "/v1/audio/transcriptions", 1 << 22).0
    };
    let heard = |stream: TcpStream, text: &str| {
        reply(
            stream,
            200,
            &json!({"text": text, "language": "en"}).to_string(),
        )
    };
    heard(speak(&mut ws, 1), "Ring Sam.");
    assert_eq!(event(&mut ws, "transcript")["raw"], "Ring Sam.");
    let (chat, _) = a.chat();
    reply(
        chat,
        200,
        &streamed(&[], Some(("ring", r#"{"who":"Sam"}"#)), "tool_calls"),
    );
    assert_eq!(event(&mut ws, "confirm")["utterance"], 1);
    let cough = speak(&mut ws, 2);
    // Still recognising the cough: the yes is uploaded all the same.
    let yes = speak(&mut ws, 3);
    heard(yes, "Yes.");
    assert_eq!(
        event(&mut ws, "transcript"),
        json!({"type": "transcript", "utterance": 3, "raw": "Yes.", "answer": "yes"})
    );
    assert_eq!(event(&mut ws, "tool")["name"], "ring");
    heard(cough, "Cough.");
    let (chat, _) = a.chat();
    reply(chat, 200, &streamed(&["Ringing Sam."], None, "stop"));
    event(&mut ws, "delta");
    let value = event(&mut ws, "final");
    assert_eq!(value["utterance"], 1);
    assert_eq!(value["result"]["tool_calls"][0]["approved"], true);
    stop(&mut ws);
    done(&mut ws);
}

/// As Python's `room`: the answer's `max_tokens` is capped at the context
/// the model's server reports. A lookup that fails is tried again; one
/// that works is kept.
#[test]
fn respond_caps_its_answer_at_the_models_context() {
    let a = Agent::launch(false);
    a.discovered.set(true);
    let ask = |models: Option<&str>, wanted: Value| {
        let answer = post(&a.host, "/v1/respond", r#"{"text":"Hi."}"#);
        if let Some(body) = models {
            a.models(body);
        }
        let (stream, payload) = a.chat();
        assert_eq!(payload["max_tokens"], wanted);
        reply(stream, 200, &streamed(&["Hello."], None, "stop"));
        let (status, result) = answer.join().unwrap();
        assert_eq!((status, result["text"].clone()), (200, json!("Hello.")));
    };
    // Not JSON: what respond asks for, and the next request asks again.
    ask(Some("oops"), json!(400));
    ask(
        Some(r#"{"data":[{"id":"other"},{"id":"experimental-polish-stub","max_model_len":300}]}"#),
        json!(300),
    );
    // Kept: no lookup.
    ask(None, json!(300));
}

/// A context given as text makes Python's `min` raise: the answer fails
/// before the model is asked, and keeps failing.
#[test]
fn respond_fails_on_a_context_given_as_text() {
    let a = Agent::launch(false);
    a.discovered.set(true);
    for models in [
        Some(r#"{"data":[{"id":"experimental-polish-stub","max_model_len":"4096"}]}"#),
        None,
    ] {
        let answer = post(&a.host, "/v1/respond", r#"{"text":"Hi."}"#);
        if let Some(body) = models {
            a.models(body);
        }
        let (status, result) = answer.join().unwrap();
        assert_eq!(status, 200);
        assert_eq!(result["warnings"], json!(["respond_failed"]));
    }
    assert_eq!(a.llm.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

/// As Python: in a labelled session the model sees who spoke and answers
/// "[To S1] ..."; the client gets the text without the tags.
#[test]
fn listen_respond_tells_the_model_who_spoke() {
    use super::speakers::voice;
    let a = Agent::launch_with(false, Some("fake"));
    let mut ws = a.host.connect("", &[]);
    let mut input = start();
    input["options"] = json!({"mode": "respond", "request_id": "case"});
    input["vad"] = json!({"model": "level", "partials": false, "end_silence_ms": 512});
    input["speakers"] = json!(true);
    ready(&mut ws, input);
    let mut last = Value::Null;
    for (sample, who) in [(7000, "S1"), (-7000, "S2"), (7000, "S1")] {
        let audio = [voice(0, 320), voice(sample, 1024), voice(0, 640)].concat();
        for part in audio.chunks(32000) {
            ws.send(Message::binary(part.to_vec())).unwrap();
        }
        event(&mut ws, "speech_start");
        event(&mut ws, "speech_end");
        let (stream, _) = request(&a.host.stub, "/v1/audio/transcriptions", 99_999);
        reply(stream, 200, r#"{"text":"um hi there","language":"en"}"#);
        assert_eq!(event(&mut ws, "transcript")["speaker"]["id"], who);
        let (chat, payload) = a.chat();
        last = payload["messages"].clone();
        let tag = format!("[To {who}] ");
        reply(
            chat,
            200,
            &streamed(&[&tag[..4], &tag[4..], "Hi", " there."], None, "stop"),
        );
        // The tag is held back while it may still be arriving, then dropped.
        assert_eq!(event(&mut ws, "delta")["text"], "Hi");
        assert_eq!(event(&mut ws, "delta")["text"], " there.");
        let done = event(&mut ws, "final");
        assert_eq!(done["speaker"]["id"], who);
        // The client still gets plain text.
        assert_eq!(done["result"]["raw"], "um hi there");
        assert_eq!(done["result"]["text"], "Hi there.");
    }
    stop(&mut ws);
    done(&mut ws);
    assert!(
        last[0]["content"]
            .as_str()
            .unwrap()
            .contains("Several people")
    );
    let said = |role: &str| -> Vec<Value> {
        last.as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == role)
            .map(|m| m["content"].clone())
            .collect()
    };
    assert_eq!(
        said("user"),
        [
            "[Speaker S1] um hi there",
            "[Speaker S2] um hi there",
            "[Speaker S1] um hi there"
        ]
    );
    assert_eq!(
        said("assistant"),
        ["[To S1] Hi there.", "[To S2] Hi there."]
    );
}

/// As Python: a spoken yes approves the action as soon as it is
/// recognised; only its transcript waits for the speaker's label (here
/// one that never comes, so it goes without after 1.5 s).
#[test]
fn a_spoken_yes_acts_before_its_label() {
    use super::speakers::voice;
    let a = Agent::launch_with(true, Some("stuck"));
    let mut ws = a.host.connect("", &[]);
    let mut input = start();
    input["options"] = json!({"mode": "respond", "request_id": "case"});
    input["vad"] = json!({"model": "level", "partials": false, "end_silence_ms": 512});
    input["speakers"] = json!(true);
    ready(&mut ws, input);
    let say = |ws: &mut Socket, n: u64, text: &str| {
        let audio = [voice(0, 320), voice(7000, 512), voice(0, 640)].concat();
        for part in audio.chunks(32000) {
            ws.send(Message::binary(part.to_vec())).unwrap();
        }
        assert_eq!(event(ws, "speech_start")["utterance"], n);
        assert_eq!(event(ws, "speech_end")["utterance"], n);
        let (asr, _) = request(&a.host.stub, "/v1/audio/transcriptions", 1 << 22);
        reply(
            asr,
            200,
            &json!({"text": text, "language": "en"}).to_string(),
        );
    };
    say(&mut ws, 1, "Ring Sam.");
    // The request's own transcript waits for its label, then goes without.
    assert!(event(&mut ws, "transcript").get("speaker").is_none());
    let (chat, _) = a.chat();
    reply(
        chat,
        200,
        &streamed(&[], Some(("ring", r#"{"who":"Sam"}"#)), "tool_calls"),
    );
    assert_eq!(event(&mut ws, "confirm")["utterance"], 1);
    let began = Instant::now();
    say(&mut ws, 2, "Yes.");
    assert_eq!(event(&mut ws, "tool")["name"], "ring");
    assert!(
        began.elapsed() < Duration::from_millis(1000),
        "{:?}",
        began.elapsed()
    );
    let (chat, _) = a.chat();
    reply(chat, 200, &streamed(&["Ringing Sam."], None, "stop"));
    // The yes goes out once its label is given up on, here after the
    // answer: Python's reply task sends it in the same way.
    let yes = json!({"type": "transcript", "utterance": 2, "raw": "Yes.", "answer": "yes"});
    let (mut answered, mut last) = (false, None);
    while !answered || last.is_none() {
        let Message::Text(data) = ws.read().unwrap() else {
            panic!("expected JSON text")
        };
        let value: Value = serde_json::from_str(&data).unwrap();
        answered |= value == yes;
        if value["type"] == "final" {
            last = Some(value);
        }
    }
    assert_eq!(last.unwrap()["result"]["tool_calls"][0]["approved"], true);
    stop(&mut ws);
    done(&mut ws);
}

// As POST /v1/confirm: a `choice` answers a waiting question on the socket,
// and `task_stop` with no task running changes nothing.
#[test]
fn the_socket_takes_a_choice_and_a_task_stop() {
    let a = Agent::launch(true);
    let mut ws = a.host.connect("", &[]);
    let mut input = start();
    input["vad"]["model"] = json!("level");
    input["options"] = json!({"mode": "respond", "request_id": "case"});
    ready(&mut ws, input);
    ws.send(Message::text(r#"{"type":"task_stop"}"#)).unwrap();
    let say = |ws: &mut Socket, n: u64, text: &str| {
        let audio = [(-6000i16).to_le_bytes().repeat(16 * 300), vec![0; 32 * 600]].concat();
        for part in audio.chunks(64000) {
            ws.send(Message::binary(part.to_vec())).unwrap();
        }
        assert_eq!(event(ws, "speech_start")["utterance"], n);
        assert_eq!(event(ws, "speech_end")["utterance"], n);
        let (asr, _) = request(&a.host.stub, "/v1/audio/transcriptions", 1 << 22);
        reply(
            asr,
            200,
            &json!({"text": text, "language": "en"}).to_string(),
        );
        assert_eq!(event(ws, "transcript")["raw"], text);
    };
    let choose = |ws: &mut Socket, choice: &str| {
        let (chat, _) = a.chat();
        reply(
            chat,
            200,
            &streamed(&[], Some(("ring", r#"{"who":"Sam"}"#)), "tool_calls"),
        );
        let id = event(ws, "confirm")["id"].clone();
        let answer = json!({"type": "confirm", "id": id, "choice": choice});
        ws.send(Message::text(answer.to_string())).unwrap();
    };
    // The session is still there after the task_stop, and "yes" approves.
    say(&mut ws, 1, "Ring Sam.");
    choose(&mut ws, "yes");
    assert_eq!(event(&mut ws, "tool")["name"], "ring");
    let (chat, _) = a.chat();
    reply(chat, 200, &streamed(&["Ringing Sam."], None, "stop"));
    event(&mut ws, "delta");
    let done = event(&mut ws, "final");
    assert_eq!(done["result"]["tool_calls"][0]["approved"], true);
    // A choice this question does not offer is a no.
    say(&mut ws, 2, "Ring Sam again.");
    choose(&mut ws, "always");
    let (chat, payload) = a.chat();
    let told = payload["messages"].as_array().unwrap().last().unwrap()["content"].clone();
    assert!(told.as_str().unwrap().starts_with("The user declined"));
    reply(chat, 200, &streamed(&["Not ringing."], None, "stop"));
    event(&mut ws, "delta");
    let done = event(&mut ws, "final");
    assert_eq!(done["result"]["tool_calls"][0]["approved"], false);
    stop(&mut ws);
    super::done(&mut ws);
}

// A stand-in engine worker in sh, run as `/bin/sh <script>`: one app,
// Notes, and every call it gets written to a file.
const DESK: &str = r#"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | /usr/bin/sed 's/.*"id":\([0-9]*\).*/\1/')
  case "$line" in
    *'"op":"list_apps"'*) r='[{"id":1,"name":"Notes","bundle_id":"com.example.notes","running":true,"windows":["Notes"]}]' ;;
    *'"op":"read"'*) r='{"bundle_id":"com.example.notes","text":"Window: \"Notes\", App: Notes\n1 button New","diff":"+x","image_b64":null,"targets":{"1":{"role":"button","name":"New","identifier":""}},"focus":null}' ;;
    *) r='{}' ;;
  esac
  printf '%s\n' "$line" | /usr/bin/sed 's/.*"op":"\([a-z_]*\)".*/\1/' >> "CALLS"
  printf '%s\n' "{\"id\":$id,\"ok\":true,\"result\":$r}"
done
"#;

// What is on the screen goes to a model off this device only when the user
// names it for that: a text model there is not enough.
#[test]
fn a_text_model_off_this_device_gets_no_screens_unasked() {
    let on = |env: &[(&str, &str)]| {
        let host = Host::configured(|cmd, _| {
            cmd.arg("--app")
                .env("OPENVOICE_WARM_UP", "0")
                .env("OPENVOICE_LABS", "1")
                .env("OPENVOICE_CUA_PYTHON", "/bin/sh")
                .envs(env.iter().copied());
        });
        capabilities(&host)["computer"]["enabled"] == true
    };
    let text = ("OPENVOICE_LLM_URL", "https://fixture.example");
    assert!(!on(&[text]));
    // A model's name says nothing of where it runs.
    assert!(!on(&[text, ("OPENVOICE_CUA_MODEL", "fixture/cua")]));
    assert!(on(&[
        text,
        ("OPENVOICE_CUA_URL", "https://fixture.example")
    ]));
    assert!(on(&[text, ("OPENVOICE_CUA_URL", "http://127.0.0.1:8108")]));
    assert!(on(&[]), "a text model on this device");
}

/// The app's host (`--app`) with computer use on (Labs): the text model,
/// which is also the computer-use model, and the folder with the stand-in
/// worker's script, its calls and the host's data.
fn desk() -> (Host, TcpListener, std::path::PathBuf) {
    let llm = TcpListener::bind("127.0.0.1:0").unwrap();
    llm.set_nonblocking(true).unwrap();
    let dir = std::env::temp_dir().join(format!(
        "openvoice-desk-{}-{:?}",
        std::process::id(),
        thread::current().id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let calls = dir.join("calls");
    std::fs::write(
        dir.join("worker.sh"),
        DESK.replace("CALLS", calls.to_str().unwrap()),
    )
    .unwrap();
    let host = Host::configured(|cmd, addr| {
        cmd.arg("--app")
            .env("OPENVOICE_ASR_URL", format!("http://{addr}"))
            .env(
                "OPENVOICE_LLM_URL",
                format!("http://{}", llm.local_addr().unwrap()),
            )
            .env("OPENVOICE_LLM_MODEL", "m")
            // One speech model: spoken replies would go to the fast one.
            .env("OPENVOICE_ASR_FAST_URL", "none")
            .env("OPENVOICE_LABS", "1")
            .env("OPENVOICE_CUA_PYTHON", "/bin/sh")
            .env("OPENVOICE_CUA_WORKER", dir.join("worker.sh"))
            .env("OPENVOICE_DATA_DIR", &dir);
    });
    (host, llm, dir)
}

#[test]
fn a_typed_request_does_a_task_on_the_mac_and_tells_its_result() {
    let (host, llm, dir) = desk();
    assert_eq!(capabilities(&host)["computer"], json!({"enabled": true}));
    let computer = json!({"enabled": true});
    let mut events = sse(
        &host,
        &json!({"text": "Open Notes.", "computer": computer}).to_string(),
    );
    let chat = || {
        let (stream, body) = request(&llm, "/v1/chat/completions", 1 << 20);
        (stream, serde_json::from_slice::<Value>(&body).unwrap())
    };
    let said = |content: &str| json!({"choices": [{"message": {"content": content}}]}).to_string();
    // First the model is asked whether this is something to do on the Mac.
    let (stream, check) = chat();
    assert_eq!(check["max_tokens"], 3);
    assert!(
        check["messages"][0]["content"]
            .as_str()
            .unwrap()
            .ends_with("Request: Open Notes.")
    );
    reply(stream, 200, &said("Yes."));
    let (stream, _) = worker_request(&llm, "GET", "/v1/models", 0);
    reply(
        stream,
        200,
        r#"{"data":[{"id":"m","max_model_len":32768}]}"#,
    );
    // Then it answers with the tool on offer. Its plain answer is held
    // back and becomes the task, in the user's own words.
    let (stream, first) = chat();
    assert_eq!(first["tools"][0]["function"]["name"], "do_on_mac");
    let messages = first["messages"].as_array().unwrap();
    assert!(
        messages[0]["content"]
            .as_str()
            .unwrap()
            .contains("do_on_mac")
    );
    assert_eq!(
        messages[1]["content"],
        "Open Notes.\n(This asks for something to be done on the Mac: call do_on_mac.)"
    );
    reply(
        stream,
        200,
        &streamed(&["Notes is now open."], None, "stop"),
    );
    assert_eq!(
        next_event(&mut events),
        ("tool".into(), json!({"name": "do_on_mac", "arguments": {}}))
    );
    assert_eq!(
        next_event(&mut events),
        (
            "task".into(),
            json!({"state": "started", "id": 1, "text": "Open Notes."})
        )
    );
    // The task: the computer-use model plans, the host acts through the
    // worker, and the model sees the screen as data.
    let (stream, plan) = chat();
    assert_eq!(plan["model"], "m");
    assert!(plan.get("stream").is_none());
    let told = plan["messages"].as_array().unwrap();
    assert!(
        told[0]["content"]
            .as_str()
            .unwrap()
            .starts_with("You operate apps on the user's Mac")
    );
    assert!(
        told[1]["content"]
            .as_str()
            .unwrap()
            .starts_with("Task: Open Notes.\nToday is ")
    );
    reply(
        stream,
        200,
        &said(r#"{"actions": [{"op": "open_app", "app": "Notes"}], "say": "Opening Notes"}"#),
    );
    // It asks first: for the plan, then for the app. Each question names
    // its choices and takes one of them.
    let confirm = |body: Value| {
        post(&host, "/v1/confirm", &body.to_string())
            .join()
            .unwrap()
    };
    let (kind, plan) = next_event(&mut events);
    assert_eq!(kind, "confirm");
    assert_eq!(
        (
            &plan["kind"],
            &plan["label"],
            &plan["choices"],
            &plan["timeout_s"]
        ),
        (
            &json!("plan"),
            &json!("Opening Notes"),
            &json!(["yes", "no"]),
            &json!(120)
        )
    );
    let id = plan["id"].clone();
    assert_eq!(
        confirm(json!({"id": id, "choice": "yes"})),
        (200, json!({"id": id, "choice": "yes"}))
    );
    let (kind, app) = next_event(&mut events);
    assert_eq!(kind, "confirm");
    assert_eq!(
        (&app["kind"], &app["label"], &app["choices"]),
        (
            &json!("app"),
            &json!("Let the agent use Notes?"),
            &json!(["session", "always", "no"])
        )
    );
    assert_eq!(confirm(json!({"id": app["id"], "choice": "always"})).0, 200);
    assert_eq!(
        next_event(&mut events),
        (
            "step".into(),
            json!({"n": 1, "app": "com.example.notes", "action": "open_app", "text": "open_app"})
        )
    );
    let (stream, look) = chat();
    assert_eq!(
        look["messages"][3]["content"],
        "open_app: ok\n<screen from=\"com.example.notes\">\nWindow: \"Notes\", App: Notes\n1 button New\n</screen>"
    );
    reply(stream, 200, &said(r#"{"done": "Notes is open."}"#));
    assert_eq!(
        next_event(&mut events),
        (
            "task".into(),
            json!({"state": "ended", "text": "Notes is open.", "status": "done",
                   "always_apps": ["com.example.notes"]})
        )
    );
    // The text model gets the task's result and tells the user.
    let (stream, second) = chat();
    let messages = second["messages"].as_array().unwrap();
    assert_eq!(
        messages[2]["tool_calls"][0]["function"]["name"],
        "do_on_mac"
    );
    assert_eq!(messages[3]["content"], "Notes is open.");
    reply(
        stream,
        200,
        &streamed(&["Notes is open now."], None, "stop"),
    );
    assert_eq!(
        next_event(&mut events),
        ("delta".into(), json!({"text": "Notes is open now."}))
    );
    let (kind, result) = next_event(&mut events);
    assert_eq!(kind, "final");
    assert_eq!(result["text"], "Notes is open now.");
    assert_eq!(result["tool_calls"][0]["name"], "do_on_mac");
    // The engine was started for background input, its feed opened for the
    // task and closed after it; the answer is remembered as a Mac answer.
    let end = Instant::now() + WAIT;
    let wanted = "start\nfeed_open\nlist_apps\nopen_app\nfeed_wait\nread\nfeed_close\n";
    while std::fs::read_to_string(dir.join("calls")).unwrap_or_default() != wanted {
        assert!(
            Instant::now() < end,
            "{:?}",
            std::fs::read_to_string(dir.join("calls"))
        );
        sleep(Duration::from_millis(20));
    }
    let kept = std::fs::read_to_string(dir.join("mac-answers.json")).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&kept)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    drop(host);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_question_about_an_app_is_answered_and_starts_no_task() {
    let (host, llm, dir) = desk();
    let computer = json!({"enabled": true});
    let answer = post(
        &host,
        "/v1/respond",
        &json!({"text": "What can Notes do?", "computer": computer}).to_string(),
    );
    let (stream, _) = request(&llm, "/v1/chat/completions", 1 << 20);
    let no = json!({"choices": [{"message": {"content": "No."}}]});
    reply(stream, 200, &no.to_string());
    let (stream, _) = worker_request(&llm, "GET", "/v1/models", 0);
    reply(
        stream,
        200,
        r#"{"data":[{"id":"m","max_model_len":32768}]}"#,
    );
    let (stream, body) = request(&llm, "/v1/chat/completions", 1 << 20);
    let payload: Value = serde_json::from_slice(&body).unwrap();
    // A no takes the tool away for this request.
    assert!(payload.get("tools").is_none());
    assert_eq!(payload["messages"][1]["content"], "What can Notes do?");
    reply(stream, 200, &streamed(&["It keeps notes."], None, "stop"));
    let (status, result) = answer.join().unwrap();
    assert_eq!((status, &result["text"]), (200, &json!("It keeps notes.")));
    assert_eq!(result["tool_calls"], json!([]));
    drop(host);
    // The engine worker was never started.
    assert!(!dir.join("calls").exists());
    let _ = std::fs::remove_dir_all(dir);
}

// A plain request cannot ask the user anything, so its task ends at the
// plan and nothing is done on the Mac.
#[test]
fn a_request_that_cannot_ask_does_nothing_on_the_mac() {
    let (host, llm, dir) = desk();
    let computer = json!({"enabled": true, "apps": ["com.example.notes"]});
    let answer = post(
        &host,
        "/v1/respond",
        &json!({"text": "Open Notes.", "computer": computer}).to_string(),
    );
    let said = |content: &str| json!({"choices": [{"message": {"content": content}}]}).to_string();
    let (stream, _) = request(&llm, "/v1/chat/completions", 1 << 20);
    reply(stream, 200, &said("yes"));
    let (stream, _) = worker_request(&llm, "GET", "/v1/models", 0);
    reply(
        stream,
        200,
        r#"{"data":[{"id":"m","max_model_len":32768}]}"#,
    );
    let (stream, _) = request(&llm, "/v1/chat/completions", 1 << 20);
    reply(stream, 200, &streamed(&["Opening it."], None, "stop"));
    let (stream, _) = request(&llm, "/v1/chat/completions", 1 << 20);
    reply(
        stream,
        200,
        &said(r#"{"actions": [{"op": "open_app", "app": "Notes"}], "say": "Opening Notes"}"#),
    );
    let (status, result) = answer.join().unwrap();
    assert_eq!(status, 200);
    assert_eq!(
        result["text"],
        "Not done on the Mac: The user declined the plan."
    );
    // The engine was started and got no action.
    let end = Instant::now() + WAIT;
    while std::fs::read_to_string(dir.join("calls")).unwrap_or_default()
        != "start\nfeed_open\nfeed_close\n"
    {
        assert!(
            Instant::now() < end,
            "{:?}",
            std::fs::read_to_string(dir.join("calls"))
        );
        sleep(Duration::from_millis(20));
    }
    drop(host);
    let _ = std::fs::remove_dir_all(dir);
}

// A listen session in respond mode with computer use on.
fn listening(host: &Host, computer: Value) -> Socket {
    let mut ws = host.connect("", &[]);
    let mut input = start();
    input["vad"]["model"] = json!("level");
    input["options"] = json!({"mode": "respond", "request_id": "case", "computer": computer});
    ready(&mut ws, input);
    ws
}

// The user says something: audio, a pause, and the recogniser's text.
fn speak(ws: &mut Socket, host: &Host, n: u64, text: &str) {
    let audio = [(-6000i16).to_le_bytes().repeat(16 * 300), vec![0; 32 * 600]].concat();
    for part in audio.chunks(64000) {
        ws.send(Message::binary(part.to_vec())).unwrap();
    }
    assert_eq!(event(ws, "speech_start")["utterance"], n);
    assert_eq!(event(ws, "speech_end")["utterance"], n);
    let (asr, _) = request(&host.stub, "/v1/audio/transcriptions", 1 << 22);
    reply(
        asr,
        200,
        &json!({"text": text, "language": "en"}).to_string(),
    );
}

fn said(content: &str) -> String {
    json!({"choices": [{"message": {"content": content}}]}).to_string()
}

const OPEN_NOTES: &str =
    r#"{"actions": [{"op": "open_app", "app": "Notes"}], "say": "Opening Notes"}"#;

// "Open Notes." is asked and becomes a task: the request to the
// computer-use model is returned, not yet answered.
fn begin(ws: &mut Socket, host: &Host, llm: &TcpListener) -> TcpStream {
    begin_as(ws, host, llm, true)
}

// `first`: the host has not asked for the text model's size yet.
fn begin_as(ws: &mut Socket, host: &Host, llm: &TcpListener, first: bool) -> TcpStream {
    speak(ws, host, 1, "Open Notes.");
    assert_eq!(event(ws, "transcript")["raw"], "Open Notes.");
    let (stream, _) = request(llm, "/v1/chat/completions", 1 << 20);
    reply(stream, 200, &said("yes"));
    if first {
        let (stream, _) = worker_request(llm, "GET", "/v1/models", 0);
        reply(
            stream,
            200,
            r#"{"data":[{"id":"m","max_model_len":32768}]}"#,
        );
    }
    let (stream, _) = request(llm, "/v1/chat/completions", 1 << 20);
    reply(stream, 200, &streamed(&["Opening it."], None, "stop"));
    assert_eq!(event(ws, "tool")["name"], "do_on_mac");
    let started = event(ws, "task");
    assert!(started["id"].is_u64(), "{started}");
    assert_eq!(
        (&started["utterance"], &started["state"], &started["text"]),
        (&json!(1), &json!("started"), &json!("Open Notes."))
    );
    request(llm, "/v1/chat/completions", 1 << 20).0
}

// The task ends stopped, its request is answered, and the session goes on.
fn stopped(ws: &mut Socket) -> Value {
    let ended = event(ws, "task");
    assert_eq!(
        (&ended["state"], &ended["status"], &ended["text"]),
        (&json!("ended"), &json!("stopped"), &json!("Stopped."))
    );
    let value = event(ws, "final");
    assert_eq!(value["utterance"], 1);
    assert_eq!(value["result"]["text"], "Not done on the Mac: Stopped.");
    ended
}

// What the engine worker was asked, once it is exactly `wanted`.
fn calls(host: Host, dir: std::path::PathBuf, wanted: &str) {
    let end = Instant::now() + WAIT;
    while std::fs::read_to_string(dir.join("calls")).unwrap_or_default() != wanted {
        assert!(
            Instant::now() < end,
            "{:?}",
            std::fs::read_to_string(dir.join("calls"))
        );
        sleep(Duration::from_millis(20));
    }
    drop(host);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn speech_during_a_task_goes_to_it_and_a_spoken_stop_stops_it() {
    let (host, llm, dir) = desk();
    let mut ws = listening(
        &host,
        json!({"enabled": true, "apps": ["com.example.notes"]}),
    );
    // While the computer-use model thinks, the user adds something: it is
    // no new request, it goes to the task's next step.
    let planning = begin(&mut ws, &host, &llm);
    speak(&mut ws, &host, 2, "Use the blue one.");
    assert_eq!(
        event(&mut ws, "transcript"),
        json!({"type": "transcript", "utterance": 2, "raw": "Use the blue one.", "task": "said"})
    );
    reply(planning, 200, &said(OPEN_NOTES));
    // The task asks for its plan, and a spoken yes answers it.
    let plan = event(&mut ws, "confirm");
    assert_eq!(
        (&plan["kind"], &plan["label"], &plan["choices"]),
        (
            &json!("plan"),
            &json!("Opening Notes"),
            &json!(["yes", "no"])
        )
    );
    speak(&mut ws, &host, 3, "Yes.");
    assert_eq!(
        event(&mut ws, "transcript"),
        json!({"type": "transcript", "utterance": 3, "raw": "Yes.", "answer": "yes"})
    );
    assert_eq!(event(&mut ws, "step")["action"], "open_app");
    let (looking, look) = request(&llm, "/v1/chat/completions", 1 << 20);
    let look: Value = serde_json::from_slice(&look).unwrap();
    assert!(
        look["messages"][3]["content"]
            .as_str()
            .unwrap()
            .starts_with("open_app: ok\nThe user said: Use the blue one.\n<screen "),
        "{look}"
    );
    // A spoken stop ends the task now, not when the model answers.
    speak(&mut ws, &host, 4, "Okay, stop.");
    assert_eq!(
        event(&mut ws, "transcript"),
        json!({"type": "transcript", "utterance": 4, "raw": "Okay, stop.", "task": "stop"})
    );
    stopped(&mut ws);
    drop(looking);
    stop(&mut ws);
    done(&mut ws);
    // The feed was opened once, for the session, and closed with it.
    calls(
        host,
        dir,
        "start\nfeed_open\nlist_apps\nopen_app\nfeed_wait\nread\nfeed_close\n",
    );
}

// An app question offers "session", "always" and "no": the name of a
// choice, spoken, is that choice. Then the session's stop message stops its
// task before the session ends.
#[test]
fn a_spoken_choice_answers_an_app_question_and_the_stop_message_stops_the_task() {
    let (host, llm, dir) = desk();
    let mut ws = listening(&host, json!({"enabled": true}));
    let planning = begin(&mut ws, &host, &llm);
    reply(planning, 200, &said(OPEN_NOTES));
    assert_eq!(event(&mut ws, "confirm")["kind"], "plan");
    speak(&mut ws, &host, 2, "Yes.");
    assert_eq!(event(&mut ws, "transcript")["answer"], "yes");
    let app = event(&mut ws, "confirm");
    assert_eq!(
        (&app["kind"], &app["label"], &app["choices"]),
        (
            &json!("app"),
            &json!("Let the agent use Notes?"),
            &json!(["session", "always", "no"])
        )
    );
    // Something else said goes to the task, and the question waits on.
    speak(&mut ws, &host, 3, "Use the blue one.");
    assert_eq!(
        event(&mut ws, "transcript"),
        json!({"type": "transcript", "utterance": 3, "raw": "Use the blue one.", "task": "said"})
    );
    speak(&mut ws, &host, 4, "Always.");
    assert_eq!(
        event(&mut ws, "transcript"),
        json!({"type": "transcript", "utterance": 4, "raw": "Always.", "answer": "always"})
    );
    assert_eq!(event(&mut ws, "step")["action"], "open_app");
    let (looking, _) = request(&llm, "/v1/chat/completions", 1 << 20);
    // The app's stop: the task is stopped and answered, then the session ends.
    stop(&mut ws);
    assert_eq!(
        stopped(&mut ws)["always_apps"],
        json!(["com.example.notes"])
    );
    drop(looking);
    done(&mut ws);
    calls(
        host,
        dir,
        "start\nfeed_open\nlist_apps\nopen_app\nfeed_wait\nread\nfeed_close\n",
    );
}

// A stop word spoken while the task waits for an answer stops the task,
// not just the question: nothing is done on the Mac.
#[test]
fn a_spoken_stop_at_a_question_stops_the_task() {
    let (host, llm, dir) = desk();
    let mut ws = listening(&host, json!({"enabled": true}));
    let planning = begin(&mut ws, &host, &llm);
    reply(planning, 200, &said(OPEN_NOTES));
    assert_eq!(event(&mut ws, "confirm")["kind"], "plan");
    speak(&mut ws, &host, 2, "Stop.");
    assert_eq!(
        event(&mut ws, "transcript"),
        json!({"type": "transcript", "utterance": 2, "raw": "Stop.", "task": "stop"})
    );
    stopped(&mut ws);
    stop(&mut ws);
    done(&mut ws);
    calls(host, dir, "start\nfeed_open\nfeed_close\n");
}

// Speech that is recognised only after its task has ended is not that
// task's any more, nor the next one's, here another session's.
#[test]
fn late_speech_does_not_reach_another_task() {
    let (host, llm, dir) = desk();
    let mut first = listening(&host, json!({"enabled": true}));
    let planning = begin(&mut first, &host, &llm);
    // "Stop." is said; its recognition takes long.
    let audio = [(-6000i16).to_le_bytes().repeat(16 * 300), vec![0; 32 * 600]].concat();
    first.send(Message::binary(audio)).unwrap();
    event(&mut first, "speech_start");
    event(&mut first, "speech_end");
    let (late, _) = request(&host.stub, "/v1/audio/transcriptions", 1 << 22);
    // Its task ends meanwhile, and another session starts one.
    post(&host, "/v1/task/stop", "").join().unwrap();
    stopped(&mut first);
    drop(planning);
    let mut second = listening(&host, json!({"enabled": true}));
    let planning = begin_as(&mut second, &host, &llm, false);
    reply(late, 200, r#"{"text": "Stop.", "language": "en"}"#);
    // A request like any other for the first session.
    let (again, _) = request(&host.stub, "/v1/audio/transcriptions", 1 << 22);
    reply(again, 200, r#"{"text": "Stop.", "language": "en"}"#);
    let heard = event(&mut first, "transcript");
    assert_eq!(
        (&heard["raw"], &heard["task"]),
        (&json!("Stop."), &Value::Null)
    );
    // The second one's task goes on.
    reply(planning, 200, &said(OPEN_NOTES));
    assert_eq!(event(&mut second, "confirm")["kind"], "plan");
    second
        .send(Message::text(r#"{"type":"task_stop"}"#))
        .unwrap();
    stopped(&mut second);
    drop((first, second, host));
    let _ = std::fs::remove_dir_all(dir);
}

// With as many utterances waiting as the session takes, Stop still gets
// through, past the audio sent before it.
#[test]
fn stop_is_read_while_the_queue_is_full() {
    let (host, llm, dir) = desk();
    let mut ws = listening(&host, json!({"enabled": true}));
    speak(&mut ws, &host, 1, "Open Notes.");
    event(&mut ws, "transcript");
    let (asked, _) = request(&llm, "/v1/chat/completions", 1 << 20);
    // Four more before there is a task: they wait for this one's answer.
    let audio = [(-6000i16).to_le_bytes().repeat(16 * 300), vec![0; 32 * 600]].concat();
    for n in 2..=5 {
        ws.send(Message::binary(audio.clone())).unwrap();
        assert_eq!(event(&mut ws, "speech_start")["utterance"], n);
        assert_eq!(event(&mut ws, "speech_end")["utterance"], n);
    }
    reply(asked, 200, &said("yes"));
    let (stream, _) = worker_request(&llm, "GET", "/v1/models", 0);
    reply(
        stream,
        200,
        r#"{"data":[{"id":"m","max_model_len":32768}]}"#,
    );
    let (stream, _) = request(&llm, "/v1/chat/completions", 1 << 20);
    reply(stream, 200, &streamed(&["Opening it."], None, "stop"));
    event(&mut ws, "tool");
    event(&mut ws, "task");
    let (planning, _) = request(&llm, "/v1/chat/completions", 1 << 20);
    // One more is said, then Stop is pressed after more than a minute of
    // silence, all sent at once. The model never answers.
    ws.send(Message::binary(audio)).unwrap();
    for _ in 0..35 {
        ws.send(Message::binary(vec![0; 64000])).unwrap();
    }
    ws.send(Message::text(r#"{"type":"task_stop"}"#)).unwrap();
    stopped(&mut ws);
    drop(planning);
    // Nothing said is lost: the ones that waited come now, in their order,
    // and the last one once there is room.
    for n in 2..=5 {
        let (asr, _) = request(&host.stub, "/v1/audio/transcriptions", 1 << 22);
        reply(asr, 200, r#"{"text": "", "language": "en"}"#);
        if n == 2 {
            assert_eq!(event(&mut ws, "speech_start")["utterance"], 6);
            assert_eq!(event(&mut ws, "speech_end")["utterance"], 6);
        }
    }
    let (asr, _) = request(&host.stub, "/v1/audio/transcriptions", 1 << 22);
    drop((asr, ws, host));
    let _ = std::fs::remove_dir_all(dir);
}

// The Stop button: {"type": "task_stop"} ends the task and the session
// goes on listening.
#[test]
fn the_stop_button_stops_the_task_and_the_session_goes_on() {
    let (host, llm, dir) = desk();
    let mut ws = listening(&host, json!({"enabled": true}));
    let mut planning = begin(&mut ws, &host, &llm);
    ws.send(Message::text(r#"{"type":"task_stop"}"#)).unwrap();
    stopped(&mut ws);
    // The request to the model was given up.
    assert_eq!(planning.read(&mut [0; 1]).unwrap(), 0);
    // With no task, the next thing said is a new request.
    speak(&mut ws, &host, 2, "Thanks.");
    assert_eq!(
        event(&mut ws, "transcript"),
        json!({"type": "transcript", "utterance": 2, "raw": "Thanks.", "language": "en"})
    );
    let (asking, _) = request(&llm, "/v1/chat/completions", 1 << 20);
    drop(asking);
    drop(ws);
    calls(host, dir, "start\nfeed_open\nfeed_close\n");
}

#[test]
fn a_session_that_goes_away_takes_its_task_with_it() {
    let (host, llm, dir) = desk();
    let mut ws = host.connect("", &[]);
    let mut input = start();
    input["vad"]["model"] = json!("level");
    input["options"] = json!({"mode": "respond", "request_id": "case",
        "computer": {"enabled": true, "apps": ["com.example.notes"]}});
    ready(&mut ws, input);
    let audio = [(-6000i16).to_le_bytes().repeat(16 * 300), vec![0; 32 * 600]].concat();
    ws.send(Message::binary(audio)).unwrap();
    event(&mut ws, "speech_start");
    event(&mut ws, "speech_end");
    let (asr, _) = request(&host.stub, "/v1/audio/transcriptions", 1 << 22);
    reply(asr, 200, r#"{"text": "Open Notes.", "language": "en"}"#);
    event(&mut ws, "transcript");
    let yes = json!({"choices": [{"message": {"content": "yes"}}]});
    let (stream, _) = request(&llm, "/v1/chat/completions", 1 << 20);
    reply(stream, 200, &yes.to_string());
    let (stream, _) = worker_request(&llm, "GET", "/v1/models", 0);
    reply(
        stream,
        200,
        r#"{"data":[{"id":"m","max_model_len":32768}]}"#,
    );
    let (stream, _) = request(&llm, "/v1/chat/completions", 1 << 20);
    reply(stream, 200, &streamed(&["Opening it."], None, "stop"));
    event(&mut ws, "tool");
    event(&mut ws, "task");
    // The computer-use model is asked; then the app goes away.
    let (mut planning, _) = request(&llm, "/v1/chat/completions", 1 << 20);
    drop(ws);
    // The host gives up the model request, and no task is left running.
    assert_eq!(planning.read(&mut [0; 1]).unwrap(), 0);
    let (status, stopped) = post(&host, "/v1/task/stop", "").join().unwrap();
    assert_eq!((status, stopped), (200, json!({"stopped": false})));
    drop(host);
    let _ = std::fs::remove_dir_all(dir);
}
