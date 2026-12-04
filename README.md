# OpenVoice

Agent-native voice personal agent, powered by vLLM-Omni.

Voice is the native modality, not a wrapper around a chatbot: OpenVoice
listens, understands, and acts — running durable jobs, routing across
providers, and handing off across devices — while your voice preferences
and knowledge stay on your device.

Local First: voice preferences and knowledge stay on the device.
Cloud models are opt-in, per stage, chosen by the user.

## Phase 1

ASR + real-time translation. Emotional TTS and full-duplex
interruption come in later phases.

## Architecture

A local Personal Host owns voice sessions, durable jobs, provider
routing, device registry, local model workers, and storage (SQLite).
See `docs/subsystems/` for one doc per subsystem.

## Docs

- `docs/product-definition.md` — product definition, target users, architecture, roadmap (中文: `docs/product-definition.zh-CN.md`)
- `docs/reference.md` — configuration / CLI / API reference
- `docs/integrating.md` — embed OpenVoice as an input method or SDK
- `docs/subsystems/` — one doc per subsystem
- `docs/code-standards.md` — code standards

## Status

Phase 1 host runs locally on Apple silicon: dictation (accurate / fast speech model), clean-up, translation, and a
Voxt-style respond mode with live streamed answers and follow-ups. See `docs/subsystems/asr-pipeline.md` for latency.

```bash
python3 -m venv .venv && .venv/bin/pip install -r host/requirements.txt
host/workers/start_local.sh        # local models + host; then open http://127.0.0.1:8765/demo
```

API: `docs/reference.md` · clients: `docs/integrating.md` · demo: `docs/demo.md`.
Docs layout follows yetone/magpie.
