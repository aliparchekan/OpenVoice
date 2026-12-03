# OpenVoice tasks

Goal: an open-source Chatterfly. Speak in any app and get polished text, with vLLM-Omni as the backend. macOS first, then iOS and Android.

Architecture we are testing (three layers):
1. **AI server**: vLLM-Omni (Python). Runs locally on a Mac through vllm-metal, or on a GPU server.
2. **Gateway + contract**: a small Python service in front of vLLM-Omni. It takes audio plus context and returns raw and polished text. Every app talks only to this.
3. **Thin platform apps**: they record, send to the gateway, and insert the result. They hold only the native code each OS needs.

## Rules for every task (both agents)

- One task per branch: `task/T<n>-<slug>`, with a PR into `aliparchekan/OpenVoice` `main`.
- Touch only the files your task lists. Results go in `docs/results/T<n>.md`, with the commands needed to reproduce them.
- Report numbers as measured. Say what was not tested.
- Don't commit model weights, audio over 1 MB, or API keys.

## Decisions for the team (not tasks)

- D1: Dictation first, or full-duplex assistant first? (The README says full-duplex.)
- D2: Licence. Apache-2.0 matches vLLM and Voxt, which makes borrowing from Voxt easy.
- D3: Mac app stack. Decided after T6.
- D4: Rust shared core: only if T5 shows a lot of logic must run on the phone.

---

## Phase 1: find out (all independent, can run in parallel)

### T1: Local speech recognition on Apple silicon (vllm-metal)
- **Owner:** Claude (needs Ali's M1 Max, 32 GB).
- **Do:** Install vllm-metal. Serve `Qwen/Qwen3-ASR-0.6B` and `openai/whisper-large-v3-turbo`. Transcribe the T3 clips.
- **Measure:** time to text, real-time factor, peak memory, cold start time, whether streaming or partial results work, and Chinese/mixed accuracy (T3 scorer).
- **Also check:** Qwen3-TTS on MPS through vLLM-Omni. Does it start, and how fast is it?
- **Baseline:** Apple's on-device recognizer (`SFSpeechRecognizer`, `requiresOnDeviceRecognition`), the zero-download option. Reuse the Swift replay tool from the eye-voice project (`workswarm-eye-voice/outputs/speech-recognition-fix-20261103/ReplaySpeech-experiments.swift`). Known weakness from that work: it heard the made-up word "WorkSwarm" as "Works for", and vocabulary hints did not fix it.
- **Output:** `docs/results/T1.md`, `spikes/t1_vllm_metal/`.
- **Done when:** a table of numbers per model, plus a yes or no on "local Mac backend is usable for dictation".

### T2: Remote vLLM-Omni on a GPU server
- **Owner:** Claude (has GN100 access). Astra can take it if Astra has the server.
- **Do:** Install vLLM-Omni on a GN100 (GB10, ARM; check that it installs at all). Serve Qwen3-ASR-1.7B plus a small chat LLM. Call it from the Mac.
- **Measure:** round trip from the Mac, split into network, recognition and LLM time. Also accuracy on T3 clips.
- **Output:** `docs/results/T2.md`, `spikes/t2_remote/`.
- **Done when:** the numbers are in, or the exact install blocker is documented.

### T3: Test clips and scorer
- **Owner:** Astra (self-contained).
- **Do:** Collect 30 short clips with reference text: 10 English, 10 Mandarin, 10 mixed Chinese-English. Include some quiet or noisy ones, and 5 clips heavy in names or jargon (made-up product names, code identifiers). That is where Apple's recognizer failed in our eye-voice work, and where a dictionary should help. Use public datasets with licences that allow it (e.g. FLEURS), and record the source and licence of each clip. Write `score.py`: word error rate (WER) for English and character error rate (CER) for Chinese, from a JSONL of `{id, hyp}`.
- **Output:** `eval/clips/` (or a download script if the clips are too big), `eval/manifest.jsonl`, `eval/score.py`, and a self-test.
- **Done when:** `python eval/score.py --self-test` passes, and T1 and T2 can use it.

### T4: Contract v0 (gateway API)
- **Owner:** Claude drafts, the team reviews.
- **Do:** Write a one-page spec:
  - `POST /v1/dictate`: audio plus `{app, dictionary, style, language?}`, returns `{raw, polished, timings}`.
  - `WS /v1/dictate/stream`: partial text while speaking.
  - Errors.
  - Reuse vLLM-Omni's OpenAI-style endpoints inside the gateway.
- **Output:** `docs/contract.md`, `docs/openapi.yaml`.
- **Done when:** T7 and T8 can be built from it without asking questions.

### T5: Phone platform constraints
- **Owner:** Astra (research only, with sources).
- **Questions:**
  1. Can an iOS custom keyboard extension use the microphone? If not, how do Wispr Flow and Typeless work around it (open the app, a background audio session, ...)?
  2. What are the memory limits of iOS keyboard extensions?
  3. Can an Android input method (`InputMethodService`) record audio, and what permissions does it need?
  4. What does that mean for what code must run on the device?
- **Output:** `docs/results/T5.md`, with a link to Apple or Google documentation for every claim.

### T6: Mac app stack test (Tauri vs Swift)
- **Owner:** Astra if it can run on a Mac, otherwise Claude.
- **Do:** Build a "hello world" in Tauri 2 that does: a global hotkey (right Option), record the microphone, and type a fixed string at the cursor in another app (Notes, Chrome, VS Code). If it gets stuck, note where. Compare with how Voxt does the same thing in its `internal/macx` package and Swift helper, and with our own eye-voice Swift helper (`workswarm-eye-voice/gaze_selection/native/Voice.swift`: microphone through `AVAudioEngine`, JSON lines to Python; Apache-2.0, ours).
- **Output:** `spikes/t6_tauri/`, `docs/results/T6.md` (what worked, app size, memory, which native code was needed).
- **Done when:** the team can make decision D3.

## Phase 2: build the MVP (after T1, T2 and T4)

### T7: Gateway service
- **Owner:** Astra (pure code, from `docs/contract.md`).
- **Do:** Python + FastAPI. Speech recognition through vLLM-Omni's `/v1/audio/transcriptions`, then LLM polish through `/v1/chat/completions` with the dictionary and app context. Backend URLs come from config, so it can point at a local Mac server or a remote one.
- **Tests:** against a fake backend, with no GPU.
- **Output:** `gateway/`. Done when the tests pass and it works against the T1 or T2 server.

### T8: Mac MVP app
- **Owner:** Claude (needs this Mac and its permission prompts).
- **Do:** Hotkey, record, `POST /v1/dictate`, insert the text at the cursor. Built on the stack from D3.
- **Reuse:** the eye-voice native helper pattern (a signed Swift process for the microphone and permissions, JSON lines to the main app) and its permission (TCC) traps: every ad-hoc build needs approving again, so sign with one stable identity.
- **Done when:** dictation works in Notes, Chrome and Slack on Ali's Mac.

### T9: Polish prompt and evaluation
- **Owner:** Astra.
- **Do:** Compare raw with polished output on the T3 clips. Check that meaning is kept, fillers are removed and punctuation is fixed. Start from Voxt's clean-up prompts and keep their attribution.
- **Output:** `gateway/prompts/`, `docs/results/T9.md`.

## Phase 3: beyond dictation (after the MVP)

- **T10: Task execution through MCP.** The gateway (or the app) is an MCP client. Spoken commands ("remind me…", "email this to…") become MCP tool calls to Mac-local MCP servers (Reminders, Calendar, files, Shortcuts). Confirm before any action that sends something.
- **T11: Full-duplex mode** (if D1 says yes). MiniCPM-o 4.5 through vLLM-Omni's `/v1/realtime`, on a GPU server, and through vllm-metal on Mac once it is good enough. **Team priority (2 Dec). First slice done: `docs/results/T11.md`.**
- **T12: iOS and Android apps.** Built on T5's findings and the same contract.

## T13: Best speech model to run locally (team request, 2 Dec)

- **Owner:** Astra. Ali is building the backend; this task picks the model it serves.
- **Question:** which speech-recognition model gives the best Chinese, English and mixed Chinese-English dictation running **locally on an Apple-silicon Mac**? A second, smaller question: which LLM is best for the polish step.
- **Hard constraints** (a model failing one is out, or listed separately with what it would cost):
  1. Runs on Ali's M1 Max (32 GB) alongside the polish LLM: about 8 GB or less for speech recognition.
  2. Can be served by our backend: vLLM / vLLM-Omni through `vllm-metal`. A clearly better model that needs another runtime (MLX, ONNX, whisper.cpp, sherpa-onnx, FunASR) goes in a separate "needs another runtime" table, with the extra work it would cost.
  3. Its licence allows use in an open-source product. Quote the licence and link the model card.
- **Already measured; don't repeat** (`docs/results/T1.md`, `T2.md`, `T9.md`):
  - Qwen3-ASR-0.6B: 154 ms, mixed MER 13.3%.
  - Qwen3-ASR-1.7B: 276 ms, mixed 7.3%, 8.5 GB. **The model to beat.**
  - Whisper large-v3-turbo: 671 ms, mixed 21.8%.
  - Polish: Qwen3-4B-Instruct (4-bit), 204 ms.
- **Step 1, desk research (shortlist of at most 6).** For each candidate, give: size, languages, licence, vLLM or vllm-metal support (yes, no, or how), streaming or partial-results support, context or hotword biasing, and published WER/CER on Chinese, English and code-switch sets (AISHELL-1/2, WenetSpeech, LibriSpeech, ASCEND or other code-switch data), with links. Start from the models Voxt ships (Qwen3-ASR 8/6/4-bit, Nemotron 3.5 ASR 0.6B, Parakeet TDT 0.6B v3, SenseVoice Small, Cohere Transcribe 03-2026, MOSS-Transcribe-Diarize, Whisper), the Hugging Face Open ASR Leaderboard, and recent Chinese releases. Every claim needs a source. Unverified numbers are marked as such.
- **Step 2, measure the shortlist** on Ali's Mac with the existing harness (`spikes/t1_vllm_metal/run_mac.sh`, `bench.py`, `eval/score.py`), the same way T1 did, so the numbers compare:
  - Accuracy per language, median and p90 latency, peak memory, cold start.
  - 30 clips are too few to separate close models. Grow the set to about 100 per language from the same licensed sources (keep T3's rules: licence per clip, nothing over 1 MB per file, or a download script). Add 20 clips heavy in names and jargon.
  - Re-run Qwen3-ASR-1.7B on the bigger set as the baseline.
  - For models with context biasing (Qwen3-ASR), also run with the dictionary terms passed in.
- **Step 3, polish LLM (smaller).** Compare 2–3 small instruct models against Qwen3-4B-Instruct (4-bit) with `gateway/prompts/evaluate.py` from T9: quality, and latency on the Mac.
- **Disk and memory rules:** Ali's Mac has about 40 GB free. One model downloaded at a time, deleted after it is measured, unless it is the winner. Stop every server you start. Don't stop servers you didn't start.
- **Output:** `docs/results/T13.md` with:
  - a recommendation in the first three lines
  - the comparison table
  - the "needs another runtime" table
  - what you did not test
  
  Scripts and results go in `spikes/t13_models/`. One PR, branch `task/T13-local-models`.


## Supervisor priorities (2 Dec) and the work they set

- **Stage 1: ASR and translation, solid and fast.** Done in the gateway (contract 0.3): dictation with `polish`, `translate` mode for speech, `/v1/translate` for text. Next: serve **Hy-MT2-7B** (FP8, on GN100 809a) as the translation model (`OPENVOICE_MT_URL`/`_MODEL`), and compare it with Qwen3-4B on the T3/T13 clips.
- **Stage 2: TTS and full-duplex with interruptions.** `/v1/speak` (Qwen3-TTS) and `/v1/converse` (MiniCPM-o 4.5) are working; see T11.
- **Deployment:** local only for now (Ali, 2 Dec). Every model is configurable by environment variables.
- The supervisor builds the frontend against `docs/contract.md`. `/demo` on the gateway is a working reference.

### T15: Stage 2 checks and candidates (Astra)

1. **Live interruption.** Point your duplex page at the gateway (`ws://127.0.0.1:8765/v1/converse`), not straight at vLLM-Omni. Use the browser's `echoCancellation: true`, stop playback the moment the user speaks, and report playback as the protocol asks. Check with Ali: talk over a long answer. Record: did it stop, how fast, and did it answer the interruption.
2. **Haru-4B as a second duplex model** (Ali, 2 Dec: keep MiniCPM-o as default, try Haru). Can vLLM-Omni or vllm-metal serve it locally? Measure it with `spikes/t11_duplex/duplex_probe.py` on the same 8 clips, and through `/v1/converse`.
3. **Expressive TTS.** Which local model follows emotion and style instructions? Try Qwen3-TTS 1.7B CustomVoice/VoiceDesign against the 0.6B now served. Use the same sentence in 3 styles, plus Chinese. Is the difference audible? What is the latency?

Results go in `docs/results/T15.md`; one PR.
