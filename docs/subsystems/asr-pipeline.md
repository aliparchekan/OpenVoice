# ASR Pipeline

状态：首期已实现（phase 1 implemented）

Recognize → clean up → insert, a cascaded ASR → LLM pipeline, with the clean-up stage kept off the critical path whenever possible. Measured on an M1 Max (32 GB), warm, through the host:

| Mode | Median | p90 |
|---|---:|---:|
| Dictation, accurate (Qwen3-ASR-1.7B) | ~320 ms | ~660 ms |
| Dictation, fast (4-bit decoder) | ~215 ms | ~510 ms |

1. **Recognize:** Qwen3-ASR-1.7B, accurate or fast route. Accuracy on 320 real clips (ASCEND):
   - accurate: English WER 17.7%, Mandarin CER 6.6%, mixed MER 7.98%
   - fast: mixed MER 8.86%
   - Whisper large-v3, for comparison: mixed MER 24.3%
2. **Clean-up gate** (`prompts.needs_polish`): Qwen3-ASR already punctuates. The LLM runs only when the transcript has:
   - fillers (um, uh, ah, 呃, 嗯, 那个, a clause-initial 就是)
   - a repeated word or phrase ("I I", 专业专业, 我这个，我这个)
   - a dictionary alias, or a style or instructions setting

   That is about 30% of utterances. The rest skip about 190 ms and come back with the warning `polish_not_needed`. Most edits the gate skips were unwanted anyway (dropping 但是, translating "opportunity" to 机会).
3. **Clean-up:** Qwen3-4B-Instruct (4-bit) with `prompts/cleanup.txt` (adapted from a third-party Apache-2.0 prompt, see `prompts/NOTICE`). A guard (`prompts.accepted`) rejects edits that answer a dictated question or drift too far; the result then falls back to the transcript.
4. **Insert:** the client types or pastes `text`.

Tried without gain on this hardware: n-gram speculative decoding for clean-up (drafts were accepted but not faster to verify). Prompt prefix caching is already on.
