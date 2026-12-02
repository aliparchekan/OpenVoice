"""Polish messages and the gateway's raw-text fallback policy."""
import json
import re
import unicodedata
from difflib import SequenceMatcher
from pathlib import Path

BASE = ("Copyedit dictated speech. Preserve meaning and language. Return only the edited "
        "transcript. Preserve questions as questions. Never answer them.")
POLICY = Path(__file__).with_name("cleanup.txt")
QUESTION = re.compile(
    r"\b(?:who|what|where|when|why|how|which)\b|"
    r"^(?:do|does|did|can|could|should|would|will|is|are|was|were|have|has)\b|"
    r"[?？]|[吗嗎么麼呢]|什么|為什麼|怎么|怎樣|如何|是不是|会不会|會不會", re.I)


def messages(raw, options):
    hints = options.model_dump(include={"style", "instructions", "dictionary", "context"}, exclude_unset=True)
    policy = POLICY.read_text(encoding="utf-8") if POLICY.is_file() else BASE
    return [
        {"role": "system", "content": policy},
        {"role": "user", "content": json.dumps({"settings": hints, "transcript": raw}, ensure_ascii=False)},
    ]


def words(s):
    normalized = unicodedata.normalize("NFKC", s).casefold().replace("’", "'")
    return re.findall(r"[a-z0-9]+(?:'[a-z0-9]+)*|[^\W_]", normalized)


def accepted(raw, candidate, dictionary=()):
    if not isinstance(candidate, str) or not candidate.strip():
        return False
    comparable = raw
    for entry in dictionary:
        if entry.term and entry.term.casefold() in candidate.casefold():
            for alias in entry.aliases:
                if alias:
                    comparable = re.sub(r"(?<![a-z0-9])" + re.escape(alias) + r"(?![a-z0-9])",
                                        lambda _: entry.term, comparable, flags=re.I)
    before, after = words(comparable), words(candidate)
    question = re.sub(r"^(?:(?:um|uh|erm|so|well)\b[\s,.]*)+", "", raw, flags=re.I)
    if QUESTION.search(question):
        # A question may lose hesitation or gain punctuation, never acquire an answer.
        fillers = {"um", "uh", "erm", "呃", "嗯"}
        return ([w for w in before if w not in fillers] == [w for w in after if w not in fillers]
                and (not raw.rstrip().endswith(("?", "？")) or candidate.rstrip().endswith(("?", "？"))))
    # Catch unrelated completions even when ASR omits interrogative markers.
    return bool(after) and SequenceMatcher(None, before, after).ratio() >= 0.70
