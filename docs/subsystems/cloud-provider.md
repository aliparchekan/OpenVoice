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
| `mt` | `OPENVOICE_MT_URL` | `OPENVOICE_MT_MODEL` | `OPENVOICE_MT_KEY` (the `llm` key when `mt` uses the `llm` server) |
| `embed` | `OPENVOICE_EMBED_URL` | `OPENVOICE_EMBED_MODEL` | `OPENVOICE_EMBED_KEY` |

- **The server** is the base URL, without `/v1`. The host adds the OpenAI-compatible routes `/v1/audio/transcriptions` (speech), `/v1/chat/completions` (text, translation) or `/v1/embeddings` (notes).
- **The key** goes as `Authorization: Bearer <key>` to that stage's server and to no other. It is never logged and never returned by any route.
- **No key without https.** A key for a server off this device needs an `https` URL; otherwise the host refuses to start. A server on this device (`127.0.0.1`, `localhost`, `::1`) may use `http`.
- **Health.** `GET /v1/health` reports each stage's `local` (on this device or not) and `host` (the server's host name; never its path or key), so a client can show where each stage runs.

## What each stage sends

| Stage | Sent to its server |
|---|---|
| `asr`, `asr_fast` | Each utterance's audio, and the user's dictionary words as `prompt`. |
| `llm` | The recognized text for clean-up and summaries. In respond mode: the request, the conversation history, any selected text, and the passages from the user's notes that match it. |
| `mt` | The text to translate, and dictionary terms. |
| `embed` | Note passages while indexing, and each request it looks up. |

## Consent

The host trusts its settings: whoever starts it decides where each stage goes. Consent belongs to the client that writes them. Under Local First (AGENTS.md), a client:

- sets an off-device server only for a stage the user chose, after showing them what that stage sends (the table above) and to which server;
- asks again when the server changes;
- keeps the key in the system keychain, never in a settings file.

The macOS app does this in its Model tab: each stage runs on this Mac or on a server the user names, and a server off this Mac is used only after the user ticks what that stage sends and where. A different server asks again.

## Not covered

- Servers that aren't OpenAI-compatible. Put an OpenAI-compatible proxy in front of them.
- Costs and rate limits: the server's own errors reach the user as a failed sentence or answer, as a local server's would.
