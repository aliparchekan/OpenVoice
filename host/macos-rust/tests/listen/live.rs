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
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        server.set_nonblocking(true).unwrap();
        let url = format!("ws://{}/ws/amphionlive", server.local_addr().unwrap());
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
        let mut model = accept(stream).unwrap();
        assert_eq!(
            told(&mut model),
            json!({"type":"session.start","mode":"qa","prompt_language":"en",
                   "playback_feedback":true})
        );
        model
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
    for url in ["ws://example.com/ws", "https://127.0.0.1/", "nonsense"] {
        let out = run(url);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("Invalid OPENVOICE_LIVE_URL"));
    }
}
