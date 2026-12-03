"""Create a new, private enrolment file from consenting speakers' 16 kHz PCM WAVs."""

import argparse
import json
import os
import wave
from pathlib import Path

import numpy as np

from host.sessions.speakers import MODEL_ID, load_embedder, unit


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
        if len(audio) < 320000:
            parser.error("Supply ten seconds of single-speaker speech")
        vectors = [embed(audio[i : i + 80000]) for i in range(0, len(audio), 80000)]
        voices[name] = unit(np.mean(vectors, axis=0)).tolist()
    # Publish a complete owner-only file without replacing an existing store.
    import tempfile

    with tempfile.NamedTemporaryFile(dir=args.output.parent) as tmp:
        tmp.write(json.dumps({"model": MODEL_ID, "voices": voices}).encode())
        tmp.flush()
        os.link(tmp.name, args.output)


if __name__ == "__main__":
    main()
