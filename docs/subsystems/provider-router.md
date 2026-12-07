# Provider Router

Status: Listen milestone, arriving in the host PRs split from #3 (see [reference.md](../reference.md)). Code: `host/router/`, minimal.

The host routes each stage to one local server, read from the environment so a model can be swapped without code changes:

| Stage | Settings | Default |
|---|---|---|
| `asr` | `OPENVOICE_ASR_URL`, `OPENVOICE_ASR_MODEL` | `http://127.0.0.1:8100`, Qwen/Qwen3-ASR-1.7B |
| `asr_fast` (`speed: "fast"`) | `OPENVOICE_ASR_FAST_URL`, `OPENVOICE_ASR_FAST_MODEL` | `http://127.0.0.1:8103` (the server `start_local.sh` starts), Qwen3-ASR-1.7B-4bit; `none` turns it off |
| `llm` (clean-up, respond) | `OPENVOICE_LLM_URL`, `OPENVOICE_LLM_MODEL` | `http://127.0.0.1:8101`, mlx-community/Qwen3-4B-Instruct-2507-4bit |
| `mt` (translation) | `OPENVOICE_MT_URL`, `OPENVOICE_MT_MODEL` | the `llm` route |

Every route is local; no cloud provider is wired in yet. Language-, capability- and privacy-based routing (and per-stage cloud opt-in, cloud-provider.md) build on this table.
