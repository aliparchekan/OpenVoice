"""Prepare the small T20 benchmark locally. Requires pyarrow, curl and ffmpeg.

AMI Consortium, CC BY 4.0 (AMI audio and BUTSpeechFIT word RTTM).
AliMeeting (Yu et al.) and ASCEND (Lovenia et al.), CC BY-SA 4.0.
Local derivatives retain the corresponding corpus license. See docs/results/T20.md.
"""

import argparse
import io
import json
import re
import subprocess
import tempfile
import wave
from collections import defaultdict
from pathlib import Path

import pyarrow.parquet as pq

HF = "https://huggingface.co/datasets/"
AMI = (
    HF
    + "FluidInference/ami-corpus-mirror/resolve/722d8891643e1e4dc62cfd0d198fa05a1646c3cc/sdm/"
)
RTTM = "https://raw.githubusercontent.com/BUTSpeechFIT/AMI-diarization-setup/2509d8933721023fab4def2618aabd5c28eb82e9/only_words/rttms/test/"
ALI = (
    HF + "argmaxinc/ali-meetings/resolve/67b7506f0db35d211aca5d0fae7ff946439f1bea/data/"
)
ASC = HF + "CAiRE/ASCEND/resolve/737e9800ae31be9932ba8464c80366559bd28424/main/"
RATE = 16000
BPS = RATE * 2


def fetch(base, name, cache):
    path = cache / name
    if not path.exists():
        part = path.with_suffix(".part")
        subprocess.run(
            ["curl", "-fsSL", "--retry", "3", base + name, "-o", part], check=True
        )
        part.replace(path)
    return path


def pcm(source):
    with wave.open(source, "rb") as w:
        assert (w.getframerate(), w.getnchannels(), w.getsampwidth()) == (RATE, 1, 2)
        return w.readframes(w.getnframes())


def save(path, audio):
    assert len(audio) > 0 and len(audio) % 2 == 0
    with wave.open(str(path), "wb") as w:
        w.setparams((1, 2, RATE, 0, "NONE", "not compressed"))
        w.writeframes(audio)
    return str(path)


def cut(audio, a, b):
    return audio[round(a * RATE) * 2 : round(b * RATE) * 2]


def trials(output, session, split, by_speaker):
    """Each item is (sort key, audio, source description). No item is reused."""
    manifest, scored = [], []
    for speaker, items in sorted(by_speaker.items()):
        items = iter(items)
        enrollment, sources = bytearray(), []
        while len(enrollment) < 10.2 * BPS:
            _, audio, source = next(items)
            enrollment.extend(audio)
            sources.append(source)

        def row(role, path, origin):
            return dict(
                session=session,
                split=split,
                speaker=speaker,
                role=role,
                path=path,
                source=origin,
            )

        path = save(
            output / f"{session}-{speaker}-enroll.wav", enrollment[: round(10.2 * BPS)]
        )
        manifest.append(row("enroll", path, sources))
        remaining = list(items)
        assert len(remaining) >= 4, (session, speaker, len(remaining))
        count = min(8, len(remaining))
        for i in range(count):
            key, audio, source = remaining[
                round(i * (len(remaining) - 1) / (count - 1))
            ]
            path = save(output / f"{session}-{speaker}-{i}.wav", audio)
            scored.append((key, row("test", path, source)))
    scored.sort(key=lambda pair: pair[0])
    return manifest + [r for _, r in scored]


def meeting(output, session, split, audio, segments):
    # First two-minute window on a minute grid with at least one second of overlap.
    overlaps = [
        (max(a, c), min(b, d))
        for a, b, s in segments
        for c, d, t in segments
        if s < t and a < d and b > c
    ]
    lo = next(
        i
        for i in range(0, int(len(audio) / BPS) - 119, 60)
        if any(min(end, i + 120) - max(start, i) >= 1 for start, end in overlaps)
    )
    hi = lo + 120
    assert hi <= len(audio) / BPS
    reference = [
        [round(max(lo, a) - lo, 5), round(min(hi, b) - lo, 5), s]
        for a, b, s in sorted(segments)
        if a < hi and b > lo
    ]
    assert any(
        a < d and b > c and s != t for a, b, s in reference for c, d, t in reference
    )
    recording = dict(
        session=session,
        split=split,
        source_start=lo,
        synthetic=False,
        path=save(output / f"{session}-meeting.wav", cut(audio, lo, hi)),
        segments=reference,
    )
    groups = defaultdict(list)
    for a, b, s in sorted(segments):
        # Score only annotated solo turns. Prevent the recording and live sets from intersecting.
        if a < hi and b > lo:
            continue
        cursor = a
        intervals = []
        for start, stop in sorted(
            (x, y) for x, y, t in segments if t != s and x < b and y > a
        ):
            if cursor < start:
                intervals.append((cursor, start))
            cursor = max(cursor, stop)
        if cursor < b:
            intervals.append((cursor, b))
        for start, stop in intervals:
            if stop - start >= 1.0:
                end = min(stop, start + 6)
                groups[s].append((start, cut(audio, start, end), [session, start, end]))
    assert set(groups) == {s for _, _, s in segments}
    return trials(output, session, split, groups), recording


def ascend(output, split, file):
    session = "ASCEND-" + split
    groups = defaultdict(list)
    for row in pq.read_table(file).to_pylist():
        transcript = row["transcription"]
        if (
            row["language"] != "mixed"
            or not 1.2 <= row["duration"] <= 8
            or not re.search("[a-zA-Z]", transcript)
            or not re.search("[\u4e00-\u9fff]", transcript)
        ):
            continue
        speaker = str(row["original_speaker_id"])
        name = Path(row["path"]).name
        assert f"_spk{speaker}_" in name
        groups[speaker].append(
            (row["id"], pcm(io.BytesIO(row["audio"]["bytes"])), name)
        )
    assert 2 <= len(groups) <= 4
    rows = trials(output, session, split, groups)
    turns = [row for row in rows if row["role"] == "test"]
    # Interleave speakers with a reproducible 400 ms silent pause.
    turns.sort(
        key=lambda r: (int(Path(r["path"]).stem.rsplit("-", 1)[1]), r["speaker"])
    )
    audio, segments = bytearray(), []
    for row in turns:
        start = len(audio) / BPS
        audio.extend(pcm(row["path"]))
        segments.append([start, len(audio) / BPS, row["speaker"]])
        audio.extend(bytes(round(0.4 * BPS)))
    return [r for r in rows if r["role"] == "enroll"] + turns, dict(
        session=session,
        split=split,
        synthetic=True,
        segments=segments,
        path=save(output / f"{session}-meeting.wav", audio),
    )


def prepare(output, cache):
    live, recordings = [], []
    for index, (split, ami) in enumerate([("dev", "ES2004a"), ("test", "TS3003b")]):
        ann = fetch(RTTM, ami + ".rttm", cache).read_text().splitlines()
        segments = []
        for line in ann:
            _, sid, _, start, duration, _, _, speaker, *_ = line.split()
            assert sid == ami
            segments.append(
                (float(start), round(float(start) + float(duration), 5), speaker)
            )
        audio = pcm(str(fetch(AMI, ami + ".Mix-Headset.wav", cache)))
        rows, rec = meeting(output, "AMI-" + ami, split, audio, segments)
        live.extend(rows)
        recordings.append(rec)
        shard = fetch(ALI, f"test-{index:05d}-of-00020.parquet", cache)
        table = pq.read_table(shard)
        # One full multichannel recording per shard. Avoid copying its bytes into Python.
        assert table.num_rows == 1
        blob = table["audio"][0]
        sid = Path(blob["path"].as_py()).stem
        with tempfile.TemporaryDirectory(dir=cache) as d:
            raw, mono = Path(d) / "multichannel.wav", Path(d) / "mono.wav"
            with raw.open("wb") as f:
                f.write(memoryview(blob["bytes"].as_buffer()))
            subprocess.run(
                [
                    "ffmpeg",
                    "-loglevel",
                    "error",
                    "-i",
                    raw,
                    "-af",
                    "pan=mono|c0=c0",
                    "-ar",
                    str(RATE),
                    "-c:a",
                    "pcm_s16le",
                    mono,
                ],
                check=True,
            )
            audio = pcm(str(mono))
        segments = list(
            zip(
                *(
                    table[k][0].as_py()
                    for k in ("timestamps_start", "timestamps_end", "speakers")
                ),
                strict=True,
            )
        )
        del table, blob
        rows, rec = meeting(output, "AliMeeting-" + sid, split, audio, segments)
        live.extend(rows)
        recordings.append(rec)
        official = "validation" if split == "dev" else "test"
        rows, rec = ascend(
            output, split, fetch(ASC, official + "-00000-of-00001.parquet", cache)
        )
        live.extend(rows)
        recordings.append(rec)
    dev = {r["speaker"] for r in live if r["split"] == "dev"}
    assert dev.isdisjoint({r["speaker"] for r in live if r["split"] == "test"})
    for name, data in [("manifest", live), ("recordings", recordings)]:
        (output / (name + ".jsonl")).write_text(
            "".join(json.dumps(r) + "\n" for r in data)
        )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--output", type=Path, default=Path("/tmp/t20-data"))
    p.add_argument(
        "--cache", type=Path, help="Retain downloaded source files in this directory"
    )
    args = p.parse_args()
    output = args.output.resolve()
    output.mkdir(mode=0o700, parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        cache = args.cache or Path(tmp)
        cache.mkdir(parents=True, exist_ok=True)
        prepare(output, cache)
