#!/usr/bin/env bash
# Puts the Rust host (host/macos-rust, #318), the default, into an app
# bundle, beside the Python host, which stays the way back:
#   ./scripts/bundle-rust-host.sh <OpenVoice.app>
# Contents/Resources/rust-host/openvoice-host is a release build for Apple
# silicon. sign-app.sh signs it with the rest of Resources.
set -euo pipefail

cd "$(dirname "$0")/.."
APP="$1"
MANIFEST="../../host/macos-rust/Cargo.toml"
TARGET=aarch64-apple-darwin

if ! command -v cargo >/dev/null; then
    echo "error: bundling the Rust host needs Rust: https://rustup.rs" >&2
    exit 1
fi
if command -v rustup >/dev/null; then
    rustup target add "$TARGET" >/dev/null
fi

echo "==> Rust host ($TARGET, release)"
# Its own target folder, so a debug build of the host for its tests stays.
cargo build --locked --release --manifest-path "$MANIFEST" --target "$TARGET" \
    --target-dir .build/rust-host
BINARY=".build/rust-host/$TARGET/release/openvoice-macos-experiment"

DEST="$APP/Contents/Resources/rust-host"
rm -rf "$DEST"
mkdir -p "$DEST"
cp "$BINARY" "$DEST/openvoice-host"
# Local symbols only, as trim-bundle.sh does for the runtime: the signature
# comes after.
strip -x "$DEST/openvoice-host"
echo "    $(du -h "$DEST/openvoice-host" | cut -f1) $DEST/openvoice-host"
