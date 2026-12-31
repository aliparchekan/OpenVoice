// The models behind a talk, apart from the session that runs it
// (converse.rs). The session knows the socket, the turns, interruptions,
// the wait before an action and the history; it reaches the models only
// through `Engine`: what was said, the answer to a turn, and the voice for
// a piece of it.
//
// It is a pipeline of three model servers: speech to text, the text model,
// and a voice. A model that hears and speaks by itself also decides the
// turns, so it has a session of its own (live.rs), which only uses `hear`.
use super::{
    super::{Failure, Options, Result, Waiter, process},
    Answering,
};
use crate::{
    noise,
    respond::{self, Turn},
    talk::{for_voice, quiet_start},
    worker::{Work, Worker},
};
use serde_json::Value;
use tokio::sync::{mpsc, watch};

/// The voices the speech model is told by name; others go without a hint.
const VOICES: [(&str, &str); 10] = [
    ("en", "English"),
    ("zh", "Chinese"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("de", "German"),
    ("fr", "French"),
    ("ru", "Russian"),
    ("pt", "Portuguese"),
    ("es", "Spanish"),
    ("it", "Italian"),
];

pub(super) struct Engine {
    worker: Worker,
    options: Options,
}

impl Engine {
    pub(super) fn new(worker: &Worker, mut options: Options) -> Self {
        // A talk uses the fast speech model whenever there is one.
        options.fast = worker.has_fast();
        Self {
            worker: worker.clone(),
            options,
        }
    }

    /// What was said in `pcm`, for a quick look: live text, words over the
    /// voice, a yes or no. As a transcription: without coughs, then with
    /// the shortcuts. Empty when nothing was said, or recognition failed.
    pub(super) async fn hear(&self, pcm: Vec<u8>) -> String {
        self.recognize(pcm).await.unwrap_or_default()
    }

    /// The same, where a failure is not the same as no words: its code.
    pub(super) async fn recognize(
        &self,
        pcm: Vec<u8>,
    ) -> std::result::Result<String, &'static str> {
        if pcm.iter().all(|&b| b == 0) {
            return Ok(String::new());
        }
        let options = &self.options;
        let prompt = options.dictionary.prompt();
        let heard = self
            .worker
            .recognize(
                &pcm,
                options.fast,
                prompt.as_deref(),
                &options.language,
                Work::Final,
            )
            .await;
        heard.map(|(raw, ..)| options.replacements.apply(&noise::without_noise(&raw)))
    }

    /// Whether what was heard during `talk` was said to the assistant;
    /// `new`: by a voice that has not talked to it before.
    pub(super) async fn for_us(&self, talk: &[Value], heard: &str, new: bool) -> bool {
        respond::for_us(&self.worker, talk, heard, new).await
    }

    /// Whether what is said stays on this machine when the text model reads it.
    pub(super) fn text_is_local(&self) -> bool {
        self.worker.llm_is_local()
    }

    /// Recognises a turn and writes its answer, as any respond-mode
    /// request. `answering` is told what was heard and each event of the
    /// answer as it comes, and may end it (`Err`) when there is nothing to
    /// answer.
    pub(super) async fn answer(
        &self,
        turn: usize,
        pcm: &[u8],
        answering: &mut Answering,
    ) -> Result<std::result::Result<Value, Failure>> {
        let mut waiter = Waiter::Talk(answering);
        process(&mut waiter, &self.worker, turn, pcm, &self.options).await
    }

    /// The voice for one piece of an answer, as it is made. `None` when
    /// the speech model can't be reached or refuses.
    pub(super) async fn voice(&self, text: &str) -> Option<Voice> {
        let language = self.options.output_language.and_then(|code| {
            let code = code.split('-').next().unwrap_or(code).to_lowercase();
            VOICES.iter().find(|v| v.0 == code).map(|v| v.1)
        });
        let response = self.worker.speak(&for_voice(text), "", language).await?;
        Some(Voice {
            response,
            lead: true,
            odd: Vec::new(),
        })
    }

    /// Whether this host warms its models.
    pub(super) fn warms(&self) -> bool {
        self.worker.warms()
    }

    /// The text model reads its instructions and tools now, not after the
    /// user's first question (1.4 s with tools). The answer is thrown away,
    /// and nothing can be done for it: what an action waits for never comes.
    /// Only for a model on this machine, as every warm-up.
    pub(super) async fn prime(&self, past: Vec<Value>) {
        if !self.worker.llm_is_local() {
            return;
        }
        let mut hello = self.options.ask("Hello", &[]);
        hello.spoken = Some(respond::Spoken {
            finished: watch::channel(false).1,
            past,
            carried: false,
        });
        respond::respond(&self.worker, &hello, &[], None).await;
        // And the question the first words are asked about.
        self.for_us(&[], "Hello", false).await;
    }

    /// The text model reads the conversation and what the user has said of
    /// this turn so far, while they go on: only the last words are then left
    /// to read. It is stopped at the first word it writes. Nothing can be
    /// done for it, as in `prime`, and no lookup is made: every tool waits
    /// for a `finished` that never comes.
    pub(super) async fn read_ahead(
        &self,
        said: &str,
        history: &[Turn],
        past: Vec<Value>,
        carried: bool,
    ) {
        if !self.worker.llm_is_local() {
            return;
        }
        let mut ask = self.options.ask(said, history);
        ask.spoken = Some(respond::Spoken {
            finished: watch::channel(false).1,
            past,
            carried,
        });
        let (events, mut written) = mpsc::unbounded_channel();
        tokio::select! {
            _ = respond::respond(&self.worker, &ask, &[], Some(&events)) => {}
            // `private` comes before the model is asked.
            () = async { while written.recv().await.is_some_and(|(kind, _)| kind == "private") {} } => {}
        }
    }

    pub(super) fn keep_warm(&self) {
        self.worker.keep_warm();
    }
}

/// The voice of one piece of an answer: 24 kHz mono 16-bit PCM.
pub(super) struct Voice {
    response: reqwest::Response,
    /// Nothing but silence has come yet.
    lead: bool,
    /// Half a sample, when a network piece ends inside one.
    odd: Vec<u8>,
}

impl Voice {
    /// The next audio, in whole samples; `Ok(None)` at its end, `Err` when
    /// the speech model failed. The voice starts most pieces with up to
    /// 0.45 s of silence, which is left out.
    pub(super) async fn next(&mut self) -> std::result::Result<Option<Vec<u8>>, ()> {
        loop {
            let Some(piece) = self.response.chunk().await.map_err(|_| ())? else {
                return Ok(None);
            };
            let mut pcm = [self.odd.as_slice(), &piece].concat();
            self.odd = pcm.split_off(pcm.len() - pcm.len() % 2);
            if self.lead {
                pcm.drain(..quiet_start(&pcm));
            }
            if !pcm.is_empty() {
                self.lead = false;
                return Ok(Some(pcm));
            }
        }
    }
}
