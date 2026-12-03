#!/bin/bash
# Start OpenVoice phase 1 on this Mac: the local model workers and the host. Idempotent: anything already
# answering is left alone. Ports:
#   8100 Qwen3-ASR-1.7B (speech, accurate)    8103 the same with a 4-bit decoder (speech, fast)
#   8101 Qwen3-4B-Instruct 4-bit (clean-up, translation, respond; tool calling enabled)
#   8102 optional translation model: MT_MODEL=mlx-community/Hy-MT2-7B-4bit (+5.4 GB)
#   8765 the host (API + /demo page)
# Needs vllm-metal (docs/subsystems/model-workers.md) and a venv with host/requirements.txt (GW_PY).
# Respond-mode lookups stay off unless OPENVOICE_TOOLS=1 (they send the query off the device).
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
W=${OPENVOICE_WORK:-$HOME/openvoice-work}
VLLM=${VLLM:-$W/vllm-metal/.venv-vllm-metal/bin}
GW_PY=${GW_PY:-$ROOT/.venv/bin/python}
MT_MODEL=${MT_MODEL:-none}
LOGS=${LOGS:-$W/logs}; mkdir -p "$LOGS"
up() { curl -s -m 2 -o /dev/null -w '%{http_code}' "$1" | grep -q 200; }
start() { nohup "$@" < /dev/null & }
CACHE="OPENVOICE_MLX_CACHE_MIB=128 PYTHONPATH=$ROOT/host/workers/mlx_cache_profile"  # halves ASR memory (T13)

up 127.0.0.1:8100/v1/models || start env $CACHE "$VLLM/vllm" serve Qwen/Qwen3-ASR-1.7B --host 127.0.0.1 --port 8100 > "$LOGS/asr.log" 2>&1
Q4=$W/models/qwen3-asr-1.7b-q4
[ -f "$Q4/model.safetensors" ] || "$VLLM/python" "$ROOT/host/workers/quantize_asr.py" \
  "$(ls -d "$HOME"/.cache/huggingface/hub/models--Qwen--Qwen3-ASR-1.7B/snapshots/*/ | head -1)" "$Q4" 4 > "$LOGS/quantize.log" 2>&1
up 127.0.0.1:8103/v1/models || start env $CACHE "$VLLM/vllm" serve "$Q4" --served-model-name Qwen3-ASR-1.7B-4bit \
  --host 127.0.0.1 --port 8103 > "$LOGS/asr-fast.log" 2>&1
up 127.0.0.1:8101/v1/models || start "$VLLM/vllm" serve mlx-community/Qwen3-4B-Instruct-2507-4bit --host 127.0.0.1 --port 8101 \
  --max-model-len 4096 --max-num-seqs 1 --kv-cache-memory-bytes 1073741824 --enable-auto-tool-choice --tool-call-parser hermes \
  > "$LOGS/llm.log" 2>&1
MT_ENV=""
if [ "$MT_MODEL" != none ]; then
  up 127.0.0.1:8102/v1/models || start "$VLLM/vllm" serve "$MT_MODEL" --host 127.0.0.1 --port 8102 \
    --max-model-len 4096 --max-num-seqs 1 --kv-cache-memory-bytes 1073741824 > "$LOGS/mt.log" 2>&1
  MT_ENV="OPENVOICE_MT_URL=http://127.0.0.1:8102 OPENVOICE_MT_MODEL=$MT_MODEL"
fi

echo "Loading models (first start takes 1-3 min)..."
for i in $(seq 1 100); do
  up 127.0.0.1:8100/v1/models && up 127.0.0.1:8103/v1/models && up 127.0.0.1:8101/v1/models \
    && { [ "$MT_MODEL" = none ] || up 127.0.0.1:8102/v1/models; } && break
  sleep 3
done

cd "$ROOT"
up 127.0.0.1:8765/v1/capabilities || start env $MT_ENV OPENVOICE_LLM_MODEL=mlx-community/Qwen3-4B-Instruct-2507-4bit \
  OPENVOICE_ASR_FAST_URL=http://127.0.0.1:8103 OPENVOICE_ASR_FAST_MODEL=Qwen3-ASR-1.7B-4bit \
  ${OPENVOICE_TOOLS:+OPENVOICE_TOOLS=$OPENVOICE_TOOLS} "$GW_PY" -m host.sessions > "$LOGS/host.log" 2>&1
for i in $(seq 1 20); do up 127.0.0.1:8765/v1/capabilities && break; sleep 1; done
curl -s 127.0.0.1:8765/v1/health; echo
echo "Demo page: http://127.0.0.1:8765/demo"
