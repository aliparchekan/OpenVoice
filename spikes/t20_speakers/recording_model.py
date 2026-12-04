"""Measure NVIDIA's native CPU diarizer on the prepared held-out meeting WAVs (macOS)."""

import argparse
import json
import re
import subprocess
import tempfile
import time
import wave
from pathlib import Path

from .benchmark import error_times


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    parser.add_argument("cli", type=Path)
    parser.add_argument("model", type=Path)
    args = parser.parse_args()
    for line in args.manifest.read_text().splitlines():
        row = json.loads(line)
        if row["split"] != "test":
            continue
        with tempfile.TemporaryDirectory() as tmp:
            rttm = Path(tmp) / "output.rttm"
            start = time.perf_counter()
            proc = subprocess.run(
                [
                    "/usr/bin/time",
                    "-l",
                    str(args.cli),
                    "diarize",
                    row["path"],
                    "--model",
                    str(args.model),
                    "--device",
                    "cpu",
                    "--preset",
                    "v3-offline",
                    "--format",
                    "rttm",
                    "--output",
                    str(rttm),
                ],
                stderr=subprocess.PIPE,
                text=True,
            )
            wall = time.perf_counter() - start
            if proc.returncode:
                raise RuntimeError(proc.stderr)
            peak = re.search(r"(\d+)\s+maximum resident set size", proc.stderr)
            if peak is None:
                raise ValueError("macOS time did not report process RSS")
            hyp = []
            for turn in rttm.read_text().splitlines():
                fields = turn.split()
                if fields[0] != "SPEAKER" or len(fields) != 10:
                    raise ValueError(f"Invalid RTTM record: {turn!r}")
                begin, length = map(float, fields[3:5])
                hyp.append((begin, begin + length, fields[7]))
        with wave.open(row["path"]) as audio:
            duration = audio.getnframes() / audio.getframerate()
        scores = error_times(row["segments"], hyp, duration)
        print(
            json.dumps(
                dict(
                    session=row["session"],
                    duration_s=duration,
                    wall_s=wall,
                    peak_bytes=int(peak[1]),
                    **scores,
                )
            ),
            flush=True,
        )


if __name__ == "__main__":
    main()
