#!/usr/bin/env bash
# Signs OpenVoice.app, code in Resources first, then the app:
#   ./scripts/sign-app.sh <app> [identity]
# The identity is a certificate's name or SHA-1; ad hoc ("-") without one.
# OPENVOICE_HARDENED=1 adds the hardened runtime, a secure timestamp and the
# entitlements (a Developer ID build for notarizing).
# OPENVOICE_SIGN_KEYCHAIN: the keychain to find the identity in, instead of
# the search list (the release workflow's temporary keychain).
set -euo pipefail

APP="$1"
IDENTITY="${2:--}"
BUNDLE_ID="dev.openvoice.app"
ENTITLEMENTS="$(cd "$(dirname "$0")" && pwd)/OpenVoice.entitlements"

# macOS keeps permission grants per signature. --identifier pins the
# signature's identifier to the bundle ID; without it codesign can fall back
# to a hash of the binary, and every rebuild then looks like a new app. With
# ad-hoc signing ("-") grants still reset on each rebuild; a code-signing
# certificate keeps them.
SIGN=(--force --sign "$IDENTITY")
if [ -n "${OPENVOICE_SIGN_KEYCHAIN:-}" ]; then
    SIGN+=(--keychain "$OPENVOICE_SIGN_KEYCHAIN")
fi
if [ "${OPENVOICE_HARDENED:-0}" = 1 ]; then
    SIGN+=(--options runtime --timestamp)
fi
echo "==> codesign --sign \"$IDENTITY\" --identifier $BUNDLE_ID"
# Code in Resources (the host's Python and its libraries) first: a signature
# covers the files inside it, and codesign --deep doesn't reach Resources.
# An app in there (the computer-use helper) keeps its maker's signature, which its permissions hang on.
find "$APP/Contents/Resources" -name '*.app' -prune -o -type f \( -perm -u+x -o -name '*.so' -o -name '*.dylib' \) -print0 |
    while IFS= read -r -d '' f; do
        if file -b "$f" | grep -q Mach-O; then
            # Quiet on success ("replacing existing signature" for each file); the reason on failure.
            out="$(codesign "${SIGN[@]}" "$f" 2>&1)" || { echo "codesign failed on $f: $out" >&2; exit 1; }
        fi
    done
if [ "${OPENVOICE_HARDENED:-0}" = 1 ]; then
    SIGN+=(--entitlements "$ENTITLEMENTS")
fi
codesign "${SIGN[@]}" --identifier "$BUNDLE_ID" "$APP"
