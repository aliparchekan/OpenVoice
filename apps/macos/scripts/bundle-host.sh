#!/usr/bin/env bash
# Puts the host into an app bundle, so the app can run it without anything
# installed (#142):
#   ./scripts/bundle-host.sh <OpenVoice.app>
# Contents/Resources/host/ gets a standalone CPython (python/, from uv's
# python-build-standalone builds), host/requirements.txt (site-packages/)
# and the host's sources that git tracks, without tests (src/host/), all
# compiled to .pyc: the bundle is read-only once signed. The computer-use
# engine (Labs, docs/subsystems/computer-use.md) goes into that Python's own
# site-packages: the host starts it with -I, which ignores PYTHONPATH.
# The app runs the host as
#   python/bin/python3 -s -m host.sessions, PYTHONPATH=site-packages:src.
# Python and its packages are cached in .build/host-cache, keyed by the
# requirements, so a rebuild doesn't download them again.
set -euo pipefail

cd "$(dirname "$0")/.."
APP="$1"
ROOT="../.."
PYTHON_VERSION=3.12
# The engine's release wheel, with the SHA-256 its GitHub release lists, and what it needs, for this Python on Apple silicon.
ENGINE="openjiuwen-computeruse @ https://github.com/openJiuwen-ai/computer-use/releases/download/v0.1.1-beta.1/openjiuwen_computeruse-0.1.1b1-cp311-abi3-macosx_14_0_arm64.whl --hash=sha256:5ddf499c0b35b035c008028de4089a21ef9e15309d495551fc937a75e589028f
pillow==12.3.0 --hash=sha256:ffd0c5368496f41b0944be820fcb7a838aa6e623d250b01acf2643939c3f99d7
regex==2026.12.32 --hash=sha256:a38f1c4445c2920a20ebec55562eb4e23bc817ad0e3d3ae7f72480fea5b48c5f"

if ! command -v uv >/dev/null; then
    echo "error: bundling the host needs uv: https://docs.astral.sh/uv/" >&2
    exit 1
fi

KEY="$( (echo "$PYTHON_VERSION $ENGINE"; cat "$ROOT/host/requirements.txt" scripts/trim-bundle.sh) | shasum -a 256 | cut -c1-16)"
CACHE=".build/host-cache/$KEY"
if [ ! -d "$CACHE" ]; then
    echo "==> Python $PYTHON_VERSION and the host's packages"
    rm -rf .build/host-cache
    WORK=".build/host-cache/work"
    mkdir -p "$WORK"
    uv python install --quiet --no-bin --install-dir "$WORK/pythons" "$PYTHON_VERSION"
    # The installed Python's directory; newer uv also links its minor version (cpython-3.12-…) to it.
    PYDIR="$(find "$WORK/pythons" -mindepth 1 -maxdepth 1 -type d -name 'cpython-*')"
    [ "$(printf '%s\n' "$PYDIR" | grep -c .)" = 1 ] || { echo "error: expected one Python in $WORK/pythons" >&2; exit 1; }
    mv "$PYDIR" "$WORK/python"
    uv pip install --quiet --python "$WORK/python/bin/python3" --target "$WORK/site-packages" \
        -r "$ROOT/host/requirements.txt"
    uv pip install --quiet --python "$WORK/python/bin/python3" --break-system-packages \
        --require-hashes -r - <<<"$ENGINE"
    # Nothing in the app installs packages or builds Tk windows.
    rm -rf "$WORK"/python/lib/python3*/{ensurepip,idlelib,tkinter,turtledemo,test} "$WORK"/python/include \
        "$WORK"/python/lib/{tcl,tk,itcl,thread,libtcl,libtk}*
    scripts/trim-bundle.sh host "$WORK"
    mv "$WORK" "$CACHE"
fi

DEST="$APP/Contents/Resources/host"
rm -rf "$DEST"
mkdir -p "$DEST/src"
cp -R "$CACHE/python" "$CACHE/site-packages" "$DEST/"
# Only the files git tracks, so nothing local (a .env, an mcp.json with tokens, test data) ends up in a release.
git -C "$ROOT" ls-files -z -- host ':(exclude,glob)host/**/test_*.py' ':(exclude)host/eval' \
    | rsync -a --from0 --files-from=- "$ROOT/" "$DEST/src/"
"$DEST/python/bin/python3" -m compileall -q --invalidation-mode unchecked-hash "$DEST/src" >/dev/null

# It starts: the host's modules import with the bundled packages.
PYTHONPATH="$DEST/site-packages:$DEST/src" "$DEST/python/bin/python3" -s -c "import host.sessions.app" \
    || { echo "error: the bundled host doesn't import" >&2; exit 1; }
# And the computer-use engine, as the host starts it.
"$DEST/python/bin/python3" -I -c "import computer_use, computer_use_mcp.preview" \
    || { echo "error: the bundled computer-use engine doesn't import" >&2; exit 1; }
du -sh "$DEST" | sed 's/^/==> host bundled: /'
