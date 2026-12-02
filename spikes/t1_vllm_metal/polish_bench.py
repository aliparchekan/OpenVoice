"""Time LLM clean-up of ASR hypotheses through an OpenAI-compatible chat server (latency only; quality is T9).

Usage: python polish_bench.py --base http://127.0.0.1:8101 --model M --hyps results/x/hyp.jsonl --out polish.jsonl
"""
import argparse, json, statistics, time, urllib.request
from pathlib import Path

# shortcut: a minimal placeholder prompt for timing; T9 owns the real prompt and its evaluation.
SYSTEM = ("You clean up dictated text. Remove filler words and false starts, fix punctuation and capitalisation, "
          "keep the speaker's wording, meaning and language (keep mixed Chinese-English as is). "
          "Output only the cleaned text.")


def chat(base, model, text):
    body = {"model": model, "temperature": 0, "max_tokens": 256,
            "messages": [{"role": "system", "content": SYSTEM}, {"role": "user", "content": text}]}
    req = urllib.request.Request(f"{base}/v1/chat/completions", json.dumps(body).encode(), {"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=120) as r:
        out = json.loads(r.read())
    return out["choices"][0]["message"]["content"].strip(), out.get("usage", {}).get("completion_tokens")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--base", required=True)
    ap.add_argument("--model", required=True)
    ap.add_argument("--hyps", type=Path, required=True)
    ap.add_argument("--out", type=Path, required=True)
    a = ap.parse_args()
    rows = [json.loads(l) for l in a.hyps.open()]
    lat, res = [], []
    for i, r in enumerate(rows):
        t0 = time.perf_counter()
        text, toks = chat(a.base, a.model, r["hyp"])
        ms = (time.perf_counter() - t0) * 1000
        res.append({"id": r["id"], "raw": r["hyp"], "polished": text, "ms": round(ms), "tokens": toks})
        if i:
            lat.append(ms)
    a.out.write_text("".join(json.dumps(x, ensure_ascii=False) + "\n" for x in res))
    print(json.dumps({"model": a.model, "first_ms": res[0]["ms"], "median_ms": round(statistics.median(lat)),
                      "p90_ms": round(statistics.quantiles(lat, n=10)[8])}))


if __name__ == "__main__":
    main()
