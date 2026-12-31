#!/usr/bin/env bash
# Checks a release disk image from release.sh:
#   ./scripts/release-verify.sh <dmg> [version]
# The app and an Applications link are on it; the app is OpenVoice for
# Apple silicon, a menu bar app that asks for the microphone, at the version
# given; its signature is valid; a Developer ID build has the hardened
# runtime, and its disk image is notarized.
#
# OPENVOICE_SIGN_CERT_SHA256: the SHA-256 of the certificate the app must be
# signed with (signing/release-cert.sha256 for a release). The designated
# requirement must then name that certificate, not a hash of the binary.
set -euo pipefail

DMG="$1"
WANT="${2:-}"
fail() { echo "release-verify: $*" >&2; exit 1; }

MOUNT="$(mktemp -d)"
hdiutil attach -quiet -nobrowse -readonly -mountpoint "$MOUNT" "$DMG"
trap 'hdiutil detach -quiet "$MOUNT"; rmdir "$MOUNT"' EXIT

APP="$MOUNT/OpenVoice.app"
[ -d "$APP" ] || fail "no OpenVoice.app on the disk image"
[ "$(readlink "$MOUNT/Applications")" = /Applications ] || fail "no Applications link"

plist() { /usr/libexec/PlistBuddy -c "Print :$1" "$APP/Contents/Info.plist" 2>/dev/null; }
[ "$(plist CFBundleIdentifier)" = dev.openvoice.app ] || fail "bundle ID is not dev.openvoice.app"
VERSION="$(plist CFBundleShortVersionString)"
[ -z "$WANT" ] || [ "$VERSION" = "$WANT" ] || fail "version $VERSION, expected $WANT"
[ "$(plist LSUIElement)" = true ] || fail "not a menu bar app (LSUIElement)"
[ -n "$(plist NSMicrophoneUsageDescription)" ] || fail "no NSMicrophoneUsageDescription"
lipo -archs "$APP/Contents/MacOS/OpenVoice" | grep -qw arm64 || fail "not built for arm64"

HOST="$APP/Contents/Resources/host"
PYTHONPATH="$HOST/site-packages:$HOST/src" "$HOST/python/bin/python3" -s -c "import host.sessions.app" 2>/dev/null \
    || fail "the bundled host doesn't start"
"$HOST/python/bin/python3" -I -c "import computer_use, computer_use_mcp.preview" 2>/dev/null \
    || fail "the bundled computer-use engine doesn't load"
# Its helper app still has its maker's signature: macOS ties the user's permissions to it, team included.
HELPER="$(find "$HOST/python" -name 'Jiuwen CUA.app' -print -quit)"
[ -n "$HELPER" ] || fail "no computer-use helper app"
codesign --verify --strict -R '=identifier "com.openjiuwen.cua" and anchor apple generic and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = "66U7289465"' "$HELPER" 2>/dev/null \
    || fail "the computer-use helper app isn't signed with its maker's Developer ID"
PYTHONPATH="$APP/Contents/Resources/runtime/site-packages" "$HOST/python/bin/python3" -s -c \
    "from vllm.platforms import current_platform as p; assert 'metal' in type(p).__name__.lower()" 2>/dev/null \
    || fail "the bundled vllm-metal doesn't load"
PYTHONPATH="$APP/Contents/Resources/runtime/site-packages" "$HOST/python/bin/python3" -s -c \
    "from mlx_audio.stt.utils import load_model
from transformers.models import auto, qwen2, qwen3, qwen3_asr, whisper; import mlx_vlm, mlx_lm.models.qwen3" 2>/dev/null \
    || fail "the bundled runtime is missing a model's code"

# The Rust host (#318), beside the Python one: built for Apple silicon, and it
# starts. With no model servers configured it serves only discovery.
RUST_HOST="$APP/Contents/Resources/rust-host/openvoice-host"
[ -x "$RUST_HOST" ] || fail "no Rust host in the app"
lipo -archs "$RUST_HOST" | grep -qw arm64 || fail "the Rust host is not built for arm64"
RUST_LOG="$(mktemp)"
env -i OPENVOICE_PORT=0 "$RUST_HOST" 2>"$RUST_LOG" >/dev/null &
RUST_PID=$!
for _ in $(seq 50); do
    grep -q "listening on 127.0.0.1:" "$RUST_LOG" && break
    sleep 0.1
done
STARTED="$(grep -c "listening on 127.0.0.1:" "$RUST_LOG" || true)"
kill "$RUST_PID" 2>/dev/null || true
wait "$RUST_PID" 2>/dev/null || true
rm -f "$RUST_LOG"
[ "$STARTED" = 1 ] || fail "the bundled Rust host doesn't start"

codesign --verify --deep --strict "$APP" || fail "the signature is not valid"
INFO="$(codesign -dvv "$APP" 2>&1)"
grep -q "^Identifier=dev.openvoice.app$" <<<"$INFO" || fail "the signature's identifier is not dev.openvoice.app"
if [ -n "${OPENVOICE_SIGN_CERT_SHA256:-}" ]; then
    CERTS="$(mktemp -d)"
    codesign -d --extract-certificates="$CERTS/cert" "$APP" 2>/dev/null || true
    [ -f "$CERTS/cert0" ] || fail "the app is not signed with a certificate (ad hoc?)"
    LEAF="$(shasum -a 256 < "$CERTS/cert0" | cut -d' ' -f1)"
    LEAF1="$(shasum -a 1 < "$CERTS/cert0" | cut -d' ' -f1)"
    rm -rf "$CERTS"
    [ "$LEAF" = "$(tr 'A-F' 'a-f' <<<"$OPENVOICE_SIGN_CERT_SHA256")" ] \
        || fail "signed with certificate $LEAF, expected $OPENVOICE_SIGN_CERT_SHA256"
    # Exactly the bundle ID and this certificate: a cdhash term would tie grants to the binary again.
    REQ="$(codesign -d -r- "$APP" 2>&1 | grep '^designated => ' || true)"
    [ "$REQ" = "designated => identifier \"dev.openvoice.app\" and certificate leaf = H\"$LEAF1\"" ] \
        || fail "the designated requirement isn't the bundle ID and the pinned certificate: $REQ"
fi
if grep -q "^Authority=Developer ID Application" <<<"$INFO"; then
    grep -q "flags=.*runtime" <<<"$INFO" || fail "a Developer ID build without the hardened runtime"
    xcrun stapler validate -q "$DMG" || fail "the disk image is not notarized"
fi

echo "release-verify: OpenVoice $VERSION OK ($(grep '^Authority=' <<<"$INFO" | head -1 || echo ad hoc))"
