use std::{env, io, net::Ipv4Addr, path::PathBuf, sync::Arc};

use axum::{
    Json, RequestExt, Router,
    extract::{Path, Query, Request, State, WebSocketUpgrade},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

mod casefold;
mod context;
// Computer use (Labs). The stop words are for the listen session, which
// uses them in the next part.
#[allow(dead_code)]
mod desktop;
mod diarizer;
mod dictate;
mod dictionary;
mod jobs;
mod listen;
mod mcp;
mod noise;
mod notes;
mod polish;
mod replacements;
mod respond;
mod sre_case;
mod summary;
mod talk;
mod text;
mod tools;
mod transcriptions;
mod translate;
mod worker;

#[cfg(test)]
mod tests;

fn setting(name: &str, default: &str) -> io::Result<String> {
    match env::var(name) {
        Ok(value) => Ok(value),
        Err(env::VarError::NotPresent) => Ok(default.into()),
        Err(_) => Err(io::Error::new(io::ErrorKind::InvalidInput, name.to_owned())),
    }
}

fn address(host: &str, port: &str) -> io::Result<(Ipv4Addr, u16)> {
    if host != "127.0.0.1" {
        return Err(io::Error::other(
            "Only OPENVOICE_HOST=127.0.0.1 is supported",
        ));
    }
    let port = port
        .parse()
        .map_err(|_| io::Error::other("Invalid OPENVOICE_PORT"))?;
    Ok((Ipv4Addr::LOCALHOST, port))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let addr = address(
        &setting("OPENVOICE_HOST", "127.0.0.1")?,
        &setting("OPENVOICE_PORT", "8765")?,
    )?;
    let token = setting("OPENVOICE_TOKEN", "")?;
    if !token.bytes().all(|b| b.is_ascii_graphic() && b != b',') {
        return Err(io::Error::other("Invalid OPENVOICE_TOKEN"));
    }
    let mut app_mode = false;
    let mut bridge = false;
    let mut polish = false;
    let mut mt = false;
    let mut summarize = false;
    for arg in env::args_os().skip(1) {
        match arg.to_str() {
            Some("--app") if !app_mode => app_mode = true,
            Some("--contract-asr") if !bridge => bridge = true,
            Some("--contract-polish") if !polish => polish = true,
            Some("--contract-mt") if !mt => mt = true,
            Some("--contract-summarize") if !summarize => summarize = true,
            _ => return Err(io::Error::other("Unexpected or repeated argument")),
        }
    }
    // As Python: OPENVOICE_MAX_AUDIO_SECONDS, default 600 and at least 1.
    // Unlike Python, at most 14,400 (four hours), like jobs.
    let seconds = setting("OPENVOICE_MAX_AUDIO_SECONDS", "600")?
        .parse::<usize>()
        .ok()
        .filter(|n| (1..=jobs::MAX_SECONDS).contains(n))
        .ok_or_else(|| io::Error::other("Invalid OPENVOICE_MAX_AUDIO_SECONDS"))?;
    // Model requests wait 60 s, as Python's client. Tests shorten it.
    let timeout = setting("OPENVOICE_EXPERIMENTAL_WORKER_TIMEOUT_MS", "60000")?
        .parse::<u64>()
        .ok()
        .filter(|n| (1..=60_000).contains(n))
        .map(std::time::Duration::from_millis)
        .ok_or_else(|| io::Error::other("Invalid OPENVOICE_EXPERIMENTAL_WORKER_TIMEOUT_MS"))?;
    // --app: the model servers the macOS app starts (#318). The contract
    // flags configure the runner's stubs instead; the two never mix.
    let mut worker = if app_mode {
        if bridge || polish || mt || summarize {
            return Err(io::Error::other("--app excludes the --contract-* flags"));
        }
        Some(worker::Worker::app(seconds, timeout)?)
    } else {
        worker::Worker::configured(bridge, polish, mt, summarize, seconds, timeout)?
    };
    let notes = notes::Notes::start(worker.as_mut())?;
    // The voice, for talking with the Agent: Labs until Speak.
    if let (Some(worker), Some(route)) = (worker.as_mut(), worker::Worker::tts_route()?) {
        worker.add_tts(route);
    }
    if let Some(worker) = &worker {
        worker.warm_all();
    }
    if let Some(notes) = &notes {
        notes.keep();
    }
    desktop::agent::install(worker.as_ref());
    respond::install(respond_tools(notes.clone()).await?);
    listen::silero::load();
    diarizer::configure();
    let jobs = jobs(worker.as_ref())?;
    let listener = TcpListener::bind(addr).await?;
    let local = listener.local_addr()?;
    eprintln!("Experimental OpenVoice host listening on {local}");
    axum::serve(listener, app(local.port(), token, worker, jobs, notes)).await
}

// As Python: OPENVOICE_TOOLS=1 turns the web lookups on, and OPENVOICE_MCP
// names the MCP servers' file.
async fn respond_tools(notes: Option<notes::Notes>) -> io::Result<respond::Tools> {
    let web = if setting("OPENVOICE_TOOLS", "")? == "1" {
        Some(tools::client()?)
    } else {
        None
    };
    let path = setting("OPENVOICE_MCP", "")?;
    let mcp = if path.is_empty() {
        mcp::Mcp::default()
    } else {
        mcp::Mcp::start(std::path::Path::new(&path)).await
    };
    Ok(respond::Tools { web, mcp, notes })
}

// Only `OPENVOICE_JOBS=1` turns jobs on, as in Python. Unlike Python, the
// data folder must be named and turning jobs off deletes nothing.
fn jobs(worker: Option<&worker::Worker>) -> io::Result<jobs::Jobs> {
    if setting("OPENVOICE_JOBS", "")? != "1" {
        return Ok(jobs::Jobs::off());
    }
    let worker = worker
        .cloned()
        .ok_or_else(|| io::Error::other("OPENVOICE_JOBS=1 needs a configured ASR worker"))?;
    let data = PathBuf::from(setting("OPENVOICE_DATA_DIR", "")?);
    if !data.is_absolute() {
        return Err(io::Error::other(
            "OPENVOICE_JOBS=1 needs an absolute OPENVOICE_DATA_DIR",
        ));
    }
    let max_seconds = setting("OPENVOICE_MAX_JOB_SECONDS", "14400")?
        .parse()
        .ok()
        .filter(|n| (1..=jobs::MAX_SECONDS).contains(n))
        .ok_or_else(|| io::Error::other("Invalid OPENVOICE_MAX_JOB_SECONDS"))?;
    jobs::Jobs::start(data, max_seconds, worker)
}

fn app(
    port: u16,
    token: String,
    worker: Option<worker::Worker>,
    jobs: jobs::Jobs,
    notes: Option<notes::Notes>,
) -> Router {
    let discovery = capabilities(worker.as_ref(), &jobs);
    let (notes_caps, notes_terms, notes_reindex) = (notes.clone(), notes.clone(), notes);
    let (list, create, one, gone, cancel, retry) = (
        jobs.clone(),
        jobs.clone(),
        jobs.clone(),
        jobs.clone(),
        jobs.clone(),
        jobs,
    );
    // As Python's `slot()`: at most four HTTP requests run a model at once.
    let slots = Arc::new(tokio::sync::Semaphore::new(4));
    let dictate = dictate::Dictate::new(worker.clone(), slots.clone());
    let job_slots = slots.clone();
    let openai = dictate.clone();
    let (translate_text, summarize_text, respond_text) = (
        text::Text::new(worker.clone(), slots.clone()),
        text::Text::new(worker.clone(), slots.clone()),
        text::Text::new(worker.clone(), slots),
    );
    let health_worker = worker.clone();
    Router::new()
        .route(
            "/v1/dictate",
            post(move |req: Request| dictate.clone().handle(req)).fallback(async || {
                error(
                    StatusCode::METHOD_NOT_ALLOWED,
                    "bad_request",
                    "Only POST is supported.",
                )
            }),
        )
        .route(
            "/v1/audio/transcriptions",
            post(move |req: Request| openai.clone().transcriptions(req)),
        )
        .route(
            "/v1/translate",
            post(move |req: Request| translate_text.clone().translate(req)),
        )
        .route(
            "/v1/summarize",
            post(move |req: Request| summarize_text.clone().summarize(req)),
        )
        .route(
            "/v1/respond",
            post(move |req: Request| respond_text.clone().respond(req)),
        )
        .route("/v1/confirm", post(text::confirm))
        .route("/v1/task/stop", post(task_stop))
        .route(
            "/v1/jobs",
            get(move || async move { list.list() })
                .post(move |req: Request| create.clone().create(req, job_slots.clone())),
        )
        .route(
            "/v1/jobs/{id}",
            get(move |Path(id): Path<String>| async move { one.get(&id) })
                .delete(move |Path(id): Path<String>| async move { gone.delete(&id).await }),
        )
        .route(
            "/v1/jobs/{id}/cancel",
            post(move |Path(id): Path<String>| async move { cancel.cancel(&id).await }),
        )
        .route(
            "/v1/jobs/{id}/retry",
            post(move |Path(id): Path<String>| async move { retry.retry(&id) }),
        )
        .route(
            "/v1/health",
            get(move || health(health_worker.clone())).head(method_error),
        )
        .route(
            "/v1/capabilities",
            get(move || async move {
                let mut response = discovery.0;
                response["notes"] = notes::Notes::capabilities(notes_caps.as_ref());
                if desktop::agent::on() {
                    // Labs: this host can do tasks in the Mac's apps. An app
                    // sends `computer` only to a host that says so.
                    response["computer"] = json!({"enabled": true});
                }
                Json(response)
            })
            .head(method_error),
        )
        .route(
            "/v1/notes/terms",
            get(move || async move {
                match notes_on(notes_terms.as_ref()) {
                    Ok((notes, settings)) => Json(notes.term_list(&settings)).into_response(),
                    Err(response) => response,
                }
            })
            .head(method_error),
        )
        .route(
            "/v1/notes/reindex",
            post(move || async move {
                match notes_on(notes_reindex.as_ref()) {
                    Ok((notes, _)) => {
                        notes.reindex();
                        (StatusCode::ACCEPTED, Json(json!({"started": true}))).into_response()
                    }
                    Err(response) => response,
                }
            }),
        )
        .method_not_allowed_fallback(method_error)
        .fallback(async || error(StatusCode::NOT_FOUND, "bad_request", "Unknown route."))
        .layer(middleware::from_fn_with_state(
            Access {
                port,
                token: token.into(),
                sessions: listen::Sessions::new(worker),
            },
            authorize,
        ))
}

// As Python: the version the app names (OPENVOICE_APP_VERSION), else this
// host's own. Without model servers the host is down.
async fn health(worker: Option<worker::Worker>) -> Json<Value> {
    let mut value = match worker {
        Some(worker) => worker.health().await,
        None => json!({"status": "down", "backends": {}}),
    };
    value["version"] = json!(
        env::var("OPENVOICE_APP_VERSION")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| env!("CARGO_PKG_VERSION").into())
    );
    Json(value)
}

fn capabilities(worker: Option<&worker::Worker>, jobs: &jobs::Jobs) -> Json<Value> {
    if let Some(worker) = worker {
        let mt = worker.can_translate();
        let mut modes = vec!["transcribe"];
        if worker.can_polish() {
            modes.push("polish");
        }
        if mt {
            modes.push("translate");
        }
        if worker.has_chat() {
            modes.push("respond");
        }
        if worker.can_summarize() {
            modes.push("summarize");
        }
        let mut response = json!({
            "contract": "0.9", "modes": modes, "audio_formats":["wav","pcm_s16le","m4a","webm","mp3"],
            "listen": {"available":true,"vad":"silero","vad_models":["silero","level","off"],
                       "speakers":diarizer::available(),"talk":worker.can_speak(),
                       "speaker_model":diarizer::available().then_some(diarizer::MODEL_ID)},
            "max_audio_seconds": worker.seconds(), "jobs": jobs.capabilities(),
            "speeds": if worker.has_fast() { json!(["accurate","fast"]) } else { json!(["accurate"]) },
            "max_dictionary_terms": 500, "languages": ["auto", "en", "zh"],
            "tools": respond::capabilities()
        });
        if mt {
            let codes: Vec<&str> = translate::LANGUAGES.iter().map(|(code, _)| *code).collect();
            response["output_languages"] = json!(codes);
        }
        return Json(response);
    }
    Json(json!({
        "contract": "0.9", "modes": [], "listen": {"available": false},
        "max_audio_seconds": 0, "jobs": jobs.capabilities()
    }))
}

/// Python's `notes_on()`: the notes and their settings, else 409.
#[allow(clippy::result_large_err)]
fn notes_on(
    notes: Option<&notes::Notes>,
) -> Result<(&notes::Notes, Arc<notes::Settings>), Response> {
    notes.and_then(|n| Some((n, n.settings()?))).ok_or_else(|| {
        error(
            StatusCode::CONFLICT,
            "notes_off",
            "Notes are off: set OPENVOICE_NOTES to a valid settings file.",
        )
    })
}

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message, "retryable": false}})),
    )
        .into_response()
}

/// The Stop button: stops the running computer-use task (Labs) before its
/// next action.
async fn task_stop() -> Json<Value> {
    Json(json!({"stopped": desktop::stop_task()}))
}

async fn method_error() -> Response {
    error(
        StatusCode::METHOD_NOT_ALLOWED,
        "bad_request",
        "Method not allowed for this route.",
    )
}

#[derive(Clone)]
struct Access {
    port: u16,
    token: Arc<str>,
    sessions: listen::Sessions,
}

async fn authorize(State(access): State<Access>, mut req: Request, next: Next) -> Response {
    // Only a real upgrade gets WebSocket credentials and in-band errors.
    if req.uri().path() == "/v1/listen"
        && let Ok(ws) = req.extract_parts::<WebSocketUpgrade>().await
    {
        let denied = if access.token.is_empty() {
            (!same_origin(&req, access.port)).then_some("forbidden_origin")
        } else {
            (!ws_authenticated(&req, &access.token)).then_some("unauthorized")
        };
        return access.sessions.upgrade(ws, denied);
    }
    if access.token.is_empty() {
        if !same_origin(&req, access.port) {
            return error(
                StatusCode::FORBIDDEN,
                "forbidden_origin",
                "Local origin required.",
            );
        }
    } else if !authenticated(req.headers(), &access.token) {
        return error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Bearer token required.",
        );
    }
    next.run(req).await
}

fn same_origin(req: &Request, port: u16) -> bool {
    // Only origin-form targets. Never take the authority from a proxy header.
    let mut hosts = req.headers().get_all(header::HOST).iter();
    let Some(host) = hosts.next().and_then(|v| v.to_str().ok()) else {
        return false;
    };
    if hosts.next().is_some() || req.uri().authority().is_some() {
        return false;
    }
    let host = host.to_ascii_lowercase();
    let suffix = format!(":{port}");
    let name = host.strip_suffix(&suffix).unwrap_or(&host);
    if !matches!(name, "127.0.0.1" | "localhost" | "[::1]") {
        return false;
    }
    let mut origins = req.headers().get_all(header::ORIGIN).iter();
    let Some(origin) = origins.next() else {
        return true;
    };
    let authority = if port == 80 {
        name.to_owned()
    } else {
        format!("{name}{suffix}")
    };
    origins.next().is_none()
        && host == authority
        && origin
            .as_bytes()
            .eq_ignore_ascii_case(format!("http://{authority}").as_bytes())
}

fn ws_authenticated(req: &Request, expected: &str) -> bool {
    let Ok(Query(params)) = Query::<Vec<(String, String)>>::try_from_uri(req.uri()) else {
        return false;
    };
    let mut tokens = params.iter().filter(|(key, _)| key == "token");
    match tokens.next() {
        None => authenticated(req.headers(), expected),
        Some((_, token)) => {
            !req.headers().contains_key(header::AUTHORIZATION)
                && tokens.next().is_none()
                && matches_token(token, expected)
        }
    }
}

fn authenticated(headers: &HeaderMap, expected: &str) -> bool {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let Some((scheme, supplied)) = values
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split_once(' '))
    else {
        return false;
    };
    if values.next().is_some() || !scheme.eq_ignore_ascii_case("Bearer") {
        return false;
    }
    matches_token(supplied, expected)
}

fn matches_token(supplied: &str, expected: &str) -> bool {
    if supplied.len() != expected.len() {
        return false;
    }
    // Visit every byte for equal lengths, without returning on a matching prefix.
    let mut difference = 0;
    for (a, b) in supplied.bytes().zip(expected.bytes()) {
        difference |= std::hint::black_box(a ^ b);
    }
    difference == 0
}
