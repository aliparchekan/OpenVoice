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


# Fillers and stutters the clean-up model removes. Qwen3-ASR already punctuates and capitalises, so an
# utterance with none of these is sent as recognised and the model is skipped (~190 ms, T17).
DISFLUENCY = re.compile(
    r"\b(?:um+|uh+|ah+|erm+|hmm+|you know|i mean)\b|[呃嗯额唉诶欸]|那个|就是说|(?:^|[，,。])\s*就是"
    r"|\b(\w+(?:\W+\w+){0,2})\W+\1\b"  # repeated 1-3 words: "I I", "I don't, I don't"
    r"|([\u4e00-\u9fff]{1,3})\2"            # repeated Han run: 专业专业, 的的 (also 谢谢: polish just runs)
    r"|([\u4e00-\u9fff]{2,4})[，,]\s*\3",    # repeated across a comma: 我这个，我这个
    re.I)


def needs_polish(raw, options):
    """False when the clean-up model would only copy the transcript."""
    if options.style != "neutral" or options.instructions:
        return True
    lowered = raw.casefold()
    if any(a and a.casefold() in lowered for e in options.dictionary for a in e.aliases):
        return True
    return bool(DISFLUENCY.search(raw))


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


RESPOND = ("You are OpenVoice, a voice assistant on the user's computer. The user spoke a request; you get its "
           "transcript, and sometimes text they selected. With selected text, the request is about that text "
           "(rewrite, shorten, explain, reply to it, translate it). Otherwise answer the question or write what "
           "they asked for. Use get_weather for weather and web_search for current facts you do not know. "
           "Output only the final text to show or insert: no preamble and no quotes. Plain text only, because it is "
           "typed into other apps: never use asterisks, bold, headings or bullet symbols; write lists as lines "
           "starting with 1. 2. 3. Be concise.")


def respond(raw, options):
    """Messages for respond mode (Voxt-style Ask/Rewrite)."""
    system = RESPOND
    if options.output_language:
        system += f" Write the answer in {LANGUAGES[options.output_language]}."
    else:
        system += " Answer in the language the user asks for, otherwise in the language they spoke."
    user = raw if not options.context.selected_text else f"Request: {raw}\n\nSelected text:\n{options.context.selected_text}"
    history = [{"role": t.role, "content": t.content} for t in options.history]
    return [{"role": "system", "content": system}, *history, {"role": "user", "content": user}]
