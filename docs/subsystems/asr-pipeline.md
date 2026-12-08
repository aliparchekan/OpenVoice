# ASR Pipeline

Status: Listen milestone, on `main`. Code: `host/sessions/app.py` (`process`, `clean`), `host/sessions/prompts/`, `host/sessions/noise.py`. API: `mode: "transcribe"` and `"polish"` in [reference.md](../reference.md).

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
2. **Noise:** `noise.without_noise` drops coughs and sneezes the recognizer wrote as words, sound tags, and utterances that are only hesitation.
3. **Style** (`prompts.style_for`): a polish request without `style` gets one from `context.field_kind` or `context.app_id`, or from the user's `OPENVOICE_STYLES` file ([reference](../reference.md), "App-aware styles"). Literal (terminals, code, search) skips steps 4 and 5: `prompts.literal` only drops hesitations, the trailing full stop and an added first capital.
4. **Clean-up gate** (`prompts.needs_polish`): Qwen3-ASR already punctuates, so the LLM runs only when there is something to fix: a filler or stutter (`prompts.DISFLUENCY`), a spoken self-correction (`prompts.CORRECTION`), a dictionary alias, or a `style` the app sent or an `instructions` setting (a style chosen from the context doesn't count). That is about 30% of utterances; the rest skip about 190 ms and carry the warning `polish_not_needed`. Most edits the gate skips were unwanted anyway (dropping 但是, translating "opportunity" to 机会).
5. **Clean-up:** Qwen3-4B-Instruct (4-bit) with `prompts/cleanup.txt`, adapted from a third-party Apache-2.0 prompt (`prompts/LICENSE-cleanup-prompt`, attribution in the root `NOTICE`). An edit the model cut off (`finish_reason: "length"`) is discarded in `clean()`, and a guard (`prompts.accepted`) rejects one that answers a dictated question or drifts too far; either way the result falls back to the transcript with `polish_failed`.
6. **Replacements:** the user's shortcuts are applied after clean-up.
7. **Insert:** the client types or pastes `text`.

Quality checks for the gate, prompt and guard: [host/eval](../../host/eval/README.md). Tried without gain on this hardware: n-gram speculative decoding for clean-up (drafts were accepted but not faster to verify). Prompt prefix caching is already on.
