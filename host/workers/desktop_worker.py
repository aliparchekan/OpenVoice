"""Engine worker: runs under the openJiuwen Computer Use venv's Python, not the host's.

Protocol: one JSON object per line on stdin/stdout.
  request  {"id": int, "op": str, "args": {...}}
  reply    {"id": int, "ok": true, "result": {...}} | {"id": int, "ok": false, "error": {"code", "detail"}}
Nothing here imports host.*; the engine is imported lazily so the module loads without it.
Only the fixed ops below are accepted; model output never reaches exec or the engine's code tool.
"""
import asyncio
import base64
import difflib
import json
import re
import struct
import sys
import time

_S = {"computer": None, "input": "background", "apps": {}, "last": {}, "shot": {},
      "preview": None, "stream": None}
# `<ref> <role> "<name>" ...` on each tree line of an observation.
_LINE = re.compile(r'^\s*(\d+) (\w+)(?: "([^"]*)")?(.*)$')
_IDENT = re.compile(r'(?:identifier|id)[=:] ?"?([^"\s,]+)')


class Err(Exception):
    def __init__(self, code, detail=""):
        self.code, self.detail = code, detail


def _targets(text):
    out = {}
    for line in text.splitlines():
        m = _LINE.match(line)
        if not m:
            continue
        ref, role, name, rest = m.groups()
        ident = _IDENT.search(rest)
        # Policy keys on AXSecureTextField; the engine may print "secureTextField".
        if "secure" in role.lower():
            role = "AXSecureTextField"
        out[ref] = {"role": role, "name": name or "", "identifier": ident.group(1) if ident else ""}
    return out


def _comp():
    if _S["computer"] is None:
        raise Err("not_started", "start first")
    return _S["computer"]


def _app(sel):
    if sel not in _S["apps"]:
        try:
            _S["apps"][sel] = _comp().app(sel)
        except Exception as e:
            if type(e).__name__ == "ComputerUseError":
                raise
            raise Err("not_found", type(e).__name__)
    return _S["apps"][sel]


def _bundle(sel):
    for a in _comp().list_apps():
        if sel in (a.identifier, a.display_name):
            return a.identifier or sel
    return sel


def _png_size(b):
    return struct.unpack(">II", bytes(b[16:24]))


def _read(a):
    app = _app(a["app"])
    view = a.get("view", "tree")
    if view not in ("tree", "both"):
        raise Err("bad_args", "view")
    obs = app.read(view=view)
    text = obs.text or ""
    old = _S["last"].get(a["app"], "")
    _S["last"][a["app"]] = text
    # shortcut: line diff against the last text we sent, not the engine's MCP baseline diff; switch if diffs turn out noisy.
    diff = "".join(difflib.unified_diff(old.splitlines(True), text.splitlines(True), "before", "after"))
    shot = obs.screenshot
    if shot:
        _S["shot"][a["app"]] = bytes(shot)
    return {"bundle_id": _bundle(a["app"]), "text": text, "diff": diff,
            "image_b64": base64.b64encode(bytes(shot)).decode() if shot else None,
            "targets": _targets(text)}


def _scroll(a):
    app = _app(a["app"])
    if a["app"] not in _S["shot"]:
        _read({"app": a["app"], "view": "both"})
    # The stub has no "main area" lookup, so scroll at the centre of the app's last image.
    w, h = _png_size(_S["shot"][a["app"]])
    app.scroll(a["direction"], at=app.point((w / 2, h / 2)))
    return {}


def _paste(a):
    if _S["input"] != "foreground":
        raise Err("foreground_only", "paste needs foreground input")
    _app(a["app"]).element(int(a["ref"])).paste(a["text"])
    return {}


def _start(a):
    from computer_use import Computer  # lazy: only exists in the engine venv

    if _S["computer"] is not None:
        _S["computer"].close()
    _S.update(apps={}, last={}, shot={})
    _S["input"] = a.get("input", "background")
    _S["computer"] = Computer(allow_global_input=_S["input"] == "foreground")
    return {}


async def _feed_open(a):
    from computer_use_mcp.preview import window_preview

    await _feed_close({})
    _app(a["app"])  # follow this target: the feed opens before the first read
    cm = window_preview(_comp())
    _S["stream"] = await cm.__aenter__()
    _S["preview"] = cm
    return {}


async def _feed_close(_):
    cm, _S["preview"], _S["stream"] = _S["preview"], None, None
    if cm is not None:
        await cm.__aexit__(None, None, None)
    return {}


async def _feed_wait(a):
    s = _S["stream"]
    if s is None:
        raise Err("no_feed", "feed_open first")
    after, end = a["after"], time.monotonic() + a["timeout_ms"] / 1000
    while True:
        snap = await s.snapshot(after=after)
        if snap["sequence"] != after:
            return {"sequence": snap["sequence"], "changed": True}
        if time.monotonic() >= end:
            return {"sequence": snap["sequence"], "changed": False}
        await asyncio.sleep(0.1)


# Sync ops run in a thread (the SDK blocks); feed ops run on the loop.
_SYNC = {
    "start": _start,
    "list_apps": lambda a: [{"id": x.id, "name": x.display_name, "bundle_id": x.identifier, "running": x.is_running}
                            for x in _comp().list_apps()],
    "open_app": lambda a: (_app(a["bundle_id"]).reopen(), {})[1],
    "read": _read,
    "click": lambda a: (_app(a["app"]).element(int(a["ref"])).click(), {})[1],
    "type_text": lambda a: (_app(a["app"]).element(int(a["ref"])).type_text(a["text"]), {})[1],
    "press_key": lambda a: (_app(a["app"]).press_key(a["key"]), {})[1],
    "scroll": _scroll,
    "click_point": lambda a: (_app(a["app"]).click(at=_app(a["app"]).point((a["x"], a["y"])), force_pointer=False), {})[1],
    "paste": _paste,
}
_ASYNC = {"feed_open": _feed_open, "feed_wait": _feed_wait, "feed_close": _feed_close}


async def handle(request):
    rid, op, args = request.get("id"), request.get("op"), request.get("args") or {}
    try:
        if op == "close":
            await _feed_close({})
            if _S["computer"] is not None:
                await asyncio.to_thread(_S["computer"].close)
                _S["computer"] = None
            result = {}
        elif op in _SYNC:
            result = await asyncio.to_thread(_SYNC[op], args)
        elif op in _ASYNC:
            result = await _ASYNC[op](args)
        else:
            raise Err("unknown_op", str(op)[:40])
        return {"id": rid, "ok": True, "result": result}
    except Err as e:
        err = {"code": e.code, "detail": e.detail}
    except Exception as e:  # engine errors carry a code; anything else reports its type only
        err = {"code": getattr(e, "code", "error"), "detail": getattr(e, "detail", type(e).__name__)}
    return {"id": rid, "ok": False, "error": err}


async def _loop(out):
    while True:
        line = await asyncio.to_thread(sys.stdin.readline)
        if not line:
            return
        try:
            req = json.loads(line)
        except ValueError:
            continue
        reply = await handle(req)
        out.write(json.dumps(reply) + "\n")
        out.flush()
        if req.get("op") == "close":
            return


def main():
    out = sys.stdout
    sys.stdout = sys.stderr  # the SDK prints observations; keep the protocol channel clean
    asyncio.run(_loop(out))


if __name__ == "__main__":
    main()
