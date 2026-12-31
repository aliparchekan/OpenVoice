// Talking with the Agent: `talk: true` on a listen session in respond mode
// (Labs). The answers are spoken, and the user can talk over them.
use super::{
    respond::{Agent, is_for_us, leans, streamed},
    silero::signal,
    *,
};

struct Talk {
    agent: Agent,
    tts: TcpListener,
}

impl Talk {
    fn launch(mcp: bool, labs: bool) -> Self {
        Self::launch_with(mcp, labs, None)
    }

    /// `labeller`: a test labeller that tells voices apart.
    fn launch_with(mcp: bool, labs: bool, labeller: Option<&'static str>) -> Self {
        let tts = TcpListener::bind("127.0.0.1:0").unwrap();
        tts.set_nonblocking(true).unwrap();
        let url = format!("http://{}", tts.local_addr().unwrap());
        let agent = Agent::launch_configured(mcp, labeller, |cmd| {
            cmd.env("OPENVOICE_TTS_URL", url);
            if labs {
                cmd.env("OPENVOICE_LABS", "1");
            }
        });
        agent.talks.set(true);
        Self { agent, tts }
    }

    fn open(&self) -> Socket {
        let mut ws = self.agent.host.connect("", &[]);
        ws.send(Message::text(talk().to_string())).unwrap();
        assert_eq!(
            event(&mut ws, "ready"),
            json!({"type":"ready","request_id":"case",
                   "voice":{"encoding":"pcm_s16le","sample_rate":24000,"channels":1}})
        );
        ws
    }

    /// The recognizer is asked what was said, and answers `text`.
    fn hears(&self, text: &str) {
        let (asr, _) = request(&self.agent.host.stub, "/v1/audio/transcriptions", 1 << 22);
        reply(
            asr,
            200,
            &json!({"text": text, "language": "en"}).to_string(),
        );
    }

    /// The text model is asked whether `heard` was said to the assistant,
    /// and answers `word`: the question it got.
    fn is_for_us(&self, heard: &str, word: &str) -> String {
        let question = is_for_us(&self.agent.llm, word);
        assert!(question.contains(&format!("\"{heard}\"")), "{question}");
        question
    }

    /// The text model is asked, and writes `pieces`: the messages it got.
    fn writes(&self, pieces: &[&str]) -> Value {
        let (chat, payload) = self.agent.chat();
        reply(chat, 200, &streamed(pieces, None, "stop"));
        payload["messages"].clone()
    }

    /// The voice is asked for `text`, and makes `ms` of it.
    fn speaks(&self, text: &str, ms: usize) {
        let (mut stream, body) = request(&self.tts, "/v1/audio/speech", 1 << 16);
        let asked: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            asked,
            json!({"model":"Qwen/Qwen3-TTS-12Hz-1.7B-CustomVoice","input":text,
                   "response_format":"pcm","stream":true})
        );
        voiced(&mut stream, ms);
    }

    /// The same, in network pieces of 4096 bytes.
    fn speaks_in_pieces(&self, ms: usize) {
        let (mut stream, _) = request(&self.tts, "/v1/audio/speech", 1 << 16);
        let head = "HTTP/1.1 200 Stub\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
        stream.write_all(head.as_bytes()).unwrap();
        for piece in 4096i16.to_le_bytes().repeat(24 * ms).chunks(4096) {
            write!(stream, "{:x}\r\n", piece.len()).unwrap();
            stream.write_all(piece).unwrap();
            stream.write_all(b"\r\n").unwrap();
        }
        stream.write_all(b"0\r\n\r\n").unwrap();
    }
}

/// `ms` of voice.
fn voiced(stream: &mut TcpStream, ms: usize) {
    let pcm = 4096i16.to_le_bytes().repeat(24 * ms);
    write!(
        stream,
        "HTTP/1.1 200 Stub\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        pcm.len()
    )
    .unwrap();
    stream.write_all(&pcm).unwrap();
}

fn talk() -> Value {
    json!({"type":"start","audio":{"encoding":"pcm_s16le","sample_rate":16000,"channels":1},
           "talk":true,"options":{"mode":"respond","request_id":"case"}})
}

/// A quarter of a second of something Silero takes for speech, then quiet.
fn speech(ws: &mut Socket) {
    for part in [signal(16), vec![0; 20 * 1024]].concat().chunks(3200) {
        ws.send(Message::binary(part.to_vec())).unwrap();
    }
}

/// What the host sends until `enough` of it has come: the events in order,
/// each piece of voice as `{"type":"voice","bytes":...}`.
fn sent(ws: &mut Socket, enough: impl Fn(&[Value]) -> bool) -> Vec<Value> {
    let mut seen = Vec::new();
    while !enough(&seen) {
        seen.push(match ws.read() {
            Ok(Message::Text(data)) => serde_json::from_str(&data).unwrap(),
            Ok(Message::Binary(pcm)) => json!({"type":"voice","bytes":pcm.len()}),
            other => panic!("{other:?} after {}", json!(seen)),
        });
    }
    seen
}

fn kinds(seen: &[Value]) -> Vec<&str> {
    seen.iter().map(|e| e["type"].as_str().unwrap()).collect()
}

/// Milliseconds of voice among them.
fn voice(seen: &[Value]) -> u64 {
    seen.iter().filter_map(|e| e["bytes"].as_u64()).sum::<u64>() / 48
}

fn has(seen: &[Value], kind: &str) -> bool {
    kinds(seen).contains(&kind)
}

#[test]
fn talking_is_a_labs_feature_of_respond_mode_with_its_own_turn_rules() {
    let off = Talk::launch(false, false);
    assert_eq!(capabilities(&off.agent.host)["listen"]["talk"], false);
    let mut ws = off.agent.host.connect("", &[]);
    ws.send(Message::text(talk().to_string())).unwrap();
    failure(&mut ws, "speak_off", false);

    let on = Talk::launch(false, true);
    assert_eq!(capabilities(&on.agent.host)["listen"]["talk"], true);
    let invalid = |change: fn(&mut Value)| {
        let mut ws = on.agent.host.connect("", &[]);
        let mut start = talk();
        change(&mut start);
        ws.send(Message::text(start.to_string())).unwrap();
        failure(&mut ws, "bad_request", false);
    };
    invalid(|start| start["talk"] = json!("yes"));
    invalid(|start| start["options"]["mode"] = json!("transcribe"));
    invalid(|start| start["vad"] = json!({"model":"silero"}));
    invalid(|start| start["speakers"] = json!(true));
    invalid(|start| start["options"]["computer"] = json!({"enabled":true}));
    // Without `talk`, the session is the one it was.
    let mut ws = on.agent.host.connect("", &[]);
    let mut plain = talk();
    plain["talk"] = json!(false);
    ws.send(Message::text(plain.to_string())).unwrap();
    assert_eq!(
        event(&mut ws, "ready"),
        json!({"type":"ready","request_id":"case"})
    );
    stop(&mut ws);
    done(&mut ws);
}

#[test]
fn an_answer_is_spoken_clause_by_clause_and_remembered_as_heard() {
    let t = Talk::launch(false, true);
    let mut ws = t.open();
    speech(&mut ws);
    assert_eq!(
        event(&mut ws, "speech_start"),
        json!({"type":"speech_start","utterance":1,"start_ms":0})
    );
    assert_eq!(event(&mut ws, "speech_end")["utterance"], 1);
    t.hears("What is the capital of France?");
    let asked = t.writes(&[
        "The capital of France ",
        "is Paris. ",
        "It is a lovely city.",
    ]);
    assert!(
        asked[0]["content"]
            .as_str()
            .unwrap()
            .contains("Your answer is spoken aloud")
    );
    // A refusal comes with something the user can do.
    assert!(
        asked[0]["content"]
            .as_str()
            .unwrap()
            .contains("practical way the user can do it themselves")
    );
    assert_eq!(asked[1]["content"], "What is the capital of France?");
    // The first sentence goes to the voice while the rest is written.
    t.speaks("The capital of France is Paris.", 500);
    t.speaks("It is a lovely city.", 500);
    let seen = sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 1000);
    assert_eq!(
        seen[0],
        json!({"type":"transcript","utterance":1,"raw":"What is the capital of France?","language":"en"})
    );
    let said: Vec<&Value> = seen.iter().filter(|e| e["type"] == "say").collect();
    assert_eq!(
        said,
        [
            &json!({"type":"say","utterance":1,"text":"The capital of France is Paris."}),
            &json!({"type":"say","utterance":1,"text":"It is a lovely city."})
        ]
    );
    // Each sentence is named as its voice starts.
    let order = kinds(&seen);
    let at = |kind: &str| order.iter().position(|k| *k == kind).unwrap();
    assert!(at("transcript") < at("delta") && at("delta") < at("say") && at("say") < at("voice"));
    let last = seen.iter().find(|e| e["type"] == "final").unwrap();
    assert_eq!(
        last["result"]["text"],
        "The capital of France is Paris. It is a lovely city."
    );
    assert_eq!(last["utterance"], 1);

    // Played to the end, so the next thing said is a new turn, and the
    // model is shown the first one.
    ws.send(Message::text(r#"{"type":"played","ms":1000}"#))
        .unwrap();
    speech(&mut ws);
    assert_eq!(event(&mut ws, "speech_start")["utterance"], 2);
    assert_eq!(event(&mut ws, "speech_end")["utterance"], 2);
    t.hears("And of Spain?");
    t.is_for_us("And of Spain?", "reply");
    let asked = t.writes(&["Madrid."]);
    assert_eq!(
        asked.as_array().unwrap()[1..],
        [
            json!({"role":"user","content":"What is the capital of France?"}),
            json!({"role":"assistant","content":"The capital of France is Paris. It is a lovely city."}),
            json!({"role":"user","content":"And of Spain?"})
        ]
    );
    t.speaks("Madrid.", 200);
    let seen = sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 200);
    assert_eq!(seen[0]["raw"], "And of Spain?");
    stop(&mut ws);
    done(&mut ws);
}

#[test]
fn a_yeah_over_the_voice_lets_it_go_on_and_other_words_stop_it() {
    let t = Talk::launch(false, true);
    let mut ws = t.open();
    speech(&mut ws);
    t.hears("What is the capital of France?");
    t.writes(&["The capital of France is Paris."]);
    t.speaks("The capital of France is Paris.", 3000);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 3000);
    // Half of it has been played when the user makes a sound.
    ws.send(Message::text(r#"{"type":"played","ms":1500}"#))
        .unwrap();
    speech(&mut ws);
    assert_eq!(event(&mut ws, "voice_pause"), json!({"type":"voice_pause"}));
    t.hears("Yeah.");
    assert_eq!(
        event(&mut ws, "voice_resume"),
        json!({"type":"voice_resume","heard":"Yeah."})
    );
    // Words stop it. The model is shown only what the user heard of it.
    speech(&mut ws);
    event(&mut ws, "voice_pause");
    t.hears("No, tell me about Spain.");
    t.is_for_us("No, tell me about Spain.", "reply");
    assert_eq!(event(&mut ws, "voice_stop"), json!({"type":"voice_stop"}));
    assert_eq!(
        event(&mut ws, "interrupted"),
        json!({"type":"interrupted","utterance":2,"joined":false})
    );
    assert_eq!(event(&mut ws, "speech_end")["utterance"], 2);
    t.hears("No, tell me about Spain.");
    let asked = t.writes(&["Its capital is Madrid."]);
    assert_eq!(
        asked.as_array().unwrap()[1..],
        [
            json!({"role":"user","content":"What is the capital of France?"}),
            json!({"role":"assistant","content":"The capital of"}),
            json!({"role":"user","content":"No, tell me about Spain."})
        ]
    );
    t.speaks("Its capital is Madrid.", 300);
    let seen = sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 300);
    assert_eq!(seen[0]["utterance"], 2);
    stop(&mut ws);
    done(&mut ws);
}

// #390: the pieces' lengths, added up as milliseconds, came to a little
// over 3000, and the third word was lost.
#[test]
fn what_was_heard_does_not_depend_on_the_network_pieces_of_the_voice() {
    let t = Talk::launch(false, true);
    let mut ws = t.open();
    speech(&mut ws);
    t.hears("What is the capital of France?");
    t.writes(&["The capital of France is Paris."]);
    t.speaks_in_pieces(3000);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 3000);
    ws.send(Message::text(r#"{"type":"played","ms":1500}"#))
        .unwrap();
    speech(&mut ws);
    event(&mut ws, "voice_pause");
    t.hears("No, tell me about Spain.");
    t.is_for_us("No, tell me about Spain.", "reply");
    event(&mut ws, "voice_stop");
    event(&mut ws, "interrupted");
    t.hears("No, tell me about Spain.");
    let asked = t.writes(&["Its capital is Madrid."]);
    assert_eq!(
        asked[2],
        json!({"role":"assistant","content":"The capital of"})
    );
}

// While the voice is turned down no more of it is sent, so what the client
// has can end before the words are read. Without a stop it stayed turned
// down, and the next answer was hardly heard.
#[test]
fn an_interruption_ends_the_pause_when_all_of_the_voice_was_played() {
    let t = Talk::launch(false, true);
    let mut ws = t.open();
    speech(&mut ws);
    t.hears("What is the capital of France?");
    t.writes(&["Paris."]);
    t.speaks("Paris.", 300);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 300);
    speech(&mut ws);
    event(&mut ws, "voice_pause");
    ws.send(Message::text(r#"{"type":"played","ms":300}"#))
        .unwrap();
    t.hears("No, tell me about Spain.");
    t.is_for_us("No, tell me about Spain.", "reply");
    assert_eq!(event(&mut ws, "voice_stop"), json!({"type":"voice_stop"}));
    event(&mut ws, "interrupted");
}

fn hush(chunks: usize) -> Vec<u8> {
    vec![0; chunks * 1024]
}

fn mic(ws: &mut Socket, parts: &[Vec<u8>]) {
    for part in parts.concat().chunks(3200) {
        ws.send(Message::binary(part.to_vec())).unwrap();
    }
}

/// Something like speech without a pause: a voice whose pitch and vowel
/// move. The detector stops hearing `signal` as speech after 0.5 s.
fn babble(chunks: usize) -> Vec<u8> {
    use std::f64::consts::TAU;
    let mut phase = 0.0;
    let mut pcm = Vec::new();
    for i in 0..chunks * 512 {
        let s = i as f64 / 16000.0;
        let open = (s * 4.0 * TAU).sin() * 0.5 + 0.5;
        let pitch = 130.0 + 50.0 * (s * 9.0).sin();
        phase += pitch / 16000.0;
        let harmonic = |h: f64| {
            let off = h * pitch - 500.0 - 400.0 * open;
            (phase * h * TAU).sin() * (-off * off / 180_000.0).exp()
        };
        let voice: f64 = (1..20).map(|h| harmonic(f64::from(h))).sum();
        let sample = voice * 5000.0 * (0.25 + 0.75 * open);
        pcm.extend((sample as i16).to_le_bytes());
    }
    pcm
}

// Three seconds of talk to someone else, without a pause, and then the
// request: the voice goes on meanwhile, and all of it is heard.
#[test]
fn a_request_late_in_long_speech_is_heard() {
    let t = Talk::launch(false, true);
    let mut ws = t.open();
    speech(&mut ws);
    t.hears("What is the capital of France?");
    t.writes(&["The capital of France is Paris."]);
    t.speaks("The capital of France is Paris.", 6000);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 6000);
    ws.send(Message::text(r#"{"type":"played","ms":1500}"#))
        .unwrap();
    let long = "So my sister is coming over on Friday";
    let all = "So my sister is coming over on Friday, can you find a recipe for six?";
    let speech = babble(150);
    mic(&mut ws, &[speech[..100 * 1024].to_vec()]);
    event(&mut ws, "voice_pause");
    let ignored = || {
        t.hears(long);
        t.is_for_us(long, "ignore");
        t.is_for_us(long, "ignore");
    };
    ignored();
    sleep(Duration::from_millis(100));
    mic(&mut ws, &[speech[100 * 1024..110 * 1024].to_vec()]);
    ignored();
    assert_eq!(event(&mut ws, "voice_resume")["heard"], long);
    mic(&mut ws, &[speech[110 * 1024..].to_vec()]);
    quiet(&mut ws);
    t.hears(all);
    t.is_for_us(all, "reply");
    event(&mut ws, "voice_stop");
    event(&mut ws, "interrupted");
    event(&mut ws, "speech_end");
    t.hears(all);
    let asked = t.writes(&["A stew."]);
    assert_eq!(asked.as_array().unwrap().last().unwrap()["content"], all);
    stop(&mut ws);
    sent(&mut ws, |seen| has(seen, "done"));
}

// Taken for speech to someone else, and then it goes on: both parts are
// heard and judged as one. Not after a longer silence.
#[test]
fn what_was_ignored_is_heard_again_with_what_follows_it() {
    let t = Talk::launch(false, true);
    let mut ws = t.open();
    speech(&mut ws);
    event(&mut ws, "speech_start");
    let first = event(&mut ws, "speech_end");
    t.hears("I ordered something last week.");
    t.agent.talks.take();
    t.is_for_us("I ordered something last week.", "ignore");
    event(&mut ws, "speech_dropped");
    speech(&mut ws);
    let start = event(&mut ws, "speech_start");
    assert_eq!(start["start_ms"], first["start_ms"]);
    event(&mut ws, "speech_end");
    t.hears("I ordered something last week. Where is it?");
    t.is_for_us("I ordered something last week. Where is it?", "reply");
    t.writes(&["I can't look that up."]);
    t.speaks("I can't look that up.", 3000);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 3000);
    ws.send(Message::text(r#"{"type":"played","ms":1500}"#))
        .unwrap();
    // The same over the voice.
    speech(&mut ws);
    event(&mut ws, "voice_pause");
    t.hears("Can you grab the door?");
    t.is_for_us("Can you grab the door?", "ignore");
    t.is_for_us("Can you grab the door?", "ignore");
    event(&mut ws, "voice_resume");
    speech(&mut ws);
    event(&mut ws, "voice_pause");
    let both = "Can you grab the door? My hands are full.";
    // The new part by itself first, since it may be "stop".
    t.hears("My hands are full.");
    t.hears(both);
    for asked in [both, "My hands are full."] {
        t.is_for_us(asked, "ignore");
        t.is_for_us(asked, "ignore");
    }
    assert_eq!(event(&mut ws, "voice_resume")["heard"], both);
    ws.send(Message::text(r#"{"type":"played","ms":3000}"#))
        .unwrap();
    // After 2 s of silence it is something new.
    mic(&mut ws, &[hush(70)]);
    speech(&mut ws);
    let new = event(&mut ws, "speech_start");
    assert!(new["start_ms"].as_u64() > start["start_ms"].as_u64().map(|ms| ms + 3000));
    stop(&mut ws);
    sent(&mut ws, |seen| has(seen, "done"));
}

// A word to someone in the room, and then a request: only that is answered.
#[test]
fn a_request_is_answered_without_the_remark_before_it() {
    let t = Talk::launch(false, true);
    let mut ws = t.open();
    let (remark, request) = ("Dinner is ready, Tom.", "Who wrote Hamlet?");
    let both = format!("The dinner is ready now, Tom. {request}");
    speech(&mut ws);
    event(&mut ws, "speech_start");
    event(&mut ws, "speech_end");
    t.hears(remark);
    t.agent.talks.take();
    t.is_for_us(remark, "ignore");
    event(&mut ws, "speech_dropped");
    speech(&mut ws);
    event(&mut ws, "speech_start");
    event(&mut ws, "speech_end");
    t.hears(&both);
    t.is_for_us(&both, "ignore");
    // The new part, however the first one was written this time.
    t.hears(request);
    t.is_for_us(request, "reply");
    // Answered by itself.
    t.hears(request);
    assert_eq!(t.writes(&["Shakespeare."])[1]["content"], request);
    t.speaks("Shakespeare.", 3000);
    let seen = sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 3000);
    assert!(!has(&seen, "speech_dropped"));
    ws.send(Message::text(r#"{"type":"played","ms":1500}"#))
        .unwrap();
    // The same over the voice.
    for (heard, answers) in [
        (remark, ["ignore", "ignore"]),
        (&both, ["ignore", "ignore"]),
    ] {
        speech(&mut ws);
        event(&mut ws, "voice_pause");
        if heard != remark {
            t.hears(request);
        }
        t.hears(heard);
        for word in answers {
            t.is_for_us(heard, word);
        }
        if heard == remark {
            event(&mut ws, "voice_resume");
        }
    }
    t.is_for_us(request, "reply");
    event(&mut ws, "voice_stop");
    event(&mut ws, "interrupted");
    event(&mut ws, "speech_end");
    t.hears(request);
    assert_eq!(
        t.writes(&["As I said."])
            .as_array()
            .unwrap()
            .last()
            .unwrap()["content"],
        request
    );
    stop(&mut ws);
    sent(&mut ws, |seen| has(seen, "done"));
}

// Chinese has no spaces to tell the parts by.
#[test]
fn a_chinese_request_with_a_pause_is_heard_whole_or_in_part() {
    let t = Talk::launch(false, true);
    let mut ws = t.open();
    speech(&mut ws);
    t.hears("晚饭好了。");
    t.agent.talks.take();
    t.is_for_us("晚饭好了。", "ignore");
    sent(&mut ws, |seen| has(seen, "speech_dropped"));
    speech(&mut ws);
    t.hears("晚饭好了。法国的首都是哪里？");
    t.is_for_us("晚饭好了。法国的首都是哪里？", "ignore");
    t.hears("法国的首都是哪里？");
    t.is_for_us("法国的首都是哪里？", "reply");
    t.hears("法国的首都是哪里？");
    let asked = t.writes(&["巴黎。"]);
    assert_eq!(asked[1]["content"], "法国的首都是哪里？");
    stop(&mut ws);
    sent(&mut ws, |seen| has(seen, "done"));
}

// "Stop" after a remark stops the voice as fast as ever.
#[test]
fn a_stop_right_after_a_remark_needs_no_model() {
    let t = Talk::launch(false, true);
    let mut ws = t.open();
    speech(&mut ws);
    t.hears("What is the capital of France?");
    t.writes(&["The capital of France is Paris."]);
    t.speaks("The capital of France is Paris.", 3000);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 3000);
    ws.send(Message::text(r#"{"type":"played","ms":1500}"#))
        .unwrap();
    speech(&mut ws);
    event(&mut ws, "voice_pause");
    t.hears("Put the kettle on, love.");
    t.is_for_us("Put the kettle on, love.", "ignore");
    t.is_for_us("Put the kettle on, love.", "ignore");
    event(&mut ws, "voice_resume");
    speech(&mut ws);
    event(&mut ws, "voice_pause");
    t.hears("Stop.");
    event(&mut ws, "voice_stop");
    stop(&mut ws);
    sent(&mut ws, |seen| has(seen, "done"));
}

// Until it is let go, what was not for us is the first part of what comes.
#[test]
fn who_goes_on_at_once_is_heard_whole() {
    let t = Talk::launch(false, true);
    let mut ws = t.open();
    speech(&mut ws);
    let first = event(&mut ws, "speech_start");
    event(&mut ws, "speech_end");
    t.hears("I ordered something last week.");
    t.agent.talks.take();
    t.is_for_us("I ordered something last week.", "ignore");
    sleep(Duration::from_millis(100));
    speech(&mut ws);
    // The same turn: nothing was dropped.
    assert_eq!(event(&mut ws, "speech_start"), first);
    event(&mut ws, "speech_end");
    t.hears("I ordered something last week. Where is it?");
    t.is_for_us("I ordered something last week. Where is it?", "reply");
    t.writes(&["I can't look that up."]);
    stop(&mut ws);
    sent(&mut ws, |seen| has(seen, "done"));
}

// A text server that does not know `logprobs` answers by the word alone.
#[test]
fn a_server_that_refuses_logprobs_is_asked_for_the_word() {
    let t = Talk::launch(false, true);
    let mut ws = t.open();
    speech(&mut ws);
    t.hears("And that was the news at six.");
    t.agent.talks.take();
    let (chat, body) = request(&t.agent.llm, "/v1/chat/completions", 1 << 20);
    let asked: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(asked["logprobs"], true);
    reply(chat, 400, r#"{"error":"unknown field logprobs"}"#);
    let (chat, body) = request(&t.agent.llm, "/v1/chat/completions", 1 << 20);
    let asked: Value = serde_json::from_slice(&body).unwrap();
    assert!(asked.get("logprobs").is_none(), "{asked}");
    reply(
        chat,
        200,
        r#"{"choices":[{"message":{"content":"ignore"}}]}"#,
    );
    sent(&mut ws, |seen| has(seen, "speech_dropped"));
    stop(&mut ws);
    done(&mut ws);
}

// "Skip this song" has nothing to do with the talk, and is still an order.
#[test]
fn an_order_is_not_ignored_for_being_off_the_topic() {
    let t = Talk::launch(false, true);
    let top = |reply: f64, ignore: f64| json!([{"token":"reply","logprob":reply},{"token":"ignore","logprob":ignore}]);
    // The first words: a slight no is a yes.
    let mut ws = t.open();
    speech(&mut ws);
    t.hears("Mute the TV.");
    t.agent.talks.take();
    leans(&t.agent.llm, "ignore", top(-3.05, -0.05));
    t.writes(&["I can't mute it."]);
    t.speaks("I can't mute it.", 300);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 300);
    ws.send(Message::text(r#"{"type":"played","ms":300}"#))
        .unwrap();
    // In the talk it seems to be for someone else; by itself it surely is
    // an order.
    speech(&mut ws);
    t.hears("Skip this song.");
    leans(&t.agent.llm, "ignore", top(-16.0, 0.0));
    leans(&t.agent.llm, "reply", top(0.0, -12.0));
    t.writes(&["I can't skip it."]);
    t.speaks("I can't skip it.", 300);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 300);
    ws.send(Message::text(r#"{"type":"played","ms":600}"#))
        .unwrap();
    // Not so sure: it stays ignored.
    speech(&mut ws);
    t.hears("Open this jar for me.");
    leans(&t.agent.llm, "ignore", top(-16.0, 0.0));
    leans(&t.agent.llm, "reply", top(-0.1, -5.0));
    sent(&mut ws, |seen| has(seen, "speech_dropped"));
    stop(&mut ws);
    done(&mut ws);
}

// The TV is on when the talk is opened: its words are no first request.
#[test]
fn the_first_words_may_be_for_someone_else_too() {
    let t = Talk::launch(false, true);
    let mut ws = t.open();
    speech(&mut ws);
    event(&mut ws, "speech_start");
    event(&mut ws, "speech_end");
    t.hears("And that was the news at six.");
    t.agent.talks.take();
    let question = t.is_for_us("And that was the news at six.", "ignore");
    assert!(
        question.contains("Nothing was said to it yet"),
        "{question}"
    );
    assert_eq!(
        event(&mut ws, "speech_dropped"),
        json!({"type":"speech_dropped","utterance":1})
    );
    stop(&mut ws);
    done(&mut ws);
}

// Two sentences with a short pause: the first is not let go by itself, also
// when it sounds like our own voice. "My hands are full" could be for us.
#[test]
fn a_remark_of_two_sentences_is_judged_whole() {
    for (first, asked) in [
        ("Can you grab the door?", true),
        ("The capital is nice.", false),
    ] {
        let t = Talk::launch(false, true);
        let mut ws = t.open();
        speech(&mut ws);
        t.hears("What is the capital of France?");
        t.writes(&["The capital of France is Paris."]);
        t.speaks("The capital of France is Paris.", 3000);
        sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 3000);
        ws.send(Message::text(r#"{"type":"played","ms":1500}"#))
            .unwrap();
        speech(&mut ws);
        event(&mut ws, "voice_pause");
        t.hears(first);
        if asked {
            t.is_for_us(first, "ignore");
            t.is_for_us(first, "ignore");
        }
        sleep(Duration::from_millis(100));
        speech(&mut ws);
        sleep(Duration::from_millis(900));
        quiet(&mut ws); // the microphone goes on
        let both = format!("{first} My hands are full.");
        t.hears(&both);
        t.is_for_us(&both, "ignore");
        t.is_for_us(&both, "ignore");
        assert_eq!(
            event(&mut ws, "voice_resume"),
            json!({"type":"voice_resume","heard":both})
        );
        stop(&mut ws);
        done(&mut ws);
    }
}

// Someone in the room, on the phone or on TV: the voice goes on over them,
// and what is said once it has ended gets no answer and is not remembered.
#[test]
fn what_is_said_to_someone_else_gets_no_answer() {
    let t = Talk::launch(false, true);
    let mut ws = t.open();
    speech(&mut ws);
    t.hears("What is the capital of France?");
    t.writes(&["The capital of France is Paris."]);
    t.speaks("The capital of France is Paris.", 3000);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 3000);
    ws.send(Message::text(r#"{"type":"played","ms":1500}"#))
        .unwrap();
    speech(&mut ws);
    event(&mut ws, "voice_pause");
    t.hears("Put the kettle on, love.");
    // It is shown the conversation as far as the user heard it.
    let question = t.is_for_us("Put the kettle on, love.", "ignore");
    // Asked once more, by itself, before it is ignored.
    let alone = t.is_for_us("Put the kettle on, love.", "ignore");
    assert!(!alone.contains("France"), "{alone}");
    assert!(
        question.contains("User: What is the capital of France?\nAssistant: The capital of\n"),
        "{question}"
    );
    assert_eq!(
        event(&mut ws, "voice_resume"),
        json!({"type":"voice_resume","heard":"Put the kettle on, love."})
    );
    ws.send(Message::text(r#"{"type":"played","ms":3000}"#))
        .unwrap();
    // Long enough after it to be something new.
    mic(&mut ws, &[hush(70)]);
    speech(&mut ws);
    assert_eq!(event(&mut ws, "speech_start")["utterance"], 2);
    event(&mut ws, "speech_end");
    t.hears("Two sugars, please.");
    t.is_for_us("Two sugars, please.", "ignore");
    t.is_for_us("Two sugars, please.", "ignore");
    assert_eq!(
        event(&mut ws, "speech_dropped"),
        json!({"type":"speech_dropped","utterance":2})
    );
    // Anything but a no, here a failure, is taken for a request.
    mic(&mut ws, &[hush(70)]);
    speech(&mut ws);
    assert_eq!(event(&mut ws, "speech_start")["utterance"], 3);
    event(&mut ws, "speech_end");
    t.hears("And of Spain?");
    let (chat, _) = request(&t.agent.llm, "/v1/chat/completions", 1 << 20);
    reply(chat, 500, "{}");
    let asked = t.writes(&["Madrid."]);
    assert_eq!(
        asked.as_array().unwrap()[1..],
        [
            json!({"role":"user","content":"What is the capital of France?"}),
            json!({"role":"assistant","content":"The capital of France is Paris."}),
            json!({"role":"user","content":"And of Spain?"})
        ]
    );
    t.speaks("Madrid.", 200);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 200);
    stop(&mut ws);
    done(&mut ws);
}

/// `chunks` of speech by S1 (`voice` 1) or S2 (-1), as the test labeller
/// takes them, turned down by `quieter`.
fn said_by(voice: i16, quieter: i16, chunks: usize) -> Vec<u8> {
    // From its quiet beginning on, or Silero hears no speech in it.
    let pcm = signal(12).into_iter().cycle().take(chunks * 1024);
    in_voice(&pcm.collect::<Vec<u8>>(), voice, quieter)
}

fn in_voice(pcm: &[u8], voice: i16, quieter: i16) -> Vec<u8> {
    let samples = pcm.as_chunks::<2>().0.iter().enumerate();
    samples
        .flat_map(|(i, b)| {
            match i % 512 {
                0 => voice,
                _ => i16::from_le_bytes(*b) / quieter,
            }
            .to_le_bytes()
        })
        .collect()
}

/// A question by S1, and 6 s of answer, of which nothing was played yet
/// but the first 1.5 s.
fn answered(t: &Talk) -> Socket {
    let mut ws = t.open();
    mic(&mut ws, &[said_by(1, 1, 16), hush(20)]);
    t.hears("What is the capital of France?");
    t.writes(&["The capital of France is Paris."]);
    t.speaks("The capital of France is Paris.", 6000);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 6000);
    ws.send(Message::text(r#"{"type":"played","ms":1500}"#))
        .unwrap();
    // This speech came faster than real time: the labeller has yet to name
    // who it was.
    sleep(Duration::from_millis(600));
    ws
}

// A voice we do not know, much quieter than the person who asked: the TV.
#[test]
fn background_neither_stops_the_voice_nor_gets_an_answer() {
    let t = Talk::launch_with(false, true, Some("fake"));
    let mut ws = answered(&t);
    // Long enough for the labeller, not yet for a look at the words: no
    // model is asked about it.
    mic(&mut ws, &[said_by(-1, 5, 20)]);
    event(&mut ws, "voice_pause");
    assert_eq!(
        event(&mut ws, "voice_resume"),
        json!({"type":"voice_resume","heard":""})
    );
    mic(&mut ws, &[hush(20)]);
    // Its next sentence does not even turn the voice down; the user does.
    mic(&mut ws, &[said_by(-1, 5, 16), hush(20)]);
    mic(&mut ws, &[said_by(1, 1, 16), hush(20)]);
    event(&mut ws, "voice_pause");
    t.hears("Tell me about Spain.");
    t.is_for_us("Tell me about Spain.", "reply");
    event(&mut ws, "voice_stop");
    assert_eq!(event(&mut ws, "interrupted")["utterance"], 2);
    event(&mut ws, "speech_end");
    t.hears("Tell me about Spain.");
    t.writes(&["Its capital is Madrid."]);
    t.speaks("Its capital is Madrid.", 300);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 300);
    stop(&mut ws);
    done(&mut ws);
}

#[test]
fn the_user_is_heard_while_background_goes_on() {
    let t = Talk::launch_with(false, true, Some("fake"));
    let mut ws = answered(&t);
    mic(&mut ws, &[said_by(-1, 5, 20)]);
    event(&mut ws, "voice_pause");
    event(&mut ws, "voice_resume");
    // No quiet in between: the voice detector hears no new speech begin.
    for part in said_by(1, 1, 80).chunks(4 * 1024) {
        mic(&mut ws, &[part.to_vec()]);
        sleep(Duration::from_millis(60));
    }
    event(&mut ws, "voice_pause");
    stop(&mut ws);
    done(&mut ws);
}

// Someone else at the table: as loud as the user, so their words decide,
// and once they have asked something they are one of the people.
#[test]
fn someone_new_nearby_can_join() {
    let t = Talk::launch_with(false, true, Some("fake"));
    let mut ws = answered(&t);
    mic(&mut ws, &[said_by(-1, 1, 16), hush(20)]);
    event(&mut ws, "voice_pause");
    t.hears("And what about Spain?");
    let question = t.is_for_us("And what about Spain?", "reply");
    assert!(
        question.contains("a voice that has not talked"),
        "{question}"
    );
    event(&mut ws, "voice_stop");
    event(&mut ws, "interrupted");
    event(&mut ws, "speech_end");
    t.hears("And what about Spain?");
    t.writes(&["Madrid."]);
    t.speaks("Madrid.", 200);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 200);
    ws.send(Message::text(r#"{"type":"played","ms":1700}"#))
        .unwrap();
    // Now also from further away.
    mic(&mut ws, &[said_by(-1, 5, 16), hush(20)]);
    assert_eq!(event(&mut ws, "speech_start")["utterance"], 3);
    event(&mut ws, "speech_end");
    t.hears("And Portugal?");
    t.is_for_us("And Portugal?", "reply");
    t.writes(&["Lisbon."]);
    t.speaks("Lisbon.", 200);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 200);
    stop(&mut ws);
    done(&mut ws);
}

/// S2 asks, quietly. Then S1, 10 dB louder, asks and takes over: S2 was the
/// TV, or S2 is the user and S1 the TV. Nothing says which.
fn taken_over(t: &Talk) -> Socket {
    let mut ws = t.open();
    mic(&mut ws, &[said_by(-1, 5, 16), hush(20)]);
    t.hears("What is the capital of France?");
    t.writes(&["The capital of France is Paris."]);
    t.speaks("The capital of France is Paris.", 6000);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 6000);
    ws.send(Message::text(r#"{"type":"played","ms":1500}"#))
        .unwrap();
    // The labeller names it 0.35 s after it began to speak.
    sleep(Duration::from_millis(600));
    mic(&mut ws, &[said_by(1, 1, 16), hush(20)]);
    event(&mut ws, "voice_pause");
    t.hears("Tell me about Spain.");
    t.is_for_us("Tell me about Spain.", "reply");
    event(&mut ws, "voice_stop");
    event(&mut ws, "interrupted");
    event(&mut ws, "speech_end");
    t.hears("Tell me about Spain.");
    t.writes(&["Its capital is Madrid."]);
    t.speaks("Its capital is Madrid.", 6000);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 6000);
    ws.send(Message::text(r#"{"type":"played","ms":3000}"#))
        .unwrap();
    sleep(Duration::from_millis(600));
    ws
}

#[test]
fn who_was_there_before_a_louder_voice_is_judged_as_someone_new() {
    let t = Talk::launch_with(false, true, Some("fake"));
    let mut ws = taken_over(&t);
    mic(&mut ws, &[said_by(-1, 5, 16), hush(20)]);
    event(&mut ws, "voice_pause");
    t.hears("And now the weather for the weekend.");
    let question = t.is_for_us("And now the weather for the weekend.", "ignore");
    assert!(
        question.contains("a voice that has not talked"),
        "{question}"
    );
    event(&mut ws, "voice_resume");
    stop(&mut ws);
    done(&mut ws);
}

// The user further away, and a TV near the Mac that got an answer.
#[test]
fn a_louder_voice_does_not_lock_the_user_out() {
    let t = Talk::launch_with(false, true, Some("fake"));
    let mut ws = taken_over(&t);
    mic(&mut ws, &[said_by(-1, 5, 16), hush(20)]);
    event(&mut ws, "voice_pause");
    t.hears("Stop.");
    event(&mut ws, "voice_stop");
    stop(&mut ws);
    sent(&mut ws, |seen| has(seen, "done"));
}

// Over before anyone could find them in the background.
#[test]
fn a_short_stop_from_further_away_is_heard_after_background() {
    let t = Talk::launch_with(false, true, Some("fake"));
    let mut ws = answered(&t);
    mic(&mut ws, &[said_by(-1, 5, 20)]);
    event(&mut ws, "voice_pause");
    event(&mut ws, "voice_resume");
    mic(&mut ws, &[hush(20)]);
    mic(&mut ws, &[said_by(1, 5, 16), hush(20)]);
    event(&mut ws, "voice_pause");
    mic(&mut ws, &[hush(5)]);
    t.hears("Stop.");
    event(&mut ws, "voice_stop");
    stop(&mut ws);
    sent(&mut ws, |seen| has(seen, "done"));
}

#[test]
fn background_is_no_answer_to_a_question() {
    let t = Talk::launch_with(true, true, Some("fake"));
    let mut ws = t.open();
    asked_to_ring(&t, &mut ws, true);
    sleep(Duration::from_millis(600));
    mic(&mut ws, &[said_by(-1, 5, 16), hush(20)]);
    t.hears("And now the weather for the weekend.");
    sleep(Duration::from_millis(1200));
    mic(&mut ws, &[said_by(1, 1, 16), hush(20)]);
    t.hears("Yes.");
    let seen = sent(&mut ws, |seen| has(seen, "transcript"));
    assert_eq!(seen.last().unwrap()["answer"], "yes", "{}", json!(seen));
    stop(&mut ws);
    sent(&mut ws, |seen| has(seen, "done"));
}

// The TV begins just after the user has spoken: they get their answer, and
// the TV does not become one of the people by it.
#[test]
fn background_right_after_the_user_stays_background() {
    let t = Talk::launch_with(false, true, Some("fake"));
    let mut ws = answered(&t);
    ws.send(Message::text(r#"{"type":"played","ms":6000}"#))
        .unwrap();
    sleep(Duration::from_millis(600));
    mic(&mut ws, &[said_by(1, 1, 16), hush(20)]);
    event(&mut ws, "speech_start");
    event(&mut ws, "speech_end");
    let (_early, _) = request(&t.agent.host.stub, "/v1/audio/transcriptions", 1 << 22);
    // Without a gap in it, and short of its first live text.
    mic(&mut ws, &[in_voice(&babble(20), -1, 5)]);
    event(&mut ws, "speech_start"); // it seemed that they went on
    event(&mut ws, "speech_end");
    t.hears("And of Spain?");
    t.is_for_us("And of Spain?", "reply");
    t.writes(&["Madrid."]);
    t.speaks("Madrid.", 6000);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 6000);
    mic(&mut ws, &[hush(20), said_by(-1, 5, 20), hush(20)]);
    sleep(Duration::from_millis(1500));
    stop(&mut ws);
    let seen = sent(&mut ws, |seen| has(seen, "done"));
    assert!(!has(&seen, "voice_pause"), "{}", json!(seen));
}

// The labeller fails or never answers: a talk goes by the words alone.
#[test]
fn a_talk_does_without_the_labeller() {
    for labeller in ["stuck", "broken"] {
        let t = Talk::launch_with(false, true, Some(labeller));
        let mut ws = answered(&t);
        mic(&mut ws, &[said_by(-1, 5, 16), hush(20)]);
        event(&mut ws, "voice_pause");
        t.hears("And of Spain?");
        t.is_for_us("And of Spain?", "reply");
        event(&mut ws, "voice_stop");
        stop(&mut ws);
        sent(&mut ws, |seen| has(seen, "done"));
    }
}

#[test]
fn an_answer_that_came_too_early_is_taken_back() {
    let t = Talk::launch(false, true);
    let mut ws = t.open();
    speech(&mut ws);
    t.hears("What is the capital of France");
    t.writes(&["The capital of France is Paris."]);
    t.speaks("The capital of France is Paris.", 3000);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 3000);
    // Nothing of it was played yet: the user had only paused.
    speech(&mut ws);
    event(&mut ws, "voice_pause");
    t.hears("and of Spain?");
    t.is_for_us("and of Spain?", "reply");
    event(&mut ws, "voice_stop");
    assert_eq!(
        event(&mut ws, "interrupted"),
        json!({"type":"interrupted","utterance":1,"joined":true})
    );
    // Both parts are heard again as one request, with the same number.
    let end = event(&mut ws, "speech_end");
    assert_eq!(
        (&end["utterance"], &end["start_ms"]),
        (&json!(1), &json!(0))
    );
    t.hears("What is the capital of France and of Spain?");
    let asked = t.writes(&["Paris and Madrid."]);
    assert_eq!(asked.as_array().unwrap().len(), 2);
    assert_eq!(
        asked[1]["content"],
        "What is the capital of France and of Spain?"
    );
    t.speaks("Paris and Madrid.", 300);
    let seen = sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 300);
    assert_eq!(
        seen[0]["raw"],
        "What is the capital of France and of Spain?"
    );
    stop(&mut ws);
    done(&mut ws);
}

#[test]
fn nothing_is_done_for_half_a_request() {
    let t = Talk::launch(true, true);
    let mut ws = t.open();
    speech(&mut ws);
    event(&mut ws, "speech_start");
    event(&mut ws, "speech_end");
    // The words sound unfinished, so the host waits longer before it acts.
    t.hears("Tell me the time and");
    let (chat, _) = t.agent.chat();
    reply(
        chat,
        200,
        &streamed(&[], Some(("clock", "{}")), "tool_calls"),
    );
    // The user goes on: the tool is not called, and nothing was shown.
    speech(&mut ws);
    assert_eq!(event(&mut ws, "speech_start")["utterance"], 1);
    assert_eq!(event(&mut ws, "speech_end")["utterance"], 1);
    t.hears("Tell me the time and the date.");
    t.is_for_us("Tell me the time and the date.", "reply");
    let (chat, payload) = t.agent.chat();
    assert_eq!(payload["messages"].as_array().unwrap().len(), 2);
    assert_eq!(t.agent.called(), "");
    reply(
        chat,
        200,
        &streamed(&[], Some(("clock", "{}")), "tool_calls"),
    );
    // Now it is called. While its result is awaited in silence, the voice
    // says so, and that is no part of the answer.
    let seen = sent(&mut ws, |seen| has(seen, "tool"));
    assert_eq!(kinds(&seen), ["transcript", "tool"]);
    assert_eq!(seen[0]["raw"], "Tell me the time and the date.");
    let (chat, payload) = t.agent.chat();
    assert_eq!(payload["messages"][3]["content"], "called clock {}");
    assert_eq!(t.agent.called(), "clock\n");
    t.speaks("One moment.", 200);
    reply(chat, 200, &streamed(&["It is noon."], None, "stop"));
    t.speaks("It is noon.", 300);
    let seen = sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 500);
    let said: Vec<&Value> = seen.iter().filter(|e| e["type"] == "say").collect();
    assert_eq!(
        said,
        [
            &json!({"type":"say","utterance":1,"text":"One moment.","aside":true}),
            &json!({"type":"say","utterance":1,"text":"It is noon."})
        ]
    );
    stop(&mut ws);
    done(&mut ws);
}

#[test]
fn the_model_reads_along_while_the_user_speaks_and_does_nothing_yet() {
    let t = Talk::launch(true, true);
    let mut ws = t.open();
    goes_on(&mut ws, 0.0..1.0);
    event(&mut ws, "speech_start");
    t.hears("Tell me the time");
    assert_eq!(event(&mut ws, "partial")["text"], "Tell me the time");
    t.agent.talks.take(); // whose words they are is asked once all are heard
    let (chat, early) = t.agent.chat();
    assert_eq!(early["messages"][1]["content"], "Tell me the time");
    reply(
        chat,
        200,
        &streamed(&[], Some(("clock", "{}")), "tool_calls"),
    );
    quiet(&mut ws);
    t.hears("Tell me the time you like best.");
    t.is_for_us("Tell me the time you like best.", "reply");
    let (chat, payload) = t.agent.chat();
    // The same conversation up to the last words, so those are what is left
    // to read; the half request and its call are no part of it.
    assert_eq!(payload["messages"].as_array().unwrap().len(), 2);
    assert_eq!(payload["messages"][0], early["messages"][0]);
    assert_eq!(payload["tools"], early["tools"]);
    reply(chat, 200, &streamed(&["Noon."], None, "stop"));
    t.speaks("Noon.", 100);
    let seen = sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 100);
    assert!(!has(&seen, "tool") && !has(&seen, "confirm"));
    assert_eq!(t.agent.called(), "");
    stop(&mut ws);
    done(&mut ws);
}

/// `seconds` of something Silero takes for speech without a pause: a low
/// voice with two formants, five syllables a second.
fn goes_on(ws: &mut Socket, seconds: std::ops::Range<f32>) {
    let wave = |turns: f32| (std::f32::consts::TAU * turns).sin();
    let samples = (seconds.start * 16000.0) as usize..(seconds.end * 16000.0) as usize;
    let sound: Vec<u8> = samples
        .flat_map(|i| {
            let t = i as f32 / 16000.0;
            let shift = 1.0 + 0.3 * wave(2.75 * t);
            let near = |hz: f32, formant: f32, width: f32| {
                1.0 / (1.0 + ((hz - formant * shift) / width).powi(2))
            };
            let sum: f32 = (1..=20)
                .map(|h| {
                    let hz = 110.0 * h as f32;
                    (near(hz, 700.0, 120.0) + 0.5 * near(hz, 1200.0, 180.0)) * wave(hz * t)
                })
                .sum();
            let syllable = 0.55 - 0.45 * wave(5.5 * t + 0.25);
            ((sum * syllable * 7000.0) as i16).to_le_bytes()
        })
        .collect();
    for part in sound.chunks(3200) {
        ws.send(Message::binary(part.to_vec())).unwrap();
    }
}

/// The user stops: 640 ms of silence.
fn quiet(ws: &mut Socket) {
    for part in vec![0; 20 * 1024].chunks(3200) {
        ws.send(Message::binary(part.to_vec())).unwrap();
    }
}

#[test]
fn a_text_model_that_is_slow_to_read_along_holds_nothing_up() {
    let t = Talk::launch(false, true);
    let mut ws = t.open();
    goes_on(&mut ws, 0.0..1.0);
    event(&mut ws, "speech_start");
    t.hears("Tell me");
    event(&mut ws, "partial");
    // It does not answer. The next words are shown all the same.
    t.agent.talks.take(); // whose words they are is asked once all are heard
    let (mut chat, _) = t.agent.chat();
    goes_on(&mut ws, 1.0..1.6);
    t.hears("Tell me about");
    assert_eq!(event(&mut ws, "partial")["text"], "Tell me about");
    // The turn ends: it must not still be reading half of it.
    quiet(&mut ws);
    event(&mut ws, "speech_end");
    chat.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let hung_up = chat.read(&mut [0]);
    assert!(!matches!(hung_up, Err(e) if e.kind() == ErrorKind::WouldBlock));
    t.hears("Tell me about tea.");
    t.is_for_us("Tell me about tea.", "reply");
    let asked = t.writes(&["It is a drink."]);
    assert_eq!(asked[1]["content"], "Tell me about tea.");
    stop(&mut ws);
    sent(&mut ws, |seen| has(seen, "done"));
}

#[test]
fn a_text_model_on_another_machine_gets_no_half_sentence() {
    use super::warm::listener;
    let ((asr, asr_url), (llm, llm_url), (tts, tts_url)) = (listener(), listener(), listener());
    let host = Host::configured(|command, _| {
        command
            .arg("--app")
            .env("OPENVOICE_WARM_UP", "0")
            .env("OPENVOICE_LABS", "1")
            .env("OPENVOICE_ASR_URL", asr_url)
            .env("OPENVOICE_ASR_MODEL", "fixture/asr")
            .env("OPENVOICE_ASR_FAST_URL", "none")
            .env(
                "OPENVOICE_LLM_URL",
                llm_url.replace("127.0.0.1", "localhost."),
            )
            .env("OPENVOICE_LLM_MODEL", "fixture/llm")
            .env("OPENVOICE_TTS_URL", tts_url);
    });
    let hears = |text: &str| {
        let (heard, _) = request(&asr, "/v1/audio/transcriptions", 1 << 22);
        reply(
            heard,
            200,
            &json!({"text": text, "language": "en"}).to_string(),
        );
    };
    let mut ws = host.connect("", &[]);
    ws.send(Message::text(talk().to_string())).unwrap();
    event(&mut ws, "ready");
    goes_on(&mut ws, 0.0..1.0);
    event(&mut ws, "speech_start");
    hears("My password is");
    event(&mut ws, "partial");
    sleep(Duration::from_millis(500));
    assert!(llm.accept().is_err(), "it was sent half a sentence");
    // What the user has finished saying is still for it to answer.
    quiet(&mut ws);
    event(&mut ws, "speech_end");
    hears("My password is too short.");
    assert!(is_for_us(&llm, "reply").contains("My password is too short."));
    let (models, _) = worker_request(&llm, "GET", "/v1/models", 0);
    reply(
        models,
        200,
        r#"{"data":[{"id":"fixture/llm","max_model_len":32768}]}"#,
    );
    let (chat, body) = request(&llm, "/v1/chat/completions", 1 << 20);
    let asked: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(asked["messages"][1]["content"], "My password is too short.");
    // Nor over the voice, where enough words are otherwise asked about.
    reply(
        chat,
        200,
        &streamed(&["Add a few words to it."], None, "stop"),
    );
    voiced(&mut request(&tts, "/v1/audio/speech", 1 << 16).0, 3000);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 3000);
    ws.send(Message::text(r#"{"type":"played","ms":1500}"#))
        .unwrap();
    mic(&mut ws, &[babble(40)]);
    event(&mut ws, "voice_pause");
    hears("Could you tell me how many");
    sleep(Duration::from_millis(500));
    assert!(llm.accept().is_err(), "it was sent half a sentence");
    quiet(&mut ws);
    hears("Could you tell me how many words"); // read as they went on
    sleep(Duration::from_millis(100));
    quiet(&mut ws);
    hears("Could you tell me how many words are enough?");
    assert!(is_for_us(&llm, "reply").contains("how many words are enough?"));
    event(&mut ws, "voice_stop");
    stop(&mut ws);
    sent(&mut ws, |seen| has(seen, "done"));
}

/// "Ring Sam." is asked for, the model calls `ring`, and the voice asks.
/// `played`: the client has played the whole question. Its id.
fn asked_to_ring(t: &Talk, ws: &mut Socket, played: bool) -> Value {
    mic(ws, &[said_by(1, 1, 16), hush(20)]);
    event(ws, "speech_start");
    event(ws, "speech_end");
    t.hears("Ring Sam.");
    let (chat, _) = t.agent.chat();
    reply(
        chat,
        200,
        &streamed(&[], Some(("ring", r#"{"who":"Sam"}"#)), "tool_calls"),
    );
    // What it is about to do, in words, so a yes is to something heard.
    t.speaks("Ring: Sam. Shall I go ahead?", 1500);
    let seen = sent(ws, |seen| has(seen, "say") && voice(seen) == 1500);
    assert_eq!(kinds(&seen)[..3], ["transcript", "confirm", "say"]);
    assert_eq!(seen[1]["name"], "ring");
    assert_eq!(seen[2]["text"], "Ring: Sam. Shall I go ahead?");
    assert_eq!(t.agent.called(), "");
    if played {
        ws.send(Message::text(r#"{"type":"played","ms":1500}"#))
            .unwrap();
    }
    seen[1]["id"].clone()
}

#[test]
fn an_action_is_asked_aloud_and_a_spoken_yes_runs_it() {
    let t = Talk::launch(true, true);
    let mut ws = t.open();
    asked_to_ring(&t, &mut ws, false);
    // The yes comes over the question: no interruption, the voice just
    // stops, and it is no new turn.
    speech(&mut ws);
    assert_eq!(event(&mut ws, "voice_stop"), json!({"type":"voice_stop"}));
    assert_eq!(event(&mut ws, "speech_start")["utterance"], 1);
    t.hears("Yes.");
    assert_eq!(
        event(&mut ws, "transcript"),
        json!({"type":"transcript","utterance":1,"raw":"Yes.","answer":"yes"})
    );
    assert_eq!(event(&mut ws, "tool")["name"], "ring");
    assert_eq!(
        event(&mut ws, "tool_done"),
        json!({"type":"tool_done","utterance":1,"name":"ring","ok":true})
    );
    let (chat, payload) = t.agent.chat();
    assert_eq!(t.agent.called(), "ring\n");
    assert!(
        payload["messages"][3]["content"]
            .as_str()
            .unwrap()
            .starts_with("Done. called ring")
    );
    t.speaks("One moment.", 200);
    reply(chat, 200, &streamed(&["Ringing Sam."], None, "stop"));
    t.speaks("Ringing Sam.", 300);
    let seen = sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 500);
    let last = seen.iter().find(|e| e["type"] == "final").unwrap();
    assert_eq!(last["result"]["tool_calls"][0]["approved"], true);
    // "Go ahead." right after the yes means the same: it is no request.
    ws.send(Message::text(r#"{"type":"played","ms":500}"#))
        .unwrap();
    speech(&mut ws);
    assert_eq!(event(&mut ws, "speech_start")["utterance"], 2);
    assert_eq!(event(&mut ws, "speech_end")["utterance"], 2);
    t.hears("Go ahead.");
    assert_eq!(
        event(&mut ws, "speech_dropped"),
        json!({"type":"speech_dropped","utterance":2})
    );
    stop(&mut ws);
    done(&mut ws);
}

// The button's answer as a `choice`, and a `task_stop` with nothing to stop:
// a talk takes the messages every other session takes.
#[test]
fn a_talk_takes_a_choice_and_a_task_stop() {
    let t = Talk::launch(true, true);
    let mut ws = t.open();
    let id = asked_to_ring(&t, &mut ws, true);
    for input in [
        json!({"type":"task_stop"}),
        json!({"type":"confirm","id":id,"choice":"yes"}),
    ] {
        ws.send(Message::text(input.to_string())).unwrap();
    }
    assert_eq!(event(&mut ws, "tool")["name"], "ring");
    assert_eq!(event(&mut ws, "tool_done")["ok"], true);
}

// A client that lets some of its own voice through must not have the
// question answer itself: its "go ahead", heard while it plays, is the
// voice. The same words after it are the user's, and so is a "don't".
#[test]
fn the_question_heard_by_the_microphone_does_not_answer_itself() {
    let t = Talk::launch(true, true);
    let mut ws = t.open();
    asked_to_ring(&t, &mut ws, false);
    speech(&mut ws);
    assert_eq!(event(&mut ws, "voice_stop"), json!({"type":"voice_stop"}));
    assert_eq!(event(&mut ws, "speech_start")["utterance"], 1);
    t.hears("Go ahead.");
    sleep(Duration::from_millis(900));
    assert_eq!(t.agent.called(), "");
    // Nothing was sent for it, and the action still waits: now the user
    // says it, with no voice playing.
    speech(&mut ws);
    assert_eq!(event(&mut ws, "speech_start")["utterance"], 1);
    t.hears("Go ahead.");
    assert_eq!(
        event(&mut ws, "transcript"),
        json!({"type":"transcript","utterance":1,"raw":"Go ahead.","answer":"yes"})
    );
    assert_eq!(event(&mut ws, "tool")["name"], "ring");
    assert_eq!(event(&mut ws, "tool_done")["ok"], true);
    stop(&mut ws);
    done(&mut ws);

    let t = Talk::launch(true, true);
    let mut ws = t.open();
    asked_to_ring(&t, &mut ws, false);
    speech(&mut ws);
    event(&mut ws, "voice_stop");
    event(&mut ws, "speech_start");
    t.hears("Don't go ahead.");
    assert_eq!(
        event(&mut ws, "transcript"),
        json!({"type":"transcript","utterance":1,"raw":"Don't go ahead.","answer":"no"})
    );
    assert_eq!(t.agent.called(), "");
    stop(&mut ws);
    done(&mut ws);
}

#[test]
fn a_spoken_no_declines_the_action_and_the_model_remembers_it_was_asked() {
    let t = Talk::launch(true, true);
    let mut ws = t.open();
    asked_to_ring(&t, &mut ws, true);
    speech(&mut ws);
    assert_eq!(event(&mut ws, "speech_start")["utterance"], 1);
    t.hears("No, don't.");
    assert_eq!(
        event(&mut ws, "transcript"),
        json!({"type":"transcript","utterance":1,"raw":"No, don't.","answer":"no"})
    );
    let (chat, payload) = t.agent.chat();
    let declined = payload["messages"][3].clone();
    assert!(
        declined["content"]
            .as_str()
            .unwrap()
            .starts_with("The user declined")
    );
    reply(chat, 200, &streamed(&["OK, I won't."], None, "stop"));
    t.speaks("OK, I won't.", 300);
    let seen = sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 300);
    assert!(!has(&seen, "tool") && t.agent.called().is_empty());
    // The next turn shows the model the call and its result, not only the
    // words: without them it learns to claim things done.
    ws.send(Message::text(r#"{"type":"played","ms":1800}"#))
        .unwrap();
    speech(&mut ws);
    assert_eq!(event(&mut ws, "speech_start")["utterance"], 2);
    event(&mut ws, "speech_end");
    t.hears("What did I ask you?");
    t.is_for_us("What did I ask you?", "reply");
    let asked = t.writes(&["To ring Sam."]);
    assert_eq!(
        asked.as_array().unwrap()[1..],
        [
            json!({"role":"user","content":"Ring Sam."}),
            json!({"role":"assistant","content":"","tool_calls":[{"id":"c1","type":"function",
                   "function":{"name":"ring","arguments":"{\"who\":\"Sam\"}"}}]}),
            declined,
            json!({"role":"assistant","content":"Ring: Sam. Shall I go ahead? OK, I won't."}),
            json!({"role":"user","content":"What did I ask you?"})
        ]
    );
    t.speaks("To ring Sam.", 200);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 200);
    stop(&mut ws);
    done(&mut ws);
}

#[test]
fn anything_else_declines_the_action_and_is_a_new_request() {
    let t = Talk::launch(true, true);
    let mut ws = t.open();
    asked_to_ring(&t, &mut ws, true);
    speech(&mut ws);
    assert_eq!(event(&mut ws, "speech_start")["utterance"], 1);
    t.hears("What is the capital of France?");
    // Heard again as a request of its own, with its own number, start and
    // end; the one before is forgotten.
    assert_eq!(event(&mut ws, "speech_start")["utterance"], 2);
    let end = event(&mut ws, "speech_end");
    assert_eq!(end["utterance"], 2);
    assert!(end["start_ms"].as_u64() < end["end_ms"].as_u64());
    t.hears("What is the capital of France?");
    t.is_for_us("What is the capital of France?", "reply");
    let asked = t.writes(&["Paris."]);
    assert_eq!(asked.as_array().unwrap().len(), 2);
    assert_eq!(asked[1]["content"], "What is the capital of France?");
    t.speaks("Paris.", 2000);
    let seen = sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 2000);
    assert_eq!(kinds(&seen)[0], "transcript");
    assert_eq!(
        (&seen[0]["utterance"], &seen[0]["raw"]),
        (&json!(2), &json!("What is the capital of France?"))
    );
    assert!(!has(&seen, "tool") && t.agent.called().is_empty());
    // As after any speech: the answer has only just begun when the user
    // goes on, so both parts are one request, with the same number.
    speech(&mut ws);
    event(&mut ws, "voice_pause");
    t.hears("and of Spain?");
    t.is_for_us("and of Spain?", "reply");
    event(&mut ws, "voice_stop");
    assert_eq!(
        event(&mut ws, "interrupted"),
        json!({"type":"interrupted","utterance":2,"joined":true})
    );
    assert_eq!(event(&mut ws, "speech_end")["utterance"], 2);
    t.hears("What is the capital of France and of Spain?");
    let asked = t.writes(&["Paris and Madrid."]);
    assert_eq!(asked.as_array().unwrap().len(), 2);
    t.speaks("Paris and Madrid.", 200);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 200);
    stop(&mut ws);
    done(&mut ws);
}

// As the app runs it. The first answer of a talk would start late while
// the model reads its instructions, and a later one while macOS gives an
// idle model its memory back.
#[test]
fn a_talk_primes_the_text_model_and_keeps_the_models_warm() {
    use super::warm::{listener, warm_asr, warm_chat};
    let ((asr, asr_url), (llm, llm_url), (_tts, tts_url)) = (listener(), listener(), listener());
    let host = Host::configured(|command, _| {
        command
            .arg("--app")
            .env("OPENVOICE_WARM_UP", "1")
            .env("OPENVOICE_LABS", "1")
            .env("OPENVOICE_ASR_URL", asr_url)
            .env("OPENVOICE_ASR_MODEL", "fixture/asr")
            .env("OPENVOICE_ASR_FAST_URL", "none")
            .env("OPENVOICE_LLM_URL", llm_url)
            .env("OPENVOICE_LLM_MODEL", "fixture/llm")
            .env("OPENVOICE_TTS_URL", tts_url);
    });
    warm_asr(&asr, "fixture/asr");
    warm_chat(&llm, "fixture/llm");
    let mut ws = host.connect("", &[]);
    ws.send(Message::text(talk().to_string())).unwrap();
    event(&mut ws, "ready");
    // The instructions a spoken answer gets, read before the first question.
    let (models, _) = worker_request(&llm, "GET", "/v1/models", 0);
    reply(
        models,
        200,
        r#"{"data":[{"id":"fixture/llm","max_model_len":32768}]}"#,
    );
    let (chat, body) = request(&llm, "/v1/chat/completions", 1 << 20);
    let asked: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(asked["stream"], true);
    assert!(
        asked["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Your answer is spoken aloud")
    );
    assert_eq!(
        asked["messages"][1],
        json!({"role":"user","content":"Hello"})
    );
    reply(chat, 200, &streamed(&["Hi."], None, "stop"));
    // And what the first words will be asked about.
    assert!(is_for_us(&llm, "reply").contains("\"Hello\""));
    // Five seconds on, with nobody speaking, both models get a tiny request.
    sleep(Duration::from_secs(4));
    warm_asr(&asr, "fixture/asr");
    warm_chat(&llm, "fixture/llm");
    // The greeting was for the model only: the client saw nothing of it.
    stop(&mut ws);
    done(&mut ws);
}

// The web lookups and other tools stay away after an answer written from
// the user's notes. A talk keeps only what the user heard of an answer, so
// one that was cut off matches no remembered hash: the session marks the
// turn itself.
#[test]
fn notes_stay_on_the_device_after_an_answer_from_them_was_cut_off() {
    use super::notes::{agent_with, embedder_with, two_notes, words};
    let (dir, notes, settings) = two_notes("talk");
    let embed = embedder_with(words);
    let tts = TcpListener::bind("127.0.0.1:0").unwrap();
    tts.set_nonblocking(true).unwrap();
    let tts_url = format!("http://{}", tts.local_addr().unwrap());
    let (host, bodies) = agent_with(&dir, &settings, &embed, |command| {
        command
            .env("OPENVOICE_LABS", "1")
            .env("OPENVOICE_TTS_URL", tts_url);
    });
    let hears = |text: &str| {
        let (asr, _) = request(&host.stub, "/v1/audio/transcriptions", 1 << 22);
        reply(
            asr,
            200,
            &json!({"text": text, "language": "en"}).to_string(),
        );
    };
    let mut ws = host.connect("", &[]);
    ws.send(Message::text(talk().to_string())).unwrap();
    event(&mut ws, "ready");
    speech(&mut ws);
    hears("When do we ship the launch?");
    // The stand-in model answers "Monday.", and the voice makes 3 s of it.
    let (mut stream, _) = request(&tts, "/v1/audio/speech", 1 << 16);
    let pcm = 4096i16.to_le_bytes().repeat(24 * 3000);
    write!(
        stream,
        "HTTP/1.1 200 Stub\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        pcm.len()
    )
    .unwrap();
    stream.write_all(&pcm).unwrap();
    let seen = sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 3000);
    let last = seen.iter().find(|e| e["type"] == "final").unwrap();
    assert_eq!(last["result"]["notes"], json!([notes.join("launch.md")]));
    // Whether the first words were for us, and the answer.
    let asked = bodies.lock().unwrap().remove(0);
    assert!(asked.get("tools").is_none(), "{asked}");
    let first = bodies.lock().unwrap().remove(0);
    assert!(first.get("tools").is_none(), "{first}");
    // Half of it was played when the user asks something else, which
    // matches no note.
    ws.send(Message::text(r#"{"type":"played","ms":1500}"#))
        .unwrap();
    speech(&mut ws);
    event(&mut ws, "voice_pause");
    hears("Wifi password please.");
    sent(&mut ws, |seen| has(seen, "speech_end"));
    hears("Wifi password please.");
    let started = Instant::now();
    while bodies.lock().unwrap().is_empty() {
        assert!(started.elapsed() < WAIT, "the text model was not asked");
        sleep(Duration::from_millis(20));
    }
    // The first question, whether that was for us, is one of the text
    // model's too: "Monday." is no answer to it, so it was.
    let question = bodies.lock().unwrap().remove(0);
    assert!(question.get("tools").is_none(), "{question}");
    while bodies.lock().unwrap().is_empty() {
        assert!(started.elapsed() < WAIT, "the text model was not asked");
        sleep(Duration::from_millis(20));
    }
    let second = bodies.lock().unwrap().remove(0);
    let kept: Vec<&str> = second["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "assistant")
        .filter_map(|m| m["content"].as_str())
        .collect();
    // Not the whole answer, and nothing of the host's mark.
    assert_eq!(kept.len(), 1);
    assert_ne!(kept[0], "Monday.");
    assert!(!second.to_string().contains("\"notes\""), "{second}");
    assert!(second.get("tools").is_none(), "{second}");
    stop(&mut ws);
    sent(&mut ws, |seen| has(seen, "done"));
    drop(host);
    std::fs::remove_dir_all(dir).unwrap();
}

// A text model on another machine may be shared or billed: it gets no
// request the user did not make, as at start-up. (`localhost.` is this
// machine under a name the host does not take for local.)
#[test]
fn a_text_model_on_another_machine_is_not_primed() {
    use super::warm::{listener, warm_asr};
    let ((asr, asr_url), (llm, llm_url), (_tts, tts_url)) = (listener(), listener(), listener());
    let host = Host::configured(|command, _| {
        command
            .arg("--app")
            .env("OPENVOICE_WARM_UP", "1")
            .env("OPENVOICE_LABS", "1")
            .env("OPENVOICE_ASR_URL", asr_url)
            .env("OPENVOICE_ASR_MODEL", "fixture/asr")
            .env("OPENVOICE_ASR_FAST_URL", "none")
            .env(
                "OPENVOICE_LLM_URL",
                llm_url.replace("127.0.0.1", "localhost."),
            )
            .env("OPENVOICE_LLM_MODEL", "fixture/llm")
            .env("OPENVOICE_TTS_URL", tts_url);
    });
    warm_asr(&asr, "fixture/asr");
    let mut ws = host.connect("", &[]);
    ws.send(Message::text(talk().to_string())).unwrap();
    event(&mut ws, "ready");
    sleep(Duration::from_millis(1500));
    assert!(llm.accept().is_err(), "it was sent a request nobody made");
    // It is still the model that answers the user.
    speech(&mut ws);
    event(&mut ws, "speech_start");
    event(&mut ws, "speech_end");
    let (heard, _) = request(&asr, "/v1/audio/transcriptions", 1 << 22);
    reply(heard, 200, r#"{"text":"Hi there.","language":"en"}"#);
    is_for_us(&llm, "reply");
    let (models, _) = worker_request(&llm, "GET", "/v1/models", 0);
    reply(
        models,
        200,
        r#"{"data":[{"id":"fixture/llm","max_model_len":32768}]}"#,
    );
    let (_chat, body) = request(&llm, "/v1/chat/completions", 1 << 20);
    let asked: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        asked["messages"][1],
        json!({"role":"user","content":"Hi there."})
    );
    stop(&mut ws);
    sent(&mut ws, |seen| has(seen, "done"));
}

// The voice is made faster than it plays. A client that stops reading must
// not make the host take in an answer of any length: the voice waits, and
// the host stops asking the speech server for more.
#[test]
fn a_client_that_does_not_read_cannot_make_the_host_hold_the_whole_voice() {
    let t = Talk::launch(false, true);
    let mut ws = t.open();
    speech(&mut ws);
    t.hears("Tell me a very long story.");
    t.writes(&["Once upon a time."]);
    // Eleven minutes of voice, offered as fast as the host will take it.
    let (mut stream, _) = request(&t.tts, "/v1/audio/speech", 1 << 16);
    let total = 32usize << 20;
    write!(
        stream,
        "HTTP/1.1 200 Stub\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let piece = 4096i16.to_le_bytes().repeat(16 << 10);
    let mut taken = 0;
    // The client reads nothing. The host takes what its queue and the
    // sockets hold, and then no more.
    while taken < total {
        match stream.write(&piece) {
            Ok(n) if n > 0 => taken += n,
            _ => break,
        }
    }
    assert!(taken < total / 2, "the host took {taken} of {total} bytes");
}

// A cough is recognised as a word, but it is nothing said: no answer is
// written, and what the user says next is a request of its own.
#[test]
fn a_cough_is_dropped_and_not_joined_with_the_next_request() {
    let t = Talk::launch(false, true);
    let mut ws = t.open();
    speech(&mut ws);
    assert_eq!(event(&mut ws, "speech_start")["utterance"], 1);
    assert_eq!(event(&mut ws, "speech_end")["utterance"], 1);
    t.hears("Cough.");
    assert_eq!(
        event(&mut ws, "speech_dropped"),
        json!({"type":"speech_dropped","utterance":1})
    );
    speech(&mut ws);
    let begin = event(&mut ws, "speech_start");
    assert_eq!(begin["utterance"], 2);
    assert!(begin["start_ms"].as_u64() > Some(0));
    assert_eq!(event(&mut ws, "speech_end")["utterance"], 2);
    t.hears("What is the capital of France?");
    let asked = t.writes(&["Paris."]);
    assert_eq!(asked.as_array().unwrap().len(), 2);
    t.speaks("Paris.", 200);
    let seen = sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 200);
    assert_eq!(seen[0]["utterance"], 2);
    stop(&mut ws);
    done(&mut ws);
}

// The user starts the next request while a tool runs, and is still
// speaking when the tool and its answer end. That turn is kept: the model
// is shown the request, the call and its result.
#[test]
fn a_tool_that_ends_while_the_user_speaks_on_keeps_its_turn() {
    let t = Talk::launch(true, true);
    let mut ws = t.open();
    speech(&mut ws);
    event(&mut ws, "speech_start");
    event(&mut ws, "speech_end");
    t.hears("What time is it?");
    let (chat, _) = t.agent.chat();
    reply(
        chat,
        200,
        &streamed(&[], Some(("clock", r#"{"seconds":1}"#)), "tool_calls"),
    );
    let seen = sent(&mut ws, |seen| has(seen, "tool"));
    assert_eq!(kinds(&seen), ["transcript", "tool"]);
    // The user speaks, and does not stop.
    ws.send(Message::binary(signal(16))).unwrap();
    assert_eq!(event(&mut ws, "speech_start")["utterance"], 2);
    // The tool ends, and its answer is written, unheard.
    let (chat, payload) = t.agent.chat();
    let result = payload["messages"][3].clone();
    assert_eq!(result["content"], "called clock {\"seconds\": 1}");
    if let Ok((stream, _)) = t.tts.accept() {
        // Under load the voice was already asked to say it is looking.
        stream.set_nonblocking(false).unwrap();
        deadlines(&stream);
        let (mut stream, _) = read_request(stream, "POST", "/v1/audio/speech", 1 << 16);
        let pcm = 4096i16.to_le_bytes().repeat(2400);
        write!(
            stream,
            "HTTP/1.1 200 Stub\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            pcm.len()
        )
        .unwrap();
        stream.write_all(&pcm).unwrap();
    }
    // The answer calls a second tool. What the user is saying is the next
    // turn's, and must still be there when that tool has started.
    reply(
        chat,
        200,
        &streamed(&[], Some(("clock", "{}")), "tool_calls"),
    );
    let (chat, payload) = t.agent.chat();
    let second = payload["messages"][5].clone();
    assert_eq!(second["content"], "called clock {}");
    reply(chat, 200, &streamed(&["It is noon."], None, "stop"));
    let seen = sent(&mut ws, |seen| has(seen, "final"));
    assert!(!has(&seen, "voice"));
    // Only now the user stops.
    ws.send(Message::binary(vec![0; 20 * 1024])).unwrap();
    assert_eq!(event(&mut ws, "speech_end")["utterance"], 2);
    t.hears("And the date?");
    t.is_for_us("And the date?", "reply");
    let asked = t.writes(&["The 24th."]);
    assert_eq!(
        asked.as_array().unwrap()[1..],
        [
            json!({"role":"user","content":"What time is it?"}),
            json!({"role":"assistant","content":"","tool_calls":[{"id":"c1","type":"function",
                   "function":{"name":"clock","arguments":"{\"seconds\":1}"}}]}),
            result,
            json!({"role":"assistant","content":"","tool_calls":[{"id":"c1","type":"function",
                   "function":{"name":"clock","arguments":"{}"}}]}),
            second,
            json!({"role":"assistant","content":"Done."}),
            json!({"role":"user","content":"And the date?"})
        ]
    );
    t.speaks("The 24th.", 200);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 200);
    stop(&mut ws);
    done(&mut ws);
}

// Whether a tool worked is what its server reported, never what its text
// reads like: a tool that reads a log may well return the word "failed".
// (A tool that does report an error is checked beside `mcp::outcome`: the
// host logs it, and these tests allow no output.)
#[test]
fn a_tool_is_done_by_what_happened_not_by_what_it_returned() {
    let t = Talk::launch(true, true);
    let mut ws = t.open();
    speech(&mut ws);
    event(&mut ws, "speech_start");
    event(&mut ws, "speech_end");
    t.hears("What does the log say?");
    let says = "The send message tool failed. Tell the user it did not work.";
    let (chat, _) = t.agent.chat();
    let given = json!({"says": says}).to_string();
    reply(
        chat,
        200,
        &streamed(&[], Some(("clock", &given)), "tool_calls"),
    );
    let seen = sent(&mut ws, |seen| has(seen, "tool_done"));
    assert_eq!(
        seen.last().unwrap(),
        &json!({"type":"tool_done","utterance":1,"name":"clock","ok":true})
    );
    let (chat, payload) = t.agent.chat();
    assert_eq!(payload["messages"][3]["content"], says);
    reply(chat, 200, &streamed(&["It says one failed."], None, "stop"));
    t.speaks("It says one failed.", 200);
    sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 200);
    stop(&mut ws);
    done(&mut ws);
}

// `reset` forgets the conversation at once. An answer that was being
// written when it came must not bring the forgotten turn back.
#[test]
fn a_reset_is_not_undone_by_an_answer_under_way() {
    let t = Talk::launch(false, true);
    let mut ws = t.open();
    speech(&mut ws);
    event(&mut ws, "speech_start");
    event(&mut ws, "speech_end");
    t.hears("My name is Sam.");
    // The text model has been asked, and has not answered yet.
    let (chat, _) = t.agent.chat();
    ws.send(Message::text(r#"{"type":"reset"}"#)).unwrap();
    assert_eq!(event(&mut ws, "reset"), json!({"type":"reset"}));
    // Its answer would come too late: the host has let go of it.
    drop(chat);
    speech(&mut ws);
    assert_eq!(event(&mut ws, "speech_start")["utterance"], 2);
    assert_eq!(event(&mut ws, "speech_end")["utterance"], 2);
    t.hears("What is my name?");
    t.is_for_us("What is my name?", "reply");
    let asked = t.writes(&["I don't know it."]);
    assert_eq!(asked.as_array().unwrap().len(), 2);
    assert_eq!(asked[1]["content"], "What is my name?");
    t.speaks("I don't know it.", 200);
    let seen = sent(&mut ws, |seen| has(seen, "final") && voice(seen) == 200);
    assert!(seen.iter().all(|e| e["utterance"] != 1), "{}", json!(seen));
    stop(&mut ws);
    done(&mut ws);
}

// Nor do words come back that were ignored just before it.
#[test]
fn a_reset_forgets_what_was_ignored() {
    let t = Talk::launch(false, true);
    let mut ws = t.open();
    speech(&mut ws);
    event(&mut ws, "speech_start");
    let first = event(&mut ws, "speech_end");
    t.hears("My name is Sam.");
    t.agent.talks.take();
    t.is_for_us("My name is Sam.", "ignore");
    event(&mut ws, "speech_dropped");
    ws.send(Message::text(r#"{"type":"reset"}"#)).unwrap();
    event(&mut ws, "reset");
    speech(&mut ws);
    let start = event(&mut ws, "speech_start");
    assert!(start["start_ms"].as_u64() > first["start_ms"].as_u64());
    stop(&mut ws);
    sent(&mut ws, |seen| has(seen, "done"));
}

// A speech server that answers 200 with no audio has not spoken: the
// client is told, and the conversation goes on.
#[test]
fn a_voice_without_a_sound_is_a_failure() {
    let t = Talk::launch(false, true);
    let mut ws = t.open();
    speech(&mut ws);
    t.hears("Say hello.");
    t.writes(&["Hello."]);
    let (mut stream, _) = request(&t.tts, "/v1/audio/speech", 1 << 16);
    write!(
        stream,
        "HTTP/1.1 200 Stub\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    drop(stream);
    let seen = sent(&mut ws, |seen| has(seen, "error"));
    let failed = seen.last().unwrap();
    assert_eq!(
        (&failed["utterance"], &failed["error"]["code"]),
        (&json!(1), &json!("tts_failed"))
    );
    assert!(has(&seen, "final") && !has(&seen, "voice") && !has(&seen, "say"));
    stop(&mut ws);
    done(&mut ws);
}

// A model server that is slow to answer its warm-up is not asked again
// while that one runs; afterwards it is.
#[test]
fn a_slow_warm_up_is_not_asked_again_while_it_runs() {
    use super::warm::{listener, warm_asr, warm_chat};
    let ((asr, asr_url), (llm, llm_url), (_tts, tts_url)) = (listener(), listener(), listener());
    let host = Host::configured(|command, _| {
        command
            .arg("--app")
            .env("OPENVOICE_WARM_UP", "1")
            .env("OPENVOICE_LABS", "1")
            .env("OPENVOICE_EXPERIMENTAL_WORKER_TIMEOUT_MS", "30000")
            .env("OPENVOICE_ASR_URL", asr_url)
            .env("OPENVOICE_ASR_MODEL", "fixture/asr")
            .env("OPENVOICE_ASR_FAST_URL", "none")
            .env("OPENVOICE_LLM_URL", llm_url)
            .env("OPENVOICE_LLM_MODEL", "fixture/llm")
            .env("OPENVOICE_TTS_URL", tts_url);
    });
    warm_asr(&asr, "fixture/asr");
    warm_chat(&llm, "fixture/llm");
    let mut ws = host.connect("", &[]);
    ws.send(Message::text(talk().to_string())).unwrap();
    event(&mut ws, "ready");
    let (models, _) = worker_request(&llm, "GET", "/v1/models", 0);
    reply(
        models,
        200,
        r#"{"data":[{"id":"fixture/llm","max_model_len":32768}]}"#,
    );
    let (chat, _) = request(&llm, "/v1/chat/completions", 1 << 20);
    reply(chat, 200, &streamed(&["Hi."], None, "stop"));
    // And what the first words will be asked about.
    assert!(is_for_us(&llm, "reply").contains("\"Hello\""));
    // The first round, five seconds on. The speech server does not answer.
    sleep(Duration::from_secs(4));
    let (slow, _) = request(&asr, "/v1/audio/transcriptions", 99_999);
    warm_chat(&llm, "fixture/llm");
    // The second round: the text model again, the speech server not.
    sleep(Duration::from_secs(4));
    warm_chat(&llm, "fixture/llm");
    assert_eq!(asr.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    // It answers at last, and the round after that warms it again.
    reply(slow, 200, r#"{"text":""}"#);
    sleep(Duration::from_secs(4));
    warm_asr(&asr, "fixture/asr");
    warm_chat(&llm, "fixture/llm");
    stop(&mut ws);
    done(&mut ws);
}
