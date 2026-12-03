#!/bin/bash
# One-time setup of Haru-4B on an Apple-silicon Mac, under $OPENVOICE_WORK/haru-runtime (default ~/openvoice-work).
#   haru-client/   venv with the authors' web demo (haru) and MLX runtime (haru_mlx)  -> serve_haru_mlx_web.py (recommended)
#   pkgs/          private vLLM-Omni copy + T15 runner patch + Haru plugin           -> serve_haru.sh (gateway /v1/converse path)
set -euo pipefail
W=${OPENVOICE_WORK:-$HOME/openvoice-work}; R=$W/haru-runtime; here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$R" && cd "$R"
[ -d src/.git ] || { git init -q src && git -C src fetch -q --depth 1 https://github.com/higurashi-ai/Haru.git 7fe6b7665f8bf035998f401f8cb779fbe53f2751 && git -C src checkout -q FETCH_HEAD; }
[ -x "$W/haru-client/bin/python" ] || uv venv -q -p 3.12 "$W/haru-client"
uv pip install -q -p "$W/haru-client/bin/python" -e src/haru -e src/haru_mlx
# Default voices (made with our local Qwen3-TTS) so the web page needs no upload: assets/voices/<language>.flac.
mkdir -p src/haru/haru/assets/voices && cp "$here"/voices/*.flac src/haru/haru/assets/voices/
cp "$here/serve_haru_mlx_web.py" "$here/serve_haru.sh" "$R/"
# vLLM-Omni path (optional): private patched copy so the shared vllm-metal install stays untouched.
V=$W/vllm-metal/.venv-vllm-metal
if [ -x "$V/bin/python" ] && [ ! -d pkgs/vllm_omni ]; then
  SP=$("$V/bin/python" -c "import vllm_omni,os;print(os.path.dirname(os.path.dirname(vllm_omni.__file__)))" 2>/dev/null)
  mkdir -p pkgs && cp -R "$SP/vllm_omni" pkgs/ && (cd pkgs && patch -s -p1 < "$here/../t15_stage2/haru-vllm-omni-034.patch")
  cp "$here/../t15_stage2/haru-mps.yaml" "$R/"
  uv pip install -q --python "$V/bin/python" --no-deps --target pkgs src/haru src/haru_vllm
fi
"$W/haru-client/bin/hf" download higurashi-ai/Haru-4B --revision 8d6e83bcd3701a76fc27a764965665da1df7da78 >/dev/null
echo "Haru ready. Web demo: $W/haru-client/bin/python $R/serve_haru_mlx_web.py --port 8998"
