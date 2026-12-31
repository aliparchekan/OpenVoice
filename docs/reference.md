# Reference: the OpenVoice host API (contract 0.9)

This is the only interface between OpenVoice clients (desktop input method, phone, web) and the Personal Host. Clients never call model servers directly. The host's voice-session service (`host/sessions`) sits in front of local model workers (`host/workers`), chosen by the provider router (`host/router`). It may run on the same Mac (`http://127.0.0.1:<port>`) or on a GPU server; apps cannot tell the difference.

Machine-readable form of the HTTP part: [`openapi.yaml`](openapi.yaml). The one WebSocket, `/v1/listen`, is specified below only (OpenAPI has no WebSocket type).

**Status:** all of this API is on `main` (`host/`). The speaker fields in `/v1/listen` and `POST /v1/speak` are Labs features. `talk` in `/v1/listen` is part of the Speak milestone, in the macOS Rust host (`host/macos-rust`) only; the host still needs `OPENVOICE_LABS=1` for it. How the host is built behind it: [subsystems/](subsystems/README.md).

## Principles

1. **Never lose what the user said.** If polishing fails, the host still returns the raw transcript (`text = raw`, plus a warning). If recognition fails, it returns an error, and the app keeps the audio for retry.
2. **Thin apps.** Prompts, the dictionary merge and model choice live in the host. Apps send audio plus context and insert `text`.
3. **Context is opt-in.** Every context field is optional. Apps send only what the user allowed (for example, no surrounding text unless the user turned it on).
4. **No persistent history.** Multipart uploads can use temporary files, and finished `/v1/dictate` results are cached in memory for retries. See [storage](subsystems/storage.md) for retention and cleanup. Logs hold ids, sizes, timings and error codes, never content.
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
| `mode` | `"transcribe"` \| `"polish"` \| `"translate"` \| `"respond"` \| `"summarize"` | `"polish"` | `transcribe` = recognition only (plus the user's own `replacements`, if sent). `polish` = recognition, then LLM clean-up (fillers, false starts, self-corrections such as "2 p.m. No, 3 p.m." → "3 p.m.", punctuation, formatting). `translate` = recognition, then translation of the **raw** transcript into the fixed or paired target; `raw` keeps what was said. `summarize` = recognition, then a short summary in the language spoken (see Summarize mode). Reserved for later: `"rewrite"`, `"command"`. |
| `language` | string | `"auto"` | BCP-47 hint (`en`, `zh`, `zh-Hant`, `yue`, ...) or `auto`. Mixed Chinese-English is normal and needs no flag. |
| `output_language` | string | none | For `translate`, send exactly one of `output_language` and `translation_pair`. A fixed target is one of `capabilities.output_languages` (`en`, `zh`, `zh-Hant`, `yue`, `ja`, `ko`, `fr`, `de`, `es`, …). Optional for `respond`. |
| `translation_pair` | two codes from different language families | none | For `translate` on the Rust host when advertised in `capabilities.translation_pairs`. Either order works. The first language is the fallback. |
| `speed` | `"accurate"` \| `"fast"` | `"accurate"` | `fast` uses the 4-bit speech model: about 100 ms faster, slightly more errors on mixed Chinese-English. `400 unsupported_option` when `capabilities.speeds` lacks it. |
| `clean_up` | boolean | `true` | For `translate`: drop hesitations (`um`, `uh`, `ah`, `er`, `hmm`, `呃`, `嗯`) from English and Chinese speech before translating (in other languages such words can mean something: German `er` is "he"), so the translation has none. Words that may mean something (`you know`, `那个`, repeats) stay. A spoken self-correction ("at 2 p.m. No, 3 p.m.", "John. Sorry, I mean Jake", "两点的会。不对，三点") is resolved by the clean-up model first, so only "3 p.m." is translated; that one extra call (~0.2–0.3 s) happens only when such a cue is heard. `false` translates every word; `raw` always keeps them. Ignored by other modes (`polish` always resolves self-corrections). |
| `form` | `"paragraph"` \| `"bullets"` | `"paragraph"` | For `summarize`: one short paragraph, or lines starting with `- `. Rejected for other modes (`400 unsupported_option`). |
| `stutter` | boolean | `false` | For `polish`: clean-up for stuttered speech (the macOS app's Accessibility mode). The stuttered starts of a word are removed first, by rule, keeping the word the speaker reached: part-word starts ("w- w- want", "b-b-Bob") and starts the recognizer wrote as words ("Joe, Joe, John" is "John"). A stretched sound ("Ssssso") or a block ("...", a dash) also sends the sentence to the clean-up model, whose prompt then has rules for stuttering. If the model fails, the rule-based result is returned. `raw` always keeps every word. Ignored by other modes. |
| `style` | `"as_is"` \| `"casual"` \| `"neutral"` \| `"formal"` | `"neutral"` | Tone for `polish`. `as_is` keeps the wording and only fixes fillers and punctuation. When it is not sent, the host picks it from `context` (see "App-aware styles" below). |
| `instructions` | string (≤ 2000) | none | The user's own rule for this app or for all apps ("use British spelling", "bullets for lists"). Added to the polish prompt. |
| `dictionary` | `DictTerm[]` (≤ 500) | `[]` | Names and jargon. Sent to the speech model as context where it supports that, and always to the LLM. |
| `replacements` | `Replacement[]` (≤ 500) | `[]` | The user's own shortcuts, `{say, write}` (`say` ≤ 100 characters, `write` ≤ 2000): whenever `say` is heard as whole words, in any case, `write` is written instead ("btw" → "by the way", "my email" → the address). Applied in `transcribe`, `polish` and `summarize` (after recognition and clean-up, so the model never sees the expansion) and in `translate` (before translating; `write` is kept as it is). Not used in `respond`. `raw` keeps what was said. |
| `context` | `AppContext` | none | Where the text will go. |
| `computer` | `ComputerOptions` | off | Labs, Rust host only: let respond mode do tasks in the Mac's apps (see [Computer use](#computer-use-labs)). `{"enabled": false, "input": "background" \| "foreground", "apps": [bundle ids approved "always", ≤ 100]}`. Checked strictly: an unknown field is `bad_request`. |

`DictTerm`: `{ "term": "WorkSwarm", "aliases": ["work swarm", "works for"] }`. `term` is the spelling to output. `aliases` are known mishearings the LLM may map to it.

`AppContext`:

| Field | Type | Meaning |
|---|---|---|
| `app_id` | string | Bundle id or package name (`com.tinyspeck.slackmacgap`, `com.android.chrome`). |
| `app_name` | string | Display name. |
| `field_kind` | `"chat"` \| `"email"` \| `"document"` \| `"code"` \| `"search"` \| `"terminal"` \| `"other"` | The app's best guess of the target field. Picks the polish style when `style` is not sent. |
| `text_before` | string (≤ 2000) | Text before the cursor. Opt-in only. |
| `selected_text` | string (≤ 8000) | Current selection. Opt-in only. |
| `url_host` | string | For browsers: host only, never the full URL. |

**App-aware styles.** In `polish`, a request that sends no `style` gets one from where the text goes:

| `field_kind` | Style |
|---|---|
| `chat` | `casual` |
| `email` | `formal` |
| `document`, `other` | `neutral` |
| `search`, `code`, `terminal` | literal |

- With `field_kind` `other` (the default), the host looks up `app_id` in its table of common mail, chat, terminal and code-editor apps (`host/sessions/prompts/apps.json`); unknown apps stay `neutral`.
- **Literal** skips the clean-up model: the text is the transcript without clear hesitations, its trailing full stop, or the capital the recognizer gave an ordinary first word (`Um, git status.` → `git status`; `README` and `I` stay). Dictionary aliases become their terms and replacements still apply; `instructions` are not used.
- **The user's own table:** `OPENVOICE_STYLES` on the host names a JSON file, `{"kinds": {"chat": "neutral"}, "apps": {"com.example.notes": "formal", "com.example.ide.": "literal"}}`. Values are `as_is`, `casual`, `neutral`, `formal` or `literal`; an `apps` key ending in `.` is a prefix. An `apps` entry comes first, then `field_kind`, then the built-in app table. A `kinds` entry for `other` also applies to requests that send no context. The file is re-read when it changes; a missing or invalid file (or one over 64 KB) is ignored with a log line.
- A chosen `casual` or `formal` is used when the clean-up model runs for a filler, repeat or correction; on its own it doesn't run the model (unlike a `style` the app sends), so a clean dictation stays as fast as before.
- A `style` the app sends always wins.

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
  "models": { "asr": "Qwen/Qwen3-ASR-1.7B", "llm": "mlx-community/Qwen3-4B-Instruct-2507-4bit" }
}
```

- `text` is what the app inserts. `raw` is the recognizer's output, kept for history and retry.
- `language` is the hint the app sent, else the language the recognizer reported, else read from the transcript: `zh` when it is mostly Han characters, `en` when it has at least three common English words ("the", "and", "you"; words German, Dutch or Spanish share, such as "in" and "so", do not count) and no accented letters. Otherwise it stays `auto` with the warning `language_uncertain`. Hesitations are dropped only in `en` and `zh` (`clean_up`), so this matters with a recognizer that reports no language, such as vLLM serving Qwen3-ASR.
- `warnings` values: `polish_failed` (`text` equals `raw`), `polish_not_needed` (the transcript had no fillers, repeats or dictionary aliases, so the clean-up model was skipped and `text` equals `raw`), `translate_failed` (`text` equals `raw`), `summary_not_needed` (under 40 words or 80 Chinese characters: nothing to shorten, so the model was skipped), `summarize_failed` (`text` is the transcript without hesitations), `respond_failed` (no answer; `text` is empty), `polish_skipped_empty`, `dictionary_truncated`, `context_truncated`, `language_uncertain`, `noise_removed` (a cough, sneeze or sound tag written as words, or an utterance of only hesitation, was left out of `text`; `raw` keeps it).
- `notes` (respond mode only, present only when used): the absolute paths of the notes whose passages were given to the model. See [Notes folders](#notes-folders).
- `timings_ms` is measured on the host. Apps add their own upload and insert times for end-to-end numbers. With a speech server on this Mac that reports them (`mlx_asr.py`), the Rust host adds that server's share of `asr`: `asr_queue` (waiting for the model) and `asr_infer` (recognition).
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
| 408 | `upload_timeout` | yes | The request body took more than 60 s to arrive. |
| 413 | `audio_too_long` | no | Over `max_audio_seconds`; a larger upload is refused while it arrives. |
| 413 | `text_too_long` | no | `/v1/speak`: the speech is longer than the speech output model makes in one call. Send less text. |
| 415 | `bad_audio` | no | Cannot decode. |
| 429 | `rate_limited` | yes | Too many concurrent sessions. `Retry-After` header set. |
| 502 | `asr_failed` | yes | The speech model returned an error. |
| 503 | `backend_unavailable` | yes | The speech model is not reachable or still loading. |
| 502 | `mt_failed` | yes | `/v1/translate`: the translation model gave no usable output. |
| 502 | `tts_failed` | yes | `/v1/speak`: the speech output model gave no whole audio. |
| 500 | `internal` | yes | Anything else. |

The LLM never causes an error response; its failures become `warnings: ["polish_failed"]`.

## HTTP endpoints

### `GET /v1/health`

`200 {"status": "ok" | "degraded" | "down", "version": "0.1.0", "backends": {"asr": {"ok": true, "model": "...", "local": true, "host": "127.0.0.1"}, "llm": {"ok": false, "model": "...", "local": false, "host": "api.example.com"}}}`. `degraded` means ASR works but LLM does not, so `polish` falls back to raw text. `local` says whether a stage runs on this device; `host` names its server, which can be one the user set for that stage ([cloud-provider](subsystems/cloud-provider.md)).

### `GET /v1/capabilities`

```json
{
  "contract": "0.9",
  "modes": ["transcribe", "polish", "translate", "respond", "summarize"],
  "listen": {"available": true, "vad": "silero", "vad_models": ["silero", "level", "off"],
             "speakers": true, "speaker_model": "nemotron-3-diarization-q8_0", "talk": false},
  "speeds": ["accurate", "fast"],
  "output_languages": ["ar", "bn", "cs", "de", "en", "es", "fa", "fr", "gu", "he", "hi", "id", "it", "ja", "km", "ko",
                       "mr", "ms", "my", "nl", "pl", "pt", "ru", "ta", "te", "th", "tl", "tr", "uk", "ur", "vi", "yue",
                       "zh", "zh-Hans", "zh-Hant"],
  "tools": {"enabled": false, "mcp": ["create_reminder", "list_shortcuts", "now", "open_url", "run_shortcut"]},
  "notes": {"enabled": true, "files": 212, "passages": 1840, "skipped": 0, "indexing": "ready"},
  "jobs": {"enabled": false, "modes": ["transcribe", "polish", "translate"], "max_seconds": 14400},
  "languages": ["auto", "en", "zh"],
  "speak": {"enabled": false, "model": null},
  "max_audio_seconds": 600,
  "max_dictionary_terms": 500,
  "audio_formats": ["wav", "pcm_s16le", "m4a", "webm", "mp3"]
}
```

This is a host with the fast model, Nemotron speaker labels and the example MCP servers (`host/mcp.example.json`). `speak` is `{"enabled": true, "model": "Qwen/Qwen3-TTS-12Hz-1.7B-CustomVoice"}` with speech output on (Labs, see [`POST /v1/speak`](#post-v1speak-labs)). `speeds` is `["accurate"]` without a fast model; `listen.speakers` is `false` and `speaker_model` `null` without a speaker model; `tools.mcp` is empty without `OPENVOICE_MCP`; `notes` is `{"enabled": false}` without `OPENVOICE_NOTES` (see [Notes folders](#notes-folders)).

Apps read this at start and hide what is not available.

### `POST /v1/dictate`

`multipart/form-data` with two parts:
- `audio`: the recording (file).
- `options`: `DictateOptions` as a JSON string (optional; defaults apply).

Response: `200 DictateResult`, or an error as above. This is the whole MVP: record until the hotkey is released, send, insert `text`.

### Paired translation

Choose any pair listed in `translation_pairs` by the Rust host's
`GET /v1/capabilities`. For `/v1/listen` or `/v1/dictate`, send the two
language codes in either order. For example, to translate between French
and German, use these options.

```json
{"mode":"translate","language":"auto","translation_pair":["fr","de"]}
```

The host chooses one target per utterance. If it recognizes either language
in the pair, it translates into the other. If the language is uncertain or
outside the pair, it translates into the **first language**. Reverse the
order to change the fallback. With voice detection off, the entire recording
is one utterance.

For direction selection, the host groups `zh`, `zh-Hans`, `zh-Hant` and `yue`
into one family. A pair can include only one of these codes. With
`["zh-Hant","en"]`, speech labeled `zh` goes to English and speech labeled
`en-US` goes to Traditional Chinese. The output keeps the selected code.

For a nonempty transcript, `output_language` reports the chosen target even
on `translate_failed`. See the [Rust direction rules](../host/macos-rust/README.md#paired-translation)
for mixed speech and the limits of language detection. The Python host
requires a fixed `output_language`.

### Summarize mode

- **`mode: "summarize"`** on `/v1/dictate` and `/v1/listen`: the transcript, without hesitations in English and Chinese, is summarized by the text model in the language spoken. `form` picks a paragraph or bullets; dictionary terms keep their spelling; `replacements` apply to the summary. `output_language` is rejected.
- Under 40 words (or 80 Chinese characters) there is nothing to shorten: `text` is the transcript and the warning is `summary_not_needed`.
- A summary is kept only if the model finished, it is shorter than the source, it is in the source's language, and every number in it appears in the source. Otherwise, or when the model fails or the text is too long for its context, `text` is the transcript and the warning is `summarize_failed`.
- In `/v1/listen` each utterance is summarized on its own, so use push-to-talk (`"vad": {"model": "off"}`) to summarize a whole dictation.

### Respond mode, streaming and follow-ups

- **`mode: "respond"`** on `/v1/dictate`: the spoken request is answered or carried out, or the selected text is rewritten.
  - With tools enabled (`OPENVOICE_TOOLS=1` on the host, off by default because the query leaves the device), the model may call `get_weather` (wttr.in) and `web_search` (Wikipedia API; set `OPENVOICE_CONTACT` to a project URL or email, as Wikimedia's robot policy asks). They are not offered when the request has `context.selected_text`, so the model cannot copy the selection into a lookup. Lookups use the system proxy if one is set. `GET /v1/capabilities` reports `tools.enabled`.
  - With MCP servers configured (`OPENVOICE_MCP`, see below), their tools are offered too.
  - Options: `output_language` (optional reply language) and `context.selected_text` (text the request is about).
  - With computer use on (Labs, see [below](#computer-use-labs)), the model may call `do_on_mac` to do a task in the Mac's apps.
  - The result adds `tool_calls: [{name, arguments, ms, approved?}]`; `approved` is present for actions that needed confirmation. If no answer is produced, `text` is empty and the warning is `respond_failed`.
- **`history`:** a list of `{role: "user"|"assistant", content}`, up to 20 turns. It carries the earlier conversation, so a request can be a follow-up ("now in Chinese", "shorter").
- **`POST /v1/respond`:** a typed request or follow-up. JSON body `{text, history?, output_language?, context?, computer?, request_id?}`. Same result shape as `/v1/dictate`.
- **Streaming:** add `?stream=1` to `/v1/dictate` or `/v1/respond`. The response is `text/event-stream` with these events, in order:
  - `transcript` `{raw, language}`: speech only, right after recognition
  - `confirm` `{id, name, label, arguments, timeout_s, kind?, choices?}`: an action waits for the user (see below)
  - `tool` `{name, arguments}`: when a lookup or action starts
  - `delta` `{text}`: pieces of the answer as they are written
  - `task` and `step`: a computer-use task starts, takes a step, and ends (see [Computer use](#computer-use-labs))
  - `final` `<result>`: the same object as the non-streaming response
    - In respond mode, `final.text` is what to insert and can differ slightly from the joined `delta`s: an intro line such as "Sure, here's a reply:" and Markdown line-break spaces are removed. Show the `delta`s as a live preview, then replace them with `final.text`.
  
  On failure the last event is `error` `{code, message, retryable}`. Every mode streams; only respond produces `delta` events.

### MCP tools and confirmations

- **Servers:** `OPENVOICE_MCP` names a JSON file in the common `mcpServers` format: stdio `{"command", "args", "env"?, "cwd"?}` or streamable HTTP `{"url", "headers"?}`. See `host/mcp.example.json` and the example server `host/mcp_servers/mac.py`. A server that fails to start is skipped with a warning.
  - Tools keep their own names; when two servers share a name, the later one is called `server__tool`.
  - `GET /v1/capabilities` lists them in `tools.mcp`.
  - `"notes": true` per server: its tools are also offered when passages from the user's notes are in the prompt. The default is `false` for every server: even a local program can send its arguments over the network, and its read-only tools run without asking.
- **Which tools ask first:** with `"confirm": "auto"` (the default), the host trusts the server's `readOnlyHint`. A tool marked read-only runs without a prompt. Other tools send a `confirm` event and wait.
  - Set `"confirm": "always"` to prompt for every call to that server, even if its annotations mark the tool read-only. Unsupported values log a warning and fall back to `"auto"`.
- **Answering:**
  - `POST /v1/confirm` with `{"id", "approve": true|false}`, or `{"id", "choice"}` for a question with `choices`.
  - In a listening session, `{"type": "confirm", "id", "approve"}` or `{"type": "confirm", "id", "choice"}`, or simply say yes or no.
  - No answer within `timeout_s` (60 s) counts as no. A declined action does not run, and the model says so.
- **Without a stream** (plain `POST /v1/respond` or `/v1/dictate`), nobody can be asked, so actions are declined. Read-only tools still run.

### Computer use (Labs)

Respond mode can do a task in the apps on the user's Mac through openJiuwen Computer Use: how it works, its limits and what it never does are in [computer-use](subsystems/computer-use.md).

- **Where:** the Rust host (`host/macos-rust`) only. `GET /v1/capabilities` shows `computer: {"enabled": true}` on a host that can do tasks and no `computer` otherwise. The Python host does not know the `computer` option and answers `400` to the whole request, so send the option only to a host that shows it.
- **When:** the host runs with `OPENVOICE_LABS=1` and `OPENVOICE_CUA_PYTHON` (the Python of the user's engine build), and the request sends `computer.enabled: true`. The text model is first asked whether the request asks for something to be done on the Mac now; if so, it is offered `do_on_mac(task)`, except for requests with `context.selected_text` or passages from the user's notes. Its tool result is the task's one-line result (only "Done." for a done task when the text model is off this device and is not the computer-use model: that result is written from the screen), and the model's answer follows as usual.
- **The model:** the `cua` route, `OPENVOICE_CUA_URL`, `OPENVOICE_CUA_MODEL` and `OPENVOICE_CUA_KEY` (default: the text model, while that runs on this device: a model elsewhere reads the screen only when `OPENVOICE_CUA_URL` names it, otherwise computer use is off). `OPENVOICE_CUA_IMAGES=1` sends it screenshots too.
- **One task per host.** A second one while a task runs gets a result saying the Mac is busy.
- **It always asks.** The plan, each app the first time, and any action that sends, buys, deletes, quits an app, moves files or runs a shortcut. There is no setting that asks nothing ([D-009](decisions/D-009-ask-before-acting.md)).
- **Events**, in the stream or on the socket (with `utterance`):
  - `task` `{state: "started", id, text}` with the task and its number (no other task of this host has it), then `{state: "ended", text, status, always_apps}`: `text` is the result line; `status` is `done`, `stopped`, `limit`, `refused` or `failed`; `always_apps` lists the bundle ids the user approved "Always" during the task, for the app to keep and send back in `computer.apps`.
  - `step` `{n, app, action, text}`: an action is about to run.
  - `confirm` with `kind` (`"plan"`, `"app"` or `"action"`) and `choices` (`["session", "always", "no"]` for an app, `["yes", "no"]` otherwise). Answer with a `choice`. `approve: true` is the question's first choice, its mildest yes, and `approve: false` is `no`. A choice the question did not offer is `no`. A plan or app question waits 120 s (`timeout_s`), an action one 60 s; no answer is no. Without a stream nothing can be asked, so the plan is declined.
- **Stopping:** `POST /v1/task/stop` returns `{"stopped": true}` when a task was running, `false` otherwise (always `false` on the Python host, which has no computer use). In a listening session, `{"type": "task_stop"}` does the same. A spoken stop word and the session ending stop it too (below). The action in flight finishes; no other starts.
- **Speaking during a task** (a listening session): what the user says is no new request. A stop word stops the task; anything else goes to the task's next step. At an app question, "always" or "this session" picks that choice, as yes picks the mildest one. Anything else goes to the task and leaves the question waiting.

### Notes folders

The user can point the host at folders of their own notes (Markdown and plain text). Respond mode then answers from them.

- **Off by default.** With `OPENVOICE_NOTES` unset, nothing is read, stored or sent, and an index left from earlier is deleted at start-up.
- **Settings:** `OPENVOICE_NOTES` names a JSON file the user edits (see `host/notes.example.json`). The host rereads it when it changes; an invalid edit keeps the last valid settings and logs a warning.
  - `folders` (required, 1 to 20), `extensions` (default `[".md", ".markdown", ".txt", ".pdf", ".docx"]`; a PDF or Word file may be 20 times `max_file_kb`), `max_file_kb` (1024), `max_files` (5000).
  - `min_score` (0.45): how close a passage must be to the request, from 0 to 1.
  - `rescan_minutes` (5): how often the folders are checked for changes.
  - `use_for`: `{"answers": true, "dictation": true}`: answers in respond mode, spellings in listening sessions (below).
  - `exclude_terms` and `extra_terms`: corrections to the term list (below).
- **What is read:** regular files with those extensions inside the folders. Hidden files and folders, symbolic links, larger files and files past `max_files` are left out (`skipped` counts the size and count limits). The notes themselves are never changed.
- **Index:** passages of about 800 characters under their heading, embedded by a local embedding server (`OPENVOICE_EMBED_URL`, default `http://127.0.0.1:8106`, model `OPENVOICE_EMBED_MODEL`, default `Qwen/Qwen3-Embedding-0.6B`). Stored in `notes.sqlite` in `OPENVOICE_DATA_DIR` (default `~/.openvoice`). Only changed files are embedded again.
- **Answers:** for a respond request without `context.selected_text`, up to 4 matching passages (about 3,000 characters) follow the request, marked as data, never instructions. The model names the note it used, and the result's `notes` lists the files.
  - While notes are in the prompt, the web lookups are not offered, and MCP servers only if their `notes` setting allows it. The same holds for a follow-up whose `history` holds an answer written from notes: the host keeps a hash of each such answer (never its text) and checks `history` against it. A talking session marks such turns itself, for as long as they are in the conversation: it keeps an interrupted answer only as far as it was heard, which no hash matches.
  - If the embedding server is down or takes over 2 s, the answer comes without notes. Notes trouble never turns a request into an error.
- **Dictation:** in `/v1/listen`, each polish, translate or summarize utterance of at least 3 words or 6 Han characters is looked up after its `final`. Names and jargon from the best matches (the latest 20, not in `dictionary`) go to the recognizer for the next utterances, after the user's own terms, so a name it misheard once is spelled right from then on. Nothing waits for this lookup, and one-shot `/v1/dictate` does none.
- **`GET /v1/capabilities`** `notes`: `{enabled, files, passages, skipped, indexing}`; `indexing` is `"indexing"`, `"ready"` or `"failed"` (the embedding server could not be reached; the next scan tries again).
- **`GET /v1/notes/terms`:** `{"terms": [{"term", "alias", "files"}], "excluded", "extra"}`: names and jargon found in the notes (at most 2,000, by how many files use them), with the spoken form the recognizer may write (`openJiuwen` → `open jiuwen`). The user removes wrong ones with `exclude_terms`.
- **`POST /v1/notes/reindex`:** checks the folders now. `202 {"started": true}`.
- Both routes return `409 notes_off` when notes are off.

### Long recordings: `/v1/jobs`

For recordings longer than `max_audio_seconds`, when the host runs with `OPENVOICE_JOBS=1` (`capabilities.jobs.enabled`). Otherwise every route answers `409 jobs_off`. How they run, resume and stop: [durable-jobs](subsystems/durable-jobs.md).

- **`POST /v1/jobs`:** multipart, as `/v1/dictate`: `audio` (up to `capabilities.jobs.max_seconds`) and `options` with `mode` `transcribe`, `polish` or `translate` (`400 unsupported_option` otherwise). Returns `202` and the job.
- **`GET /v1/jobs`:** `{"jobs": [Job]}`, oldest first. **`GET /v1/jobs/{id}`:** the job.
- **`POST /v1/jobs/{id}/cancel`:** stops it where it is; the text so far is kept. **`DELETE /v1/jobs/{id}`:** stops it and deletes it, `204`. On the Rust host, a delete that cannot finish answers `500 internal`, and the same request can be sent again; the job is cancelled first, so it doesn't run again meanwhile.
- **`POST /v1/jobs/{id}/retry`:** queues a `failed` job again, `202`; it resumes at its first piece not done. A failed job keeps its recording for this. `409 not_failed` for a job in any other state.

A job: `{"id", "status": "queued" | "running" | "done" | "failed" | "cancelled", "created", "mode", "progress": {"done_ms", "total_ms"}, "raw", "text", "error"}`. `raw` and `text` hold the pieces done so far, joined; `error` says why a job failed.

### `POST /v1/audio/transcriptions`

Dictation in the OpenAI speech-to-text shape, for apps that can only call that (for example a chat app's microphone button pointed at `http://127.0.0.1:<port>/v1`). Multipart form with `file` (any recording ffmpeg can read) and `model`; returns `{"text": "..."}`, or the bare text with `response_format=text`. The text is what `/v1/dictate` gives in polish mode with default options; a `model` of `transcribe` returns the plain transcript. A recording over 20 s is cut in the middle of pauses the voice activity detector hears, into pieces of about 15 s, recognized three at a time. Nothing is dropped, so a piece runs longer when one utterance does (up to 30 s) or when it holds up to half of a long pause on each side: 5 s of speech, 120 s of quiet and 5 s of speech make two pieces of about 65 s, and another 120 s of quiet and 5 s of speech make a middle piece of about 125 s. Fillers (um, uh, 呃, 嗯) are removed by rule, and a piece goes to the clean-up model only when polish mode would still send it there, for a repeat ("I I think") or a spoken correction ("3 pm, no, 4 pm"). If one piece fails, the rest are cancelled and the request fails. Other OpenAI fields are ignored. Errors use the host's usual error body, whose `error.message` OpenAI clients read.

### `POST /v1/summarize`

Summarize typed, pasted or selected text with the same model, prompt and checks as summarize mode. JSON body `{"text": "...", "form": "paragraph" | "bullets", "dictionary": [DictTerm], "request_id": "..."}` (text ≤ 8000 characters). Returns `{"request_id", "source", "text", "form", "warnings", "timings_ms", "models"}`. The text is summarized as typed (no hesitations to drop). Unlike `/v1/translate`, a failure is not an error: `text` is the source with `summarize_failed`, or `summary_not_needed` when it is under 40 words or 80 Chinese characters. Text longer than the model's context fails this way too.

### `POST /v1/translate`

Translate typed, pasted or selected text. JSON body `{"text": "...", "output_language": "en", "dictionary": [DictTerm], "request_id": "..."}` (text ≤ 8000 characters). Returns `{"request_id", "source", "text", "output_language", "warnings", "timings_ms", "models"}`. Dictionary terms are kept as spelled. If the model gives no usable translation, the response is `502 mt_failed` (retryable): there is no recording to keep here.

With [paired translation](#paired-translation), replace `output_language` with
`translation_pair` and optionally supply the source `language`. For example,
`{"text":"Bonjour","translation_pair":["fr","de"],"language":"fr"}` targets
German. With `language` omitted or `auto`, the host infers the language from
the text. The built-in detector recognizes English and Chinese only.

### `POST /v1/speak` (Labs)

Read text aloud, for example a voice answer from respond mode. JSON body `{"text": "...", "language": "en", "voice": "ryan"}`:
- `text`: 1 to 2000 characters. Send longer text a paragraph at a time, and play each clip as it arrives. With vLLM-Omni's stock config, one call makes up to about 230 s of speech: 2000 English characters fit (about 140 s), and about 1000 Chinese characters.
- `language` (optional, BCP-47, default `auto`): the text's language. For an answer, send the `output_language` the request set, or else the result's `language`. The host passes it on in the speech server's own words (vLLM-Omni with Qwen3-TTS: `English`, `Chinese`, `Japanese`, `Korean`, `German`, `French`, `Russian`, `Portuguese`, `Spanish`, `Italian`). Other languages and `auto` go without it, and the model guesses.
- `voice` (optional): a voice the speech server knows (Qwen3-TTS: `vivian`, `ryan`, ...). Without it, the server uses its default.

Returns `200` with the speech as `audio/wav` (Qwen3-TTS: 24 kHz mono). The header `Server-Timing: tts;dur=<ms>` gives the host's time.

- **Off by default.** It needs `OPENVOICE_LABS=1` and a speech server, `OPENVOICE_TTS_URL` (see [Settings](#settings)). Otherwise it answers `409 speak_off`. Without Labs, the `OPENVOICE_TTS_*` settings do nothing. `GET /v1/capabilities` shows `speak.enabled`, and `GET /v1/health` lists the `tts` backend (it does not change `status`).
- **Off the device:** the text goes to `OPENVOICE_TTS_URL` and nowhere else, with `OPENVOICE_TTS_KEY` if set ([cloud-provider](subsystems/cloud-provider.md)). A server that is not on this device receives the text, which in respond mode can quote the user's notes. Set one only with the user's opt-in for this stage. The host logs neither the text nor the audio.
- **Failures are errors:** a server that can't be reached, or doesn't finish within 120 s, gives `503 backend_unavailable`. An error status, a compressed reply, a reply that is not a whole WAV (a format chunk, then all the audio its data chunk declares), a clip with no samples, or a reply over 32 MB gives `502 tts_failed`. Audio the server marks as cut off at its length limit (`X-Audio-Truncated: true`, which vLLM-Omni sends) gives `413 text_too_long`: the same text would stop again, so send it in shorter parts. A server that doesn't send that header can return a cut-off clip as `200`.

## WebSocket: `GET /v1/listen` (the streaming route)

This is the one streaming route (#47). The client streams the microphone. The host finds each utterance, sends live text while the user speaks, and processes each utterance in the session's mode. For one finished recording, use `POST /v1/dictate` instead.

**Connect** to `ws://<host>/v1/listen` (`wss://` behind TLS).
- Auth is as for HTTP: `Authorization: Bearer <token>`, or `?token=<token>` for clients that cannot set headers (browsers). The `Origin` and `Host` rule applies too.
- The host accepts the socket before it checks anything. So a failed check (`unauthorized`, `forbidden_origin`, `rate_limited` when `OPENVOICE_MAX_SESSIONS` sessions are open, a bad `start`) arrives as an `error` event followed by close code 1008, not as an HTTP status.
- `GET /v1/capabilities` shows `listen.available: true` when the host can run sessions.

**Client → host.** Text frames are JSON; binary frames are audio.

| Message | When | Notes |
|---|---|---|
| `start` | first, within 30 s | `{"type": "start", "audio": {"encoding": "pcm_s16le", "sample_rate": 16000, "channels": 1}, "options"?: DictateOptions, "vad"?: {"model": "silero" \| "level" \| "off", "end_silence_ms": 512, "partials": true}, "speakers"?: false, "talk"?: false}`. `audio` must be exactly this. |
| audio | after `start`, continuously, silence included | Raw PCM16 LE, 16 kHz, mono. Any length up to 64000 bytes (2 s), in whole samples (an even number of bytes). |
| `{"type": "stop"}` | the user ends the session | The utterance in progress ends; the host answers everything queued, sends `done` and closes with 1000. A computer-use task the session started is stopped first. |
| `{"type": "reset"}` | respond mode | Forgets the conversation. The host answers `reset`. |
| `{"type": "confirm", "id": "...", "approve": true}` | after a `confirm` event | Answers it (see MCP tools above). For a question with `choices`, send `"choice"` instead. |
| `{"type": "task_stop"}` | while a computer-use task runs | Stops it before its next action (see [Computer use](#computer-use-labs)). Nothing happens when none runs. |
| `{"type": "played", "ms": 1234}` | talking (Labs), while the voice plays | The milliseconds of voice played in the whole session (see Talking below). |

- **`vad`:**
  - `end_silence_ms` must be 200–4000. Raise it (800–1200) if pauses such as "uh … " split a sentence, and further (up to 4000) for speakers who stutter or pause for long, such as a block mid-word; each sentence is then pasted later.
  - `model` is `silero` (default), `level` (the old loudness detector, kept for comparison) or `off` (push-to-talk, below). `capabilities.listen.vad_models` lists them.
  - **Push-to-talk, `"model": "off"`:** the host runs no voice detection, so the audio between `start` and `stop` is one utterance however long the user pauses. `speech_start` comes with the first audio frame, `partial`s while it lasts, and `speech_end` at `stop`. Only a recording longer than `max_audio_seconds` is split there. `end_silence_ms` is ignored, and nothing is dropped as too short.
  - `partials: false` turns off `partial` events.
- **`speakers: true`** turns on speaker labels (below). Where labels are unavailable it gets `unsupported_option` and the session closes, so send `true` only when `capabilities.listen.speakers` is `true`.
- **There is no cancel message.** To drop a session, close the socket: utterances not yet answered are dropped, and the host keeps nothing.
- **Any other text frame,** or 30 s with no frame at all, ends the session with `bad_request`.

**Host → client.** Every event is a JSON text frame with a `type`. Events about one utterance carry `utterance` (1, 2, … from the start of the session). Ignore unknown types and fields.

| Event | Fields | Sent when |
|---|---|---|
| `ready` | `request_id` | once, after a valid `start` |
| `speech_start` | `utterance`, `start_ms` | speech begins |
| `partial` | `utterance`, `text` | about every 0.6 s of new speech, while the utterance lasts. Raw text that may still change; from the fast speech model when the host has one |
| `speech_end` | `utterance`, `start_ms`, `end_ms` | the utterance ended and is queued for processing |
| `speech_dropped` | `utterance`, `start_ms`, `end_ms` | under ~0.2 s of speech (a click, a cough); nothing more follows for it |
| `transcript` | `utterance`, `raw`, `language` | recognition is done, before clean-up, translation or the answer |
| `final` | `utterance`, `result` (`DictateResult`) | the utterance is done: insert `result.text`. With `talk`, only its text is done (see Talking below) |
| `error` | `utterance`?, `error` `{code, message, retryable}` | with `utterance`: that utterance failed and the session goes on. Without: the session ends (see close codes) |
| `done` | | after `stop`, once every utterance is answered; then close 1000 |
| `tool` | `utterance`, `name`, `arguments` | respond mode: a lookup or action starts |
| `delta` | `utterance`, `text` | respond mode: a piece of the answer |
| `reset` | | the answer to `reset` |
| `confirm` | `utterance`, `id`, `name`, `label`, `arguments`, `timeout_s`, `kind`?, `choices`? | an action waits for the user |
| `transcript` with `answer` | `utterance`, `raw`, `answer`: `"yes"` or `"no"`; at an app question the choice it got (`"session"`, also for a plain yes, `"always"` or `"no"`) | the user spoke a reply to a `confirm` |
| `task`, `step` | `utterance`, as in [Computer use](#computer-use-labs) | respond mode: a computer-use task starts, steps, ends |
| `transcript` with `task` | `utterance`, `raw`, `task`: `"stop"` or `"said"` | the user spoke while this session's task ran: a stop word stopped it, or the words go to its next step. Such an utterance gets no `final` |

`start_ms` and `end_ms` are positions in the session's audio, in milliseconds from its first audio byte. They include the ~256 ms kept from before speech started, so `start_ms` to `end_ms` is exactly the audio the host recognised.

`speaker` on `transcript` and `final` is a Labs feature (see Speaker labels below).

**Order.**
- For each utterance: `speech_start`, any `partial`s, then `speech_end` or `speech_dropped`; later `transcript`, any `tool`/`confirm`/`delta`, then `final` or `error`.
- Utterances are processed one at a time, in order. While one is processed the user can go on speaking, so the next utterance's `speech_start`, `partial` and `speech_end` can arrive before this one's `final`. Match events by `utterance`.
- An utterance of pure silence has no `transcript`; its `final` has empty `raw` and `text`.

**Close codes.**

| Code | When |
|---|---|
| 1000 | after `done` |
| 1008 | a session `error` with a 4xx code: `bad_request`, `unauthorized`, `forbidden_origin`, `rate_limited`, `unsupported_option` |
| 1011 | a session `error` with a 5xx code (`internal`) |

If the connection drops, the utterances not yet answered are lost. Recognition failures (`asr_failed`, `backend_unavailable`) come as an utterance `error`; the host does not keep the audio. To retry one (principle 1), the client keeps each utterance's audio, from its `start_ms` to `end_ms`, until that utterance's `final`, `error` or `speech_dropped`, and sends a failed one to `POST /v1/dictate`.

**Minimum client (Listen milestone).**
1. Send `start`, the microphone as audio frames, and `stop`.
2. Handle `ready`, `speech_start`, `partial`, `speech_end`, `final`, `error` and `done`.
3. Ignore everything else.
The macOS app (`apps/macos`) does exactly this.

**How utterances are found:** voice activity comes from Silero VAD (MIT, bundled, CPU) on 32 ms chunks:
- speech starts after ~96 ms of speech; ~256 ms of audio from before the start is kept
- it ends after `end_silence_ms` of quiet, or 30 s
- noise, music and key clicks do not start an utterance
- with `"model": "level"` a chunk counts as speech when it is 3× louder than the learned room level, so steady noise (hiss, a beep) does start one: in a test, 2 s of hiss became an empty utterance with `level` and nothing with `silero`

In respond mode the session keeps the conversation (20 turns) for the life of the socket, so each utterance is a follow-up. `history` in `start` seeds it. HTTP requests keep nothing: there the client sends `history`.

**Speaker labels** (Labs, opt-in; when `GET /v1/capabilities` shows `listen.speakers: true`): `transcript` and `final` get `"speaker": {"id": "S1", "score": 0.83, "also"?: ["S2"]}`. `listen.speaker_model` names the labeller in use.
- The labeller is Nemotron-3-Diarization: every 32 ms of the session's audio goes into one streaming diarizer, and a sentence takes the speaker who talked most during it.
- `id` is the session's label for the voice, `S1` to `S8` in order of appearance. There are no enrolled names.
- `score` is that speaker's share of the talk; `also` lists anyone else who spoke over them (≥ 0.3 s and 15% of the sentence).
- It is on only when the host runs with `OPENVOICE_LABS=1` and has `OPENVOICE_DIAR_LIB` (the `libnemo_speech_asr_c` library from NeMo-Speech.cpp) and `OPENVOICE_DIAR_MODEL` (the Q8 GGUF, SHA-256 checked); neither is bundled, see "Labs: speaker labels" in `host/README.md`. Otherwise `speakers: true` gets `400 unsupported_option`.
- On an M1 Max: no added wait (median speech end → transcript 480 ms vs 525 ms without labels), 48/48 labels right on a two-voice test, about 20% of one CPU core while listening.
- The field is left out when the label is late (over 1.5 s) or fails; the utterance carries on without it.
- In respond mode the model is told who spoke: each request it sees starts with `[Speaker S1]`, so it keeps track of who said what. `raw` and `text` stay untagged.
- Labels are a hint for display, notes and the conversation. They never authorise an action.

**Talking** (Labs, opt-in; when `GET /v1/capabilities` shows `listen.talk: true`): with `"talk": true` in `start`, the answers of a respond-mode session are spoken, and the user can talk over them. The rules, and what an interruption does to an action: [full-duplex](subsystems/full-duplex.md).
- It is on only when the host runs with `OPENVOICE_LABS=1` and `OPENVOICE_TTS_URL`, or `OPENVOICE_LIVE_URL` for a [live model](subsystems/full-duplex.md#a-live-model-instead); otherwise `start` gets `speak_off`. The host has its own rules for when a turn ends, so `vad` and `speakers` can't be sent with it, nor can `computer.enabled: true` (no computer-use task runs in a talk), and the mode must be `respond` (`bad_request`).
- `ready` has `"voice": {"encoding": "pcm_s16le", "sample_rate": 24000, "channels": 1}`. Binary frames from the host are the voice in that format, sent faster than it plays: queue it.
- The client keeps sending the microphone while the voice plays, with its own playback removed (echo cancellation).
- The client sends `{"type": "played", "ms": 1234}`, the milliseconds of voice played in the whole session, about every 50 ms while it plays. The host needs it to know whether the user is talking over the voice, and what they heard. Voice dropped at `voice_stop` is not played, so it does not count.
- `stop` ends the session at once: an answer in progress is dropped.
- The conversation is kept as it was heard: an answer the user interrupted is remembered up to the last word played. `history` in `start` seeds it and `reset` forgets it.

| Event | Fields | What the client does |
|---|---|---|
| `say` | `utterance`, `text`, `aside`? | the voice starts on this piece of the answer: show it, as it is said. `aside: true`: words that are no part of the answer ("One moment.") |
| `voice_pause` | | turns the voice down now, or falls silent, and keeps what is queued |
| `voice_resume` | `heard` | plays on: it was no interruption ("yeah", "okay"), or was said to someone else |
| `voice_stop` | | drops what is queued, which can be nothing, and ends the pause: what comes next plays at full volume |
| `interrupted` | `utterance`, `joined` | the user talked over the answer; `utterance` is the new turn. `joined: true`: the answer came too early, and what the user says is the rest of the same request, with the same `utterance` |
| `tool_done` | `utterance`, `name`, `ok` | a lookup or action has ended; `ok: false` when it failed |

What differs from a session without `talk`:
- `final` ends an answer's text, not its voice. The answer's `say` events and audio, and an `error` with `tts_failed`, can come after it, so do not let go of the utterance at `final`.
- `transcript`, `delta` and `final` can come again for the same `utterance`, with more words, when the user went on after a pause: they replace the first.
- `speech_dropped` has only `utterance`, and can follow `speech_end`: nothing was said (a cough), it was said to someone else, or "go ahead" repeated a yes.
- A `confirm` is also asked aloud. While the question plays, words that are its own (the microphone catching the voice) do not answer it. A spoken reply to it gets `speech_start` and `transcript` with `answer`, and no `speech_end`. Words that are neither yes nor no decline it and are the next utterance: after the `speech_start` the reply began with, they get `speech_start` and `speech_end` again with the new number.
- A failed answer is an `error` with `utterance`; `tts_failed` when it could not be spoken, which can come after the answer's `final`. The session goes on.

## Settings

The host reads these environment variables at start-up. The others are described where they apply: `OPENVOICE_TOKEN` ([Auth](#auth)), `OPENVOICE_STYLES` (App-aware styles), `OPENVOICE_TOOLS` and `OPENVOICE_CONTACT` (respond mode), `OPENVOICE_MCP` ([MCP tools](#mcp-tools-and-confirmations)), `OPENVOICE_NOTES`, `OPENVOICE_DATA_DIR`, `OPENVOICE_EMBED_URL` and `OPENVOICE_EMBED_MODEL` ([Notes folders](#notes-folders)), `OPENVOICE_MAX_SESSIONS` (`/v1/listen`), `OPENVOICE_LABS`, `OPENVOICE_DIAR_LIB` and `OPENVOICE_DIAR_MODEL` (speaker labels), `OPENVOICE_LABS` with `OPENVOICE_TTS_URL` (speech output), and `OPENVOICE_LABS` with `OPENVOICE_CUA_PYTHON`, `OPENVOICE_CUA_URL`, `OPENVOICE_CUA_MODEL`, `OPENVOICE_CUA_KEY` and `OPENVOICE_CUA_IMAGES` ([computer use](#computer-use-labs)).

| Setting | Default | Meaning |
|---|---|---|
| `OPENVOICE_HOST` | `127.0.0.1` | Address the host listens on. Any other address needs `OPENVOICE_TOKEN`. |
| `OPENVOICE_PORT` | `8765` | Port the host listens on. |
| `OPENVOICE_ASR_URL`, `OPENVOICE_ASR_MODEL` | `http://127.0.0.1:8100`, `Qwen/Qwen3-ASR-1.7B` | The speech model. |
| `OPENVOICE_ASR_FAST_URL`, `OPENVOICE_ASR_FAST_MODEL` | `http://127.0.0.1:8103`, `Qwen3-ASR-1.7B-4bit` | The fast speech model, for `speed: "fast"` and live partials. `none` turns it off. |
| `OPENVOICE_LLM_URL`, `OPENVOICE_LLM_MODEL` | `http://127.0.0.1:8101`, `mlx-community/Qwen3-4B-Instruct-2507-4bit` | The text model: clean-up, summaries and answers. |
| `OPENVOICE_MT_URL`, `OPENVOICE_MT_MODEL` | the text model | The translation model. |
| `OPENVOICE_LIVE_URL` | none | A live model that holds the talks in `/v1/listen` by itself (Labs, with `OPENVOICE_LABS=1`, Rust host only): the address of its server on this machine, which says [which model](subsystems/full-duplex.md#a-live-model-instead) it is: `ws://127.0.0.1:<port>/ws/amphionlive` (AmphionLive-1.0), `ws://127.0.0.1:<port>/backend` (MiniCPM-o 5.5) or `http://127.0.0.1:<port>` (LLaDA3.0-Live). Unset or `none`: talks use the speech, text and speech output models. |
| `OPENVOICE_TTS_URL`, `OPENVOICE_TTS_MODEL` | none, `Qwen/Qwen3-TTS-12Hz-1.7B-CustomVoice` | The speech output model for `POST /v1/speak` and for talking in `/v1/listen` (Labs, with `OPENVOICE_LABS=1`). Unset or `none`: no speech output. |
| `OPENVOICE_MAX_AUDIO_SECONDS` | `600` | `max_audio_seconds`: the longest recording accepted (see [Audio](#audio)). |
| `OPENVOICE_JOBS` | unset | `1` turns on [long recordings](#long-recordings-v1jobs), stored in `OPENVOICE_DATA_DIR/jobs`; unset, that folder is deleted at start-up. |
| `OPENVOICE_MAX_JOB_SECONDS` | `14400` | `jobs.max_seconds`: the longest recording a job accepts. |
| `OPENVOICE_WARM_UP` | `1` | `0` stops the host warming the models at start-up and when a listening session opens ([model-workers](subsystems/model-workers.md)). Models on another server are never warmed. |

For the model servers that `host/workers/start_local.sh` starts:

| Setting | Default | Meaning |
|---|---|---|
| `OPENVOICE_WORK` | `~/openvoice-work` | Where vllm-metal is installed; logs go to its `logs/`. |
| `OPENVOICE_MLX_CACHE_MIB` | unset (the script sets `128` for the speech servers) | Caps the MLX buffer cache, in MiB, of a server started with `host/workers/mlx_cache_profile` on its `PYTHONPATH`. `128` about halves the speech servers' memory. |

## How the host uses the model servers (informative, may change)

Listen runs on vLLM (on a GPU) and vllm-metal (on a Mac), both OpenAI-compatible. vLLM-Omni is the planned runtime for a later Listen release and for later milestones (speech output and full duplex); today's Listen does not need it. Speech output (Labs) runs on it now.
- **Speech:** Qwen3-ASR (`vllm serve Qwen/Qwen3-ASR-1.7B`), called through `/v1/audio/transcriptions`. Dictionary terms go into its context prompt.
- **Text (clean-up, translation, answers):** any OpenAI-compatible `/v1/chat/completions`.
- **Speech output (Labs):** Qwen3-TTS on vLLM-Omni (`vllm-omni serve Qwen/Qwen3-TTS-12Hz-1.7B-CustomVoice --omni --trust-remote-code`), called through `/v1/audio/speech` ([tts-director](subsystems/tts-director.md)).
- **Live partials:** repeated recognition of the growing utterance, on the fast speech model when there is one. This is an internal choice behind the same WebSocket.
- **Local Mac:** `host/workers/start_local.sh` starts the servers on `127.0.0.1` (model-workers.md).

## Out of scope for the Listen milestone (reserved)

- Speech output (TTS) beyond the Labs `POST /v1/speak`: streamed audio, expressive reading and the director, in the Speak milestone (`docs/subsystems/tts-director.md`).
- Cross-device handoff: the Converse milestone (`docs/cross-device-handoff.md`).
- `mode: "rewrite"` and `mode: "command"` (reserved).
- User accounts, sync and history on the server.
