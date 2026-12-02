"""Paired fixed-vocabulary trial on the separate 20 names/jargon utterances."""
import argparse
import json
import time
from pathlib import Path

import httpx

p = argparse.ArgumentParser(description=__doc__)
p.add_argument("manifest", type=Path)
p.add_argument("model")
p.add_argument("base")
p.add_argument("out", type=Path)
a = p.parse_args()
rows = [r for r in map(json.loads, a.manifest.read_text().splitlines()) if r["subset"] == "names"]
terms = sorted({t.casefold() for r in rows for t in r["terms"]})
assert len(rows) == 20
with httpx.Client(timeout=90) as client, a.out.open("w") as out:
    for r in rows:
        audio = (a.manifest.parent.parent / r["path"]).read_bytes()
        start = time.perf_counter()
        response = client.post(a.base + "/v1/audio/transcriptions",
                               data={"model": a.model, "prompt": ", ".join(terms)},
                               files={"file": ("a.wav", audio, "audio/wav")})
        response.raise_for_status()
        text = response.json()["text"].split("<asr_text>")[-1].strip()
        print(json.dumps(dict(id=r["id"], hyp=text, ms=round(1000*(time.perf_counter()-start)), error=None),
                         ensure_ascii=False), file=out)
