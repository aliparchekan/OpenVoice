#!/usr/bin/env bash
# Puts the host into an app bundle, so the app can run it without anything
# installed (#142):
#   ./scripts/bundle-host.sh <OpenVoice.app>
# Contents/Resources/host/ gets a standalone CPython (python/, from uv's
# python-build-standalone builds), host/requirements.txt (site-packages/)
# and the host's sources that git tracks, without tests (src/host/), all
# compiled to .pyc: the bundle is read-only once signed. The app runs it as
#   python/bin/python3 -s -m host.sessions, PYTHONPATH=site-packages:src.
# Python and its packages are cached in .build/host-cache, keyed by the
# requirements, so a rebuild doesn't download them again.
set -euo pipefail

cd "$(dirname "$0")/.."
APP="$1"
ROOT="../.."
PYTHON_VERSION=3.12

if ! command -v uv >/dev/null; then
    echo "error: bundling the host needs uv: https://docs.astral.sh/uv/" >&2
    exit 1
fi

KEY="$( (echo "$PYTHON_VERSION"; cat "$ROOT/host/requirements.txt" scripts/trim-bundle.sh) | shasum -a 256 | cut -c1-16)"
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
du -sh "$DEST" | sed 's/^/==> host bundled: /'
