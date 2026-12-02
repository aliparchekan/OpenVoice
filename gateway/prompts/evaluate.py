"""Run from the combined T7/T9 checkout: python -m gateway.prompts.evaluate."""
import argparse
import json
from pathlib import Path

import httpx

from gateway.options import Options
from gateway.prompts import accepted, messages

ROOT = Path(__file__).resolve().parents[2]


def read(path):
    with path.open(encoding="utf-8") as stream:
        return {row["id"]: row for row in map(json.loads, stream)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--url", required=True, help="LLM origin")
    parser.add_argument("--model", default="Qwen/Qwen3-4B-Instruct-2507")
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    clips = read(ROOT / "eval/manifest.jsonl")
    baseline = read(ROOT / "spikes/t2_remote/results/polish-from-mac.jsonl")
    if len(clips) != 30 or clips.keys() != baseline.keys():
        raise ValueError("Expected the full matching T2 and T3 set.")
    with httpx.Client(timeout=60, trust_env=False) as client, args.out.open("x", encoding="utf-8") as out:
        for key, clip in clips.items():
            raw = baseline[key]["raw"]
            opts = Options()
            response = client.post(args.url.rstrip("/") + "/v1/chat/completions", json={
                "model": args.model, "temperature": 0, "messages": messages(raw, opts)})
            response.raise_for_status()
            choice = response.json()["choices"][0]
            candidate = choice["message"]["content"]
            ok = choice.get("finish_reason") == "stop" and accepted(raw, candidate, opts.dictionary)
            row = dict(id=key, language=clip["language"], raw=raw, baseline=baseline[key]["polished"],
                       candidate=candidate, text=candidate.strip() if ok else raw, fallback=not ok)
            out.write(json.dumps(row, ensure_ascii=False) + "\n")
            out.flush()


if __name__ == "__main__":
    main()
