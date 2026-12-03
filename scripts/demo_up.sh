#!/bin/bash
# Start the whole OpenVoice stack on this Mac. Idempotent: anything already answering is left alone.
#   8100 Qwen3-ASR-1.7B (speech, accurate)   8103 same with a 4-bit decoder (speech, fast)   8101 Qwen3-4B-Instruct 4-bit (clean-up + translation)
#   8765 gateway (+ /demo page).  WITH_STAGE2=1 also starts 8091 Qwen3-TTS and 8998 Haru-4B (full-duplex web demo)
#   8102 Hy-MT2-7B 4-bit translation only with MT_MODEL=mlx-community/Hy-MT2-7B-4bit (+5.4 GB; skip when Haru runs)
# All together peaks near 22 GB. Close heavy apps first on a 32 GB Mac. One-time Haru setup: spikes/t16_haru/setup_haru_mac.sh
set -uo pipefail
cd "$(dirname "$0")/.."
W=${OPENVOICE_WORK:-$HOME/openvoice-work}
VLLM=$W/vllm-metal/.venv-vllm-metal/bin
GW_PY=${GW_PY:-$W/gw/bin/python}
MT_MODEL=${MT_MODEL:-none}
TTS_MODEL=${TTS_MODEL:-Qwen/Qwen3-TTS-12Hz-0.6B-CustomVoice}
LOGS=${LOGS:-$W/logs}; mkdir -p "$LOGS"
up() { curl -s -m 2 -o /dev/null -w '%{http_code}' "$1" | grep -q 200; }
start() { nohup "$@" < /dev/null & }

# The ASR cache cap (T13, PR #9) halves its memory; without the profile ASR still runs.
up 127.0.0.1:8100/v1/models || OPENVOICE_MLX_CACHE_MIB=128 PYTHONPATH="$PWD/spikes/t13_models/cache_profile" \
  start "$VLLM/vllm" serve Qwen/Qwen3-ASR-1.7B --host 127.0.0.1 --port 8100 > "$LOGS/asr.log" 2>&1
# Fast speech model for the demo page's Accurate/Fast switch: Qwen3-ASR-1.7B with a 4-bit decoder (T13/T17).
Q4=$W/models/qwen3-asr-1.7b-q4
[ -f "$Q4/model.safetensors" ] || "$VLLM/python" spikes/t13_models/quantize.py \
  "$(ls -d "$HOME"/.cache/huggingface/hub/models--Qwen--Qwen3-ASR-1.7B/snapshots/*/ | head -1)" "$Q4" 4 > "$LOGS/quantize.log" 2>&1
up 127.0.0.1:8103/v1/models || OPENVOICE_MLX_CACHE_MIB=128 PYTHONPATH="$PWD/spikes/t13_models/cache_profile" \
  start "$VLLM/vllm" serve "$Q4" --served-model-name Qwen3-ASR-1.7B-4bit --host 127.0.0.1 --port 8103 > "$LOGS/asr-fast.log" 2>&1
up 127.0.0.1:8101/v1/models || start "$VLLM/vllm" serve mlx-community/Qwen3-4B-Instruct-2507-4bit --host 127.0.0.1 --port 8101 \
  --max-model-len 4096 --max-num-seqs 1 --kv-cache-memory-bytes 1073741824 --enable-auto-tool-choice --tool-call-parser hermes > "$LOGS/llm.log" 2>&1
if [ "$MT_MODEL" != none ]; then
  up 127.0.0.1:8102/v1/models || start "$VLLM/vllm" serve "$MT_MODEL" --host 127.0.0.1 --port 8102 \
    --max-model-len 4096 --max-num-seqs 1 --kv-cache-memory-bytes 1073741824 > "$LOGS/mt.log" 2>&1
fi
if [ "${WITH_STAGE2:-0}" = 1 ]; then  # stage 2 (TTS + full-duplex) only when asked: ~12 GB more
  up 127.0.0.1:8091/health || VLLM_METAL_BACKEND=mps PYTORCH_ENABLE_MPS_FALLBACK=0 start "$VLLM/vllm-omni" serve "$TTS_MODEL" --omni \
    --deploy-config "$W/vllm-metal/vllm_metal/pytorch_backend/deploy/qwen3_tts_mps.yaml" --host 127.0.0.1 --port 8091 > "$LOGS/tts.log" 2>&1
  # Full-duplex: Haru's own web demo on the authors' MLX runtime (better answers, 6.9 GB). Through the gateway's
  # /v1/converse instead: run haru-runtime/serve_haru.sh 8097 (vLLM-Omni path, 11 GB) and set OPENVOICE_DUPLEX_URL.
  up 127.0.0.1:8998/ || start "$W/haru-client/bin/python" "$W/haru-runtime/serve_haru_mlx_web.py" --host 127.0.0.1 --port 8998 > "$LOGS/haru.log" 2>&1
  STAGE2_ENV="OPENVOICE_TTS_URL=http://127.0.0.1:8091 OPENVOICE_TTS_MODEL=$TTS_MODEL"
fi

echo "Loading models (first start takes 1-3 min)..."
for i in $(seq 1 100); do
  up 127.0.0.1:8100/v1/models && up 127.0.0.1:8103/v1/models && up 127.0.0.1:8101/v1/models \
    && { [ "${WITH_STAGE2:-0}" = 0 ] || { up 127.0.0.1:8091/health && up 127.0.0.1:8998/; }; } \
    && { [ "$MT_MODEL" = none ] || up 127.0.0.1:8102/v1/models; } && break
  sleep 3
done

MT_ENV=""; [ "$MT_MODEL" != none ] && MT_ENV="OPENVOICE_MT_URL=http://127.0.0.1:8102 OPENVOICE_MT_MODEL=$MT_MODEL"
up 127.0.0.1:8765/v1/capabilities || start env $MT_ENV ${STAGE2_ENV:-} OPENVOICE_LLM_MODEL=mlx-community/Qwen3-4B-Instruct-2507-4bit \
  OPENVOICE_ASR_FAST_URL=http://127.0.0.1:8103 OPENVOICE_ASR_FAST_MODEL=Qwen3-ASR-1.7B-4bit \
  ${OPENVOICE_DUPLEX_URL:+OPENVOICE_DUPLEX_URL=$OPENVOICE_DUPLEX_URL} \
  "$GW_PY" -m gateway > "$LOGS/gateway.log" 2>&1
for i in $(seq 1 20); do up 127.0.0.1:8765/v1/capabilities && break; sleep 1; done
curl -s 127.0.0.1:8765/v1/health; echo
echo "Dictation/translation/speech page: http://127.0.0.1:8765/demo"
[ "${WITH_STAGE2:-0}" = 1 ] && echo "Full-duplex conversation (Haru-4B, local): http://127.0.0.1:8998"
