# Provider Router

Status: Listen milestone, on `main`. Code: `host/router/__init__.py`.

**Owns:** which server and model serve each stage. **Used by:** [voice-sessions](voice-sessions.md), which calls the routes and probes them for `GET /v1/health`.

Each stage goes to one OpenAI-compatible server. The defaults use loopback, and environment settings can override the server and model.

| Stage | Settings | Default |
|---|---|---|
| `asr` | `OPENVOICE_ASR_URL`, `OPENVOICE_ASR_MODEL` | `http://127.0.0.1:8100`, Qwen/Qwen3-ASR-1.7B |
| `asr_fast` (`speed: "fast"`, live partials) | `OPENVOICE_ASR_FAST_URL`, `OPENVOICE_ASR_FAST_MODEL` | `http://127.0.0.1:8103` (the server `start_local.sh` starts), Qwen3-ASR-1.7B-4bit; `none` turns it off |
| `llm` (clean-up, summaries, respond) | `OPENVOICE_LLM_URL`, `OPENVOICE_LLM_MODEL` | `http://127.0.0.1:8101`, mlx-community/Qwen3-4B-Instruct-2507-4bit |
| `mt` (translation) | `OPENVOICE_MT_URL`, `OPENVOICE_MT_MODEL` | the `llm` route |
| `embed` ([notes](knowledge-base.md#notes-folders), `/v1/embeddings`) | `OPENVOICE_EMBED_URL`, `OPENVOICE_EMBED_MODEL` | `http://127.0.0.1:8106`, Qwen/Qwen3-Embedding-0.6B |

- **Health:** `asr` down makes the host `down`; `llm` down makes it `degraded`, because transcription still works. A separate `mt` route is probed too, and `embed` when notes are on; neither changes the status.
- **Local by default.** Model requests ignore environment proxy settings (`trust_env=False`). A non-loopback `OPENVOICE_*_URL` can send the stage's audio or text off the device. Under Local First, configure an off-device server only with the user's opt-in for that stage.

The dedicated [cloud provider](cloud-provider.md) and its per-stage consent controls are planned. Routing by language, capability or privacy will build on this table.
