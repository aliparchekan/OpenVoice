// POST /v1/audio/transcriptions: dictation in the OpenAI speech-to-text
// shape, for apps that can only call that (a chat app's microphone button),
// as the Python host's route of the same name.
use crate::{
    dictate::{self, Dictate, bad},
    jobs,
    listen::{self, Mode, Options},
    polish, summary,
    worker::Worker,
};
use axum::{
    Json,
    body::Bytes,
    extract::Request,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::{sync::Semaphore, task::JoinSet};

/// A recording longer than this is cut at pauses into pieces.
const LONG: usize = 20 * 32000;
/// Pieces of one recording recognized at a time.
const PARALLEL: usize = 3;

/// The upload: its `file`, whether the plain transcript was asked for
/// (`model` is "transcribe") and whether the answer is bare text.
type Upload = (Bytes, bool, bool);

impl Dictate {
    pub async fn transcriptions(self, req: Request) -> Response {
        let Ok(_permit) = self.slots.try_acquire() else {
            return dictate::busy();
        };
        match self.transcribe(req).await {
            Ok((text, true)) => text.into_response(),
            Ok((text, false)) => Json(json!({"text": text})).into_response(),
            Err(response) => response,
        }
    }

    /// Dictation's clean text (polish mode with default options), or the
    /// plain transcript, and whether to answer with bare text.
    async fn transcribe(&self, req: Request) -> Result<(String, bool), Response> {
        let seconds = self.worker.as_ref().map_or(0, Worker::seconds);
        let (file, plain, as_text) =
            dictate::read_parts(req, seconds * 32000, dictate::UPLOAD, split).await?;
        let given = if plain {
            json!({"mode":"transcribe"})
        } else {
            json!({})
        };
        let options = options(&given, self.worker.as_ref())?;
        let worker = self.worker_for(&options)?;
        // As Python: an empty file is silence.
        let pcm = if file.is_empty() {
            file
        } else {
            dictate::decode(Some(&file), seconds).await?
        };
        let text = if options.mode == Mode::Polish && pcm.len() > LONG {
            long(worker, pcm, options).await?
        } else {
            text(dictate::processed(worker, &pcm, &options).await?)
        };
        Ok((text, as_text))
    }
}

fn options(given: &Value, worker: Option<&Worker>) -> Result<Options, Response> {
    listen::options(Some(given), worker).map_err(dictate::option_error)
}

fn text(mut result: Value) -> String {
    match result["text"].take() {
        Value::String(text) => text,
        _ => String::new(),
    }
}

/// As Python's form limits: one `file`, at most eight other fields. Of a
/// repeated field the last counts; other OpenAI fields are ignored.
fn split(body: &Bytes, boundary: &str) -> Result<Upload, Response> {
    let parts = dictate::parts(body, boundary).ok_or_else(|| bad("Malformed multipart body."))?;
    let (mut file, mut plain, mut as_text, mut fields) = (None, false, false, 0);
    for (name, content) in parts {
        if name == "file" {
            if file.replace(content).is_some() {
                return Err(bad("Repeated form field."));
            }
            continue;
        }
        fields += 1;
        match name.as_str() {
            "model" => plain = content == b"transcribe",
            "response_format" => as_text = content == b"text",
            _ => {}
        }
    }
    if fields > 8 {
        return Err(bad("Too many form fields."));
    }
    let file = file.ok_or_else(|| bad("Missing file."))?;
    Ok((body.slice_ref(file), plain, as_text))
}

/// A long recording, as Python: cut in the middle of the pauses Silero
/// hears and recognized a few pieces at a time. The clean-up model is slow
/// on a whole long recording, and its guard then discards the answer; so
/// fillers go by rule, and it sees only a piece dictation would send it (a
/// repeat, a spoken correction). A failed piece fails the request, and
/// dropping `tasks` cancels the others, also when the client leaves.
async fn long(worker: &Worker, pcm: Bytes, polish: Options) -> Result<String, Response> {
    let plain = options(&json!({"mode":"transcribe"}), Some(worker))?;
    // Silero on minutes of audio stays off the session thread.
    let cut = tokio::task::spawn_blocking(move || {
        let pieces = listen::pieces(&pcm).into_iter();
        pieces.map(|p| pcm.slice_ref(p)).collect::<Vec<_>>()
    })
    .await
    .map_err(|_| dictate::internal())?;
    let shared = Arc::new((worker.clone(), plain, polish, Semaphore::new(PARALLEL)));
    let mut tasks = JoinSet::new();
    for (i, piece) in cut.into_iter().enumerate() {
        let shared = shared.clone();
        tasks.spawn(async move {
            let (worker, plain, polish, gate) = &*shared;
            // Closed once a piece has failed: no other piece starts then.
            let _turn = gate.acquire().await.map_err(|_| dictate::internal())?;
            let result = dictate::processed(worker, &piece, plain).await;
            if result.is_err() {
                gate.close();
            }
            let said = summary::unfill(&text(result?));
            if !polish::needs_polish(&said, &polish.dictionary) {
                return Ok((i, said));
            }
            let edit = worker
                .clean(&said, &polish.settings, &polish.dictionary)
                .await;
            Ok::<_, Response>((i, edit.filter(|e| !e.is_empty()).unwrap_or(said)))
        });
    }
    let mut texts = vec![String::new(); tasks.len()];
    while let Some(done) = tasks.join_next().await {
        let (i, text) = done.map_err(|_| dictate::internal())??;
        texts[i] = text;
    }
    Ok(jobs::joined(texts.iter().map(String::as_str)))
}
