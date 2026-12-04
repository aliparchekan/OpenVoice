# Translation

状态：首期已实现（phase 1 implemented）

- **Spoken:** `mode: "translate"` with `output_language` (35 languages; see `GET /v1/capabilities`). The **raw** transcript is translated, because cleaning it with the LLM first risked answering or changing the language. Only hesitations (um, uh, ah, er, hmm, 呃, 嗯) are dropped first, by a fixed rule with no model and no added time; `"clean_up": false` turns that off. `raw` keeps what was said. About 0.2 s after recognition with Qwen3-4B.
- **Typed or selected text:** `POST /v1/translate`.
- **Model:** the clean-up LLM by default, so there is no extra memory. Any OpenAI-compatible translation model can be routed in with `OPENVOICE_MT_URL` / `OPENVOICE_MT_MODEL`; the prompt is Hy-MT2's documented one, with its terminology form for dictionary terms. On 30 real transcripts (zh, mixed → en; en → zh):

| Model, on the Mac (4-bit) | Median | Extra memory | Notes |
|---|---:|---:|---|
| Qwen3-4B-Instruct (default) | 192 ms | 0 | Literal; one meaning error (蛙泳 → "freestyle") |
| Hy-MT2-1.8B | 181 ms | 2.5 GB | Sometimes adds words |
| Hy-MT2-7B | 376 ms | 5.4 GB | Best zh → en; may finish unfinished fragments |

- **Failure:** `text = raw` plus the warning `translate_failed` (speech), or `502 mt_failed` (`/v1/translate`).
