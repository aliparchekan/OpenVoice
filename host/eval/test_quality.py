import json

from .quality import CASES, check_respond


def test_every_case_is_well_formed():
    cases = [json.loads(line) for line in CASES.read_text(encoding="utf-8").splitlines()]
    assert len({c["id"] for c in cases}) == len(cases) == 56
    assert all(c["kind"] in ("polish", "respond") and ("raw" in c) == (c["kind"] == "polish") for c in cases)


def test_respond_checks():
    case = {"lang": "en", "expect": ["Tokyo"], "list": True}
    assert check_respond(case, "1. Tokyo\n2. Kyoto") == []
    assert check_respond(case, "Sure! **Tokyo**") == ["markdown", "preamble", "no numbered list"]
    assert check_respond({"lang": "zh"}, "Tokyo") == ["not in zh"]
