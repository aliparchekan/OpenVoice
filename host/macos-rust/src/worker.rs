use reqwest::{
    Client, Method,
    multipart::{Form, Part},
    redirect::Policy,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    env, io,
    num::NonZeroU16,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone)]
pub struct Worker {
    client: Client,
    asr: Route,
    /// The faster speech model (`speed: "fast"`, and live partials), if any.
    fast: Option<Route>,
    chat: Option<Route>,
    /// Context lengths once looked up. Credentials can change what a
    /// server lists, even when two stages name the same model.
    contexts: Arc<Mutex<HashMap<(&'static str, String), Value>>>,
    /// When a context lookup last timed out, per stage and model: for
    /// `SLOW_LOOKUP` after, requests go without one rather than wait again.
    slow: Arc<Mutex<HashMap<(&'static str, String), Instant>>>,
    polish: bool,
    summarize: bool,
    mt: Option<Route>,
    /// The embedding model's endpoint, while notes are on.
    embed: Option<Route>,
    /// The voice (Labs until Speak): OPENVOICE_LABS=1 and OPENVOICE_TTS_URL.
    tts: Option<Route>,
    /// Labs: the model that drives the Mac.
    cua: Option<Route>,
    /// A live model for talking (Labs): the WebSocket OPENVOICE_LIVE_URL
    /// names. It takes the place of the pipeline.
    live: Option<String>,
    seconds: usize,
    models: Arc<Models>,
    /// `--app` only, unless OPENVOICE_WARM_UP=0: when each stage was last
    /// warmed.
    warmed: Option<Arc<Mutex<HashMap<&'static str, Instant>>>>,
    /// The stages being warmed now: a slow one is not asked again while it
    /// runs.
    warming: Arc<Mutex<HashSet<&'static str>>>,
}

// Python's warm-up: a model warmed this recently is not warmed again when a
// session opens; at start-up, tries every 5 s for 10 minutes, as the app
// may still be starting the servers.
const WARM_GAP: Duration = Duration::from_secs(30);
const WARM_RETRY: Duration = Duration::from_secs(5);
const WARM_TRIES: usize = 120;

/// The model each request names: the configured ones with `--app`, the
/// runner's stub names otherwise.
#[derive(Clone)]
pub struct Models {
    pub asr: String,
    /// The fast speech model, named only when there is a fast endpoint.
    pub fast: String,
    /// Clean-up.
    pub llm: String,
    /// Summaries: the text model with `--app`, its own stub name otherwise.
    pub summary: String,
    pub mt: String,
    /// Notes' embeddings, while notes are on.
    pub embed: String,
}

impl Models {
    fn stubs() -> Self {
        Self {
            asr: "experimental-stub".into(),
            fast: String::new(),
            llm: "experimental-polish-stub".into(),
            summary: crate::summary::MODEL.into(),
            mt: crate::translate::MODEL.into(),
            embed: String::new(),
        }
    }
}

// The Python host's local defaults (host/router), which the app relies on.
const ASR_URL: &str = "http://127.0.0.1:8100";
const ASR_MODEL: &str = "Qwen/Qwen3-ASR-1.7B";
const LLM_URL: &str = "http://127.0.0.1:8101";
const LLM_MODEL: &str = "mlx-community/Qwen3-4B-Instruct-2507-4bit";
const ASR_FAST_URL: &str = "http://127.0.0.1:8103";
const ASR_FAST_MODEL: &str = "Qwen3-ASR-1.7B-4bit";
const EMBED_URL: &str = "http://127.0.0.1:8106";
const EMBED_MODEL: &str = "Qwen/Qwen3-Embedding-0.6B";
const TTS_MODEL: &str = "Qwen/Qwen3-TTS-12Hz-1.7B-CustomVoice";
/// An embedding reply's size limit. Python reads any size; 32 passages of
/// a 4,096-wide model are about 3 MB.
const EMBEDDINGS: usize = 64 << 20;
/// A chat request's size limit before the dictionary's terms are added.
const CHAT_BODY: usize = 8192;
/// A model list's size limit (`/v1/health`, and the context lookups).
/// Cloud lists are large: OpenRouter's was 977 KB in December 2026.
const MODEL_LIST: usize = 16 << 20;
/// Tokens kept for the chat template around a prompt, past its estimate.
const PROMPT_MARGIN: u64 = 64;
/// Below this much room for the reply, no `max_tokens` is sent and the
/// server bounds the reply by what the prompt leaves.
const MIN_OUTPUT: u64 = 64;
/// How long a context lookup that timed out is not tried again. A server
/// whose model list hangs would otherwise add its three seconds to every
/// clean-up, translation, summary and answer.
const SLOW_LOOKUP: Duration = Duration::from_secs(60);
/// A recognition's or completion's size limit. Python reads any size. Four
/// hours of Chinese is about 430 KB even with every character escaped as
/// `\uXXXX`, and a cloud reasoning model adds its reasoning to the reply.
const REPLY: usize = 4 << 20;

/// One stage as the Python host reads it (host/router): its server's base
/// URL (without `/v1`), model and API key.
#[derive(Clone, PartialEq, Eq)]
pub struct Route {
    base: String,
    model: String,
    key: Option<String>,
}

impl Route {
    pub fn model(&self) -> &str {
        &self.model
    }

    fn request(&self, client: &Client, method: Method, path: &str) -> reqwest::RequestBuilder {
        let request = client.request(method, format!("{}{path}", self.base));
        match &self.key {
            Some(key) => request.bearer_auth(key),
            None => request,
        }
    }
}

/// OPENVOICE_<STAGE>_URL, _MODEL and _KEY, with defaults, as Python reads
/// them: the server the user chose, on this Mac or off it. A key goes only
/// over https, or to a server on this Mac; otherwise startup stops. Errors
/// never echo a setting's value.
fn app_route(stage: &str, url: &str, model: &str, key: Option<&str>) -> io::Result<Route> {
    let var = |suffix: &str| env::var_os(format!("OPENVOICE_{stage}_{suffix}"));
    let text = |suffix: &str| -> io::Result<Option<String>> {
        var(suffix)
            .map(|v| {
                v.into_string()
                    .map_err(|_| io::Error::other(format!("Invalid OPENVOICE_{stage}_{suffix}")))
            })
            .transpose()
    };
    // As Python, a trailing slash is dropped.
    let base = text("URL")?
        .unwrap_or_else(|| url.into())
        .trim_end_matches('/')
        .to_owned();
    let invalid = || io::Error::other(format!("Invalid OPENVOICE_{stage}_URL"));
    let parsed = reqwest::Url::parse(&base).map_err(|_| invalid())?;
    // A base URL only: no credentials, query or fragment, which a request
    // URL built on it would carry somewhere unintended.
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || base.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(invalid());
    }
    let model = match text("MODEL")? {
        None => model.to_owned(),
        Some(name) if !name.trim().is_empty() => name,
        Some(_) => return Err(io::Error::other(format!("Invalid OPENVOICE_{stage}_MODEL"))),
    };
    let key = match text("KEY")? {
        None => key.map(str::to_owned),
        Some(key) => Some(key),
    }
    .filter(|k| !k.is_empty());
    if key
        .as_deref()
        .is_some_and(|k| k.chars().any(|c| c.is_control() || c.is_whitespace()))
    {
        return Err(io::Error::other(format!("Invalid OPENVOICE_{stage}_KEY")));
    }
    if key.is_some() && !local(&base) && parsed.scheme() != "https" {
        return Err(io::Error::other(format!(
            "OPENVOICE_{stage}_URL must use https to send its API key off this device."
        )));
    }
    Ok(Route { base, model, key })
}

/// The prototype's `cua` route, only with OPENVOICE_LABS=1: the text model unless
/// OPENVOICE_CUA_URL or OPENVOICE_CUA_MODEL name another. It inherits the
/// text model's key only while its URL is the text model's. This model reads
/// the user's screen, so off this device only OPENVOICE_CUA_URL names it:
/// with a text model there and no such URL, computer use is off.
fn cua_route(llm: &Route) -> io::Result<Option<Route>> {
    if env::var_os("OPENVOICE_LABS").is_none_or(|v| v != "1") {
        return Ok(None);
    }
    let same = env::var_os("OPENVOICE_CUA_URL").is_none_or(|url| {
        url.to_str()
            .is_some_and(|u| u.trim_end_matches('/') == llm.base)
    });
    let key = llm.key.as_deref().filter(|_| same);
    let route = app_route("CUA", &llm.base, &llm.model, key)?;
    if !local(&route.base) && env::var_os("OPENVOICE_CUA_URL").is_none() {
        return Ok(None);
    }
    Ok(Some(route))
}

const UNAVAILABLE: &str = "backend_unavailable";
const FAILED: &str = "asr_failed";

// Parse the port alone and rebuild the endpoint. Never pass an environment
// URL to a resolver or allow URL normalization to change its authority.
fn port(value: &std::ffi::OsStr, url: bool) -> io::Result<NonZeroU16> {
    let digits = value.to_str().and_then(|s| {
        if url {
            s.strip_prefix("http://127.0.0.1:")
        } else {
            Some(s)
        }
    });
    digits
        .and_then(|s| s.parse::<NonZeroU16>().ok().filter(|n| n.to_string() == s))
        .ok_or_else(|| io::Error::other("Invalid experimental worker port"))
}

fn client(timeout: Duration) -> io::Result<Client> {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(timeout)
        // Reuse up to 20 idle connections, as Python's httpx. A new
        // connection per request filled the ephemeral ports with
        // TIME_WAIT at ~2,000 requests/s. Idle ones are dropped after
        // 4 s, before llama-server closes them at 5 s, so a request
        // never goes out on a connection the server is closing.
        .pool_max_idle_per_host(20)
        .pool_idle_timeout(Duration::from_secs(4))
        .build()
        .map_err(|_| io::Error::other("Worker client initialization failed"))
}

impl Worker {
    /// `--app`: the model servers the app starts, read as the Python host
    /// reads them. Speech at 8100, the text model at 8101, and translation
    /// on the text model unless OPENVOICE_MT_URL names another.
    pub fn app(seconds: usize, timeout: Duration) -> io::Result<Self> {
        if [
            "OPENVOICE_EXPERIMENTAL_ASR_PORT",
            "OPENVOICE_EXPERIMENTAL_LLM_PORT",
            "OPENVOICE_EXPERIMENTAL_MT_PORT",
        ]
        .iter()
        .any(|k| env::var_os(k).is_some())
        {
            return Err(io::Error::other(
                "--app takes OPENVOICE_<STAGE>_URL, not experimental ports",
            ));
        }
        let asr = app_route("ASR", ASR_URL, ASR_MODEL, None)?;
        let llm = app_route("LLM", LLM_URL, LLM_MODEL, None)?;
        // An explicitly configured MT URL has its own credentials, even
        // when it equals the text URL.
        let inherit_key = env::var_os("OPENVOICE_MT_URL").is_none();
        let mt = app_route(
            "MT",
            &llm.base,
            &llm.model,
            llm.key.as_deref().filter(|_| inherit_key),
        )?;
        // As Python: on by default at 8103; "none" turns it off.
        let fast = if env::var_os("OPENVOICE_ASR_FAST_URL").is_some_and(|v| v == "none") {
            None
        } else {
            Some(app_route("ASR_FAST", ASR_FAST_URL, ASR_FAST_MODEL, None)?)
        };
        let models = Models {
            asr: asr.model.clone(),
            fast: fast.as_ref().map(|r| r.model.clone()).unwrap_or_default(),
            summary: llm.model.clone(),
            llm: llm.model.clone(),
            mt: mt.model.clone(),
            embed: String::new(),
        };
        Ok(Self {
            client: client(timeout)?,
            asr,
            fast,
            cua: cua_route(&llm)?,
            chat: Some(llm),
            contexts: Arc::default(),
            slow: Arc::default(),
            polish: true,
            summarize: true,
            mt: Some(mt),
            embed: None,
            tts: None,
            live: None,
            seconds,
            warmed: (env::var_os("OPENVOICE_WARM_UP").is_none_or(|v| v != "0")).then(Arc::default),
            warming: Arc::default(),
            models: Arc::new(models),
        })
    }

    pub fn models(&self) -> &Models {
        &self.models
    }

    /// The Python host's `tts` route (host/router): with OPENVOICE_LABS=1, the server that
    /// OPENVOICE_TTS_URL names (unset, empty or "none": no voice), with
    /// OPENVOICE_TTS_MODEL and _KEY.
    pub fn tts_route() -> io::Result<Option<Route>> {
        let labs = env::var_os("OPENVOICE_LABS").is_some_and(|v| v == "1");
        let named = env::var_os("OPENVOICE_TTS_URL").is_some_and(|v| !v.is_empty() && v != "none");
        if labs && named {
            app_route("TTS", "", TTS_MODEL, None).map(Some)
        } else {
            Ok(None)
        }
    }

    pub fn add_tts(&mut self, route: Route) {
        self.tts = Some(route);
    }

    /// With OPENVOICE_LABS=1, the live model a talk goes to:
    /// OPENVOICE_LIVE_URL, as `ws://127.0.0.1:8080/ws/amphionlive`; the
    /// address says which model it is (listen/converse/live/model.rs).
    /// Unset, empty or "none": the pipeline.
    pub fn live_url() -> io::Result<Option<String>> {
        let labs = env::var_os("OPENVOICE_LABS").is_some_and(|v| v == "1");
        let Some(url) =
            env::var_os("OPENVOICE_LIVE_URL").filter(|v| labs && !v.is_empty() && v != "none")
        else {
            return Ok(None);
        };
        let invalid = || io::Error::other("Invalid OPENVOICE_LIVE_URL");
        let url = url.into_string().map_err(|_| invalid())?;
        let parsed = reqwest::Url::parse(&url).map_err(|_| invalid())?;
        // No TLS here, so only a model on this machine: the microphone goes
        // to it without a pause.
        let here = match parsed.scheme() {
            "ws" => matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")),
            // LLaDA3.0-Live's server answers only to this name.
            "http" => parsed.host_str() == Some("127.0.0.1") && parsed.path() == "/",
            _ => false,
        };
        if !here {
            return Err(invalid());
        }
        Ok(Some(url))
    }

    pub fn add_live(&mut self, url: String) {
        self.live = Some(url);
    }

    pub fn live(&self) -> Option<&str> {
        self.live.as_deref()
    }

    /// A talk can be held: by the live model, or by the pipeline.
    pub fn can_talk(&self) -> bool {
        self.live.is_some() || self.can_speak()
    }

    /// Answers can be spoken (talking with the Agent).
    pub fn can_speak(&self) -> bool {
        self.tts.is_some() && self.has_chat()
    }

    /// The voice for `text`, streamed (the Python host only asks for a
    /// whole WAV): the response, whose body is 24 kHz mono 16-bit PCM, sent
    /// as it is made. `None`
    /// when the server can't be reached or refuses. Dropping the response
    /// stops the server. `language`: one the voice is told, by its name.
    pub async fn speak(
        &self,
        text: &str,
        instructions: &str,
        language: Option<&str>,
    ) -> Option<reqwest::Response> {
        let route = self.tts.as_ref()?;
        let mut body = json!({"model": route.model, "input": text,
                              "response_format": "pcm", "stream": true});
        if !instructions.is_empty() {
            body["instructions"] = json!(instructions);
        }
        if let Some(name) = language {
            body["language"] = json!(name);
        }
        let response = route
            .request(&self.client, Method::POST, "/v1/audio/speech")
            .header("Content-Type", "application/json")
            .header("Accept-Encoding", "identity")
            .body(body.to_string())
            .send()
            .await
            .ok()?;
        (response.status() == reqwest::StatusCode::OK).then_some(response)
    }

    /// Python's `embed` route: OPENVOICE_EMBED_URL, _MODEL and _KEY.
    pub fn embed_route() -> io::Result<Route> {
        app_route("EMBED", EMBED_URL, EMBED_MODEL, None)
    }

    /// Notes are on: embeddings join the stages (health, warm-up).
    pub fn add_embed(&mut self, route: Route) {
        Arc::make_mut(&mut self.models)
            .embed
            .clone_from(&route.model);
        self.embed = Some(route);
    }

    /// Python's `embed(texts)`: the vectors, in the order of the texts. An
    /// error names what Python raises.
    pub async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, &'static str> {
        let Some(route) = &self.embed else {
            return Err("KeyError");
        };
        let body = json!({"model": self.models.embed, "input": texts});
        let mut response = route
            .request(&self.client, Method::POST, "/v1/embeddings")
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    "ReadTimeout"
                } else {
                    "ConnectError"
                }
            })?;
        if !response.status().is_success() {
            return Err("HTTPStatusError");
        }
        let mut bytes = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) if bytes.len() + chunk.len() <= EMBEDDINGS => {
                    bytes.extend_from_slice(&chunk)
                }
                Ok(Some(_)) => return Err("ValueError"),
                Ok(None) => break,
                Err(_) => return Err("ReadError"),
            }
        }
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| "JSONDecodeError")?;
        let rows = value["data"].as_array().ok_or("TypeError")?;
        let mut indexed = Vec::with_capacity(rows.len());
        for row in rows {
            let index = row.get("index").and_then(Value::as_f64).ok_or("KeyError")?;
            let vector = row
                .get("embedding")
                .and_then(Value::as_array)
                .ok_or("KeyError")?
                .iter()
                .map(|x| x.as_f64().map(|x| x as f32).ok_or("ValueError"))
                .collect::<Result<Vec<f32>, _>>()?;
            indexed.push((index, vector));
        }
        // As Python's sorted: stable.
        indexed.sort_by(|a, b| a.0.total_cmp(&b.0));
        Ok(indexed.into_iter().map(|(_, v)| v).collect())
    }

    pub fn configured(
        bridge: bool,
        polish: bool,
        translate: bool,
        summarize: bool,
        seconds: usize,
        timeout: Duration,
    ) -> io::Result<Option<Self>> {
        let needs_llm = polish || summarize;
        let direct = env::var_os("OPENVOICE_EXPERIMENTAL_ASR_PORT");
        let url = env::var_os("OPENVOICE_ASR_URL");
        let llm = env::var_os("OPENVOICE_LLM_URL");
        let mt = env::var_os("OPENVOICE_MT_URL");
        if ["OPENVOICE_ASR_KEY", "OPENVOICE_LLM_KEY", "OPENVOICE_MT_KEY"]
            .iter()
            .any(|k| env::var_os(k).is_some())
        {
            return Err(io::Error::other("Worker credentials are unsupported"));
        }
        // Keep the old runner alias inert without --contract-mt. With the
        // flag, the MT URL is independently required and validated.
        if (translate && !bridge) || env::var_os("OPENVOICE_EXPERIMENTAL_MT_PORT").is_some() {
            return Err(io::Error::other("Conflicting or disabled MT settings"));
        }
        // Without polish or summary, an LLM URL is accepted only as the
        // runner's shared text stub (equal to the MT URL), and is unused.
        if (needs_llm && !bridge)
            || (!needs_llm && llm.is_some() && llm != mt)
            || (!translate && mt.is_some() && mt != llm)
            || env::var_os("OPENVOICE_EXPERIMENTAL_LLM_PORT").is_some()
        {
            return Err(io::Error::other("Conflicting or disabled LLM settings"));
        }
        let asr = match (bridge, &direct, &url) {
            (_, None, None) if llm.is_none() && mt.is_none() => return Ok(None),
            (false, Some(p), None) => port(p, false)?,
            (true, None, Some(base)) => port(base, true)?,
            _ => return Err(io::Error::other("Conflicting or disabled ASR settings")),
        };
        let route = |base: &std::ffi::OsStr, model: &str| -> io::Result<Route> {
            let p = port(base, true)?;
            if p == asr {
                return Err(io::Error::other("Conflicting worker ports"));
            }
            Ok(Route {
                base: format!("http://127.0.0.1:{p}"),
                model: model.to_owned(),
                key: None,
            })
        };
        let models = Models::stubs();
        let chat = match llm {
            Some(base) if needs_llm => {
                let model = if polish { &models.llm } else { &models.summary };
                Some(route(&base, model)?)
            }
            None if needs_llm => return Err(io::Error::other("Missing LLM endpoint")),
            _ => None,
        };
        let mt = if translate {
            Some(route(
                mt.as_deref()
                    .ok_or_else(|| io::Error::other("Missing MT endpoint"))?,
                &models.mt,
            )?)
        } else {
            None
        };
        Ok(Some(Self {
            client: client(timeout)?,
            asr: Route {
                base: format!("http://127.0.0.1:{asr}"),
                model: models.asr.clone(),
                key: None,
            },
            fast: None,
            chat,
            contexts: Arc::default(),
            slow: Arc::default(),
            polish,
            summarize,
            mt,
            embed: None,
            tts: None,
            cua: None,
            live: None,
            seconds,
            warmed: None,
            warming: Arc::default(),
            models: Arc::new(models),
        }))
    }

    /// Python's `/v1/health`: each stage's server is asked for its models
    /// (`GET /v1/models`, 3 s), and a stage is up when its model is listed.
    /// Speech is what the host cannot do without, so the host is `down`
    /// without it; without the text model only the modes that need it
    /// suffer (`degraded`). Translation is listed separately when its
    /// URL, model or key differs from the text route.
    pub async fn health(&self) -> Value {
        let mut stages = vec![("asr", &self.asr)];
        stages.extend(
            ["llm", "asr_fast", "embed", "mt"]
                .into_iter()
                .filter(|name| *name != "mt" || self.separate_mt())
                .filter_map(|name| Some((name, self.stage(name)?))),
        );
        let probe = |i: usize| {
            let stage = stages.get(i);
            async move {
                let Some((name, route)) = stage else {
                    return false;
                };
                if self
                    .listed(route, "/v1/models")
                    .await
                    .contains(&route.model)
                {
                    return true;
                }
                // Some cloud servers (OpenRouter) keep speech and
                // embedding models in a list of their own; a server on this
                // Mac lists them all.
                let separate = if name.starts_with("asr") {
                    "/v1/audio/transcriptions/models"
                } else if *name == "embed" {
                    "/v1/embeddings/models"
                } else {
                    return false;
                };
                !local(&route.base) && self.listed(route, separate).await.contains(&route.model)
            }
        };
        // Concurrently, as Python's gather: one slow server costs 3 s at most.
        let (a, b, c, d, e) = tokio::join!(probe(0), probe(1), probe(2), probe(3), probe(4));
        let found = [a, b, c, d, e];
        let mut backends = serde_json::Map::new();
        // Where each runs: its server's host name, never its path or key.
        for ((name, route), ok) in stages.into_iter().zip(found) {
            backends.insert(
                name.into(),
                json!({"ok":ok,"model":route.model,"local":local(&route.base),"host":host(&route.base)}),
            );
        }
        let up = |name: &str| backends.get(name).is_none_or(|b| b["ok"] == true);
        let status = if backends["asr"]["ok"] != true {
            "down"
        } else if up("llm") {
            "ok"
        } else {
            "degraded"
        };
        json!({"status":status,"backends":backends})
    }

    /// The model names a server lists, as Python's `listed`: none when it
    /// fails, answers other than 2xx, or sends anything but `data` rows
    /// with an `id`.
    async fn listed(&self, route: &Route, path: &str) -> Vec<String> {
        let request = route
            .request(&self.client, Method::GET, path)
            .timeout(Duration::from_secs(3));
        let Ok(mut response) = request.send().await else {
            return Vec::new();
        };
        if !response.status().is_success() {
            return Vec::new();
        }
        // A server can list every model it has (mlx_lm.server: the whole
        // cache), so the limit is larger than a reply's.
        let mut body = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) if body.len() + chunk.len() <= MODEL_LIST => {
                    body.extend_from_slice(&chunk)
                }
                Ok(None) => break,
                _ => return Vec::new(),
            }
        }
        let Ok(value) = serde_json::from_slice::<Value>(&body) else {
            return Vec::new();
        };
        let Some(rows) = value["data"].as_array() else {
            return Vec::new();
        };
        let mut names = Vec::new();
        for row in rows {
            match row.get("id") {
                Some(Value::String(id)) => names.push(id.clone()),
                Some(_) => (),
                None => return Vec::new(),
            }
        }
        names
    }

    fn stage(&self, name: &str) -> Option<&Route> {
        match name {
            "asr" => Some(&self.asr),
            "asr_fast" => self.fast.as_ref(),
            "llm" => self.chat.as_ref(),
            "mt" => self.mt.as_ref(),
            "embed" => self.embed.as_ref(),
            _ => None,
        }
    }

    fn separate_mt(&self) -> bool {
        self.mt.is_some() && self.mt != self.chat
    }

    /// Python's start-up warm-up: every stage, in the background, retried
    /// while its server is not up yet.
    pub fn warm_all(&self) {
        let mut names = vec!["asr", "asr_fast", "llm", "embed"];
        if self.separate_mt() {
            names.push("mt");
        }
        for name in names {
            self.warm(name, WARM_TRIES);
        }
    }

    /// Python's `warm_for`: when a listen session opens, the models it will
    /// use, while the user starts to speak.
    pub fn warm_session(&self, fast: bool, chat: bool, translate: bool, respond: bool) {
        self.warm(if fast { "asr_fast" } else { "asr" }, 1);
        if translate {
            self.warm(if self.separate_mt() { "mt" } else { "llm" }, 1);
        } else if chat {
            self.warm("llm", 1);
        }
        // Respond looks in the notes, while notes are on.
        if respond {
            self.warm("embed", 1);
        }
    }

    /// One tiny real request, in the background; failures are ignored (a
    /// real request reports them). Only servers on this Mac: a cloud model
    /// has no weights here to page in, and each warm-up would be billed.
    fn warm(&self, name: &'static str, tries: usize) {
        self.warm_after(name, tries, WARM_GAP);
    }

    /// Whether this host warms its models (`--app`, unless
    /// OPENVOICE_WARM_UP=0).
    pub fn warms(&self) -> bool {
        self.warmed.is_some()
    }

    /// Whether the text model runs on this machine. One that does not gets
    /// no request the user did not make.
    pub fn llm_is_local(&self) -> bool {
        self.stage("llm").is_some_and(|route| local(&route.base))
    }

    /// While someone is talking with the Agent: macOS takes an idle model's
    /// memory back from the GPU after about 15 s, and the next answer then
    /// starts seconds late. The speech and text models, unless warmed in
    /// the last 4 s.
    pub fn keep_warm(&self) {
        let gap = Duration::from_secs(4);
        self.warm_after(if self.has_fast() { "asr_fast" } else { "asr" }, 1, gap);
        self.warm_after("llm", 1, gap);
    }

    fn warm_after(&self, name: &'static str, tries: usize, gap: Duration) {
        let Some(warmed) = &self.warmed else { return };
        let Some(route) = self.stage(name) else {
            return;
        };
        if !local(&route.base) {
            return;
        }
        /// Frees the stage however the warm-up ends.
        struct Running(Arc<Mutex<HashSet<&'static str>>>, &'static str);
        impl Drop for Running {
            fn drop(&mut self) {
                self.0.lock().unwrap().remove(self.1);
            }
        }
        {
            let mut warmed = warmed.lock().unwrap();
            if warmed.get(name).is_some_and(|at| at.elapsed() < gap) {
                return;
            }
            // One at a time for a stage: a server that takes longer than
            // the gap would get request upon request, which then compete
            // with the user's own.
            if !self.warming.lock().unwrap().insert(name) {
                return;
            }
            warmed.insert(name, Instant::now());
        }
        let (worker, running) = (self.clone(), Running(self.warming.clone(), name));
        tokio::spawn(async move {
            let _running = running;
            worker.warm_up(name, tries).await
        });
    }

    async fn warm_up(&self, name: &str, tries: usize) {
        let Some(route) = self.stage(name) else {
            return;
        };
        let model = &route.model;
        for attempt in 1..=tries {
            let request = if name.starts_with("asr") {
                // 1 s of a quiet 4 kHz square wave, as Python's WARM_AUDIO.
                let Ok(file) = Part::bytes(wav(&[0x40, 0x00, 0xc0, 0xff].repeat(8000)))
                    .file_name("warm.wav")
                    .mime_str("audio/wav")
                else {
                    return;
                };
                route
                    .request(&self.client, Method::POST, "/v1/audio/transcriptions")
                    .header(WORK, "warm")
                    .multipart(Form::new().text("model", model.clone()).part("file", file))
            } else if name == "embed" {
                let body = json!({"model":model,"input":["hi"]});
                route
                    .request(&self.client, Method::POST, "/v1/embeddings")
                    .header("Content-Type", "application/json")
                    .body(body.to_string())
            } else {
                let body = json!({"model":model,"messages":[{"role":"user","content":"Hi"}],"max_tokens":1});
                route
                    .request(&self.client, Method::POST, "/v1/chat/completions")
                    .header("Content-Type", "application/json")
                    .body(body.to_string())
            };
            // An answer, even an error status, ends it; only a server not
            // up yet is tried again.
            if let Ok(response) = request.send().await
                && response.bytes().await.is_ok()
            {
                return;
            }
            if attempt < tries {
                tokio::time::sleep(WARM_RETRY).await;
            }
        }
    }

    pub fn has_fast(&self) -> bool {
        self.fast.is_some()
    }

    /// The speech model a recognition names: the fast one only when asked
    /// for and present.
    pub fn asr_model(&self, fast: bool) -> &str {
        if fast && self.fast.is_some() {
            &self.models.fast
        } else {
            &self.models.asr
        }
    }

    /// `prompt`: the dictionary's terms, which the speech model takes as
    /// context, as from Python. `language`: the requested one, sent unless
    /// "auto", and reported when the server names none.
    /// The transcript and its language, with what a speech server on this
    /// Mac reported of its own times (`asr_queue`, `asr_infer`; an empty
    /// object otherwise). `work` tells such a server what the request is
    /// for, so `mlx_asr.py` serves a final before queued partials.
    pub async fn recognize(
        &self,
        pcm: &[u8],
        fast: bool,
        prompt: Option<&str>,
        requested: &str,
        work: Work,
    ) -> Result<(String, String, Value), &'static str> {
        let file = Part::bytes(wav(pcm))
            .file_name("input.wav")
            .mime_str("audio/wav")
            .map_err(|_| FAILED)?;
        let route = self.fast.as_ref().filter(|_| fast).unwrap_or(&self.asr);
        let mut form = Form::new().text("model", route.model.clone());
        if requested != "auto" {
            form = form.text("language", requested.to_owned());
        }
        if let Some(prompt) = prompt {
            form = form.text("prompt", prompt.to_owned());
        }
        let mut request = route
            .request(&self.client, Method::POST, "/v1/audio/transcriptions")
            .multipart(form.part("file", file));
        let here = local(&route.base);
        if here && work == Work::Partial {
            request = request.header(WORK, "partial");
        }
        let data = response_json(request, REPLY).await?;
        let mut times = json!({});
        for key in ["asr_queue", "asr_infer"] {
            if let Some(ms) = data["timings_ms"][key].as_u64().filter(|_| here) {
                times[key] = json!(ms);
            }
        }
        let mut text = data["text"].as_str().ok_or(FAILED)?;
        // As Python: real servers (llama-server, vLLM) send no `language`.
        // Qwen3-ASR may prefix "language English<asr_text>"; otherwise the
        // language is unknown ("auto") rather than a failed recognition.
        let mut language = requested;
        if let Some((prefix, rest)) = text.split_once("<asr_text>")
            && let Some(name) = prefix.strip_prefix("language ")
        {
            text = rest.trim_matches(crate::noise::space);
            language = match name.trim() {
                "English" => "en",
                "Chinese" => "zh",
                _ => language,
            };
        }
        // Absent or null: keep the above. A string must be 1–32 bytes; any
        // other type is a malformed reply.
        match data.get("language") {
            None | Some(Value::Null) => (),
            Some(Value::String(given)) if (1..=32).contains(&given.len()) => language = given,
            Some(_) => return Err(FAILED),
        }
        // As Python's str.strip: the transcript without surrounding
        // whitespace, including the ASCII separators U+001C–U+001F.
        Ok((
            text.trim_matches(crate::noise::space).into(),
            language.into(),
            times,
        ))
    }
    /// OPENVOICE_MAX_AUDIO_SECONDS: the longest dictation or utterance.
    pub fn seconds(&self) -> usize {
        self.seconds
    }

    pub fn can_polish(&self) -> bool {
        self.polish && self.chat.is_some()
    }

    pub fn can_summarize(&self) -> bool {
        self.summarize && self.chat.is_some()
    }

    /// Python's `room(k, wanted)`: `wanted` output tokens, capped at the
    /// context the model's server reports, which vLLM would otherwise
    /// refuse. A lookup that fails is tried again next time; one that works
    /// is kept, even when it names no context. `None` where Python's `min`
    /// raises (a context given as text, a list or an object): the request
    /// then fails, as Python's does.
    async fn room(&self, stage: &'static str, model: &str, wanted: u64) -> Option<Value> {
        self.stage(stage)?;
        match self.known_context(stage, model).await {
            Some(context) => capped(wanted, &context),
            None => Some(json!(wanted)),
        }
    }

    /// The context the model's server reports, kept once a lookup works;
    /// `None` while lookups fail. One that fails is tried again next time,
    /// unless it timed out: then not for `SLOW_LOOKUP`.
    async fn known_context(&self, stage: &'static str, model: &str) -> Option<Value> {
        let route = self.stage(stage)?;
        let key = (stage, model.to_owned());
        if let Some(context) = self.contexts.lock().unwrap().get(&key) {
            return Some(context.clone());
        }
        if self
            .slow
            .lock()
            .unwrap()
            .get(&key)
            .is_some_and(|at| at.elapsed() < SLOW_LOOKUP)
        {
            return None;
        }
        let found = match self.context(route, model).await {
            Ok(found) => found,
            Err(timed_out) => {
                if timed_out {
                    self.slow.lock().unwrap().insert(key, Instant::now());
                }
                return None;
            }
        };
        Some(
            self.contexts
                .lock()
                .unwrap()
                .entry(key)
                .or_insert(found)
                .clone(),
        )
    }

    /// `body` (translation, clean-up or a summary) with `max_tokens`:
    /// `wanted`, capped at what the model's context leaves once the prompt
    /// (`body["messages"]`) is in it. vLLM refuses a request whose prompt
    /// and `max_tokens` together pass the context, and sends what room is
    /// left when there is no `max_tokens`. So the cap is left out when the
    /// context leaves less than `MIN_OUTPUT` after the prompt, or is not a
    /// positive number (text, a list, an object, a negative number,
    /// `true`), instead of failing the request as `room` does. A context
    /// that is unknown (the lookup failed, or no context is listed) sends
    /// `wanted` when `cap_unknown`, as `room` does, and no cap otherwise:
    /// clean-up sent none before, and a server that hides its context may
    /// refuse a `wanted` larger than it.
    async fn budgeted(
        &self,
        mut body: Value,
        stage: &'static str,
        model: &str,
        wanted: u64,
        cap_unknown: bool,
    ) -> String {
        let messages = &body["messages"];
        if let Some(tokens) = self
            .budget(stage, model, wanted, cap_unknown, messages)
            .await
        {
            body["max_tokens"] = json!(tokens);
        }
        body.to_string()
    }

    async fn budget(
        &self,
        stage: &'static str,
        model: &str,
        wanted: u64,
        cap_unknown: bool,
        messages: &Value,
    ) -> Option<u64> {
        self.stage(stage)?;
        let unknown = cap_unknown.then_some(wanted);
        let Some(context) = self.known_context(stage, model).await else {
            return unknown;
        };
        let context = match &context {
            Value::Null | Value::Bool(false) => return unknown,
            Value::String(s) if s.is_empty() => return unknown,
            Value::Array(a) if a.is_empty() => return unknown,
            Value::Object(o) if o.is_empty() => return unknown,
            Value::Number(n) if n.as_f64() == Some(0.0) => return unknown,
            Value::Number(n) => match (n.as_u64(), n.as_f64()) {
                (Some(c), _) => c,
                (None, Some(c)) if c > 0.0 => c as u64,
                _ => return None,
            },
            _ => return None,
        };
        let left = context.checked_sub(prompt_tokens(messages) + PROMPT_MARGIN)?;
        (left >= MIN_OUTPUT).then_some(wanted.min(left))
    }

    /// Python's lookup: `next((row.get("max_model_len") for row in
    /// r.json()["data"] if row["id"] == model), None)`, whatever the
    /// status. An error where Python's raises: no JSON, no list of rows, or
    /// a row before the model's that is not an object with an `id`; `true`
    /// when the three seconds ran out.
    async fn context(&self, route: &Route, model: &str) -> Result<Value, bool> {
        let mut response = route
            .request(&self.client, Method::GET, "/v1/models")
            .timeout(Duration::from_secs(3))
            .send()
            .await
            .map_err(|e| e.is_timeout())?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| e.is_timeout())? {
            if body.len() + chunk.len() > MODEL_LIST {
                return Err(false);
            }
            body.extend_from_slice(&chunk);
        }
        let data: Value = serde_json::from_slice(&body).map_err(|_| false)?;
        let rows = data.get("data").and_then(Value::as_array).ok_or(false)?;
        for row in rows {
            let id = row.as_object().and_then(|row| row.get("id")).ok_or(false)?;
            if id == model {
                return Ok(row.get("max_model_len").cloned().unwrap_or(Value::Null));
            }
        }
        Ok(Value::Null)
    }

    pub async fn summarize(
        &self,
        source: &str,
        form: crate::summary::Form,
        dictionary: &crate::dictionary::Dictionary,
    ) -> Option<String> {
        if !self.can_summarize() {
            return None;
        }
        let route = self.chat.as_ref()?;
        let terms = dictionary.terms().collect::<Vec<_>>().join(", ");
        let body = crate::summary::request(source, form, &self.models.summary, &terms);
        let body = self
            .budgeted(body, "llm", &self.models.summary, 600, true)
            .await;
        let data = self
            .chat_response(route, body, CHAT_BODY + 2 * terms.len())
            .await?;
        let choice = &data["choices"][0];
        // Like Python, absent means stop. Explicit null or any other value fails.
        if choice
            .get("finish_reason")
            .is_some_and(|reason| reason != "stop")
        {
            return None;
        }
        // As Python: the tidied answer, kept only if the guard passes.
        let candidate = crate::summary::tidy(choice["message"]["content"].as_str()?);
        crate::summary::summarized(source, &candidate).then_some(candidate)
    }

    pub fn can_translate(&self) -> bool {
        self.mt.is_some()
    }

    /// `kept`: what replacements wrote, kept as written after the
    /// dictionary's terms, as Python's `[*opts.dictionary, *kept]`.
    /// Whether a clean-up model is configured, which translate mode uses
    /// to resolve a spoken self-correction first.
    pub fn has_chat(&self) -> bool {
        self.chat.is_some()
    }

    /// Python's `translate`: `source` into `target` (a code from
    /// `translate::LANGUAGES`), with the dictionary's terms and `kept`
    /// (what replacements wrote) as Hy-MT2's terminology. `None` when the
    /// model fails or its answer is empty or a runaway.
    pub async fn translate(
        &self,
        source: &str,
        target: &str,
        dictionary: &crate::dictionary::Dictionary,
        kept: &[&str],
    ) -> Option<String> {
        let route = self.mt.as_ref()?;
        let language = crate::translate::name(target)?;
        let terms = dictionary
            .terms()
            .chain(kept.iter().copied())
            .map(|t| format!("{t} translates to {t}"))
            .collect::<Vec<_>>()
            .join("\n");
        // About 2 tokens per source character leaves room for any script.
        let wanted = 2 * source.chars().count() as u64 + 64;
        let body = json!({
            "model": self.models.mt,
            "messages": crate::translate::messages(source, language, &terms),
            "temperature": 0,
        });
        let body = self
            .budgeted(body, "mt", &self.models.mt, wanted, true)
            .await;
        let data = self
            .chat_response(route, body, CHAT_BODY + 2 * (terms.len() + source.len()))
            .await?;
        let choice = &data["choices"][0];
        // As Python: absent means stop.
        if choice
            .get("finish_reason")
            .is_some_and(|reason| reason != "stop")
        {
            return None;
        }
        let candidate = choice["message"]["content"].as_str()?;
        crate::translate::translated(source, candidate).then(|| candidate.trim().to_owned())
    }

    /// The clean-up model's edit of `raw`, or `None` when it fails or the
    /// guard refuses it, as Python's `clean`.
    pub async fn clean(
        &self,
        raw: &str,
        settings: &str,
        dictionary: &crate::dictionary::Dictionary,
    ) -> Option<String> {
        let route = self.chat.as_ref()?;
        // As translation: an edit is about as long as the transcript, so a
        // reply that answers it or loops is cut off and the raw text kept.
        let wanted = 2 * raw.chars().count() as u64 + 64;
        let body = json!({
            "model": self.models.llm,
            "messages": crate::polish::messages(raw, settings),
            "temperature": 0,
        });
        let body = self
            .budgeted(body, "llm", &self.models.llm, wanted, false)
            .await;
        // The options are at most 1 MiB, so this bounds the request.
        let data = self.chat_response(route, body, 2 << 20).await?;
        let choice = &data["choices"][0];
        if choice
            .get("finish_reason")
            .is_some_and(|reason| reason != "stop")
        {
            return None;
        }
        let candidate = choice["message"]["content"].as_str()?;
        crate::polish::accepted(raw, candidate, dictionary).then(|| candidate.trim().to_owned())
    }

    /// A streamed chat completion on the text model (respond mode): the
    /// response, once the server accepted the request.
    /// `room` for respond's model on the chat endpoint; `wanted` when
    /// there is none, and the request then fails as it is sent.
    pub async fn chat_room(&self, wanted: u64) -> Option<Value> {
        if self.chat.is_some() {
            self.room("llm", &self.models.llm, wanted).await
        } else {
            Some(json!(wanted))
        }
    }

    /// Labs: this host has a computer-use model (OPENVOICE_LABS=1).
    pub fn has_cua(&self) -> bool {
        self.cua.is_some()
    }

    /// The computer-use model runs on this Mac.
    pub fn cua_local(&self) -> bool {
        self.cua.as_ref().is_some_and(|route| local(&route.base))
    }

    /// A done task's line is written from the screen, and a text model off
    /// this Mac that isn't also the computer-use model has no consent to
    /// see it.
    pub fn screen_stays_from_chat(&self) -> bool {
        match (&self.chat, &self.cua) {
            (Some(chat), Some(cua)) => hidden_from(chat, cua),
            _ => false,
        }
    }

    /// One chat request to the computer-use model, which gets its name
    /// here: the status and the body (at most 1 MiB), or `None` when the
    /// server cannot be reached.
    pub async fn cua_chat(&self, mut body: Value) -> Option<(u16, String)> {
        let route = self.cua.as_ref()?;
        body["model"] = json!(route.model);
        let mut response = route
            .request(&self.client, Method::POST, "/v1/chat/completions")
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .ok()?;
        let (status, mut text) = (response.status().as_u16(), Vec::new());
        while let Some(chunk) = response.chunk().await.ok()? {
            if text.len() + chunk.len() > 1 << 20 {
                return None;
            }
            text.extend_from_slice(&chunk);
        }
        Some((status, String::from_utf8(text).ok()?))
    }

    /// One short answer from the text model (not streamed).
    pub async fn chat_once(&self, body: Value) -> Option<Value> {
        self.chat_response(self.chat.as_ref()?, body.to_string(), 1 << 20)
            .await
    }

    pub async fn chat_stream(&self, body: String) -> Option<reqwest::Response> {
        let route = self.chat.as_ref()?;
        let response = route
            .request(&self.client, Method::POST, "/v1/chat/completions")
            .header("Content-Type", "application/json")
            .body(body)
            .send()
            .await
            .ok()?;
        response.status().is_success().then_some(response)
    }

    /// `limit`: 8 KiB for the transcript's part, plus room for the terms
    /// (twice their size, for JSON escaping).
    async fn chat_response(&self, route: &Route, body: String, limit: usize) -> Option<Value> {
        if body.len() > limit {
            return None;
        }
        let request = route
            .request(&self.client, Method::POST, "/v1/chat/completions")
            .header("Content-Type", "application/json")
            .body(body);
        response_json(request, REPLY).await.ok()
    }
}

/// A high estimate of the tokens `messages` take: a token for every
/// three ASCII characters (English runs about four), and one for every
/// other character (Chinese runs under one). Close enough to leave the
/// reply room; `PROMPT_MARGIN` covers the chat template.
fn prompt_tokens(messages: &Value) -> u64 {
    let Some(messages) = messages.as_array() else {
        return 0;
    };
    let (mut ascii, mut other) = (0u64, 0u64);
    for message in messages {
        for c in message["content"].as_str().unwrap_or_default().chars() {
            if c.is_ascii() {
                ascii += 1;
            } else {
                other += 1;
            }
        }
    }
    ascii.div_ceil(3) + other
}

/// Python's `min(wanted, context or wanted)`: a context that is 0, null,
/// false or empty leaves `wanted`; a number or `true` (1) below it is sent
/// as given; text, a list or an object makes Python raise.
fn capped(wanted: u64, context: &Value) -> Option<Value> {
    let below = match context {
        Value::Null | Value::Bool(false) => false,
        Value::Bool(true) => wanted > 1,
        Value::Number(n) => match (n.as_u64(), n.as_i64(), n.as_f64()) {
            (Some(c), ..) => c != 0 && c < wanted,
            (None, Some(_), _) => true,
            (_, _, Some(c)) => c != 0.0 && c < wanted as f64,
            _ => false,
        },
        Value::String(s) if s.is_empty() => false,
        Value::Array(a) if a.is_empty() => false,
        Value::Object(o) if o.is_empty() => false,
        _ => return None,
    };
    Some(if below {
        context.clone()
    } else {
        json!(wanted)
    })
}

async fn response_json(
    request: reqwest::RequestBuilder,
    limit: usize,
) -> Result<Value, &'static str> {
    let mut response = request.send().await.map_err(|_| UNAVAILABLE)?;
    match response.status().as_u16() {
        200 => (),
        503 => return Err(UNAVAILABLE),
        _ => return Err(FAILED),
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| UNAVAILABLE)? {
        if body.len() + chunk.len() > limit {
            return Err(FAILED);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| FAILED)
}

// PCM16 LE mono, 16 kHz. The session cap keeps both RIFF sizes within u32.
fn wav(pcm: &[u8]) -> Vec<u8> {
    let len = pcm.len() as u32;
    let mut data = Vec::with_capacity(44 + pcm.len());
    data.extend(b"RIFF");
    data.extend((36 + len).to_le_bytes());
    data.extend(b"WAVEfmt ");
    data.extend(16u32.to_le_bytes());
    data.extend(1u16.to_le_bytes());
    data.extend(1u16.to_le_bytes());
    data.extend(16000u32.to_le_bytes());
    data.extend(32000u32.to_le_bytes());
    data.extend(2u16.to_le_bytes());
    data.extend(16u16.to_le_bytes());
    data.extend(b"data");
    data.extend(len.to_le_bytes());
    data.extend(pcm);
    data
}

/// A server's host name, as Python's `Route.host`: lowercase, IPv6
/// without brackets.
fn host(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.trim_matches(['[', ']']).to_owned()))
        .unwrap_or_default()
}

/// What a speech request is for: `mlx_asr.py` serves a waiting final before
/// queued partials, then warm-ups (the latter sent only by `warm_up`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Work {
    Final,
    Partial,
}

/// The header that says it, sent only to a speech server on this Mac. A
/// request without it is a final.
const WORK: &str = "X-OpenVoice-Work";

/// Whether what a task read on the screen stays from the text model: it is
/// off this Mac and is not the computer-use model itself. Another model on
/// the same server is another model (the prototype compared the servers
/// only).
fn hidden_from(chat: &Route, cua: &Route) -> bool {
    !local(&chat.base) && (chat.base != cua.base || chat.model != cua.model)
}

/// On this Mac, as Python's `Route.local`.
fn local(url: &str) -> bool {
    matches!(host(url).as_str(), "127.0.0.1" | "localhost" | "::1")
}

#[cfg(test)]
mod room_tests {
    use super::capped;
    use serde_json::{Value, json};

    /// Python's `min(400, context or 400)` for each kind of JSON value, as
    /// Python 3.12 gives it; `None` where it raises.
    #[test]
    fn the_cap_is_pythons_min() {
        for (context, python) in [
            ("null", Some("400")),
            ("false", Some("400")),
            ("true", Some("true")),
            ("0", Some("400")),
            ("0.0", Some("400")),
            ("-0.0", Some("400")),
            (r#""""#, Some("400")),
            ("[]", Some("400")),
            ("{}", Some("400")),
            ("300", Some("300")),
            ("400", Some("400")),
            ("1000", Some("400")),
            ("-1", Some("-1")),
            ("300.5", Some("300.5")),
            ("1e3", Some("400")),
            (r#""4096""#, None),
            ("[1]", None),
            (r#"{"a":1}"#, None),
        ] {
            let context: Value = serde_json::from_str(context).unwrap();
            let python = python.map(|p| serde_json::from_str::<Value>(p).unwrap());
            assert_eq!(capped(400, &context), python, "{context}");
        }
        assert_eq!(capped(400, &json!(399)), Some(json!(399)));
    }
}

#[cfg(test)]
mod screen_tests {
    use super::{Route, hidden_from};

    fn route(base: &str, model: &str) -> Route {
        Route {
            base: base.into(),
            model: model.into(),
            key: None,
        }
    }

    #[test]
    fn the_screen_stays_from_a_text_model_off_this_mac_that_does_not_drive_it() {
        let cloud = route("https://models.example", "text");
        // The same model on the same server drives the Mac itself: it has seen the screen.
        assert!(!hidden_from(&cloud, &cloud));
        assert!(hidden_from(
            &cloud,
            &route("http://127.0.0.1:8108", "local")
        ));
        // Another model on the same server is another model.
        assert!(hidden_from(
            &cloud,
            &route("https://models.example", "vision")
        ));
        // A text model on this Mac may see it, whatever drives the Mac.
        let here = route("http://127.0.0.1:8101", "text");
        assert!(!hidden_from(&here, &cloud));
        assert!(!hidden_from(&here, &here));
    }
}
