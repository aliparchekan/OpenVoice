// POST /v1/audio/transcriptions, black-box: dictation in the OpenAI
// speech-to-text shape, as the Python host's route.
use super::dictate::{BOUNDARY, speech, wav};
use super::*;

// Silero on half a minute of audio takes seconds in a debug build.
const SLOW: Duration = Duration::from_secs(30);

/// A multipart form: the `file`, then text fields.
pub(super) fn form(file: Option<&[u8]>, fields: &[(&str, &str)]) -> Vec<u8> {
    let mut body = Vec::new();
    if let Some(file) = file {
        body.extend(format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\n").bytes());
        body.extend(file);
        body.extend(b"\r\n");
    }
    for (name, value) in fields {
        body.extend(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .bytes(),
        );
    }
    body.extend(format!("--{BOUNDARY}--\r\n").bytes());
    body
}

/// A request sent, its response not read yet.
fn sent(addr: SocketAddr, method: &str, body: &[u8]) -> TcpStream {
    let mut stream = TcpStream::connect_timeout(&addr, WAIT).unwrap();
    stream.set_read_timeout(Some(SLOW)).unwrap();
    stream.set_write_timeout(Some(SLOW)).unwrap();
    write!(
        stream,
        "{method} /v1/audio/transcriptions HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Type: multipart/form-data; boundary={BOUNDARY}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .unwrap();
    stream.write_all(body).unwrap();
    stream
}

/// The status, the response's headers and its body.
fn send(addr: SocketAddr, method: &str, body: &[u8]) -> (u16, String, String) {
    let mut stream = sent(addr, method, body);
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    (
        headers[9..12].parse().unwrap(),
        headers.to_ascii_lowercase(),
        body.to_owned(),
    )
}

pub(super) fn post(addr: SocketAddr, body: &[u8]) -> (u16, Value) {
    let (status, _, body) = send(addr, "POST", body);
    (status, serde_json::from_str(&body).unwrap())
}

fn posting(addr: SocketAddr, body: Vec<u8>) -> std::thread::JoinHandle<(u16, Value)> {
    std::thread::spawn(move || post(addr, &body))
}

fn failed(response: (u16, Value), status: u16, code: &str) {
    assert_eq!(response.0, status, "{}", response.1);
    assert_eq!(response.1["error"]["code"], code);
    // OpenAI clients read `error.message`.
    assert!(
        response.1["error"]["message"]
            .as_str()
            .is_some_and(|m| !m.is_empty())
    );
}

#[test]
fn gives_dictations_clean_text_the_plain_transcript_or_bare_text() {
    let polish = Polish::launch();
    let (addr, pcm) = (polish.host.addr, speech(100));
    let clip = wav(&pcm, 1);
    let heard = r#"{"text":"um hi there","language":"en"}"#;
    // Any model name: dictation's clean-up (polish with default options).
    let client = posting(addr, form(Some(&clip), &[("model", "any")]));
    reply(polish.host.upload(&pcm), 200, heard);
    reply(
        polish.pending("um hi there"),
        200,
        &completion("Hi there.", "stop"),
    );
    assert_eq!(client.join().unwrap(), (200, json!({"text":"Hi there."})));
    // "transcribe": the plain transcript, without the clean-up model.
    let client = posting(addr, form(Some(&clip), &[("model", "transcribe")]));
    reply(polish.host.upload(&pcm), 200, heard);
    assert_eq!(client.join().unwrap(), (200, json!({"text":"um hi there"})));
    // response_format=text: the bare text. Other OpenAI fields are ignored.
    let body = form(
        Some(&clip),
        &[
            ("model", "any"),
            ("response_format", "text"),
            ("language", "en"),
            ("temperature", "0"),
        ],
    );
    let client = std::thread::spawn(move || send(addr, "POST", &body));
    reply(polish.host.upload(&pcm), 200, heard);
    reply(
        polish.pending("um hi there"),
        200,
        &completion("Hi there.", "stop"),
    );
    let (status, headers, text) = client.join().unwrap();
    assert_eq!((status, text.as_str()), (200, "Hi there."));
    assert!(headers.contains("\r\ncontent-type: text/plain"));
    // As Python: an empty file is silence, with no model call.
    assert_eq!(
        post(addr, &form(Some(b""), &[("model", "any")])),
        (200, json!({"text":""}))
    );
    polish.no_extra_calls();
}

#[test]
fn request_errors_fail_before_recognition() {
    let host = Host::launch(false, true);
    let addr = host.addr;
    let clip = wav(&speech(100), 1);
    let plain = [("model", "transcribe")];
    failed(post(addr, &form(None, &plain)), 400, "bad_request");
    // Without a text model, only the plain transcript is available.
    failed(
        post(addr, &form(Some(&clip), &[("model", "any")])),
        400,
        "unsupported_option",
    );
    // No ffmpeg on this host yet: only WAV PCM16 16 kHz mono, as /v1/dictate.
    failed(
        post(addr, &form(Some(b"OggS not a wav"), &plain)),
        415,
        "bad_audio",
    );
    failed(
        post(addr, &form(Some(&wav(&speech(3001), 1)), &plain)),
        413,
        "audio_too_long",
    );
    // As Python's form limits: one file, at most eight other fields.
    let mut twice = form(Some(&clip), &[]);
    twice.truncate(twice.len() - format!("--{BOUNDARY}--\r\n").len());
    twice.extend(form(Some(&clip), &plain));
    failed(post(addr, &twice), 400, "bad_request");
    let many = [("model", "transcribe"); 9];
    failed(post(addr, &form(Some(&clip), &many)), 400, "bad_request");
    assert_eq!(send(addr, "GET", b"").0, 405);
    assert_eq!(
        host.stub.accept().unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
}

#[test]
fn shares_the_four_request_slots_with_dictate() {
    let host = Host::launch(false, true);
    let (addr, pcm) = (host.addr, speech(100));
    let body = form(Some(&wav(&pcm, 1)), &[("model", "transcribe")]);
    let clients: Vec<_> = (0..4).map(|_| posting(addr, body.clone())).collect();
    let held: Vec<_> = (0..4).map(|_| host.upload(&pcm)).collect();
    let (status, headers, text) = send(addr, "POST", &body);
    assert!(headers.contains("\r\nretry-after: 1"));
    failed(
        (status, serde_json::from_str(&text).unwrap()),
        429,
        "rate_limited",
    );
    let options = Some(r#"{"mode":"transcribe"}"#);
    let (status, _) =
        super::dictate::post(addr, &super::dictate::form(Some(&wav(&pcm, 1)), options));
    assert_eq!(status, 429);
    for stream in held {
        reply(stream, 200, r#"{"text":"ok","language":"en"}"#);
    }
    for client in clients {
        assert_eq!(client.join().unwrap(), (200, json!({"text":"ok"})));
    }
}

// Silero's test signal (a tone it scores as speech in 32 ms chunks 4 to
// 11), then quiet up to 11 s. `count` of these make `count` utterances.
fn utterances(count: usize) -> Vec<u8> {
    let mut one = super::silero::signal(16);
    one.resize(344 * 1024, 0);
    one.repeat(count)
}

/// The next speech request, however long the cutting took: its connection
/// and the length of its PCM.
fn piece(stub: &TcpListener) -> (TcpStream, usize) {
    let end = Instant::now() + SLOW;
    let stream = loop {
        match stub.accept() {
            Ok((stream, _)) => break stream,
            Err(e) if e.kind() == ErrorKind::WouldBlock && Instant::now() < end => {
                sleep(Duration::from_millis(5))
            }
            _ => panic!("no speech request"),
        }
    };
    stream.set_nonblocking(false).unwrap();
    deadlines(&stream);
    let (stream, body) = read_request(stream, "POST", "/v1/audio/transcriptions", 2 << 20);
    let wav = body.windows(4).position(|w| w == b"RIFF").unwrap();
    let size = u32::from_le_bytes(body[wav + 40..wav + 44].try_into().unwrap());
    (stream, size as usize)
}

fn long(seconds: &str) -> Polish {
    Polish::with(|cmd| {
        cmd.env("OPENVOICE_MAX_AUDIO_SECONDS", seconds);
    })
}

// The three pieces of `utterances(3)`: cut in the middle of the two pauses.
const PIECES: [usize; 3] = [184_832, 353_280, 518_656];

/// The three speech requests of `utterances(3)`, in the recording's order.
fn three(stub: &TcpListener) -> Vec<TcpStream> {
    let mut pending: Vec<_> = (0..3).map(|_| piece(stub)).collect();
    pending.sort_by_key(|(_, size)| *size);
    let sizes: Vec<_> = pending.iter().map(|(_, size)| *size).collect();
    assert_eq!(sizes, PIECES, "nothing is dropped: they sum to the upload");
    pending.into_iter().map(|(stream, _)| stream).collect()
}

fn heard(stream: TcpStream, text: &str) {
    reply(
        stream,
        200,
        &json!({"text":text,"language":"en"}).to_string(),
    );
}

// Over 20 s: Silero's pauses cut it, the pieces are recognized at once, and
// fillers go by rule, without the clean-up model.
#[test]
fn a_long_recording_is_cut_at_pauses_and_cleaned_without_the_model() {
    let polish = long("60");
    let pcm = utterances(3);
    assert_eq!(pcm.len(), PIECES.iter().sum::<usize>());
    let client = posting(
        polish.host.addr,
        form(Some(&wav(&pcm, 1)), &[("model", "any")]),
    );
    let mut pending = three(&polish.host.stub);
    // Answered last piece first: the text keeps the recording's order.
    heard(pending.pop().unwrap(), "third, um, piece");
    heard(pending.pop().unwrap(), "Um second");
    heard(pending.pop().unwrap(), "um first");
    assert_eq!(
        client.join().unwrap(),
        (200, json!({"text":"first second third piece"}))
    );
    polish.no_extra_calls();
}

// A piece goes to the clean-up model only when polish mode would send it:
// a spoken correction or a repeat, as in dictation.
#[test]
fn a_long_recording_still_resolves_corrections_and_repeats() {
    let polish = long("60");
    let client = posting(
        polish.host.addr,
        form(Some(&wav(&utterances(3), 1)), &[("model", "any")]),
    );
    let mut pending = three(&polish.host.stub).into_iter();
    heard(pending.next().unwrap(), "um meet at 3 pm, no, 4 pm");
    reply(
        polish.pending("meet at 3 pm, no, 4 pm"),
        200,
        &completion("Meet at 4 pm.", "stop"),
    );
    heard(pending.next().unwrap(), "I I think so");
    reply(
        polish.pending("I I think so"),
        200,
        &completion("I think so.", "stop"),
    );
    heard(pending.next().unwrap(), "um hi there");
    assert_eq!(
        client.join().unwrap(),
        (200, json!({"text":"Meet at 4 pm. I think so. hi there"}))
    );
    polish.no_extra_calls();
}

// A long plain transcript is one request, as Python: only clean-up is cut.
#[test]
fn a_long_plain_transcript_is_not_cut() {
    let polish = long("60");
    let pcm = utterances(3);
    let client = posting(
        polish.host.addr,
        form(Some(&wav(&pcm, 1)), &[("model", "transcribe")]),
    );
    let (stream, size) = piece(&polish.host.stub);
    assert_eq!(size, pcm.len());
    heard(stream, "um all of it");
    assert_eq!(
        client.join().unwrap(),
        (200, json!({"text":"um all of it"}))
    );
    polish.no_extra_calls();
}

// At most three pieces run at once, and when one fails the rest are
// cancelled before the response.
#[test]
fn a_failed_piece_cancels_the_others() {
    let polish = long("120");
    let client = posting(
        polish.host.addr,
        form(Some(&wav(&utterances(5), 1)), &[("model", "any")]),
    );
    let stub = &polish.host.stub;
    let mut pending: Vec<_> = (0..3).map(|_| piece(stub).0).collect();
    sleep(Duration::from_millis(300));
    assert_eq!(stub.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    reply(pending.pop().unwrap(), 500, "{}");
    failed(client.join().unwrap(), 502, "asr_failed");
    dropped(pending);
    polish.no_extra_calls();
}

/// The host dropped these speech requests instead of waiting for them.
fn dropped(pending: Vec<TcpStream>) {
    for mut stream in pending {
        stream
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        assert_eq!(stream.read(&mut [0]).unwrap(), 0);
    }
}

#[test]
fn a_client_that_leaves_cancels_its_pieces() {
    let polish = long("120");
    let body = form(Some(&wav(&utterances(5), 1)), &[("model", "any")]);
    let client = sent(polish.host.addr, "POST", &body);
    let pending: Vec<_> = (0..3).map(|_| piece(&polish.host.stub).0).collect();
    drop(client);
    dropped(pending);
    polish.no_extra_calls();
}
