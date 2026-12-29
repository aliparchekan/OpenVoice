# Voice Sessions

Status: Listen milestone, on `main`. Code: `host/sessions/app.py`. API: [reference.md](../reference.md) and [openapi.yaml](../openapi.yaml); this doc covers only what they don't: how the pieces fit and why.

**Owns:** every route a client calls (`/v1/dictate`, `/v1/listen`, `/v1/respond`, `/v1/translate`, `/v1/summarize`, `/v1/confirm`, `/v1/health`, `/v1/capabilities`, `/v1/notes/terms`, `/v1/notes/reindex`), auth, limits, and the order of the stages below. **Depends on:** [provider-router](provider-router.md) for where each stage goes, [model-workers](model-workers.md) for the servers, [asr-pipeline](asr-pipeline.md), [translation](translation.md), [mcp-tools](mcp-tools.md) and [speaker-labels](speaker-labels.md) for the stages themselves.

## One utterance

`process()` in `app.py` is the single path every mode takes, from HTTP and from `/v1/listen` alike:

1. **Decode** (`decode`): 16 kHz mono PCM16 WAV is read directly (about 35 ms saved); anything else goes through ffmpeg, pipe-only, capped at `OPENVOICE_MAX_AUDIO_SECONDS`.
2. **Recognize** on the accurate or fast route (`speed`), with dictionary terms as the recognizer's prompt.
3. **Drop noise** (`noise.py`): a cough or sneeze written as words, sound tags, or an utterance that is only hesitation. `raw` keeps what the recognizer heard; the warning `noise_removed` says something went.
4. **Mode:** `transcribe` as is, `polish` or `summarize` ([asr-pipeline](asr-pipeline.md)), `translate` ([translation](translation.md)), or `respond` (below).
5. **Replacements** ("btw" → "by the way") in `transcribe`, `polish` and `summarize`, after the model so it never sees the expansion.

Every stage after recognition fails soft: the transcript comes back with a warning (`polish_failed`, `translate_failed`, `summarize_failed`, `respond_failed`). Only a recognizer failure is an error, and then the client keeps the audio.

## Listening sessions (`/v1/listen`)

The one streaming route (AGENTS.md); push-to-talk is the same socket with `vad: {"model": "off"}`.

- **Endpointing** (`vad.py`): Silero VAD scores each 32 ms chunk and `Segmenter` turns scores into utterances, so typing and music don't start one. `level` (loudness) is kept for comparison only.
- **Partials:** about every 0.6 s of new speech the growing utterance is recognized again, on the fast route when there is one, one at a time.
- **Backpressure:** at most `QUEUED_UTTERANCES` (4) utterances wait for recognition; beyond that the host stops reading the socket rather than buffer audio. The Rust host reads on while the Agent answers, so that a Stop or an answer to its question gets through: it holds up to a minute of audio for later and drops what comes after that. With voice detection on, an utterance is cut at 30 s (or the audio limit, if lower); with `vad: {"model": "off"}` (push-to-talk) it runs until `stop` or the audio limit.
- **Note terms** (notes on, `use_for.dictation`): after each polish, translate or summarize final of 3 words or 6 Han characters or more, a background task looks it up in the user's notes; the matching passages' terms (the latest 20) go to the recognizer for the next utterances, finals and partials, after the user's own dictionary terms. No utterance waits for the lookup: after a pause the embedding server can take up to a second.
- **Conversation:** in respond mode the session keeps the last 20 turns for the life of the socket, so each utterance can be a follow-up; `reset` clears them in order with the utterances before it.
- **Confirmations by voice:** an utterance while an action waits is first checked for yes or no (`prompts.yes_or_no`); anything else declines the action and is processed as a new request.

## Respond mode

The text model answers the request, or rewrites `context.selected_text`, streaming `delta`s that are only a preview: `final.text` is what to insert. Up to two tool rounds, then an answer without tools. A cut-off answer (`finish_reason: "length"`) is a failure, never inserted. Built-in lookups (`tools.py`: weather, Wikipedia search) are offered only with `OPENVOICE_TOOLS=1`, because the query leaves the device, and never with selected text; MCP tools are covered in [mcp-tools](mcp-tools.md). With notes on, `notes_for` adds matching passages from the user's notes to the request (not with selected text), and the built-in lookups are then not offered ([knowledge-base](knowledge-base.md#notes-folders)).

## Invariants

- **Never lose what was said** (reference.md, principle 1): `raw` is always returned; later stages fall back to it.
- **No persistent history.** An HTTP `/v1/dictate` result can be replayed from the in-memory cache for up to 10 minutes by `request_id`. Multipart uploads can use temporary files. See [storage](storage.md) for retention and cleanup.
- **Logs hold names, sizes, timings and error types, never content.**
- **Loopback by default.** Without `OPENVOICE_TOKEN` the host refuses to listen beyond `127.0.0.1` and refuses other web pages' origins (DNS rebinding), because any page the user opens can reach localhost.
- **Interrupt** is closing the connection: an HTTP stream or the socket. The model request is cancelled with it.
- **Limits:** `OPENVOICE_MAX_SESSIONS` limits concurrent requests or sessions (429 above). The host enforces a request-body byte cap and a 60 s upload timeout (`408 upload_timeout`) as the multipart parser reads the body.

## HarmonyOS native scorer

`host/harmonyos/vad.py` exposes the same 512-sample PCM16 LE scoring and reset
operations as SileroVAD. Use one NativeVAD per stream and close it when done.
The shared Segmenter still consumes the probabilities and decides when to cut.

Configure `host/harmonyos/native` with the OHOS CMake toolchain for arm64-v8a
and set `ORT_ROOT` to an extracted OHOS ONNX Runtime 1.27.0 distribution
with `include/` and `lib/libonnxruntime.so`. Build the `openvoice_vad` target.
Pass the resulting library path to NativeVAD with ONNX Runtime on the loader path.

Set `OPENVOICE_TEST_VAD_LIB` to a scorer built for the test machine to run
the optional pytest comparison with the shared Silero implementation.

## HarmonyOS mode shortcuts

The client [ModeHotkeys](../../apps/harmonyos/entry/src/main/ets/Hotkeys.ets)
provides the three fixed mode combinations, system-conflict reporting and
callback cleanup. It does not start a voice session or register at app launch;
the owning client must supply the action and unregister on exit. See the
[usage and local checks](../../apps/harmonyos/README.md#mode-shortcuts).

## HarmonyOS microphone permission

The configuration window queries microphone access on foreground entry and offers
a manual request through the public AbilityKit permission API. Granting access
only updates permission state; it does not start audio or a Host session.
See the [permission module and local checks](../../apps/harmonyos/README.md#microphone-permission).
