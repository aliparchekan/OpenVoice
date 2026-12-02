"""Secondary metric removing Traditional/Simplified script mismatches only."""
import json
import sys
from pathlib import Path

from opencc import OpenCC

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "eval"))
from score import score

if __name__ == "__main__":
    convert = OpenCC("t2s").convert
    refs = {r["id"]: dict(r, ref=convert(r["ref"])) for r in map(json.loads, Path(sys.argv[1]).read_text().splitlines())
            if r["subset"] == "core"}
    for path in map(Path, sys.argv[2:]):
        hyps = {r["id"]: {"hyp": convert(r["hyp"])} for r in map(json.loads, path.read_text().splitlines())
                if r["id"] in refs}
        print(path.parent.name, dict(score(refs, hyps)))
