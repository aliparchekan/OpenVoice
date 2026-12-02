#!/bin/bash
# Benchmark the vllm-metal ASR server on this Mac against the T3 clips.
# Usage: run_mac.sh <model> <port> <out-dir> <eval-dir> [bench args...]
# Memory = the newest engine's phys_footprint_peak (macOS counts Metal/GPU memory in it).
set -euo pipefail
model=$1 port=$2 out=$3 eval=$4; shift 4
mkdir -p "$out"
python3 "$(dirname "$0")/bench.py" --base "http://127.0.0.1:$port" --model "$model" \
  --manifest "$eval/manifest.jsonl" --out "$out/hyp.jsonl" "$@" | tee "$out/summary.json"
python3 "$eval/score.py" "$out/hyp.jsonl" --manifest "$eval/manifest.jsonl" | tee "$out/score.txt"
footprint -p "$(pgrep -n -f VLLM::EngineCore)" | grep phys_footprint | tee "$out/memory.txt"
