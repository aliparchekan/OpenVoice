# Answer quality

`python -m host.eval.quality --model <llm> --host <host origin>` runs [cases.jsonl](cases.jsonl) and prints each failure with its reason:
- **Clean-up (polish), 16 dictations.** English and Chinese with fillers, stutters, negations, numbers, unfinished sentences, and questions or commands that must not be answered. Each case lists what must be gone and what must stay.
- **Respond, 24 requests.** Questions, writing, rewriting selected text, Chinese, mixed Chinese-English, and requests for another output language. The checks look for Markdown, a preamble, quotes, the wrong language, a missing expected answer, a missing numbered list, an over-long answer, and an echo of the selected text.

Clean-up calls the LLM with the host's own gate, prompt and guard. Respond goes through `/v1/respond`. The checks are heuristics: read the failures before trusting the counts. `--rescore run.jsonl` re-checks a saved run with the current checks.

## Quality pass, 3 Dec 2026

Model: Qwen3-4B-Instruct-2507, 4-bit, on vllm-metal (M1 Max), temperature 0. Before is the backend-phase1 prompts (PR #2). Both runs are scored with the same checks.

| | Before | After |
|---|---:|---:|
| Clean-up, 16 cases | 10 pass | 16 pass |
| Respond, 24 cases | 20 pass | 23 pass (the one flag is a check error, see below) |
| Respond time, median / p90 | 228 / 581 ms | 177 / 462 ms |

What was wrong, and the fix:
- **Clean-up translated English into Chinese.** "Uh, remind me to call Sarah tomorrow at 9." came back as "提醒我明天九点打给 Sarah。". The guard caught it and inserted the raw text, so fillers stayed in. This happened in 5 of 16 cases. **Fix:** the host now tells the model the transcript's language: Chinese if it has at least as many Han characters as English words, otherwise English. A Chinese-language rule leads the policy and two examples were added. "Hmm" joined the filler list.
- **The guard rejected good question edits** that dropped "hmm" or a stutter ("the, uh, the train"). **Fix:** it now ignores those when it compares a question before and after.
- **Respond answered a mixed request in the wrong language,** with an intro. "我们明天的 meeting 要 reschedule 吗？帮我写个回复说改到周五。" got "当然可以，以下是…" and an English reply. **Fix:** mixed Chinese-English requests default to Chinese. An intro line that ends in a colon before a drafted message is removed in code (`prompts.tidy`), along with quotes around the draft.
  - A prompt rule alone did not stop the intro.
  - A few-shot example made the model copy the example into unrelated replies, so it was dropped.
- **Lists ended lines with two spaces** (Markdown line breaks). The final text drops them.

**Held-out check.** These are the 30 real ASCEND transcripts from the T9 evaluation, not used for tuning. The clean-up model runs on 9; the gate skips the rest.

| | Old prompt | New prompt |
|---|---:|---:|
| Guard rejections | 0 | 0 |
| Output language changed | 1 | 0 |

- The old prompt also changed "western 还有 eastern" to "western 还是 eastern" ("and" became "or"). The new prompt keeps it.
- One filler 那个 is still left in 00007 and 00485.

**Limits:**
- The 16 + 24 cases were written for this pass and used for tuning. Only the 30 held-out transcripts are independent.
- r11 is flagged "preamble" because the drafted reply itself starts with 好的 ("好的，我们把会议改到周五…"). That is correct output; the check is too coarse.

## MCP tools, 3 Dec 2026

The tool-choice cases (`t01`–`t08`) run only when the host offers the example MCP server's tools (`OPENVOICE_MCP=host/mcp.example.json`). Each case checks which tool was called and key arguments, for example a reminder due at `15:00` for "明天下午三点". Actions are declined in these runs because a plain request cannot confirm, so nothing on the Mac changes.

First run: 6 of 8. These are the problems found and fixed:

| Case | What went wrong | Fix |
|---|---|---|
| t01 "What time is it?" | The model guessed 14:30 instead of calling the clock tool | The prompt says the time of day is unknown without a tool (the date is given) |
| t04 "Open youtube.com for me." | The call came out as text, `open_url("https://www.youtube.com")` | Tools keep their own names (it was `mac__open_url`). A reply that is exactly a call to an offered tool is run as that call (`prompts.text_call`) |
| t08 (no tool expected) | "已创建提醒" was added: an action claimed but never called | Rule: say something was done only when a tool result says so |
| r13 (`output_language: zh`) | Answered in English once tool schemas were attached | The output language is repeated in the user turn |

After the fixes: tools 8/8, respond 24/24, clean-up 16/16.

**Approve path, live.** "Remind me to check the Open Voice test tomorrow at 10." was approved through `/v1/confirm`. Reminders then had "Check Open Voice test", due Friday 4 Dec 2026 at 10:00, and the tool took 1.2 s.
- The model's reply repeated the request instead of confirming it.
- A successful action's result now reads "Done. … Tell the user in one short sentence what was done."
- Replayed for four actions, the replies became confirmations in the request's language: "A reminder … has been set.", "已为您设置提醒：明天下午三点交报告。", "Opened YouTube for you.", "Your New Shortcut 3 has been executed successfully."

**Live mic test, 3 Dec.** "Remind me to stretch in ten minutes", said right after "What time is it?", got "A reminder to stretch has been created for 13:18." No tool was called, so nothing was asked and nothing was created. Separately, English relative times were guessed wrong ("in ten minutes" at 13:08 became 08:00).

Fixes:
- The action rule moved to the very end of the system prompt. Repeating it in the user turn also worked, but it flipped two Chinese answers to English.
- `create_reminder` takes `in_minutes`, and the server computes the time.

New cases t09 (with that history) and t10 (in an hour). Result: tools 10/10, respond 24/24, clean-up 16/16. Five multi-turn conversations, in English and Chinese, all asked before acting.
