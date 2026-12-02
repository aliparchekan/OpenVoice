"""Recompute the core scores and the separate name-vocabulary comparison."""
import argparse
import json
import re
import sys
import unicodedata
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "eval"))
from score import score


def records(path):
    return {r["id"]: r for r in map(json.loads, path.read_text().splitlines())}


def term_hits(rows, hyps):
    hits = total = 0
    for key, row in rows.items():
        text = unicodedata.normalize("NFKC", hyps[key]["hyp"]).casefold()
        for term in row["terms"]:
            # CJK/Latin boundaries can be adjacent in transcripts.
            pattern = r"(?<![a-z0-9])" + re.escape(term.casefold()) + r"(?![a-z0-9])"
            hits += bool(re.search(pattern, text))
            total += 1
    return [hits, total]


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("manifest", type=Path)
    p.add_argument("result", type=Path)
    a = p.parse_args()
    rows = records(a.manifest)
    hyp = records(a.result/"hyp.jsonl")
    assert rows.keys() == hyp.keys() and all(not r["error"] for r in hyp.values())
    core = {k:r for k,r in rows.items() if r["subset"]=="core"}
    names = {k:r for k,r in rows.items() if r["subset"]=="names"}
    biased = records(a.result/"biased.jsonl")
    assert len(core)==300 and len(names)==20 and names.keys()==biased.keys()
    print(json.dumps(dict(core=score(core,{k:hyp[k] for k in core}),
                          names_plain=term_hits(names,hyp), names_biased=term_hits(names,biased),
                          names_plain_edits=score(names,{k:hyp[k] for k in names}),
                          names_biased_edits=score(names,biased)), indent=2))


if __name__ == "__main__":
    main()
