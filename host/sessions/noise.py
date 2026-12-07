"""Sounds the recogniser writes as words: a cough or a sneeze comes back as "Cough." or "(coughs)"."""
import re

# A clause made only of these is dropped ("Cough. Book a room." -> "Book a room."); "I have a cough" is kept.
# "coff", "cuff", "calf": how Qwen3-ASR writes a cough; dropped only when the clause is nothing else.
NOISE_WORDS = {"cough", "coughs", "coughing", "coff", "koff", "cuff", "calf", "sneeze", "sneezes", "sneezing", "achoo",
               "ahem"}
# Inside brackets more words mark a sound, not speech: "(clears throat)", "[laughs]", "[咳嗽]".
TAG_WORDS = NOISE_WORDS | {"clears", "clearing", "throat", "laughs", "laughing", "laughter", "sighs", "sniffs", "noise",
                           "inaudible", "silence", "咳", "咳嗽", "笑", "笑声", "掌声", "噪音", "清嗓子"}
CJK_NOISE = re.compile(r"咳+|咳嗽|阿嚏|啊嚏")
# An utterance that is only hesitation ("嗯。", "Um, uh.") is noise; inside a sentence it stays for clean-up.
HESITATION = re.compile(r"[呃嗯额]+|u+h+m*|u+m+|a+h+|e+r+m*|h+m+|m{2,}")
SOUND_TAG = re.compile(r"[(\[（【]\s*([^()\[\]（）【】]{1,40}?)\s*[)\]）】]")
CLAUSE_END = re.compile(r"([.!?。！？,，;；、]+)")


def noise_only(chunk, allowed=NOISE_WORDS):
    words = re.findall(r"[^\W_]+", chunk.casefold())  # digits count: "123." is speech
    return bool(words) and all(w in allowed or CJK_NOISE.fullmatch(w) for w in words)


def without_noise(raw):
    """raw without cough and sneeze clauses or sound tags; "" when that is all it was, or only hesitation."""
    words = re.findall(r"[^\W_]+", raw.casefold())
    if all(w in NOISE_WORDS or CJK_NOISE.fullmatch(w) or HESITATION.fullmatch(w) for w in words):
        return ""
    text = SOUND_TAG.sub(lambda m: " " if noise_only(m.group(1), TAG_WORDS) else m.group(0), raw)
    parts = CLAUSE_END.split(text) + [""]  # clause, its punctuation, clause, its punctuation, ...
    kept = "".join(parts[i] + parts[i + 1] for i in range(0, len(parts) - 1, 2) if not noise_only(parts[i]))
    kept = re.sub(r"\s{2,}", " ", kept).strip().lstrip(".,;!?。，；、！？ ")
    if kept[-1:] in {",", "，", "、", ";", "；"}:  # the last clause was dropped: end as the raw text ended
        kept = kept[:-1] + (raw.rstrip()[-1:] if raw.rstrip()[-1:] in ".!?。！？" else "")
    if kept and raw[:1].isupper():
        kept = kept[0].upper() + kept[1:]
    return kept
