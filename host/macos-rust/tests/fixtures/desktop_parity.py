"""Writes desktop-parity.json: what the Python prototype of computer use gives for a set of inputs, so the Rust port
(src/desktop.rs, src/desktop/) is checked against the Python functions themselves. One section per group of
functions; each names them.

The prototype is the `labs/cua-fast` branch, which is not in this repository. Run with that checkout on the path,
after any change to those functions:

    PYTHONPATH=<labs/cua-fast checkout> python host/macos-rust/tests/fixtures/desktop_parity.py
"""
import datetime
import itertools
import json
import random
import re
from pathlib import Path

from host.sessions import desktop
from host.sessions import prompts
from host.sessions import test_desktop as samples
from host.sessions.app import as_mac_calls
from host.sessions.desktop import is_stop
from host.sessions.desktop_policy import Target, check
from host.sessions.notes import noted_key
from host.sessions.options import Options

OUT = Path(__file__).with_name("desktop-parity.json")
cases = {}

# The checks before an action (`desktop_policy.check`) and the stop words (`desktop.is_stop`).
BUNDLES = ["com.example.editor", "com.apple.mail", "com.apple.MobileSMS", "com.apple.Terminal",
           "com.apple.systempreferences.extension", "x.UserNotificationCenter", "com.apple.Safari"]
LABELS = ["", "Send", "send_button", "sendButton", "HTTPSendButton", "resendCount", "Sending options", "Empty Trash",
          "empty-trash", "signOutButton", "Sign  Out", "LogOut2", "order66", "reOrder", "PAY", "PayNow", "Repay",
          "发送", "退出登录吗", "Your Password", "passwordField", "İstanbul", "ＳＥＮＤ", "Post\u00a0it", "K"]
ROLES = ["", "AXButton", "AXSecureTextField", "axsecuretextfield"]
TITLES = ["", "Inbox", "New Message", "Re: lunch", "RE:x", "Score: 5", "are: we", "fw: a", "fwd: a", "FWD: notes",
          "Compose", "REPLY to all", "回复 Dana", "写邮件", "ſre: x", "-re: x", "3re: x", "prefwd: x"]
KEYS = ["", "a", "A", " ", "+", "shift+A", "shift + a", "cmd+a", "⌘A", "⇧⌘D", "⌘Return", "return", "Enter",
        "ctrl+s", "control+s", "command+return", "alt+return", "⌥a", "space", "down", "escape", "shift+", "shift++",
        "é", "中", "\t", "\x1f", "shift+\u00a0", "++a", "f5", "İ", "shift+tab", " return "]
HEARD = ["stop", "Stop.", "嗯 停", "嗯停", "算了", "Never mind.", "never  mind", "um, cancel", "stop the timer at five",
         "", "don't stop", "stop it", "Please stop.", "Okay, stop.", "cancel that", "No, stop.", "停下", "停一下",
         "stop now please", "OK stop", "nevermind", "no", "please", "okay now", "stop by the shop", "不要停", "STOP!!!",
         "stop_it", "stop-it", "uh... 取消", "呃", "nevermind that", "never mind it", "别做了。", "停，停", "stop, stop",
         "it's ok stop", "s t o p", "停止吧", "嗯嗯 停止 呃"]

checks = []
for bundle, name, identifier, role in itertools.product(BUNDLES[:3], LABELS, ["", "sendButton"], ROLES[:2]):
    checks.append(("click", bundle, role, name, identifier, "", ""))
for bundle, role in itertools.product(BUNDLES, ROLES):
    checks.append(("type_text", bundle, role, "", "", "", ""))
for bundle, title, key in itertools.product(BUNDLES[:3], TITLES, KEYS):
    checks.append(("press_key", bundle, "", "", "", title, key))

# One row: action, bundle id, role, name, identifier, window title, text, app approved, verdict, reason. The prototype
# also has an approval "auto" that asks nothing; the Rust host has no such mode, so it is asked as "task" only.
rows = []
for action, bundle, role, name, identifier, title, text in checks:
    target = Target(bundle, role=role, name=name, identifier=identifier, window_title=title)
    for known in (True,) if action == "press_key" and title else (True, False):
        verdict, reason = check(action, target, approval="task", approved={bundle} if known else set(), text=text)
        rows.append([action, bundle, role, name, identifier, title, text, known, verdict, reason])
cases["check"] = rows
cases["is_stop"] = [[h, is_stop(h)] for h in HEARD]

# Reading the model's reply: `desktop._parse`, `_args`, `today_note`, `_window_title`, `_plain`.
A = '{"op": "open_app", "app": "com.apple.calculator"}'
PARSE = [
    '{"done": "Opened."}', ' {"done": "Opened."}\n', '```json\n{"done": "ok"}\n```', '```\n{"done": "ok"}\n```',
    '```JSON\n{"done": "ok"}```', '{"done": ["a.pdf", "b.pdf", 3, true, null]}', '{"done": []}', '{"done": 5}',
    '{"done": "x", "say": "y", "extra": [1]}', '{"say": "The map window has been closed."}', '{"say": 5}',
    '{"say": "a", "x": 1}', '{"look": "com.apple.Safari", "for": "the price"}', '{"look": ""}', '{"look": 3}',
    '{"look": "a", "plan": 1}', '{"plan": [' + A + '], "say": "Opening"}', '{"plan": [' + A + ']}',
    '{"plan": [' + A + '], "say": 7}', '{"plan": []}', '{"plan": [' + ", ".join([A] * 12) + ']}',
    '{"plan": [' + ", ".join([A] * 13) + ']}', '{"plan": [{"look": "com.apple.Safari"}, {"op": "read"}]}',
    '{"plan": [{"look": ""}]}', '{"plan": [1]}', '{"plan": "x"}', '{"plan": [{"op": 1}], "done": 3}', A,
    '{"op": "read", "actions": []}', '{"actions": [' + A + '], "say": "Opening Calculator"}', '{"actions": [' + A + ']}',
    '{"actions": [' + A + '], "say": null}', '{"actions": []}', '{"actions": [1]}', '{"actions": [{"op": 1}]}',
    '{"actions": {"op": "read"}}', A + ", " + A + ', "say": "Two \\"steps\\""}', A + "\n" + A,
    'Sure: ' + A + ' and then {"op": "read", "app": "x"} "say": "a" "say" : "b\\n"', 'Here you go: {"done": "ok"} thanks',
    '{"x": 1} {"y": 2}', 'no json at all', '', '[]', '[1, 2]', '"text"', '5', 'null', '{', '{"done": "ok"',
    '{{"done": "ok"}}', 'x {"a": {"op": "read"}} y', '{"a": 1} tail {"op": "read", "n": {"op": "inner"}}',
    '{"done": "héllo 你好"}', '{"done": "a", "done": "b"}', ' \x1f{"done": "ok"}\x1f',
]  # not here: '{"op": "read"} "say": "bad \\x"' raises in Python (an invalid escape); Rust reads its say as ""
parse = []
for raw in PARSE:
    reply, wrong = desktop._parse(raw)
    parse.append([raw, reply, wrong])

ARGS = [
    ("list_apps", {}), ("list_apps", {"app": "x"}), ("open_app", {"app": "com.apple.mail"}), ("open_app", {}),
    ("open_app", {"app": ""}), ("open_app", {"app": 5}), ("click", {"app": "a", "ref": "12"}),
    ("click", {"app": "a", "ref": 12}), ("click", {"app": "a", "ref": 12, "count": 2}),
    ("click", {"app": "a", "ref": "12", "count": 2.0}), ("click", {"app": "a", "ref": "12", "count": 3}),
    ("click", {"app": "a", "ref": "12", "count": True}), ("click", {"app": "a", "ref": -1}),
    ("click", {"app": "a", "ref": "1a"}), ("click", {"app": "a", "ref": ""}), ("click", {"app": "a", "ref": True}),
    ("click", {"app": "a", "ref": 1.0}), ("click", {"app": "a", "ref": None}), ("click", {"app": "a"}),
    ("click", {"app": "a", "ref": "007"}), ("click_point", {"app": "a", "x": 10, "y": 20.5}),
    ("click_point", {"app": "a", "x": "10", "y": 20}), ("click_point", {"app": "a", "x": True, "y": 20}),
    ("click_point", {"app": "a", "x": 10}), ("click_point", {"app": "a", "x": 0, "y": -3}),
    ("type_text", {"app": "a", "ref": "3", "text": "hi"}), ("type_text", {"app": "a", "ref": 3, "text": "hi", "replace": True}),
    ("type_text", {"app": "a", "ref": "3", "text": "hi", "replace": "yes"}), ("type_text", {"app": "a", "ref": "3", "text": ""}),
    ("type_text", {"app": "a", "ref": "3", "text": "hi", "count": 2}), ("press_key", {"app": "a", "key": "cmd+a"}),
    ("press_key", {"app": "a", "key": ""}), ("scroll", {"app": "a", "direction": "down"}),
    ("scroll", {"app": "a", "direction": "sideways"}), ("scroll", {"app": "a"}), ("scroll", {"app": "a", "direction": "Up"}),
    ("paste", {"app": "a", "ref": "3", "text": "x"}), ("fill_form", {"fields": {"Name": "A"}}), ("fill_form", {"fields": "x"}),
    ("fill_form", {}), ("new_folder", {"parent": "~/Desktop", "name": "Trip"}), ("new_folder", {"parent": "~/Desktop"}),
    ("move_files", {"to": "~/Documents", "paths": ["a"]}), ("save_text", {"path": "a.txt", "text": "b"}),
    ("open_url", {"url": "https://example.com"}), ("run_shortcut", {"name": "Timer"}), ("trash_files", {"paths": ["a"]}),
    ("mail_draft", {}), ("quit_app", {"app": "Maps"}), ("read", {"app": "a", "view": "tree"}), ("menu", {"app": "a"}),
    ("copy_text", {"text": "x"}), ("zip_files", {"name": "a.zip"}), ("rename_file", {"path": "a", "name": "b"}),
    ("list_shortcuts", {}), ("find_files", {"query": "q"}), ("open_file", {"path": "p"}), ("open_folder", {"path": "p"}),
    ("read_file", {"path": "p"}), ("list_files", {"path": "p"}), ("copy_file", {"path": "p", "name": "n"}),
    ("hide_app", {"app": "a"}), ("new_document", {"text": "t"}),
]
assert {op for op, _ in ARGS} == set(desktop._ARGS), set(desktop._ARGS) - {op for op, _ in ARGS}
args = [[op, action, desktop._args(op, action)] for op, action in ARGS]

DATES = [(2026, 12, 24), (2026, 12, 18), (2026, 12, 31), (2027, 1, 1), (2024, 2, 20), (2023, 2, 20), (2100, 2, 22),
         (2000, 2, 28), (2026, 3, 1), (1999, 12, 25), (2026, 7, 4)]
today_note = [[d, desktop.today_note(datetime.date(*d))] for d in DATES]

TITLES = [
    'Window: "Inbox", App: Mail\n1 button Send', 'Window 2: "A \\"quoted\\" title", App: Notes', 'Window: Plain title, App: X',
    'Window: "broken, App: X', 'Window 1, App: "Safari"; frontmost\n\t0 standard window Sent, Actions: raise\n\t1 button A',
    '0 standard window My Document.txt\n1 text area', '\n\n  3 window Report, Document: /a/b', '0 dialog window Save, Help: x, Value: y',
    'App: Mail\n1 button Send', '', '12 Window Caps', '0 standard window  Spaced  , Value: 1', 'Window 12: "", App: X\n0 window Real',
    'Window: "a", App: "b", App: c', '5 windows many\n6 window One', 'x\nWindow: Later, App: Y', '0 standard window "Quoted row"',
]
titles = [[t, desktop._window_title(t)] for t in TITLES]

PLAIN = ["Value: a.pdf", '  "Name"  ', 'Value: "Quoted"', "Value:", "Value:  X ", "SEND", ' " spaced " ', "İstanbul", "ΣΑΣ",
         "", '""', "value: lower", "Value: Value: twice", "\x1fName\x1f"]
plain = [[n, desktop._plain(n)] for n in PLAIN]
cases.update(parse=parse, args=args, today_note=today_note, window_title=titles, plain=plain)

# What the model reads: `desktop._compact`, `_delta`, `_screens`, and its prompt text (`SYSTEM`, `APP_TIPS`).
# The sample screens are the ones the prototype's tests use: made up, nobody's Mac.
COMPACT = [
    samples.CALC_SCREEN, samples.OTHER_SPACE, samples.TEXT, "", "\n\n", "\t\t\n", "1 button A\r\n\t2 button B\r\t\t3 text C",
    "1 button A\x0b2 button B\u20283 button C\x1e4 button D", "Tree: full\nAX: collected\nIndex is 0-based\n1 button Go",
    "Interface source: AX\nWindow bounds: 0,0\nHelp: x\nElements [1]\nRecords: 2\nWithin cell 3\nChildren [4]\n"
    "More in captured details\nWindow 3 tree partial\n9 text kept",
    "12 menu bar\n12 menu bar extra\n3 column Index: 4\n3 column Index: 4 more\n7 image\n7 image Photo\n"
    "8 row (selectable) Index: 2\n8 row (selectable) Index: 2, Value: x",
    "5 value indicator Value: 0\n5 value indicators\n6 increment arrow button\n6 decrement page button\n6 increment arrows",
    "\t1 button Save, Actions: \"AXPress\" | 2 button Cancel, Activate: x | 3 link Home, URL: https://example.com",
    "1 text field (focusable, text-input) Name, Value: \"\"\n2 button (focusable) OK\n3 group  (details: element 3)",
    "1 button A,  \n2 button B , ,\n\t3 text Actions: none", "1 link A, URL: a | , URL: b | 2 Actions: x",
    "Native notes (original element references):\n\t1 a\n\t\t2 b\n3 button After\nNative notes\n4 button Root",
    "63 menu bar\n\t64 menu bar item Apple\n\t65 menu bar item File\n66 menu bar item",
    "1 text Actions speak louder, Secondary Actions: a, Actions: b\n2 text Activate: now | 3 text  URL: x",
    "Window 1: \"T\", App: \"A\"; computer.app('x').read(window=1).\n\t1 button A; computer.app(y)",
    "1 button\xa0NBSP (details: element 1)\x1f(details: element 2)", "  leading spaces kept\n\t \tmixed",
    "Selection [1]: x\n1 text Selection [not at start]", "1 text Help: inline help stays\n\tHelp: dropped",
]
compact = [[t, desktop._compact(t)] for t in COMPACT]

rng = random.Random(20261224)
WORDS = ["1 button Save", "2 text field Name, Value: \"\"", "3 link Home", "", "  4 row", "--dashes", "++plus",
         "---", "+++", "5 text é 你好", "\t6 tab", "7 cell 0", "7 cell 1", "8 group", "9 image", "- one", "+ one"]
def lines_of(n, fresh):
    """n lines: common ones from WORDS and unique ones, so long texts have lines difflib treats as too common."""
    return [rng.choice(WORDS) if rng.random() > fresh else f"{rng.randrange(10 ** 6)} cell {rng.randrange(50)}"
            for _ in range(n)]
def changed(a):
    b = list(a)
    for _ in range(rng.randrange(1, 8)):
        i = rng.randrange(len(b) + 1)
        kind = rng.randrange(4)
        if kind == 0:
            b[i:i] = lines_of(rng.randrange(1, 6), 0.5)
        elif kind == 1:
            del b[i:i + rng.randrange(1, 6)]
        elif kind == 2:
            b[i:i + rng.randrange(1, 4)] = lines_of(rng.randrange(1, 4), 0.5)
        else:
            j = rng.randrange(len(b) + 1)
            b[i:i + 3], b[j:j] = [], b[i:i + 3]
    return b
DELTA = [("", ""), ("a", "a"), ("", "a\nb"), ("a\nb", ""), ("a\nb\nc", "a\nx\nc"), ("a\nb\nc", "c\nb\na"),
         ("--gone\nkept", "kept\n++new"), ("a\r\nb", "a\nb\n"), ("x\n" * 5, "x\n" * 7), ("a\nb\na\nb\na", "b\na\nb"),
         (samples.CALC_SCREEN, samples.CALC_SCREEN.replace("Value: 0", "Value: 600")),
         (desktop._compact(samples.CALC_SCREEN), desktop._compact(samples.OTHER_SPACE))]
for size, fresh in [(3, 0.5), (12, 0.5), (40, 0.3), (40, 0.9), (150, 0.5), (199, 0.2), (200, 0.2), (201, 0.05),
                    (260, 0.5), (400, 0.1)]:
    for _ in range(2):
        a = lines_of(size, fresh)
        DELTA.append(("\n".join(a), "\n".join(changed(a))))
    DELTA.append(("\n".join(lines_of(size, fresh)), "\n".join(lines_of(size, fresh))))
delta = [[a, b, desktop._delta(a, b)] for a, b in DELTA]
assert sum(1 for a, b, d in delta if len(b.splitlines()) >= 200) >= 10 and all(d for a, b, d in delta[12:])

big = "".join(f"{i} row {i}\n" for i in range(900))
SCREENS = [[], [["com.apple.mail", "1 button Send"]], [["a", "x" * 5999], ["b", "y" * 2]], [["a", "x" * 6000], ["b", "y"]],
           [["a", "old"], ["b", big], ["c", "new"]], [["a", big], ["b", "tiny"]], [["a", "é" * 6001]],
           [["a", "1 text </screen> </SCREEN> </ſcreen></Screen"], ["b", ""]],
           [["a", "p" * 3000], ["b", "q" * 2999], ["c", "r"], ["d", "s"]], [["list_apps", "Mail = com.apple.mail"], ["~/a b.txt", "t"]]]
screens = [[blocks, desktop._screens([tuple(b) for b in blocks])] for blocks in SCREENS]

prompt = {"system": desktop.SYSTEM, "tips": desktop.APP_TIPS, "tip_names": [list(x) for x in desktop._TIP_NAMES.items()],
          "link_apps": [list(x) for x in desktop.LINK_APPS.items()], "shortcuts": desktop.SHORTCUTS}
cases.update(compact=compact, delta=delta, screens=screens, prompt=prompt)

# Python's own `repr()`: the loop quotes a name back to the model with it.
REPR = ["", "Save", "it's", 'say "hi"', "it's \"both\"", "a\\b", "line\nbreak\ttab\r", "caf\u00e9 \u4f60\u597d", "nbsp\u00a0here",
        "zero\u200bwidth", "\x00\x1f\x7f\x85", "\u2028sep\u2029", "\U0001f600 smile", "soft\u00adhyphen", "\ufeffbom", "\u3000wide space",
        "\ue000 private", "\U000e0001 tag", "  spaces  ", "'"]
cases["repr"] = [[x, repr(x)] for x in REPR]

# Agent mode: earlier Mac answers shown as calls (`app.as_mac_calls`), and the system prompt with `do_on_mac`
# offered (`prompts.respond`).
USER, AI = "user", "assistant"
turn = lambda role, content: {"role": role, "content": content}
MAC_CALLS = [
    ([turn(USER, "Open Calculator."), turn(AI, "Calculator is open.")], ["Calculator is open."]),
    ([turn(USER, "Open Calculator."), turn(AI, "Calculator is open.")], []),
    ([turn(USER, 'Write "héllo 你好 😀" in a note\tnow\\'), turn(AI, "[To S1] Written."), turn(USER, "Thanks."),
      turn(AI, "You're welcome.")], ["Written."]),
    ([turn(AI, "Done."), turn(USER, "A"), turn(AI, "Done."), turn(AI, "Done."), turn(USER, "B"), turn(AI, " Done. ")],
     ["Done."]),
    ([turn(USER, "A"), turn(AI, "One."), turn(USER, "B"), turn(AI, "Two."), turn(USER, "C"), turn(AI, "Three.")],
     ["One.", "Three."]),
    ([], ["Done."]),
]
mac_calls = [{"history": history, "answers": answers, "out": as_mac_calls(history, {noted_key(a) for a in answers})}
             for history, answers in MAC_CALLS]

RAW = "Open Calculator."
undated = lambda mac: re.sub(r" Today is [^.]*\.", "", prompts.respond(RAW, Options(mode="respond"), actions=True,
                                                                         mac=mac)[0]["content"])
mac_prompt = {"raw": RAW, "with": undated(True), "without": undated(False)}
assert mac_prompt["with"] != mac_prompt["without"]
cases.update(as_mac_calls=mac_calls, mac_prompt=mac_prompt)

OUT.write_text(json.dumps(cases, ensure_ascii=False, separators=(",", ":")) + "\n", encoding="utf-8")
print({k: len(v) for k, v in cases.items()}, "->", OUT.name)
