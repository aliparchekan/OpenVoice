# ASR Pipeline

Status: Listen milestone, on `main`. Code: `host/sessions/app.py` (`process`, `clean`), `host/sessions/prompts/`, `host/sessions/noise.py`. API: `mode: "transcribe"`, `"polish"` and `"summarize"` in [reference.md](../reference.md).

**Owns:** recognize → clean up → hand back text to insert. **Depends on:** the `asr`, `asr_fast` and `llm` routes ([provider-router](provider-router.md)). The order of stages around it is in [voice-sessions](voice-sessions.md).

A cascaded ASR → LLM pipeline, with the clean-up stage kept off the critical path whenever possible. Measured on an M1 Max (32 GB), warm, through the host:

| Mode | Median | p90 |
|---|---:|---:|
| Dictation, accurate (Qwen3-ASR-1.7B) | ~320 ms | ~660 ms |
| Dictation, fast (4-bit decoder) | ~215 ms | ~510 ms |

1. **Recognize:** Qwen3-ASR-1.7B, accurate or fast route; dictionary terms go in as its context prompt. Accuracy on 320 real clips (ASCEND):
   - accurate: English WER 17.7%, Mandarin CER 6.6%, mixed MER 7.98%
   - fast: mixed MER 8.86%
   - Whisper large-v3, for comparison: mixed MER 24.3%
   In a listening session with notes on, terms from notes that matched earlier utterances follow the user's terms ([knowledge-base](knowledge-base.md#notes-folders)).
2. **Noise:** `noise.without_noise` drops coughs and sneezes the recognizer wrote as words, sound tags, and utterances that are only hesitation.
3. **Style** (`prompts.style_for`): a polish request without `style` gets one from `context.field_kind` or `context.app_id`, or from the user's `OPENVOICE_STYLES` file ([reference](../reference.md), "App-aware styles"). Literal (terminals, code, search) skips steps 4 and 5: `prompts.literal` only drops hesitations, the trailing full stop and an added first capital.
4. **Clean-up gate** (`prompts.needs_polish`): Qwen3-ASR already punctuates, so the LLM runs only when there is something to fix: a filler or stutter (`prompts.DISFLUENCY`), a spoken self-correction (`prompts.CORRECTION`), a dictionary alias, or a `style` the app sent or an `instructions` setting (a style chosen from the context doesn't count). That is about 30% of utterances; the rest skip about 190 ms and carry the warning `polish_not_needed`. Most edits the gate skips were unwanted anyway (dropping 但是, translating "opportunity" to 机会).
5. **Clean-up:** Qwen3-4B-Instruct (4-bit) with `prompts/cleanup.txt`, adapted from a third-party Apache-2.0 prompt (`prompts/LICENSE-cleanup-prompt`, attribution in the root `NOTICE`). An edit the model cut off (`finish_reason: "length"`) is discarded in `clean()`, and a guard (`prompts.accepted`) rejects one that answers a dictated question or drifts too far; either way the result falls back to the transcript with `polish_failed`.
6. **Replacements:** the user's shortcuts are applied after clean-up.
7. **Insert:** the client types or pastes `text`.

**Summarize** (`mode: "summarize"`, `summarize()` and `prompts.summary`) shares stages 1–2, then drops hesitations in English and Chinese, skips the model below 40 words or 80 Chinese characters (`summary_not_needed`), and asks Qwen3-4B for a paragraph or bullets in the language spoken, keeping the English words in Chinese speech, and keeping questions as questions. A summary a 4B model wrote can drift, so it is kept only if the model finished and `prompts.summarized` finds it shorter than the source, in the same language, and has no number the source lacks; otherwise the transcript comes back with `summarize_failed`. Replacements apply to the summary. `POST /v1/summarize` runs the same model and checks on typed or selected text.

## Choosing a speech model

Qwen3-ASR-1.7B is the default. Cohere Transcribe 2 (2B) and Transcribe 2 Nano (450M), both Apache-2.0, can take its place on port 8100: the macOS app's Model tab offers all three, and `host/workers/mlx_asr.py` serves any of them behind the same `/v1/audio/transcriptions` call, so the host needs no change. They are smaller downloads and faster, but make more mistakes in Chinese.

Measured on an M1 Max, all models local: 72 short clips, 14 Chinese and 10 English sentences, each read by three synthetic voices; language `auto`, as the app sends it; time is the median of three runs.

The macOS app runs Qwen3-ASR on that worker too (mlx-audio), unless Model tab → **Run speech models with** is set to vLLM: it is ready in about 5 s instead of 20–35 s, since vLLM imports itself and torch twice (#212). Its fast model is the same files with the text decoder quantized to 4 bits on load (`--bits 4`), so nothing is installed. On one clip on an M1 Max: vLLM 507 ms, mlx-audio 452 ms, fast 280 ms; the same text as vLLM on two dictations, English and Chinese, and the dictionary prompt works the same (the fast model got 2 of 3 rare names). In the table below, the Qwen3-ASR rows were measured on vLLM; the Cohere rows always run on mlx-audio.

| Model | Download | Chinese: characters wrong | Chinese: sentences fully right | English: words wrong | Time per clip (median) | p90 |
|---|---:|---:|---:|---:|---:|---:|
| Qwen3-ASR 1.7B (default) | 4.7 GB | **2.2%** | 37/42 | 0% | 283 ms | 314 ms |
| Qwen3-ASR 1.7B, 4-bit decoder (the fast model) | built from the above | 2.5% | 37/42 | 0% | 201 ms | 222 ms |
| Cohere Transcribe 2 (2B, 8-bit) | 2.6 GB | 7.8% | 34/42 | 0% | 140 ms | 171 ms |
| Cohere Transcribe 2 Nano (450M, 8-bit) | 0.57 GB | 10.7% | 28/42 | 0% | **53 ms** | 75 ms |

- On clear speech all four got every sentence right; the errors are on the two less clear voices. There Cohere makes errors that change the meaning (请把会议改到 → 情报会议), while Qwen mostly misses one character (下班 → 下单).
- Telling Cohere the language is Chinese barely helps (2B: 6.7%, Nano: 10.9%).
- Cohere often writes 呃 as 二 (Nano always does), writes a lone 嗯 as "and", and uses ASCII `,` and `?` in Chinese.
- Cohere has no context input, so dictionary terms reach only the clean-up model, not the recognizer.
- With a Cohere model, the fast speech model is off: Cohere is already faster than it, and live partials come from the same model.
- Synthetic voices are not real speakers; real Chinese speech may change these numbers.

Quality checks for the gate, prompt and guard: [host/eval](../../host/eval/README.md). Tried without gain on this hardware: n-gram speculative decoding for clean-up (drafts were accepted but not faster to verify). Prompt prefix caching is already on.
