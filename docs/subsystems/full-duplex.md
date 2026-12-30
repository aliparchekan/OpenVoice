# Full-Duplex

Status: Labs, off by default, until the Converse milestone. In the macOS Rust host (`host/macos-rust`, `src/listen/converse.rs` and `src/talk.rs`); the Python host does not have it. The macOS app uses it in its talk window (Settings → Labs, off by default). The protocol is in the [reference](../reference.md#websocket-get-v1listen-the-streaming-route) ("Talking").

**Owns:** talking with the Agent. The answers of a respond-mode session are spoken, and the user can talk over them. **Not a mode of its own:** it is Agent with a voice, so the same questions, tools, confirmations and history.

## What changed

Before, a session listened and then wrote: the microphone went in, text came out, and a spoken answer took a second request (`POST /v1/speak`) after the text was done. Now one `/v1/listen` socket carries the microphone in and the voice out at the same time, and the host listens, speaks and writes together:

- The voice starts on the first sentence while the model is still writing the rest.
- The microphone stays open while the voice plays, so the user can interrupt.
- An answer can be taken back: the host starts on it early, and throws it away unseen if the user goes on.

![How talking with the Agent is built](../talk-structure.svg)

What did not change: sessions without `"talk": true` behave as before, there is still one streaming route (AGENTS.md), actions still ask first, and nothing leaves the device unless a stage is set to a cloud server or the web lookups are on.

## What it needs

- **A speech server:** `OPENVOICE_TTS_URL` names an OpenAI-compatible `/v1/audio/speech` server that streams 24 kHz mono 16-bit PCM for `{"response_format": "pcm", "stream": true}`. `host/workers/start_local.sh` starts none on a Mac yet ([model-workers](model-workers.md)).
- **The speech and text models** the Agent already uses. The fast speech model is used when the host has one.
- **A client** that plays the voice, reports what it played and removes its own playback from the microphone.
- **Labs:** the host runs with `OPENVOICE_LABS=1`. `GET /v1/capabilities` then shows `listen.talk: true`, and a client sends `"talk": true` in `start`, in respond mode. Without the speech server, `start` gets `speak_off`.

## When a turn ends

The host finds turns with the same voice detector as dictation, with its own timing:

| Quiet after speech | What happens |
|---|---|
| 160 ms | The host starts on the answer: recognition, then the text model. Nothing is shown, spoken or done yet. |
| 400 ms | The answer is shown and spoken. |
| 1200 ms | The same, when the words sound unfinished ("Can you tell me about", "and"). |

If the user goes on before then, the answer is thrown away unseen, and both parts are heard again as one request. The same holds when the user talks over the first second of an answer: it came too early.

![What happens when you talk](../talk-turns.svg)

## Talking over the voice

- The voice is turned down as soon as speech is detected, about 0.1 s after it starts (`voice_pause`).
- After 0.5 s, or when the user stops, the words decide. "Yeah", "okay", no words at all, or the voice's own words caught by the microphone: it goes on where it paused (`voice_resume`). Anything else stops it (`voice_stop`, `interrupted`) and is the next request.
- While the user keeps talking, the words are read again every 0.3 s; after 3 s of nothing but such sounds, the voice goes on.
- The conversation keeps an interrupted answer only as far as it was heard. The client reports what it played (`played`), so the model is never told it said something the user did not hear.

## The voice

- An answer goes to the speech model clause by clause: the first piece is a clause of three words or more, the later ones whole sentences. `say` names each piece as its voice starts.
- Emoji and Markdown marks are left out, and English figures are given in words: the 0.6B voice said "10:42" as "ten to forty-two" and lost the end of a sentence with a phone number in it. What is shown stays as written.
- The silence most pieces start with (up to 0.45 s) is cut.
- The answer is written for listening: one or two sentences, no lists or symbols, longer only for a story, a joke or advice.

## Actions

- No tool runs, and no confirmation is asked, before the turn has ended: never for half a request.
- A confirmation is spoken as well as sent: the action's name and what it is given ("Create reminder: Call Sam, Friday, December 25 at 5 PM. Shall I go ahead?"), so a yes is to something the user heard. A spoken yes or no answers it, also over the question. Anything else declines it and is a new request. "Go ahead." within 4 s of a yes means the same yes.
- A tool that has started is not cut off by the user speaking, or by `reset`. What the user says meanwhile is answered after it, and is never joined with the request that started it, so talking over an action does not ask for it again. This is no promise that an outside action happens exactly once: `stop` or a lost connection ends the session, a tool call under way is then no longer waited for, and it may or may not have taken effect. The tool's turn is kept in the conversation with its call and result, also when it ends while the user is still speaking. If the tool takes more than 0.2 s in silence, the voice says "One moment."
- The model is shown the tool calls of earlier turns and their results, not only the words: without them it learned from its own answers to say things were done without calling the tool.

## Speed

- **Reading the instructions early.** When a talk opens (`--app`), the text model is sent the instructions and tools with a greeting whose answer is thrown away, so the first real answer does not wait for them. Only a text model on this Mac: one on another machine gets no request the user did not make.
- **Reading along.** While the user speaks, the words so far are recognized every 0.6 s, and the text model reads them with the conversation. At the end of the turn both have little left to do. What the model writes for half a request is thrown away: no tool runs, no lookup is made and nothing is asked. Only a text model on this Mac, as above.
- **Staying warm.** macOS takes an idle model's memory back after about 15 s. While a talk lasts and nobody is speaking, the speech and text models get a tiny request every 5 s.
- **The fast speech model** is used whenever the host has one.

**Checked** on an M1 Max (32 GB) with Qwen3-ASR-1.7B 4-bit, Qwen3-4B-Instruct-2507 4-bit and Qwen3-TTS 0.6B in one local worker process, a scripted client playing recorded clips as the microphone in real time:

| From | To | Time |
|---|---|---|
| the user's speech ends (160 ms after the last sound) | the voice starts | 0.5 s |
| the user makes a sound over the voice | the voice is turned down | 0.08–0.09 s |
| the voice is turned down for "Yeah." | it goes on | 0.7–0.8 s |
| the user starts to interrupt | the voice has stopped | 0.8 s |
| the interruption ends | the new answer is written; spoken | 0.4 s; 0.8–1.0 s |
| a request for an action ends | its question is shown; spoken | 0.8–1.0 s; 1.3–1.4 s |

Five conversations: two with a "yeah" and an interruption, three with an action confirmed by voice. That worker is not in the repository yet, so this is one machine and one set of models.

## Limits

- The microphone audio kept is the last 60 s: the longest turn.
- The conversation kept is 40 messages or 6,000 characters; past that the older half goes at once, from a question on.
- At most 5 s of voice waits for the socket. The voice is made faster than it plays, so with a slow client it waits, and the host stops reading the speech server. A client 1,024 messages behind is dropped.
- At most 32 pieces of an answer wait for the voice; the text model then waits.

## A live model instead

A live model hears and speaks by itself, all the time, and decides the turns. With `OPENVOICE_LIVE_URL` (Labs) a talk goes to one instead of the three models above; without it nothing changes. The code is `src/listen/converse/live.rs`, and `live/model.rs` speaks the models' protocols. The client's protocol is the same for all. In the macOS app it is **Talk window** in the Model tab.

The address says which model it is. Each runs on a server of its own, on this machine, which OpenVoice neither installs nor starts:

| Model | Server | `OPENVOICE_LIVE_URL` | It hears |
|---|---|---|---|
| AmphionLive-1.0 | its own | `ws://127.0.0.1:<port>/ws/amphionlive` | as it comes |
| MiniCPM-o 5.5 | [llama.cpp-omni](https://github.com/tc-mb/llama.cpp-omni), after its `/v1/stream/omni_init` was called with `duplex_mode` | `ws://127.0.0.1:<port>/backend` | 1 s at a time |
| LLaDA3.0-Live | [llada3-live-mlx](https://github.com/flyfishxu/llada3-live-mlx), `serve` | `http://127.0.0.1:<port>` | 400 ms at a time |

MiniCPM-o 5.5 does not say why it falls silent. After words over its voice it was stopped if its answer ends in the middle of a sentence; else it had finished, and the rest of its voice is played. LLaDA3.0-Live's own "mm-hm" while the user speaks is not played.

**Which rules step aside,** because the model decides them itself:

| Rule above | With a live model |
|---|---|
| When a turn ends: 160, 400 and 1200 ms of quiet, words that sound unfinished | The model starts to answer when it judges the user is done. AmphionLive's server makes it answer after 1.6 s of quiet at the latest. |
| Thinking early and taking an unseen answer back | None: it answers once. |
| Turning the voice down, reading the words, "yeah" and the voice's own echo | None: no `voice_pause` or `voice_resume`. The voice plays until the model stops for the user, then `voice_stop` and `interrupted`. |
| Joining what comes after an answer that was too early | None: `joined` is always `false`. |
| The voice clause by clause, figures in words, silence cut | The model's server does its own. |

**Which stay,** as they are about the client and not about turns: `speech_start` and `speech_end` (from the same voice detector, only to show them), what was played and what is dropped, the numbers of the turns, `stop`, `reset` and the end of an idle session. The client's `played` also tells AmphionLive when the end of its voice was heard; until then it can still be interrupted.

**What the user said** is written down by the speech model, as the live model does not say what it heard. That starts with the answer, so it does not hold the answer up; `say` waits for it, the voice does not.

**How a turn ends.** Each turn the client was told of ends once:

| What happened | The client gets |
|---|---|
| It was answered | `final` |
| It was interrupted | no `final`, as above; also `speech_dropped` when its words were not written down yet |
| There were no words in it (a cough) | `speech_dropped`; `say` can still follow if the model answers |
| The speech model failed | `error` with its `utterance`; the answer is still spoken |
| No answer after 5 s of quiet | `final` with an empty `text` and the warning `respond_failed`, or `speech_dropped` if there were no words |

**A model that hangs** ends the session with `internal`: when it does not take a message within 2 s, or writes more than 64 KB for one answer. A `reset` has 30 s to open the new conversation. What the client sends meanwhile is kept for it, and `stop` works.

**Limits of what was heard.** `played` counts over the whole session, so a report from before a `voice_stop` that arrives after it can be counted for the next answer. The model may then be told a little early that its voice was played. `say` names a clause when its voice is sent, not when it is heard, so after an interruption the last one may not have been heard, or only in part.

**What it can't do:** no tools, actions, notes or web lookups, and `history` in `start` is not used. The model only talks, so nothing can be done without asking. It runs on this machine only: another address is refused at start-up.

## Echo

The client removes its own playback from the microphone; the macOS app's talk window does it with the system's voice processing ([macOS app](../../apps/macos/README.md), Talk with Agent aloud). The host only checks the words: sounds over the voice that are mostly the voice's own last words are not an interruption. A "no", "stop", "cannot" or any "n't" the voice is not saying is always the user's.

The same check guards a question about an action: while "Shall I go ahead?" plays, words that are the question's own do not answer it, so the voice can't say yes to itself. The action keeps waiting. "Yes" is the user's at any time, and so is "don't"; "go ahead" counts once the question is no longer playing.

## Not yet

- The tone of voice (cheerful or gentle answers, matched to how the user sounds).
- Computer use beside the conversation, with spoken progress.
- The spoken question is English; "One moment." is English or Chinese.
- Playback commands ("go back a paragraph") and rewind, in the [planned sequence](../full-duplex-sequence.svg).
