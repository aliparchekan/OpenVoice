"""What the host asks the text model, and how it checks the answer."""
import re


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
    """Hy-MT2's documented English prompts (terminology variant when the dictionary has terms); no system prompt."""
    name = LANGUAGES[target]
    terms = "\n".join(f"{e.term} translates to {e.term}" for e in dictionary if e.term)
    if not terms:
        return [{"role": "user", "content": f"Translate the following text into {name}. Note that you should only output "
                                            f"the translated result without any additional explanation:\n\n{text}"}]
    return [{"role": "user", "content": f"Reference the following translations:\n{terms}\n\nTranslate the following text "
                                        f"into {name}. Note that you must ONLY output the translated result without any "
                                        f"additional explanation:\n\n{text}"}]


# Hesitations only, with the commas around them. Not "you know", 那个 or repeats: those can carry meaning, and
# running the LLM clean-up before translating risked answering or changing the language (T9).
FILLER = re.compile(r"(?:[,，、]\s*)?(?:\b(?:u+h+m*|u+m+|a+h+|e+r+m*|h+m+|m{2,})\b|[呃嗯]+)(?:\s*[,，、])?", re.I)


def unfill(text):
    """The transcript without um, uh, ah, er, hmm, 呃, 嗯; the transcript itself when nothing else is left."""
    t = re.sub(r"([.!?。！？])(?: +\.|\s*。)", r"\1", FILLER.sub("", text))  # "again. Hmm. Can" left "again. . Can"
    t = re.sub(r"\s+([,.!?，。！？])", r"\1", re.sub(r"[ \t]{2,}", " ", t))
    t = re.sub(r"^[\s,，、.。]+", "", t).rstrip(" ,，、")
    return t or text


def translated(source, candidate):
    """Reject empty or runaway output; translation length varies too much across scripts for a tighter check."""
    return isinstance(candidate, str) and bool(candidate.strip()) and len(candidate) <= 4 * len(source) + 40
