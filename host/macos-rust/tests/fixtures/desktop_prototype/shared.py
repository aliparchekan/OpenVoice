"""What the prototype's computer use took from other files of its host, as it was there. See __init__.py."""
import json
import os
from typing import Annotated, Literal

from pydantic import Field, StringConstraints

from host.sessions.notes import noted_key
from host.sessions.options import Fields

BUNDLE_ID, MAX_APPS = r"^[A-Za-z0-9.\-]{1,200}$", 100  # the app checks "always" apps against the same rule


class ComputerOptions(Fields):
    """Labs: let Agent mode operate Mac apps. Off unless the user turns it on."""
    enabled: bool = False
    input: Literal["background", "foreground"] = "background"
    approval: Literal["task", "auto"] = "task"
    apps: list[Annotated[str, StringConstraints(pattern=BUNDLE_ID)]] = Field(
        default_factory=list, max_length=MAX_APPS)  # bundle ids approved "always"


class WorkerError(Exception):
    def __init__(self, code: str, detail: str = ""):
        super().__init__(f"{code}: {detail}")
        self.code, self.detail = code, detail


def cua_images():
    """The computer-use model accepts screenshots (OPENVOICE_CUA_IMAGES=1); otherwise it gets text only."""
    return os.environ.get("OPENVOICE_CUA_IMAGES") == "1"


def as_mac_calls(history, answers):
    """History messages with each answer a Mac task gave (`answers`: their hashes) preceded by its do_on_mac call
    and result."""
    out = []
    for i, t in enumerate(history):
        if t["role"] == "assistant" and noted_key(t["content"]) in answers and out and out[-1]["role"] == "user":
            cid = f"mac-{i}"
            out += [{"role": "assistant", "content": "", "tool_calls": [{"id": cid, "type": "function", "function": {
                        "name": "do_on_mac", "arguments": json.dumps({"task": out[-1]["content"]})}}]},
                    {"role": "tool", "tool_call_id": cid, "content": t["content"]}]
        out.append(t)
    return out


def mac_prompt(system):
    """The instructions for respond mode with actions (host.sessions.prompts.respond) as the prototype wrote them
    with do_on_mac offered: its one sentence more, at the end of the part on actions."""
    after = "never say it is done unless a tool result says so."
    assert system.count(after) == 1
    return system.replace(after, after + (
        " When the user names an app on their Mac or asks for something done in one, call do_on_mac "
        "with only that request, even if you could answer it yourself."))
