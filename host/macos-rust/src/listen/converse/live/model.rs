// The live models a talk can go to, each on a server of its own on this
// machine, and what they have in common for live.rs: they are given the
// microphone, and say what they do (`Said`). OPENVOICE_LIVE_URL tells them
// apart:
//
// - `ws://…/ws/amphionlive`: AmphionLive-1.0.
// - `ws://…/backend`: MiniCPM-o 5.5 on llama.cpp-omni, once its `omni_init`
//   was called. It hears 1 s at a time.
// - `http://127.0.0.1:…`: LLaDA3.0-Live on llada3-live-mlx. It hears 400 ms
//   at a time, and answers each with what it does meanwhile.
use super::{INTERNAL, RATE, READY, Result, TAKEN};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{collections::VecDeque, time::Duration};
use tokio::{net::TcpStream, sync::mpsc, task::JoinHandle, time::timeout};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// It reads the microphone all the time: one that does not take a message
/// for this long hangs.
const TAKES: Duration = Duration::from_secs(2);
/// 16-bit samples of the microphone at 16 kHz: 1 s, and 400 ms.
const SECOND: usize = 32000;
const TICK: usize = 12800;
/// Ticks LLaDA3.0-Live may be behind: 4 s.
const BEHIND: usize = 10;

/// What a live model does.
pub(super) enum Said {
    /// It starts to answer.
    Started,
    Text(String),
    /// 24 kHz mono 16-bit PCM.
    Voice(Vec<u8>),
    /// It stops for the user.
    Yields,
    /// It listens to the user, who may be talking over the end of its voice.
    /// `answering`: that ends its answer.
    Listens {
        answering: bool,
    },
    /// It has nothing more to say.
    Rests,
    /// All of the answer was spoken.
    Done,
    /// The end of its voice was sent: it wants to know when it was played.
    Sent(Option<String>),
}

pub(super) enum Model {
    Amphion {
        socket: Socket,
        /// How many of its samples make one of the client's.
        step: usize,
    },
    MiniCpm {
        socket: Socket,
        block: Vec<u8>,
        said: VecDeque<Said>,
        answering: bool,
    },
    Llada {
        block: Vec<u8>,
        ticks: mpsc::Sender<Vec<u8>>,
        said: mpsc::Receiver<Result<Said>>,
        calls: JoinHandle<()>,
    },
}

impl Drop for Model {
    fn drop(&mut self) {
        if let Self::Llada { calls, .. } = self {
            calls.abort(); // its server ends the call when the next begins
        }
    }
}

/// A new conversation with the model.
pub(super) async fn open(url: &str, language: &str) -> Result<Model> {
    let opening = async {
        if url.starts_with("http:") {
            return llada(url, language).await;
        }
        let (socket, _) = connect_async(url).await.map_err(|_| INTERNAL)?;
        if url.ends_with("/backend") {
            minicpm(socket).await
        } else {
            amphion(socket, language).await
        }
    };
    timeout(READY, opening).await.map_err(|_| INTERNAL)?
}

impl Model {
    /// The microphone, as it comes.
    pub(super) async fn hear(&mut self, pcm: axum::body::Bytes) -> Result<()> {
        match self {
            Self::Amphion { socket, .. } => pass(socket, tungstenite::Message::Binary(pcm)).await,
            Self::MiniCpm { socket, block, .. } => {
                block.extend_from_slice(&pcm);
                while block.len() >= SECOND {
                    let rest = block.split_off(SECOND);
                    let second: Vec<u8> = std::mem::replace(block, rest)
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .flat_map(|b| (f32::from(i16::from_le_bytes(*b)) / 32768.0).to_le_bytes())
                        .collect();
                    let input = json!({"type":"input.append",
                                       "input":{"audio_base64":BASE64.encode(second)}});
                    tell(socket, input).await?;
                }
                Ok(())
            }
            Self::Llada { block, ticks, .. } => {
                block.extend_from_slice(&pcm);
                while block.len() >= TICK {
                    let rest = block.split_off(TICK);
                    let tick = std::mem::replace(block, rest);
                    // Full: it no longer keeps up with the user.
                    ticks.try_send(tick).map_err(|_| INTERNAL)?;
                }
                Ok(())
            }
        }
    }

    /// The end of its voice (`Said::Sent`) was played.
    pub(super) async fn played(&mut self, id: String) -> Result<()> {
        match self {
            Self::Amphion { socket, .. } => {
                tell(socket, json!({"type":"playback.drained","id":id})).await
            }
            _ => Ok(()),
        }
    }

    /// What it does next. Nothing is lost when this is dropped.
    pub(super) async fn next(&mut self) -> Result<Said> {
        match self {
            Self::Amphion { socket, step } => loop {
                let message = match read(socket).await? {
                    tungstenite::Message::Binary(pcm) => {
                        // It is made at 24 kHz and only then stretched to
                        // 48 kHz, so nothing is lost.
                        let pcm = pcm.chunks_exact(2 * *step);
                        return Ok(Said::Voice(pcm.flat_map(|s| [s[0], s[1]]).collect()));
                    }
                    tungstenite::Message::Text(text) => parse(&text)?,
                    _ => continue,
                };
                let id = || message["id"].as_str().map(str::to_owned);
                return Ok(match message["type"].as_str() {
                    Some("reply.started") => Said::Started,
                    Some("reply.text") => {
                        Said::Text(message["delta"].as_str().unwrap_or_default().to_owned())
                    }
                    Some("yield") => Said::Yields,
                    Some("reply.done") if message["reason"] != "yield" => Said::Done,
                    Some("audio.end") => Said::Sent(id()),
                    _ => continue,
                });
            },
            Self::MiniCpm {
                socket,
                said,
                answering,
                ..
            } => loop {
                if let Some(next) = said.pop_front() {
                    return Ok(next);
                }
                let tungstenite::Message::Text(text) = read(socket).await? else {
                    continue;
                };
                let message = parse(&text)?;
                if message["type"] == "session.closed" {
                    return Err(INTERNAL);
                }
                match message["kind"].as_str() {
                    Some("text") => {
                        if !std::mem::replace(answering, true) {
                            said.push_back(Said::Started);
                        }
                        let text = message["text"].as_str().unwrap_or_default();
                        said.push_back(Said::Text(text.to_owned()));
                    }
                    // Its voice follows the words. Without any it is what is
                    // left of an answer that was stopped.
                    Some("audio") if *answering => {
                        let pcm = decoded(&message["audio"])?;
                        let pcm = pcm.as_chunks::<4>().0.iter().flat_map(|b| {
                            let sample = f32::from_le_bytes(*b).clamp(-1.0, 1.0);
                            ((sample * 32767.0) as i16).to_le_bytes()
                        });
                        return Ok(Said::Voice(pcm.collect()));
                    }
                    Some("listen") if std::mem::take(answering) => return Ok(Said::Rests),
                    _ => {}
                }
            },
            Self::Llada { said, .. } => said.recv().await.unwrap_or(Err(INTERNAL)),
        }
    }
}

async fn amphion(mut socket: Socket, language: &str) -> Result<Model> {
    let start = json!({"type":"session.start","mode":"qa","prompt_language":language,
                       "playback_feedback":true});
    tell(&mut socket, start).await?;
    let ready = until(&mut socket, "session.ready").await?;
    let rate = ready["output_sample_rate"].as_u64().unwrap_or(0) as usize;
    let step = rate / RATE as usize;
    if step > 0 && rate.is_multiple_of(RATE as usize) {
        Ok(Model::Amphion { socket, step })
    } else {
        Err(INTERNAL)
    }
}

async fn minicpm(mut socket: Socket) -> Result<Model> {
    let start = json!({"type":"session.init","payload":{"mode":"full_duplex"}});
    tell(&mut socket, start).await?;
    until(&mut socket, "session.created").await?;
    Ok(Model::MiniCpm {
        socket,
        block: Vec::new(),
        said: VecDeque::new(),
        answering: false,
    })
}

async fn llada(url: &str, language: &str) -> Result<Model> {
    let url = url.trim_end_matches('/').to_owned();
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| INTERNAL)?;
    let start = json!({"language":language,"expressive":false}).to_string();
    let session = ask(&client, &url, "start", "", start.into_bytes(), READY).await?["session"]
        .as_str()
        .ok_or(INTERNAL)?
        .to_owned();
    let (ticks, mut heard) = mpsc::channel::<Vec<u8>>(BEHIND);
    let (tell, said) = mpsc::channel(4 * BEHIND);
    let calls = tokio::spawn(async move {
        // `ended`: its words are complete, and the voice is still coming.
        let (mut answering, mut ended) = (false, false);
        while let Some(tick) = heard.recv().await {
            let reply = ask(&client, &url, "step", &session, tick, TAKES * 2).await;
            let said = reply.and_then(|r| did(&r, &mut answering, &mut ended));
            let failed = said.is_err();
            for one in said.map_or_else(|e| vec![Err(e)], |s| s.into_iter().map(Ok).collect()) {
                if tell.send(one).await.is_err() {
                    return;
                }
            }
            if failed {
                return;
            }
        }
    });
    Ok(Model::Llada {
        block: Vec::new(),
        ticks,
        said,
        calls,
    })
}

/// What LLaDA3.0-Live did in one tick.
fn did(reply: &Value, answering: &mut bool, ended: &mut bool) -> Result<Vec<Said>> {
    let (text, pcm) = (
        reply["text"].as_str().unwrap_or_default(),
        decoded(&reply["pcm"])?,
    );
    let mut said = Vec::new();
    match reply["state"].as_str() {
        Some("listen") => {
            *ended = false;
            let answering = std::mem::take(answering);
            return Ok(vec![Said::Listens { answering }]);
        }
        // shortcut: its own "mm-hm" while the user speaks is not played:
        // the client would take it for an answer.
        Some("backchannel") => return Ok(said),
        _ => {}
    }
    if !text.is_empty() {
        if !std::mem::replace(answering, true) {
            said.push(Said::Started);
        }
        said.push(Said::Text(text.to_owned()));
    }
    *ended |= *answering && reply["end"] == true;
    if !pcm.is_empty() && *answering {
        said.push(Said::Voice(pcm));
    } else if std::mem::take(ended) {
        *answering = false;
        said.push(Said::Done);
    }
    Ok(said)
}

/// One request to LLaDA3.0-Live's server, which takes them only from its
/// own page. Without what was played (the second half of a tick): the
/// client has removed its voice from the microphone already.
async fn ask(
    client: &reqwest::Client,
    url: &str,
    path: &str,
    session: &str,
    body: Vec<u8>,
    within: Duration,
) -> Result<Value> {
    let answer = client
        .post(format!("{url}/{path}"))
        .header("Origin", url)
        .header("X-Live", "1")
        .header("X-Session", session)
        .timeout(within)
        .body(body)
        .send()
        .await
        .map_err(|_| INTERNAL)?;
    if !answer.status().is_success() {
        return Err(INTERNAL);
    }
    let body = answer.bytes().await.map_err(|_| INTERNAL)?;
    serde_json::from_slice(&body).map_err(|_| INTERNAL)
}

fn decoded(base64: &Value) -> Result<Vec<u8>> {
    let text = base64.as_str().unwrap_or_default();
    BASE64.decode(text).map_err(|_| INTERNAL)
}

/// A message of the model's; its errors end the session.
fn parse(text: &str) -> Result<Value> {
    let message: Value = serde_json::from_str(text).map_err(|_| INTERNAL)?;
    if message["type"] != "error" {
        return Ok(message);
    }
    let taken = message["message"]
        .as_str()
        .is_some_and(|m| m.contains("another session"));
    Err(if taken { TAKEN } else { INTERNAL })
}

async fn read(socket: &mut Socket) -> Result<tungstenite::Message> {
    match socket.next().await {
        Some(Ok(tungstenite::Message::Close(_)) | Err(_)) | None => Err(INTERNAL),
        Some(Ok(message)) => Ok(message),
    }
}

/// The message of this type; those before it say nothing yet.
async fn until(socket: &mut Socket, kind: &str) -> Result<Value> {
    loop {
        if let tungstenite::Message::Text(text) = read(socket).await? {
            let message = parse(&text)?;
            if message["type"] == kind {
                return Ok(message);
            }
        }
    }
}

async fn tell(socket: &mut Socket, message: Value) -> Result<()> {
    pass(socket, tungstenite::Message::text(message.to_string())).await
}

async fn pass(socket: &mut Socket, message: tungstenite::Message) -> Result<()> {
    timeout(TAKES, socket.send(message))
        .await
        .map_err(|_| INTERNAL)?
        .map_err(|_| INTERNAL)
}
