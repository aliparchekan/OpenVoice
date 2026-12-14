#!/usr/bin/env bash
# Takes out of the bundled runtime or host what the app never uses, then
# compiles what's left (#200):
#   ./scripts/trim-bundle.sh runtime <site-packages>
#   ./scripts/trim-bundle.sh host <host dir with python/ and site-packages/>
# Each removal was checked by importing every module the model servers and
# the host load, and by running a torch, mlx and numba computation, audio
# loading and the tokenizer. The .pyc use unchecked hashes: copying the
# bundle (cp -R, the DMG) changes the files' times, which made Python ignore
# timestamp-checked .pyc and recompile everything at every start.
set -euo pipefail

KIND="$1"
DIR="$2"

tests() { find "$@" -type d \( -name tests -o -name test \) -prune -exec rm -rf {} +; }
# Local symbols only, one file at a time: given several, strip stops at the first it can't handle. The
# .dSYM debug bundles go first: their DWARF files are named like the library and strip fails on them.
# strip can't update a plain ad hoc signature (torch's libtorch_cpu has one), and macOS kills a process
# that loads a library whose signature is invalid, so each is re-signed ad hoc at once for the import
# checks that follow; build-app.sh signs them properly later.
strip_binaries() {
    find "$@" -type d -name '*.dSYM' -prune -exec rm -rf {} +
    find "$@" -type f \( -name '*.so' -o -name '*.dylib' \) -exec sh -c \
        'for f; do strip -x "$f" 2>/dev/null && codesign -f -s - "$f" 2>/dev/null || { echo "error: could not strip and sign $f" >&2; exit 1; }; done' _ {} +
}
# Removes the subfolders of a folder but for those named; its files stay.
keep_dirs() {
    local dir="$1" keep=" __pycache__ ${*:2} " m
    for m in "$dir"/*/; do
        m="${m%/}"
        case "$keep" in *" ${m##*/} "*) ;; *) rm -rf "$m" ;; esac
    done
}
# compileall exits non-zero for any file it can't compile (some packages ship such files), so check it made some.
compiled() { [ -n "$(find "$@" -name '*.pyc' -print -quit)" ] || { echo "error: nothing compiled in $*" >&2; exit 1; }; }

case "$KIND" in
runtime)
    PYTHON="${PYTHON:?set PYTHON to the host Python}"
    # Callers pass paths relative to apps/macos: make it absolute before changing directory.
    PYTHON="$(cd "$(dirname "$PYTHON")" && pwd)/$(basename "$PYTHON")"
    [ -x "$PYTHON" ] || { echo "error: no Python at $PYTHON" >&2; exit 1; }
    cd "$DIR"
    # Installed as dependencies, never imported by the servers. (mlx_audio stays: the speech worker, mlx_asr.py, uses it.)
    rm -rf sklearn scikit_learn-*.dist-info anthropic anthropic-*.dist-info \
        pyarrow pyarrow-*.dist-info pandas pandas-*.dist-info datasets datasets-*.dist-info \
        narwhals narwhals-*.dist-info sentry_sdk sentry_sdk-*.dist-info bin \
        pycountry/locales torch/bin/protoc torch/bin/protoc-* mlx/include tvm_ffi/include numpy/_core/include
    # vLLM's Rust front end, used only when VLLM_RUST_FRONTEND_PATH is set, and Mistral's tokenizer
    # files: the Qwen models load mistral_common's protocol code, never its data.
    rm -rf vllm/vllm-rs mistral_common/data
    # numba, and llvmlite under it: only librosa imports numba, and only vllm-metal's load_audio imports
    # librosa, for audio given as a file path (its Whisper path). Uploads to /v1/audio/transcriptions are
    # decoded by vLLM itself, and mlx-audio's speech models (mlx_asr.py) don't import either.
    rm -rf numba numba-*.dist-info llvmlite llvmlite-*.dist-info
    # transformers' and mlx_vlm's model folders, but for the ones the servers load: Qwen's, and those
    # vLLM and vllm-metal import at start-up. A model added to the app may need its folder here.
    keep_dirs transformers/models auto audioflamingo3 deepseek_v2 deepseek_v3 deepseek_v4 encoder_decoder exaone4 \
        qwen2 qwen2_5_omni qwen2_5_vl qwen2_audio qwen2_vl qwen3 qwen3_asr qwen3_omni_moe whisper
    keep_dirs mlx_vlm/models embedding_gemma2 gemma4 lfm2 lfm3 qwen3_5 qwen3_vl xlm_roberta
    tests .
    strip_binaries .
    "$PYTHON" -m compileall -q -j 0 --invalidation-mode unchecked-hash . >/dev/null 2>&1 || true
    compiled .
    ;;
host)
    cd "$DIR"
    rm -rf python/lib/python3*/site-packages/pip python/lib/python3*/site-packages/pip-*.dist-info \
        site-packages/onnxruntime/transformers site-packages/onnxruntime/quantization site-packages/onnxruntime/tools
    tests site-packages python/lib
    strip_binaries site-packages python
    python/bin/python3 -m compileall -q -j 0 --invalidation-mode unchecked-hash site-packages python/lib >/dev/null || true
    compiled site-packages python/lib
    ;;
*)
    echo "usage: $0 runtime|host <dir>" >&2
    exit 2
    ;;
esac
