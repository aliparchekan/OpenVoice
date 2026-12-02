# OpenVoice for macOS (MVP)

Hold **right Option**, speak, release. The recording goes to the OpenVoice gateway (`POST /v1/dictate`, see `docs/contract.md`), and the returned text is inserted at the cursor of the app you were in.

- Swift + AppKit menu-bar app (no Dock icon), chosen in T6. Four files in `Sources/`.
- Records 16 kHz mono PCM16 in memory only. The AVAudioEngine tap pattern comes from the eye-voice helper.
- **Insertion:** by default it pastes through the clipboard and puts your clipboard back afterwards, which works with input methods. Typing (Unicode key events, 20 UTF-16 units per event) is the alternative; switch in the menu.
- **Never loses speech:** if the gateway fails, the recording is kept and the menu's *Retry last recording* sends it again.
- **Never types into the wrong app:** if the frontmost app changed while transcribing, the text goes to the clipboard instead.

## Build and run

```bash
apps/macos/build.sh                 # builds build/OpenVoice.app and runs the self-test
open apps/macos/build/OpenVoice.app
defaults write org.openvoice.mac gatewayURL http://127.0.0.1:8765   # default
defaults write org.openvoice.mac insertMode paste                   # or: type
```

On first use, macOS asks for **Microphone** and **Accessibility** (System Settings › Privacy & Security). The build is ad-hoc signed, so macOS treats every rebuild as a new app and asks again. A stable signing identity fixes that later.

## Test modes

```bash
OpenVoice.app/Contents/MacOS/OpenVoice --self-test                   # chunking, WAV header, multipart body
OpenVoice.app/Contents/MacOS/OpenVoice --dictate-file clip.wav       # send a file to the gateway, print the text
OpenVoice.app/Contents/MacOS/OpenVoice --insert-test paste "text"    # focus an editor within 3 s; needs Accessibility
```

Run the gateway as `docs/results/T7.md` describes (default `http://127.0.0.1:8765`).
