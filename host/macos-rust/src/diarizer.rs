// Speaker labels, a Labs feature (meetings, in Listen), as Python's diarizer.py:
// Nemotron-3-Diarization through the NeMo-Speech.cpp C library, loaded at
// run time from OPENVOICE_DIAR_LIB, with the checkpoint OPENVOICE_DIAR_MODEL
// (SHA-256 checked). Neither is bundled.
//
// The diarizer hears the whole session: all of its audio goes into one
// stream, and a sentence's label is read from the speakers found over that
// sentence's time. Labels trail the audio by 0.1-1.1 s, so a label is ready
// about when the end-of-sentence pause is over; a sentence waits for it at
// most WAIT. Speakers are S1..S8 in order of appearance. Labels are advisory
// and never authorise anything.
use crate::listen::INTERNAL;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    io::Read,
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};
use tokio::{sync::oneshot, time::Instant};

pub const MODEL_ID: &str = "nemotron-3-diarization-q8_0";
const MODEL_SHA256: &str = "08456d9e22cd9a323c0364d98375f3746d6e68507ebb705cd46438c534c7a3a1";
// The longest a sentence waits for its label: the measured lag at most
// 1.12 s, plus one 0.16 s model step.
pub const WAIT: Duration = Duration::from_millis(1500);
// Someone else counts as "also speaking" after this much talk inside the
// sentence, and this share of it.
const ALSO_S: f64 = 0.3;
const ALSO_SHARE: f64 = 0.15;
// As Python: labelling jobs in flight, across sessions, at most the
// session limit.
const JOBS: usize = 4;
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
// At most 30 s of a session's audio waits for its diarizer. Unlike Python,
// whose queue has no bound: past it the session goes on without labels.
// Audio is never dropped mid-stream, since a label's span assumes every
// byte before it was heard.
const MAX_QUEUED: usize = 30 * 32000;

enum Source {
    Library {
        lib: PathBuf,
        model: PathBuf,
    },
    /// Tests: each 32 ms is one voice, its first sample's sign: positive
    /// for S1, negative for S2, zero for silence.
    Fake(Fake),
    /// Tests: the library cannot be opened.
    Broken,
}

#[derive(Clone, Copy, PartialEq)]
enum Fake {
    Quick,
    /// Never answers.
    Stuck,
    /// Takes 0.2 s for each piece of audio.
    Slow,
}

static SOURCE: OnceLock<Option<Source>> = OnceLock::new();

/// Read at start-up, as Python's `labels_on`: OPENVOICE_LABS=1 and both
/// files there.
pub fn configure() {
    let labs = std::env::var_os("OPENVOICE_LABS").is_some_and(|v| v == "1");
    let file = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_file())
    };
    let source = match std::env::var("OPENVOICE_EXPERIMENTAL_SPEAKERS").as_deref() {
        Ok("fake") => Some(Source::Fake(Fake::Quick)),
        Ok("stuck") => Some(Source::Fake(Fake::Stuck)),
        Ok("slow") => Some(Source::Fake(Fake::Slow)),
        Ok("broken") => Some(Source::Broken),
        _ => file("OPENVOICE_DIAR_LIB")
            .zip(file("OPENVOICE_DIAR_MODEL"))
            .map(|(lib, model)| Source::Library { lib, model }),
    };
    let _ = SOURCE.set(source.filter(|_| labs));
}

/// Whether a session may ask for labels.
pub fn available() -> bool {
    SOURCE.get().is_some_and(Option::is_some)
}

/// Python's `pick`: the label for [start, end) from (begin, end, speaker)
/// segments: who spoke most, and who else spoke enough.
pub fn pick(segments: &[(f64, f64, i32)], start: f64, end: f64) -> Option<Value> {
    // In order of first talk, as Python's dict: a tie goes to the first.
    let mut talk: Vec<(i32, f64)> = Vec::new();
    for &(a, b, s) in segments {
        let overlap = b.min(end) - a.max(start);
        if overlap > 0.0 {
            match talk.iter_mut().find(|t| t.0 == s) {
                Some(t) => t.1 += overlap,
                None => talk.push((s, overlap)),
            }
        }
    }
    let (main, most) = talk
        .iter()
        .copied()
        .reduce(|best, t| if t.1 > best.1 { t } else { best })?;
    let total = talk.iter().fold(0.0, |sum, t| sum + t.1);
    // Python's round(x, 3): the nearest 3-decimal number to x exactly.
    let score: f64 = format!("{:.3}", most / total).parse().ok()?;
    let mut label = json!({"id": format!("S{main}"), "score": score});
    let floor = ALSO_S.max(ALSO_SHARE * (end - start));
    let mut also: Vec<i32> = talk
        .iter()
        .filter(|t| t.0 != main && t.1 >= floor)
        .map(|t| t.0)
        .collect();
    also.sort_unstable();
    if !also.is_empty() {
        let also: Vec<String> = also.iter().map(|s| format!("S{s}")).collect();
        label["also"] = json!(also);
    }
    Some(label)
}

#[repr(C)]
struct Config {
    size: usize,
    model_path: *const c_char,
    gpu: i32,
    preset: *const c_char,
    chunk_frames: i32,
    right_context_frames: i32,
    left_context_frames: i32,
    fifo_frames: i32,
    spkcache_frames: i32,
    update_period_frames: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Segment {
    start_time: f64,
    end_time: f64,
    speaker: i32,
}

type Stream = *mut c_void;

/// One loaded diarizer, shared by sessions and kept for the host's life,
/// as Python's cached `_load`. The library serialises compute internally.
struct Model {
    _lib: libloading::Library,
    handle: *mut c_void,
    seconds_per_frame: f64,
    open: unsafe extern "C" fn(*mut c_void, *mut Stream) -> i32,
    push: unsafe extern "C" fn(Stream, *const f32, usize, i32) -> i32,
    close: unsafe extern "C" fn(Stream),
    frames: unsafe extern "C" fn(Stream) -> i64,
    segments: unsafe extern "C" fn(Stream, *const c_void, *mut Segment, usize, *mut usize) -> i32,
    error: unsafe extern "C" fn() -> *const c_char,
}

// The model handle is used from session threads; the library allows that.
unsafe impl Send for Model {}
unsafe impl Sync for Model {}

impl Model {
    fn check(&self, status: i32) -> Result<(), String> {
        if status == 0 {
            return Ok(());
        }
        // SAFETY: the library's last error is a C string or null.
        let message = unsafe { (self.error)() };
        let message = if message.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(message) }
                .to_string_lossy()
                .into_owned()
        };
        Err(format!("diarizer: {message}"))
    }

    fn load(lib: &PathBuf, checkpoint: &PathBuf) -> Result<Self, String> {
        let mut digest = Sha256::new();
        let mut file = std::fs::File::open(checkpoint).map_err(|e| e.to_string())?;
        let mut block = vec![0; 1 << 20];
        loop {
            let n = file.read(&mut block).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            digest.update(&block[..n]);
        }
        let hex: String = digest
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if hex != MODEL_SHA256 {
            return Err(MISMATCH.into());
        }
        let path =
            CString::new(checkpoint.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
        // SAFETY: the NeMo-Speech.cpp C library, whose ABI the types here
        // follow (include/nemo_speech/diar.h, v0.3.1).
        unsafe {
            let library = libloading::Library::new(lib).map_err(|e| e.to_string())?;
            macro_rules! symbol {
                ($name:literal) => {
                    *library.get($name).map_err(|e| e.to_string())?
                };
            }
            let create: unsafe extern "C" fn(*const Config, *mut *mut c_void) -> i32 =
                symbol!(b"nemo_speech_diar_create\0");
            let per_frame: unsafe extern "C" fn(*mut c_void) -> f64 =
                symbol!(b"nemo_speech_diar_seconds_per_frame\0");
            let mut model = Model {
                handle: std::ptr::null_mut(),
                seconds_per_frame: 0.0,
                open: symbol!(b"nemo_speech_diar_stream_open\0"),
                push: symbol!(b"nemo_speech_diar_stream_push_f32\0"),
                close: symbol!(b"nemo_speech_diar_stream_close\0"),
                frames: symbol!(b"nemo_speech_diar_frame_count\0"),
                segments: symbol!(b"nemo_speech_diar_segments\0"),
                error: symbol!(b"nemo_speech_asr_last_error\0"),
                _lib: library,
            };
            // As Python: the CPU, the model's own preset, its left context.
            let config = Config {
                size: size_of::<Config>(),
                model_path: path.as_ptr(),
                gpu: -1,
                preset: std::ptr::null(),
                chunk_frames: 0,
                right_context_frames: 0,
                left_context_frames: -1,
                fifo_frames: 0,
                spkcache_frames: 0,
                update_period_frames: 0,
            };
            let status = create(&config, &mut model.handle);
            model.check(status)?;
            model.seconds_per_frame = per_frame(model.handle);
            Ok(model)
        }
    }

    /// The speakers found so far, as (start, end, speaker) in seconds.
    fn segments(&self, stream: Stream) -> Result<Vec<(f64, f64, i32)>, String> {
        let mut n = 0;
        // SAFETY: the two-call pattern of nemo_speech_diar_segments.
        unsafe {
            self.check((self.segments)(
                stream,
                std::ptr::null(),
                std::ptr::null_mut(),
                0,
                &mut n,
            ))?;
            let mut out = vec![Segment::default(); n.max(1)];
            self.check((self.segments)(
                stream,
                std::ptr::null(),
                out.as_mut_ptr(),
                n,
                &mut n,
            ))?;
            out.truncate(n);
            Ok(out
                .iter()
                .map(|s| (s.start_time, s.end_time, s.speaker))
                .collect())
        }
    }
}

const MISMATCH: &str = "Diarization checkpoint does not match the measured model";

/// The model, loaded once: a failed load is tried again by the next session,
/// as Python's lru_cache keeps only a result.
fn model(lib: &PathBuf, checkpoint: &PathBuf) -> Result<&'static Model, String> {
    static LOADED: Mutex<Option<&'static Model>> = Mutex::new(None);
    let mut loaded = LOADED.lock().unwrap();
    if let Some(model) = *loaded {
        return Ok(model);
    }
    let model: &'static Model = Box::leak(Box::new(Model::load(lib, checkpoint)?));
    *loaded = Some(model);
    Ok(model)
}

enum Job {
    Audio(Vec<u8>),
    Label {
        span: (f64, f64),
        asked: Instant,
        reply: oneshot::Sender<Option<Value>>,
        _slot: Slot,
    },
}

/// One labelling job in flight; it ends when the session's thread answers
/// it or drops it.
struct Slot;

impl Slot {
    fn take() -> Option<Self> {
        IN_FLIGHT
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < JOBS).then_some(n + 1)
            })
            .ok()
            .map(|_| Slot)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
    }
}

/// One listen session's diarizer stream, on its own thread: the C stream is
/// single-threaded by contract. It closes when the session drops this.
pub struct Labeller {
    jobs: mpsc::Sender<Job>,
    state: Arc<State>,
}

/// Shared by a session and its diarizer thread.
#[derive(Default)]
struct State {
    /// The thread has stopped, or the session gave up on it.
    dead: AtomicBool,
    /// Bytes of audio sent and not yet heard.
    queued: AtomicUsize,
}

impl Labeller {
    /// Python's speaker_factory. `Err`: the session's error code.
    pub async fn open() -> Result<Self, &'static str> {
        let (jobs, receive) = mpsc::channel();
        let state = Arc::new(State::default());
        let shared = state.clone();
        match SOURCE.get().and_then(Option::as_ref) {
            None => return Err("unsupported_option"),
            Some(Source::Broken) => return Err(INTERNAL),
            Some(Source::Fake(fake)) => {
                let fake = *fake;
                std::thread::spawn(move || {
                    run(
                        Backend::Fake {
                            fake,
                            voices: Vec::new(),
                            tail: Vec::new(),
                        },
                        receive,
                        shared,
                    )
                });
            }
            Some(Source::Library {
                lib,
                model: checkpoint,
            }) => {
                let (lib, checkpoint) = (lib.clone(), checkpoint.clone());
                let opened = tokio::task::spawn_blocking(move || -> Result<_, String> {
                    let model = model(&lib, &checkpoint)?;
                    let mut stream: Stream = std::ptr::null_mut();
                    // SAFETY: the model outlives every stream.
                    model.check(unsafe { (model.open)(model.handle, &mut stream) })?;
                    Ok(Backend::Library {
                        model,
                        stream: Opened(stream),
                    })
                })
                .await
                .map_err(|_| INTERNAL)?;
                let backend = opened.map_err(|e| {
                    eprintln!("Speaker labels unavailable: {e}");
                    // As Python, which reads a ValueError as an invalid request.
                    if e == MISMATCH {
                        "bad_request"
                    } else {
                        INTERNAL
                    }
                })?;
                std::thread::spawn(move || run(backend, receive, shared));
            }
        }
        Ok(Self { jobs, state })
    }

    /// Every piece of the session's audio, silence included. Past
    /// MAX_QUEUED waiting, the labeller stops for the rest of the session.
    pub fn feed(&self, pcm: &[u8]) {
        // Nobody reads the queue once the thread has died.
        if self.state.dead.load(Ordering::Acquire) {
            return;
        }
        let queued = self.state.queued.fetch_add(pcm.len(), Ordering::AcqRel) + pcm.len();
        if queued > MAX_QUEUED {
            self.state.dead.store(true, Ordering::Release);
            return;
        }
        let _ = self.jobs.send(Job::Audio(pcm.to_vec()));
    }

    /// Whether it has stopped, so `label` will not answer again. It also
    /// gives `None` when too many labels are waited for.
    pub fn stopped(&self) -> bool {
        self.state.dead.load(Ordering::Acquire)
    }

    /// Labels the sentence spoken over `span` (session seconds), while it is
    /// transcribed. `None` when the labeller has stopped or is busy.
    pub fn label(&self, span: (f64, f64)) -> Option<Pending> {
        if self.state.dead.load(Ordering::Acquire) {
            return None;
        }
        let slot = Slot::take()?;
        let (reply, receive) = oneshot::channel();
        let asked = Instant::now();
        self.jobs
            .send(Job::Label {
                span,
                asked,
                reply,
                _slot: slot,
            })
            .ok()?;
        Some(Pending::Waiting { receive, asked })
    }
}

/// A sentence's label, asked for when it ended.
pub enum Pending {
    Waiting {
        receive: oneshot::Receiver<Option<Value>>,
        asked: Instant,
    },
    Ready(Option<Value>),
}

impl Pending {
    /// Python's `speaker_fields`: the label, waited for at most WAIT plus a
    /// little from now, and WAIT plus 0.5 s from when it was asked; a late
    /// or failed label is left out.
    pub async fn get(&mut self) -> Option<Value> {
        if let Pending::Waiting { receive, asked } = self {
            let until = (Instant::now() + WAIT + Duration::from_millis(45))
                .min(*asked + WAIT + Duration::from_millis(500));
            let label = tokio::time::timeout_at(until, receive)
                .await
                .ok()
                .and_then(Result::ok)
                .flatten();
            *self = Pending::Ready(label);
        }
        match self {
            Pending::Ready(label) => label.clone(),
            Pending::Waiting { .. } => None,
        }
    }
}

struct Opened(Stream);
// SAFETY: a stream is used by one thread at a time: opened, then handed to
// the session's thread for good.
unsafe impl Send for Opened {}

enum Backend {
    Library {
        model: &'static Model,
        stream: Opened,
    },
    Fake {
        fake: Fake,
        voices: Vec<i16>,
        tail: Vec<u8>,
    },
}

impl Backend {
    fn push(&mut self, pcm: &[u8]) -> Result<(), String> {
        match self {
            Backend::Library { model, stream } => {
                let samples: Vec<f32> = pcm
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0)
                    .collect();
                // SAFETY: a live stream and the samples' own length.
                model.check(unsafe {
                    (model.push)(stream.0, samples.as_ptr(), samples.len(), 16000)
                })
            }
            Backend::Fake { fake, voices, tail } => {
                if *fake == Fake::Slow {
                    std::thread::sleep(Duration::from_millis(200));
                }
                tail.extend_from_slice(pcm);
                let whole = tail.len() / 1024 * 1024;
                voices.extend(
                    tail[..whole]
                        .chunks(1024)
                        .map(|c| i16::from_le_bytes([c[0], c[1]]).signum()),
                );
                tail.drain(..whole);
                Ok(())
            }
        }
    }

    /// Seconds of audio labelled so far.
    fn labelled(&self) -> f64 {
        match self {
            // SAFETY: a live stream.
            Backend::Library { model, stream } => {
                (unsafe { (model.frames)(stream.0) }) as f64 * model.seconds_per_frame
            }
            Backend::Fake {
                fake: Fake::Stuck, ..
            } => 0.0,
            Backend::Fake { voices, .. } => voices.len() as f64 * 0.032,
        }
    }

    fn segments(&self) -> Result<Vec<(f64, f64, i32)>, String> {
        match self {
            Backend::Library { model, stream } => model.segments(stream.0),
            Backend::Fake { voices, .. } => Ok(voices
                .iter()
                .enumerate()
                .filter(|(_, v)| **v != 0)
                .map(|(i, v)| {
                    (
                        i as f64 * 0.032,
                        (i + 1) as f64 * 0.032,
                        if *v > 0 { 1 } else { 2 },
                    )
                })
                .collect()),
        }
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        if let Backend::Library { model, stream } = self {
            // SAFETY: closed once, by its own thread.
            unsafe { (model.close)(stream.0) }
        }
    }
}

/// Python's `DiarSession._run`: audio in, labels out once the stream has
/// labelled a sentence's end or it has waited WAIT. A library error stops
/// it; the session's sentences then go without labels.
fn run(mut backend: Backend, jobs: mpsc::Receiver<Job>, state: Arc<State>) {
    // (span, asked, where the label goes, its slot)
    type Waiting = ((f64, f64), Instant, oneshot::Sender<Option<Value>>, Slot);
    let mut pending: Vec<Waiting> = Vec::new();
    let stuck = matches!(
        backend,
        Backend::Fake {
            fake: Fake::Stuck,
            ..
        }
    );
    let result = (|| -> Result<(), String> {
        loop {
            // The session gave up on it (too much audio waiting).
            if state.dead.load(Ordering::Acquire) {
                return Ok(());
            }
            match jobs.recv_timeout(Duration::from_millis(50)) {
                Ok(Job::Audio(pcm)) => {
                    backend.push(&pcm)?;
                    state.queued.fetch_sub(pcm.len(), Ordering::AcqRel);
                }
                Ok(Job::Label {
                    span,
                    asked,
                    reply,
                    _slot,
                }) => pending.push((span, asked, reply, _slot)),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            }
            if pending.is_empty() || stuck {
                continue;
            }
            let labelled = backend.labelled();
            let now = Instant::now();
            let mut segments = None;
            let mut keep = Vec::new();
            for job in pending.drain(..) {
                let (span, asked, ..) = &job;
                if labelled >= span.1 || now - *asked >= WAIT {
                    if segments.is_none() {
                        segments = Some(backend.segments()?);
                    }
                    let label = pick(segments.as_deref().unwrap_or_default(), span.0, span.1);
                    let _ = job.2.send(label);
                } else {
                    keep.push(job);
                }
            }
            pending = keep;
        }
    })();
    if let Err(e) = result {
        eprintln!("Speaker labels stopped: {e}");
    }
    // Frees the audio queued and every sentence still waiting.
    state.dead.store(true, Ordering::Release);
    drop(pending);
    while jobs.try_recv().is_ok() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Python's `pick` on the same segments (tests/fixtures/speakers-parity.json).
    #[test]
    fn picks_match_python() {
        let all: Value =
            serde_json::from_str(include_str!("../tests/fixtures/speakers-parity.json")).unwrap();
        for case in all["pick"].as_array().unwrap() {
            let segments: Vec<(f64, f64, i32)> =
                serde_json::from_value(case["segments"].clone()).unwrap();
            let (start, end) = (
                case["start"].as_f64().unwrap(),
                case["end"].as_f64().unwrap(),
            );
            assert_eq!(
                pick(&segments, start, end).unwrap_or(Value::Null),
                case["label"],
                "{case}"
            );
        }
    }
}
