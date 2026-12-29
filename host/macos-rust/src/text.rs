// POST /v1/translate and POST /v1/summarize: typed text in, as Python's
// `translate_text` and `summarize_text`. The same model, prompt and checks
// as translate and summarize modes, without audio.
use crate::{
    dictate::fail, dictionary::Dictionary, listen, respond, summary::Form, translate,
    worker::Worker,
};
use axum::{
    Json,
    body::to_bytes,
    extract::{Query, Request},
    http::{StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{Event, Sse},
    },
};
use serde_json::{Map, Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};
use tokio::sync::{Semaphore, mpsc};

// A request is at most 8,000 characters of text and 500 dictionary entries
// of up to 11 strings of 100 characters each; 4 MiB bounds both with JSON
// escaping.
const BODY: usize = 4 << 20;
const TEXT_CHARS: usize = 8000;

static NEXT: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
pub struct Text {
    worker: Option<Worker>,
    slots: Arc<Semaphore>,
}

impl Text {
    pub fn new(worker: Option<Worker>, slots: Arc<Semaphore>) -> Self {
        Self { worker, slots }
    }

    pub async fn translate(self, req: Request) -> Response {
        let started = Instant::now();
        let Ok(_slot) = self.slots.clone().try_acquire_owned() else {
            return busy();
        };
        let fields = match body(
            req,
            &["request_id", "text", "output_language", "dictionary"],
        )
        .await
        {
            Ok(fields) => fields,
            Err(response) => return response,
        };
        let (Some(id), Some(text), Some(target), Some(dictionary)) = (
            request_id(&fields),
            source_text(&fields),
            fields
                .get("output_language")
                .and_then(Value::as_str)
                .filter(|s| tag(s)),
            Dictionary::parse(fields.get("dictionary")),
        ) else {
            return invalid();
        };
        let Some(worker) = self.worker.as_ref().filter(|w| w.can_translate()) else {
            return unsupported("This host has no translation model.");
        };
        if translate::name(target).is_none() {
            return unsupported("Unsupported output_language.");
        }
        let Some(translation) = worker.translate(text, target, &dictionary, &[]).await else {
            return fail(
                StatusCode::BAD_GATEWAY,
                "mt_failed",
                "The translation model returned no usable translation.",
            );
        };
        let ms = started.elapsed().as_millis();
        Json(json!({
            "request_id": id, "source": text, "text": translation, "output_language": target,
            "warnings": [], "timings_ms": {"translate": ms, "total": ms},
            "models": {"mt": worker.models().mt},
        }))
        .into_response()
    }

    pub async fn summarize(self, req: Request) -> Response {
        let started = Instant::now();
        let Ok(_slot) = self.slots.clone().try_acquire_owned() else {
            return busy();
        };
        let fields = match body(req, &["request_id", "text", "form", "dictionary"]).await {
            Ok(fields) => fields,
            Err(response) => return response,
        };
        let form = match fields.get("form") {
            None => Some(("paragraph", Form::Paragraph)),
            Some(Value::String(s)) if s == "paragraph" => Some(("paragraph", Form::Paragraph)),
            Some(Value::String(s)) if s == "bullets" => Some(("bullets", Form::Bullets)),
            Some(_) => None,
        };
        let (Some(id), Some(text), Some((form_name, form)), Some(dictionary)) = (
            request_id(&fields),
            source_text(&fields),
            form,
            Dictionary::parse(fields.get("dictionary")),
        ) else {
            return invalid();
        };
        let Some(worker) = self.worker.as_ref().filter(|w| w.can_summarize()) else {
            return unsupported("This host has no text model for summaries.");
        };
        let mut warnings = Vec::new();
        let mut models = json!({});
        let mut output = text.to_owned();
        if !crate::summary::worth_summarizing(text) {
            warnings.push("summary_not_needed");
        } else {
            models["llm"] = json!(worker.models().summary);
            match worker.summarize(text, form, &dictionary).await {
                Some(summary) => output = summary,
                // Fail soft, as the spoken mode does: the app can still show the text.
                None => warnings.push("summarize_failed"),
            }
        }
        let ms = started.elapsed().as_millis();
        Json(json!({
            "request_id": id, "source": text, "text": output, "form": form_name,
            "warnings": warnings, "timings_ms": {"summarize": ms, "total": ms}, "models": models,
        }))
        .into_response()
    }
}

impl Text {
    /// POST /v1/respond: a typed request or follow-up in respond mode, the
    /// same answers as speech without audio. `?stream=1` sends the answer
    /// as it is written, as server-sent events ending in `final` or `error`.
    pub async fn respond(self, req: Request) -> Response {
        let started = Instant::now();
        let stream = match Query::<Vec<(String, String)>>::try_from_uri(req.uri()) {
            Ok(Query(params)) => {
                let mut values = params.iter().filter(|(k, _)| k == "stream");
                match values.next().map(|(_, v)| v.to_ascii_lowercase()) {
                    None => false,
                    Some(v) if matches!(v.as_str(), "1" | "true" | "yes" | "on") => true,
                    Some(v) if matches!(v.as_str(), "0" | "false" | "no" | "off") => false,
                    Some(_) => return invalid(),
                }
            }
            Err(_) => return invalid(),
        };
        let Ok(slot) = self.slots.clone().try_acquire_owned() else {
            return busy();
        };
        let fields = match body(
            req,
            &[
                "request_id",
                "text",
                "output_language",
                "history",
                "context",
                "computer",
            ],
        )
        .await
        {
            Ok(fields) => fields,
            Err(response) => return response,
        };
        let (Some(id), Some(text)) = (request_id(&fields), source_text(&fields)) else {
            return invalid();
        };
        let mut given = json!({"mode": "respond", "request_id": id});
        for key in ["output_language", "history", "context", "computer"] {
            if let Some(v) = fields.get(key) {
                given[key] = v.clone();
            }
        }
        let options = match listen::options(Some(&given), self.worker.as_ref()) {
            Ok(options) => options,
            Err("unsupported_option") => return unsupported("This host cannot answer requests."),
            Err(_) => return invalid(),
        };
        let Some(worker) = self.worker.clone() else {
            return unsupported("This host cannot answer requests.");
        };
        let ask = options.ask(text, options.history());
        let raw = text.to_owned();
        let work = async move |events: Option<respond::Events>| {
            // As Python: the notes are looked up first, inside `respond`'s time.
            let found = respond::notes_for(&ask).await;
            let looked = started.elapsed().as_millis();
            let answer = respond::respond(
                &worker,
                &ask,
                found.as_deref().unwrap_or_default(),
                events.as_ref(),
            )
            .await;
            let text = answer.text.unwrap_or_default();
            let warnings: Vec<&str> = if text.is_empty() {
                vec!["respond_failed"]
            } else {
                vec![]
            };
            let mut result = json!({
                "request_id": id, "mode": "respond", "raw": raw, "text": text,
                "warnings": warnings, "tool_calls": answer.calls,
                "timings_ms": {"respond": started.elapsed().as_millis()},
                "models": {"llm": worker.models().llm},
            });
            respond::noted(&mut result, found.as_deref(), looked);
            result
        };
        if !stream {
            return Json(work(None).await).into_response();
        }
        let (sender, receiver) = mpsc::unbounded_channel();
        // Ends with the client: dropping the stream aborts the answer.
        let task = tokio::spawn(async move {
            let _slot = slot;
            let result = work(Some(sender.clone())).await;
            let _ = sender.send(("final", result));
        });
        Sse::new(Events {
            receiver,
            task,
            done: false,
        })
        .into_response()
    }
}

/// The answer's events as SSE; `final` is the last.
struct Events {
    receiver: mpsc::UnboundedReceiver<(&'static str, Value)>,
    task: tokio::task::JoinHandle<()>,
    done: bool,
}

impl Drop for Events {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl futures_core::Stream for Events {
    type Item = Result<Event, std::convert::Infallible>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        if self.done {
            return std::task::Poll::Ready(None);
        }
        match self.receiver.poll_recv(cx) {
            std::task::Poll::Ready(Some((kind, data))) => {
                self.done = kind == "final";
                std::task::Poll::Ready(Some(Ok(Event::default()
                    .event(kind)
                    .data(data.to_string()))))
            }
            std::task::Poll::Ready(None) => {
                self.done = true;
                let error =
                    json!({"code": "internal", "message": "Host error.", "retryable": true});
                std::task::Poll::Ready(Some(Ok(Event::default()
                    .event("error")
                    .data(error.to_string()))))
            }
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

/// POST /v1/confirm: the answer to a `confirm` event, `{"id", "approve"}`.
pub async fn confirm(req: Request) -> Response {
    let fields = match body(req, &["id", "approve", "choice"]).await {
        Ok(fields) => fields,
        Err(response) => return response,
    };
    let Some(Value::String(id)) = fields.get("id") else {
        return invalid();
    };
    // As the prototype: a `choice` (a computer-use task's question) goes before
    // `approve`.
    let (key, found) = match (fields.get("choice"), fields.get("approve")) {
        (Some(Value::String(choice)), _) if respond::CHOICES.contains(&choice.as_str()) => {
            ("choice", respond::choose(id, choice))
        }
        (None, Some(Value::Bool(approve))) => ("approve", respond::resolve(id, *approve)),
        _ => return invalid(),
    };
    if !found {
        return fail(
            StatusCode::NOT_FOUND,
            "not_found",
            "No action is waiting for that id.",
        );
    }
    Json(json!({"id": id, key: fields[key]})).into_response()
}

/// The request's JSON object, refused as Python's strict models refuse it:
/// anything but an object, or a key not in `allowed`.
async fn body(req: Request, allowed: &[&str]) -> Result<Map<String, Value>, Response> {
    let json = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_none_or(|v| {
            v.split(';')
                .next()
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
        });
    let bytes = to_bytes(req.into_body(), BODY).await.map_err(|_| {
        fail(
            StatusCode::PAYLOAD_TOO_LARGE,
            "bad_request",
            "The request is too large.",
        )
    })?;
    let fields = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(|_| json)
        .and_then(|v| match v {
            Value::Object(fields) => Some(fields),
            _ => None,
        })
        .ok_or_else(invalid)?;
    if fields.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(invalid());
    }
    Ok(fields)
}

/// The request's id (at most 64 characters), or a new one when it gives
/// none or an empty one, as Python's `req.request_id or uuid4().hex`.
fn request_id(fields: &Map<String, Value>) -> Option<String> {
    match fields.get("request_id") {
        None => Some(next_id()),
        Some(Value::String(s)) if s.chars().count() <= 64 => {
            Some(if s.is_empty() { next_id() } else { s.clone() })
        }
        Some(_) => None,
    }
}

fn next_id() -> String {
    format!("experimental-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// The text: 1 to 8,000 characters.
fn source_text(fields: &Map<String, Value>) -> Option<&str> {
    fields
        .get("text")?
        .as_str()
        .filter(|s| (1..=TEXT_CHARS).contains(&s.chars().count()))
}

/// Python's language pattern: `^[a-zA-Z]{2,8}(-[a-zA-Z0-9]{1,8})*$`.
fn tag(value: &str) -> bool {
    let mut parts = value.split('-');
    let first = parts.next().unwrap_or_default();
    (2..=8).contains(&first.len())
        && first.chars().all(|c| c.is_ascii_alphabetic())
        && parts.all(|p| (1..=8).contains(&p.len()) && p.chars().all(|c| c.is_ascii_alphanumeric()))
}

fn invalid() -> Response {
    fail(
        StatusCode::BAD_REQUEST,
        "bad_request",
        "Invalid request or options.",
    )
}

fn unsupported(message: &str) -> Response {
    fail(StatusCode::BAD_REQUEST, "unsupported_option", message)
}

fn busy() -> Response {
    let mut response = fail(
        StatusCode::TOO_MANY_REQUESTS,
        "rate_limited",
        "Too many active sessions.",
    );
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, header::HeaderValue::from_static("1"));
    response
}

#[cfg(test)]
mod tests {
    use super::tag;

    #[test]
    fn language_tags_follow_pythons_pattern() {
        for ok in ["en", "zh", "zh-Hans", "pt-BR", "yue", "abcdefgh-1"] {
            assert!(tag(ok), "{ok}");
        }
        for bad in [
            "",
            "e",
            "abcdefghi",
            "en-",
            "en--US",
            "en_US",
            "中文",
            "en-abcdefghi",
        ] {
            assert!(!tag(bad), "{bad}");
        }
    }
}
