"""Polish messages and the host's raw-text fallback policy."""
import json
import re
import unicodedata
from datetime import datetime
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


def chinese(s):
    """Chinese, possibly with English words mixed in: at least as many Han characters as Latin words."""
    han = sum("\u4e00" <= c <= "\u9fff" for c in s)
    return han > 0 and han >= len(re.findall(r"[A-Za-z]+", s))


def messages(raw, options):
    hints = options.model_dump(include={"style", "instructions", "dictionary", "context"}, exclude_unset=True)
    policy = POLICY.read_text(encoding="utf-8") if POLICY.is_file() else BASE
    # The 4-bit model translated English commands ("remind me...") into Chinese until told the language (eval p07, p14).
    lang = "Chinese (keep English words as they are; still remove 呃, 嗯 and filler 那个)" if chinese(raw) else "English"
    return [
        {"role": "system", "content": f"{policy}\n\nThis transcript is in {lang}. Return it in {lang}."},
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
        fillers = {"um", "uh", "erm", "hmm", "ah", "呃", "嗯"}
        def kept(ws):  # without fillers and stutters ("the, uh, the train")
            ws = [w for w in ws if w not in fillers]
            return [w for i, w in enumerate(ws) if not i or w != ws[i - 1]]
        return (kept(before) == kept(after)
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


RESPOND = ("You are OpenVoice, a voice assistant on the user's computer. The user spoke a request; you get its "
           "transcript, and sometimes text they selected. With selected text, the request is about that text "
           "(rewrite, shorten, explain, reply to it, translate it). Otherwise answer the question or write what "
           "they asked for. If tools are available, use get_weather for weather and web_search for current facts you do not know. "
           "Output only the final text to show or insert: no preamble (never start with Sure, Here is, 当然 or 以下是) and no quotes. Plain text only, because it is "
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


TAG = re.compile(r"^\s*\[(?:To|Speaker) [^\]\n]{1,64}\]\s*")


def untag(text):
    """The answer without the [To S2] tag the model copies from its tagged history; "" while a tag may still be
    arriving in a stream."""
    if TAG.match(text):
        return TAG.sub("", text, count=1)
    start = text.lstrip()
    return "" if start.startswith("[") and "]" not in start and len(start) < 72 else text


def respond(raw, options, actions=False, speakers=False):
    """Messages for respond mode (answer the request or rewrite the selected text). actions: tools that act on the user's computer are offered.
    speakers: user turns start with a voice tag ("[Speaker S1] ") because several people may be talking."""
    system = RESPOND
    if speakers:
        system += (" Several people may be talking. Each message from them begins with a tag like [Speaker S1] saying "
                   "who spoke, recognised from their voice, and each of your replies begins with [To S1], the person it "
                   "answered. Keep track of who said what: I, me and my mean that speaker. You are only the assistant: "
                   "answer that speaker in one reply and never write lines for the speakers. Refer to anyone other than the "
                   "person you answer by their label, such as S2; I and me are only ever you, the assistant, who eats and "
                   "wants nothing. When people want different things, suggest something that works for everyone.")
    if actions:
        system += (" Some tools act on the user's computer or accounts. When the user asks for such an action, call the "
                   "tool right away: the user is asked to confirm every action before it runs, so never ask for "
                   "permission in text. Say that something was done only when a tool result says so. Today is "
                   f"{datetime.now():%A %d %B %Y}; you do not know the time of day without a tool. "
                   # last on purpose: after a text-only turn in the history, the model claimed "reminder created" without
                   # calling the tool (eval t09); the same hint in the user turn flipped Chinese answers to English
                   "For any action, call the tool; never say it is done unless a tool result says so.")
    if options.output_language:
        system += f" Write the answer in {LANGUAGES[options.output_language]}."
    else:
        # Mixed Chinese-English requests got English answers (eval r11), so the default is decided here.
        spoken = "Chinese" if chinese(raw) else "the language they spoke"
        system += f" Answer in the language the user asks for, otherwise in {spoken}."
    user = raw if not options.context.selected_text else f"Request: {raw}\n\nSelected text:\n{options.context.selected_text}"
    if options.output_language:  # repeated here: tool schemas follow the system prompt and drown it out (eval r13)
        user += f"\n\n(Write the answer in {LANGUAGES[options.output_language]}.)"
    history = [{"role": t.role, "content": t.content} for t in options.history]
    return [{"role": "system", "content": system}, *history, {"role": "user", "content": user}]


YES = {"yes", "yeah", "yep", "yup", "sure", "ok", "okay", "go ahead", "do it", "confirm", "please do", "yes please",
       "好", "好的", "是", "是的", "可以", "对", "行", "确认", "确定"}  # not 嗯: usually a hesitation, not consent
AFFIRM = {"yes", "yeah", "yep", "yup", "sure", "ok", "okay", "alright", "confirm", "go", "ahead", "do", "it", "please",
          "thanks", "thank", "you"}
NEGATION = re.compile(r"\b(?:no|nope|not|don't|dont|cancel|stop|never|wait)\b|不|别|取消|算了")


def yes_or_no(heard):
    """A spoken answer to "confirm this action?": True, False, or None when it is something else (the action is
    then declined and the utterance handled as a new request). Any negation wins: "okay no, cancel that" is a no."""
    t = re.sub(r"[^\w\s']", "", heard.casefold()).strip()
    t = re.sub(r"^(?:um|uh|呃)\s*", "", t)
    if NEGATION.search(t):
        return False if len(t) <= 30 else None
    words = set(t.split())
    if t in YES or (words <= AFFIRM and words & {"yes", "yeah", "yep", "yup", "sure", "ok", "okay", "alright"}):
        return True
    return None


def text_call(text, tools):
    """A tool call the model wrote as text instead of calling it: name{json}, name("value") or name(key="value").
    tools: name -> JSON schema. Returns (name, arguments) or None. Qwen3-4B does this for some requests (eval t04)."""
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
