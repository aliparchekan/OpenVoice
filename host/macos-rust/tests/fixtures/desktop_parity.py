"""Writes desktop-parity.json: what the Python prototype of computer use gives for a set of inputs, so the Rust port
(src/desktop.rs, src/desktop/) is checked against the Python functions themselves. One section per group of
functions; each names them.

The prototype was never part of the Python host; its files are kept beside this one, in desktop_prototype. Rerun this
after changing the cases, from the repository root:

    PYTHONPATH=. python3.12 host/macos-rust/tests/fixtures/desktop_parity.py
"""
import datetime
import itertools
import json
from pathlib import Path

from desktop_prototype import desktop
from desktop_prototype.desktop import is_stop
from desktop_prototype.desktop_policy import Target, check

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

OUT.write_text(json.dumps(cases, ensure_ascii=False, separators=(",", ":")) + "\n", encoding="utf-8")
print({k: len(v) for k, v in cases.items()}, "->", OUT.name)
