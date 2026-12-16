#!/bin/bash
# Start the OpenVoice model servers on this Mac (Listen milestone). Idempotent: anything already
# answering is left alone. Ports:
#   8100 Qwen3-ASR-1.7B (speech, accurate)    8103 the same with a 4-bit decoder (speech, fast)
#   8101 Qwen3-4B-Instruct 4-bit (clean-up, translation, respond; tool calling enabled)
#   8102 optional translation model: MT_MODEL=mlx-community/Hy-MT2-7B-4bit (+5.4 GB)
#   8106 Qwen3-Embedding-0.6B (notes folders), only when OPENVOICE_NOTES is set
# LLM_MAX_LEN: the text model's context, 4096 tokens by default; computer use (Labs) needs 16384 (the app uses that
# while computer use is on). Its KV cache grows with it (1 GiB per 4096 tokens). A text server already running keeps its own.
# Needs vllm-metal (docs/subsystems/model-workers.md).
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
W=${OPENVOICE_WORK:-$HOME/openvoice-work}
VLLM=${VLLM:-$W/vllm-metal/.venv-vllm-metal/bin}
MT_MODEL=${MT_MODEL:-none}
NOTES=${OPENVOICE_NOTES:-}
LLM_MAX_LEN=${LLM_MAX_LEN:-4096}
LOGS=${LOGS:-$W/logs}; mkdir -p "$LOGS"
up() { curl -s -m 2 -o /dev/null -w '%{http_code}' "$1" | grep -q 200; }
start() { nohup "$@" < /dev/null & }
CACHE=(OPENVOICE_MLX_CACHE_MIB=128 "PYTHONPATH=$ROOT/host/workers/mlx_cache_profile")  # halves ASR memory (T13)

up 127.0.0.1:8100/v1/models || start env "${CACHE[@]}" "$VLLM/vllm" serve Qwen/Qwen3-ASR-1.7B --host 127.0.0.1 --port 8100 > "$LOGS/asr.log" 2>&1
Q4=$W/models/qwen3-asr-1.7b-q4
if [ ! -f "$Q4/model.safetensors" ]; then
  # Download (or find) the weights first: on a fresh Mac the 8100 server above is still fetching them.
  SRC=$("$VLLM/python" -c "from huggingface_hub import snapshot_download; print(snapshot_download('Qwen/Qwen3-ASR-1.7B'))") \
    && "$VLLM/python" "$ROOT/host/workers/quantize_asr.py" "$SRC" "$Q4" 4 > "$LOGS/quantize.log" 2>&1 \
    || { echo "Could not make the fast speech model; see $LOGS/quantize.log"; exit 1; }
fi
up 127.0.0.1:8103/v1/models || start env "${CACHE[@]}" "$VLLM/vllm" serve "$Q4" --served-model-name Qwen3-ASR-1.7B-4bit \
  --host 127.0.0.1 --port 8103 > "$LOGS/asr-fast.log" 2>&1
up 127.0.0.1:8101/v1/models || start "$VLLM/vllm" serve mlx-community/Qwen3-4B-Instruct-2507-4bit --host 127.0.0.1 --port 8101 \
  --max-model-len "$LLM_MAX_LEN" --max-num-seqs 1 --kv-cache-memory-bytes $((LLM_MAX_LEN * 262144)) \
  --enable-auto-tool-choice --tool-call-parser hermes > "$LOGS/llm.log" 2>&1
if [ "$MT_MODEL" != none ]; then
  up 127.0.0.1:8102/v1/models || start "$VLLM/vllm" serve "$MT_MODEL" --host 127.0.0.1 --port 8102 \
    --max-model-len 4096 --max-num-seqs 1 --kv-cache-memory-bytes 1073741824 > "$LOGS/mt.log" 2>&1
fi
if [ -n "$NOTES" ]; then
  up 127.0.0.1:8106/v1/models || start "$VLLM/vllm" serve Qwen/Qwen3-Embedding-0.6B --runner pooling \
    --host 127.0.0.1 --port 8106 > "$LOGS/embed.log" 2>&1
fi

echo "Loading models (first start takes 1-3 min)..."
for i in $(seq 1 100); do
  up 127.0.0.1:8100/v1/models && up 127.0.0.1:8103/v1/models && up 127.0.0.1:8101/v1/models \
    && { [ "$MT_MODEL" = none ] || up 127.0.0.1:8102/v1/models; } && { [ -z "$NOTES" ] || up 127.0.0.1:8106/v1/models; } && break
  sleep 3
done

up 127.0.0.1:8100/v1/models && up 127.0.0.1:8103/v1/models && up 127.0.0.1:8101/v1/models \
  && { [ "$MT_MODEL" = none ] || up 127.0.0.1:8102/v1/models; } && { [ -z "$NOTES" ] || up 127.0.0.1:8106/v1/models; } \
  && echo "Model servers ready: 8100 (speech), 8103 (fast speech), 8101 (text)$([ "$MT_MODEL" = none ] || echo ", 8102 (translation)")$([ -z "$NOTES" ] || echo ", 8106 (notes)")." \
  || { echo "Model servers not ready; see $LOGS/*.log"; exit 1; }
