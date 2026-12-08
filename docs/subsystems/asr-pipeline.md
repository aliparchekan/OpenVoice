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
3. **Clean-up gate** (`prompts.needs_polish`): Qwen3-ASR already punctuates, so the LLM runs only when there is something to fix: a filler or stutter (`prompts.DISFLUENCY`), a spoken self-correction (`prompts.CORRECTION`), a dictionary alias, or a `style` or `instructions` setting. That is about 30% of utterances; the rest skip about 190 ms and carry the warning `polish_not_needed`. Most edits the gate skips were unwanted anyway (dropping 但是, translating "opportunity" to 机会).
4. **Clean-up:** Qwen3-4B-Instruct (4-bit) with `prompts/cleanup.txt`, adapted from a third-party Apache-2.0 prompt (`prompts/LICENSE-cleanup-prompt`, attribution in the root `NOTICE`). An edit the model cut off (`finish_reason: "length"`) is discarded in `clean()`, and a guard (`prompts.accepted`) rejects one that answers a dictated question or drifts too far; either way the result falls back to the transcript with `polish_failed`.
5. **Replacements:** the user's shortcuts are applied after clean-up.
6. **Insert:** the client types or pastes `text`.

**Summarize** (`mode: "summarize"`, `summarize()` and `prompts.summary`) shares stages 1–2, then drops hesitations in English and Chinese, skips the model below 40 words or 80 Chinese characters (`summary_not_needed`), and asks Qwen3-4B for a paragraph or bullets in the language spoken. A summary a 4B model wrote can drift, so it is kept only if the model finished and `prompts.summarized` finds it shorter than the source, in the same language, and has no number the source lacks; otherwise the transcript comes back with `summarize_failed`. Replacements apply to the summary. `POST /v1/summarize` runs the same model and checks on typed or selected text.

Quality checks for the gate, prompt and guard: [host/eval](../../host/eval/README.md). Tried without gain on this hardware: n-gram speculative decoding for clean-up (drafts were accepted but not faster to verify). Prompt prefix caching is already on.
