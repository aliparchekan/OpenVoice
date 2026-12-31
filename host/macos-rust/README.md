# Experimental macOS host for #265

Standalone Rust experiment for two discovery requests, bounded
[listening sessions](../../docs/reference.md#websocket-get-v1listen-the-streaming-route),
one-shot [`POST /v1/dictate`](../../docs/reference.md#post-v1dictate) and
[durable jobs](../../docs/subsystems/durable-jobs.md).
Use only synthetic PCM and disposable local stubs. There is no app, packaging
or Python host integration. The shared contract runner is unchanged. CI's
`rust-host-contract` job runs the checks below and the runner on Ubuntu.

## Run and verify

From this directory with the locked dependencies cached, run

```sh
cargo fmt --check
cargo test --offline --locked
cargo clippy --offline --locked --all-targets -- -D warnings
```

For the WebSocket black-box tests alone, run
`cargo test --offline --locked --test listen`. They launch disposable binaries
with a cleared environment and bind both host and stub to `127.0.0.1:0`.
They check actual upgrades, events and close frames, inspect synthetic
WAV uploads and simulate failed workers. Two concurrent deadline checks
take about 30 seconds. No microphone, files of recorded audio or live
inference services are needed.

For discovery only, run `OPENVOICE_PORT=0 cargo run --offline --locked`
with worker endpoints and keys unset. The process prints the bound
address on stderr. Stop it with Ctrl-C. The default port is 8765. Only
the literal `OPENVOICE_HOST=127.0.0.1` is accepted, even with a token.

## Discovery and worker configuration

- `GET /v1/health` is Python's. Each configured stage (`asr`, `llm`,
  `asr_fast`, and `mt` when it is another model than the text one) is up
  when its model is in its server's `GET /v1/models` list, asked
  concurrently with a 3-second timeout. A failed, non-2xx or malformed list
  names no model; a speech stage off this Mac is also looked up in
  `/v1/audio/transcriptions/models`, where OpenRouter lists them. Each
  backend reports `ok`, `model`, `local` and `host` (never a path or key). The host is `down` without speech, `degraded` without
  the text model and `ok` otherwise; without model servers it is `down`
  with no backends. `version` is `OPENVOICE_APP_VERSION`, else the crate's.
- `GET /v1/capabilities` uses the [0.9 schema](../../docs/openapi.yaml).
  By default it reports no modes, listening unavailable and zero audio
  seconds. Access checks and an empty WebSocket lifecycle still work.
- Setting `OPENVOICE_EXPERIMENTAL_ASR_PORT` to a nonzero TCP port enables
  only `transcribe`, the audio formats (`wav`, `pcm_s16le`, and `m4a`, `webm`
  and `mp3` through ffmpeg), VAD `silero`, `level` and `off`, and a three-second limit.
  Availability describes configuration. Worker outages surface at recognition.
  Use a trusted disposable stub. The host cannot verify the identity of a
  process listening on a local port.

### The app's model servers (`--app`, #318)

`--app` reads each stage as the Python host does
([`host/router`](../../host/router/__init__.py)), so the macOS app can start
this host against the model servers it already runs:

| Stage | URL setting, default | Model setting, default |
| --- | --- | --- |
| Speech | `OPENVOICE_ASR_URL`, `http://127.0.0.1:8100` | `OPENVOICE_ASR_MODEL`, `Qwen/Qwen3-ASR-1.7B` |
| Fast speech | `OPENVOICE_ASR_FAST_URL`, `http://127.0.0.1:8103`; `none` turns it off | `OPENVOICE_ASR_FAST_MODEL`, `Qwen3-ASR-1.7B-4bit` |
| Text (polish, summary) | `OPENVOICE_LLM_URL`, `http://127.0.0.1:8101` | `OPENVOICE_LLM_MODEL`, `mlx-community/Qwen3-4B-Instruct-2507-4bit` |
| Translation | `OPENVOICE_MT_URL`, the text URL | `OPENVOICE_MT_MODEL`, the text model |

Each request names the configured model. As in Python
([cloud-provider](../../docs/subsystems/cloud-provider.md)), a stage may use
any OpenAI-compatible server, on this Mac or off it: the URL is its base,
without `/v1` and with any trailing slash dropped, and one server may serve
several stages. `OPENVOICE_<STAGE>_KEY` goes as a bearer token only on that
stage's requests, including model lists, context lookups, health and warm-up.
Translation inherits the text key when both `OPENVOICE_MT_URL` and
`OPENVOICE_MT_KEY` are unset. A model-only override keeps that connection.
A key-only override uses the text URL. An explicit empty MT key disables
authorization. An explicit MT URL uses its own optional key even when it equals
the text URL. Startup rejects keys over plain HTTP off this Mac. Unlike Python,
a URL with credentials, a query or a fragment, and a
key with spaces, are refused. Errors never echo a setting's value. Requests
use TLS (rustls, with the system's certificate trust), no proxy and no
redirects. `--app` excludes the `--contract-*` flags and the experimental
ports.

As in Python, the models are warmed: at start-up each stage gets one tiny
real request (a second of quiet audio, or a one-token chat), tried every 5
seconds for up to 10 minutes while its server is not up yet, and left alone
once it answers, even with an error. A listen session warms, when it opens,
the speech model at its speed and the text or translation model its mode
uses. A stage warmed within 30 seconds is not warmed again, and only servers
on this Mac are warmed. Translation gets its own health probe and local
warm-up when its URL, model or key differs from the text route.
`OPENVOICE_WARM_UP=0` turns warming off; the
`--contract-*` stubs are never warmed.

A speech server on this Mac is told what each request is for in
`X-OpenVoice-Work`: `partial` for a partial, `warm` for a warm-up, nothing
for a final. `mlx_asr.py` then serves a waiting final before queued
partials and warm-ups. Its `timings_ms.asr_queue` and `asr_infer` are added
to the result's `timings_ms`, each only when it is no longer than the
round trip (`asr`). A server elsewhere gets no header, and its timings are
not read.

As in Python, `speed: "fast"` selects the fast speech model, live partials
use it whenever it is configured, and `/v1/capabilities` lists `speeds`
accordingly. Without one, `speed: "fast"` is `unsupported_option`.

The `dictionary` option is accepted in every mode, with Python's limits (500
terms, 10 aliases each, 100 characters). Its terms go to the speech model as
`prompt`, to translation as Hy-MT2's terminology prompt, and to summaries as
"Spell these as written". In polish mode an alias sends the transcript to the
clean-up model, which writes it as its term, as in Python. Where aliases
become terms here (the literal style, and the clean-up guard), they are
replaced in one pass over the text: the longest alias at a place wins, and a
term written in is not matched again. Python replaces one entry after
another, so a term holding another entry's alias changes again there, and
the text can grow without bound (#357). A listen `start`
message may be up to 1 MiB, the same room as `/v1/dictate` options.

`language`, `context` and `history` are accepted in every mode and checked as
Python checks them. A `language` other than `auto` goes to the speech model
and stands when the server names none; otherwise, as in Python, the language
is read from the transcript (English or Chinese), and `language_uncertain` is
warned when neither shows it. In polish mode `context` picks the style as
Python's built-in table does (`host/sessions/prompts/apps.json`): terminals,
code and search fields get the literal style, with no model call; chat apps
are casual and mail formal, which the clean-up model is told. The
`OPENVOICE_STYLES` file is not read. `history` is only for respond mode,
which this host does not offer, so it is checked and ignored.

Not yet: speech output, so `/v1/health` reports no `tts` stage. While notes
are on it reports the `embed` stage (see [Notes](#notes-openvoice_notes-318)).

### Opt-in bridge for the shared runner

Use `--contract-asr` to read `OPENVOICE_ASR_URL`. Three independent flags
can enable text stages alongside it.

| Additional flag | Required setting for model-backed sessions | Mode |
| --- | --- | --- |
| `--contract-polish` | `OPENVOICE_LLM_URL` | Polish |
| `--contract-mt` | `OPENVOICE_MT_URL` | Translation |
| `--contract-summarize` | `OPENVOICE_LLM_URL` | Spoken summary |

With all worker settings absent, flags alone leave discovery and empty
sessions available for the runner's access checks. Otherwise each enabled
stage requires its own explicit URL. Each text port must differ from ASR.
The text stages can use separate ports or the same stub, as in the runner.
Without `--contract-mt`, the runner's identical MT and LLM URLs remain
permitted for compatibility, but MT stays disabled. No other MT URL is
accepted without that flag. A missing MT URL never defaults to polish.

Each URL must be exactly `http://127.0.0.1:<port>`. The host extracts a
canonical decimal port (1–65535, no signs or leading zeros) and builds
each endpoint itself. Hostnames, other addresses, credentials, paths
(including a trailing slash), query strings and fragments fail startup.
The client disables proxies and refuses redirects. No worker has a fallback
destination.

Startup rejects text flags without `--contract-asr`, a direct ASR port
with any bridge flag, `OPENVOICE_EXPERIMENTAL_LLM_PORT`,
`OPENVOICE_EXPERIMENTAL_MT_PORT`, and any `OPENVOICE_ASR_KEY`,
`OPENVOICE_LLM_KEY` or `OPENVOICE_MT_KEY`. Use only disposable local
stubs. Loopback validation cannot verify the identity of a listening process.

From this directory, run the unmodified shared runner with synthetic stubs
and keep its build and temporary data under this crate.

```sh
cargo build --offline --locked
cargo build --offline --locked --manifest-path ../../tests/contract/Cargo.toml \
  --target-dir target/contract-runner
HOME="$(mktemp -d "$PWD/target/home.XXXXXX")" \
TMPDIR="$(mktemp -d "$PWD/target/tmp.XXXXXX")/" \
  ./target/contract-runner/debug/contract \
  --host-cmd './target/debug/openvoice-macos-experiment --contract-asr --contract-polish --contract-mt --contract-summarize'
```

With `--silero-pcm` pointing at the documented `hello.pcm`, the observed
run printed 25 PASS lines and `All implemented contract checks passed.`,
exiting 0, in six consecutive runs. That includes positive Silero speech
(`speech_start` at 256 ms and `speech_end` at 1,408 ms before stop), live
partials, the push-to-talk split, dictate 413, 502 and 503, ASR process
exit, and jobs across a `SIGKILL` restart. The Python host passed the same
run. The suite is partial coverage of contract 0.9 (see its README).

### Audio limit

As in Python, `OPENVOICE_MAX_AUDIO_SECONDS` (default 600, at least 1) is
advertised as `max_audio_seconds` and sets the longest dictation and
push-to-talk utterance. A hands-free utterance ends at 30 seconds, or at
the limit when that is shorter. Unlike Python, values over 14,400 (four
hours, the jobs limit) stop startup. The contract runner sets 3 for its
split check.

### Stub protocol

The ASR stub receives a multipart POST to
`http://127.0.0.1:<port>/v1/audio/transcriptions` with model
`experimental-stub` and a PCM WAV file. A 200 response needs a JSON string
`text`. As in Python, `language` is optional: real servers such as
llama-server send none. When present and not null it must be a string of
1–32 bytes; anything else gives `asr_failed`. Without it, a Qwen3-ASR prefix
`language English<asr_text>` or `language Chinese<asr_text>` gives `en` or
`zh` and is removed, and otherwise the language is `auto`. The response
body limit is 4 MiB. Model requests time out after 60 seconds, as in
Python (`OPENVOICE_EXPERIMENTAL_WORKER_TIMEOUT_MS`, 1–60,000, shortens it
for tests). HTTP 503, disconnects,
incomplete bodies and timeouts give `backend_unavailable`. Other non-200
statuses, malformed responses and oversized bodies give `asr_failed`.

## Access

Without a configured token, require one local Host (`127.0.0.1`, `localhost`
or `[::1]`). An explicit port must match the listener. Origin may be absent.
If present it must be a single HTTP origin matching the actual authority,
including port unless 80. This does not authenticate local processes.

A nonempty `OPENVOICE_TOKEN` must be visible ASCII without commas. Invalid
configuration stops startup. Supply one `Authorization: Bearer <token>`
header or, only for a WebSocket upgrade, one URL-encoded `?token=` value.
Mixed credentials are rejected. A valid token permits other origins.
Comparison scans equal-length inputs without a constant-time guarantee.
The process has no request or content logger. Keep query credentials out
of browser history and external logs.

HTTP failures are 401 `unauthorized` or 403 `forbidden_origin`. A valid
WebSocket handshake upgrades first. Access, validation and capacity failures
then send a session `error` without an utterance and close 1008. Only
`rate_limited` is retryable among these errors.

## Push-to-talk on /v1/listen

Send the following JSON text frame with a configured stub.

```json
{
  "type": "start",
  "audio": {"encoding": "pcm_s16le", "sample_rate": 16000, "channels": 1},
  "vad": {"model": "off", "partials": false},
  "options": {"mode": "transcribe"}
}
```

1. Wait for `ready` with a generated ID or the supplied nonblank
   `options.request_id` (at most 64 characters). Optional `speakers` (see
   Speaker labels) and integer `vad.end_silence_ms` from 200 to 4000 are
   accepted.
   The latter has no effect with VAD off. An omitted mode selects polish
   when configured. Otherwise an omitted mode allows empty start/stop
   only, and sending valid PCM fails with `unsupported_option`. Explicit
   polish without a configured chat stub fails before `ready`.
2. Send nonempty binary messages in whole samples, at most 64,000 bytes
   each and the session cap below per session. The first emits
   `speech_start` for utterance 1 at 0 ms. Pauses stay in the same span.
   With partials on (see below), expect `partial` events while it lasts.
   Like Python, a span ends at `max_audio_seconds` of 32 ms chunks (600 s
   by default; 93 chunks, 2,976 ms, with the contract runner's 3) with
   `speech_end`, even mid-message. The
   next byte opens the next utterance at that offset: no gap, overlap or
   loss, and a tail of any length is kept. Each span is recognized
   separately, in order, while capture continues.
3. Send `{"type":"stop"}`. With audio, expect `speech_end` for the open span
   at the total byte count divided by 32, rounded down to milliseconds. Successful
   recognition emits `transcript` before `final` even when the raw text
   is empty or summarize mode trims it to an empty string.
   All-zero PCM bypasses the worker and yields an empty final without a
   transcript. Recognition failure yields a retryable utterance `error`.
4. These outcomes finish with `done` and close 1000. An empty stop
   goes directly from `ready` to `done`. Disconnect drops the buffer and
   cancels pending response work. Already submitted bytes cannot be recalled.

Four simultaneous sessions are allowed. Start and subsequent data messages
have a 30-second deadline. As in Python, there is no other limit: a session
takes audio for as long as the client keeps sending it. Memory stays
bounded, since an utterance holds at most `max_audio_seconds` and at most
four wait for recognition. Ping and pong do not extend deadlines. The start
message is limited to 1 MiB, other JSON controls to 4 KiB. Sends
time out after two seconds. A broken transport can prevent error delivery.

## Live partials on /v1/listen

`vad.partials` is on unless `false`, as in Python, for every VAD model and
mode. A non-boolean value fails with `bad_request` before `ready`.

- After each binary message, if the open span holds at least 19,200 more
  bytes (0.6 s, pre-roll included) than when its last partial started and
  no partial is running, the host sends the whole span so far to the ASR
  stub. Python checks after each 32 ms chunk and sends the audio up to that
  chunk. All-zero audio is skipped without a request.
- Nonblank text, after any replacements, is sent as
  `{"type":"partial","utterance":n,"text":...}` while that span is still
  open. Failures, blank text and replacement overflow send nothing.
- At most one partial runs per session, alongside the one worker operation
  for ended utterances, so a later span's `partial` can precede an earlier
  `final`. It is a future polled in the session's own loop, not a spawned
  task. `speech_end`, `speech_dropped`, stop and disconnect drop it, which
  closes its connection, so no `partial` follows its span's end.
- The contract runner sets `OPENVOICE_ASR_FAST_URL=none`. There is no fast
  speech route: partials use the same ASR stub.

## Silero and level detection on /v1/listen

Use the same start and configured modes with
`"vad":{"model":"silero","partials":false}` or `"model":"level"`. An omitted
model means Silero, as in Python. Unknown tuning keys remain unsupported.
Match events by `utterance`. Result IDs currently reuse the session ID.
No suffix is required.

These are experimental implementation choices guided by Python's
`host/sessions/vad.py` and listen handler. The numeric tuning and rounding
are not a public contract.

- Silero scores each chunk with the model Python bundles,
  `host/sessions/models/silero_vad_16k_op15.onnx` (MIT), embedded at build
  time. `src/listen/silero.rs` reads its float initializers with a minimal
  protobuf reader and runs the graph in plain Rust: a 64-sample right
  reflect pad, the STFT as a strided convolution, four Conv1d+ReLU layers,
  one LSTM cell, then ReLU, a 1x1 convolution and a sigmoid. There is no
  ONNX Runtime and no download. Each session keeps its own LSTM state and
  the last 64 samples, like `SileroVAD`. A unit test compares 16 chunks of
  a synthetic signal with onnxruntime 1.32 within 1e-4. On the padded
  `hello.pcm` all 66 chunks matched within 1e-6. Dot products run in
  16 independent lanes so the compiler can use SIMD, and each convolution
  output is one contiguous dot product. On an M6 a release build scores a
  chunk in about 34 us, against 54 us for onnxruntime 1.32 on one thread
  as the Python host runs it (`silero_speed`, an ignored test; run it
  with `cargo test --release --bins -- --ignored --nocapture
  silero_speed`). In the running host a real-time Silero session costs
  about 11 ms of CPU per audio second, against Python's 23–27 ms. On real
  speech (60 s) the worst difference from onnxruntime is 5e-6
  (`silero_parity`, ignored, with `SILERO_PCM` and `SILERO_REF`).
  Scoring runs on the session's thread, so this crate builds at
  `opt-level = 1` in the dev profile.
- A Silero span opens after three consecutive chunks at probability 0.5
  or more. While open, a chunk at 0.35 or more counts as speech and any
  lower one as quiet. Everything below follows the same rules for both
  detectors, with loud meaning speech.
- Reassemble whole samples across messages into 512-sample (32 ms)
  chunks. For level, compute signed little-endian RMS with integer sum of squares
  and f64 normalization by 32768. Python uses float32 arrays, so scores
  near thresholds may differ. Loud means at least the greater of 0.015
  and three times the session's learned noise. Noise starts at 0.005
  and moves 5% toward each quiet RMS. Steady loud noise can trigger it.
- Three consecutive loud chunks emit `speech_start`. Keep the last eight
  chunks **including** those three. Count only the onset run and subsequent
  loud chunks toward the six needed for recognition. End after consecutive
  quiet chunks (integer `end_silence_ms` from 200 to 4000, default 512,
  divided by 32 and rounded down), at the size cap or on stop. Include
  trailing quiet. Stop scores a partial chunk as zero-padded but retains
  only actual bytes. Times use session byte offsets divided by 32, rounded
  down. Silence alone produces no utterance. Below six loud chunks an
  opened span gets `speech_dropped` and no upload or result.
- The [reference](../../docs/reference.md#websocket-get-v1listen-the-streaming-route)
  describes a 30-second endpoint. Like Python, this experiment caps the
  entire span including pre-roll at 30 seconds, or at `max_audio_seconds`
  when that is shorter: 93 complete chunks (95,232 bytes, 2,976 ms) with
  the contract runner's 3. Even continuous speech must establish a new
  onset after that boundary. A short tail can be lost. A long configured
  pause cannot override the cap.

With `OPENVOICE_MAX_AUDIO_SECONDS=3`, synthetic continuous loud PCM
followed by stop gave these results.
Every row sent exactly 0–2,976 ms to ASR first and finished with
`done` and close 1000, without a session error.

| Input (ms) | Remainder after 2,976 ms |
| --- | --- |
| 2,976 | None |
| 3,000 | 24 ms omitted without a second event |
| 3,040 | 64 ms omitted without a second event |
| 3,104 | 128 ms opened then dropped, no second upload |
| 3,200 | 224 ms uploaded intact as utterance 2, no gap or overlap |

Every model, VAD off included, accepts nonempty even messages up to
64,000 bytes, with no total per session. A larger or malformed message fails
with `bad_request`. The same capture deadlines apply.
Each of the four sessions runs at most one worker operation at a time
for ended spans, plus at most one live partial.
As in Python (`QUEUED_UTTERANCES`), four ended spans can wait behind it.
Then the session stops reading the socket until recognition catches up
(backpressure): the client's sends wait, nothing is dropped and the session
goes on; the 30-second deadline applies only while it reads. A message read
can end more than one span, so a few more may wait briefly. A later start or
end may precede an earlier result. Recognition failure gives a retryable
utterance error and processing continues. Empty ASR still emits transcript
then final. The host drains the spans in order before `done` and close 1000.
While it reads nothing it cannot see the client leave: as in Python, it
goes on with the audio already sent as reading resumes, and stops at its end
or at a failed send. Disconnect otherwise cancels pending work. Further data
or controls such as a second stop during a worker wait fail with
`bad_request` and close 1008.

## Bounded WebSocket summary

Enable `--contract-asr --contract-summarize` with the synthetic ASR and LLM
URLs above. This adds `summarize` to capabilities. It grants no polish or
MT access. If polish is also enabled it shares the same LLM stub. Use the
VAD-off start above with the following options.

```json
{"mode":"summarize","form":"bullets","replacements":[{"say":"BTW","write":"by the way"}]}
```

The default form is `paragraph`. Other than `bullets`, any other explicit
value gives `bad_request`. Mode, form, request ID, replacements, dictionary,
speed, language, context and history are accepted. `instructions`,
`stutter`, `style` and `clean_up`, which Python accepts in this mode, are
rejected before capture. `POST /v1/summarize` uses the same steps 3–5 on
typed text.

As in Python (`host/sessions/prompts`), any text is summarized; the steps
below are checked against the Python functions themselves
(`tests/fixtures/summary_parity.py` writes `summary-parity.json`).

1. The mode works on the transcript after [noise removal](#noise-removal),
   as every mode does. Empty recognition and silence skip summary without
   warnings. An utterance that noise removal empties has only
   `noise_removed`. None of these contact the LLM.
2. In English and Chinese (`en`, `zh`), hesitations go first (Python's
   `unfill`: um, uh, ah, er, hmm, mm, 呃 and 嗯 as whole words, their
   commas and the spaces and marks they leave); the text itself is kept if
   nothing else is left. Other languages keep the text as heard ("er" is a
   German word).
3. Below both 40 runs of `[A-Za-z0-9']+` and 80 Han characters, the text
   is returned with `summary_not_needed`, without discovery or chat.
4. For longer text, 600 output tokens capped at what the model's context
   leaves after the prompt (see [Model context](#model-context)).
5. POST `/v1/chat/completions` on that same stub with Python's request:
   temperature zero, the token cap (if any), the system prompt for the form (with
   the English words of Chinese text that has three or more of them, and
   the dictionary's terms) and the text. Chat has an 8 KiB serialized
   request cap, 4 MiB response cap and the 60-second worker timeout.
   Disconnect cancels outstanding work. The first choice must have string
   content and a missing or literal `stop` finish reason.
6. The answer is tidied as Python's `tidy` (an intro line such as "Here is
   a summary:" or "以下是摘要：", quotes around the rest, spaces before line
   breaks) and kept as Python's `summarized` keeps it: nonempty, shorter
   than the text, Chinese when the text is, and with no number the text
   lacks. Numbers are read as Python reads them: digits with scales
   (`1,500`, `2 million`, `5 万`), English number words (`fifteen hundred`)
   and Chinese numerals (`一千五`). The form is not checked. Like Python's,
   this guard knows only its own scales: "3 trillion" for "three" passes.
   Otherwise the text is returned with `summarize_failed`.
7. Apply replacements once after short, successful or failed summaries.

## Translation

Translation follows the Python host (`translate` in
[`host/sessions/app.py`](../sessions/app.py) and the Hy-MT2 prompts in
[`host/sessions/prompts`](../sessions/prompts/__init__.py)). With MT
enabled, capabilities add `translate` and `output_languages`, Python's 35
targets (`ar` … `zh`, `zh-Hant`, `yue`). Use the same VAD-off start as above
with these options.

```json
{"mode":"translate","output_language":"fr"}
```

For a fixed target, `output_language` must name one of those targets
exactly. For paired translation, send `translation_pair` instead. Sending
both or neither in translate mode returns `unsupported_option` on the
speech routes. Partials are plain recognized text, never translated.

### Paired translation

With MT enabled, `GET /v1/capabilities` lists the supported
`translation_pairs`. Choose a listed pair in either order.
For example, to switch between French and German within a listening session,
use these options with voice detection enabled.

```json
{"mode":"translate","language":"auto","translation_pair":["fr","de"]}
```

The first language in the pair is the fallback. Reversing the order
changes the fallback but keeps both translation directions available.

Each utterance gets one translation. When the host recognizes one member
of the pair, it translates into the other. With the example above, French
goes to German and German goes to French. Uncertain speech or a third
language goes to French. With voice detection off, pauses do not split
the recording. For nonempty speech, `result.language` reports the source
and `result.output_language` reports the chosen target, even on
`translate_failed`. The same options work on `POST /v1/dictate`.

The host matches language names and codes, including regional tags such as
`en-US`, in the recognizer's `language` field or a prefix such as
`language French<asr_text>`. If the recognizer supplies no
language, the existing transcript detector can infer English or Chinese.
For other languages, switching directions depends on the recognizer
supplying a matching code. The target list describes the translation model's
outputs. Speech recognition support depends on the configured recognizer.

For direction selection, `zh`, `zh-Hans`, `zh-Hant` and `yue` form one family.
The host rejects pairs within this family because the recognizer may label
all four as Chinese. With `["zh-Hant","en"]`, speech labeled `zh` goes to
English and English goes to Traditional Chinese. The output keeps the exact
target code.

For English paired with any of these codes, mixed speech uses the transcript before
cleanup and replacements. A recognizer label outside the pair takes
precedence and selects the fallback. Otherwise, when both scripts occur,
the host counts Han characters and runs of ASCII letters. A tie or more Han
characters selects English. With more Latin runs, the host needs enough
common English words to select the paired Chinese target. Otherwise it uses the fallback.
French words also count as Latin runs. For example, “请把这份文件发给我
by email, merci” has nine Han characters and three Latin runs, so the
whole passage goes to English. If the recognizer reports a third language,
the first language in the pair is used instead.

For `POST /v1/translate`, send `text` and `translation_pair`.
In pair mode, the optional `language` field identifies
the source. For example, this request translates French into German.

```json
{"text":"Bonjour","language":"fr","translation_pair":["fr","de"]}
```

With `language` omitted or set to `auto`, the host infers the source from
the text each time. Short English such as “Hello world” can be uncertain.
The response reports the chosen target in `output_language`.

The source is prepared as in Python:

1. With `clean_up` omitted or true and the language `en` or `zh`, Python's
   `unfill` removes hesitations (`um`, `uhhh`, `嗯`, `呃` …) and tidies the
   spacing and punctuation around them. Repeats and phrases such as "you
   know" stay.
2. If that text has a spoken self-correction ("at two, no, three") and a
   clean-up model is configured, it goes through polish's guarded clean-up
   first; a refused edit leaves it as it was, and `models.llm` is reported.
3. Replacements apply. What they wrote (at most 100 characters, such as an
   address) joins the dictionary's terms in Hy-MT2's terminology prompt, so
   the model keeps it as written.

With `clean_up: false`, or in any other language, the transcript goes as
heard. `result.raw` keeps the transcript either way.

### MT requests

One POST to `/v1/chat/completions` with the MT model, temperature zero and
Hy-MT2's single user prompt. `max_tokens` is twice the source's Unicode
scalar count plus 64, capped at what the model's context leaves after the
prompt (see [Model context](#model-context)). The serialized request limit is
8 KiB plus twice the source and terms, the response body limit 4 MiB and the
worker timeout 60 seconds. Disconnect cancels the pending response.

### Model context

Translation, clean-up, summaries and respond's answers ask for some output
tokens and, as Python's `room`, cap them at the context the model's server
reports, which vLLM would otherwise refuse:

- `GET /v1/models` on the model's server, with Python's three-second
  timeout, reading up to 16 MiB whatever the status. The first row whose
  `id` is the model gives its `max_model_len`.
- A lookup that fails (no JSON, no list of rows, a row before the model's
  that is not an object with an `id`) asks for the tokens uncapped and is
  tried again next time. One that timed out is not tried again for a
  minute, so a model list that hangs does not add three seconds to every
  request; Python tries again each time. One that works is kept for that
  server and model, even when the model is missing or names no context.
- For respond, the cap is Python's
  `min(wanted, context or wanted)`: 0, null or empty leaves `wanted`; a
  smaller number, even negative or fractional, is sent as given and the
  model may refuse it; a context given as text, a list or an object fails
  the request, as Python's `min` raises.
- Translation, clean-up and summaries leave room for their prompt, which vLLM counts
  against the same context: the cap is what the context leaves after an
  estimate of the prompt (a token per three ASCII characters, one per
  other character, plus 64 for the chat template). Where that leaves under
  64 tokens, or the context is not a positive number (text, a list, an
  object, a negative number or `true`), no `max_tokens` is sent and the
  server bounds the reply by what the prompt leaves, as Python's clean-up
  does. A context that is unknown (a failed lookup, or 0, null or empty)
  sends `wanted` for translation and summaries, and no cap for clean-up,
  which sent none before: a server that hides its context may refuse a
  cap larger than it. Python's translation and summaries cap at the whole
  context, which can refuse a long source.

As in Python, the reply must be HTTP 200 JSON whose first choice finished
with `stop` (an absent `finish_reason` counts as `stop`). The content must
be nonblank and at most four times the source's Unicode scalar count plus
40. The final carries it trimmed in `text`. Otherwise `text` is the
transcript and the warning is `translate_failed`. Empty stop goes directly
to `done`; silence and empty recognition give empty finals without MT.

## Polish

With ASR and polish configured, capabilities include `polish`. Use `options: {}`
or `options: {"mode":"polish"}`. Clean-up follows the Python host
([`host/sessions/prompts`](../sessions/prompts/__init__.py)) and is
checked against its functions: `src/polish.rs` runs the cases in
`tests/fixtures/polish-parity.json`, which
`tests/fixtures/polish_parity.py` writes from the Python code. Rerun it after
any change there.

- Empty recognition skips chat with `polish_skipped_empty`. The literal
  style (terminals, code, search fields) needs no model.
- Python's gate decides whether the model is needed: fillers, repeats,
  Chinese hesitations, self-correction cues and dictionary aliases, in any
  language. Otherwise the transcript is returned with `polish_not_needed`.
- The request is Python's: the `cleanup.txt` policy and the transcript's
  language as the system message; the settings (style, dictionary, context,
  as the request set them) and the transcript as the user's JSON envelope,
  written as Python's `json.dumps` writes it. `max_tokens` is twice the
  transcript's Unicode scalar count plus 64, capped at what the model's
  context leaves after the prompt (see [Model context](#model-context)), so an answer to the transcript or a
  loop stops early; none when the context is unknown, as Python, which
  sends no cap. The request may be up to 2 MiB; the
  reply up to 4 MiB, within 60 seconds. Disconnect cancels it.
- The edit must finish with `stop` and pass Python's guard: a
  self-correction may only delete words, a question must stay the same
  question, and any other edit must keep 70% of the words (difflib's
  ratio). Two checks Python lacks then refuse edits that keep the words
  but change the meaning: symbols such as `$`, `%`, `<`, `>`, `=` and a
  minus sign must stay, in order and on the same number (`$50` may not
  become `50`; after a spoken correction, a dropped symbol must take its
  number with it), and each `not not` must stay.
- A failed, refused or malformed edit keeps the transcript, with
  `polish_failed`. Replacements apply after clean-up, so the model never
  sees what they write.

`style`, `instructions` and `stutter` are not accepted yet; the app does not
send them. Text-level approximations of Python: NFKC normalization covers
full-width forms only, and non-ASCII digits count as word characters.

## Noise removal

As in Python (`host/sessions/noise.py`), every mode and every route
(`/v1/listen`, `/v1/dictate`, `/v1/jobs`), live partials and a spoken
answer to a waiting action first remove sounds the recognizer wrote as
words: clauses made only of coughs and sneezes
("Cough. Book a room." becomes "Book a room."), sound tags such as
`(coughs)` or `[laughs]`, and utterances that are only noise or only
hesitation ("嗯。", "Um, uh."), which become empty. The word inside a
sentence stays ("I have a cough."). The result reports `noise_removed`
first whenever this changed the text, including a dropped leading mark or
collapsed spaces. A partial or a spoken answer that this empties sends
nothing; a cough alone leaves the action waiting. The transcript event and
the final `raw` keep what the recognizer wrote; language inference, clean-up, translation, summaries,
answers and replacements see the filtered text.

`src/noise.rs` is checked against the Python function itself:
`tests/fixtures/noise_parity.py` writes `noise-parity.json` (about 4,300
transcripts) and `src/casefold.rs` (Python's case folding where it differs
from lowercase). With `--full PATH` it also writes every assigned code point,
alone and beside noise, for the ignored
`noise_removal_matches_python_everywhere` test. Both follow the app's Python
3.12 (Unicode 15.0); characters first assigned after Unicode 15.0 may differ.

## Transcribe replacements

Add `replacements` to the explicit transcribe options, for example

```json
{"mode":"transcribe","replacements":[{"say":"BTW","write":"by the way"}]}
```

For `say btw btwx`, the transcript and final raw value stay unchanged.
Only final text becomes `say by the way btwx`. Matching runs once on the
recognition result after [noise removal](#noise-removal), as Python's
`prompts.replaced`:

- Each `say`, its spaces joined and casefolded (`str.casefold`), is a
  key. The first entry for a key wins; a `say` of only spaces is valid and
  replaces nothing.
- Keys are tried longest first, each at every position in turn. Spaces in
  a key match runs of spaces or hyphens (`[\s-]+`).
- Letters match in any case as Python's `re.I` does, from Python 3.12's
  own tables (`src/sre_case.rs`, generated): "ı" and "İ" match "i", "ſ"
  matches "s".
- A key matches only whole words, where a letter, digit or underscore
  ends a word, unless it has kana, Han or Hangul.
- What a match writes is looked up again by the matched text, its spaces
  and hyphens made one space and casefolded. Where that finds no key, the
  text stays as heard, as in Python: a `say` with a hyphen ("e-mail") or a
  "ß" ("Straße", casefolded to "strasse") never replaces its own text.
- At a capital, a lowercase write with a space starts with a capital
  ("Btw" -> "By the way"); a single token never does.
- What replacements write has no size limit, as in Python.

`tests/fixtures/replacement_parity.py` writes these tables and over 4,000
cases from Python's function, which the unit tests check.

The list accepts up to 500 entries within the existing **4 KiB start
message limit**, so many tables will reach the byte limit first. Each
entry must contain exactly two strings, a `say` of 1–100 Unicode
characters and a `write` of 1–2000. Invalid entries reject the whole start
with `bad_request`.

## POST /v1/translate and POST /v1/summarize

Typed text in, as the Python host's endpoints of the same name: the same
model, prompt and checks as translate and summarize modes, without audio.
The JSON body includes `text` (1 to 8,000 characters) and optionally
`request_id` (at most 64) and `dictionary`. Translate requires
either `output_language` or `translation_pair`. In
[pair mode](#paired-translation), `language` can specify the source.
Summarize accepts `form`
(`paragraph` or `bullets`). Any other key, type or length is `400 bad_request`.

- Translate: a target outside the 35 languages, or a host without a
  translation model, is `400 unsupported_option`. A model failure, a cut-off
  answer or a runaway is `502 mt_failed`, never a partial translation.
- Summarize: short text is returned as it is with `summary_not_needed`, and
  a failed summary returns the text with `summarize_failed`, as in Python.
  The checks are per language, as in summarize mode; the language is read
  from the text.
- Both share the dictate endpoint's four slots: a fifth request at once is
  `429 rate_limited` with `Retry-After: 1`.

## POST /v1/dictate

Send `multipart/form-data` with an `audio` file part and an optional
`options` part holding `DictateOptions` as JSON. Options, modes and
processing are exactly those of a `/v1/listen` utterance (the same code),
so the sections below apply: `transcribe`, plus `polish`, `translate` and
`summarize` when their flags and stubs are configured, with `request_id`,
`replacements`, `form`, `output_language`, `translation_pair` and
`clean_up` as described above. See [paired translation](#paired-translation)
for the direction rules. The response is a `DictateResult`. Without a chat stub, an omitted
mode (polish) fails with `400 unsupported_option`.

- A RIFF WAVE file in PCM16, 16 kHz, mono is read as it is (other chunks
  are skipped). As in Python, anything else (m4a, webm, mp3, another WAV)
  goes through the `ffmpeg` on the host's `PATH`, with Python's command:
  only pipe input is permitted, the first audio stream is taken and the
  output stops a second past the limit. A file ffmpeg cannot read gets `415
  bad_audio`, and so does one that takes it longer than the audio limit (30 s
  when the limit is shorter), or an m4a whose index is at its end, since a
  pipe cannot seek. Unlike Python, which answers `500`, a host without
  ffmpeg answers `415` too. ffmpeg is stopped when its time is up or the
  client leaves. All-zero audio
  gives `200` with empty `raw` and `text`, without a worker call.
- PCM over `max_audio_seconds` (600 s, 19,200,000 bytes, by default) gets `413
  audio_too_long`. So does a body over the audio plus 1 MiB for options and
  framing, refused from `Content-Length` before reading, or as it arrives.
  Unlike Python, that holds for a file ffmpeg would shorten too: a 48 kHz
  stereo WAV is six times the size of its 16 kHz mono PCM, so it is refused
  past a sixth of the limit.
- Malformed multipart, a repeated `audio` or `options` part, missing audio,
  or options that are not a JSON object get `400 bad_request`. Unknown
  parts are ignored. The body must arrive within 60 seconds, else `408
  upload_timeout`. Other request errors are sent only after the whole body
  is read, so clients can read them.
- ASR HTTP 503, disconnects, incomplete bodies and timeouts give `503
  backend_unavailable`. Other ASR failures give `502 asr_failed`. Both are
  retryable.
- As in Python, a result is kept for 10 minutes under the `request_id` the
  client sent, for at most 1,000 ids (the oldest goes first). A retry with
  that id gets the kept result without a second recognition, whatever audio
  and options it carries, and a request that arrives while the first is at
  work waits for it. A failure is not kept. Unlike Python, a request without
  an id is not kept: the id this host makes up for it cannot come again.
- Four requests can run at once, separately from listening sessions. A
  fifth gets `429 rate_limited` with `Retry-After: 1`. Other methods get
  `405`. Access checks are the same as for every route.

## POST /v1/audio/transcriptions

Dictation in the OpenAI speech-to-text shape, as the Python host's
[route](../../docs/reference.md#post-v1audiotranscriptions), for apps that
can only call that. Send `multipart/form-data` with a `file` part and
`model`. The answer is `{"text": "..."}`, or the bare text as `text/plain`
with `response_format=text`.

- The text is what `/v1/dictate` gives in polish mode with default options;
  a `model` of `transcribe` gives the plain transcript. Without a chat stub
  any other `model` gets `400 unsupported_option`, as dictate's omitted mode.
- Audio, limits, slots and errors are dictate's: the plain WAV or anything
  ffmpeg reads, `413` over `max_audio_seconds`, one of the four request
  slots, and `502` or `503` when recognition fails. As in Python, an empty file is silence (`200` with
  empty text), a second `file` or more than eight other fields is `400
  bad_request`, the last of a repeated field counts and other OpenAI fields
  are ignored.
- A recording over 20 s is cut as Python's `vad.pieces` cuts it: in the
  middle of the pauses Silero hears (512 ms of quiet), into pieces of about
  15 s, with nothing dropped. A piece runs longer when one utterance does (up
  to 30 s, where it is cut mid-speech unless quiet follows: then in the
  middle of that quiet) or when it holds up to half of a long pause on each
  side. `src/listen/segment.rs` runs Python's tests of it
  (`host/sessions/test_vad.py`) with the level detector.
- Three pieces are recognized at a time, inside the request's slot. Fillers
  go by rule, and a piece goes to the clean-up model only when polish mode
  would send it: a repeat or a spoken correction. The pieces' text is joined
  as a job's. When a piece fails, no other piece starts, the running ones
  are dropped and the request fails; a client that leaves cancels them too.
  A long plain transcript (`transcribe`) is one request, as in Python.

## Durable jobs on /v1/jobs

`src/jobs.rs` follows [durable-jobs](../../docs/subsystems/durable-jobs.md)
and `host/jobs/__init__.py`, with the same routes, statuses and errors
(`409 jobs_off`, `404 not_found`, `409 not_failed`).

- **Turning it on:** `OPENVOICE_JOBS=1` (only that value) with a configured
  ASR worker and an absolute `OPENVOICE_DATA_DIR`, else startup fails.
  Unlike Python, there is no `~/.openvoice` default, so the experiment never
  writes into a real host's folder by accident, and turning jobs off deletes
  nothing. `OPENVOICE_MAX_JOB_SECONDS` (1–14,400, default 14,400) bounds the
  recording. Capabilities report `jobs: {enabled, modes, max_seconds}`, or
  `{enabled: false}`; `modes` lists `transcribe`, then `polish` and
  `translate` when configured.
- **Submitting:** `POST /v1/jobs` takes the same multipart form and audio as
  dictate, up to the job limit, within 600 seconds. Options are parsed as
  for dictate; a mode other than transcribe, polish or translate gets `400
  unsupported_option`, and empty audio `400 bad_audio`. One upload runs at
  a time (else `429`): the body is held in memory once, as in Python.
  Reading and decoding it takes one of dictate's four request slots, as
  Python's `slot()` (else `429`), so no fifth ffmpeg starts. The answer is
  `202` with the job, after the folder is written.
- **Storage:** `OPENVOICE_DATA_DIR/jobs/<32 hex>/` (0700) holds `audio.pcm`
  and `job.json` (0600), in Python's layout: `id`, `status`, `created`,
  the options as sent, `bounds` in samples, `pieces` (`raw` and `text`) and
  `error`. `job.json` is written to `job.tmp` and renamed after every piece.
  Records that do not parse, or have unordered bounds, are treated as absent.
- **Cutting:** pieces of about 30 s, cut in the middle of the quietest
  100 ms frame between 25 and 35 s after the last cut, ties to the first
  frame. On four random recordings (36 s to one hour, 119 cuts) the cuts
  matched Python's `cuts()` exactly. Text is joined with spaces, except
  next to CJK characters.
- **Running:** one job at a time, oldest first, on a task beside sessions
  and dictate. Each piece goes through `listen::process`, as dictate does.
  ASR `backend_unavailable` is retried every 5 s for 10 minutes; any other
  failure ends the job `failed` with the text so far and keeps its audio
  for `POST /v1/jobs/{id}/retry`. `done` and `cancelled` delete the audio.
- **Restart:** startup queues every `queued` or `running` job, oldest
  first, from its first piece not done. A `SIGKILL` loses only the piece in
  flight. Startup also removes the audio a `done` or `cancelled` job left:
  the status is saved before the audio goes, so a crash between the two
  leaves it (#357).
- **Cancel and delete:** both abort the job's task, which drops its model
  request at once, and wait for it. A job that finished meanwhile stays
  `done`. Delete then saves an active job as `cancelled`, renames its
  folder aside (`.deleted-<id>`) and removes it. A cancel that cannot be
  saved gets `500 internal`, as in Python, and can be repeated: the job
  would otherwise resume after a restart. So does a delete that cannot
  finish (#357), and the job doesn't run again meanwhile, after a restart
  either; Python answers `204` there. A removal that stops part way leaves
  only the folder aside: the job is gone, and the same `DELETE` removes the
  rest, as does the next start. `DELETE` also removes a job folder without
  a readable `job.json`. Startup logs a recording or folder it cannot
  remove, by error kind only.

## Respond mode, tools and confirmations (#318)

`mode: "respond"` on `/v1/listen` and `/v1/dictate`, `POST /v1/respond`
(JSON, or server-sent events with `?stream=1`) and `POST /v1/confirm` follow
the Python host's `respond`, `ask` and `resolve`: the same prompt (date only
when the request is about time or tools may act, the answer's language,
the selection), the streamed tool loop with at most two tool rounds, a tool
call the model writes as text, and `tidy` on the answer. A cut-off answer
(`finish_reason: "length"`, or `"content_filter"` from a server that
filters) is never returned; the result then carries `respond_failed`, with
`tool_calls` either way. Python returns a filtered answer.

- `OPENVOICE_TOOLS=1` offers `get_weather` (wttr.in) and `web_search`
  (Wikipedia), never with selected text. `OPENVOICE_CONTACT` goes in the
  User-Agent.
- `OPENVOICE_MCP` names an `mcpServers` file: stdio servers
  (newline-delimited JSON-RPC) and streamable HTTP servers. Names are
  cleaned and kept apart as in Python. A tool without `readOnlyHint`, or any
  tool of a server with `"confirm": "always"`, sends a `confirm` event and
  waits up to 60 s for `POST /v1/confirm`, a listen session's
  `{"type":"confirm"}` message or a spoken yes or no. A request that cannot
  ask (`/v1/dictate`, `/v1/respond` without `?stream=1`) declines it.
- While an action waits, every utterance is a reply, recognised alongside
  any others still being recognised, as Python's reply tasks: a yes or no
  answers it, nothing recognised (a cough) leaves it waiting, and anything
  else declines it and becomes a new request. Replies being recognised
  count toward the four utterances a session holds before it pauses
  reading; Python doesn't count them.
- A listen session keeps the conversation (the last 20 turns), sends
  `delta`, `tool` and `confirm` events with the utterance's number, and
  answers `{"type":"reset"}` with `{"type":"reset"}` after the utterances
  queued before it.

Unlike Python: a
`"python"` command is run as written (the app writes an absolute path);
and a busy
host refuses `?stream=1` with 429 before the stream starts.

## Talking with the Agent (Labs)

`"talk": true` in the `start` of a respond-mode `/v1/listen` session: the
answers are spoken, and the user can talk over them
([full-duplex](../../docs/subsystems/full-duplex.md), and "Talking" in the
[reference](../../docs/reference.md)). The Python host does not have it; the
turn rules come from a Python prototype that was never part of this
repository.

- On with `OPENVOICE_LABS=1` and `OPENVOICE_TTS_URL` (`_MODEL`, `_KEY`), in
  either start-up form; capabilities then show `listen.talk: true`.
  Otherwise `talk: true` gets `speak_off`. With `vad`, `speakers` or another
  mode it is `bad_request`.
- `OPENVOICE_LIVE_URL` (Labs, on this machine) hands the whole talk to a
  live model that hears, speaks and decides the turns by itself:
  `src/listen/converse/live.rs`, with the models' protocols in
  `live/model.rs`. Which of the rules below then step aside is
  in [full-duplex](../../docs/subsystems/full-duplex.md#a-live-model-instead).
- `src/talk.rs` holds the rules that need no model: what counts as a
  listener's "yeah", when a sentence sounds unfinished, how an answer is
  cut into pieces for the voice, figures in words, an action's question,
  and what the user heard of an answer that was cut off. They come from
  that prototype: `tests/fixtures/talk_prototype.py` holds its functions as
  they were, and `tests/fixtures/talk_parity.py` runs them on 241 cases and
  writes `talk-parity.json`, which the tests check. Rerun it after changing
  the cases (`PYTHONPATH=. python3.12 host/macos-rust/tests/fixtures/talk_parity.py`,
  with numpy).
- `src/listen/converse.rs` is the session: the socket, the turns,
  interruptions, the wait before an action and the history. Each answer,
  its voice and each look at what was said over the voice is a task of its
  own; they share one state that no task holds across a wait, and the tasks
  end with the session. Recognition and the answer run through the same
  `process` as other sessions.
- `src/listen/converse/engine.rs` is the models, behind three calls: what
  was said, the answer to a turn, and the voice for a piece of it. Today it
  is a pipeline of three servers; a model that hears and speaks by itself
  would be a second kind there, with the session unchanged.
- Everything for the client goes through one queue with a limit. At most
  5 s of voice waits for the socket: the voice, which is made faster than
  it plays, then waits, and the host stops reading the speech server. A
  client 1,024 messages behind is dropped. At most 32 pieces of an answer
  wait for the voice; the text model then waits. `stop` drops what still
  waits.
- `respond` is told the answer is spoken (`Ask::spoken`): the prompt asks
  for one or two plain sentences, the conversation is given as messages
  with its tool calls, and before each tool call it sends `hold` and waits
  until the host is sure the user has finished. `hold`, `trace` and
  `tool_done` exist only for spoken answers.
- With `--app` and warm-up on, a talk sends the text model its
  instructions when it opens and keeps the speech and text models warm
  every 5 s while nobody speaks.

`tests/listen/talk.rs` runs the host against stub speech, text, voice and
MCP servers: an answer spoken clause by clause, a "yeah" and an
interruption over the voice, an answer taken back, a tool that must wait for
the end of the request, a spoken yes, no and something else to an action,
the warm-up (and a slow one, which is not asked again while it runs), a
cough, two tools in a row that end while the user is still speaking, a reset
while an answer is written, a voice without a sound, and a client that stops
reading while eleven minutes of voice are offered. Not covered: live partials in a talk, a failing voice
server, and timing.

Not ported from the prototype: the tone of voice, computer use beside the
conversation with spoken progress, and "Ah, yes" as a yes (`yes_or_no` is
Python's, shared with every session).

## Notes (`OPENVOICE_NOTES`, #318)

As Python's `host/sessions/notes.py`: the index, answers from it and terms in
dictation.
`OPENVOICE_NOTES` names the settings file (`host/notes.example.json`), read as
pydantic reads it (strict types, no extra keys, the same limits) and again
whenever it changes; an invalid edit keeps the last valid settings. Unset, notes
are off and `notes.sqlite` in the data folder (`OPENVOICE_DATA_DIR`, default
`~/.openvoice`) is deleted.

Each pass walks the folders as `os.walk` does (no hidden files or folders, no
symbolic links, the size and count limits, Word and PDF files 20 times larger),
splits each note into passages of at most 800 characters at headings,
paragraphs and sentence ends, finds its terms, and embeds new and changed notes
32 passages at a time through the `embed` route (`OPENVOICE_EMBED_URL`,
`_MODEL`, `_KEY`; default `http://127.0.0.1:8106`,
`Qwen/Qwen3-Embedding-0.6B`). A pass runs at start-up, every `rescan_minutes`
and on `POST /v1/notes/reindex` (202). A failing embedding server fails the pass
(`indexing: "failed"`); the next pass retries what is left.

The index file is Python's: the same tables, terms as Python's JSON, vectors as
normalized little-endian float32, the file `0600` in a `0700` folder, started
again when damaged or when the embedding model changes. Either host reads what
the other indexed without embedding it again. `/v1/capabilities` reports
`notes` (files, passages, skipped, indexing), `GET /v1/notes/terms` lists the
terms by how many files use them, and both routes answer 409 `notes_off`
without valid settings. While notes are on, `/v1/health` lists the `embed`
stage and warm-up includes it (a respond session warms it too).
`tests/fixtures/notes_parity.py` writes what Python gives for settings,
passages, terms (Chinese names jieba-rs finds as Python), aliases, decoding,
Word and PDF files and the term list.

Chinese names are terms as the `jieba-rs` crate finds them, for Python's
jieba: the words its dictionary tags as people, places, organisations and
other proper nouns. Names in the dictionary come out as Python's; a name it
lacks (a colleague's, say) can be cut or tagged otherwise, since Python's
jieba cuts and tags such runs in one pass, and jieba-rs's dictionary differs a
little. So the two hosts can list different terms for the same note, and give
different spelling hints in dictation; answers, which use the passages'
vectors, are the same. The dictionary loads at the first Chinese note.

PDF text comes from the `pdf-extract` crate, not pypdf: each page's text, a
blank line between pages, "" for an encrypted PDF and for one the reader
can't read. Its layout can differ from pypdf's: a line with no text between
two lines is a blank line here, which pypdf drops, so such a PDF's passages
can split at other places, and either host indexes a PDF changed since the
other did as it reads it. An unchanged PDF the other host indexed is kept.

In respond mode (`/v1/respond` and listen sessions) the request is embedded
with Python's query instruction (2 s at most, then no notes) and up to four
passages that score at least `min_score`, about 3,000 characters, go in the
prompt, labelled with their folder's name and path, unless text is selected or
`use_for.answers` is off. With notes in the prompt the web lookups are not
offered and MCP servers only with `"notes": true`. An answer written from notes
is remembered by its hash (the `noted` table, the newest 10,000), so a
follow-up that matches no note keeps the same limits and is told to say what it
does not know. Results gain `timings_ms.notes` and `models.embed`, and `notes`,
the files used.

In a listen session in polish, translate or summarize mode, each utterance
of at least three words (or six Han characters) is looked up in the
background after its final, unless `use_for.dictation` is off: the terms of
its best three passages, and the `extra_terms` they mention, less
`exclude_terms` and the user's dictionary, join the session's terms (the
latest 20). The recognizer gets them after the dictionary's terms, case
ignored, for the session's next utterances and partials. A yes/no reply to a
confirmation is recognized with the dictionary's terms, as Python's.
`tests/fixtures/notes_parity.py` also checks which utterances are looked up
and the terms they give.

## Speaker labels (Labs)

As Python's `diarizer.py`, and set up the same way ("Labs: speaker labels"
in [host/README.md](../README.md)): with `OPENVOICE_LABS=1`,
`OPENVOICE_DIAR_LIB` (NeMo-Speech.cpp's `libnemo_speech_asr_c`, loaded at
run time) and `OPENVOICE_DIAR_MODEL` (the Q8 checkpoint, SHA-256 checked
when the first labelled session opens), capabilities show
`listen.speakers: true` and `speaker_model`, and a listen session that
sends `"speakers": true` gets `speaker` on each `transcript` and `final`.
Otherwise `speakers: true` gets `unsupported_option`, and a value that is
not a boolean `bad_request`.

Each labelled session streams all of its audio into its own diarizer stream,
on its own thread. A sentence is labelled by its speech's time span, without
the pause that ended it, and waits for its label at most 1.5 s; a late or
failed label is left out. Labelling jobs across sessions are capped at the
session limit. A spoken yes or no to an action acts as soon as it is
recognised; only its transcript waits for the label. Unlike Python, whose
queue has no bound, at most 30 s of a session's audio waits for its
diarizer: past that the session goes on without labels. A library that
cannot be opened is a host error (`internal`, retryable, close 1011), as in
Python. In respond mode the model sees `[Speaker S1] ...` and its own
earlier replies as `[To S1] ...`; the client gets the deltas and the answer
without the tag. `tests/fixtures/speakers_parity.py` checks the label a
sentence gets from the segments, the tag removal and the prompt against
Python's own functions. With the real library and model, both hosts gave the
same labels for a three-voice recording, overlaps included; only the order
of the `speaker` object's keys differs. CI has neither, so the listen tests
use a test labeller (`OPENVOICE_EXPERIMENTAL_SPEAKERS=fake`).

## Computer use (Labs)

Agent mode does a task in the apps on this Mac, as the task loop of a
Python prototype did (it was never in the Python host):
what it does, its limits and what it never does are in
[computer-use](../../docs/subsystems/computer-use.md). With
`OPENVOICE_LABS=1` and `OPENVOICE_CUA_PYTHON` naming the Python that
has the engine (the macOS app's own, by default), capabilities show `computer: {"enabled": true}` and a
respond request that sends `computer.enabled: true` is offered `do_on_mac`.
The computer-use model is the text model unless `OPENVOICE_CUA_URL`,
`OPENVOICE_CUA_MODEL` and `OPENVOICE_CUA_KEY` name another; off this
device only `OPENVOICE_CUA_URL` names it, else computer use is off;
`OPENVOICE_CUA_IMAGES=1` sends it screenshots too. Without Labs these
settings do nothing, and a valid `computer` option changes nothing.

The engine worker stays in Python (`host/workers/desktop_worker.py`): the
host carries its source and runs it as `python -I -c`, under the engine's
own interpreter. `OPENVOICE_CUA_WORKER` names a script to run in its place,
for the tests and for work on the worker.

Each part is compared with the Python code itself.
`tests/fixtures/desktop_parity.py` checks the functions (the checks before
an action, the stop words, reading a reply, the screen text and its
changed lines, the prompt text byte for byte). `tests/fixtures/desktop_runs.py`
runs the Python loop's own tests on a controlled clock and records every
call of every run; `src/desktop/task.rs` replays those runs and must make
the same calls in the same order, send the model the same text and end the
same way. The runs a fix below
changed are named there and have their own tests. The prototype's files are kept
in `tests/fixtures/desktop_prototype`, only for these two scripts; run them
from the repository root with `PYTHONPATH=.`.
The listen tests drive the host with a stand-in worker in `sh`.

Unlike the prototype:

- **Every task asks.** The prototype's approval "auto", which asks nothing,
  is not ported (D-009); its tests for that mode are recorded with every
  question answered yes.
- An explicit `choice: "yes"` to an app question, which offers "session",
  "always" and "no", is a no; only `approve: true` picks the mildest yes.
- The result of a done task stays from a text model off this Mac unless it
  is the computer-use model itself, the same model on the same server.
- A plan's look at an app takes the checks a read takes (the never list, the
  app question); the prototype read it unasked.
- A form is not sent while one of its fields is missing, is not set as asked, or
  shows other text than was typed, or none that can be read. A
  "done" after new actions that failed is checked against the app again. A link
  that failed to open may be opened again. Old messages with a screenshot are
  dropped too when the context is full.
- The worker's `open_file` opens documents, pictures, sound and video only,
  never a script or program. Its `open_folder` goes through the home-folder check, Library is
  off limits in any letter case, a file is never read whole, and text that
  starts with a dash cannot be taken for an option of `osascript`.
- The host prints nothing while a task runs; a model reply whose `app` is
  not text is "not found" where Python raises; a key press of an invisible
  character is refused.
- In a listen session, "always" or "this session" spoken to an app question picks
  that choice; the prototype took only yes or no. Anything else said there goes
  to the task and the question waits on; the prototype took it as a no.

Not ported: holding a request a pause cut off, and the task instructions on
the keep-warm request.

## Remaining gaps

Chinese names a dictionary lacks and PDF layout as Python finds them (see
Notes), speech output as a file (`/v1/speak`), the `instructions`
and `stutter` options, options Python accepts in every mode (`style`,
`clean_up`), dictate streaming (`?stream=1`) and browser CORS support. Jobs persist only
their own folder. Unsupported requests have no success stubs. Passing these
focused checks and the [shared black-box suite](../../tests/contract/README.md)
establishes neither parity nor architecture acceptance.
