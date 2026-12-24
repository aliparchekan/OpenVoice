"""Writes talk-parity.json: what the prototype's rules for talking with the Agent (talk_prototype.py, beside this
file) give for a set of cases, so the Rust port (src/talk.rs) is checked against the functions themselves.

Run from the repository root with the host's Python (CI's 3.12) and numpy, after any change to the cases here:

    PYTHONPATH=. python3.12 host/macos-rust/tests/fixtures/talk_parity.py
"""
import json
import struct
from pathlib import Path

import talk_prototype as talk

OUT = Path(__file__).with_name("talk-parity.json")

SAID = ["Yeah.", "Okay. Okay.", "mm-hm", "嗯嗯", "", "Okay, stop.", "yeah", "Yes", "uh-huh", "Right, right.", "I see.", "Oh, okay.", "Okay then, read it.", "no", "Hmm.",
        "好的", "好的，继续", "对对对", "Wow, really?", "Stop.", "MM", "…", "?!", "ok ok ok", "Sure thing", "um", "Um, what?", "是啊", "cool", "Cool beans", "Nice!", "great", "uh", "o k"]
ENDS = ["Should I use a?", "Can you tell me about?", "I went to the", "What is.", "How are you?", "What is it like?", "Where are you from?", "", "I want to go to", "Who is it from?",
        "And then...", "Well,", "Tell me because", "It's mine", "So", "That is so", "I’m", "What's it about", "Read the email from", "Send it to Dana", "if", "Maybe…", "The", "I think I should",
        "Where is that", "He said that", "Is it like that", "…", "?", "It was my"]
TEXTS = ["Yes, cats are easier, and", "Go at 3.5 km", "One, two, three", "今天天气很好，我们", "Hello! How can I help you today?", "Sure. I can do that. Give me a moment",
         "Once upon a time, in a quiet village nestled between misty mountains, there was a clockmaker named Elara. Her shop was small.", "No.", "Well; yes: it is. Go on",
         "It costs $3.50, which is fine. Next!", "好的。我来处理，请稍等！然后呢", "A, b, c, d. E", "Dr. Smith said hi. Then he left.", "Wait...what? Yes.", "One two three, four five six seven, eight.",
         "Dana Park, meeting rescheduled. Hi Sam,the meeting moved", "", "   ", "No punctuation at all here", "Yes,\nit is.\nReally", "这是，好的，没问题。行"]
MARKS = ["Great! 🚗 It’s **20°C**, 好的", "# Title\n\n- one\n- two", "`code` and _emphasis_ and *stars*", "Café déjà vu", "A\u0301 b", "Smile 😀👍🏽 done", "Price: ^5 ~ 3", "a   b\t\nc", "™ © ® ✓ →",
         "Temperature 20°C or 68°F", "Why don't scientists trust atoms? 😄", "x² + y³", "¨ ´ ` ˜", "", "🙂", "Tabs\tand\u00a0spaces"]
VOICE = ["Budget meeting moved. From: Dana Kowalski. 10:42.", "Due at 09:05, or 14:00, or 5:30 PM, or 10:00.", "Call me at 416-555-0199 after 5 pm.", "It costs $1,250.50, due on 3/15.",
         "Send it to dana@example.com.", "The latest release is v0.5.", "The file is in ~/Documents/reports/2026.", "It takes approx. 3 hrs, i.e. a while.",
         "12 times 8 is 96, and 70% is fine at 23°C on 2026-12-23.", "I am here; the ratio is 16:9:4 and and/or works.", "会议改到 10:42 了。", "From HR Team. Hr. Vs. nobody, 3 mins.",
         "$1 or $2.05 or $1000000 or $999,999.99 or $12.345 or $1,2505", "Meet at 0:05, 12:00 am, 12:00, 23:59, 24:00, 7:60, 9:00 p.m. sharp", "v1.2.3 and V2.0 and v10 and rev2.1", "Dates 12/8/2026, 1/2, 31/12, 2026/12/23 and 5/6.",
         "Ring 416.555.0199 or 416 555 0199 or 4165550199", "a.b+c@mail.example.co.uk, x@y", "e.g. this, vs. that, approx. 5 hr, 10 mins, 2 hrs.", "It is 7PM, 7 pm., 11a.m. and 3 P.M.", "1 hr, 2 hrs, 3 mins later; chr and mins alone",
         "~/a/b and x/y/z and 1/x", "Version v0.05 costs $0.99", "At 10:5 or 1:234 or 100:20", "", "No figures here.", "His email is first.last@uni.edu.", "The score was 3:0 at 15:30.", "Pay $5, $50, $500, $5,000.", "It cost $99999999999999999999 or $0000001 or $0000000000000000000012.50."]
WHEN = ["2026-12-23 17:00", "2026-12-24T09:05", "2026-13-45 99:00", "2026-12-23", "2026-02-29 10:00", "2028-02-29 00:00", "2026-12-23 12:30:59", "tomorrow at 5", "2026-01-01 12:00", "1999-07-04 23:59", "2026-12-23 5:00", "0000-01-01 00:00"]
ACTIONS = [dict(name="create_reminder", arguments=dict(title="Send slides to Dana", due="2026-12-23 17:00", in_minutes=0)), dict(name="create_reminder", arguments=dict(title="Call Sam", due="", in_minutes=10)),
           dict(name="run_shortcut", arguments=dict(name="Morning")), dict(name="open_url", arguments={}), dict(name="open_url"), dict(kind="app", label="Let the agent use Outlook?", name="do_on_mac"),
           dict(kind="plan", label="Open Mail and read the newest message ", name="do_on_mac"), dict(name="make_folder", arguments=dict(name="x" * 200)), dict(name="set_volume", arguments=dict(level=7, mute=False, note=None)),
           dict(name="ring", arguments=dict(who="Sam")), dict(name="set_volume", arguments=dict(level=0, mute=False)),
           dict(name="set_volume", arguments=dict(level=3, mute=True, fade_seconds=1.5)), dict(name="clear_list", arguments=dict(items=[], name="", force=False)), dict(name="send_message", arguments=dict(to="Dana", text="", when="2026-12-24T09:05", urgent=True)),
           dict(kind="plan", label="x" * 400, name="do_on_mac"), dict(name="note", arguments=dict(text="é" * 200, title="Zürich"))]
HEARD = [([["a b", 100], ["c d e f", 420]], 310), ([["Hello there.", 900]], 0), ([["Hello there.", 900]], 450), ([["Hello there.", 900]], 900), ([["One two three four five six", 100]], 50), ([], 100),
         ([["A.", 300], ["B c d.", 600], ["E f.", 400]], 1000), ([["好的，我来处理。", 1200]], 600), ([["好的，我来处理。", 1200]], 100), ([["A.", 300], ["明天 call Sam 好吗", 2000]], 1300),
         ([["안녕하세요 반갑습니다", 1500]], 500), ([["x", 0]], 0), ([["a b c", 250.5]], 125.25)]
ECHO = [("send me your slides for the Thursday demo", "Hi Sam, could you send me your slides for the Thursday demo by Wednesday at five?"), ("Wait, which Thursday?", "your slides for the Thursday demo"), ("Stop.", "Stop it now"),
        ("", "anything"), ("No, read me the other one instead", "I need to merge them before the dry run."), ("the the the", "the"), ("Merge them before the dry run.", "I need to merge them before the dry run."),
        ("好的 好的", "好的 没问题"), ("Do not send the email to Dana.", "I will send the email to Dana."), ("今天天气很好", "今天天气很好"),
        ("Don't send it to Dana", "I will not send it to Dana"), ("Stop, send the email to Dana", "I will send the email to Dana."), ("别发给他", "我会发给他"),
        ("我会发给他", "好的，我会发给他。"), ("取消发送邮件", "我来发送邮件"), ("send the email to Dana", "I will send the email to Dana."), ("Hello World", "hello world again"), ("a b c d e f g h i j", "a b c d e f g")]
PCM = [[0] * 1000 + [8192] * 10, [0] * 5, [700] * 3, [0] * 100 + [-651] + [0] * 5, [650, -650, 651], []]

def clauses(text):
    out, buf, first = [], text, True
    while (part := talk.split_clause(buf, first))[0]:
        out.append(part[0]); buf, first = part[1], False
    return dict(text=text, first=list(talk.split_clause(text, True)), later=list(talk.split_clause(text, False)), all=out, rest=buf)

json.dump(dict(
    source="talk_prototype.py, written by talk_parity.py with Python 3.12.",
    backchannel=[dict(text=t, bare=talk.bare(t), is_backchannel=talk.is_backchannel(t)) for t in SAID],
    unfinished=[dict(text=t, sounds_unfinished=talk.sounds_unfinished(t)) for t in ENDS],
    clauses=[clauses(t) for t in TEXTS],
    speakable=[dict(text=t, speakable=talk.speakable(t)) for t in MARKS + TEXTS],
    for_voice=[dict(text=t, for_voice=talk.for_voice(t)) for t in VOICE],
    number=[dict(n=n, words=talk.number(n)) for n in (0, 7, 13, 19, 20, 21, 40, 99, 100, 101, 110, 342, 999, 1000, 1001, 1250, 20000, 999999)],
    when=[dict(value=v, when=talk.when(v)) for v in WHEN],
    # order: the names of what the action is given, as written (a JSON object read in Rust has lost it)
    question=[dict(action=a, order=list(a.get("arguments") or {}), question=talk.question(a)) for a in ACTIONS],
    heard=[dict(chunks=c, played=p, heard=talk.heard_text([tuple(x) for x in c], p)) for c, p in HEARD],
    echo=[dict(heard=h, said=s, echo=talk.echo(h, s)) for h, s in ECHO],
    quiet_start=[dict(samples=s, start=talk.quiet_start(struct.pack(f"<{len(s)}h", *s))) for s in PCM],
), OUT.open("w", encoding="utf-8"), ensure_ascii=False, indent=1)
print("written", OUT)
