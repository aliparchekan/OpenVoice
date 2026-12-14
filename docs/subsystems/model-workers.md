# Model Workers

Status: Listen milestone, on `main`. Code: `host/workers/`. The host reaches these servers through the [provider router](provider-router.md).

Local model servers with OpenAI-compatible APIs. On a Mac they are vLLM with the [vllm-metal](https://github.com/vllm-project/vllm-metal) plugin (MLX); on a GPU server, vLLM. `host/workers/start_local.sh` starts them.

| Port | Model | Role | Memory (M1 Max) |
|---|---|---|---:|
| 8100 | Qwen/Qwen3-ASR-1.7B | speech, accurate | 4.7 GB |
| 8103 | the same with a 4-bit decoder (`quantize_asr.py`) | speech, fast | 2.4 GB |

The macOS app runs both speech servers on `mlx_asr.py` (mlx-audio) by default instead: the same model and API on the same ports, ready in seconds; the fast one is `--bits 4` on Qwen3-ASR's own files. Model tab → Run speech models with: vLLM goes back to the table above.
| 8100 | instead of Qwen3-ASR: Cohere Transcribe 2 or Nano (`mlx_asr.py`, MLX through mlx-audio, not vLLM) | speech; the fast model is then off | 2.9 GB / 0.85 GB |
| 8101 | mlx-community/Qwen3-4B-Instruct-2507-4bit | clean-up, translation, respond (tool calling: `--enable-auto-tool-choice --tool-call-parser hermes`) | 3.7 GB |
| 8102 | optional, e.g. mlx-community/Hy-MT2-7B-4bit (`MT_MODEL=...`) | translation | 5.4 GB |
| 8106 | Qwen/Qwen3-Embedding-0.6B (`--runner pooling`), only when `OPENVOICE_NOTES` is set | [notes](knowledge-base.md#notes-folders) embeddings | weights 1.2 GB |

- **Speech output (Labs):** `start_local.sh` starts no speech server yet. On a GPU server, vLLM-Omni serves Qwen3-TTS: `vllm-omni serve Qwen/Qwen3-TTS-12Hz-1.7B-CustomVoice --omni --trust-remote-code --port 8104`, and the host runs with `OPENVOICE_LABS=1 OPENVOICE_TTS_URL=http://127.0.0.1:8104` ([tts-director](tts-director.md)). Its stock deploy config gives each of its two stages 0.3 of the GPU's memory.
- **Setup:** `git clone https://github.com/vllm-project/vllm-metal && cd vllm-metal && ./install.sh` (macOS 15+, Apple silicon). The script expects it under `$OPENVOICE_WORK` (default `~/openvoice-work`); override with `VLLM=<venv>/bin`.
- **ASR memory cap:** `mlx_cache_profile/sitecustomize.py` limits MLX's reusable-buffer cache to 128 MiB in the ASR processes only. Peak memory fell from 12 GB to 5.9 GB, with identical transcripts on 320 clips.
- **Fast ASR:** the community `mlx-community/Qwen3-ASR-1.7B-4bit` build does not load on vllm-metal (its audio-encoder weights are in a different layout). `quantize_asr.py` quantizes only the decoder of the official checkpoint and keeps the layout the server expects; the start script runs it once.
- **Memory matters more than any single optimisation:** with other large models loaded, requests after idle took 6–10 s while macOS paged weights back in. The Listen setup alone peaks near 11 GB.
- **Warm-up:** a server's first real request is slow even after vllm-metal's own start-up warm-up (+1.2 s on a fresh fast speech server), and so is the first after a pause once macOS has swapped the weights out (2.5–5 s). The host sends each model one tiny request (a 1 s clip, or a one-token chat) when it starts, retrying for 10 minutes while a server starts. It also warms the models a listening session will use when it opens, so they page back in while the user starts to speak; a model warmed in the last 30 s is skipped. `OPENVOICE_WARM_UP=0` turns this off. Code: `warm` in `host/sessions/app.py`.
