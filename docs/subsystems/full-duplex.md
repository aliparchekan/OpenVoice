# Full-Duplex

Status: Speak milestone, off by default. In the macOS Rust host (`host/macos-rust`, `src/listen/converse.rs` and `src/talk.rs`); the Python host does not have it. The macOS app uses it in its talk window (Settings → Talk, off by default). The protocol is in the [reference](../reference.md#websocket-get-v1listen-the-streaming-route) ("Talking").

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
- **`OPENVOICE_LABS=1`:** the host still needs it for the voice; the macOS app sets it when Talk is on. `GET /v1/capabilities` then shows `listen.talk: true`, and a client sends `"talk": true` in `start`, in respond mode. Without the speech server, `start` gets `speak_off`.

## When a turn ends

The host finds turns with the same voice detector as dictation, with its own timing:

| Quiet after speech | What happens |
|---|---|
| 160 ms | The host starts on the answer: recognition, then the text model. Nothing is shown, spoken or done yet. |
| 400 ms | The answer is shown and spoken. |
| 1200 ms | The same, when the words sound unfinished ("Can you tell me about", "and") or only announce something ("By the way,", "Oh, before I forget,"). |

If the user goes on before then, the answer is thrown away unseen, and both parts are heard again as one request. The same holds when the user talks over the first second of an answer: it came too early.

![What happens when you talk](../talk-turns.svg)

## Talking over the voice

- The voice is turned down as soon as speech is detected, about 0.1 s after it starts (`voice_pause`). If the sound lasts another 0.3 s, the macOS app holds the voice in silence; a cough only dips it, without a hole in the sentence.
- After 0.5 s, or when the user stops, the words decide. "Yeah", "okay", no words at all, or the voice's own words caught by the microphone: it goes on where it paused (`voice_resume`). Other words stop it (`voice_stop`, `interrupted`) and are the next request, unless they were said to someone else (below).
- While the user keeps talking, the words are read again every 0.3 s; after 3 s of such sounds, or of talk to someone else, the voice goes on. What the user says is still heard to its end (the last 15 s of it), and a request in it stops the voice then.
- The conversation keeps an interrupted answer only as far as it was heard. The client reports what it played (`played`), so the model is never told it said something the user did not hear.

## Said to someone else

The microphone stays open, so it also hears the user talking to someone in the room, a phone call or the TV. The text model is asked one short question about each thing it hears: reply to it, or ignore it? It sees the last exchanges, as far as the user heard them. The first words of a talk are asked about too, since a TV may be on when it is opened.

- **Over the voice:** asked once there are five words or the speech has ended. Two words ("Can you") could be said to anyone. If it was for someone else, the voice goes on (`voice_resume`).
- **After the voice:** if it was for someone else, there is no answer (`speech_dropped`), and it is not kept in the conversation.
- **Asked twice before it is ignored:** what the model would ignore in the talk is asked about once more by itself, and kept if the model is sure. In a talk it took "Skip this song" for speech to someone else. This uses the text server's `logprobs`; a server without them answers by the word alone.
- **Heard again with what follows:** a request can have a pause in it. When speech goes on within 2 s after something was ignored, both parts are asked about together, up to 15 s in all, and then the new part alone. If only the new part was for us, only that is answered.
- **Not before 0.6 s of quiet:** a remark of two sentences is judged whole. "Yeah" and "okay" let the voice go on at once.
- **"Stop", "wait", "hang on"** and the like always stop the voice, without asking the model.
- **When in doubt, it is for us:** the first words of a talk are ignored only when the model is clear that they are not. Not so for a voice that has not talked to us (below). Also when the model fails or takes over a second. It goes by the words alone, so a remark that could be a request ("What time are we leaving?") can still get an answer.
- **Half sentences stay on this machine:** a text model on another one is asked only once the user has stopped.

### Background voices

With the speaker labeller installed ([speaker-labels](speaker-labels.md)), the host also knows whose voice it is. Whoever got an answer is one of the people of this talk; the label comes about 0.9 s after someone begins to speak, 1.5 s at most.

| The voice | What happens |
|---|---|
| one of the people | the rules above |
| new, about as loud as they are | someone else at the table, or a loud TV: their whole sentence is judged, in doubt it is not for us, and once they get an answer they are one of the people |
| new, and 10 dB or more louder | the user, most likely, and the voice before was the TV. That one is from then on judged as someone new, but is never background: it may have been the user, and this one the TV |
| new, and 10 dB or more quieter | background, such as a TV: the voice goes on, nothing is answered, and no model is asked |

- After background was heard once, its next sentences do not turn the voice down either.
- While background goes on, the host keeps looking for one of the people in it, so they can talk over the TV; that takes up to about 2 s. When it ends, it is looked at once more, so a short "stop" from further away is heard, a moment later.
- Background is no answer to "Shall I go ahead?": the question keeps waiting.
- The label alone never silences anyone, since it sometimes takes the user for someone new. Without the labeller, or when it fails, a talk goes by the words.
- Nothing is stored: who is who is forgotten when the talk ends.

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

## Live models compared

| Model | Published weights | In OpenVoice |
|---|---|---|
| AmphionLive-1.0 (4B) | not part of this comparison | Labs, as above |
| [MiniCPM-o 5.5](https://huggingface.co/openbmb/MiniCPM-o-5_5-gguf) (35B, mixture of experts) | 69 GB (BF16); Apache-2.0 | Labs, as above |
| [LLaDA3.0-Live](https://huggingface.co/inclusionAI/LLaDA3.0-Live) (7.9B, mixture of experts) | 22 GB; Apache-2.0 | Labs, as above |

The last two were run at full size against the talk pipeline above (recognition, text and voice: "Three models" below), on a Mac Studio (M3 Ultra, 96 GB, macOS 27.2.1) on 30 December 2026. Best in bold.

**Real voices:** 30 recordings of 12 people, from Full-Duplex-Bench v3. They are full of hesitations on purpose.

| | Three models | LLaDA3.0-Live | MiniCPM-o 5.5 |
|---|---:|---:|---:|
| The user's last sound to the first of the answer: median (middle half) | **0.68 s** (0.59–0.77) | 0.87 s (0.83–0.99) | 2.12 s (1.98–2.33) |
| Spoke before the user was done | 21 of 30 | 27 of 30 | **10 of 30** |
| For how long, when it did: median | **0.4 s** | 2.0 s | 1.9 s |
| Answered the right request* | **27 of 30** | 22 of 30 | 26 of 30 |
| Made up a result or an action* | **2 of 30** | not counted: it said "I'll check…" and stopped | 14 of 30 |

**Synthetic voices:** ten scripted conversations, each with a "yeah" and an interruption. Times are medians over the seven that were not used to choose LLaDA3.0-Live's instructions.

| | Three models | LLaDA3.0-Live | MiniCPM-o 5.5 |
|---|---:|---:|---:|
| The user's last sound to the first of the answer | **0.56 s** | 0.93 s | 2.41 s |
| An interruption starts to the voice is silent | **0.11 s** | 0.48 s | 2.53 s |
| An interruption ends to its answer starts | **0.57 s** | 0.90 s | 2.67 s |
| Went on after "yeah"* | 7 of 9 | 2 of 10 | **10 of 10** |
| Conversations with answers off the topic* | **0 of 10** | 3 of 10 | **0 of 10** |
| Memory in use, about | **7 GiB** | 41 GiB | 70 GiB |

\* Judged once, by a language model that read the answers, so approximate.

**What it says.** The three models answer soonest, stop soonest and need the least memory. MiniCPM-o 5.5 is much better at waiting for a user who stops to think, which is what to improve here. Smaller versions (MiniCPM-o 5.5 in 4-bit, LLaDA3.0-Live in 8-bit) answered no sooner.

**How it was measured:**

- One client played the recordings as the microphone in real time and timed them all the same way: sound louder than 0.008 RMS, in steps of 10 ms. No echo, no room, no tools connected.
- Replies are timed only where the voice was silent when the user finished: 30, 24 and 25 of the 30 recordings. On the 21 that all three could be timed on, the medians are 0.67, 0.87 and 2.13 s.
- The three models are the ones under [Speed](#speed), on the host of 4d223d4. The real voices were run with the fix of #413; without it one synthetic conversation could not be timed, so its "yeah" is left out (7 of 9).
- LLaDA3.0-Live ran in a community [MLX port](https://github.com/flyfishxu/llada3-live-mlx) (18f9890) with the original weights (a6f6eff). It was also told to answer in English, in one or two sentences, and not to ask for account details, as it did so in most answers before.
- MiniCPM-o 5.5 ran in [llama.cpp-omni](https://github.com/tc-mb/llama.cpp-omni) (93d0246) with the settings its guide gives, and what it had sent was played to the end after an interruption. The time to silence therefore includes that playback: it compares whole systems, not how fast each model notices.
- These are not Full-Duplex-Bench scores: the benchmark grades tool use.

**On vllm-omni.** Both live models were also run on GN100 servers (Linux, NVIDIA GB10) at full size: LLaDA3.0-Live with its maker's own server, MiniCPM-o 5.5 with llama.cpp-omni, and both with [vllm-omni](https://github.com/vllm-project/vllm-omni). MiniCPM-o 5.5 was run there in its maker's 4-bit version (AWQ) too. OpenVoice does not speak vllm-omni's protocol; this only shows whether the engine changes the picture. The same recordings, client and medians as above, 30 and 31 December 2026, one run each. The better engine for each model at full size in bold.

| | LLaDA3.0-Live, own server | LLaDA3.0-Live, vllm-omni | MiniCPM-o 5.5, llama.cpp-omni | MiniCPM-o 5.5, vllm-omni | MiniCPM-o 5.5 in 4-bit, vllm-omni |
|---|---:|---:|---:|---:|---:|
| Real voices: the first of the answer (middle half) | **1.09 s** (0.94–1.27) | 1.56 s (1.36–2.47) | 2.08 s (1.84–2.24) | **1.96 s** (1.73–2.51) | 1.84 s (1.68–2.01) |
| Real voices: answers more than 7 s late | **0 of 30** | 5 of 30 | 0 of 30 | 0 of 30 | 0 of 30 |
| Real voices: spoke before the user was done | 17 of 30 | **1 of 30** | **10 of 30** | 11 of 30 | 11 of 30 |
| Real voices: answered the right request* | 22 of 30 | **28 of 30** | 27 of 30 | **28 of 30** | 28 of 30 |
| Synthetic voices: the first of the answer | **1.12 s** | 1.16 s | 2.31 s | **2.10 s** | 2.15 s |
| Synthetic voices: silent after an interruption | 0.14 s (2 timed) | 0.27 s | 2.86 s | **2.69 s** | 2.56 s |
| Synthetic voices: answers the interruption | 1.09 s (2 timed) | 0.97 s | 2.41 s | **2.16 s** | 2.27 s |
| Synthetic voices: answers off the topic* | 7 of 10 | **5 of 10** | 0 of 10 | 0 of 10 | 0 of 10 |
| Memory in use, about | **28 GiB** | 44 GiB | **69 GiB** | 79 GiB | 35 GiB |

- MiniCPM-o 5.5 is about the same on both, and in 4-bit about the same as at full size with less than half the memory. LLaDA3.0-Live waits for the user on vllm-omni, but answers later and sometimes very late; its server itself keeps listening through the pauses. The reason is not known.
- vllm-omni for MiniCPM-o 5.5: 43cab3ef with vLLM 0.36.0, weights 360ce87c, stopping for the user switched on; the first answer after a start took about 14 s and is left out. For LLaDA3.0-Live: the open pull request [vllm-omni#13425](https://github.com/vllm-project/vllm-omni/pull/13425) (362cc722). The 4-bit version ([AWQ](https://huggingface.co/openbmb/MiniCPM-o-5_5-AWQ), a1b37521) does not load in that vllm-omni as published: it needed local changes to the names of its layers, partly those of the open [vllm#79203](https://github.com/vllm-project/vllm/pull/79203), and the full version's reference voice. Part of vllm-omni's memory is a setting.
- LLaDA3.0-Live's own server is its maker's (978590d). MiniCPM-o 5.5's speech encoder only starts on this GPU with `MTMD_BACKEND_DEVICE=CUDA0`.

**In about 8 GiB.** MiniCPM-o 5.5 with its experts in about 3.4 bits (`mix_q3gud_im`) and read from the SSD as needed (`--moe-slot-bank 256 --moe-decode-window 48`), on llama.cpp-omni on the Mac Studio, 31 December 2026, one run of the ten synthetic conversations (two repeated, as another test overlapped them): 2.62 s to the first of the answer, 2.91 s to silence after an interruption and 2.59 s to answer it, with no answers off the topic*. In 4-bit with everything in memory (25.5 GiB) the first two were 2.45 and 2.48 s. The process used at most 7.9 GiB, or 10.4 GiB with the model files macOS keeps loaded, and nothing was swapped. A Mac with 16 GB, which is slower, has not been tried.

**With tools.** MiniCPM-o 5.5 in 4-bit (`Q4_K_M`) on llama.cpp-omni, on the Mac Studio, with two made-up tools that the test client gave to llama.cpp-omni directly (OpenVoice gives a live model none): it still kept up with real time (at most 0.71 s of the engine's time for each second of sound, 0.24 s without tools), with three gaps of 0.2 to 0.4 s in seven answers that used a tool and none in the same seven without tools, for a player that starts 0.2 s late. A player that starts at once has three with tools and six without. It chose the right tool in all seven, got one order number wrong, made one more call with an invented number, and did not say the result in two.

## Echo

The client removes its own playback from the microphone; the macOS app's talk window does it with the system's voice processing ([macOS app](../../apps/macos/README.md), Talk with Agent aloud). The host only checks the words: sounds over the voice that are mostly the voice's own last words are not an interruption. A "no", "stop", "cannot" or any "n't" the voice is not saying is always the user's.

The same check guards a question about an action: while "Shall I go ahead?" plays, words that are the question's own do not answer it, so the voice can't say yes to itself. The action keeps waiting. "Yes" is the user's at any time, and so is "don't"; "go ahead" counts once the question is no longer playing.

## Not yet

- The tone of voice (cheerful or gentle answers, matched to how the user sounds).
- Computer use beside the conversation, with spoken progress.
- The spoken question is English; "One moment." is English or Chinese.
- Playback commands ("go back a paragraph") and rewind, in the [planned sequence](../full-duplex-sequence.svg).
