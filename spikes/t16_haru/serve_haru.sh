#!/bin/bash
# Haru-4B full-duplex on this Mac: vLLM-Omni (vllm-metal, MPS) + Haru plugin + the T15 runner patch (private copy in pkgs/).
R=$(cd "$(dirname "$0")" && pwd)
export PYTHONPATH="$R/pkgs${PYTHONPATH:+:$PYTHONPATH}" HARU_CODEC_BACKEND=torch VLLM_METAL_BACKEND=mps PYTORCH_ENABLE_MPS_FALLBACK=0
exec "$HOME/openvoice-work/vllm-metal/.venv-vllm-metal/bin/vllm" serve higurashi-ai/Haru-4B --revision 8d6e83bcd3701a76fc27a764965665da1df7da78 \
  --omni --deploy-config "$R/haru-mps.yaml" --host 127.0.0.1 --port "${1:-8097}"
