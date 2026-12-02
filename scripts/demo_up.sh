#!/bin/bash
# Start the OpenVoice demo stack. Idempotent: anything already answering is left alone.
#   Mac:          Qwen3-ASR-1.7B (8100), Qwen3-4B-Instruct 4-bit polish (8101), Hy-MT2-7B 4-bit translate (8102), gateway (8765)
#   GN100 809a:   Qwen3-TTS (8091)   GN100 702c: MiniCPM-o duplex (8097)
# Env: VLLM_METAL (vllm-metal venv bin), GW_PY (gateway venv python), GN_TTS / GN_DUPLEX (ssh hosts).
set -uo pipefail
cd "$(dirname "$0")/.."
VLLM_METAL=${VLLM_METAL:-$HOME/openvoice-work/vllm-metal/.venv-vllm-metal/bin}
GW_PY=${GW_PY:-$HOME/openvoice-work/gw/bin/python}
GN_TTS=${GN_TTS:-admin@10.1.1.22}
GN_DUPLEX=${GN_DUPLEX:-admin@10.1.1.47}
LOGS=${LOGS:-/tmp/openvoice-demo}; mkdir -p "$LOGS"
up() { curl -s -m 2 -o /dev/null -w '%{http_code}' "$1" | grep -q 200; }

# Remote models (started with the serve scripts kept on each box, see docs/results/T11.md).
ssh -o BatchMode=yes "$GN_DUPLEX" 'curl -s -m 2 localhost:8097/health >/dev/null || (cd ~/openvoice && nohup bash serve_duplex.sh > duplex.log 2>&1 < /dev/null &)'
ssh -o BatchMode=yes "$GN_TTS" 'curl -s -m 2 localhost:8091/health >/dev/null || (cd ~/openvoice && nohup bash serve_tts.sh > tts.log 2>&1 < /dev/null &)'
pgrep -f "18097:127.0.0.1:8097" >/dev/null || ssh -o BatchMode=yes -f -N -L 18097:127.0.0.1:8097 "$GN_DUPLEX" >/dev/null 2>&1
pgrep -f "18091:127.0.0.1:8091" >/dev/null || ssh -o BatchMode=yes -f -N -L 18091:127.0.0.1:8091 "$GN_TTS" >/dev/null 2>&1

# Local models on the Mac. The ASR cache cap (T13) needs PR #9's cache_profile; without it ASR still runs, using more memory.
up 127.0.0.1:8100/v1/models || OPENVOICE_MLX_CACHE_MIB=128 PYTHONPATH="$PWD/spikes/t13_models/cache_profile" \
  nohup "$VLLM_METAL/vllm" serve Qwen/Qwen3-ASR-1.7B --host 127.0.0.1 --port 8100 > "$LOGS/asr.log" 2>&1 < /dev/null &
up 127.0.0.1:8101/v1/models || nohup "$VLLM_METAL/vllm" serve mlx-community/Qwen3-4B-Instruct-2507-4bit --host 127.0.0.1 --port 8101 \
  --max-model-len 4096 --max-num-seqs 1 --kv-cache-memory-bytes 1073741824 > "$LOGS/llm.log" 2>&1 < /dev/null &
# Translation model on the Mac (Hy-MT2-7B 4-bit, ~5.4 GB). MT_MODEL=none uses the polish LLM instead (no extra memory).
MT_MODEL=${MT_MODEL:-mlx-community/Hy-MT2-7B-4bit}
if [ "$MT_MODEL" != none ]; then
  up 127.0.0.1:8102/v1/models || nohup "$VLLM_METAL/vllm" serve "$MT_MODEL" --host 127.0.0.1 --port 8102 \
    --max-model-len 4096 --max-num-seqs 1 --kv-cache-memory-bytes 1073741824 > "$LOGS/mt.log" 2>&1 < /dev/null &
  MT_ENV="OPENVOICE_MT_URL=http://127.0.0.1:8102 OPENVOICE_MT_MODEL=$MT_MODEL"
fi
for i in $(seq 1 80); do up 127.0.0.1:8100/v1/models && up 127.0.0.1:8101/v1/models && { [ "$MT_MODEL" = none ] || up 127.0.0.1:8102/v1/models; } && break; sleep 3; done

# Gateway. Every model is configurable here (OPENVOICE_*_URL / *_MODEL); see docs/contract.md.
up 127.0.0.1:8765/v1/capabilities || env ${MT_ENV:-} OPENVOICE_LLM_MODEL=mlx-community/Qwen3-4B-Instruct-2507-4bit \
  OPENVOICE_DUPLEX_URL='ws://127.0.0.1:18097/v1/realtime?duplex=1' OPENVOICE_TTS_URL=http://127.0.0.1:18091 \
  nohup "$GW_PY" -m gateway > "$LOGS/gateway.log" 2>&1 < /dev/null &
for i in $(seq 1 20); do up 127.0.0.1:8765/v1/capabilities && break; sleep 1; done
curl -s 127.0.0.1:8765/v1/health; echo
echo "Demo page: http://127.0.0.1:8765/demo  (remote models can take 2-3 min after a cold start; rerun to check)"
