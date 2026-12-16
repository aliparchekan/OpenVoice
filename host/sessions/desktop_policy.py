"""Computer-use policy: what the agent may do on the Mac, decided before every action (Labs).

The never list holds in every approval mode. Approval is keyed on the bundle id: an app's display name is localized
and can be shared by two apps, so it never decides anything. Pure functions, no I/O."""
import re
from dataclasses import dataclass
from typing import Literal

Verdict = Literal["allow", "ask_app", "ask_action", "refuse"]

RISKY_WORDS = frozenset({
    "send", "submit", "post", "publish", "buy", "pay", "order", "checkout", "delete", "remove", "empty trash",
    "sign out", "log out", "发送", "提交", "发布", "购买", "支付", "下单", "删除", "移除", "退出登录"})

_NEVER_PREFIXES = ("com.apple.systempreferences", "com.apple.keychainaccess")
_NEVER_BUNDLES = ("dev.openvoice.app", "com.openjiuwen.cua")
_NEVER_PROCESSES = ("usernotificationcenter", "universalaccessauthwarn")  # macOS permission dialogs
_COMPOSE = ("compose", "reply", "new message", "写邮件", "回复", "新邮件")
_RETURN_KEYS = ("return", "enter")

# English entries match whole tokens (identifiers like send_button or sendButton are split first); CJK entries match as
# substrings (no spaces between words).
_ENGLISH = tuple(w for w in RISKY_WORDS if w.isascii())
_CJK = tuple(w for w in RISKY_WORDS if not w.isascii())
_CAMEL = re.compile(r"(?<=[a-z0-9])(?=[A-Z])|(?<=[A-Z])(?=[A-Z][a-z])")


def _tokens(label: str) -> str:
    """Lowercase words of a label, space-padded so a phrase like " sign out " matches consecutive tokens."""
    return " " + " ".join(re.findall(r"[a-z0-9]+", _CAMEL.sub(" ", label).lower())) + " "


@dataclass(frozen=True)
class Target:
    bundle_id: str
    role: str = ""
    name: str = ""
    identifier: str = ""
    window_title: str = ""


def _never(target: Target) -> str:
    bundle = target.bundle_id.lower()
    if bundle.startswith(_NEVER_PREFIXES) or bundle in _NEVER_BUNDLES or bundle.endswith(_NEVER_PROCESSES):
        return "This app is off limits to the agent."
    if target.role.lower() == "axsecuretextfield" or "password" in f"{target.role} {target.name} {target.identifier}".lower():
        return "The agent never touches password fields."
    return ""


def _risky(action: str, target: Target, text: str) -> bool:
    if "click" in action:
        labels = (target.name, target.identifier)
        return any(w in _tokens(x) for x in labels for w in map(" {} ".format, _ENGLISH)) or any(
            w in x for x in labels for w in _CJK)
    if action == "press_key":  # text carries the key, e.g. "return" or "cmd+return"
        key = text.lower().rsplit("+", 1)[-1].strip()
        where = f"{target.window_title} {target.role}".lower()
        return key in _RETURN_KEYS and any(w in where for w in _COMPOSE)
    return False


def check(action: str, target: Target, *, approval: str, approved: set[str], text: str = "") -> tuple[Verdict, str]:
    """Verdict for one action plus a short reason for the user. `text` is the key for press_key; typed text is never
    inspected here."""
    if reason := _never(target):
        return "refuse", reason
    auto = approval == "auto"
    if target.bundle_id not in approved and not auto:
        return "ask_app", "Allow the agent to use this app?"
    if _risky(action, target, text) and not auto:
        return "ask_action", "This looks like it sends, buys or deletes something. Go ahead?"
    return "allow", ""
