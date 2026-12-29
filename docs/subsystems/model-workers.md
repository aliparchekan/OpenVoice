# Model Workers

Status: Listen milestone, on `main`. Code: `host/workers/`. The host reaches these servers through the [provider router](provider-router.md).

Local model servers with OpenAI-compatible APIs. On a Mac they are vLLM with the [vllm-metal](https://github.com/vllm-project/vllm-metal) plugin (MLX); on a GPU server, vLLM. `host/workers/start_local.sh` starts them.

| Port | Model | Role | Memory (M1 Max) |
|---|---|---|---:|
| 8100 | Qwen/Qwen3-ASR-1.7B | speech, accurate | 4.7 GB |
| 8103 | the same with a 4-bit decoder (`quantize_asr.py`) | speech, fast | 2.4 GB |
| 8100 | instead of Qwen3-ASR: Cohere Transcribe 2 or Nano (`mlx_asr.py`, MLX through mlx-audio, not vLLM) | speech; the fast model is then off | 2.9 GB / 0.85 GB |
| 8101 | mlx-community/Qwen3-4B-Instruct-2507-4bit | clean-up, translation, respond (tool calling: `--enable-auto-tool-choice --tool-call-parser hermes`) | 3.7 GB |
| 8102 | optional, e.g. mlx-community/Hy-MT2-7B-4bit (`MT_MODEL=...`) | translation | 5.4 GB |
| 8106 | Qwen/Qwen3-Embedding-0.6B (`--runner pooling`), only when `OPENVOICE_NOTES` is set | [notes](knowledge-base.md#notes-folders) embeddings | weights 1.2 GB |

The macOS app runs both speech servers on `mlx_asr.py` (mlx-audio) by default instead: the same model and API on the same ports, ready in seconds; the fast one is `--bits 4` on Qwen3-ASR's own files. Model tab → Run speech models with: vLLM goes back to the table above.

- **Talking with the Agent (Labs):** `mlx_agent.py` runs the fast speech model, the text model (Qwen3-4B 4-bit) and a voice (Qwen3-TTS 0.6B) in one process on port 8107, with the APIs of the servers above and `POST /v1/audio/speech` (a WAV, or 24 kHz PCM as it is made with `"stream": true, "response_format": "pcm"`). It serves three model ids: `Qwen3-ASR-1.7B-4bit`, `mlx-community/Qwen3-4B-Instruct-2507-4bit` and `Qwen/Qwen3-TTS-12Hz-0.6B-CustomVoice`.
  - **Why one process:** three servers side by side were too slow for a conversation. macOS moves each one's memory on and off the GPU as they take turns, and a voice that starts in 0.17 s alone started 0.8 s after the text model (M1 Max). Here one thread does all the model work a small step at a time and always takes the most urgent step: recognition, then a one-word answer something waits for, then voice, then text. So the text model waits while the voice is made, and never the other way round.
  - **Drafts:** when a recording begins with the one before it, as while the user speaks, the recognizer checks the words it wrote then in one pass and writes only what comes after them. The text is the same as without (50 recordings, each with and without its language named), in 98 instead of 161 ms on an M1 Max. A recording over 60 s goes without.
  - **Kept work:** the text model keeps what it has read of the latest conversations, so a follow-up reads only what is new, and a short request does not cost a conversation its beginning. A caller that hangs up frees the worker at the next step, also before its answer has begun. Reading a prompt is one step: about 5 s for one that fills the 4,096 tokens on an M1 Max, much less for a follow-up.
  - **Limits:** a job gets at most 8 values ahead of its caller (2.6 s of voice), so a listener that reads slowly or has paused holds up only its own answer, and nothing is made that nobody takes. At most 32 jobs run and 32 wait; past that a request gets `503`. Urgency orders the 32 that run: with all of them held up by callers that don't read, even speech to recognize waits. A voice may take 2 s plus 0.6 s a word (0.4 s a character in a script without spaces, or a figure). One that uses all of it was not finished: a whole clip then carries `X-Audio-Truncated: true`, which the host answers with `413 text_too_long`; a stream just ends.
  - **Memory:** about 7 GB on an M1 Max with 32 GB. Not measured on a 16 GB Mac. What is kept of earlier conversations is limited to 8,192 tokens in all; an answer being written holds its own conversation (up to 4,096 tokens) outside that limit, so several at once, or held up, take more.
  - **Run by hand;** nothing starts it yet: `python host/workers/mlx_agent.py --asr <Qwen3-ASR-1.7B folder> --asr-bits 4 --llm <Qwen3-4B-Instruct-2507-4bit folder> --tts <Qwen3-TTS-12Hz-0.6B-CustomVoice folder>`, then the host with `OPENVOICE_LABS=1`, `OPENVOICE_ASR_FAST_URL`, `OPENVOICE_LLM_URL` and `OPENVOICE_TTS_URL` set to `http://127.0.0.1:8107` and `OPENVOICE_TTS_MODEL=Qwen/Qwen3-TTS-12Hz-0.6B-CustomVoice`. The accurate speech route stays on port 8100: with nothing there, `/v1/health` says `down` and `speed: "accurate"` fails. Either keep the accurate speech server running, or point that route here too with `OPENVOICE_ASR_URL=http://127.0.0.1:8107` and `OPENVOICE_ASR_MODEL=Qwen3-ASR-1.7B-4bit` (the checks were run that way). It needs mlx, mlx-audio and mlx-lm: checked with mlx 0.32.4, mlx-audio 0.6.9 and mlx-lm 0.32.3 (a development build). The voice uses a function private to mlx-audio (`_generate_with_instruct`), which another version may not have: the worker then stops at start-up and says so.
  - **Python, like `mlx_asr.py`:** it uses mlx-audio and mlx-lm directly, and the host reaches it over the same OpenAI-compatible endpoints as the other servers.
- **Speech output (Labs):** `start_local.sh` starts no speech server yet. On a GPU server, vLLM-Omni serves Qwen3-TTS: `vllm-omni serve Qwen/Qwen3-TTS-12Hz-1.7B-CustomVoice --omni --trust-remote-code --port 8104`, and the host runs with `OPENVOICE_LABS=1 OPENVOICE_TTS_URL=http://127.0.0.1:8104` ([tts-director](tts-director.md)). Its stock deploy config gives each of its two stages 0.3 of the GPU's memory.
- **Setup:** `git clone https://github.com/vllm-project/vllm-metal && cd vllm-metal && ./install.sh` (macOS 15+, Apple silicon). The script expects it under `$OPENVOICE_WORK` (default `~/openvoice-work`); override with `VLLM=<venv>/bin`.
- **ASR memory cap:** `mlx_cache_profile/sitecustomize.py` limits MLX's reusable-buffer cache to 128 MiB in the ASR processes only. Peak memory fell from 12 GB to 5.9 GB, with identical transcripts on 320 clips.
- **Fast ASR:** the community `mlx-community/Qwen3-ASR-1.7B-4bit` build does not load on vllm-metal (its audio-encoder weights are in a different layout). `quantize_asr.py` quantizes only the decoder of the official checkpoint and keeps the layout the server expects; the start script runs it once.
- **Memory matters more than any single optimisation:** with other large models loaded, requests after idle took 6–10 s while macOS paged weights back in. The Listen setup alone peaks near 11 GB.
- **Warm-up:** a server's first real request is slow even after vllm-metal's own start-up warm-up (+1.2 s on a fresh fast speech server), and so is the first after a pause once macOS has swapped the weights out (2.5–5 s). The host sends each model on this device one tiny request (a 1 s clip, or a one-token chat) when it starts, retrying for 10 minutes while a server starts. It also warms the models a listening session will use when it opens, so they page back in while the user starts to speak; a model warmed in the last 30 s is skipped. `OPENVOICE_WARM_UP=0` turns this off. Code: `warm` in `host/sessions/app.py`.

## HarmonyOS CPU workers

`host/harmonyos/service.py` owns two local llama-server children on ports 8100
and 8101. The configuration requires GGUF paths `asr`, `encoder`, `llm` and
an integer `threads` from 1 to 32. Relative paths resolve beside the JSON file.
Readiness checks the expected model IDs over loopback with environment proxies
disabled. A failed `start()` reaps any children it already spawned. After a
successful start, the caller must await `close()` in a `finally` block around
readiness and supervision, including on failure or cancellation.
Call `start()` and `close()` sequentially, never concurrently.
Both workers append stdout and stderr to `workers.log`, including across restarts,
at the existing error-only verbosity (`--log-verbosity 1`).

The initial CPU build uses llama.cpp commit
`17f0240b2d22a905f393292cbe6c27a12ac8336b`
([dependency pinning](https://github.com/ThinkFlowLab/OpenVoice/pull/259));
the logging level above refers to that revision.
Before spawning either worker, startup rejects an occupied loopback worker port.
On POSIX, the probe permits reuse after a closed connection's TIME_WAIT state.
It does not adopt or terminate a server left by an earlier run.
As on macOS, startup keeps only the last 5 MiB of an oversized `workers.log`
before appending new output. This does not cap growth during a running session.
Calling `watch()` without started workers raises `RuntimeError`.

### Bundled Python Host entry point

`host/harmonyos/bootstrap.py` runs under the signed OHOS CPython executable.
It accepts `--native-dir`, `--data-dir` and `--lifetime-fd`. Python packages
come from the payload; `native-extensions.json` maps compiled modules to
the signed native library directory. Before starting Python, the launcher must
set `PYTHONPATH` to `--native-dir` so stdlib extensions are importable under their
original filenames. The JSON map covers renamed third-party extensions; it is
not the stdlib bootstrap mechanism. Closing the parent lifetime pipe stops
the Host. The pipe is not inherited by model workers.

The service reads `<data-dir>/config.json`, waits for both workers and serves
the shared Host on `127.0.0.1:8765` with the native Silero scorer. It disables
the unused fast ASR route and uses the workers' model aliases. Startup errors,
worker exits and shutdown all pass through caller-owned worker cleanup.
Runtime preparation, signed packaging and model provisioning are separate steps.

## HarmonyOS CPU runtime inputs

The [HarmonyOS input manifest](../../apps/harmonyos/scripts/runtime-inputs.json)
pins the archives and Python wheels for the initial CPU inference setup.
See the [local verification command](../../apps/harmonyos/README.md#initial-cpu-runtime-inputs).
Input verification is independent of runtime packaging and does not change macOS workers.
