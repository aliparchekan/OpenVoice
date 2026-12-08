<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/openvoice-wordmark-dark.svg">
    <img alt="OpenVoice" src="docs/assets/openvoice-wordmark.svg" width="420">
  </picture>
</p>

<p align="center"><b>Open-source voice input method and voice sprite, powered by vLLM-Omni.</b></p>

<p align="center"><b>English</b> · <a href="README.zh-CN.md">简体中文</a></p>

OpenVoice starts as a voice input method: speak in any app and get
clean, punctuated or translated text at the cursor. From there it grows
into a voice sprite that answers questions, keeps up with meetings and
reads to you, while your voice preferences and knowledge stay on your
device.

Local First: voice preferences and knowledge stay on the device.
Cloud models are opt-in, per stage, chosen by the user.

## Architecture

<p align="center">
  <a href="docs/architecture-overview.svg">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="docs/architecture-overview-dark.svg">
      <img alt="OpenVoice architecture: endpoints stream to an on-device Personal Host with voice processing, context and memory, and agent orchestration layers; inference runs locally on vLLM-Omni by default, and cloud inference needs per-stage consent" src="docs/architecture-overview.svg" width="720">
    </picture>
  </a>
</p>

- **Endpoints.** macOS comes first; Windows and HarmonyOS
  follow, starting with Listen, and iOS and Android come later. Endpoints capture
  audio, show the overlay and insert text into apps.
- **Personal Host.** The on-device agent runtime. Speech passes through
  three layers: voice processing (VAD, streaming ASR, speaker labels,
  and TTS from Speak), context and memory (lexicon, session memory,
  local knowledge base), and agent orchestration (skills, task planning,
  model routing, and MCP tools that ask before acting).
- **Inference.** Local by default on vLLM-Omni. Cloud models are
  optional and need consent for each stage.
- **Device boundary.** Personal data stays on the device. Only the
  selected audio or text leaves it, and only for stages you authorize.

## Release Plan

OpenVoice releases continuously. Every commit on `main` that passes CI
becomes a release, and the app updates itself. Version numbers are build
numbers (`0.1.N`) and say nothing about features: a feature ships in
whichever release is current when it is done.

| Channel | What it is | For |
| --- | --- | --- |
| `daily` | The newest release, often several a day | Contributors and early adopters |
| `stable` | Moves once a week, to the newest release that had been out for at least 3 days when the week began | Everyone |

A release whose notes start with **Urgent release** (a security hole or
lost data) goes to `stable` at once.

`1.0.0` is a compatibility promise, not a feature. From then on,
settings, local data, the SDK and the API stay compatible or migrate
forward.

Features are planned as milestones, in priority order. Work for a later
milestone can land early behind a Labs switch that is off by default.

```text
  LISTEN     voice input method
     │       voice input · filler & self-correction clean-up · real-time translation
     │       summary · local knowledge base · app-aware styles
     │       voice edits on selected text · local history · model manager
     │       hands-free listening · voice answers · tools that ask first (MCP)
     │
  MEETINGS   live transcription (mic + system audio) · speaker diarization
     │       live summary · linked minutes · meeting memory
     │       audio & video file transcription · consent first
     │
  SPEAK      expressive reading: audiobooks, news, articles, email
     │       read selection & web pages · resume where you stopped
     │       scheduled briefings · spoken answers · lexicon pronunciation
     │
  SEE        multimodal input: voice + screen, images, video
     │       context fusion with the local knowledge base
     │       smart completion · live intent
     │
  CONVERSE   full-duplex barge-in · cross-device handoff
```

Milestones are features, not platforms. OpenVoice starts on macOS
(Apple Silicon). Windows and HarmonyOS come next and also start with
Listen, then follow each milestone; iOS and Android come later.

Every milestone keeps the same rule: all of it runs on your device by
default, and cloud models are opt-in per stage.

### Listen · voice input method

A voice input method: speak instead of type, in any app.

- **Voice input.** Hold or toggle a global hotkey. A live draft appears
  in an overlay. Confirm once to insert it at the cursor. If focus moved
  while you spoke, the text stays in the overlay to copy.
- **Clean-up.** Remove filler words and disfluencies (“uh”, “um”, “嗯”,
  “那个”), keep only the final version of a self-correction (“Tuesday,
  no, Wednesday” → “Wednesday”), and add punctuation and paragraphs.
- **Real-time translation.** Speak one language, insert another.
  Multilingual, with Chinese → English as the primary evaluated
  direction. Source and translation sit side by side; editing the source
  retranslates it.
- **Summary.** Turn a long dictation or selected text into a short
  summary, bullet points or a polished written version.
- **Local knowledge base.** A personal lexicon of names, terms and
  hotwords that improves recognition and translation, plus local
  folders of notes and documents indexed on device for context.
- **App-aware styles.** Per-app presets, such as casual for chat,
  formal for email and literal for terminals and code editors.
- **Voice edits on selected text.** Select text and say “shorter”,
  “more formal” or “translate to English”.
- **Local history.** Searchable history of dictations stays on the
  device, with one-click re-insert and delete.
- **Model manager.** Download, switch and remove local ASR and LLM
  models, and see where each stage runs.
- **Hands-free listening.** No hotkey needed: voice activity detection
  finds where each sentence starts and ends, with live text while you
  speak.
- **Voice answers with follow-ups.** Ask a question by voice and get a
  text answer. The session keeps the conversation, so follow-ups work.
  Spoken answers arrive with TTS in Speak.
- **Tools that ask first.** OpenVoice is an MCP client. Read-only tools
  run directly; any other tool waits for a click or a spoken “yes”, and
  no answer counts as no.

Platforms: macOS on Apple Silicon first; Windows and HarmonyOS next.

### Meetings

Keep up with a meeting while it is still happening.

- **Live meeting transcription** from the microphone and system audio,
  with bilingual captions.
- **Speaker diarization.** Label who said what across the whole
  meeting, and enrol voices (with consent) so labels show names. Labels
  are advisory and never authorise an action.
- **Live summary.** A rolling topic list that updates as the discussion
  moves.
- **Minutes.** Topics, decisions, action items, owners and due dates
  when the meeting ends. Each item links back to the moment it was
  said, and owners stay blank unless someone was clearly named.
- **Meeting memory.** Approved minutes are saved to the local knowledge
  base, so you can ask questions across past meetings.
- **Audio and video files.** Transcribe and summarize recordings you
  already have.
- **Consent first.** A visible recording indicator, plus a reminder to
  get participants' consent before meeting mode starts.

### Speak

The agent reads to you in a natural, fitting voice.

- **Expressive reading** of audiobooks (EPUB, TXT), news, articles,
  papers and email, with tone suited to headlines, body text, quotes
  and dialogue.
- **Read anything.** Read the current selection or a web page aloud.
- **Listening controls.** Speed, voice, paragraph navigation and resume
  from where you stopped, including after a restart.
- **Scheduled briefings** from news feeds, paper subscriptions or email
  digests that you authorize.
- **Spoken answers** to questions about your local knowledge base.
- **Pronunciation from your lexicon**, so your names and terms are read
  correctly.

### See

Voice combined with what is on your screen, so the agent understands
what you mean.

- **Multimodal input.** Combine speech with the screen, images and
  video: “summarize this chart”, “reply to this email”, “what is wrong
  in this screenshot?”.
- **Context fusion.** Speech, the current app, the selection, what is on
  screen and the local knowledge base form one request context, and
  private context stays on local models.
- **Smart completion.** Suggest how to finish a sentence or phrase as
  you speak, drawn from your own writing and knowledge.
- **Live intent.** Tell dictation, commands and questions apart as you
  speak, then route each to the right action or tool.

### Converse

- **Full-duplex barge-in.** The agent listens while it speaks. Say
  “stop”, “go back” or “what does that mean?” and it stops at once,
  answers, then resumes.
- **Cross-device handoff.** Continue long content on your phone from
  where the desktop stopped.

## Run the host

The Personal Host runs the Listen milestone on a Mac with Apple silicon (macOS 15+). Everything stays on the
computer: the models run locally and the host listens on `127.0.0.1` only.

1. Install [vllm-metal](https://github.com/vllm-project/vllm-metal) under `~/openvoice-work` (see
   `docs/subsystems/model-workers.md`), then start the model servers: `host/workers/start_local.sh`. The first start
   downloads the speech and text models (about 7 GB).
2. Install the host and start it:

   ```bash
   python3 -m venv .venv && .venv/bin/pip install -r host/requirements.txt
   .venv/bin/python -m host.sessions
   ```

3. Check it and dictate a recording:

   ```bash
   curl -s http://127.0.0.1:8765/v1/health
   curl -s -F audio=@hello.wav -F 'options={"mode": "polish"}' http://127.0.0.1:8765/v1/dictate
   ```

Optional, all off by default:
- `OPENVOICE_TOOLS=1`: weather and web search in respond mode (these send the query off the computer).
- `OPENVOICE_MCP=host/mcp.example.json`: MCP tools, such as the example macOS server; actions ask before they run.
- `OPENVOICE_NOTES=host/notes.example.json` (copy it and list your own folders): respond mode answers from your notes, read and embedded on this computer. Set it for `start_local.sh` too, which then starts the embedding server.
- `OPENVOICE_LABS=1`: features from later milestones, today speaker labels (setup in `host/README.md`).

`docs/reference.md` has the API and every setting; `.venv/bin/python -m pytest -q host` runs the tests.

## Docs

- `docs/product-definition.md` — product definition, target users, architecture, roadmap (中文: `docs/product-definition.zh-CN.md`)
- `docs/reference.md` — configuration / CLI / API reference
- `docs/integrating.md` — embed OpenVoice as an input method or SDK
- `docs/code-standards.md` — code standards

## Status

Empty skeleton. Docs layout follows yetone/magpie.
