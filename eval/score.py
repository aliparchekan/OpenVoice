"""Score a complete ASR run against the OpenVoice clip manifest."""
import argparse
import json
import re
import unicodedata
from collections import defaultdict
from pathlib import Path


def units(text, language):
    text = unicodedata.normalize("NFKC", text).casefold().replace("’", "'")
    if language == "en":
        return re.findall(r"[^\W_]+(?:'[^\W_]+)*", text)
    if language == "zh":
        return [c for c in text if c.isalnum()]
    if language == "mixed":
        # ASCEND uses Han characters and ASCII English words in the mixed subset.
        return re.findall(r"[a-z0-9]+(?:'[a-z0-9]+)*|[^\W_]", text)
    raise ValueError(f"unknown language {language!r}")


def distance(ref, hyp):
    row = list(range(len(hyp) + 1))
    for i, expected in enumerate(ref, 1):
        previous, row = row, [i]
        for j, actual in enumerate(hyp, 1):
            row.append(min(previous[j] + 1, row[-1] + 1,
                           previous[j - 1] + (expected != actual)))
    return row[-1]


def read_rows(path, field):
    rows = {}
    with path.open(encoding="utf-8") as stream:
        for line_number, line in enumerate(stream, 1):
            row = json.loads(line)
            if not isinstance(row, dict) or not isinstance(row.get("id"), str) or not row["id"]:
                raise ValueError(f"{path}:{line_number} needs a string id")
            if row["id"] in rows or not isinstance(row.get(field), str):
                raise ValueError(f"{path}:{line_number} duplicate id or invalid {field}")
            rows[row["id"]] = row
    return rows


def score(refs, hyps):
    if not refs or refs.keys() != hyps.keys():
        raise ValueError(f"expected a complete run. Missing {sorted(refs.keys()-hyps.keys())}, "
                         f"unexpected {sorted(hyps.keys()-refs.keys())}")
    totals = defaultdict(lambda: [0, 0])
    for key, row in refs.items():
        lang = row["language"]
        ref = units(row["ref"], lang)
        if not ref:
            raise ValueError(f"{key} has an empty reference")
        totals[lang][0] += distance(ref, units(hyps[key]["hyp"], lang))
        totals[lang][1] += len(ref)
    return totals


def self_test():
    assert units("Don’t DROP，it!", "en") == ["don't", "drop", "it"]
    assert units("你 好。", "zh") == ["你", "好"]
    assert units("装ＵＳＢ driver。", "mixed") == ["装", "usb", "driver"]
    assert distance([], ["x"]) == distance(["x"], []) == 1
    refs = {"a": {"ref": "a b c", "language": "en"}, "b": {"ref": "d", "language": "en"}}
    assert score(refs, {"a": {"hyp": "a b x"}, "b": {"hyp": ""}})["en"] == [2, 4]
    try:
        score(refs, {})
    except ValueError:
        pass
    else:
        raise AssertionError("missing predictions accepted")
    print("self-test passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("hypotheses", nargs="?", type=Path)
    parser.add_argument("--manifest", type=Path, default=Path(__file__).with_name("manifest.jsonl"))
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    if args.self_test:
        self_test()
    elif args.hypotheses:
        try:
            totals = score(read_rows(args.manifest, "ref"), read_rows(args.hypotheses, "hyp"))
        except (OSError, ValueError, KeyError) as exc:
            parser.exit(2, f"{exc}\n")
        for lang, (errors, count) in totals.items():
            metric = {"en": "WER", "zh": "CER", "mixed": "MER"}[lang]
            print(f"{lang} {metric} {errors/count:.2%} ({errors}/{count})")
    else:
        parser.error("provide a hypotheses JSONL or --self-test")
