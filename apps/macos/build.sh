#!/bin/bash
# Build OpenVoice.app into apps/macos/build. Ad-hoc signed: macOS asks for Microphone and Accessibility again after each rebuild.
set -euo pipefail
cd "$(dirname "$0")"
app=build/OpenVoice.app
rm -rf "$app" && mkdir -p "$app/Contents/MacOS"
cp Info.plist "$app/Contents/Info.plist"
xcrun swiftc -O -target "$(uname -m)-apple-macos14.0" Sources/*.swift -o "$app/Contents/MacOS/OpenVoice"
codesign --force --sign - --identifier org.openvoice.mac "$app"
"$app/Contents/MacOS/OpenVoice" --self-test
echo "built $app"
