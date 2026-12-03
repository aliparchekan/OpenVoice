"""Translate the MT set through the gateway's /v1/translate; time it and run cheap checks (output script, question kept)."""
import json, re, statistics, sys, time, urllib.request
src, out, base = sys.argv[1], sys.argv[2], sys.argv[3] if len(sys.argv) > 3 else "http://127.0.0.1:8765"
han = re.compile(r"[一-鿿]")
res = []
for r in map(json.loads, open(src)):
    t0 = time.perf_counter()
    req = urllib.request.Request(base + "/v1/translate", json.dumps({"text": r["source"], "output_language": r["target"]}).encode(),
                                 {"Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=120) as resp:
            j = json.loads(resp.read()); text, model = j["text"], j["models"]["mt"]
    except Exception as e:
        text, model = "", repr(e)[:80]
    ms = round((time.perf_counter() - t0) * 1000)
    right_script = (not han.search(text)) if r["target"] == "en" else bool(han.search(text))
    question_kept = not r["source"].rstrip().endswith(("?", "？")) or text.rstrip().endswith(("?", "？"))
    res.append({**r, "text": text, "ms": ms, "right_script": right_script, "question_kept": question_kept, "model": model})
open(out, "w").write("".join(json.dumps(x, ensure_ascii=False) + "\n" for x in res))
ms = [x["ms"] for x in res[1:]]
print(json.dumps({"model": res[0]["model"], "median_ms": statistics.median(ms), "p90_ms": round(statistics.quantiles(ms, n=10)[8]),
                  "empty": sum(not x["text"] for x in res), "wrong_script": sum(not x["right_script"] for x in res),
                  "question_lost": sum(not x["question_kept"] for x in res)}))
