# Brief for Astra

You are one of two coding agents on **OpenVoice**, an open-source take on Tencent Chatterfly: speak in any app, get polished text. The backend is vLLM-Omni. macOS comes first, then iOS and Android. The other agent is Claude (Claude Code). Ali (an intern on the project) coordinates.

## Read first
- `docs/TASKS.md`: every task, owner, output files and "done when". It is the source of truth.
- Repo: `https://github.com/aliparchekan/OpenVoice` (a fork of `ThinkFlowLab/OpenVoice`). Local copy on Ali's Mac: `/Users/ali/Desktop/Folders/internship/OpenVoice`.

## Context
- **vLLM-Omni** (`vllm-project/vllm-omni`) serves speech recognition (Qwen3-ASR), text-to-speech (Qwen3-TTS) and full-duplex (MiniCPM-o, `/v1/realtime`) on NVIDIA GPUs.
- On a Mac, the **vllm-metal** plugin (`vllm-project/vllm-metal`) runs Whisper and Qwen3-ASR-0.6B (MLX). Through vLLM-Omni on MPS it also runs Qwen3-TTS and MiniCPM-o; that path is experimental.
- **Voxt** (`sgl-project/sglang-omni/Voxt`, Apache-2.0) is an existing open Mac dictation app on a different backend. Use it as a reference for Mac behaviour and prompts, and keep attribution if you borrow anything.
- **Planned architecture:** vLLM-Omni → a small Python gateway (`POST /v1/dictate`: audio plus context → raw and polished text) → thin native apps. Nothing is built yet.

## Your tasks now (Phase 1; independent of Claude's T1, T2 and T4)
1. **T3: test clips and scorer.** Start here; Claude's T1 and T2 need it.
2. **T5: phone platform constraints.** Research only; cite Apple and Google documentation for every claim.
3. **T6: Tauri vs Swift test app**, only if you can run on a Mac with a microphone and Accessibility permission. Otherwise say so and skip it.

Later, after Claude's T4 contract lands: **T7 gateway** and **T9 polish prompt evaluation**.

## Rules
- One branch per task (`task/T<n>-<slug>`), one PR per task into `aliparchekan/OpenVoice` `main`. Don't push to `main` directly.
- Touch only the files your task lists. Claude works on T1, T2 and T4 (`spikes/t1_*`, `spikes/t2_*`, `docs/contract.md`, `docs/openapi.yaml`); leave those alone.
- Put results in `docs/results/T<n>.md` with the commands to reproduce them. Report numbers as measured, and list what you did not test.
- No model weights, no audio files over 1 MB, no API keys, and no recordings of Ali's voice in the repo.
- If a task is blocked or unclear, stop and write the question at the top of your results file. Don't guess.
- When done, reply with: the PR link, what is done, what is not, and anything Claude must know.
