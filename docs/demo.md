# Demo run sheet (phase 1)

Everything runs on one Mac: no cloud, no GPU server. About 6 minutes.

## Before (10 min ahead)

1. Run `OPENVOICE_TOOLS=1 host/workers/start_local.sh`.
   - It starts or confirms both speech models, the LLM and the host, then prints health. Every backend should say `ok`.
   - `OPENVOICE_TOOLS=1` allows the weather and Wikipedia lookups for step 5. Leave it out to keep everything on the device.
2. Open **http://127.0.0.1:8765/demo** in Chrome and allow the microphone. Dictate one sentence and press *Translate* once, to warm the models: the first call is slower.
3. Close memory-heavy apps. Phase 1 needs about 11 GB; when memory is tight, the first request after idle can take seconds.

## The story

| # | Show | Say | Backup |
|---|---|---|---|
| 1 | Architecture: client → host (sessions, router) → local model workers | One API for every client; every model is local and swappable by config | – |
| 2 | **Dictation**: *Dictate*, hold to talk: "Um, so tomorrow we review the demo at three, then lunch" | Clean text in about 0.3 s; fillers removed, and clean sentences skip the LLM entirely | *Transcribe only* |
| 3 | **Hands-free**: *Start hands-free*, then just talk; pause between sentences | No button: the host hears each sentence end, shows live text while you speak, and keeps listening | Hold to talk |
| 4 | **Speed switch**: *Speech model → Fast (4-bit)*, same sentence | About 215 ms instead of about 320 ms; slightly more errors on mixed Chinese-English | Stay on *Accurate* |
| 5 | **Mixed language and translation**: "我们明天 meeting 改到三点半", then mode *Translate* into `en` | Mixed speech is the hard case (8% error vs 24% for Whisper on 320 clips); translation adds about 0.2 s | *Text → translation* box |
| 6 | **Respond**: mode *Respond*: "How's the weather in Toronto? Answer in Chinese." Then paste an email into the selected-text box: "Reply to this, I'll be ten minutes late" | It answers and writes, live, word by word; looks up weather on its own when tools are on | "What is the capital of Japan?" |
| 7 | **Follow-up**: say or type "Now shorter" or "And tomorrow?" | Follow-ups start in about 0.1 s: the conversation is cached on the model server | Type it in the box |

## Limits to mention if asked

- Hands-free uses Silero VAD on the host: typing and room noise do not trigger it, and live text appears while you speak. A pause longer than about half a second ends the sentence.
- Speech output (TTS) and full-duplex are later phases.

## After

Run `pkill -f "vllm serve"; pkill -f "python -m host.sessions"`.
