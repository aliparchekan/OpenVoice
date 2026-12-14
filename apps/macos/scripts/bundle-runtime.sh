#!/usr/bin/env bash
# Puts the model runtime, vllm-metal, into an app bundle that already has
# the host (bundle-host.sh), so the app can run the model servers itself
# (#142):
#   ./scripts/bundle-runtime.sh <OpenVoice.app>
# Contents/Resources/runtime/site-packages gets vLLM's macOS wheel and
# vllm-metal's release wheel, at the versions below and checked against
# their SHA-256, and what they need, as released before RESOLVED_BEFORE, so
# a rebuild resolves the same way.
# They run on the host's Python:
#   python3 -s -m vllm.entrypoints.cli.main serve …
# with PYTHONPATH=runtime/site-packages, as host/workers/start_local.sh does
# with its own vllm-metal. Trimmed by trim-bundle.sh to about 1.4 GB;
# cached in .build/runtime-cache.
set -euo pipefail

cd "$(dirname "$0")/.."
APP="$1"
VLLM_METAL=0.34.0
VLLM=0.34.0
RESOLVED_BEFORE=2026-12-08T00:00:00Z
# Each wheel's URL and SHA-256 (the digest its GitHub release lists): the
# wheels are checked before anything installs from them.
WHEELS=(
    "https://github.com/vllm-project/vllm/releases/download/v$VLLM/vllm-$VLLM+cpu-cp38-abi3-macosx_11_0_arm64.whl"
    cd0abe2a9d698bc0bef36ac9aa38da34307c53572ddee60ca35faef280af99d2
    "https://github.com/vllm-project/vllm-metal/releases/download/v$VLLM_METAL/vllm_metal-$VLLM_METAL-cp312-cp312-macosx_15_0_arm64.whl"
    27141e0134e92358b494b3609df3a3f4be611852a9201b34ad7dbc0cbad8029f
)

PYTHON="$APP/Contents/Resources/host/python/bin/python3"
if [ ! -x "$PYTHON" ]; then
    echo "error: $APP has no host Python: run scripts/bundle-host.sh first." >&2
    exit 1
fi

KEY="$( (echo "$VLLM $VLLM_METAL $RESOLVED_BEFORE ${WHEELS[*]}"; cat scripts/trim-bundle.sh) | shasum -a 256 | cut -c1-16)"
CACHE=".build/runtime-cache/$KEY"
if [ ! -d "$CACHE" ]; then
    echo "==> vllm-metal $VLLM_METAL (about 1.4 GB, once)"
    rm -rf .build/runtime-cache
    WORK=".build/runtime-cache/work"
    mkdir -p "$WORK/wheels"
    FILES=()
    for ((i = 0; i < ${#WHEELS[@]}; i += 2)); do
        url="${WHEELS[i]}" sha="${WHEELS[i + 1]}"
        file="$WORK/wheels/${url##*/}"
        curl -fsSL --retry 3 -o "$file" "${url//+/%2B}"
        echo "$sha  $file" | shasum -a 256 -c --status \
            || { echo "error: ${url##*/} doesn't match its SHA-256" >&2; exit 1; }
        FILES+=("$file")
    done
    uv pip install --quiet --python "$PYTHON" --target "$WORK/site-packages" \
        --exclude-newer "$RESOLVED_BEFORE" "${FILES[@]}"
    rm -rf "$WORK/wheels"
    # The signed bundle is read-only: compile now, or every start compiles.
    PYTHON="$PYTHON" scripts/trim-bundle.sh runtime "$WORK/site-packages"
    mv "$WORK" "$CACHE"
fi

DEST="$APP/Contents/Resources/runtime"
rm -rf "$DEST"
mkdir -p "$DEST"
cp -R "$CACHE/site-packages" "$DEST/"

# It loads: vLLM finds the Metal platform vllm-metal registers.
PYTHONPATH="$DEST/site-packages" "$PYTHON" -s -c \
    "from vllm.platforms import current_platform as p; assert 'metal' in type(p).__name__.lower(), p" 2>/dev/null \
    || { echo "error: vLLM in the bundle doesn't find vllm-metal's platform" >&2; exit 1; }
# And the speech worker's model loader (host/workers/mlx_asr.py).
PYTHONPATH="$DEST/site-packages" "$PYTHON" -s -c "from mlx_audio.stt.utils import load_model" 2>/dev/null \
    || { echo "error: mlx-audio in the bundle doesn't load" >&2; exit 1; }
# And the model code the servers load, which trim-bundle.sh's keep_dirs must keep:
# a folder a newer release renames fails the build here, not the user's launch.
PYTHONPATH="$DEST/site-packages" "$PYTHON" -s -c \
    "from transformers.models import auto, qwen2, qwen3, qwen3_asr, whisper; import mlx_vlm, mlx_lm.models.qwen3" 2>/dev/null \
    || { echo "error: a model's code is missing from the bundle (trim-bundle.sh's keep_dirs?)" >&2; exit 1; }
du -sh "$DEST" | sed 's/^/==> runtime bundled: /'
