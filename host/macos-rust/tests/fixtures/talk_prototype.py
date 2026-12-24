"""The rules of talking with the Agent that need no model, as the Python prototype of the feature had them. The
prototype (a `talk` option of the Python host's listen session) was never part of this repository; its rules were
ported to the Rust host (src/talk.rs), and talk_parity.py writes what these functions give, so the port is checked
against them. They are kept as they were, not as a second implementation to maintain: change src/talk.rs and its
cases together, here only to regenerate the cases.

Changed since the port, here and in src/talk.rs together:
- heard_text cuts text in a script without spaces at a character (it kept nothing of a Chinese clause that was cut off);
- echo never takes words with a "no", "don't" or "stop" the voice is not saying for the voice itself, and counts each
  character of a script without spaces (an identical Chinese sentence was one word, and so never an echo);
- question keeps a 0 or a false it was given (only what is missing or empty is left out), names a yes-or-no value,
  and says so when it had to cut what it lists.

Needs the Python host's `prompts.chinese` and, for quiet_start, numpy.
"""
import re
import unicodedata
from datetime import datetime

from host.sessions import prompts

BACKCHANNEL = set("mm mhm mmhm uhhuh hmm ah oh yeah yes yep yup right sure ok okay cool nice great wow really isee "
                  "嗯 嗯嗯 对 对对 对对对 对啊 哦 哦哦 好 好的 是 是的 是啊 确实 um uh er eh 呃 啊".split())
NEVER_LAST = set("and but so or because um uh the a an my your if i i'm is are can should would could".split())
SELDOM_LAST = set("to of with for about in on at from like that".split())  # but "What is it like?", "Where are you from?"



def bare(text):
    return re.sub(r"[\s\W_]+", "", text.casefold())


def is_backchannel(text):
    """"Yeah", "mm-hm", "okay, okay" or nothing recognized: the listener is following, not interrupting."""
    words = [w for w in map(bare, re.split(r"[\s,.!?，。！？-]+", text)) if w]
    return bare(text) in BACKCHANNEL or all(w in BACKCHANNEL for w in words)


def sounds_unfinished(text):
    """The user stopped on a word that promises more ("and", "to the"). The recognizer writes "?" and "." after half
    sentences too ("Should I use a?"), so only the last word counts. English only."""
    w = re.findall(r"[\w']+", text.lower().replace("’", "'"))
    if not w:
        return False
    return w[-1] in NEVER_LAST or text.rstrip().endswith(("...", ",", "…")) or (
        w[-1] in SELDOM_LAST and w[0] not in ("what", "what's", "where", "who"))


NEGATIONS = set("no nope not don dont cancel stop never wait 不 别".split())  # "don't" is heard as "don", "t"


def units(text):
    """The words of `text`, each character of a script without spaces as a word of its own."""
    out = []
    for word in re.findall(r"\w+", text.lower()):
        run = ""
        for c in word:
            if "\u3040" <= c <= "\u9fff" or "\uac00" <= c <= "\ud7af":
                out += [run, c] if run else [c]
                run = ""
            else:
                run += c
        if run:
            out.append(run)
    return out


def echo(heard, said):
    """The microphone caught the voice itself: most of what was heard are words it is saying. A client whose echo
    cancelling lets some through would otherwise have the Agent interrupt itself. A "no", "don't" or "stop" the voice
    is not saying is the user's own, however many other words match: "Do not send the email to Dana." over "I will
    send the email to Dana." is an interruption."""
    words, mine = units(heard), set(units(said))
    if any(w in NEGATIONS and w not in mine for w in words) or any(n in heard and n not in said for n in ("取消", "算了")):
        return False
    return len(words) >= 2 and sum(w in mine for w in words) >= 0.7 * len(words)


def split_clause(buf, first):
    """(clause, rest) once buf holds something worth speaking: a sentence, or for the first piece a clause of 3+ words."""
    for m in re.finditer(r"[.!?,;:](?=\s)|[。！？，；：]" if first else r"[.!?](?=\s)|[。！？]", buf):
        done = buf[:m.end()]
        if buf[m.start()] in ".!?。！？" or len(done.split()) >= 3 or len(bare(done)) >= 6 and not done.isascii():
            return done.strip(), buf[m.end():]
    return None, buf


def speakable(text):
    """Without emoji and Markdown marks, which the voice would stumble on."""
    kept = "".join(c for c in text if unicodedata.category(c) not in ("So", "Cs", "Co", "Cn", "Mn", "Sk") and c not in "*#_`" or c == "°")
    return re.sub(r"\s+", " ", kept).strip()


ONES = "zero one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen".split()
TENS = "twenty thirty forty fifty sixty seventy eighty ninety".split()
SHORT = {"hrs": "hours", "hr": "hour", "mins": "minutes", "approx.": "approximately", "e.g.": "for example", "i.e.": "that is", "vs.": "versus"}


def number(n):
    """0 to 999,999 in words."""
    if n < 20:
        return ONES[n]
    if n < 100:
        return TENS[n // 10 - 2] + ("-" + ONES[n % 10] if n % 10 else "")
    if n < 1000:
        return ONES[n // 100] + " hundred" + (" " + number(n % 100) if n % 100 else "")
    return number(n // 1000) + " thousand" + (" " + number(n % 1000) if n % 1000 else "")


def for_voice(text):
    """English text as the voice should be given it. Measured on the 0.6B voice: it said "10:42" as "ten to forty-two",
    lost the end of a sentence with a phone number or "3/15" in it (figures take longer to say than the worker allows
    for), and stumbled on "v0.5", a sum of money and a file path. What is shown stays as written."""
    if prompts.chinese(text):
        return text
    def clock(m):
        h, minute = int(m[1]), int(m[2])
        if h > 23 or minute > 59:
            return m[0]
        if minute == 0:
            return number(h) + ("" if m[3] else " o'clock" if h <= 12 else " hundred")
        return f"{number(h)} {'oh ' if minute < 10 else ''}{number(minute)}"

    def money(m):
        dollars, cents = int(m[1].replace(",", "")), int(m[2] or 0)
        if dollars > 999999:
            return m[0]
        said = f"{number(dollars)} dollar{'' if dollars == 1 else 's'}"
        return said + (f" and {number(cents)} cent{'' if cents == 1 else 's'}" if cents else "")
    digits = lambda s: " ".join(ONES[int(c)] for c in s)
    text = re.sub(r"\b([\w.+-]+)@([\w-]+(?:\.[\w-]+)+)\b", lambda m: f"{m[1]} at {m[2].replace('.', ' dot ')}", text)
    text = re.sub(r"\b(\d{3})[-. ](\d{3})[-. ](\d{4})\b", lambda m: ", ".join(map(digits, m.groups())), text)
    text = re.sub(r"\$(\d{1,3}(?:,\d{3})+|\d+)(?:\.(\d\d))?(?!\d)", money, text)
    # a part with a leading zero, or too long for a number, is read figure by figure: "v0.05" is "zero point zero five"
    text = re.sub(r"\bv(\d+(?:\.\d+)+)\b", lambda m: "version " + " point ".join(
        digits(p) if len(p) > 6 or len(p) > 1 and p[0] == "0" else number(int(p)) for p in m[1].split(".")), text)
    text = re.sub(r"(\d)\s?([AaPp])\.?[Mm]\b\.?", lambda m: f"{m[1]} {m[2].lower()}.m.", text)
    text = re.sub(r"\b(\d{1,2}):(\d\d)\b(?=( [ap]\.m\.)?)", clock, text)
    text = re.sub(r"(?<![\d/])(\d{1,2})/(\d{1,2})(?![\d/])", lambda m: f"{number(int(m[1]))} {number(int(m[2]))}", text)
    text = re.sub(r"(?<=\w)/(?=\w)", ", ", text.replace("~/", ""))
    # small letters only, and hours and minutes only after a figure: "HR Team" was said as "hour Team"
    return re.sub(r"(?<=\d )(?:hrs|hr|mins)\b|(?<![\w.])(?:approx\.|e\.g\.|i\.e\.|vs\.)(?!\w)", lambda m: SHORT[m[0]], text)


def question(action):
    """What is asked aloud before an action: its name and what it is given, so a yes is to something the user heard.
    A computer-use task's question comes with its own words."""
    if action.get("kind"):
        label = action["label"][:300].rstrip()
        return label if label.endswith("?") else f"{label}. Shall I go ahead?"
    def say(key, v):  # a yes or no means nothing without its name: "mute: no"
        return f"{key.replace('_', ' ')}: {'yes' if v else 'no'}" if isinstance(v, bool) else when(str(v))
    # A 0 or a false that was given is said; only what is missing or empty is not.
    given = ", ".join(say(k, v) for k, v in (action.get("arguments") or {}).items() if v is not None and v != "" and v != [] and v != {})
    if len(given) > 150:
        given = given[:150].rstrip() + " and more"  # so a yes is never to details that were silently left out
    return f"{action.get('name', '').replace('_', ' ').capitalize()}{': ' if given else ''}{given}. Shall I go ahead?"


def when(value):
    """A date and time a tool is given ("2026-12-23 17:00"), as one would say it; anything else as it is."""
    try:
        t = datetime.strptime(value.replace("T", " ")[:16], "%Y-%m-%d %H:%M") if re.fullmatch(r"\d{4}-\d\d-\d\d[ T]\d\d:\d\d(:\d\d)?", value) else None
    except ValueError:
        t = None
    if t is None:
        return value
    return f"{t:%A, %B} {t.day} at {t.hour % 12 or 12}{'' if t.minute == 0 else f':{t.minute:02d}'} {'AM' if t.hour < 12 else 'PM'}"


def heard_text(chunks, played):
    """What the user heard of [(text, ms of audio)] after `played` ms, cut at a word; at a character in a script
    without spaces, where a clause is one word."""
    out = []
    for text, ms in chunks:
        if played < ms:
            part = played / max(ms, 60 * len(text))
            if any("\u3040" <= c <= "\u9fff" or "\uac00" <= c <= "\ud7af" for c in text):
                out.append(text[:int(len(text) * part)].strip())
            else:
                w = text.split()
                out.append(" ".join(w[:int(len(w) * part)]))
            break
        out.append(text)
        played -= ms
    return " ".join(x for x in out if x)


def quiet_start(pcm, level=650, keep=480):
    """Bytes of near-silence at the start of 16-bit audio, all but the last 20 ms of it."""
    import numpy as np
    loud = np.flatnonzero(np.abs(np.frombuffer(pcm, "<i2").astype(np.int32)) > level)
    return 2 * max(0, int(loud[0]) - keep) if len(loud) else len(pcm)
