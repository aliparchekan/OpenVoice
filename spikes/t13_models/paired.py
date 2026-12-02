"""Clip-paired bootstrap of the mixed MER difference (percentage points)."""
import json
import random
import statistics
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2]/"eval"))
from score import distance, units


def read(path):
    return {r["id"]: r for r in map(json.loads, Path(path).read_text().splitlines())}


if __name__ == "__main__":
    manifest, baseline, candidate = map(read, sys.argv[1:])
    triples = []
    for key, r in manifest.items():
        if (r["subset"], r["language"]) != ("core", "mixed"):
            continue
        ref = units(r["ref"], "mixed")
        errors = [distance(ref, units(h[key]["hyp"], "mixed")) for h in (baseline,candidate)]
        triples.append((errors[1]-errors[0], len(ref)))
    assert len(triples) == 100
    rng = random.Random(1313)
    deltas = []
    for _ in range(5000):
        pairs = rng.choices(triples, k=len(triples))
        deltas.append(100*sum(x for x,n in pairs)/sum(n for x,n in pairs))
    bounds = statistics.quantiles(deltas,n=40,method="inclusive")
    print(f"95% clip-bootstrap interval: {bounds[0]:.2f} to {bounds[-1]:.2f} percentage points")
