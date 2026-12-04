# Host

Local Personal Host: the core of OpenVoice.

## What runs today

```bash
python3 -m venv .venv && .venv/bin/pip install -r host/requirements.txt
host/workers/start_local.sh          # local models + the host on 127.0.0.1:8765 (the host alone: python -m host.sessions)
```

Then open `http://127.0.0.1:8765/demo`. The host (`sessions/`) serves:

- **Dictation** (`POST /v1/dictate`, `WS /v1/dictate/stream`): transcribe, polish (clean-up), translate, respond.
- **Respond mode:** streamed answers, follow-ups, optional tools (`OPENVOICE_TOOLS=1`) and MCP servers (`OPENVOICE_MCP`), with confirmation before any action.
- **Hands-free listening** (`WS /v1/listen`): Silero VAD (bundled) finds each sentence.
- **Speaker labels** (optional, see below) and voice enrolment (`/v1/speakers`).

The API is in `docs/reference.md`; how a client uses it is in `docs/integrating.md`. Tests: `python -m pytest -q host` (fake model servers, no downloads).

## Speaker labels (optional download)

Neither labeller is bundled or installed by `requirements.txt`, so on a fresh clone labels are off
(`GET /v1/capabilities` shows `listen.speakers: false`). Set up one of them:

**Nemotron-3-Diarization (preferred: stable labels for a whole session, shows overlap)**
1. The C library: the macOS arm64 CPU package of [NeMo-Speech.cpp v0.3.1](https://github.com/NVIDIA/NeMo-Speech.cpp/releases/tag/v0.3.1) (Apache-2.0). Set `OPENVOICE_DIAR_LIB` to its `lib/libnemo_speech_asr_c.2.dylib`.
2. The model: `Nemotron-3-Diarization.q8_0.gguf` from [nvidia/Nemotron-3-Diarization](https://huggingface.co/nvidia/Nemotron-3-Diarization) (OpenMDW-1.1), revision `52a432672732425e4c19765b9fec9b5810e6f4ba`. Set `OPENVOICE_DIAR_MODEL` to its path. The host checks its SHA-256.

**CAM++ (fallback: per-sentence voiceprints, enrolled names)**
1. `pip install sherpa-onnx==2.0.3`.
2. `3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx` from the sherpa-onnx [speaker-recongition-models](https://github.com/k2-fsa/sherpa-onnx/releases/tag/speaker-recongition-models) release (Apache-2.0). Set `OPENVOICE_SPEAKER_MODEL` to its path. The host checks its SHA-256.
3. Not run in CI: the tests use a fake embedder, and the real path was checked by hand only (`docs/results/T20.md`).

## Layout

- `sessions/` — voice sessions: dictation, listening, respond mode, speaker labels (the running host)
- `workers/` — local model workers: start script, ASR quantisation, MLX cache limit
- `mcp_servers/` — example MCP servers for respond-mode actions
- `eval/` — clean-up and respond quality checks
- `router/` — provider router: language / capability / privacy policy
- `jobs/`, `devices/`, `storage/`, `cloud/` — planned (durable jobs, device pairing, host storage, optional cloud), not built yet
