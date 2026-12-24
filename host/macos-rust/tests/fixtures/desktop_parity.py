"""Writes desktop-parity.json: what the Python prototype of computer use gives for a set of inputs, so the Rust port
(src/desktop.rs, src/desktop/) is checked against the Python functions themselves. One section per group of
functions; each names them.

The prototype was never part of the Python host; its files are kept beside this one, in desktop_prototype. Rerun this
after changing the cases, from the repository root:

    PYTHONPATH=. python3.12 host/macos-rust/tests/fixtures/desktop_parity.py
"""
import itertools
import json
from pathlib import Path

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

OUT.write_text(json.dumps(cases, ensure_ascii=False, separators=(",", ":")) + "\n", encoding="utf-8")
print({k: len(v) for k, v in cases.items()}, "->", OUT.name)
