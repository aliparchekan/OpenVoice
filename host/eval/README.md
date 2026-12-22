# Answer quality

`python -m host.eval.quality --host <host origin>` runs [cases.jsonl](cases.jsonl) against a running host and its
text model, and prints each failure with its reason. `--out run.jsonl` saves the run; `--rescore run.jsonl`
re-checks a saved run with the current checks.

- **Clean-up (polish), 34 dictations.** English and Chinese with hesitations, stutters, negations, numbers,
  unfinished sentences, questions and commands that must not be answered, and spoken self-corrections (p17–p22:
  four to resolve, two look-alikes to keep), and stuttered speech with `options.stutter` (p23–p34: part-word
  starts, stretched sounds, blocks, names whose first tries were heard as words, such as "Joe, Joe, John", and repeats
  that are meant, such as "very very" and "had had"). Each case lists what must be gone and what must stay. These call the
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

## Isolated push-to-talk replay (#334)

Run from the checkout root with the host requirements and the test dependencies installed.
The replay uses a temporary data directory, ignores inherited OpenVoice settings, and connects
the Python host directly to an in-process recognizer. It never binds a port or uses the running app.

```sh
python -m host.eval.listen_perf --repeat 3
```

The default synthetic run counts preview requests and cumulative audio sent for recognition.
It checks the length of each final and alternates previews on and off for each duration.
Long recordings repeat their prefixes, so preview audio can exceed the recording duration.
These counts measure work submitted to an immediate fake recognizer. They cannot predict latency or WER.

For a real run, use an Apple silicon Python environment with mlx-audio and local Qwen3-ASR-1.7B
weights. Run one checkout at a time on an otherwise idle machine. Use the same 16 kHz mono
PCM16 WAV set for each run. Add `--fast` to quantize the decoder to four bits or omit it for Accurate.

```sh
python -m host.eval.listen_perf --model-dir "$QWEN_ASR_DIR" --fast --repeat 3 "$CLIPS"/*.wav
```

After one warm-up, the runner replays each clip at microphone speed with previews on and off.
It prints JSON lines with the clip index, host timing, per-pair transcript equality and summary
statistics. No audio or transcript contents are included in the output. The two runs can agree
and still both be wrong. Compare against reference transcripts separately. Stop-to-final excludes
hotkey handling, the network, clean-up, paste and cold start. The optional stage timers are enabled
for this run. Set `OPENVOICE_PARTIALS=0` on the macOS app process for a separate no-preview test.
