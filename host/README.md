# Host

Local Personal Host: the core of OpenVoice.

- `sessions/` — voice sessions: capture / interrupt / return results
- `jobs/` — durable jobs: queue / resume / cancel
- `router/` — provider router: language / capability / privacy policy
- `devices/` — device registry: pairing / grants / revocation
- `workers/` — local model workers: recognition / text model / synthesis
- `storage/` — host-owned storage: SQLite memory / job state / audio files
- `cloud/` — optional cloud provider, per-stage opt-in

`devices/`, `storage/` and `cloud/` are reserved for subsystems not built yet and hold no code. `jobs/` holds the durable jobs' store ([durable-jobs](../docs/subsystems/durable-jobs.md)).

## Labs: speaker labels (optional download)

Speaker labels are a Labs feature until the Meetings milestone: off unless the host runs with `OPENVOICE_LABS=1`.
Nothing for them is in this repository or `requirements.txt`; download them once (about 114 MB):

- The C library: the macOS arm64 CPU package of
  [NeMo-Speech.cpp v0.3.1](https://github.com/NVIDIA/NeMo-Speech.cpp/releases/tag/v0.3.1) (Apache-2.0).
- The model: `Nemotron-3-Diarization.q8_0.gguf` from
  [nvidia/Nemotron-3-Diarization](https://huggingface.co/nvidia/Nemotron-3-Diarization) (OpenMDW-1.1), pinned to
  one revision. The host checks its SHA-256 when it loads it.

```bash
D=~/openvoice-work/diarizer && mkdir -p $D && cd $D
R=https://github.com/NVIDIA/NeMo-Speech.cpp/releases/download/v0.3.1/nemo-speech-0.3.1-macos-aarch64-cpu.tar.gz
curl -fLO $R && curl -fLO $R.sha256 && shasum -a 256 -c nemo-speech-0.3.1-macos-aarch64-cpu.tar.gz.sha256 \
  && tar xzf nemo-speech-0.3.1-macos-aarch64-cpu.tar.gz
curl -fLO https://huggingface.co/nvidia/Nemotron-3-Diarization/resolve/52a432672732425e4c19765b9fec9b5810e6f4ba/Nemotron-3-Diarization.q8_0.gguf
```

Then, from the repository root, start the host with:

```bash
D=~/openvoice-work/diarizer
OPENVOICE_LABS=1 OPENVOICE_DIAR_LIB=$D/nemo-speech-0.3.1-macos-aarch64-cpu/lib/libnemo_speech_asr_c.2.dylib \
  OPENVOICE_DIAR_MODEL=$D/Nemotron-3-Diarization.q8_0.gguf .venv/bin/python -m host.sessions
```

`GET /v1/capabilities` then shows `listen.speakers: true`, and a listen session that sends `"speakers": true` gets
`speaker` on each `transcript` and `final`: the person who talked most in that sentence, S1 to S8 in order of
appearance, and `also` for anyone who spoke over them. Labels are advisory and never authorise an action.
