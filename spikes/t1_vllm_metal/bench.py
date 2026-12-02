"""Send every clip in the T3 manifest to an OpenAI-compatible ASR server; write hypotheses and timings.

Usage: python bench.py --base http://127.0.0.1:8000 --model Qwen/Qwen3-ASR-0.6B --manifest eval/manifest.jsonl --out run.jsonl [--api chat]
Then: python eval/score.py run.jsonl
"""
import argparse, base64, json, re, statistics, time, urllib.request, uuid
from pathlib import Path


def post(url, body, headers, timeout=300):
    req = urllib.request.Request(url, data=body, headers=headers, method="POST")
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.loads(r.read())


def transcribe_file(base, model, wav, language):
    boundary = uuid.uuid4().hex
    parts = [("model", model.encode())] + ([("language", language.encode())] if language else [])
    body = b"".join(f'--{boundary}\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n'.encode() + v + b"\r\n" for k, v in parts)
    body += f'--{boundary}\r\nContent-Disposition: form-data; name="file"; filename="a.wav"\r\nContent-Type: audio/wav\r\n\r\n'.encode()
    body += wav + f"\r\n--{boundary}--\r\n".encode()
    return post(f"{base}/v1/audio/transcriptions", body, {"Content-Type": f"multipart/form-data; boundary={boundary}"})["text"]


def transcribe_chat(base, model, wav, language):
    msg = {"role": "user", "content": [{"type": "input_audio", "input_audio": {"data": base64.b64encode(wav).decode(), "format": "wav"}}]}
    out = post(f"{base}/v1/chat/completions", json.dumps({"model": model, "messages": [msg], "temperature": 0, "max_tokens": 512}).encode(),
               {"Content-Type": "application/json"})["choices"][0]["message"]["content"] or ""
    return clean(out)


def clean(text):
    # Qwen3-ASR chat output is "language <Lang><asr_text><transcript>"; keep the transcript.
    return text.split("<asr_text>", 1)[1].strip() if "<asr_text>" in text else re.sub(r"^language \w+\s*", "", text).strip()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--base", required=True)
    ap.add_argument("--model", required=True)
    ap.add_argument("--manifest", type=Path, required=True)
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--api", choices=["file", "chat"], default="file")
    ap.add_argument("--hint-language", action="store_true", help="send en/zh hints (mixed stays auto)")
    a = ap.parse_args()
    root = a.manifest.parent.parent
    rows = [json.loads(l) for l in a.manifest.open()]
    fn = transcribe_file if a.api == "file" else transcribe_chat
    lat, rtf, results = [], [], []
    for i, r in enumerate(rows):
        wav = (root / r["path"]).read_bytes()
        lang = r["language"] if a.hint_language and r["language"] in ("en", "zh") else None
        t0 = time.perf_counter()
        try:
            hyp, err = clean(fn(a.base, a.model, wav, lang)), None
        except Exception as e:  # keep going: one failed clip must not hide the rest
            hyp, err = "", repr(e)[:300]
        ms = (time.perf_counter() - t0) * 1000
        results.append({"id": r["id"], "hyp": hyp, "ms": round(ms), "seconds": r["seconds"], "error": err})
        if i:  # first request includes warm-up; reported separately
            lat.append(ms); rtf.append(ms / 1000 / r["seconds"])
    a.out.write_text("".join(json.dumps(x, ensure_ascii=False) + "\n" for x in results))
    q = statistics.quantiles(lat, n=10)
    print(json.dumps({"model": a.model, "api": a.api, "clips": len(rows), "errors": sum(1 for x in results if x["error"]),
                      "first_ms": results[0]["ms"], "median_ms": round(statistics.median(lat)), "p90_ms": round(q[8]),
                      "median_rtf": round(statistics.median(rtf), 3), "total_audio_s": round(sum(r["seconds"] for r in rows), 1)}))


if __name__ == "__main__":
    main()
