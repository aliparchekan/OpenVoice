"""Regression cases for the assembled T7/T9 gateway checkout."""
import json
from pathlib import Path

import pytest

from gateway.prompts import accepted


def test_real_t1_answer_is_rejected():
    root = Path(__file__).resolve().parents[2]
    rows = (root / "spikes/t1_vllm_metal/results/polish-qwen3-4b-4bit.jsonl").read_text().splitlines()
    question = next(row for row in map(json.loads, rows) if row["id"] == "ascend-test-00002")
    assert accepted(question["raw"], question["raw"])
    assert not accepted(question["raw"], question["polished"])


@pytest.mark.parametrize("raw,clean,answer", [
    ("um can you check the build", "Can you check the build?", "Yes, I can check the build."),
    ("你明天去吗", "你明天去吗？", "我明天去。"),
    ("你会去 gym 吗？", "你会去 gym 吗？", "你会去 gym 吗？我会。"),
    ("What's your major?", "What's your major?", "What's your major? I study math."),
])
def test_questions_remain_dictation(raw, clean, answer):
    assert accepted(raw, clean)
    assert not accepted(raw, answer)
