// The built-in lookups the respond-mode model may call, only with
// OPENVOICE_TOOLS=1: the query leaves this machine. As Python's tools.py.
use serde_json::{Value, json};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(8);
const MAX_BODY: usize = 1 << 20;

pub fn specs() -> Vec<Value> {
    vec![
        json!({"type": "function", "function": {
            "name": "get_weather",
            "description": "Current weather and today's forecast for a city. Use for any weather question.",
            "parameters": {"type": "object", "properties": {"location": {"type": "string", "description": "City, e.g. Toronto"}},
                           "required": ["location"]}}}),
        json!({"type": "function", "function": {
            "name": "web_search",
            "description": "Look up facts and recent events you do not know (Wikipedia). Returns article summaries.",
            "parameters": {"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]}}}),
    ]
}

/// The lookups' client. Wikimedia's robot policy wants a contact in the
/// User-Agent (OPENVOICE_CONTACT, which the app sets).
pub fn client() -> std::io::Result<reqwest::Client> {
    let contact = std::env::var("OPENVOICE_CONTACT")
        .ok()
        .filter(|c| !c.is_empty())
        .map(|c| format!(" (+{c})"))
        .unwrap_or_default();
    reqwest::Client::builder()
        .user_agent(format!("OpenVoice/0.1{contact}"))
        .timeout(TIMEOUT)
        .build()
        .map_err(std::io::Error::other)
}

async fn get_json(client: &reqwest::Client, url: reqwest::Url) -> Option<Value> {
    let mut response = client.get(url).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > MAX_BODY {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).ok()
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

async fn get_weather(client: &reqwest::Client, location: &str) -> Option<String> {
    let mut url = reqwest::Url::parse("https://wttr.in/").ok()?;
    // One path segment, as Python's quote(safe=""): "a/b" stays one.
    url.path_segments_mut().ok()?.pop_if_empty().push(location);
    url.query_pairs_mut().append_pair("format", "j1");
    let d = get_json(client, url).await?;
    let now = d["current_condition"].get(0)?;
    let area = d["nearest_area"][0]["areaName"][0]["value"]
        .as_str()
        .unwrap_or(location)
        .to_owned();
    let labels = ["Today", "Tomorrow", "Day after"];
    let mut days = Vec::new();
    for (label, day) in labels.iter().zip(d["weather"].as_array()?) {
        let hourly = day["hourly"].as_array().filter(|h| !h.is_empty());
        let sky = hourly
            .and_then(|h| h[h.len() / 2]["weatherDesc"][0]["value"].as_str())
            .unwrap_or_default();
        let mut line = format!(
            "{label} ({}): {}–{}°C",
            text(&day["date"]),
            text(day.get("mintempC")?),
            text(day.get("maxtempC")?)
        );
        if !sky.is_empty() {
            line += &format!(", {sky}");
        }
        days.push(line);
    }
    Some(format!(
        "{area} now: {}, {}°C (feels {}°C), humidity {}%, wind {} km/h. {}.",
        now["weatherDesc"][0]["value"].as_str()?,
        text(now.get("temp_C")?),
        text(now.get("FeelsLikeC")?),
        text(now.get("humidity")?),
        text(now.get("windspeedKmph")?),
        days.join("; ")
    ))
}

async fn web_search(client: &reqwest::Client, query: &str) -> Option<String> {
    // Wikipedia's API: no key, and one request returns three summaries.
    let url = reqwest::Url::parse_with_params(
        "https://en.wikipedia.org/w/api.php",
        [
            ("action", "query"),
            ("generator", "search"),
            ("gsrsearch", query),
            ("gsrlimit", "3"),
            ("prop", "extracts"),
            ("exintro", "1"),
            ("explaintext", "1"),
            ("exchars", "900"),
            ("format", "json"),
        ],
    )
    .ok()?;
    let d = get_json(client, url).await?;
    let mut pages: Vec<&Value> = d["query"]["pages"]
        .as_object()
        .map(|p| p.values().collect())
        .unwrap_or_default();
    pages.sort_by_key(|p| p["index"].as_i64().unwrap_or(0));
    let found = pages
        .iter()
        .map(|p| {
            format!(
                "{}: {}",
                text(&p["title"]),
                p["extract"].as_str().unwrap_or_default().trim()
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    Some(if found.is_empty() {
        "No results.".into()
    } else {
        found
    })
}

pub async fn run(client: Option<&reqwest::Client>, name: &str, args: &Value) -> String {
    let arg = |key: &str| match &args[key] {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    let result = match (client, name) {
        (Some(client), "get_weather") => get_weather(client, &arg("location")).await,
        (Some(client), "web_search") => web_search(client, &arg("query")).await,
        _ => return format!("Unknown tool {name}."),
    };
    result.unwrap_or_else(|| failed(name))
}

/// What the model is told when a lookup could not be made.
pub fn failed(name: &str) -> String {
    format!("The {name} lookup failed. Say you could not look it up.")
}
