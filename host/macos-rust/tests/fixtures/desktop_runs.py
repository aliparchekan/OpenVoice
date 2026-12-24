"""Writes desktop-runs.json: every run of the Python prototype's computer-use task loop (`DesktopTask.run`,
host/sessions/desktop.py) that the Python prototype's own tests make, recorded call by call, so the Rust loop
(src/desktop/task.rs) can be replayed against them: the same worker results, model replies and answers must lead to
the same calls, the same text for the model, the same events and the same end.

The tests run here on a clock that only sleeps move, three times: with reads that take no time, 0.25 s and 1.2 s.
A test written for the prototype's approval "auto" (ask nothing) runs as "task" with every question answered yes.
So their own asserts may fail; what the loop did is recorded all the same. A run is left out when a test changed
the task's state or the loop's limits by hand (the Rust loop cannot be set up that way), or when it did not end.
The apps, names and addresses in the tests are made up.

The Python side is the `labs/cua-fast` branch. Run with that checkout on the path, after any change to the loop:

    PYTHONPATH=<labs/cua-fast checkout> python host/macos-rust/tests/fixtures/desktop_runs.py
"""
import asyncio
import contextlib
import contextvars
import copy
import datetime
import hashlib
import io
import itertools
import json
import os
import types
from pathlib import Path

import httpx
import pytest

from host import router
from host.sessions import desktop, test_desktop
from host.sessions.desktop import DesktopTask
from host.sessions.desktop_client import WorkerError

OUT = Path(__file__).with_name("desktop-runs.json")
TODAY = (2026, 12, 24)
LIMITS = {k: v for k, v in vars(desktop).items() if k.isupper() and isinstance(v, (int, float))}
WAITS = ("SIGNAL_SECONDS", "SETTLE_S", "TYPED_WAIT_S")  # the tests shorten these for the real clock; here they stand
RUNS, current = [], contextvars.ContextVar("run", default=None)


class clock:
    now, read_s = 0.0, 0.0


class Date(datetime.date):
    @classmethod
    def today(cls):
        return cls(*TODAY)


async def sleep(seconds):
    if (run := current.get()) is not None:
        run["events"].append(["sleep", seconds])
    clock.now += seconds
    await real_sleep(0)


real_sleep = asyncio.sleep
desktop.time = types.SimpleNamespace(monotonic=lambda: clock.now)
desktop.datetime = types.SimpleNamespace(date=Date, timedelta=datetime.timedelta)
desktop.asyncio = types.SimpleNamespace(**{k: getattr(asyncio, k) for k in dir(asyncio) if not k.startswith("__")})
desktop.asyncio.sleep = sleep


def digest(messages):
    """What the model was sent, short: the Rust side hashes its own messages the same way."""
    text = json.dumps(messages, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
    return hashlib.sha256(text.encode()).hexdigest()[:16]


def state(task):
    """The task's own plain values, to see whether a test set any by hand."""
    out = {}
    for key, value in vars(task).items():
        if key in ("_said", "_heard", "_rec", "_before"):
            continue  # say() changes these, and it is recorded
        try:
            out[key] = json.dumps(value, sort_keys=True)
        except TypeError:
            pass
    return out


EXTRA = itertools.count(1)
plain = {k: getattr(DesktopTask, k) for k in ("__init__", "run", "stop", "say")}


def init(self, task, opts, *, worker, client, route, emit, ask, session_apps):
    events = []
    # "test_desktop.py::test_name (call)"; the runs below are "extra 1", "extra 2", ...
    name = os.environ.get("PYTEST_CURRENT_TEST", "").split("::")[-1].split(" ")[0] or f"extra {next(EXTRA)}"
    self._rec = {"test": name, "task": task, "input": opts.input, "apps": list(opts.apps), "session_apps": sorted(session_apps),
                 "events": events}
    if opts.approval == "auto":
        # The prototype's "auto" asks nothing. The Rust host has no such mode, so such a test is run as "task" with
        # every question answered by its mildest yes: the same actions, and the questions are recorded too.
        opts = opts.model_copy(update={"approval": "task"})

        async def ask(kind, label, choices):
            return choices[0]

    class Worker:
        async def call(_, op, **args):
            entry = ["worker", op, copy.deepcopy(args), None, 0.0]
            events.append(entry)
            try:
                out = await worker.call(op, **args)
            except WorkerError as e:
                entry[3] = {"error": e.code}
                raise
            if op == "read":
                entry[4] = clock.read_s
                clock.now += clock.read_s
            entry[3] = {"ok": copy.deepcopy(out)}
            return out

    class Client:
        async def post(_, url, **kw):
            body = kw["json"]
            last = body["messages"][-1]["content"]
            entry = ["model", digest(body["messages"]), last, body.get("max_tokens"), None, None]
            events.append(entry)
            try:
                r = await client.post(url, **kw)
            except httpx.HTTPError:
                entry[4] = "error"
                raise
            entry[4], entry[5] = r.status_code, r.text
            return r

    async def emitted(kind, data):
        events.append(["emit", kind, copy.deepcopy(data)])
        return await emit(kind, data)

    async def asked(kind, label, choices):
        entry = ["ask", kind, label, list(choices), None]
        events.append(entry)
        entry[4] = await ask(kind, label, choices)
        return entry[4]

    plain["__init__"](self, task, opts, worker=Worker(), client=Client(), route=route, emit=emitted, ask=asked,
                      session_apps=session_apps)
    self._before = state(self)


def stop(self):
    self._rec["events"].append(["stop"])
    plain["stop"](self)


def say(self, text):
    self._rec["events"].append(["say", text])
    plain["say"](self, text)


async def run(self):
    rec = self._rec
    for name in WAITS:
        setattr(desktop, name, LIMITS[name])
    limits = {k: getattr(desktop, k) for k in LIMITS}
    by_hand = state(self) != self._before or limits != LIMITS
    rec["images"], rec["local"], clock.now = router.cua_images(), self.route.local, 0.0  # a test may swap the route
    token = current.set(rec)
    try:
        out = await plain["run"](self)
    finally:
        current.reset(token)
    rec["events"] = list(rec["events"])  # what a request cut off at the end does later is not part of the run
    rec["outcome"] = {k: out[k] for k in ("status", "result", "steps", "ms", "always_apps")}
    rec["session_apps_after"] = sorted(self.session_apps)
    if not by_hand and isinstance(out["result"], str):
        RUNS.append(rec)
    return out


DesktopTask.__init__, DesktopTask.run, DesktopTask.stop, DesktopTask.say = init, run, stop, say

for clock.read_s in (0.0, 0.25, 1.2):
    with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
        pytest.main(["-q", "--tb=no", "-p", "no:cacheprovider", test_desktop.__file__])

# Paths the Python tests leave out, on a made-up app.
NOTES = "com.example.notes"


class Mac:
    def __init__(self, text, targets, menu=None, image=None, on_click=None):
        self.text, self.targets, self.menu, self.image, self.on_click = text, targets, menu or {}, image, on_click

    async def call(self, op, **args):
        if op == "list_apps":
            return [{"id": 1, "name": "Notes", "bundle_id": NOTES, "running": True, "windows": ["Notes"]}]
        if op == "read" and "menu_path" in args:
            return {"bundle_id": NOTES, "text": "", "diff": "", "image_b64": None, "targets": self.menu}
        if op == "read":
            return {"bundle_id": NOTES, "text": self.text, "diff": "", "focus": None, "targets": self.targets,
                    "image_b64": self.image if args.get("view") == "both" else None}
        if op == "click" and self.on_click:
            self.on_click(self, args)
        return {"sequence": 1, "changed": True} if op == "feed_wait" else {}


def extra(replies, mac, **kw):
    test_desktop.run([*replies, {"done": "ok"}], worker=mac, approval="auto", apps=[NOTES], task="tidy my notes", **kw)


act = lambda *actions: {"actions": list(actions), "say": ""}
button = lambda name: {"role": "button", "name": name, "identifier": ""}
PLAIN = Mac('Window: "Notes", App: Notes\n3 text field (text-input) Title, Value: ""\n4 text Save\n12 button Save\n'
            "5 text Open\n6 text Open", {"3": {"role": "text field", "name": "Title", "identifier": ""},
                                         "4": {"role": "text", "name": "Save", "identifier": ""}, "12": button("Save"),
                                         "5": {"role": "text", "name": "Open", "identifier": ""},
                                         "6": {"role": "text", "name": "Open", "identifier": ""}},
            menu={str(n): {"role": "menu item", "name": f"Item {n}", "identifier": ""} for n in range(2, 14)},
            image="aGk=")
for clock.read_s in (0.0,):
    with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
        os.environ["OPENVOICE_CUA_IMAGES"] = "1"  # a screenshot goes to the model with the next message
        extra([act({"op": "read", "app": NOTES, "view": "both"})], PLAIN)
        del os.environ["OPENVOICE_CUA_IMAGES"]
        extra([act({"op": "read", "app": NOTES, "view": "both"})], PLAIN)  # the model takes no images: text only
        paste = act({"op": "paste", "app": "Notes", "ref": "3", "text": "hello"})
        extra([paste], PLAIN, inp="foreground")
        extra([paste], PLAIN)
        extra([act({"op": "menu", "app": NOTES, "path": ["File", "Nope"]})], PLAIN)  # twelve items, listed by ref
        extra([act({"op": "click", "app": NOTES, "name": "save"}), act({"op": "click", "app": NOTES, "name": "Open"}),
               act({"op": "click", "app": NOTES, "name": "Nope"}), act({"op": "type_text", "app": NOTES, "name": "title", "text": "x"})],
              PLAIN)  # a button first; two controls with one name; none
        extra([{"plan": [{"look": "Notes", "for": "the form"}], "say": ""}, {"done": "filled"}],
              Mac('Window: "Notes", App: Notes\n\t7 text field (text-input, disabled) Old, Value: ""\n'
                  '\t8 text field (text-input) New, Value: ""\n\t9 text field (text-input, disabled) Gone 10 text field (text-input) Inner, Value: ""',
                  {"7": {"role": "text field", "name": "Old"}, "8": {"role": "text field", "name": "New"}}))

        def opens(mac, args):
            if args.get("ref") == "5":
                mac.text = mac.text.replace("(collapsed)", "(expanded)")
                mac.targets.update({"9": {"role": "menu item", "name": "Any"}, "10": {"role": "menu item", "name": "Window"},
                                    "11": {"role": "menu item", "name": "Aisle"}})
        seats = lambda: Mac('Window: "Notes", App: Notes\n\t5 pop up button (collapsed) Seat, Value: Any\n\t20 button Go',
                            {"5": {"role": "pop up button", "name": "Seat"}, "20": button("Go")}, on_click=opens)
        form = lambda seat, **more: act({"op": "fill_form", "app": NOTES, "fields": {"Seat": seat}, **more})
        extra([form("Middle")], seats())  # no such option: the options are listed by ref
        extra([form("aisle", submit="Go")], seats())

seen, runs = set(), []
for rec in RUNS:
    # The same run with slower reads is kept only where the loop did something else.
    same = copy.deepcopy({**rec, "outcome": {**rec["outcome"], "ms": 0}})
    for e in same["events"]:
        if e[0] == "worker":
            e[4] = 0.0
    text = json.dumps(same, ensure_ascii=False, sort_keys=True)
    # A reply the test's ask gave that is no JSON text, or a request that never got its answer and is not the last
    # thing the run did, cannot be replayed.
    if text not in seen and all(e[0] != "ask" or isinstance(e[4], str) for e in rec["events"]):
        seen.add(text)
        runs.append(rec)
OUT.write_text(json.dumps({"today": TODAY, "runs": runs}, ensure_ascii=False, separators=(",", ":")) + "\n",
               encoding="utf-8")
kinds = {}
for rec in runs:
    kinds[rec["outcome"]["status"]] = kinds.get(rec["outcome"]["status"], 0) + 1
print(len(RUNS), "runs recorded,", len(runs), "kept ->", OUT.name, kinds)
