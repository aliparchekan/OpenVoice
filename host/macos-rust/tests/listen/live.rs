// Talking with a live model (Labs, OPENVOICE_LIVE_URL): it hears and speaks
// by itself, and decides the turns. A stand-in for its server here.
use super::{respond::Agent, silero::signal, *};
use tungstenite::accept;

struct Live {
    agent: Agent,
    server: TcpListener,
}

fn talk() -> Value {
    json!({"type":"start","audio":{"encoding":"pcm_s16le","sample_rate":16000,"channels":1},
           "talk":true,"options":{"mode":"respond","request_id":"case"}})
}

impl Live {
    fn launch(labs: bool) -> Self {
        Self::serving(labs, |addr| format!("ws://{addr}/ws/amphionlive"))
    }

    fn serving(labs: bool, url: impl Fn(std::net::SocketAddr) -> String) -> Self {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        server.set_nonblocking(true).unwrap();
        let url = url(server.local_addr().unwrap());
        let agent = Agent::launch_configured(false, None, |cmd| {
            cmd.env("OPENVOICE_LIVE_URL", url);
            if labs {
                cmd.env("OPENVOICE_LABS", "1");
            }
        });
        Self { agent, server }
    }

    /// The model's side of a talk that opens: it was asked to start.
    fn model(&self) -> Socket {
        let mut model = self.socket();
        assert_eq!(
            told(&mut model),
            json!({"type":"session.start","mode":"qa","prompt_language":"en",
                   "playback_feedback":true})
        );
        model
    }

    fn socket(&self) -> Socket {
        let end = Instant::now() + WAIT;
        let stream = loop {
            match self.server.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == ErrorKind::WouldBlock && Instant::now() < end => {
                    sleep(Duration::from_millis(5));
                }
                other => panic!("the model was not asked: {other:?}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        accept(stream).unwrap()
    }

    fn open(&self) -> (Socket, Socket) {
        let mut ws = self.agent.host.connect("", &[]);
        ws.send(Message::text(talk().to_string())).unwrap();
        let mut model = self.model();
        says(
            &mut model,
            json!({"type":"session.ready","output_sample_rate":48000}),
        );
        assert_eq!(
            event(&mut ws, "ready"),
            json!({"type":"ready","request_id":"case",
                   "voice":{"encoding":"pcm_s16le","sample_rate":24000,"channels":1}})
        );
        (ws, model)
    }

    fn hears(&self, text: &str) {
        let (asr, _) = request(&self.agent.host.stub, "/v1/audio/transcriptions", 1 << 22);
        reply(
            asr,
            200,
            &json!({"text": text, "language": "en"}).to_string(),
        );
    }
}

fn says(model: &mut Socket, message: Value) {
    model.send(Message::text(message.to_string())).unwrap();
}

/// `ms` of voice as the model sends it, at 48 kHz: 1, 2, 1, 2, ...
fn speaks(model: &mut Socket, ms: usize) {
    let pair = [1i16.to_le_bytes(), 2i16.to_le_bytes()].concat();
    model.send(Message::binary(pair.repeat(24 * ms))).unwrap();
}

/// The next thing the model is told that is not the microphone.
fn told(model: &mut Socket) -> Value {
    loop {
        if let Message::Text(text) = model.read().unwrap() {
            return serde_json::from_str(&text).unwrap();
        }
    }
}

/// The next `bytes` of the microphone that reach the model.
fn microphone(model: &mut Socket, bytes: usize) -> Vec<u8> {
    let mut got = Vec::new();
    while got.len() < bytes {
        got.extend_from_slice(&model.read().unwrap().into_data());
    }
    got
}

/// A quarter of a second of something Silero takes for speech, then quiet.
fn speech(ws: &mut Socket) -> Vec<u8> {
    let sound = [signal(16), vec![0; 20 * 1024]].concat();
    for part in sound.chunks(3200) {
        ws.send(Message::binary(part.to_vec())).unwrap();
    }
    sound
}

fn voice(ws: &mut Socket, ms: usize) {
    let Message::Binary(pcm) = ws.read().unwrap() else {
        panic!("no voice");
    };
    // Every second sample is left out: 24 kHz.
    assert_eq!(pcm, 1i16.to_le_bytes().repeat(24 * ms));
}

#[test]
fn a_live_model_hears_the_microphone_and_its_answer_is_told_as_any() {
    let t = Live::launch(true);
    assert_eq!(capabilities(&t.agent.host)["listen"]["talk"], true);
    let (mut ws, mut model) = t.open();
    let sound = speech(&mut ws);
    let got = microphone(&mut model, sound.len());
    assert!(got == sound, "the model gets the microphone as it is");
    assert_eq!(
        event(&mut ws, "speech_start"),
        json!({"type":"speech_start","utterance":1,"start_ms":0})
    );
    assert_eq!(event(&mut ws, "speech_end")["utterance"], 1);

    says(&mut model, json!({"type":"reply.started","frame":1}));
    // The model writes parts of words; `say` has whole sentences.
    for delta in ["It is Pa", "ris. A", " city."] {
        says(&mut model, json!({"type":"reply.text","delta":delta}));
        assert_eq!(event(&mut ws, "delta")["text"], delta);
    }
    speaks(&mut model, 500);
    // The voice does not wait for what the user said to be written down,
    // but its words do: a `transcript` begins the answer anew.
    voice(&mut ws, 500);
    t.hears("What is the capital of France?");
    assert_eq!(
        event(&mut ws, "transcript"),
        json!({"type":"transcript","utterance":1,"raw":"What is the capital of France?","language":"en"})
    );
    assert_eq!(
        event(&mut ws, "say"),
        json!({"type":"say","utterance":1,"text":"It is Paris."})
    );

    // The model is told when the end of its voice was played, not before.
    says(&mut model, json!({"type":"audio.end","id":"7"}));
    assert_eq!(event(&mut ws, "say")["text"], "A city.");
    ws.send(Message::text(r#"{"type":"played","ms":400}"#))
        .unwrap();
    ws.send(Message::text(r#"{"type":"played","ms":500}"#))
        .unwrap();
    assert_eq!(
        told(&mut model),
        json!({"type":"playback.drained","id":"7"})
    );
    says(
        &mut model,
        json!({"type":"reply.done","reason":"eos","text":"It is Paris. A city."}),
    );
    let last = event(&mut ws, "final");
    assert_eq!(last["utterance"], 1);
    assert_eq!(
        (&last["result"]["raw"], &last["result"]["text"]),
        (
            &json!("What is the capital of France?"),
            &json!("It is Paris. A city.")
        )
    );
    stop(&mut ws);
    done(&mut ws);
}

#[test]
fn only_the_model_decides_that_the_user_interrupts() {
    let t = Live::launch(true);
    let (mut ws, mut model) = t.open();
    let mut said = speech(&mut ws).len();
    event(&mut ws, "speech_start");
    event(&mut ws, "speech_end");
    says(&mut model, json!({"type":"reply.started"}));
    says(
        &mut model,
        json!({"type":"reply.text","delta":"Once upon a time"}),
    );
    speaks(&mut model, 3000);
    event(&mut ws, "delta");
    voice(&mut ws, 3000);
    t.hears("Tell me a story.");
    event(&mut ws, "transcript");
    ws.send(Message::text(r#"{"type":"played","ms":1000}"#))
        .unwrap();
    // A sound over the voice: the pipeline would turn the voice down. Here
    // the client is told nothing, until the model stops for it. Two short
    // sounds ("Sorry," ... "wait") are one thing said.
    said += speech(&mut ws).len() + speech(&mut ws).len();
    microphone(&mut model, said);
    says(&mut model, json!({"type":"reply.text","delta":" there"}));
    assert_eq!(event(&mut ws, "delta")["text"], " there");
    says(&mut model, json!({"type":"yield"}));
    says(&mut model, json!({"type":"reply.done","reason":"yield"}));
    let mut seen = Vec::new();
    while seen
        .last()
        .is_none_or(|e: &Value| e["type"] != "speech_end")
    {
        let Message::Text(text) = ws.read().unwrap() else {
            panic!("no voice is due");
        };
        seen.push(serde_json::from_str(&text).unwrap());
    }
    // The words the voice had begun on, then the stop.
    assert_eq!(
        seen[..3],
        [
            json!({"type":"say","utterance":1,"text":"Once upon a time there"}),
            json!({"type":"voice_stop"}),
            json!({"type":"interrupted","utterance":2,"joined":false})
        ]
    );
    // From the first of the two sounds, with the chunks kept from before it;
    // the second is 36 chunks later.
    assert_eq!(seen.last().unwrap()["start_ms"], 32 * 32);
    // What was said over the voice is the next request, cut-off answers
    // have no `final`.
    says(&mut model, json!({"type":"reply.started"}));
    says(&mut model, json!({"type":"reply.text","delta":"Sure."}));
    speaks(&mut model, 200);
    assert_eq!(
        event(&mut ws, "delta"),
        json!({"type":"delta","utterance":2,"text":"Sure."})
    );
    voice(&mut ws, 200);
    t.hears("No, about a dog.");
    assert_eq!(event(&mut ws, "transcript")["utterance"], 2);
    says(&mut model, json!({"type":"audio.end","id":"2"}));
    assert_eq!(event(&mut ws, "say")["text"], "Sure.");
    stop(&mut ws);
    done(&mut ws);
}

#[test]
fn a_reset_is_a_new_conversation_with_the_model() {
    let t = Live::launch(true);
    let (mut ws, _model) = t.open();
    ws.send(Message::text(r#"{"type":"reset"}"#)).unwrap();
    // The server may still hold on to the last talk: it is asked again.
    says(
        &mut t.model(),
        json!({"type":"error","message":"another session is running"}),
    );
    let mut model = t.model();
    says(
        &mut model,
        json!({"type":"session.ready","output_sample_rate":48000}),
    );
    assert_eq!(event(&mut ws, "reset"), json!({"type":"reset"}));
    // A model that is gone ends the session.
    drop(model);
    let e = event(&mut ws, "error");
    assert_eq!(
        e["error"],
        json!({"code":"internal","message":"Host error.","retryable":true})
    );
    close(&mut ws, 1011);
}

// A live talk takes the messages every talk takes: the Stop button of a
// computer-use task and an answer to a question, with nothing to stop or to
// answer. A talk that asks for computer use is refused, as any.
#[test]
fn a_live_talk_takes_a_task_stop_and_no_computer_use() {
    let t = Live::launch(true);
    let (mut ws, mut model) = t.open();
    for input in [
        json!({"type":"task_stop"}),
        json!({"type":"confirm","id":"gone","choice":"yes"}),
    ] {
        ws.send(Message::text(input.to_string())).unwrap();
    }
    // It goes on: what is said reaches the model.
    ws.send(Message::binary(vec![0; 32_000])).unwrap();
    microphone(&mut model, 6400);
    drop((ws, model));
    let mut ws = t.agent.host.connect("", &[]);
    let mut start = talk();
    start["options"]["computer"] = json!({"enabled": true});
    ws.send(Message::text(start.to_string())).unwrap();
    failure(&mut ws, "bad_request", false);
}

#[test]
fn a_live_model_is_a_labs_feature_on_this_machine() {
    // Without Labs the setting is not read, and there is no voice.
    let off = Live::launch(false);
    assert_eq!(capabilities(&off.agent.host)["listen"]["talk"], false);
    let mut ws = off.agent.host.connect("", &[]);
    ws.send(Message::text(talk().to_string())).unwrap();
    failure(&mut ws, "speak_off", false);
    // The microphone goes to it without a pause: nowhere but here.
    let run = |url: &str| {
        Command::new(env!("CARGO_BIN_EXE_openvoice-macos-experiment"))
            .args(["--contract-asr", "--contract-polish"])
            .env_clear()
            .env("OPENVOICE_PORT", "0")
            .env("OPENVOICE_LABS", "1")
            .env("OPENVOICE_LIVE_URL", url)
            .output()
            .unwrap()
    };
    for url in [
        "ws://example.com/ws",
        "https://127.0.0.1/",
        "http://example.com/",
        "http://127.0.0.1:1/elsewhere",
        "nonsense",
    ] {
        let out = run(url);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("Invalid OPENVOICE_LIVE_URL"));
    }
}

#[test]
fn an_interruption_only_the_model_heard_is_a_turn_after_a_long_answer() {
    let t = Live::launch(true);
    let (mut ws, mut model) = t.open();
    let mut said = speech(&mut ws).len();
    event(&mut ws, "speech_start");
    event(&mut ws, "speech_end");
    says(&mut model, json!({"type":"reply.started"}));
    speaks(&mut model, 3000);
    voice(&mut ws, 3000);
    t.hears("Tell me a story.");
    event(&mut ws, "transcript");
    // The user listens for longer than an answer may take, and then speaks
    // too quietly for the voice detector.
    for _ in 0..6 {
        ws.send(Message::binary([1, 0].repeat(16000))).unwrap();
        said += 32000;
    }
    microphone(&mut model, said);
    says(&mut model, json!({"type":"yield"}));
    event(&mut ws, "voice_stop");
    assert_eq!(event(&mut ws, "interrupted")["utterance"], 2);
    event(&mut ws, "speech_end");
    // The turn is still open: what comes next is part of it.
    ws.send(Message::binary([2, 0].repeat(16000))).unwrap();
    microphone(&mut model, 31 * 1024);
    says(&mut model, json!({"type":"reply.started"}));
    let (asr, body) = request(&t.agent.host.stub, "/v1/audio/transcriptions", 1 << 22);
    assert!(body.windows(1024).any(|w| w == [2, 0].repeat(512)));
    reply(asr, 200, r#"{"text":"Wait.","language":"en"}"#);
    assert_eq!(event(&mut ws, "transcript")["utterance"], 2);
    stop(&mut ws);
    done(&mut ws);
}

/// The host asks for what was said to be written down, and gets no answer
/// yet.
fn asked(t: &Live) -> TcpStream {
    request(&t.agent.host.stub, "/v1/audio/transcriptions", 1 << 22).0
}

#[test]
fn words_that_come_late_are_not_taken_for_the_next_turn() {
    let t = Live::launch(true);
    let (mut ws, mut model) = t.open();
    let mut said = speech(&mut ws).len();
    event(&mut ws, "speech_start");
    event(&mut ws, "speech_end");
    says(&mut model, json!({"type":"reply.started"}));
    speaks(&mut model, 3000);
    voice(&mut ws, 3000);
    let mut late = asked(&t);
    // The user interrupts before the speech model has answered.
    said += speech(&mut ws).len();
    microphone(&mut model, said);
    says(&mut model, json!({"type":"yield"}));
    assert_eq!(event(&mut ws, "voice_stop"), json!({"type":"voice_stop"}));
    assert_eq!(
        event(&mut ws, "speech_dropped"),
        json!({"type":"speech_dropped","utterance":1})
    );
    assert_eq!(event(&mut ws, "interrupted")["utterance"], 2);
    let _ = write!(
        late,
        "HTTP/1.1 200 Stub\r\nContent-Length: 32\r\nConnection: close\r\n\r\n{{\"text\":\"First.\",\"language\":\"en\"}}"
    );
    event(&mut ws, "speech_end");
    says(&mut model, json!({"type":"reply.started"}));
    t.hears("Second.");
    assert_eq!(
        event(&mut ws, "transcript"),
        json!({"type":"transcript","utterance":2,"raw":"Second.","language":"en"})
    );
    stop(&mut ws);
    done(&mut ws);
}

#[test]
fn a_turn_without_words_or_without_an_answer_ends_all_the_same() {
    let t = Live::launch(true);
    let (mut ws, mut model) = t.open();
    // Each time until the host has passed the sound on, as it takes a while
    // to look for speech in it.
    let speaks = |ws: &mut Socket, model: &mut Socket, turn: usize| {
        let said = speech(ws);
        microphone(model, said.len());
        assert_eq!(event(ws, "speech_start")["utterance"], turn);
        event(ws, "speech_end");
    };
    let quiet = |ws: &mut Socket, model: &mut Socket| {
        for _ in 0..6 {
            ws.send(Message::binary(vec![0; 32000])).unwrap();
        }
        microphone(model, 6 * 32000);
    };
    let ends = |model: &mut Socket| says(model, json!({"type":"reply.done","reason":"eos"}));
    // No words in it: a cough.
    speaks(&mut ws, &mut model, 1);
    says(&mut model, json!({"type":"reply.started"}));
    t.hears("");
    assert_eq!(
        event(&mut ws, "speech_dropped"),
        json!({"type":"speech_dropped","utterance":1})
    );
    ends(&mut model);
    // The speech model fails. Neither has a `final`.
    speaks(&mut ws, &mut model, 2);
    says(&mut model, json!({"type":"reply.started"}));
    reply(asked(&t), 500, "{}");
    let e = event(&mut ws, "error");
    assert_eq!(e["utterance"], 2);
    assert_eq!(
        e["error"],
        json!({"code":"asr_failed","message":"Recognition failed.","retryable":true})
    );
    ends(&mut model);
    // The model does not answer: a noise is dropped, a question has no
    // answer.
    speaks(&mut ws, &mut model, 3);
    quiet(&mut ws, &mut model);
    t.hears("");
    assert_eq!(event(&mut ws, "speech_dropped")["utterance"], 3);
    // Nor does it get the answer to the question before it.
    speaks(&mut ws, &mut model, 4);
    says(&mut model, json!({"type":"reply.started"}));
    says(
        &mut model,
        json!({"type":"reply.text","delta":"It is noon. Or"}),
    );
    event(&mut ws, "delta");
    t.hears("What time is it?");
    event(&mut ws, "transcript");
    ends(&mut model);
    assert_eq!(event(&mut ws, "final")["result"]["text"], "It is noon. Or");
    quiet(&mut ws, &mut model);
    speaks(&mut ws, &mut model, 5);
    quiet(&mut ws, &mut model);
    t.hears("Are you there?");
    assert_eq!(event(&mut ws, "transcript")["raw"], "Are you there?");
    let last = event(&mut ws, "final");
    assert_eq!(last["utterance"], 5);
    assert_eq!(
        (&last["result"]["text"], &last["result"]["warnings"]),
        (&json!(""), &json!(["respond_failed"]))
    );
    stop(&mut ws);
    done(&mut ws);
}

#[test]
fn a_model_that_stops_reading_ends_the_session() {
    let t = Live::launch(true);
    let (mut ws, _model) = t.open();
    ws.get_mut()
        .set_write_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    // More than the sockets between the host and the model hold.
    while ws.send(Message::binary(vec![0; 64000])).is_ok() {}
    // The host gave up on it: the session is over, with its error or, as
    // it was still being sent to, without.
    let end = Instant::now() + WAIT;
    loop {
        match ws.read() {
            Ok(Message::Text(text)) => {
                let e: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(e["error"]["code"], "internal");
            }
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
            {
                panic!("the session hangs");
            }
            Err(_) => break,
            Ok(_) => {}
        }
        assert!(Instant::now() < end);
    }
}

#[test]
fn an_answer_without_an_end_ends_the_session() {
    let t = Live::launch(true);
    let (mut ws, mut model) = t.open();
    says(&mut model, json!({"type":"reply.started"}));
    for _ in 0..70 {
        let delta = "word ".repeat(200);
        let text = json!({"type":"reply.text","delta":delta}).to_string();
        if model.send(Message::text(text)).is_err() {
            break;
        }
    }
    assert_eq!(event_after(&mut ws, "delta")["error"]["code"], "internal");
    close(&mut ws, 1011);
}

/// The first event that is not a `skip`.
fn event_after(ws: &mut Socket, skip: &str) -> Value {
    loop {
        if let Message::Text(text) = ws.read().unwrap() {
            let event: Value = serde_json::from_str(&text).unwrap();
            if event["type"] != skip {
                return event;
            }
        }
    }
}

#[test]
fn a_reset_can_be_stopped_and_loses_nothing_said_meanwhile() {
    let t = Live::launch(true);
    let (mut ws, _model) = t.open();
    // Half a chunk of the last conversation.
    ws.send(Message::binary(signal(5)[4 * 1024..][..512].to_vec()))
        .unwrap();
    ws.send(Message::text(r#"{"type":"reset"}"#)).unwrap();
    let mut model = t.model();
    let said = speech(&mut ws);
    // Not before the new conversation is there.
    sleep(Duration::from_millis(200));
    says(
        &mut model,
        json!({"type":"session.ready","output_sample_rate":48000}),
    );
    assert_eq!(event(&mut ws, "reset"), json!({"type":"reset"}));
    assert_eq!(microphone(&mut model, said.len()), said);
    assert_eq!(event(&mut ws, "speech_start")["utterance"], 1);
    event(&mut ws, "speech_end");
    // The server is still busy, again and again, and then says nothing:
    // `stop` ends that.
    ws.send(Message::text(r#"{"type":"reset"}"#)).unwrap();
    for _ in 0..3 {
        says(
            &mut t.model(),
            json!({"type":"error","message":"another session is running"}),
        );
    }
    let _busy = t.model();
    let asked = Instant::now();
    stop(&mut ws);
    done(&mut ws);
    assert!(asked.elapsed() < Duration::from_secs(5));
}

/// Speech the host has heard to its end, so that an answer answers it.
fn asks(ws: &mut Socket) {
    speech(ws);
    event(ws, "speech_start");
    event(ws, "speech_end");
}

const READY: &str = r#"{"type":"ready","request_id":"case",
    "voice":{"encoding":"pcm_s16le","sample_rate":24000,"channels":1}}"#;

fn connect(t: &Live) -> Socket {
    let mut ws = t.agent.host.connect("", &[]);
    ws.send(Message::text(talk().to_string())).unwrap();
    ws
}

fn ready_as_any(ws: &mut Socket) {
    let ready: Value = serde_json::from_str(READY).unwrap();
    assert_eq!(event(ws, "ready"), ready);
}

/// The events until one of `kind`, and that one; `voice` for its pieces.
fn seen(ws: &mut Socket, kind: &str) -> Vec<Value> {
    let mut seen: Vec<Value> = Vec::new();
    while seen.last().is_none_or(|e| e["type"] != kind) {
        seen.push(match ws.read().unwrap() {
            Message::Text(text) => serde_json::from_str(&text).unwrap(),
            Message::Binary(pcm) => json!({"type":"voice","bytes":pcm.len()}),
            other => panic!("{other:?} after {}", json!(seen)),
        });
    }
    seen
}

fn kinds(seen: &[Value]) -> Vec<&str> {
    seen.iter().map(|e| e["type"].as_str().unwrap()).collect()
}

fn of<'a>(seen: &'a [Value], kind: &str) -> &'a Value {
    let found = seen.iter().find(|e| e["type"] == kind);
    found.unwrap_or_else(|| panic!("no {kind} in {}", json!(seen)))
}

mod minicpm {
    use super::*;

    /// What MiniCPM-o 5.5 says in a second of its own: words, their voice.
    fn unit(model: &mut Socket, text: &str, ms: usize) {
        // 0.5 as 32-bit floats, base64: "AAAAPw==", three of them without
        // a rest.
        let audio = "AAAAPwAAAD8AAAA/".repeat(8 * ms);
        for message in [
            json!({"type":"response.output.delta","kind":"text","text":text}),
            json!({"type":"response.done","reason":"turn_end"}),
            json!({"type":"response.output.delta","kind":"audio","audio":audio}),
        ] {
            says(model, message);
        }
    }

    fn listens(model: &mut Socket) {
        says(
            model,
            json!({"type":"response.output.delta","kind":"listen"}),
        );
    }

    fn open() -> (Live, Socket, Socket) {
        let t = Live::serving(true, |addr| format!("ws://{addr}/backend"));
        let mut ws = connect(&t);
        let mut model = t.socket();
        assert_eq!(
            told(&mut model),
            json!({"type":"session.init","payload":{"mode":"full_duplex"}})
        );
        says(&mut model, json!({"type":"session.created"}));
        ready_as_any(&mut ws);
        (t, ws, model)
    }

    #[test]
    fn it_hears_a_second_at_a_time_and_its_answer_is_told_as_any() {
        let (t, mut ws, mut model) = open();
        asks(&mut ws); // 0.9 s
        ws.send(Message::binary(vec![0; 6400])).unwrap();
        let heard = told(&mut model);
        assert_eq!(heard["type"], "input.append");
        // 16,000 samples of four bytes.
        let audio = heard["input"]["audio_base64"].as_str().unwrap();
        assert_eq!(audio.len(), 64_000_usize.div_ceil(3) * 4);

        listens(&mut model);
        unit(&mut model, " It is Paris.", 1000);
        t.hears("What is the capital of France?");
        unit(&mut model, " A city.", 500);
        listens(&mut model);
        let seen = seen(&mut ws, "final");
        assert_eq!(of(&seen, "transcript")["utterance"], 1);
        assert_eq!(of(&seen, "say")["text"], "It is Paris.");
        assert_eq!(of(&seen, "voice")["bytes"], 48_000);
        let result = &seen.last().unwrap()["result"];
        assert_eq!(result["text"], "It is Paris. A city.");
        stop(&mut ws);
        done(&mut ws);
    }

    // It does not say why it falls silent.
    #[test]
    fn it_stopped_for_the_user_only_in_the_middle_of_a_sentence() {
        for (last, interrupted) in [(" and then", true), (" The end.", false)] {
            let (t, mut ws, mut model) = open();
            asks(&mut ws);
            unit(&mut model, " Once upon a time", 1000);
            t.hears("Tell me a story.");
            unit(&mut model, last, 1000);
            // Both were sent, so what comes over the voice is over it.
            let before = seen(&mut ws, "transcript");
            let mut voices = kinds(&before).iter().filter(|k| **k == "voice").count();
            while voices < 2 {
                let next = seen(&mut ws, "voice");
                voices += kinds(&next).iter().filter(|k| **k == "voice").count();
            }
            speech(&mut ws);
            // The microphone was read: 1.8 s of it.
            told(&mut model);
            sleep(Duration::from_millis(300));
            listens(&mut model);
            if interrupted {
                let seen = seen(&mut ws, "interrupted");
                assert_eq!(
                    kinds(&seen[seen.len() - 2..]),
                    ["voice_stop", "interrupted"]
                );
                assert_eq!(seen.last().unwrap()["utterance"], 2);
            } else {
                let seen = seen(&mut ws, "final");
                assert!(!kinds(&seen).contains(&"voice_stop"));
            }
        }
    }
}

mod llada {
    use super::*;

    /// Answers the next request to LLaDA3.0-Live's server.
    fn answers(t: &Live, path: &str, answer: Value) -> Vec<u8> {
        let (stream, body) = request(&t.server, path, 1 << 16);
        reply(stream, 200, &answer.to_string());
        body
    }

    fn step(t: &Live, state: &str, text: &str, ms: usize, end: bool) {
        // 24 kHz 16-bit silence, base64.
        let pcm = "AAAA".repeat(16 * ms);
        let answer = json!({"state":state,"text":text,"end":end,"pcm":pcm});
        assert_eq!(answers(t, "/step", answer).len(), 12_800);
    }

    #[test]
    fn it_is_asked_every_400_ms_and_stops_when_it_listens() {
        let t = Live::serving(true, |addr| format!("http://{addr}"));
        let mut ws = connect(&t);
        let start = answers(&t, "/start", json!({"session":"s"}));
        let start: Value = serde_json::from_slice(&start).unwrap();
        assert_eq!(start, json!({"language":"en","expressive":false}));
        ready_as_any(&mut ws);

        asks(&mut ws); // two ticks of it, and a bit
        step(&t, "listen", "", 0, false);
        step(&t, "response", "It is Paris.", 400, true);
        let quiet = |ws: &mut Socket| ws.send(Message::binary(vec![0; 12_800])).unwrap();
        // Its words are complete; the rest of the voice still comes.
        quiet(&mut ws);
        step(&t, "silence", "", 400, false);
        quiet(&mut ws);
        step(&t, "silence", "", 0, false);
        t.hears("What is the capital of France?");
        let first = seen(&mut ws, "final");
        assert_eq!(first.last().unwrap()["result"]["text"], "It is Paris.");
        let voice = kinds(&first).iter().filter(|k| **k == "voice").count();
        assert_eq!(voice, 2);

        // It listens while its voice still plays: the user talks over it.
        quiet(&mut ws);
        step(&t, "listen", "", 0, false);
        let seen = seen(&mut ws, "interrupted");
        assert_eq!(kinds(&seen), ["voice_stop", "interrupted"]);
        assert_eq!(seen[1]["utterance"], 2);
        stop(&mut ws);
        // `speech_end` of the turn it opened, then the end.
        event(&mut ws, "speech_end");
        done(&mut ws);
    }

    // The microphone goes to this address and nowhere it points to.
    #[test]
    fn its_server_cannot_send_the_microphone_elsewhere() {
        let elsewhere = TcpListener::bind("127.0.0.1:0").unwrap();
        elsewhere.set_nonblocking(true).unwrap();
        let t = Live::serving(true, |addr| format!("http://{addr}"));
        let mut ws = connect(&t);
        answers(&t, "/start", json!({"session":"s"}));
        ready_as_any(&mut ws);
        ws.send(Message::binary(vec![0; 12_800])).unwrap();
        let (mut stream, _) = request(&t.server, "/step", 1 << 16);
        write!(
            stream,
            "HTTP/1.1 307 Stub\r\nLocation: http://{}/step\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            elsewhere.local_addr().unwrap()
        )
        .unwrap();
        assert_eq!(event(&mut ws, "error")["error"]["code"], "internal");
        assert!(elsewhere.accept().is_err());
    }
}
