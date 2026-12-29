// Black-box tests. Only this test's child and ephemeral stub receive traffic.
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};
use tungstenite::{Message, WebSocket, client::IntoClientRequest};

type Socket = WebSocket<TcpStream>;
const WAIT: Duration = Duration::from_secs(6);

struct Host {
    child: Child,
    addr: SocketAddr,
    stub: TcpListener,
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let mut logs = Vec::new();
        self.child
            .stdout
            .take()
            .unwrap()
            .read_to_end(&mut logs)
            .unwrap();
        self.child
            .stderr
            .take()
            .unwrap()
            .read_to_end(&mut logs)
            .unwrap();
        if !std::thread::panicking() {
            assert!(logs.is_empty(), "unexpected process output");
        }
    }
}

impl Host {
    fn launch(auth: bool, worker: bool) -> Self {
        Self::configured(|command, addr| {
            if auth {
                command.env("OPENVOICE_TOKEN", "fixture");
            }
            if worker {
                command.env("OPENVOICE_EXPERIMENTAL_ASR_PORT", addr.port().to_string());
            }
        })
    }

    fn configured(configure: impl FnOnce(&mut Command, SocketAddr)) -> Self {
        let stub = TcpListener::bind("127.0.0.1:0").unwrap();
        stub.set_nonblocking(true).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_openvoice-macos-experiment"));
        // The contract runner's 3 s audio limit, and model requests that
        // time out in 3 s, unless a test configures otherwise.
        command
            .env_clear()
            .env("OPENVOICE_PORT", "0")
            .env("OPENVOICE_MAX_AUDIO_SECONDS", "3")
            .env("OPENVOICE_EXPERIMENTAL_WORKER_TIMEOUT_MS", "3000")
            // --app warms its models; only the warm-up tests want that.
            .env("OPENVOICE_WARM_UP", "0")
            // No ffmpeg, wherever this runs, unless a test supplies one.
            .env("PATH", "/var/empty");
        configure(&mut command, stub.local_addr().unwrap());
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Warnings (an MCP server skipped) may come first.
        let mut stderr = BufReader::new(child.stderr.as_mut().unwrap());
        let addr: SocketAddr = loop {
            let mut line = String::new();
            assert!(stderr.read_line(&mut line).unwrap() > 0, "the host exited");
            if let Some(addr) = line
                .trim()
                .strip_prefix("Experimental OpenVoice host listening on ")
            {
                break addr.parse().unwrap();
            }
        };
        assert!(addr.ip().is_loopback());
        Self { child, addr, stub }
    }

    fn connect(&self, query: &str, headers: &[(&'static str, &str)]) -> Socket {
        let mut req = format!("ws://{}/v1/listen{query}", self.addr)
            .into_client_request()
            .unwrap();
        for &(name, value) in headers {
            req.headers_mut().insert(name, value.parse().unwrap());
        }
        let stream = TcpStream::connect_timeout(&self.addr, WAIT).unwrap();
        deadlines(&stream);
        let (ws, response) = tungstenite::client(req, stream).expect("upgrade");
        assert_eq!(response.status(), 101);
        ws
    }

    fn ready(&self) -> Socket {
        let mut ws = self.connect("", &[]);
        ready(&mut ws, start());
        ws
    }

    fn upload(&self, expected: &[u8]) -> TcpStream {
        let (stream, body) = request(&self.stub, "/v1/audio/transcriptions", 99_999);
        assert!(
            !body
                .windows(b"by the way".len())
                .any(|w| w == b"by the way")
        );
        let offset = body.windows(4).position(|w| w == b"RIFF").unwrap();
        let wav = &body[offset..];
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(&wav[20..28], &[1, 0, 1, 0, 128, 62, 0, 0]);
        assert_eq!(&wav[34..40], b"\x10\0data");
        assert_eq!(wav[40..44], (expected.len() as u32).to_le_bytes());
        assert!(wav[44..].starts_with(expected));
        stream
    }
}

fn request(listener: &TcpListener, path: &str, limit: usize) -> (TcpStream, Vec<u8>) {
    worker_request(listener, "POST", path, limit)
}

fn worker_request(
    listener: &TcpListener,
    method: &str,
    path: &str,
    limit: usize,
) -> (TcpStream, Vec<u8>) {
    let end = Instant::now() + Duration::from_secs(2);
    let stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(e) if e.kind() == ErrorKind::WouldBlock && Instant::now() < end => {
                sleep(Duration::from_millis(5))
            }
            _ => panic!("no worker request"),
        }
    };
    stream.set_nonblocking(false).unwrap();
    deadlines(&stream);
    read_request(stream, method, path, limit)
}

/// Reads one worker request from an accepted (or kept-alive) connection.
fn read_request(stream: TcpStream, method: &str, path: &str, limit: usize) -> (TcpStream, Vec<u8>) {
    let mut reader = BufReader::new(stream);
    let mut lines = (&mut reader).lines().map(|s| s.unwrap());
    assert_eq!(lines.next().unwrap(), format!("{method} {path} HTTP/1.1"));
    let mut len = None;
    for line in lines.take_while(|s| !s.is_empty()) {
        let line = line.to_ascii_lowercase();
        assert!(!line.starts_with("authorization:"));
        if let Some(n) = line.strip_prefix("content-length: ") {
            len = Some(n.parse::<usize>().unwrap());
        }
    }
    let len = if method == "GET" {
        len.unwrap_or(0)
    } else {
        len.unwrap()
    };
    assert!(len <= limit);
    let mut body = vec![0; len];
    reader.read_exact(&mut body).unwrap();
    (reader.into_inner(), body)
}

fn deadlines(stream: &TcpStream) {
    stream.set_read_timeout(Some(WAIT)).unwrap();
    stream.set_write_timeout(Some(WAIT)).unwrap();
}

fn start() -> Value {
    json!({"type":"start","audio":{"encoding":"pcm_s16le","sample_rate":16000,"channels":1},
        "vad":{"model":"off","partials":false},"options":{"mode":"transcribe","request_id":"case"}})
}

fn event(ws: &mut Socket, kind: &str) -> Value {
    let Message::Text(data) = ws.read().expect("read event") else {
        panic!("expected JSON text")
    };
    let value: Value = serde_json::from_str(&data).unwrap();
    assert_eq!(value["type"], kind);
    value
}

fn ready(ws: &mut Socket, value: Value) {
    ws.send(Message::text(value.to_string())).unwrap();
    let id = &event(ws, "ready")["request_id"];
    assert!(id.as_str().is_some_and(|s| !s.trim().is_empty()));
    if value["options"].get("request_id").is_some() {
        assert_eq!(id, "case");
    }
}

fn close(ws: &mut Socket, code: u16) {
    let Message::Close(Some(frame)) = ws.read().expect("close frame") else {
        panic!("missing close")
    };
    assert_eq!(u16::from(frame.code), code);
}

fn failure(ws: &mut Socket, code: &str, utterance: bool) {
    let e = event(ws, "error");
    assert_eq!(e.get("utterance"), utterance.then(|| json!(1)).as_ref());
    assert_eq!(e["error"]["code"], code);
    assert_eq!(e["error"]["retryable"], utterance || code == "rate_limited");
    assert!(
        e["error"]["message"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
    );
    if !utterance {
        close(ws, 1008);
    }
}

fn stop(ws: &mut Socket) {
    ws.send(Message::text(r#"{"type":"stop"}"#)).unwrap();
}
fn done(ws: &mut Socket) {
    assert_eq!(event(ws, "done"), json!({"type":"done"}));
    close(ws, 1000);
}

#[test]
fn post_upgrade_access_and_empty_stop() {
    let host = Host::launch(true, false);
    for query in ["", "?token=wrong", "?token=fixture&token=fixture"] {
        failure(&mut host.connect(query, &[]), "unauthorized", false);
    }
    failure(
        &mut host.connect("?token=fixture", &[("authorization", "Bearer wrong")]),
        "unauthorized",
        false,
    );
    for mut ws in [
        host.connect("?token=fi%78ture", &[]),
        host.connect(
            "",
            &[
                ("authorization", "Bearer fixture"),
                ("origin", "https://other.example"),
            ],
        ),
    ] {
        let mut empty = start();
        empty["options"] = json!({});
        ready(&mut ws, empty);
        stop(&mut ws);
        done(&mut ws);
    }
    let local = Host::launch(false, false);
    for name in ["origin", "host"] {
        failure(
            &mut local.connect("?token=fixture", &[(name, "other.example")]),
            "forbidden_origin",
            false,
        );
    }
    let mut ws = local.connect("", &[]);
    ws.send(Message::text(start().to_string())).unwrap();
    failure(&mut ws, "unsupported_option", false);
}

#[test]
fn invalid_start_and_unsupported_features() {
    let host = Host::launch(false, true);
    for frame in [
        Message::text("{}"),
        Message::text("{"),
        Message::binary(vec![0; 2]),
        Message::text(" ".repeat(4097)),
    ] {
        let mut ws = host.connect("", &[]);
        ws.send(frame).unwrap();
        failure(&mut ws, "bad_request", false);
    }
    for (path, value, code) in [
        ("/audio/channels", json!(2), "bad_request"),
        ("/audio/sample_rate", json!(8000), "bad_request"),
        ("/options", Value::Null, "bad_request"),
        ("/options/request_id", json!("a".repeat(65)), "bad_request"),
        ("/vad/model", json!("vosk"), "unsupported_option"),
        ("/vad/partials", json!("yes"), "bad_request"),
        ("/options/mode", json!("polish"), "unsupported_option"),
        (
            "/options",
            json!({"mode":"transcribe","dictionary":null}),
            "bad_request",
        ),
        (
            "/options",
            json!({"mode":"transcribe","dictionary":[{"term":"a","weight":1}]}),
            "bad_request",
        ),
        (
            "/options",
            json!({"mode":"transcribe","speed":"slow"}),
            "bad_request",
        ),
        // No fast speech model in contract mode.
        (
            "/options",
            json!({"mode":"transcribe","speed":"fast"}),
            "unsupported_option",
        ),
        (
            "/vad",
            json!({"model":"off","partials":false,"end_silence_ms":99}),
            "unsupported_option",
        ),
    ] {
        let mut ws = host.connect("", &[]);
        let mut input = start();
        *input.pointer_mut(path).unwrap() = value;
        ws.send(Message::text(input.to_string())).unwrap();
        failure(&mut ws, code, false);
    }
    let mut input = start();
    input["speakers"] = json!(true);
    let mut ws = host.connect("", &[]);
    ws.send(Message::text(input.to_string())).unwrap();
    failure(&mut ws, "unsupported_option", false);
    let mut input = start();
    input["options"] = json!({});
    let mut ws = host.connect("", &[]);
    ready(&mut ws, input);
    ws.send(Message::binary(vec![1; 32])).unwrap();
    failure(&mut ws, "unsupported_option", false);
}

#[test]
fn malformed_and_over_limit_frames() {
    let host = Host::launch(false, true);
    for frame in [
        Message::binary(vec![1; 3]),
        Message::binary(vec![0; 64002]),
        Message::text("{"),
        Message::text(r#"{"type":"cancel"}"#),
        Message::text(start().to_string()),
    ] {
        let mut ws = host.ready();
        ws.send(frame).unwrap();
        failure(&mut ws, "bad_request", false);
    }
    // As Python: no total per session. Ten minutes of silence, past the
    // old cap of the audio limit, is split and finished without the worker.
    let mut ws = host.ready();
    for _ in 0..301 {
        ws.send(Message::binary(vec![0; 64000])).unwrap();
    }
    stop(&mut ws);
    let mut finals = 0;
    loop {
        let Message::Text(data) = ws.read().unwrap() else {
            panic!("expected JSON text")
        };
        let value: Value = serde_json::from_str(&data).unwrap();
        match value["type"].as_str() {
            Some("final") => {
                assert_eq!(value["result"]["text"], "");
                finals += 1;
            }
            Some("done") => break,
            Some("error") => panic!("{value}"),
            _ => {}
        }
    }
    assert!(finals > 0);
    assert_eq!(
        host.stub.accept().unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
}

fn press(host: &Host, frames: &[Vec<u8>]) -> Socket {
    send_audio(host.ready(), frames)
}

fn send_audio(mut ws: Socket, frames: &[Vec<u8>]) -> Socket {
    let mut bytes = 0;
    for frame in frames {
        ws.send(Message::binary(frame.clone())).unwrap();
        if bytes == 0 {
            assert_eq!(
                event(&mut ws, "speech_start"),
                json!({"type":"speech_start","utterance":1,"start_ms":0})
            );
        }
        bytes += frame.len();
    }
    stop(&mut ws);
    assert_eq!(
        event(&mut ws, "speech_end"),
        json!({"type":"speech_end","utterance":1,"start_ms":0,"end_ms":bytes/32})
    );
    ws
}

fn result(ws: &mut Socket, text: &str) {
    check_result(ws, text, text);
}

fn check_result(ws: &mut Socket, raw: &str, text: &str) {
    let transcript = event(ws, "transcript");
    assert_eq!(transcript["utterance"], 1);
    assert!(transcript["raw"] == raw);
    assert_eq!(transcript["language"], "en");
    check_final(ws, raw, text, "en");
}

fn check_final(ws: &mut Socket, raw: &str, text: &str, language: &str) {
    let value = event(ws, "final");
    assert_eq!(value["utterance"], 1);
    let r = &value["result"];
    assert!(r["text"] == text && r["raw"] == raw);
    assert_eq!(r["mode"], "transcribe");
    assert_eq!(r["request_id"], "case");
    // As Python: a language neither the recognizer nor the transcript shows.
    let uncertain = language == "auto" && !raw.is_empty();
    assert_eq!(
        r["warnings"],
        if uncertain {
            json!(["language_uncertain"])
        } else {
            json!([])
        }
    );
    assert_eq!(r["language"], language);
    assert!(r["models"].is_object());
    assert!(r["timings_ms"]["total"].is_u64());
    done(ws);
}

fn reply(mut stream: TcpStream, status: u16, body: &str) {
    write!(
        stream,
        "HTTP/1.1 {status} Stub\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

#[test]
fn silence_short_press_pauses_and_exact_span_cap() {
    let host = Host::launch(false, true);
    let mut silent = press(&host, &[vec![0; 3200]]);
    check_final(&mut silent, "", "", "auto");
    assert_eq!(
        host.stub.accept().unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
    for frames in [
        vec![vec![11; 640]],
        vec![vec![17; 16000], vec![0; 64000], vec![13; 3200]],
        // 2,976 ms, the span cap: still one utterance.
        vec![vec![42; 64000], vec![2; 31232]],
    ] {
        let mut ws = press(&host, &frames);
        reply(
            host.upload(&frames.concat()),
            200,
            r#"{"text":"synthetic fixture","language":"en"}"#,
        );
        result(&mut ws, "synthetic fixture");
    }
    assert_eq!(
        host.stub.accept().unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
}

// Real servers (llama-server, vLLM) send no `language`, and Qwen3-ASR may
// put it in the text as "language English<asr_text>...".
#[test]
fn transcripts_without_a_language_field_are_accepted() {
    let host = Host::launch(false, true);
    for (body, raw, language) in [
        (
            json!({"text":"Schedule the review."}),
            "Schedule the review.",
            "auto",
        ),
        (
            json!({"text":"language English<asr_text> Schedule the review."}),
            "Schedule the review.",
            "en",
        ),
        (
            json!({"text":"language Chinese<asr_text>你好"}),
            "你好",
            "zh",
        ),
        (
            json!({"text":"language German<asr_text>Hallo"}),
            "Hallo",
            "auto",
        ),
    ] {
        let mut ws = press(&host, &[vec![1; 640]]);
        reply(host.upload(&[1; 640]), 200, &body.to_string());
        let transcript = event(&mut ws, "transcript");
        assert!(transcript["raw"] == raw && transcript["language"] == language);
        check_final(&mut ws, raw, raw, language);
    }
    let mut ws = press(&host, &[vec![1; 640]]);
    reply(
        host.upload(&[1; 640]),
        200,
        r#"{"text":"x","language":null}"#,
    );
    assert_eq!(event(&mut ws, "transcript")["language"], "auto");
    check_final(&mut ws, "x", "x", "auto");
    // A present language that is not a 1–32 byte string is malformed.
    for language in [
        json!(""),
        json!("x".repeat(33)),
        json!(42),
        json!(true),
        json!([]),
        json!({}),
    ] {
        let mut ws = press(&host, &[vec![1; 640]]);
        let body = json!({"text":"x","language":language}).to_string();
        reply(host.upload(&[1; 640]), 200, &body);
        failure(&mut ws, "asr_failed", true);
    }
}

#[test]
fn long_press_splits_at_the_span_cap_with_a_contiguous_tail() {
    let host = Host::launch(false, true);
    let mut ws = host.ready();
    let input: Vec<u8> = (0..102_400u32).map(|i| (i % 199) as u8 | 1).collect();
    let (first, tail) = input.split_at(95_232);
    ws.send(Message::binary(input[..64000].to_vec())).unwrap();
    let start = |ws: &mut Socket, n: u64, ms: u64| {
        assert_eq!(
            event(ws, "speech_start"),
            json!({"type":"speech_start","utterance":n,"start_ms":ms})
        );
    };
    let end = |ws: &mut Socket, n: u64, from: u64, to: u64| {
        assert_eq!(
            event(ws, "speech_end"),
            json!({"type":"speech_end","utterance":n,"start_ms":from,"end_ms":to})
        );
    };
    let recognized = |ws: &mut Socket, n: u64, raw: &str| {
        assert_eq!(event(ws, "transcript")["utterance"], n);
        let value = event(ws, "final");
        assert_eq!(
            (&value["utterance"], &value["result"]["raw"]),
            (&json!(n), &json!(raw))
        );
    };
    start(&mut ws, 1, 0);
    ws.send(Message::binary(input[64000..].to_vec())).unwrap();
    end(&mut ws, 1, 0, 2976);
    start(&mut ws, 2, 2976);
    reply(
        host.upload(first),
        200,
        r#"{"text":"first","language":"en"}"#,
    );
    recognized(&mut ws, 1, "first");
    stop(&mut ws);
    end(&mut ws, 2, 2976, 3200);
    reply(host.upload(tail), 200, r#"{"text":"tail","language":"en"}"#);
    recognized(&mut ws, 2, "tail");
    done(&mut ws);
}

#[test]
fn push_to_talk_preserves_samples_across_frame_sizes() {
    let host = Host::configured(|cmd, addr| {
        cmd.env("OPENVOICE_MAX_AUDIO_SECONDS", "1")
            .env("OPENVOICE_EXPERIMENTAL_ASR_PORT", addr.port().to_string());
    });
    let pcm: Vec<u8> = (1..=32_000u16).flat_map(u16::to_le_bytes).collect();
    for size in [638, 3200, 64000] {
        let mut ws = host.ready();
        for frame in pcm.chunks(size) {
            ws.send(Message::binary(frame.to_vec())).unwrap();
        }
        stop(&mut ws);
        for (n, from, to) in [(1, 0, 992), (2, 992, 1984), (3, 1984, 2000)] {
            assert_eq!(
                event(&mut ws, "speech_start"),
                json!({"type":"speech_start","utterance":n,"start_ms":from})
            );
            assert_eq!(
                event(&mut ws, "speech_end"),
                json!({"type":"speech_end","utterance":n,"start_ms":from,"end_ms":to})
            );
        }
        for (n, part) in pcm.chunks(31_744).enumerate() {
            let n = n + 1;
            let text = format!("Part {n}.");
            reply(
                host.upload(part),
                200,
                &json!({"text":text,"language":"en"}).to_string(),
            );
            let transcript = event(&mut ws, "transcript");
            assert_eq!(transcript["utterance"], n);
            assert_eq!(transcript["raw"], text);
            let final_event = event(&mut ws, "final");
            assert_eq!(final_event["utterance"], n);
            let result = &final_event["result"];
            assert_eq!(result["raw"], text);
            assert_eq!(result["text"], text);
        }
        done(&mut ws);
        assert_eq!(
            host.stub.accept().unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
    }
}

#[test]
fn worker_errors_are_retryable_and_scoped_to_utterance() {
    let host = Host::launch(false, true);
    enum Reply {
        Status(u16),
        Exit,
        Truncated,
        Oversized,
        Stall,
        Redirect,
    }
    use Reply::*;
    for (case, code) in [
        (Status(500), "asr_failed"),
        (Status(503), "backend_unavailable"),
        (Status(200), "asr_failed"),
        (Exit, "backend_unavailable"),
        (Truncated, "backend_unavailable"),
        (Oversized, "asr_failed"),
        (Stall, "backend_unavailable"),
        (Redirect, "asr_failed"),
    ] {
        let mut ws = press(&host, &[vec![1; 640]]);
        let mut stream = host.upload(&[1; 640]);
        match case {
            Exit => drop(stream),
            Truncated => write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{{")
                .and_then(|_| stream.shutdown(std::net::Shutdown::Both))
                .unwrap(),
            Oversized => reply(
                stream,
                200,
                // Over the worker's 4 MiB reply limit.
                &json!({"text":"x".repeat(4 << 20),"language":"en"}).to_string(),
            ),
            Stall => (), // Keep the connection open past the worker deadline.
            Redirect => write!(
                stream,
                "HTTP/1.1 307 Redirect\r\nLocation: http://{}/again\r\nContent-Length: 0\r\n\r\n",
                host.stub.local_addr().unwrap()
            )
            .unwrap(),
            Status(status) => reply(stream, status, "{}"),
        }
        failure(&mut ws, code, true);
        done(&mut ws);
    }
    assert_eq!(
        host.stub.accept().unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
}

#[test]
fn disconnect_cancels_pending_worker_and_releases_session() {
    let host = Host::launch(false, true);
    let _held: Vec<_> = (0..3).map(|_| host.ready()).collect();
    let ws = press(&host, &[vec![1; 640]]);
    let mut stream = host.upload(&[1; 640]);
    failure(&mut host.connect("", &[]), "rate_limited", false);
    drop(ws);
    stream
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    assert_eq!(stream.read(&mut [0]).unwrap(), 0);
    let mut next = host.ready();
    next.send(Message::binary(vec![2; 640])).unwrap();
    event(&mut next, "speech_start");
    drop(next);
    assert_eq!(
        host.stub.accept().unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
}

#[test]
fn configured_discovery_advertises_silero_level_and_off() {
    let host = Host::launch(false, true);
    assert_eq!(
        capabilities(&host),
        json!({"contract":"0.9","modes":["transcribe"],"audio_formats":["wav","pcm_s16le","m4a","webm","mp3"],
        "listen":{"available":true,"vad":"silero","vad_models":["silero","level","off"],"speakers":false,"speaker_model":null,"talk":false},"max_audio_seconds":3,"jobs":{"enabled":false},
        "speeds":["accurate"],"max_dictionary_terms":500,"languages":["auto","en","zh"],
        "tools":{"enabled":false,"mcp":[]},"notes":{"enabled":false}})
    );
}

// Without OPENVOICE_MAX_AUDIO_SECONDS the limit is Python's 600 s: a 4 s
// press is one utterance, not split at 2,976 ms.
#[test]
fn default_audio_limit_is_600_seconds_as_in_python() {
    let host = Host::configured(|cmd, addr| {
        cmd.env_remove("OPENVOICE_MAX_AUDIO_SECONDS")
            .env("OPENVOICE_EXPERIMENTAL_ASR_PORT", addr.port().to_string());
    });
    assert_eq!(capabilities(&host)["max_audio_seconds"], 600);
    let input: Vec<u8> = (0..128_000u32).map(|i| (i % 199) as u8 | 1).collect();
    let mut ws = press(&host, &[input[..64000].to_vec(), input[64000..].to_vec()]);
    let (stream, body) = request(&host.stub, "/v1/audio/transcriptions", 200_000);
    let wav = &body[body.windows(4).position(|w| w == b"RIFF").unwrap()..];
    assert_eq!(wav[40..44], 128_000u32.to_le_bytes());
    assert_eq!(&wav[44..44 + input.len()], &input[..]);
    reply(stream, 200, r#"{"text":"one press","language":"en"}"#);
    let transcript = event(&mut ws, "transcript");
    assert_eq!(transcript["raw"], "one press");
    check_final(&mut ws, "one press", "one press", "en");
}

// Like Python's httpx client, model requests reuse an idle connection. A new
// connection per request used up the local ports at ~2,000 requests a second.
#[test]
fn worker_connections_are_reused() {
    let host = Host::launch(false, true);
    let keep_alive = |stream: &mut TcpStream, text: &str| {
        let body = json!({"text":text,"language":"en"}).to_string();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    };
    let mut ws = press(&host, &[vec![1; 640]]);
    let (mut stream, _) = request(&host.stub, "/v1/audio/transcriptions", 99_999);
    keep_alive(&mut stream, "first");
    result(&mut ws, "first");
    let mut ws = press(&host, &[vec![1; 640]]);
    let (mut stream, body) = read_request(stream, "POST", "/v1/audio/transcriptions", 99_999);
    assert!(body.windows(4).any(|w| w == b"RIFF"));
    keep_alive(&mut stream, "second");
    result(&mut ws, "second");
    assert_eq!(
        host.stub.accept().unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
}

// After stop the host waits for an outstanding request as long as its own
// worker timeout allows, not a fixed 5 s.
#[test]
fn stop_waits_for_a_slow_worker_up_to_its_timeout() {
    let host = Host::configured(|command, addr| {
        command
            .env("OPENVOICE_EXPERIMENTAL_ASR_PORT", addr.port().to_string())
            .env("OPENVOICE_EXPERIMENTAL_WORKER_TIMEOUT_MS", "10000");
    });
    let mut ws = press(&host, &[vec![1; 640]]);
    ws.get_mut()
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let stream = host.upload(&[1; 640]);
    std::thread::sleep(Duration::from_secs(6));
    reply(
        stream,
        200,
        r#"{"text":"synthetic fixture","language":"en"}"#,
    );
    result(&mut ws, "synthetic fixture");
}

fn capabilities(host: &Host) -> Value {
    let mut stream = TcpStream::connect_timeout(&host.addr, WAIT).unwrap();
    deadlines(&stream);
    write!(
        stream,
        "GET /v1/capabilities HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        host.addr
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200 "));
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}

#[test]
fn start_and_idle_deadlines() {
    let host = Host::launch(false, true);
    // Run both real 30 s deadlines concurrently, without shortening the protocol.
    let began = Instant::now();
    let mut waiting = host.connect("", &[]);
    let mut idle = host.ready();
    for ws in [&mut waiting, &mut idle] {
        ws.get_mut()
            .set_read_timeout(Some(Duration::from_secs(35)))
            .unwrap();
        failure(ws, "bad_request", false);
        assert!((29..=35).contains(&began.elapsed().as_secs()));
    }
}

fn shortcuts(host: &Host, entries: Value, raw: &str) -> Socket {
    let mut ws = host.connect("", &[]);
    let mut input = start();
    input["options"]["replacements"] = entries;
    ready(&mut ws, input);
    let frames = [vec![17; 16000], vec![0; 64000], vec![13; 3200]];
    let ws = send_audio(ws, &frames);
    let body = json!({"text":raw,"language":"en"}).to_string();
    reply(host.upload(&frames.concat()), 200, &body);
    ws
}

#[test]
fn contract_url_uses_only_literal_stub_and_preserves_raw() {
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    proxy.set_nonblocking(true).unwrap();
    let host = Host::configured(|cmd, addr| {
        cmd.arg("--contract-asr")
            .env("OPENVOICE_ASR_URL", format!("http://{addr}"));
        for key in ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
            cmd.env(key, format!("http://{}", proxy.local_addr().unwrap()));
        }
    });
    let raw = "say btw btwx";
    let mut ws = shortcuts(&host, json!([{"say":"BTW","write":"by the way"}]), raw);
    check_result(&mut ws, raw, "say by the way btwx");
    assert_eq!(proxy.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    assert_eq!(
        host.stub.accept().unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
}

#[test]
fn replacements_are_literal_longest_first_and_single_pass() {
    let host = Host::launch(false, true);
    let entries = json!([
        {"say":"btw","write":"by the way"},
        {"say":"BTW","write":"duplicate"},
        {"say":"by the way","write":"recursive"},
        {"say":"my","write":"short"},
        {"say":" my  email ","write":"stub@example.invalid"},
        {"say":"我的邮箱","write":"address"},
        {"say":"open voice","write":"OpenVoice"},
        {"say":"a+b","write":"$1"}
    ]);
    let raw = "Btw, btw. BTW! btwx xbtw _btw btw2 ébtw btw中 My--email my\temail my 请发到我的邮箱。 open-voice a+b";
    let expected = "By the way, by the way. By the way! btwx xbtw _btw btw2 ébtw btw中 stub@example.invalid stub@example.invalid short 请发到address。 OpenVoice $1";
    check_result(&mut shortcuts(&host, entries, raw), raw, expected);
    result(&mut shortcuts(&host, json!([]), raw), raw);
    let key = "界".repeat(100);
    let write = "y".repeat(2000);
    check_result(
        &mut shortcuts(&host, json!([{"say":key,"write":write}]), &key),
        &key,
        &write,
    );
}

#[test]
fn malformed_replacements_fail_before_ready_or_upload() {
    let host = Host::launch(false, true);
    for entries in [
        Value::Null,
        json!({}),
        json!([null]),
        json!([{"say":"x"}]),
        json!([{"say":0,"write":"x"}]),
        json!([{"say":"x","write":false}]),
        json!([{"say":"x","write":"y","extra":1}]),
        json!([{"say":"","write":"x"}]),
        json!([{"say":"x","write":""}]),
        json!([{"say":"界".repeat(101),"write":"x"}]),
        json!([{"say":"x","write":"y".repeat(2001)}]),
        json!([{"say":"valid","write":"value"},{"say":"invalid"}]),
    ] {
        let mut ws = host.connect("", &[]);
        let mut input = start();
        input["options"]["replacements"] = entries;
        ws.send(Message::text(input.to_string())).unwrap();
        failure(&mut ws, "bad_request", false);
    }
    assert_eq!(
        host.stub.accept().unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
}

#[test]
fn long_expansions_are_written_whole_as_python() {
    // Python has no limit on what replacements write: 40 expansions of
    // 2,000 characters are about 80 KiB.
    let host = Host::launch(false, true);
    let write = format!("{}a", "é".repeat(1999));
    let entries = json!([{"say":"x","write":write}]);
    let raw = format!("{}x.", "x ".repeat(39));
    let expected = format!("{}{write}.", format!("{write} ").repeat(39));
    assert!(expected.len() > 64 * 1024);
    let mut ws = shortcuts(&host, entries, &raw);
    check_result(&mut ws, &raw, &expected);
}

#[test]
fn a_say_of_only_spaces_is_valid_and_replaces_nothing() {
    // As Python, whose table skips the empty key.
    let host = Host::launch(false, true);
    let entries = json!([{"say":" \t","write":"x"},{"say":"btw","write":"by the way"}]);
    let mut ws = shortcuts(&host, entries, "btw, see you");
    check_result(&mut ws, "btw, see you", "by the way, see you");
}

struct Polish {
    host: Host,
    chat: TcpListener,
    trap: TcpListener,
}

impl Polish {
    fn launch() -> Self {
        Self::with(|_| {})
    }

    fn with(extra: impl FnOnce(&mut Command)) -> Self {
        let chat = TcpListener::bind("127.0.0.1:0").unwrap();
        let trap = TcpListener::bind("127.0.0.1:0").unwrap();
        chat.set_nonblocking(true).unwrap();
        trap.set_nonblocking(true).unwrap();
        let host = Host::configured(|cmd, addr| {
            let url = format!("http://{}", chat.local_addr().unwrap());
            cmd.args(["--contract-asr", "--contract-polish"])
                .env("OPENVOICE_ASR_URL", format!("http://{addr}"))
                .env("OPENVOICE_LLM_URL", &url)
                .env("OPENVOICE_MT_URL", &url);
            for key in ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
                cmd.env(key, format!("http://{}", trap.local_addr().unwrap()));
            }
            extra(cmd);
        });
        Self { host, chat, trap }
    }

    fn session(&self, raw: &str, explicit: bool) -> Socket {
        let mut ws = self.host.connect("", &[]);
        let mut input = start();
        if explicit {
            input["options"]["mode"] = json!("polish");
        } else {
            input["options"].as_object_mut().unwrap().remove("mode");
        }
        ready(&mut ws, input);
        let mut ws = send_audio(ws, &[vec![3; 640]]);
        reply(
            self.host.upload(&[3; 640]),
            200,
            &json!({"text":raw,"language":"en"}).to_string(),
        );
        // No chat response exists yet. Recognition must already be visible.
        let transcript = event(&mut ws, "transcript");
        assert!(transcript["raw"] == raw);
        assert_eq!(transcript["utterance"], 1);
        assert_eq!(transcript["language"], "en");
        ws
    }

    fn pending(&self, raw: &str) -> TcpStream {
        let (stream, body) = request(&self.chat, "/v1/chat/completions", 1 << 20);
        let payload: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["model"], "experimental-polish-stub");
        assert_eq!(payload["temperature"], 0);
        let messages = payload["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], "system");
        // Python's clean-up policy, and the transcript's language.
        let system = messages[0]["content"].as_str().unwrap();
        assert!(system.starts_with("Act as a verbatim dictation editor."));
        assert!(system.ends_with(". Return it in English.") || system.ends_with("filler 那个)."));
        assert_eq!(messages[1]["role"], "user");
        let envelope: Value =
            serde_json::from_str(messages[1]["content"].as_str().unwrap()).unwrap();
        assert!(envelope == json!({"settings":{},"transcript":raw}));
        stream
    }

    fn no_extra_calls(&self) {
        for listener in [&self.chat, &self.host.stub, &self.trap] {
            assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
        }
    }
}

fn polished(mut ws: Socket, raw: &str, text: &str, warning: Option<&str>, attempted: bool) {
    let value = event(&mut ws, "final");
    assert_eq!(value["utterance"], 1);
    let result = &value["result"];
    assert_eq!(result["mode"], "polish");
    assert_eq!(result["request_id"], "case");
    assert_eq!(result["language"], "en");
    assert!(result["raw"] == raw && result["text"] == text);
    assert_eq!(result["warnings"], json!(warning.as_slice()));
    assert_eq!(result["models"]["llm"].is_string(), attempted);
    assert_eq!(result["timings_ms"]["polish"].is_u64(), attempted);
    done(&mut ws);
}

fn completion(text: &str, reason: &str) -> String {
    json!({"choices":[{"message":{"role":"assistant","content":text},"finish_reason":reason}]})
        .to_string()
}

#[test]
fn default_and_explicit_polish_keep_raw_and_skip_clean_text() {
    let p = Polish::launch();
    assert_eq!(
        capabilities(&p.host)["modes"],
        json!(["transcribe", "polish", "respond"])
    );
    for (raw, edit, explicit) in [
        ("um hi there", "Hi there.", false),
        ("Um, price is $50.", "Price is $50.", true),
        (
            "Uh, can you check the build?",
            "Can you check the build?",
            true,
        ),
        ("um I am not not going", "I am not not going.", false),
    ] {
        let ws = p.session(raw, explicit);
        reply(p.pending(raw), 200, &completion(edit, "stop"));
        polished(ws, raw, edit, None, true);
        p.no_extra_calls();
    }
    // As Python, Chinese goes to the model too.
    let raw = "嗯，明天见。";
    let ws = p.session(raw, true);
    reply(p.pending(raw), 200, &completion("明天见。", "stop"));
    polished(ws, raw, "明天见。", None, true);
    p.no_extra_calls();
    // A reply over the old 16 KiB limit is read: Python reads any size.
    let ws = p.session(raw, true);
    let padded = format!("{}{}", " ".repeat(20_000), completion("明天见。", "stop"));
    reply(p.pending(raw), 200, &padded);
    polished(ws, raw, "明天见。", None, true);
    p.no_extra_calls();
    for (raw, warning) in [
        ("See you at three.", "polish_not_needed"),
        ("The umbrella is here.", "polish_not_needed"),
        ("", "polish_skipped_empty"),
    ] {
        polished(p.session(raw, true), raw, raw, Some(warning), false);
        p.no_extra_calls();
    }
    let raw = "um hi there";
    result(&mut shortcuts(&p.host, json!([]), raw), raw);
    p.no_extra_calls();
}

#[test]
fn polish_rejects_incomplete_or_unsafe_edits() {
    let p = Polish::launch();
    for (raw, body) in [
        ("um hi there", completion("Hi there.", "length")),
        ("um hi there", completion("  ", "stop")),
        ("um hi there", completion("New words.", "stop")),
        ("um do not change it", completion("Do change it.", "stop")),
        ("um can you help?", completion("Yes I can.", "stop")),
        ("um can you help?", completion("Can you help.", "stop")),
        ("um hi there", "{".into()),
        ("um hi there", r#"{"choices":[]}"#.into()),
        (
            "um hi there",
            format!("{}{}", " ".repeat(4 << 20), completion("Hi there.", "stop")),
        ),
    ] {
        let ws = p.session(raw, true);
        reply(p.pending(raw), 200, &body);
        polished(ws, raw, raw, Some("polish_failed"), true);
        p.no_extra_calls();
    }
}

#[test]
fn mixed_language_polish_preserves_raw_on_http_and_listen() {
    let p = Polish::launch();
    let raw = "[咳嗽] 嗯，我们 350 元的 open voice API 预算够吗？";
    let source = "嗯，我们 350 元的 open voice API 预算够吗？";
    let dictionary = json!([{"term":"OpenVoice","aliases":["", "open voice"]}]);
    let options = json!({"mode":"polish","request_id":"case","dictionary":dictionary,
        "replacements":[{"say":"API","write":"API-v2"}]});
    let good = "我们 350 元的 OpenVoice API 预算够吗？";
    let mut case = 0;
    for (status, body, expected) in [
        (
            200,
            completion(good, "stop"),
            Some("我们 350 元的 OpenVoice API-v2 预算够吗？"),
        ),
        (200, completion("够了，350 元就可以。", "stop"), None),
        (
            200,
            completion("我们 351 元的 OpenVoice API 预算够吗？", "stop"),
            None,
        ),
        (
            200,
            completion("我们 350 元的 OpenVoice API 预算够吗", "stop"),
            None,
        ),
        (200, completion(good, "length"), None),
        (200, completion(" \n", "stop"), None),
        (
            200,
            r#"{"choices":[{"message":{"content":null}}]}"#.into(),
            None,
        ),
        (
            200,
            r#"{"choices":[{"message":{"content":{}}}]}"#.into(),
            None,
        ),
        (200, r#"{"choices":[]}"#.into(), None),
        (503, "{}".into(), None),
    ] {
        for listen in [false, true] {
            let (client, mut ws) = if listen {
                let mut ws = p.host.connect("", &[]);
                let mut value = start();
                value["options"] = options.clone();
                ready(&mut ws, value);
                (None, Some(send_audio(ws, &[vec![3; 640]])))
            } else {
                let addr = p.host.addr;
                // An id of its own: a result is kept under its id.
                case += 1;
                let mut options = options.clone();
                options["request_id"] = json!(format!("case {case}"));
                let body = dictate::form(
                    Some(&dictate::wav(&[3; 640], 1)),
                    Some(&options.to_string()),
                );
                (
                    Some(std::thread::spawn(move || dictate::post(addr, &body))),
                    None,
                )
            };
            let (stream, upload) = request(&p.host.stub, "/v1/audio/transcriptions", 99_999);
            let hint = b"name=\"prompt\"\r\n\r\nOpenVoice\r\n";
            assert!(upload.windows(hint.len()).any(|part| part == hint));
            reply(
                stream,
                200,
                &json!({"text":format!("language Chinese<asr_text>{raw}")}).to_string(),
            );
            if let Some(ws) = ws.as_mut() {
                let transcript = event(ws, "transcript");
                assert_eq!(transcript["utterance"], 1);
                assert_eq!(transcript["raw"], raw);
                assert_eq!(transcript["language"], "zh");
            }
            let (stream, sent) = request(&p.chat, "/v1/chat/completions", 1 << 20);
            let sent: Value = serde_json::from_slice(&sent).unwrap();
            let envelope: Value =
                serde_json::from_str(sent["messages"][1]["content"].as_str().unwrap()).unwrap();
            assert_eq!(
                envelope,
                json!({"settings":{"dictionary":dictionary},"transcript":source})
            );
            reply(stream, status, &body);
            let result = if let Some(client) = client {
                let (status, result) = client.join().unwrap();
                assert_eq!(status, 200, "{result}");
                result
            } else {
                let mut ws = ws.unwrap();
                let final_event = event(&mut ws, "final");
                assert_eq!(final_event["utterance"], 1);
                done(&mut ws);
                final_event["result"].clone()
            };
            let text = expected.unwrap_or("嗯，我们 350 元的 open voice API-v2 预算够吗？");
            assert_eq!(result["raw"], raw);
            assert_eq!(result["text"], text);
            assert_eq!(result["language"], "zh");
            assert_eq!(
                result["warnings"],
                if expected.is_some() {
                    json!(["noise_removed"])
                } else {
                    json!(["noise_removed", "polish_failed"])
                }
            );
            p.no_extra_calls();
        }
    }
}

#[test]
fn polish_failure_timeout_redirect_and_bounds_preserve_raw() {
    let p = Polish::launch();
    let raw = "um hi there";
    for kind in ["failure", "redirect", "truncated", "timeout"] {
        let ws = p.session(raw, false);
        let mut stream = p.pending(raw);
        match kind {
            "failure" => reply(stream, 500, "{}"),
            "redirect" => write!(
                stream,
                "HTTP/1.1 307 Redirect\r\nLocation: http://{}/again\r\nContent-Length: 0\r\n\r\n",
                p.trap.local_addr().unwrap()
            )
            .unwrap(),
            "truncated" => {
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: 32\r\n\r\n{{").unwrap();
                drop(stream);
            }
            "timeout" => (),
            _ => unreachable!(),
        }
        polished(ws, raw, raw, Some("polish_failed"), true);
        p.no_extra_calls();
    }
    // As Python, a long transcript and one that escapes to more bytes go
    // to the model like any other.
    for raw in [
        format!("um {}", "word ".repeat(1000).trim_end()),
        format!("um say {} now", "\\".repeat(2100)),
    ] {
        let ws = p.session(&raw, true);
        reply(p.pending(&raw), 200, &completion(&raw[3..], "stop"));
        polished(ws, &raw, &raw[3..], None, true);
        p.no_extra_calls();
    }
}

#[test]
fn disconnect_cancels_polish() {
    let p = Polish::launch();
    let raw = "um hi there";
    let ws = p.session(raw, false);
    let mut stream = p.pending(raw);
    drop(ws);
    stream
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    assert_eq!(stream.read(&mut [0]).unwrap(), 0);
    p.no_extra_calls();
}

fn expect_polish_accepted(raw: &str, edit: &str) {
    let p = Polish::launch();
    let ws = p.session(raw, false);
    reply(p.pending(raw), 200, &completion(edit, "stop"));
    polished(ws, raw, edit, None, true);
    p.no_extra_calls();
}

fn expect_polish_fallback(raw: &str, edit: &str) {
    let p = Polish::launch();
    let ws = p.session(raw, false);
    reply(p.pending(raw), 200, &completion(edit, "stop"));
    polished(ws, raw, raw, Some("polish_failed"), true);
    p.no_extra_calls();
}

#[test]
fn punctuation_guard_currency_fallback() {
    expect_polish_fallback("Um, price is $50.", "Price is 50.");
}

#[test]
fn punctuation_guard_operator_fallback() {
    expect_polish_fallback("Um, x > y.", "x < y.");
}

// Python's guard compares words, so commas may change: removing the
// fillers of "I mean, we should, you know, ship it" needs that.
#[test]
fn punctuation_guard_allows_comma_edits_as_python() {
    expect_polish_accepted("Um, let's eat, Sam.", "Let's eat Sam.");
    expect_polish_accepted("um stop, then go.", "Stop then, go.");
}

#[test]
fn punctuation_guard_moved_symbol_fallback() {
    expect_polish_fallback("Um, pay $5 or 10.", "Pay 5 or $10.");
    // The entire punctuation sequence is unchanged, including the final period.
    expect_polish_fallback("um pay $5 or 10.", "Pay 5 or $10.");
}

#[test]
fn repeat_guard_double_negation_fallback() {
    expect_polish_fallback("I am not not going", "I am not going");
    expect_polish_fallback("um I am not not going", "I am not going.");
}

// Repeats and fillers are what clean-up removes, as Python's guard allows.
#[test]
fn repeats_and_fillers_may_go_as_in_python() {
    expect_polish_accepted("turn left turn left then stop", "Turn left then stop.");
    expect_polish_accepted("go now go now go now go now", "Go now.");
    expect_polish_accepted("I I think so", "I think so.");
    expect_polish_accepted("I do not I do not agree", "I do not agree.");
    expect_polish_accepted("um um hi there", "Um hi there.");
    expect_polish_accepted("we um should go", "We should go.");
}

#[path = "listen/translate.rs"]
mod translate;

#[path = "listen/summary.rs"]
mod summary;

#[path = "listen/level.rs"]
mod level;

#[path = "listen/silero.rs"]
mod silero;

#[path = "listen/partials.rs"]
mod partials;

#[path = "listen/dictate.rs"]
mod dictate;

#[path = "listen/jobs.rs"]
mod jobs;

#[path = "listen/health.rs"]
mod health;

#[path = "listen/warm.rs"]
mod warm;

#[path = "listen/keys.rs"]
mod keys;

#[path = "listen/live.rs"]
mod live;
#[path = "listen/respond.rs"]
mod respond;
#[path = "listen/speakers.rs"]
mod speakers;
#[path = "listen/talk.rs"]
mod talk;
#[path = "listen/text.rs"]
mod text;
#[path = "listen/transcriptions.rs"]
mod transcriptions;

// The app sends the whole dictionary in `start`: far over the 4 KiB other
// controls may use.
#[test]
fn a_start_with_a_full_dictionary_is_accepted() {
    let host = Host::launch(false, true);
    let terms: Vec<Value> = (0..500)
        .map(|i| json!({"term":format!("term-{i}-{}", "x".repeat(80)),"aliases":["alias one","alias two"]}))
        .collect();
    let mut value = start();
    value["options"] = json!({"mode":"transcribe","request_id":"case","language":"auto",
        "speed":"accurate","dictionary":terms,"context":{"app_id":"com.apple.mail"}});
    assert!(value.to_string().len() > 50_000);
    let mut ws = host.connect("", &[]);
    ready(&mut ws, value);
    stop(&mut ws);
    done(&mut ws);
}

#[path = "listen/notes.rs"]
mod notes;
