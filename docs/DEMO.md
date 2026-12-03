# OpenVoice demo run sheet

Everything runs on this Mac (no cloud, no GPU server). About 8 minutes.

## Before (10 min ahead)

1. `scripts/demo_up.sh` (stage 1: both speech models, clean-up/translation, gateway). Add `WITH_STAGE2=1` for TTS and Haru. It starts or confirms every model and the gateway, then prints health. Every backend should say `ok`.
2. Open **http://127.0.0.1:8765/demo** in Chrome and allow the microphone. Press *Translate* and *Speak* once each to warm the models: the first call is slower.
3. Close memory-heavy apps on the Mac. The local models need about 10 GB, and swap was nearly full during testing.
4. Wired network or a strong signal. Full-duplex is sensitive to the link to the GN100 (see `docs/results/T11.md`).

## The story (what each part shows)

| # | Show | Say | Backup if it fails |
|---|---|---|---|
| 1 | **Architecture slide**: thin apps → one gateway → vLLM-Omni models | One API for every app (Mac, iOS, Android, web); models are swappable by config, all local | – |
| 2 | **Dictation on the Mac**: in Notes, hold **right Option**, say "Um, so tomorrow we review the WorkSwarm demo at three, then lunch", release | Speech to clean text at the cursor in about 0.5 s, all on the Mac (Qwen3-ASR-1.7B + Qwen3-4B) | Demo page, *Dictate* mode |
| 2b | **Hands-free dictation**: demo page, *Start hands-free*, then just talk; pause between sentences | No button to hold: each sentence is detected and sent on its own while it keeps listening | Hold to talk |
| 2c | **Speed switch**: on the demo page set *Speech model* to *Fast (4-bit)* and dictate the same sentence again | About 215 ms instead of about 320 ms; slightly more errors on mixed Chinese-English (8.5% vs 7.3% here) | Leave it on *Accurate* |
| 3 | **Mixed Chinese-English**: "我们明天 meeting 改到三点半" | Mixed speech is the hard case: 8% error vs 24% for Whisper on 320 clips (T13) | Same, on the page |
| 4 | **Translate speech**: page, mode *Translate*, into `en`, hold to talk in Chinese | Raw transcript plus translation; questions stay questions; names kept | *Text → translation* box (pre-filled) |
| 5 | **Translate text** into `ja` or `ko` | 35 target languages; Hy-MT2-7B on the Mac, about 0.4 s; swappable by config | – |
| 5b | **Respond (assistant)**: mode *Respond*, hold to talk: "How's the weather in Toronto? Answer in Chinese." Then put an email in the selected-text box and say "Reply to this, I'll be ten minutes late" | It answers and writes, not just transcribes; calls a weather tool on its own; about 1 s for plain answers, about 2 s with a lookup | "What is the capital of Japan?" (no tools) |
| 5c | **Follow-up, live**: after an answer, say or type "Now in Chinese, and shorter" or "And tomorrow?" | The answer writes itself as you watch; follow-ups start in about 0.1 s because the conversation is cached | Type the follow-up in the box |
| 6 | **Speech output** (stage 2): *Speak* with Voice Vivian or Ryan, Style "cheerful" | TTS from the same gateway, about 1.5 s to audio | Play `tts_excited_sample.wav` |
| 7 | **Full-duplex** (stage 2): open http://127.0.0.1:8998 (English or 中文 voice is pre-selected), *Start conversation*, wait for Haru's greeting, ask a clear question, then **interrupt** while it answers | One local model listens and speaks at once (Haru-4B, 8-bit, on this Mac, 4× faster than real time) | Read results from `docs/results/T16.md` |

## Honest limits to mention if asked

- Clean-up falls back to the raw transcript on about 1 in 6 utterances. The raw text is already punctuated, so nothing is lost, but there is less polish.
- Live partial text while speaking is not on yet; text appears after release.
- Emotion control in TTS is untested on the small model. Expressive TTS and Haru-4B are next (stage 2).
- Full-duplex: Haru answers clear English questions; Chinese and casual speech are weak (T16). Keep questions short and clear.

## After

Stop the local servers: `pkill -f "vllm serve"; pkill -f "python -m gateway"`. The GN100 servers can stay up. On each box: `pkill -f "[v]llm-omni serve"`.
