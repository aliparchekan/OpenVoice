// Durable jobs (docs/subsystems/durable-jobs.md): a long WAV recording,
// worked through one piece of about 30 s at a time, so a restart loses at
// most the piece in flight. The folder layout, job.json, cutting and
// joining follow host/jobs/__init__.py.
use crate::{
    dictate::{self, fail},
    listen::{self, Failure, Mode, Waiter},
    worker::Worker,
};
use axum::{
    Json,
    extract::Request,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{Semaphore, mpsc},
    task::AbortHandle,
};

const RATE: usize = 16000;
// Cuts fall in the quietest 100 ms frame within 5 s of every 30 s.
const FRAME: usize = 1600;
const PIECE_S: usize = 30;
const SLACK_S: usize = 5;
// A model server still starting (503) is tried every 5 s for 10 minutes.
const WARM_RETRY: Duration = Duration::from_secs(5);
const WARM_TRIES: usize = 120;
// Ten times the dictate upload time, as in Python.
const UPLOAD: Duration = Duration::from_secs(600);
pub const MAX_SECONDS: usize = 14400;

/// Where to cut 16 kHz PCM16 into pieces, in samples.
fn cuts(pcm: &[u8]) -> Vec<usize> {
    let samples = pcm.len() / 2;
    // Loudness of the 100 ms frame starting at sample `start`.
    let level = |start: usize| -> i64 {
        pcm[2 * start..2 * (start + FRAME)]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|s| i64::from(i16::from_le_bytes(*s)).abs())
            .sum()
    };
    let (mut out, mut at) = (Vec::new(), 0);
    while samples - at > (PIECE_S + SLACK_S) * RATE {
        let lo = at + (PIECE_S - SLACK_S) * RATE;
        let frames = 2 * SLACK_S * RATE / FRAME;
        // Frames count from `lo`, as Python reshapes the window. Ties go
        // to the first, like argmin.
        let quietest = (0..frames)
            .min_by_key(|&f| (level(lo + f * FRAME), f))
            .unwrap_or(0);
        at = lo + quietest * FRAME + FRAME / 2;
        out.push(at);
    }
    out
}

fn cjk(c: char) -> bool {
    matches!(c, '\u{3000}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}' | '\u{ff00}'..='\u{ffef}')
}

/// The pieces' text as one: a space between words, none next to CJK.
pub(crate) fn joined<'a>(texts: impl Iterator<Item = &'a str>) -> String {
    let mut out = String::new();
    for text in texts.map(str::trim).filter(|t| !t.is_empty()) {
        let close = out.chars().next_back().is_none_or(cjk) || text.starts_with(cjk);
        if !close {
            out.push(' ');
        }
        out.push_str(text);
    }
    out
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn new_id() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

struct Job {
    id: String,
    status: String,
    created: f64,
    options: Value,
    bounds: Vec<usize>,
    pieces: Vec<(String, String)>,
    error: Option<String>,
}

impl Job {
    fn parse(value: &Value) -> Option<Self> {
        let bounds: Vec<usize> = value["bounds"]
            .as_array()?
            .iter()
            .map(|b| b.as_u64().map(|b| b as usize))
            .collect::<Option<_>>()?;
        let pieces: Vec<(String, String)> = value["pieces"]
            .as_array()?
            .iter()
            .map(|p| {
                Some((
                    p["raw"].as_str()?.to_owned(),
                    p["text"].as_str()?.to_owned(),
                ))
            })
            .collect::<Option<_>>()?;
        let ordered = bounds.first() == Some(&0) && bounds.windows(2).all(|w| w[0] < w[1]);
        (ordered && pieces.len() < bounds.len()).then_some(())?;
        Some(Self {
            id: value["id"].as_str().filter(|id| valid_id(id))?.to_owned(),
            status: value["status"].as_str()?.to_owned(),
            created: value["created"].as_f64()?,
            options: value["options"].clone(),
            bounds,
            pieces,
            error: value["error"].as_str().map(str::to_owned),
        })
    }

    fn json(&self) -> Value {
        json!({
            "id": self.id, "status": self.status, "created": self.created,
            "options": self.options, "bounds": self.bounds,
            "pieces": self.pieces.iter().map(|(raw, text)| json!({"raw":raw,"text":text})).collect::<Vec<_>>(),
            "error": self.error,
        })
    }

    /// The job as the routes show it.
    fn view(&self) -> Value {
        let done = self.bounds[self.pieces.len()];
        json!({
            "id": self.id, "status": self.status, "created": self.created,
            "mode": self.options.get("mode").cloned().unwrap_or(json!("polish")),
            "progress": {"done_ms": done / 16, "total_ms": self.bounds.last().copied().unwrap_or(0) / 16},
            "raw": joined(self.pieces.iter().map(|p| p.0.as_str())),
            "text": joined(self.pieces.iter().map(|p| p.1.as_str())),
            "error": self.error,
        })
    }

    fn active(&self) -> bool {
        matches!(self.status.as_str(), "queued" | "running")
    }
}

/// The jobs on disk in `dir` (folders 0700, files 0600).
struct Store {
    dir: PathBuf,
}

impl Store {
    fn write(path: PathBuf, data: &[u8]) -> io::Result<()> {
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?
            .write_all(data)
    }

    fn load(&self, id: &str) -> Option<Job> {
        if !valid_id(id) {
            return None;
        }
        let data = fs::read(self.dir.join(id).join("job.json")).ok()?;
        Job::parse(&serde_json::from_slice(&data).ok()?).filter(|job| job.id == id)
    }

    fn all(&self) -> Vec<Job> {
        let mut jobs: Vec<Job> = fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| self.load(entry.file_name().to_str()?))
            .collect();
        jobs.sort_by(|a, b| {
            a.created
                .total_cmp(&b.created)
                .then_with(|| a.id.cmp(&b.id))
        });
        jobs
    }

    /// Written whole, then renamed over the old one: a crash leaves one or
    /// the other, never half.
    fn save(&self, job: &Job) -> io::Result<()> {
        let folder = self.dir.join(&job.id);
        Self::write(folder.join("job.tmp"), job.json().to_string().as_bytes())?;
        fs::rename(folder.join("job.tmp"), folder.join("job.json"))
    }

    fn create(&self, pcm: &[u8], options: Value) -> io::Result<Job> {
        let created = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs_f64();
        let job = Job {
            id: new_id()?,
            status: "queued".into(),
            created,
            options,
            bounds: [vec![0], cuts(pcm), vec![pcm.len() / 2]].concat(),
            pieces: Vec::new(),
            error: None,
        };
        fs::DirBuilder::new()
            .mode(0o700)
            .create(self.dir.join(&job.id))?;
        Self::write(self.dir.join(&job.id).join("audio.pcm"), pcm)?;
        self.save(&job)?;
        Ok(job)
    }

    fn audio(&self, job: &Job, piece: usize) -> io::Result<Vec<u8>> {
        let (start, end) = (job.bounds[piece], job.bounds[piece + 1]);
        let mut file = fs::File::open(self.dir.join(&job.id).join("audio.pcm"))?;
        file.seek(SeekFrom::Start(2 * start as u64))?;
        let mut pcm = vec![0; 2 * (end - start)];
        file.read_exact(&mut pcm)?;
        Ok(pcm)
    }

    /// Done, failed or cancelled. Only a failed job keeps its audio, to retry.
    /// An error means the disk may still hold the old status or the audio.
    fn end(&self, job: &mut Job, status: &str, error: Option<&str>) -> io::Result<()> {
        job.status = status.into();
        job.error = error.map(str::to_owned);
        self.save(job)?;
        if status == "failed" {
            return Ok(());
        }
        match fs::remove_file(self.dir.join(&job.id).join("audio.pcm")) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    fn delete(&self, id: &str) {
        let _ = fs::remove_dir_all(self.dir.join(id));
    }
}

struct Inner {
    store: Store,
    worker: Worker,
    max_seconds: usize,
    queue: mpsc::UnboundedSender<String>,
    running: Mutex<HashMap<String, AbortHandle>>,
    // One upload at a time: a job's recording is held in memory once.
    uploads: Semaphore,
}

/// The /v1/jobs routes. `None` when jobs are off.
#[derive(Clone)]
pub struct Jobs(Option<Arc<Inner>>);

impl Jobs {
    pub fn off() -> Self {
        Self(None)
    }

    /// Opens `data/jobs`, queues what a restart interrupted, oldest first,
    /// and starts the worker. Needs a running Tokio runtime.
    pub fn start(data: PathBuf, max_seconds: usize, worker: Worker) -> io::Result<Self> {
        let dir = data.join("jobs");
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&dir)?;
        let (queue, rx) = mpsc::unbounded_channel();
        let inner = Arc::new(Inner {
            store: Store { dir },
            worker,
            max_seconds,
            queue,
            running: Mutex::default(),
            uploads: Semaphore::new(1),
        });
        for job in inner.store.all().into_iter().filter(Job::active) {
            let _ = inner.queue.send(job.id);
        }
        tokio::spawn(work(inner.clone(), rx));
        Ok(Self(Some(inner)))
    }

    pub fn capabilities(&self) -> Value {
        match &self.0 {
            None => json!({"enabled": false}),
            Some(inner) => {
                let mut modes = vec!["transcribe"];
                if inner.worker.can_polish() {
                    modes.push("polish");
                }
                if inner.worker.can_translate() {
                    modes.push("translate");
                }
                json!({"enabled": true, "modes": modes, "max_seconds": inner.max_seconds})
            }
        }
    }

    fn on(&self) -> Result<&Arc<Inner>, Response> {
        self.0.as_ref().ok_or_else(|| {
            fail(
                StatusCode::CONFLICT,
                "jobs_off",
                "Jobs are off: set OPENVOICE_JOBS=1.",
            )
        })
    }

    fn find(&self, id: &str) -> Result<(&Arc<Inner>, Job), Response> {
        let inner = self.on()?;
        let job = inner
            .store
            .load(id)
            .ok_or_else(|| fail(StatusCode::NOT_FOUND, "not_found", "No job with that id."))?;
        Ok((inner, job))
    }

    /// `slots`: the four request slots /v1/dictate takes from.
    pub async fn create(self, req: Request, slots: Arc<Semaphore>) -> Response {
        let inner = match self.on() {
            Ok(inner) => inner.clone(),
            Err(response) => return response,
        };
        let Ok(_permit) = inner.uploads.try_acquire() else {
            // As /v1/dictate and docs/reference.md: 429 carries Retry-After.
            let mut response = fail(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "Another upload is running.",
            );
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, header::HeaderValue::from_static("1"));
            return response;
        };
        match accept(&inner, req, &slots).await {
            Ok(job) => (StatusCode::ACCEPTED, Json(job)).into_response(),
            Err(response) => response,
        }
    }

    pub fn list(&self) -> Response {
        match self.on() {
            Ok(inner) => {
                let jobs: Vec<Value> = inner.store.all().iter().map(Job::view).collect();
                Json(json!({ "jobs": jobs })).into_response()
            }
            Err(response) => response,
        }
    }

    pub fn get(&self, id: &str) -> Response {
        match self.find(id) {
            Ok((_, job)) => Json(job.view()).into_response(),
            Err(response) => response,
        }
    }

    /// Stops the job where it is. The text of the pieces done is kept.
    pub async fn cancel(&self, id: &str) -> Response {
        let (inner, job) = match self.find(id) {
            Ok(found) => found,
            Err(response) => return response,
        };
        if !job.active() {
            return Json(job.view()).into_response();
        }
        stop(inner, id).await;
        // It may have finished while it was being stopped.
        let Some(mut job) = inner.store.load(id) else {
            return fail(StatusCode::NOT_FOUND, "not_found", "No job with that id.");
        };
        // Unsaved, the job would resume after a restart: never report that
        // as cancelled. The client can cancel again.
        if job.active() && inner.store.end(&mut job, "cancelled", None).is_err() {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "Could not save the job.",
            );
        }
        Json(job.view()).into_response()
    }

    /// Queues a failed job again, from its first piece not done.
    pub fn retry(&self, id: &str) -> Response {
        let (inner, mut job) = match self.find(id) {
            Ok(found) => found,
            Err(response) => return response,
        };
        if job.status != "failed" {
            return fail(
                StatusCode::CONFLICT,
                "not_failed",
                "Only a failed job can be retried.",
            );
        }
        job.status = "queued".into();
        job.error = None;
        if inner.store.save(&job).is_err() {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "Could not save the job.",
            );
        }
        let _ = inner.queue.send(job.id.clone());
        (StatusCode::ACCEPTED, Json(job.view())).into_response()
    }

    /// Stops the job if it runs, and deletes its folder, recording included.
    pub async fn delete(&self, id: &str) -> Response {
        let inner = match self.find(id) {
            Ok((inner, _)) => inner,
            Err(response) => return response,
        };
        stop(inner, id).await;
        inner.store.delete(id);
        StatusCode::NO_CONTENT.into_response()
    }
}

async fn accept(inner: &Arc<Inner>, req: Request, slots: &Semaphore) -> Result<Value, Response> {
    // As Python's `slot()`: reading the upload and decoding it (ffmpeg)
    // count against the request slots.
    let slot = slots.try_acquire().map_err(|_| dictate::busy())?;
    let max_pcm = inner.max_seconds * 32000;
    let (audio, given) = dictate::read_form(req, max_pcm, UPLOAD).await?;
    let options =
        listen::options(given.as_ref(), Some(&inner.worker)).map_err(dictate::option_error)?;
    if !matches!(
        options.mode,
        Mode::Transcribe | Mode::Polish | Mode::Translate { .. }
    ) {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "unsupported_option",
            "A job transcribes, cleans up or translates.",
        ));
    }
    let pcm = dictate::decode(audio.as_ref(), inner.max_seconds).await?;
    drop(slot);
    if pcm.is_empty() {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "bad_audio",
            "The audio is empty.",
        ));
    }
    let options = given.unwrap_or_else(|| json!({}));
    // Cutting and writing hours of audio stays off the session thread.
    let store = inner.clone();
    let job = tokio::task::spawn_blocking(move || store.store.create(&pcm, options))
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| {
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "Could not save the job.",
            )
        })?;
    let _ = inner.queue.send(job.id.clone());
    Ok(job.view())
}

/// Cancels the job's task, if it runs, and waits until it has stopped.
/// Its model request is dropped, not left to finish.
async fn stop(inner: &Inner, id: &str) {
    let handle = inner.running.lock().unwrap().get(id).cloned();
    if let Some(handle) = handle {
        handle.abort();
        while !handle.is_finished() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

/// One job at a time, oldest first. Jobs share the workers with sessions.
async fn work(inner: Arc<Inner>, mut queue: mpsc::UnboundedReceiver<String>) {
    while let Some(id) = queue.recv().await {
        // No await from load to registration, so no route sees a gap.
        let Some(mut job) = inner.store.load(&id).filter(Job::active) else {
            continue;
        };
        job.status = "running".into();
        if inner.store.save(&job).is_err() {
            continue;
        }
        let task = tokio::spawn(run(inner.clone(), job));
        inner
            .running
            .lock()
            .unwrap()
            .insert(id.clone(), task.abort_handle());
        // A cancelled task ends here. The route that cancelled it records why.
        let _ = task.await;
        inner.running.lock().unwrap().remove(&id);
    }
}

/// Each piece not done yet, as /v1/dictate would do it, saved after each.
async fn run(inner: Arc<Inner>, mut job: Job) -> io::Result<()> {
    let store = &inner.store;
    // Check the mode as creation does: a job stored with omitted options
    // (polish) must not resume as plain transcription if polish is gone.
    let Some(options) = listen::options(Some(&job.options), Some(&inner.worker))
        .ok()
        .filter(|o| {
            matches!(
                o.mode,
                Mode::Transcribe | Mode::Polish | Mode::Translate { .. }
            )
        })
    else {
        return store.end(
            &mut job,
            "failed",
            Some("Options are unsupported on this host."),
        );
    };
    for piece in job.pieces.len()..job.bounds.len() - 1 {
        let Ok(pcm) = store.audio(&job, piece) else {
            return store.end(&mut job, "failed", Some("The recording is missing."));
        };
        let mut tries = 0;
        let result = loop {
            let failure = match listen::process(
                &mut Waiter::Direct,
                &inner.worker,
                piece + 1,
                &pcm,
                &options,
            )
            .await
            {
                Ok(Ok(result)) => break result,
                Ok(Err(Failure::Recognition(code))) => code,
                Err(_) => return store.end(&mut job, "failed", Some("Host error.")),
            };
            tries += 1;
            if failure != "backend_unavailable" || tries == WARM_TRIES {
                let message = if failure == "backend_unavailable" {
                    "The speech model did not answer for 10 minutes."
                } else {
                    "The speech model returned an error."
                };
                return store.end(&mut job, "failed", Some(message));
            }
            tokio::time::sleep(WARM_RETRY).await;
        };
        let text = |key: &str| result[key].as_str().unwrap_or_default().to_owned();
        job.pieces.push((text("raw"), text("text")));
        if store.save(&job).is_err() {
            return store.end(&mut job, "failed", Some("Could not save the job."));
        }
    }
    store.end(&mut job, "done", None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(seconds: usize) -> Vec<u8> {
        [7000i16.to_le_bytes(), (-7000i16).to_le_bytes()]
            .concat()
            .repeat(seconds * RATE / 2)
    }

    #[test]
    fn cuts_match_python_at_the_quietest_frame_near_every_30_s() {
        let mut pcm = tone(45);
        pcm[29 * 32000..31 * 32000].fill(0);
        // Python's cuts() on this recording: [464800].
        assert_eq!(cuts(&pcm), [464_800]);
        assert!(cuts(&tone(35)).is_empty());
        // Uniform audio: the first frame of the window, every 25 s.
        assert_eq!(cuts(&tone(100)), [400_800, 801_600, 1_202_400]);
    }

    #[test]
    fn joins_with_spaces_except_next_to_cjk() {
        assert_eq!(joined([" one ", "", "two"].into_iter()), "one two");
        assert_eq!(
            joined(["你好", "world", "。再见"].into_iter()),
            "你好world。再见"
        );
        assert_eq!(joined(["a", "한국"].into_iter()), "a한국");
        assert_eq!(joined(std::iter::empty()), "");
    }

    #[test]
    fn store_round_trips_and_rejects_bad_ids_or_records() {
        let dir = std::env::temp_dir().join(format!("ov-jobs-{}", new_id().unwrap()));
        fs::create_dir(&dir).unwrap();
        let store = Store { dir: dir.clone() };
        let pcm = tone(2);
        let mut job = store.create(&pcm, json!({"mode":"transcribe"})).unwrap();
        assert!(valid_id(&job.id));
        assert_eq!(job.bounds, [0, 32000]);
        assert_eq!(store.audio(&job, 0).unwrap(), pcm);
        job.pieces.push(("raw".into(), "text".into()));
        store.save(&job).unwrap();
        let loaded = store.load(&job.id).unwrap();
        assert_eq!(
            loaded.view()["progress"],
            json!({"done_ms":2000,"total_ms":2000})
        );
        assert_eq!(loaded.view()["mode"], "transcribe");
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: PathBuf| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(dir.join(&job.id)), 0o700);
        assert_eq!(mode(dir.join(&job.id).join("job.json")), 0o600);
        store.end(&mut job, "done", None).unwrap();
        assert!(!dir.join(&job.id).join("audio.pcm").exists());
        assert!(store.load("../etc").is_none());
        assert!(store.load(&"A".repeat(32)).is_none());
        fs::write(dir.join(&job.id).join("job.json"), b"{\"id\":1}").unwrap();
        assert!(store.load(&job.id).is_none());
        assert!(store.all().is_empty());
        store.delete(&job.id);
        assert!(!dir.join(&job.id).exists());
        fs::remove_dir(dir).unwrap();
    }
}
