#!/usr/bin/env bash
# Run with the vLLM-Omni Python environment active.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
checkout=$(mktemp -d)
trap 'rm -rf "$checkout"' EXIT
rev=c82879c8d712ff97d26faee80fc2b1001ae18eb9
git -C "$checkout" init -q
git -C "$checkout" remote add origin https://github.com/vllm-project/vllm-omni.git
git -C "$checkout" sparse-checkout set examples/online_serving/realtime_web
git -C "$checkout" fetch -q --depth 1 --filter=blob:none origin "$rev"
git -C "$checkout" checkout -q --detach FETCH_HEAD
cd "$checkout/examples/online_serving/realtime_web"
patch -s -p1 < "$here/duplex-page.patch"
python -c "from server import main; main(default_profile='minicpm-native')" --host 127.0.0.1 --port "${1:-18317}"
