"""What the host asks the text model, and how it checks the answer."""
import json
import re
from datetime import datetime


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


def chinese(s):
    """Chinese, possibly with English words mixed in: at least as many Han characters as Latin words."""
    han = sum("\u4e00" <= c <= "\u9fff" for c in s)
    return han > 0 and han >= len(re.findall(r"[A-Za-z]+", s))


RESPOND = ("You are OpenVoice, a voice assistant on the user's computer. The user spoke a request; you get its "
           "transcript, and sometimes text they selected. With selected text, the request is about that text "
           "(rewrite, shorten, explain, reply to it, translate it). Otherwise answer the question or write what "
           "they asked for. If tools are available, use get_weather for weather and web_search for current facts you do "
           "not know. Output only the final text to show or insert: no preamble (never start with Sure, Here is, 当然 or 以下是) and no quotes. Plain text only, because it is "
           "typed into other apps: never use asterisks, bold, headings or bullet symbols; write lists as lines "
           "starting with 1. 2. 3. Be concise.")


# An intro line the model adds before a drafted message ("当然可以，以下是回复：", "Sure, here's a reply:"). The prompt
# alone did not stop it (eval r11), and a few-shot example made the model copy the example, so it is removed here.
INTRO = re.compile(r"^(?:当然|好的|可以|没问题|以下是|下面是|sure|certainly|of course|here(?:'s| is| are))[^\n]{0,60}[:：]\s*\n+", re.I)


def tidy(answer):
    """The answer to insert: no intro line, no quotes around the drafted text, no Markdown line-break spaces."""
    text = re.sub(r"[ \t]+\n", "\n", answer).strip()
    body = INTRO.sub("", text, count=1)
    if body != text and len(body) > 2 and body[0] + body[-1] in ('""', "“”", "「」"):
        body = body[1:-1].strip()
    return body or text


DATED = re.compile(r"\b(?:today|tonight|tomorrow|yesterday|date|day|days|week|weekend|month|year|now|current|ago|until|"
                   r"monday|tuesday|wednesday|thursday|friday|saturday|sunday|january|february|march|april|may|june|"
                   r"july|august|september|october|november|december|christmas|holiday|birthday|deadline|age|old)\b"
                   r"|今天|明天|昨天|后天|前天|今晚|日期|几号|几月|星期|周[一二三四五六日末几]|礼拜|今年|明年|去年|本周|下周|上周|"
                   r"这个月|下个月|上个月|现在|几天|多久|节日|生日|春节|圣诞", re.I)


def respond(raw, options):
    """Messages for respond mode: answer the request, or rewrite the selected text."""
    system = RESPOND
    # The model has no clock (asked the date, it said April 2025), but a date in the prompt also broke its arithmetic
    # ("15% of 80" -> 10.4), so it is given only when the request or the conversation is about time.
    if any(DATED.search(t) for t in [raw, *(turn.content for turn in options.history)]):
        system += f" Today is {datetime.now():%A %d %B %Y}."
    if options.output_language:
        system += f" Write the answer in {LANGUAGES[options.output_language]}."
    else:
        # Mixed Chinese-English requests got English answers (eval r11), so the default is decided here.
        spoken = "Chinese" if chinese(raw) else "the language they spoke"
        system += f" Answer in the language the user asks for, otherwise in {spoken}."
    user = raw if not options.context.selected_text else f"Request: {raw}\n\nSelected text:\n{options.context.selected_text}"
    if options.output_language:  # repeated here: tool schemas follow the system prompt and drown it out
        user += f"\n\n(Write the answer in {LANGUAGES[options.output_language]}.)"
    history = [{"role": t.role, "content": t.content} for t in options.history]
    return [{"role": "system", "content": system}, *history, {"role": "user", "content": user}]


def text_call(text, tools):
    """A tool call the model wrote as text instead of calling it: name{json}, name("value") or name(key="value").
    tools: name -> JSON schema. Returns (name, arguments) or None. The 4B text model does this for some requests."""
    m = re.fullmatch(r"\s*`*\s*(\w+)\s*(\{.*\}|\((.*)\))\s*`*\s*", text, re.S)
    if not m or m[1] not in tools:
        return None
    if m[3] is None:
        try:
            args = json.loads(m[2])
        except ValueError:
            return None
        return (m[1], args) if isinstance(args, dict) else None
    inner, props = m[3].strip(), list((tools[m[1]] or {}).get("properties", {}))
    named = dict(re.findall(r"(\w+)\s*=\s*[\"']([^\"']*)[\"']", inner))
    value = re.fullmatch(r"[\"']([^\"']*)[\"']", inner)
    if named:
        return m[1], named
    if not inner:
        return m[1], {}
    return (m[1], {props[0]: value[1]}) if value and props else None
