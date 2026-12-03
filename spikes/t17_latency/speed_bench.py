"""Dictate the T3 clips through the gateway at each speed: latency (polish) and accuracy (transcribe hyps)."""
import json, statistics, sys, time, urllib.request, uuid
from pathlib import Path
man = Path(sys.argv[1]); out = Path(sys.argv[2])
rows = [json.loads(l) for l in man.open()]
def dictate(wav, opts):
    b = uuid.uuid4().hex
    body = (f'--{b}\r\nContent-Disposition: form-data; name="options"\r\n\r\n{json.dumps(opts)}\r\n--{b}\r\n'
            f'Content-Disposition: form-data; name="audio"; filename="a.wav"\r\nContent-Type: audio/wav\r\n\r\n').encode() + wav + f"\r\n--{b}--\r\n".encode()
    t = time.perf_counter()
    j = json.loads(urllib.request.urlopen(urllib.request.Request("http://127.0.0.1:8765/v1/dictate", body, {"Content-Type": f"multipart/form-data; boundary={b}"}), timeout=120).read())
    return round((time.perf_counter() - t) * 1000), j
for speed in ("accurate", "fast", "accurate", "fast"):
    lat, asr, hyps = [], [], []
    for i, r in enumerate(rows):
        wav = (man.parent.parent / r["path"]).read_bytes()
        ms, j = dictate(wav, {"mode": "polish", "speed": speed})
        if i: lat.append(ms); asr.append(j["timings_ms"]["asr"])
        hyps.append({"id": r["id"], "hyp": j["raw"]})
    (out / f"{speed}.jsonl").write_text("".join(json.dumps(h, ensure_ascii=False) + "\n" for h in hyps))
    q = statistics.quantiles(lat, n=10)
    print(speed, {"median_ms": statistics.median(lat), "p90_ms": round(q[8]), "asr_median": statistics.median(asr)})
