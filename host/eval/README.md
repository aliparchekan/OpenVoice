# Answer quality

`python -m host.eval.quality --host <host origin>` runs [cases.jsonl](cases.jsonl) against a running host and its
text model, and prints each failure with its reason. `--out run.jsonl` saves the run; `--rescore run.jsonl`
re-checks a saved run with the current checks.

- **Clean-up (polish), 22 dictations.** English and Chinese with hesitations, stutters, negations, numbers,
  unfinished sentences, questions and commands that must not be answered, and spoken self-corrections (p17–p22:
  four to resolve, two look-alikes to keep). Each case lists what must be gone and what must stay. These call the
  text model directly (`--llm`, `--model`) with the host's own gate, prompt and guard.
- **Respond, 24 requests** through `/v1/respond`: questions, writing, rewriting selected text, Chinese, mixed
  Chinese and English, and requests for another output language. The checks look for Markdown, a preamble,
  quotes, the wrong language, a missing expected answer, a missing numbered list, an over-long answer, and an
  echo of the selected text.
- **Tool choice, 10 requests** (`t01`–`t10`), only when the host offers the example MCP server
  (`OPENVOICE_MCP=host/mcp.example.json`). Each checks which tool was called and key arguments, for example a
  reminder due at 15:00 for "明天下午三点". Plain requests cannot ask the user, so actions are declined and
  nothing on the Mac changes; only the read-only `now` and `list_shortcuts` run.

The checks are heuristics: read the failures, and the passing answers too, before trusting the counts.

## Last run, 7 Dec 2026

The host from the stacked host PRs (#63 onwards, up to this one) with the models `host/workers/start_local.sh`
starts (Qwen3-4B-Instruct-2507 4-bit for text), on an M1 Max, temperature 0.

| | Pass |
|---|---:|
| Clean-up | 21 / 22 |
| Respond | 24 / 24 |
| Tool choice | 10 / 10 |

- **p22** is flagged because the model dropped "Actually," and the guard refused that edit, so the words as
  spoken were kept. That is the intended result.
- **Not caught by the checks:**
  - t09 and t10: after the action was declined, the answer still said the reminder "has been scheduled". The
    tool choice was right, but the text claims an action that did not happen.
  - r11 ("帮我写个回复说改到周五"): the answer is a numbered plan wrapped around the drafted reply, not just the
    reply.
- **Limits:** the cases were written while tuning the prompts, so they are not a held-out test.
