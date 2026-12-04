# Provider Router

状态：首期最小实现（phase 1, minimal）· `host/router/`

Phase 1 routes each stage to one local server, read from the environment so a model can be swapped without code changes:

| Stage | Settings | Default |
|---|---|---|
| `asr` | `OPENVOICE_ASR_URL`, `OPENVOICE_ASR_MODEL` | `http://127.0.0.1:8100`, Qwen/Qwen3-ASR-1.7B |
| `asr_fast` (optional; `speed: "fast"`) | `OPENVOICE_ASR_FAST_URL`, `OPENVOICE_ASR_FAST_MODEL` | none |
| `llm` (clean-up, respond) | `OPENVOICE_LLM_URL`, `OPENVOICE_LLM_MODEL` | `http://127.0.0.1:8101`, Qwen/Qwen3-4B-Instruct-2507 |
| `mt` (translation) | `OPENVOICE_MT_URL`, `OPENVOICE_MT_MODEL` | the `llm` route |

Every route is local; no cloud provider is wired in phase 1. Language-, capability- and privacy-based routing (and per-stage cloud opt-in, cloud-provider.md) build on this table.
