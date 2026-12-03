"""Create a new, private enrolment file from consenting speakers' 16 kHz PCM WAVs."""

import argparse
import json
import os
import wave
from pathlib import Path

from host.sessions.speakers import MODEL_ID, enrol_vector, load_embedder


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("samples", nargs="+", metavar="NAME=FILE.wav")
    args = parser.parse_args()
    embed = load_embedder()
    voices = {}
    for item in args.samples:
        name, path = item.split("=", 1)
        if not name.strip() or name in voices:
            parser.error("Each name must be nonempty and unique")
        with wave.open(path, "rb") as w:
            if (w.getframerate(), w.getnchannels(), w.getsampwidth()) != (16000, 1, 2):
                parser.error("Supply a mono 16 kHz PCM16 WAV")
            audio = w.readframes(160000)
        try:
            voices[name] = enrol_vector(embed, audio).tolist()
        except ValueError as exc:
            parser.error(str(exc))
    # Publish a complete owner-only file without replacing an existing store.
    import tempfile

    with tempfile.NamedTemporaryFile(dir=args.output.parent) as tmp:
        tmp.write(json.dumps({"model": MODEL_ID, "voices": voices}).encode())
        tmp.flush()
        os.link(tmp.name, args.output)


if __name__ == "__main__":
    main()
