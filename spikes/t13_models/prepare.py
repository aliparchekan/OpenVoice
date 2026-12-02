"""Materialize the pinned ASCEND test shard for T1's manifest convention."""
import argparse
import hashlib
import io
import json
import random
import subprocess
import tempfile
import wave
from pathlib import Path

import pyarrow.parquet as pq

SOURCE = "https://huggingface.co/datasets/CAiRE/ASCEND/resolve/737e9800ae31be9932ba8464c80366559bd28424/main/test-00000-of-00001.parquet"
SHA = "a4c81d2b5ed6124f052089a695972808c16e0ce0c365ec9773c5d1a8fcf043a7"
# Disjoint from T3. Annotated before recognition; every name run gets the same vocabulary.
NAMES = {
    48: ["technology consulting"], 81: ["python"], 229: ["computer engineering"],
    232: ["computer engineering"], 259: ["Hong Kong"], 383: ["Hong Kong", "Singapore"],
    391: ["American University", "Hong Kong", "Singapore"], 409: ["software"],
    417: ["robotics", "language application"], 623: ["basketball", "badminton"],
    773: ["Hong Kong", "US", "Australia"], 798: ["Hong Kong"], 816: ["hong kong"],
    1035: ["self driving"], 1040: ["系统漏洞"], 1084: ["iphone"], 1129: ["data set"],
    1142: ["computer language", "problem language"], 1254: ["香港", "privacy"],
    1301: ["technology", "privacy"]}


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("shard", type=Path, help="downloaded if absent")
    p.add_argument("root", type=Path)
    args = p.parse_args()
    if not args.shard.exists():
        with tempfile.TemporaryDirectory(dir=args.shard.parent) as staging:
            download = Path(staging) / "test.parquet"
            subprocess.run(["curl", "-fLsS", "--retry", "3", SOURCE, "-o", download], check=True)
            with download.open("rb") as source:
                if hashlib.file_digest(source, "sha256").hexdigest() != SHA:
                    raise ValueError("Downloaded ASCEND shard checksum mismatch")
            download.rename(args.shard)
    with args.shard.open("rb") as source:
        if hashlib.file_digest(source, "sha256").hexdigest() != SHA:
            raise ValueError("ASCEND shard checksum mismatch")
    rows = pq.read_table(args.shard).to_pylist()
    original = [int(json.loads(line)["id"].split("-")[-1]) for line in
                (Path(__file__).resolve().parents[2]/"eval/manifest.jsonl").read_text().splitlines()]
    rng = random.Random(1313)
    chosen = list(original)
    for language in ("en", "zh", "mixed"):
        pool = [i for i, r in enumerate(rows) if i not in original and i not in NAMES
                and r["language"] == language and 1 <= r["duration"] <= 12
                and "[" not in r["transcription"] and r["transcription"].strip()]
        chosen.extend(rng.sample(pool, 90))
    rng.shuffle(chosen)
    chosen.extend(NAMES)
    assert len(set(chosen)) == len(chosen) == 320
    directory = args.root / "eval"
    clips = directory / "clips"
    clips.mkdir(parents=True, exist_ok=True)
    with (directory / "manifest.jsonl").open("w") as out:
        for i in chosen:
            r = rows[i]
            key = "ascend-test-" + r["id"]
            data = r["audio"]["bytes"]
            assert len(data) < 1_000_000 and all(t.casefold() in r["transcription"].casefold() for t in NAMES.get(i, []))
            with wave.open(io.BytesIO(data)) as w:
                assert (w.getframerate(), w.getsampwidth(), w.getnchannels()) == (16000, 2, 1)
                duration = w.getnframes()/16000
            target = clips / (key + ".wav")
            target.write_bytes(data)
            record = dict(id=key, path=str(target.relative_to(args.root)), ref=r["transcription"],
                          language=r["language"], seconds=duration, terms=NAMES.get(i, []),
                          subset="names" if i in NAMES else "core", source=SOURCE,
                          source_file=r["audio"]["path"], license="CC-BY-SA-4.0")
            print(json.dumps(record, ensure_ascii=False), file=out)


if __name__ == "__main__":
    main()
