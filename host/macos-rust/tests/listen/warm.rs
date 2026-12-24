// Python's warm-up (#318): with --app, one tiny real request to each model
// server at start-up, retried while a server is not up yet, and the
// models a listen session will use when it opens.
use super::*;

pub(super) fn listener() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    (listener, url)
}

pub(super) fn warm_asr(listener: &TcpListener, model: &str) {
    let (stream, body) = request(listener, "/v1/audio/transcriptions", 99_999);
    let field = format!("name=\"model\"\r\n\r\n{model}\r\n");
    assert!(body.windows(field.len()).any(|w| w == field.as_bytes()));
    assert!(body.windows(9).any(|w| w == b"warm.wav\""));
    // 1 s of Python's quiet square wave.
    let wave = [0x40, 0x00, 0xc0, 0xff].repeat(8000);
    assert!(body.windows(wave.len()).any(|w| w == wave));
    reply(stream, 200, r#"{"text":""}"#);
}

pub(super) fn warm_chat(listener: &TcpListener, model: &str) {
    let (stream, body) = request(listener, "/v1/chat/completions", 4096);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        body,
        json!({"model":model,"messages":[{"role":"user","content":"Hi"}],"max_tokens":1})
    );
    reply(stream, 200, &completion("Hi", "length"));
}

fn quiet(listener: &TcpListener) {
    sleep(Duration::from_millis(300));
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

fn app(asr: &str, fast: &str, llm: &str, mt: Option<&str>, warm: &str) -> Host {
    let (asr, fast, llm) = (asr.to_owned(), fast.to_owned(), llm.to_owned());
    let mt = mt.map(str::to_owned);
    let warm = warm.to_owned();
    Host::configured(move |command, _| {
        command
            .arg("--app")
            .env("OPENVOICE_WARM_UP", warm)
            .env("OPENVOICE_ASR_URL", asr)
            .env("OPENVOICE_ASR_MODEL", "fixture/asr")
            .env("OPENVOICE_ASR_FAST_URL", fast)
            .env("OPENVOICE_ASR_FAST_MODEL", "fixture/fast")
            .env("OPENVOICE_LLM_URL", llm)
            .env("OPENVOICE_LLM_MODEL", "fixture/llm");
        if let Some(mt) = mt {
            command
                .env("OPENVOICE_MT_URL", mt)
                .env("OPENVOICE_MT_MODEL", "fixture/mt");
        }
    })
}

fn session(host: &Host, options: Value) -> Socket {
    let mut ws = host.connect("", &[]);
    let mut value = start();
    value["options"] = options;
    ready(&mut ws, value);
    ws
}

#[test]
fn app_mode_warms_every_model_and_each_session_its_own() {
    let (asr, asr_url) = listener();
    let (fast, fast_url) = listener();
    let (llm, llm_url) = listener();
    let (mt, mt_url) = listener();
    let host = app(&asr_url, &fast_url, &llm_url, Some(&mt_url), "1");
    warm_asr(&asr, "fixture/asr");
    warm_asr(&fast, "fixture/fast");
    warm_chat(&llm, "fixture/llm");
    warm_chat(&mt, "fixture/mt");
    // Warmed within 30 s: a session opening now warms nothing again.
    let mut ws = session(
        &host,
        json!({"mode":"translate","output_language":"fr","speed":"fast"}),
    );
    stop(&mut ws);
    done(&mut ws);
    for listener in [&asr, &fast, &llm, &mt] {
        quiet(listener);
    }
}

// A server still starting is tried again every 5 s; one that answers, even
// with an error, is left alone.
#[test]
fn start_up_waits_for_a_server_still_starting() {
    let port = {
        let probe = TcpListener::bind("127.0.0.1:0").unwrap();
        probe.local_addr().unwrap().port()
    };
    let asr_url = format!("http://127.0.0.1:{port}");
    let (llm, llm_url) = listener();
    let started = Instant::now();
    let _host = app(&asr_url, "none", &llm_url, None, "1");
    let (stream, _) = request(&llm, "/v1/chat/completions", 4096);
    reply(stream, 503, "{}");
    // Nothing listens on the speech port yet; it comes up later.
    sleep(Duration::from_millis(1500));
    let asr = TcpListener::bind(("127.0.0.1", port)).unwrap();
    asr.set_nonblocking(true).unwrap();
    let end = Instant::now() + Duration::from_secs(8);
    let (stream, _) = loop {
        match asr.accept() {
            Ok(accepted) => break accepted,
            Err(e) if e.kind() == ErrorKind::WouldBlock && Instant::now() < end => {
                sleep(Duration::from_millis(20))
            }
            other => panic!("no retry: {other:?}"),
        }
    };
    assert!(
        started.elapsed() >= Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    stream.set_nonblocking(false).unwrap();
    deadlines(&stream);
    let (stream, _) = read_request(stream, "POST", "/v1/audio/transcriptions", 99_999);
    reply(stream, 200, r#"{"text":""}"#);
    quiet(&llm);
}

#[test]
fn warm_up_off_and_contract_stubs_get_no_warm_up() {
    let (asr, asr_url) = listener();
    let (llm, llm_url) = listener();
    let host = app(&asr_url, "none", &llm_url, None, "0");
    let mut ws = session(&host, json!({"mode":"polish"}));
    stop(&mut ws);
    done(&mut ws);
    quiet(&asr);
    quiet(&llm);
    // The contract runner's stubs: never warmed.
    let host = Host::launch(false, true);
    let mut ws = host.ready();
    stop(&mut ws);
    done(&mut ws);
    quiet(&host.stub);
}

// Past the 30 s gap, a session warms what it will use: the fast speech
// model when asked for, and for translation on the text model, that model.
#[test]
fn a_session_warms_its_own_models_after_the_gap() {
    let (asr, asr_url) = listener();
    let (fast, fast_url) = listener();
    let (llm, llm_url) = listener();
    let host = app(&asr_url, &fast_url, &llm_url, None, "1");
    warm_asr(&asr, "fixture/asr");
    warm_asr(&fast, "fixture/fast");
    warm_chat(&llm, "fixture/llm");
    sleep(Duration::from_secs(31));
    let mut ws = session(
        &host,
        json!({"mode":"translate","output_language":"de","speed":"fast"}),
    );
    warm_asr(&fast, "fixture/fast");
    warm_chat(&llm, "fixture/llm");
    stop(&mut ws);
    done(&mut ws);
    quiet(&asr);
    // Transcribe at the accurate speed: speech only.
    sleep(Duration::from_secs(1));
    let mut ws = session(&host, json!({}));
    warm_asr(&asr, "fixture/asr");
    stop(&mut ws);
    done(&mut ws);
    quiet(&llm);
    quiet(&fast);
}
