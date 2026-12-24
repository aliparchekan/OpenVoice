# Cloud Provider

Status: Listen milestone. Code: `host/router/__init__.py`; the macOS app sets it up in its Model tab (`apps/macos/Sources/OpenVoice/StageEndpoints.swift`).

**Owns:** sending one stage to a server the user chose, their own or a paid cloud model, with that server's API key. **Used by:** [provider-router](provider-router.md), whose routes it extends.

Every stage runs on this device by default. A user who wants a bigger or faster model can point one stage at another OpenAI-compatible server and keep the others local. Then only that stage's input leaves the device.

## Setting a stage

Three settings per stage, read when the host starts:

| Stage | Server | Model | API key |
|---|---|---|---|
| `asr` | `OPENVOICE_ASR_URL` | `OPENVOICE_ASR_MODEL` | `OPENVOICE_ASR_KEY` |
| `asr_fast` | `OPENVOICE_ASR_FAST_URL` | `OPENVOICE_ASR_FAST_MODEL` | `OPENVOICE_ASR_FAST_KEY` |
| `llm` | `OPENVOICE_LLM_URL` | `OPENVOICE_LLM_MODEL` | `OPENVOICE_LLM_KEY` |
| `mt` | `OPENVOICE_MT_URL` | `OPENVOICE_MT_MODEL` | `OPENVOICE_MT_KEY` |
| `embed` | `OPENVOICE_EMBED_URL` | `OPENVOICE_EMBED_MODEL` | `OPENVOICE_EMBED_KEY` |
| `tts` (Labs) | `OPENVOICE_TTS_URL` | `OPENVOICE_TTS_MODEL` | `OPENVOICE_TTS_KEY` |

- **The server** is the base URL, without `/v1`. The host adds the OpenAI-compatible routes `/v1/audio/transcriptions` (speech), `/v1/chat/completions` (text, translation), `/v1/embeddings` (notes) or `/v1/audio/speech` (speech output).
- **The key** goes as `Authorization: Bearer <key>` on requests for its stage, even when stages share a base URL. It is never logged and never returned by any route. Translation uses the text connection, including its key, when both `OPENVOICE_MT_URL` and `OPENVOICE_MT_KEY` are unset. A model-only override keeps that connection. Set `OPENVOICE_MT_KEY` to an empty value to use the default server without authorization. An explicit `OPENVOICE_MT_URL` uses its own optional key.
- **No key without https.** A key for a server off this device needs an `https` URL; otherwise the host refuses to start. A server on this device (`127.0.0.1`, `localhost`, `::1`) may use `http`.
- **Health.** `GET /v1/health` reports each stage's `local` (on this device or not) and `host` (the server's host name; never its path or key), so a client can show where each stage runs.
  A stage counts as answering when its model is in the server's `/v1/models` list. For a stage off this device, the host also checks the stage's own list, where some servers (OpenRouter) keep those models: speech recognition in `/v1/audio/transcriptions/models`, embeddings in `/v1/embeddings/models`, speech output in `/v1/audio/speech/models`.
- **No warm-up off this device.** The host warms only the models on this device ([model-workers](model-workers.md)): a cloud model has nothing to page in, and each warm-up would be a billed request.

## What each stage sends

| Stage | Sent to its server |
|---|---|
| `asr`, `asr_fast` | Each utterance's audio, and the user's dictionary words as `prompt`. |
| `llm` | The recognized text for clean-up and summaries. In respond mode: the request, the conversation history, any selected text, and the passages from the user's notes that match it. |
| `mt` | The text to translate, and dictionary terms. |
| `embed` | Note passages while indexing, and each request it looks up. |
| `tts` | The text to read aloud: in respond mode, the answer, which can quote the user's notes. |

## Consent

The host trusts its settings: whoever starts it decides where each stage goes. Consent belongs to the client that writes them. Under Local First (AGENTS.md), a client:

- sets an off-device server only for a stage the user chose, after showing them what that stage sends (the table above) and to which server;
- asks again when the server changes;
- keeps the key in the system keychain, never in a settings file.

The macOS app does this in its Model tab: each stage's dropdown offers the built-in model, the models Ollama or LM Studio serve on this Mac (found at `127.0.0.1:11434` and `:1234`; on this Mac, so no consent), and "Another server…". A server off this Mac is used only after the user ticks what that stage sends and where. A different server asks again.

The macOS editor accepts a base URL such as `https://openrouter.ai/api` or `https://openrouter.ai/api/v1/` and saves it as `https://openrouter.ai/api`. Editing the scheme, host, port or base path clears the draft key and consent. Cancel discards the draft.

Speech recognition, Text model and Translation open inline editors in the Model tab. All three list models with `GET /v1/models` after you leave the base URL and key fields. Speech recognition also queries `GET /v1/audio/transcriptions/models` and appends new IDs from that catalog in order, comparing the original UTF-8 bytes. An empty or unsupported catalog does not block the other. If one catalog fails with a request error, the editor shows the successful list and a warning. If no models are available, enter an ID manually. Browse models opens the full list, and typing in the Model ID field filters it locally. Select a result or confirm a manually entered ID before saving. Closing the list discards the search. Refresh updates the list without changing the search or selected model. Changing the server or key clears previous results. Discovery uses the draft key when supplied. A listed ID is saved exactly as returned. After Save and any required off-device consent, the host uses `POST /v1/audio/transcriptions` for Speech recognition and `POST /v1/chat/completions` for Text model and Translation. A model list does not verify support for the stage’s inference API. Host Health checks the transcription catalog only for off-device servers, so a loopback model listed only in that catalog may appear unavailable in Backend status.

Translation the user kept on this Mac stays on the local text model when only the text model moves. Without the local text model:

- a text model server also on this Mac takes translation too;
- one off this Mac never does unasked. Removing the local text model offers "Remove, and Translate on <server>", saying what translation sends. If the model was never downloaded, the Model tab says translation is waiting for it.

## Not covered

- Servers that aren't OpenAI-compatible. Put an OpenAI-compatible proxy in front of them.
- Costs and rate limits: the server's own errors reach the user as a failed sentence or answer, as a local server's would.
