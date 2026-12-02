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


# Target languages for translate (Hy-MT2's documented set, by name, so any chat model can follow the prompt too).
LANGUAGES = {
    "en": "English", "zh": "Simplified Chinese", "zh-Hans": "Simplified Chinese", "zh-Hant": "Traditional Chinese",
    "yue": "Cantonese", "ja": "Japanese", "ko": "Korean", "fr": "French", "de": "German", "es": "Spanish",
    "pt": "Portuguese", "it": "Italian", "ru": "Russian", "ar": "Arabic", "tr": "Turkish", "nl": "Dutch",
    "pl": "Polish", "cs": "Czech", "uk": "Ukrainian", "vi": "Vietnamese", "th": "Thai", "id": "Indonesian",
    "ms": "Malay", "tl": "Filipino", "hi": "Hindi", "bn": "Bengali", "ur": "Urdu", "fa": "Persian", "he": "Hebrew",
    "km": "Khmer", "my": "Burmese", "ta": "Tamil", "te": "Telugu", "mr": "Marathi", "gu": "Gujarati",
}


def translation(text, target, dictionary=()):
    """Hy-MT2's documented English prompt (terminology variant when the dictionary has terms); no system prompt."""
    name = LANGUAGES[target]
    terms = "".join(f"{e.term} translates to {e.term}" for e in dictionary if e.term)
    prefix = f"Reference the following translations:{terms}" if terms else ""
    return [{"role": "user", "content": f"{prefix}Translate the following text into {name}. Note that you must ONLY output "
                                        f"the translated result without any additional explanation:{text}"}]


def translated(source, candidate):
    """Reject empty or runaway output; translation length varies too much across scripts for a tighter check."""
    return isinstance(candidate, str) and bool(candidate.strip()) and len(candidate) <= 4 * len(source) + 40
