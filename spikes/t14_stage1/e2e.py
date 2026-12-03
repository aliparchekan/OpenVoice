"""End-to-end dictation through the gateway: POST /v1/dictate (polish) for every clip; client latency + gateway timings."""
import json, statistics, sys, time, urllib.request, uuid
from pathlib import Path
man = Path(sys.argv[1]); out = Path(sys.argv[2]); base = sys.argv[3] if len(sys.argv) > 3 else "http://127.0.0.1:8765"
rows = [json.loads(l) for l in man.open()]; res = []
for r in rows:
    b = uuid.uuid4().hex; wav = (man.parent.parent / r["path"]).read_bytes()
    body = (f'--{b}\r\nContent-Disposition: form-data; name="options"\r\n\r\n{{"mode":"polish"}}\r\n--{b}\r\n'
            f'Content-Disposition: form-data; name="audio"; filename="a.wav"\r\nContent-Type: audio/wav\r\n\r\n').encode() + wav + f"\r\n--{b}--\r\n".encode()
    t0 = time.perf_counter()
    with urllib.request.urlopen(urllib.request.Request(base + "/v1/dictate", body, {"Content-Type": f"multipart/form-data; boundary={b}"}), timeout=120) as resp:
        j = json.loads(resp.read())
    res.append({"id": r["id"], "ms": round((time.perf_counter() - t0) * 1000), "seconds": r["seconds"], "raw": j["raw"], "text": j["text"],
                "warnings": j["warnings"], "timings": j["timings_ms"]})
out.write_text("".join(json.dumps(x, ensure_ascii=False) + "\n" for x in res))
ms = [x["ms"] for x in res[1:]]; q = statistics.quantiles(ms, n=10)
print(json.dumps({"n": len(res), "median_ms": statistics.median(ms), "p90_ms": round(q[8]), "max_ms": max(ms),
                  "polish_failed": sum("polish_failed" in x["warnings"] for x in res),
                  "asr_median": statistics.median(x["timings"].get("asr", 0) for x in res),
                  "polish_median": statistics.median(x["timings"].get("polish", 0) for x in res)}))
