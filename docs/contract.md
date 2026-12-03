# OpenVoice gateway contract v0

This is the only interface between OpenVoice apps (macOS, iOS, Android, ...) and the server side. Apps never call vLLM-Omni directly. The gateway is a small Python service in front of vLLM-Omni. It may run on the same Mac (`http://127.0.0.1:<port>`) or on a GPU server; apps cannot tell the difference.

Machine-readable form of the HTTP part: [`openapi.yaml`](openapi.yaml). The WebSocket part is specified below only.

## Principles

1. **Never lose what the user said.** If polishing fails, the gateway still returns the raw transcript (`text = raw`, plus a warning). If recognition fails, it returns an error, and the app keeps the audio for retry.
2. **Thin apps.** Prompts, the dictionary merge and model choice live in the gateway. Apps send audio plus context and insert `text`.
3. **Context is opt-in.** Every context field is optional. Apps send only what the user allowed (for example, no surrounding text unless the user turned it on).
4. **No storage by default.** The gateway keeps no audio or text after the response. Logs hold ids, sizes, timings and error codes, never content.
5. **Versioned and additive.** All paths start with `/v1`. New fields may appear in v0.x; clients ignore unknown fields. A breaking change means `/v2`.

## Auth

`Authorization: Bearer <token>` is required whenever the gateway listens on anything other than `127.0.0.1`. On localhost a token is optional. A missing or wrong token gets `401 unauthorized`.

## Audio

- Preferred: WAV, PCM signed 16-bit little-endian, 16 kHz, mono.
- Also accepted on `POST /v1/dictate`: any format ffmpeg decodes (m4a/AAC, webm/opus, mp3). The gateway converts it.
- Streaming accepts raw `pcm_s16le` 16 kHz mono only.
- Limits: `max_audio_seconds` from `/v1/capabilities` (default 600). Longer audio gets `413 audio_too_long`.

## Shared objects

### `DictateOptions`

| Field | Type | Default | Meaning |
|---|---|---|---|
| `request_id` | string (≤ 64) | generated | Client-generated id. Repeating a finished id within 10 minutes returns the same result (safe retry). |
| `mode` | `"transcribe"` \| `"polish"` \| `"translate"` | `"polish"` | `transcribe` = recognition only. `polish` = recognition, then LLM clean-up (fillers, false starts, punctuation, formatting). `translate` (contract 0.3) = recognition, then translation of the **raw** transcript into `output_language`; `raw` keeps what was said. Reserved for later: `"rewrite"`, `"command"`. |
| `language` | string | `"auto"` | BCP-47 hint (`en`, `zh`, `zh-Hant`, `yue`, ...) or `auto`. Mixed Chinese-English is normal and needs no flag. |
| `output_language` | string | none | Required for `translate`, rejected for other modes (`400 unsupported_option`). One of `capabilities.output_languages` (`en`, `zh`, `zh-Hant`, `yue`, `ja`, `ko`, `fr`, `de`, `es`, …). |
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
- `timings_ms` is measured on the gateway. Apps add their own upload and insert times for end-to-end numbers.
- An empty recording gives `200` with `text: ""` and `raw: ""`, never an error.

### Errors

Every non-2xx response has this body:

```json
{ "error": { "code": "backend_unavailable", "message": "ASR backend did not answer in 10 s", "retryable": true } }
```

| HTTP | `code` | `retryable` | When |
|---|---|---|---|
| 400 | `bad_request` | no | Malformed JSON or missing audio. |
| 400 | `unsupported_option` | no | A reserved mode or option this gateway does not implement. |
| 401 | `unauthorized` | no | Token missing or wrong. |
| 413 | `audio_too_long` | no | Over `max_audio_seconds`. |
| 415 | `bad_audio` | no | Cannot decode. |
| 429 | `rate_limited` | yes | Too many concurrent sessions. `Retry-After` header set. |
| 502 | `asr_failed` | yes | The speech model returned an error. |
| 503 | `backend_unavailable` | yes | The speech model is not reachable or still loading. |
| 502 | `mt_failed` | yes | `/v1/translate`: the translation model gave no usable output. |
| 502 | `tts_failed` | yes | `/v1/speak`: the TTS model returned an error. |
| 500 | `internal` | yes | Anything else. |

The LLM never causes an error response; its failures become `warnings: ["polish_failed"]`.

## HTTP endpoints

### `GET /v1/health`

`200 {"status": "ok" | "degraded" | "down", "version": "0.1.0", "backends": {"asr": {"ok": true, "model": "..."}, "llm": {"ok": false, "model": "..."}}}`. `degraded` means ASR works but LLM does not, so `polish` falls back to raw text.

### `GET /v1/capabilities`

```json
{
  "contract": "0.1",
  "modes": ["transcribe", "polish"],
  "languages": ["auto", "en", "zh", "yue", "ja", "ko"],
  "streaming": { "available": true, "partials": true },
  "max_audio_seconds": 600,
  "max_dictionary_terms": 500,
  "audio_formats": ["wav", "pcm_s16le", "m4a", "webm", "mp3"]
}
```

Apps read this at start and hide what is not available.

### `POST /v1/dictate`

`multipart/form-data` with two parts:
- `audio`: the recording (file).
- `options`: `DictateOptions` as a JSON string (optional; defaults apply).

Response: `200 DictateResult`, or an error as above. This is the whole MVP: record until the hotkey is released, send, insert `text`.

### Respond mode, streaming and follow-ups (contract 0.4)

- **`mode: "respond"`** on `/v1/dictate`: the spoken request is answered or carried out (Voxt-style Ask/Rewrite).
  - The model may call tools: weather, and a Wikipedia lookup.
  - Options: `output_language` (optional reply language) and `context.selected_text` (text the request is about).
  - The result adds `tool_calls: [{name, arguments, ms}]`. If no answer is produced, `text` is empty and the warning is `respond_failed`.
- **`history`:** a list of `{role: "user"|"assistant", content}`, up to 20 turns. It carries the earlier conversation, so a request can be a follow-up ("now in Chinese", "shorter").
- **`POST /v1/respond`:** a typed request or follow-up. JSON body `{text, history?, output_language?, context?, request_id?}`. Same result shape as `/v1/dictate`.
- **Streaming:** add `?stream=1` to `/v1/dictate` or `/v1/respond`. The response is `text/event-stream` with these events, in order:
  - `transcript` `{raw, language}`: speech only, right after recognition
  - `tool` `{name, arguments}`: when a lookup starts
  - `delta` `{text}`: pieces of the answer as they are written
  - `final` `<result>`: the same object as the non-streaming response
  
  On failure the last event is `error` `{code, message, retryable}`. Every mode streams; only respond produces `delta` events.

### `POST /v1/translate` (contract 0.3)

Translate typed, pasted or selected text. JSON body `{"text": "...", "output_language": "en", "dictionary": [DictTerm], "request_id": "..."}` (text ≤ 8000 characters). Returns `{"request_id", "source", "text", "output_language", "warnings", "timings_ms", "models"}`. Dictionary terms are kept as spelled. If the model gives no usable translation, the response is `502 mt_failed` (retryable): there is no recording to keep here.

### `POST /v1/speak` (contract 0.3, stage 2)

Text to speech. JSON body `{"input": "...", "voice": "Ryan", "language": "English", "instructions": "calm, warm", "response_format": "wav"}`; only `input` is required (≤ 4000 characters). `instructions` carries style or emotion for models that support it. Returns the audio bytes (`audio/wav` by default). Errors: `503 backend_unavailable` (TTS not configured or unreachable), `502 tts_failed`. `capabilities.speak.available` says whether it is on.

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
- A gateway whose backend cannot stream still accepts this endpoint. It buffers audio and sends only `final`.

## How the gateway uses vLLM-Omni (informative, may change)

- **Speech:** vLLM serving Qwen3-ASR (`vllm serve Qwen/Qwen3-ASR-1.7B`). It is called through `/v1/audio/transcriptions` or `/v1/chat/completions` with `input_audio`; T1 and T2 decide which one is faster and more reliable. Dictionary terms go into the ASR context prompt (Qwen3-ASR accepts context text).
- **Polish:** any OpenAI-compatible `/v1/chat/completions`: a local vllm-metal server, vLLM on a GPU, or a hosted API.
- **Streaming partials:** either repeated recognition of the growing buffer, or the backend's realtime endpoint where it exists. This is an internal choice behind the same WebSocket.
- **Local Mac:** the same gateway runs against vllm-metal on `127.0.0.1`.

## WebSocket: `GET /v1/converse` (full-duplex, contract 0.2)

A live spoken conversation: the user and the assistant can talk at the same time, and the model decides when to speak.

- **Protocol:** the gateway relays the [vLLM-Omni realtime duplex protocol](https://github.com/vllm-project/vllm-omni/blob/main/docs/serving/realtime_duplex_api.md) unchanged, in both directions. That protocol is the OpenAI Realtime event vocabulary plus duplex extensions: one JSON object per text frame, audio as base64 inside it. Apps use any client for that protocol, for example `vllm_omni.clients.duplex.DuplexClient` pointed at the gateway's URL.
- **What the gateway adds:** auth (the same bearer header, or `?token=` as for `/v1/dictate/stream`), the shared session limit, and one place to hold context, instructions and tools later.
- **Errors before or during relaying** use this contract's shape (`{"type": "error", "error": {code, message, retryable}}`), then the gateway closes the socket:
  - `backend_unavailable` (close code 1011): duplex not configured, the model is unreachable, or it dropped the connection.
  - `bad_request` (1008): a binary frame (the protocol is text frames only).
  - `unauthorized` (1008).
  
  Errors the model sends arrive as its own realtime `error` events.
- **Capabilities:** `GET /v1/capabilities` has `converse: {"available": bool, "protocol": "openai-realtime+vllm-omni-duplex"}`. `GET /v1/health` lists a `duplex` backend when one is configured.
- **Apps must:**
  - cancel their own echo (Apple voice processing, Android `AcousticEchoCanceler`), since the microphone stays open while the answer plays
  - stop playback the moment the user starts talking
  - report playback as the protocol describes
- **Server config:** `OPENVOICE_DUPLEX_URL`, for example `ws://127.0.0.1:8097/v1/realtime?duplex=1`. Unset means `/v1/converse` is off.

## Out of scope (reserved)

- Actions and task execution (`mode: "command"`). Later these will go through MCP tools on the device; the gateway returns a proposed tool call, and the app confirms and runs it.
- Translate and rewrite modes.
- User accounts, sync and history on the server.
