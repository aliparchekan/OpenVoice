# Reference: the OpenVoice host API (contract 0.6)

This is the only interface between OpenVoice clients (desktop input method, phone, web) and the Personal Host. Clients never call model servers directly. The host's voice-session service (`host/sessions`) sits in front of local model workers (`host/workers`), chosen by the provider router (`host/router`). It may run on the same Mac (`http://127.0.0.1:<port>`) or on a GPU server; apps cannot tell the difference.

Machine-readable form of the HTTP part: [`openapi.yaml`](openapi.yaml). The WebSocket part is specified below only.

## Principles

1. **Never lose what the user said.** If polishing fails, the host still returns the raw transcript (`text = raw`, plus a warning). If recognition fails, it returns an error, and the app keeps the audio for retry.
2. **Thin apps.** Prompts, the dictionary merge and model choice live in the host. Apps send audio plus context and insert `text`.
3. **Context is opt-in.** Every context field is optional. Apps send only what the user allowed (for example, no surrounding text unless the user turned it on).
4. **No storage by default.** The host keeps no audio or text after the response. Logs hold ids, sizes, timings and error codes, never content.
5. **Versioned and additive.** All paths start with `/v1`. New fields may appear in v0.x; clients ignore unknown fields. A breaking change means `/v2`.

## Auth

`Authorization: Bearer <token>` is required whenever the host listens on anything other than `127.0.0.1`. On localhost a token is optional. A missing or wrong token gets `401 unauthorized`.

Without a token, the host serves only this machine's own pages: a request whose `Origin` is not the host's own address, or whose `Host` is not `127.0.0.1`, `localhost` or `[::1]`, gets `403 forbidden_origin` (HTTP and WebSocket). This stops any web page the user opens from driving the host, and DNS rebinding. Native apps send no `Origin` and are not affected. A client served from another origin (a dev server, a webview with its own scheme) sets `OPENVOICE_TOKEN` on the host and sends the token.

## Audio

- Preferred: WAV, PCM signed 16-bit little-endian, 16 kHz, mono.
- Also accepted on `POST /v1/dictate`: any format ffmpeg decodes (m4a/AAC, webm/opus, mp3). The host converts it.
- Streaming accepts raw `pcm_s16le` 16 kHz mono only.
- Limits: `max_audio_seconds` from `/v1/capabilities` (default 600). Longer audio gets `413 audio_too_long`.

## Shared objects

### `DictateOptions`

| Field | Type | Default | Meaning |
|---|---|---|---|
| `request_id` | string (≤ 64) | generated | Client-generated id. Repeating a finished id within 10 minutes returns the same result (safe retry). |
| `mode` | `"transcribe"` \| `"polish"` \| `"translate"` \| `"respond"` | `"polish"` | `transcribe` = recognition only. `polish` = recognition, then LLM clean-up (fillers, false starts, punctuation, formatting). `translate` (since 0.3) = recognition, then translation of the **raw** transcript into `output_language`; `raw` keeps what was said. Reserved for later: `"rewrite"`, `"command"`. |
| `language` | string | `"auto"` | BCP-47 hint (`en`, `zh`, `zh-Hant`, `yue`, ...) or `auto`. Mixed Chinese-English is normal and needs no flag. |
| `output_language` | string | none | Required for `translate`, rejected for other modes (`400 unsupported_option`). One of `capabilities.output_languages` (`en`, `zh`, `zh-Hant`, `yue`, `ja`, `ko`, `fr`, `de`, `es`, …). |
| `clean_up` | boolean | `true` | For `translate`: drop hesitations (`um`, `uh`, `ah`, `er`, `hmm`, `呃`, `嗯`) before translating, so the translation has none. Words that may mean something (`you know`, `那个`, repeats) stay. `false` translates every word; `raw` always keeps them. Ignored by other modes. |
| `style` | `"as_is"` \| `"casual"` \| `"neutral"` \| `"formal"` | `"neutral"` | Tone for `polish`. `as_is` keeps the wording and only fixes fillers and punctuation. |
| `instructions` | string (≤ 2000) | none | The user's own rule for this app or for all apps ("use British spelling", "bullets for lists"). Added to the polish prompt. |
| `dictionary` | `DictTerm[]` (≤ 500) | `[]` | Names and jargon. Sent to the speech model as context where it supports that, and always to the LLM. |
| `context` | `AppContext` | none | Where the text will go. |

`DictTerm`: `{ "term": "WorkSwarm", "aliases": ["work swarm", "works for"] }`. `term` is the spelling to output. `aliases` are known mishearings the LLM may map to it.

`AppContext`:

| Field | Type | Meaning |
|---|---|---|
| `app_id` | string | Bundle id or package name (`com.tinyspeck.slackmacgap`, `com.android.chrome`). |
| `app_name` | string | Display name. |
| `field_kind` | `"chat"` \| `"email"` \| `"document"` \| `"code"` \| `"search"` \| `"terminal"` \| `"other"` | The app's best guess of the target field. |
| `text_before` | string (≤ 2000) | Text before the cursor. Opt-in only. |
| `selected_text` | string (≤ 8000) | Current selection. Opt-in only. |
| `url_host` | string | For browsers: host only, never the full URL. |

### `DictateResult`

```json
{
  "request_id": "01JF...",
  "text": "Can we move the WorkSwarm sync to 3 pm?",
  "raw": "um can we move the work swarm sync to three pm",
  "language": "en",
  "mode": "polish",
  "warnings": [],
  "timings_ms": { "decode": 4, "asr": 210, "polish": 380, "total": 601 },
  "models": { "asr": "Qwen/Qwen3-ASR-1.7B", "llm": "Qwen/Qwen3-4B-Instruct-2507" }
}
```

- `text` is what the app inserts. `raw` is the recognizer's output, kept for history and retry.
- `warnings` values: `polish_failed` (`text` equals `raw`), `polish_not_needed` (the transcript had no fillers, repeats or dictionary aliases, so the clean-up model was skipped and `text` equals `raw`), `translate_failed` (`text` equals `raw`), `respond_failed` (no answer; `text` is empty), `polish_skipped_empty`, `dictionary_truncated`, `context_truncated`, `language_uncertain`.
- `timings_ms` is measured on the host. Apps add their own upload and insert times for end-to-end numbers.
- An empty recording gives `200` with `text: ""` and `raw: ""`, never an error.

### Errors

Every non-2xx response has this body:

```json
{ "error": { "code": "backend_unavailable", "message": "ASR backend did not answer in 10 s", "retryable": true } }
```

| HTTP | `code` | `retryable` | When |
|---|---|---|---|
| 400 | `bad_request` | no | Malformed JSON or missing audio. |
| 400 | `unsupported_option` | no | A reserved mode or option this host does not implement. |
| 401 | `unauthorized` | no | Token missing or wrong. |
| 403 | `forbidden_origin` | no | No token, and the request came from another web page (see Auth). |
| 413 | `audio_too_long` | no | Over `max_audio_seconds`. |
| 415 | `bad_audio` | no | Cannot decode. |
| 429 | `rate_limited` | yes | Too many concurrent sessions. `Retry-After` header set. |
| 502 | `asr_failed` | yes | The speech model returned an error. |
| 503 | `backend_unavailable` | yes | The speech model is not reachable or still loading. |
| 502 | `mt_failed` | yes | `/v1/translate`: the translation model gave no usable output. |
| 500 | `internal` | yes | Anything else. |

The LLM never causes an error response; its failures become `warnings: ["polish_failed"]`.

## HTTP endpoints

### `GET /v1/health`

`200 {"status": "ok" | "degraded" | "down", "version": "0.1.0", "backends": {"asr": {"ok": true, "model": "..."}, "llm": {"ok": false, "model": "..."}}}`. `degraded` means ASR works but LLM does not, so `polish` falls back to raw text.

### `GET /v1/capabilities`

```json
{
  "contract": "0.6",
  "modes": ["transcribe", "polish", "translate", "respond"],
  "listen": {"available": true, "vad": "silero", "vad_models": ["silero", "level"],
             "speakers": true, "speaker_model": "nemotron-3-diarization-q8_0"},
  "speeds": ["accurate", "fast"],
  "output_languages": ["ar", "bn", "cs", "de", "en", "es", "fa", "fr", "gu", "he", "hi", "id", "it", "ja", "km", "ko",
                       "mr", "ms", "my", "nl", "pl", "pt", "ru", "ta", "te", "th", "tl", "tr", "uk", "ur", "vi", "yue",
                       "zh", "zh-Hans", "zh-Hant"],
  "tools": {"enabled": false, "mcp": ["create_reminder", "list_shortcuts", "now", "open_url", "run_shortcut"]},
  "languages": ["auto", "en", "zh"],
  "streaming": {"available": true, "partials": false},
  "max_audio_seconds": 600,
  "max_dictionary_terms": 500,
  "audio_formats": ["wav", "pcm_s16le", "m4a", "webm", "mp3"]
}
```

This is a host with the fast model, Nemotron speaker labels and the example MCP servers (`host/mcp.example.json`). `speeds` is `["accurate"]` without a fast model; `listen.speakers` is `false` and `speaker_model` `null` without a speaker model; `tools.mcp` is empty without `OPENVOICE_MCP`.

Apps read this at start and hide what is not available.

### `POST /v1/dictate`

`multipart/form-data` with two parts:
- `audio`: the recording (file).
- `options`: `DictateOptions` as a JSON string (optional; defaults apply).

Response: `200 DictateResult`, or an error as above. This is the whole MVP: record until the hotkey is released, send, insert `text`.

### Respond mode, streaming and follow-ups (since 0.4)

- **`mode: "respond"`** on `/v1/dictate`: the spoken request is answered or carried out, or the selected text is rewritten.
  - With tools enabled (`OPENVOICE_TOOLS=1` on the host, off by default because the query leaves the device), the model may call `get_weather` (wttr.in) and `web_search` (Wikipedia API; set `OPENVOICE_CONTACT` to a project URL or email, as Wikimedia's robot policy asks). `GET /v1/capabilities` reports `tools.enabled`.
  - With MCP servers configured (`OPENVOICE_MCP`, see below), their tools are offered too.
  - Options: `output_language` (optional reply language) and `context.selected_text` (text the request is about).
  - The result adds `tool_calls: [{name, arguments, ms, approved?}]`; `approved` is present for actions that needed confirmation. If no answer is produced, `text` is empty and the warning is `respond_failed`.
- **`history`:** a list of `{role: "user"|"assistant", content}`, up to 20 turns. It carries the earlier conversation, so a request can be a follow-up ("now in Chinese", "shorter").
- **`POST /v1/respond`:** a typed request or follow-up. JSON body `{text, history?, output_language?, context?, request_id?}`. Same result shape as `/v1/dictate`.
- **Streaming:** add `?stream=1` to `/v1/dictate` or `/v1/respond`. The response is `text/event-stream` with these events, in order:
  - `transcript` `{raw, language}`: speech only, right after recognition
  - `confirm` `{id, name, label, arguments, timeout_s}`: an action waits for the user (see below)
  - `tool` `{name, arguments}`: when a lookup or action starts
  - `delta` `{text}`: pieces of the answer as they are written
  - `final` `<result>`: the same object as the non-streaming response
    - In respond mode, `final.text` is what to insert and can differ slightly from the joined `delta`s: an intro line such as "Sure, here's a reply:" and Markdown line-break spaces are removed. Show the `delta`s as a live preview, then replace them with `final.text`.
  
  On failure the last event is `error` `{code, message, retryable}`. Every mode streams; only respond produces `delta` events.

### MCP tools and confirmations (since 0.6)

- **Servers:** `OPENVOICE_MCP` names a JSON file in the common `mcpServers` format: stdio `{"command", "args", "env"?, "cwd"?}` or streamable HTTP `{"url", "headers"?}`. See `host/mcp.example.json` and the example server `host/mcp_servers/mac.py`. A server that fails to start is skipped with a warning.
  - Tools keep their own names; when two servers share a name, the later one is called `server__tool`.
  - `GET /v1/capabilities` lists them in `tools.mcp`.
- **Which tools ask first:** a tool runs straight away if it declares `readOnlyHint`. Any other tool sends a `confirm` event and waits.
  - Per server, `"confirm": "always"` or `"never"` overrides this.
- **Answering:**
  - `POST /v1/confirm` with `{"id", "approve": true|false}`.
  - In a listening session, `{"type": "confirm", "id", "approve"}`, or simply say yes or no.
  - No answer within `timeout_s` (60 s) counts as no. A declined action does not run, and the model says so.
- **Without a stream** (plain `POST /v1/respond` or `/v1/dictate`), nobody can be asked, so actions are declined. Read-only tools still run.

### `POST /v1/translate` (since 0.3)

Translate typed, pasted or selected text. JSON body `{"text": "...", "output_language": "en", "dictionary": [DictTerm], "request_id": "..."}` (text ≤ 8000 characters). Returns `{"request_id", "source", "text", "output_language", "warnings", "timings_ms", "models"}`. Dictionary terms are kept as spelled. If the model gives no usable translation, the response is `502 mt_failed` (retryable): there is no recording to keep here.

## WebSocket: `GET /v1/listen` (hands-free session, since 0.5)

The client streams the microphone; the host finds utterances, shows live text, and processes each one.

**Client → host:**
1. `{"type": "start", "options": DictateOptions, "audio": {"encoding": "pcm_s16le", "sample_rate": 16000, "channels": 1}, "vad"?: {"model": "silero", "end_silence_ms": 512, "partials": true}, "speakers"?: true}`. `end_silence_ms` must be 200–2000; raise it (800–1200) if pauses such as "uh … " split a sentence. `model` is `silero` (default) or `level`, the old loudness detector, kept for comparison; `capabilities.listen.vad_models` lists them. `speakers` turns on speaker labels (below); it is off by default.
2. Binary PCM frames of any length, continuously, silence included.
3. `{"type": "reset"}` forgets the conversation (respond mode).
   - `{"type": "confirm", "id": "...", "approve": true}` answers a `confirm` event. Speaking works too: while an action waits, the next utterance is transcribed and checked for a yes or no (yes, okay, 好的, no, cancel, 算了…). The host sends it as `transcript` `{raw, answer: "yes"|"no"}`. Anything else declines the action and is handled as a new request.
4. `{"type": "stop"}` ends the session after the last utterance is processed.

**Host → client:** every event has `utterance` (1, 2, …).
- `ready`
- `speech_start`
- `partial` `{text}`: live transcript while speaking, from the fast speech model when one is configured
- `speech_end`, or `speech_dropped` (under ~0.2 s of speech: clicks, coughs)
- then the usual `transcript`, `tool`, `delta`, `final` `{result}` or `error`
- `done` after `stop`

**How utterances are found:** voice activity comes from Silero VAD (MIT, bundled, CPU) on 32 ms chunks:
- speech starts after ~96 ms of speech; ~256 ms of audio from before the start is kept
- it ends after `end_silence_ms` of quiet, or 30 s
- noise, music and key clicks do not start an utterance
- with `"model": "level"` a chunk counts as speech when it is 3× louder than the learned room level, so steady noise (hiss, a beep) does start one: in a test, 2 s of hiss became an empty utterance with `level` and nothing with `silero`

In respond mode the session keeps the conversation (20 turns), so each utterance is a follow-up. `history` in `start` seeds it.

**Speaker labels** (opt-in, when `GET /v1/capabilities` shows `listen.speakers: true`): `transcript` and `final` get `"speaker": {"id": "S1", "name"?: "Ali", "score": 0.83, "also"?: ["S2"]}`. `listen.speaker_model` names the labeller in use.
- `id` is the session's label for the voice (`S1`, `S2`, …).
- **Nemotron-3-Diarization** (preferred when set up): every 32 ms of the session's audio goes into one streaming diarizer, and a sentence takes the speaker who talked most during it. `score` is that speaker's share of the talk; `also` lists anyone else who spoke over them (≥ 0.3 s and 15% of the sentence). Up to 8 speakers per session, no enrolled names. Needs `OPENVOICE_DIAR_LIB` (the `libnemo_speech_asr_c` library from NeMo-Speech.cpp) and `OPENVOICE_DIAR_MODEL` (the Q8 GGUF, SHA-256 checked); neither is bundled, see "Speaker labels (optional download)" in `host/README.md`. On an M1 Max: no added wait (median speech end → transcript 480 ms vs 525 ms without labels), 48/48 labels right on a two-voice test, about 20% of one CPU core while listening.
- **CAM++** (fallback): one voiceprint per sentence. `name` is added when the voice matches an enrolled one; `score` is the cosine similarity to the matched voice (threshold 0.35), not a probability. Needs the optional `sherpa-onnx` package and the CAM++ model at `OPENVOICE_SPEAKER_MODEL` (SHA-256 checked); neither is bundled, see `host/README.md`. This path is not run in CI (no `sherpa-onnx` there); the tests use a fake embedder.
- With neither, `speakers: true` gets `400 unsupported_option`.
- The field is left out when labelling is late (45 ms for CAM++, 1.5 s for Nemotron) or fails; the utterance carries on without it.
- In respond mode the model is told who spoke: each request it sees starts with `[Speaker S1]` (or the name), so it keeps track of who said what. `raw` and `text` stay untagged.
- Labels are a hint for display, notes and the conversation. They never authorise an action.

### Voice enrolment: `/v1/speakers` (needs speaker labels)

Enrolment lets CAM++ labels show a person's name (Nemotron labels don't use it). All three routes need auth and return `400 unsupported_option` when CAM++ is not set up.

- `POST /v1/speakers`, multipart: `name` (1–64 characters, no control characters; spaces around it are trimmed), `consent` = `true`, and `audio` (any format `/v1/dictate` takes, up to 60 s).
  - `consent: true` states that the person being enrolled agrees. Without it the request is `400 bad_request`.
  - The host keeps only the speech (Silero VAD) and needs 10 s of it, from one person; otherwise `400 too_little_speech`. Recording about 15 s is enough.
  - It stores one voiceprint, the mean of four 2.5 s embeddings, then discards the audio. Enrolling a name again replaces it.
  - Returns `{"id": "Ali", "name": "Ali"}`. Today the id is the name.
- `GET /v1/speakers` returns `{"model": "...", "speakers": [{"id", "name"}]}`. Voiceprints are never returned.
- `DELETE /v1/speakers/{id}` returns `{"id", "deleted": true}`, or `404 not_found`.
- A store written for another speaker model is refused with `409 enrolment_failed`; delete the file and enrol again.

**Privacy.** A voiceprint is biometric data.
- It stays on the host's computer, in `OPENVOICE_SPEAKERS` (default `~/.openvoice/speakers.json`). The folder is 0700 and the file 0600; it is never sent anywhere.
- Deleting an enrolment, or the file, removes it for new sessions. A running session keeps its copy until it ends.
- Enrol only people who agree, and treat labels as advisory: two people can sound alike (in T20 tests, 3 of 208 other speakers' turns got the enrolled name).

## WebSocket: `GET /v1/dictate/stream`

For live text while speaking, and to start recognition before the user stops. Auth uses the same bearer header, or `?token=` for clients that cannot set headers (browsers).

Client → server:

1. Text frame `{"type": "start", "options": DictateOptions, "audio": {"encoding": "pcm_s16le", "sample_rate": 16000, "channels": 1}}`.
2. Binary frames: raw PCM, 20–200 ms each, in order.
3. Text frame `{"type": "stop"}` when the user stops, or `{"type": "cancel"}` to drop everything.

Server → client:

- `{"type": "ready", "request_id": "..."}` after `start`.
- `{"type": "partial", "text": "can we move the", "stable_chars": 12}`: the live transcript (raw, not polished). The first `stable_chars` characters will not change. Only sent when `capabilities.streaming.partials` is true.
- `{"type": "final", "result": DictateResult}` after `stop`, then the server closes with code 1000.
- `{"type": "error", "error": {...}}`, then close with code 1011 (server) or 1008 (auth or policy).
- `{"type": "cancelled"}` after `cancel`, then close with code 1000.

Rules:
- If no audio arrives for 30 s, the server sends `error` with `bad_request` and closes.
- If the connection drops before `final`, the result is lost. The app must keep its own copy of the audio and retry with `POST /v1/dictate` using the same `request_id`.
- A host whose backend cannot stream still accepts this endpoint. It buffers audio and sends only `final`.

## How the host uses vLLM-Omni (informative, may change)

- **Speech:** vLLM serving Qwen3-ASR (`vllm serve Qwen/Qwen3-ASR-1.7B`). It is called through `/v1/audio/transcriptions` or `/v1/chat/completions` with `input_audio`; T1 and T2 decide which one is faster and more reliable. Dictionary terms go into the ASR context prompt (Qwen3-ASR accepts context text).
- **Polish:** any OpenAI-compatible `/v1/chat/completions`: a local vllm-metal server, vLLM on a GPU, or a hosted API.
- **Streaming partials:** either repeated recognition of the growing buffer, or the backend's realtime endpoint where it exists. This is an internal choice behind the same WebSocket.
- **Local Mac:** the same host runs against vllm-metal on `127.0.0.1`.

## Out of scope for phase 1 (reserved)

- Speech output (TTS) and full-duplex conversation: later phases (`docs/subsystems/tts-director.md`, `full-duplex.md`).

- Actions and task execution (`mode: "command"`). Later these will go through MCP tools on the device; the host returns a proposed tool call, and the app confirms and runs it.
- Translate and rewrite modes.
- User accounts, sync and history on the server.
