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
# One ref segment: `<ref> <role> [(states)] [name][, Field: v]`. The engine joins refs on a line with " | "
# and path steps with " > ", may prefix "Toolbar: ", and prints AXIdentifier as "ID: value".
_REF = re.compile(r'^(?:[A-Z][\w ]*: )?(\d+)\s+(\S+)(.*)$')
_STATES = re.compile(r'^\s*(?:[a-z_-]+\s+)?\([^)]*\)')
_IDENT = re.compile(r'(?:^|[,\s])ID: ("(?:[^"\\]|\\.)*"|[^,]+)')
_FIELD = re.compile(r', [A-Z][\w ]*: ')
_UNKNOWN = {"role": "unknown", "name": "", "identifier": ""}


class Err(Exception):
    def __init__(self, code, detail=""):
        self.code, self.detail = code, detail


def _segments(line):
    """Split on " | " and " > " outside double quotes."""
    out, cur, q, i = [], "", False, 0
    while i < len(line):
        if q and line[i] == "\\":  # the engine quotes names as JSON strings
            cur += line[i:i + 2]
            i += 2
            continue
        if line[i] == '"':
            q = not q
        if not q and line[i:i + 3] in (" | ", " > "):
            out.append(cur)
            cur, i = "", i + 3
            continue
        cur += line[i]
        i += 1
    return out + [cur]


# Top-level summary lines the engine writes around the tree (render/lines.rs: heading ~1816-1860,
# Selected/Selected menus/Menus unexpanded/Tree partial ~2141-2185, "\nReported focus:" ~1729). They name refs
# but are not tree entries; indented labels like "Toolbar: 1 toolbar Tools" are real and stay.
_SUMMARY = ("Window:", "App:", "Tree:", "Tree partial:", "Window title omitted:", "Interaction:", "Selected:",
            "Selected menus:", "Menus unexpanded:", "Reported focus:")


def _merge(old, new):
    # Same ref twice in one read: secure wins, conflicting roles become unknown, else keep the first.
    if "AXSecureTextField" in (old["role"], new["role"]):
        return old if old["role"] == "AXSecureTextField" else new
    if old["role"] == new["role"]:
        return old
    # Keep both names/identifiers so the policy's risky-word check still sees them.
    join = lambda k: " / ".join(dict.fromkeys(v for v in (old[k], new[k]) if v))  # noqa: E731
    return {"role": "unknown", "name": join("name"), "identifier": join("identifier")}


def _targets(text):
    out = {}
    for line in text.splitlines():
        if line.startswith(_SUMMARY):  # summary line, never defines a target
            continue
        for seg in _segments(line.strip()):
            m = _REF.match(seg)
            if not m:
                m = re.match(r"^(?:[A-Z][\w ]*: )?(\d+)(?:\s|$)", seg)  # a ref we cannot parse: keep it, as unknown
                if m:
                    out[m.group(1)] = _merge(out[m.group(1)], _UNKNOWN) if m.group(1) in out else dict(_UNKNOWN)
                continue
            ref, role, rest = m.groups()
            rest = _STATES.sub("", rest, count=1)
            ident = _IDENT.search(rest)
            f = _FIELD.search(rest)
            cut = min([x.start() for x in (f, ident) if x] + [len(rest)])
            name = rest[:cut].strip()
            if name.startswith('"') and name.endswith('"') and len(name) > 1:
                try:
                    name = json.loads(name)
                except ValueError:
                    name = name[1:-1]
            # macOS renders AXSecureTextField as role_detail "password" / state "protected"; the policy keys on the AX name.
            if re.search("password|protected", seg, re.I):
                role = "AXSecureTextField"
            new = {"role": role, "name": name, "identifier": ident.group(1).strip('"') if ident else ""}
            out[ref] = _merge(out[ref], new) if ref in out else new
    return out


def _comp():
    if _S["computer"] is None:
        raise Err("not_started", "start first")
    return _S["computer"]


def _app(sel):
    """Resolve sel through list_apps (exact identifier, else a unique display name); act on that app only."""
    if sel not in _S["apps"]:
        infos = _comp().list_apps()
        hit = [a for a in infos if a.identifier == sel] or [a for a in infos if a.display_name == sel]
        if len(hit) != 1 or not hit[0].identifier:
            raise Err("not_found", "no unique app")
        _S["apps"][sel] = (_comp().app(hit[0].identifier), hit[0].identifier)
    return _S["apps"][sel][0]


def _bundle(sel):
    _app(sel)
    return _S["apps"][sel][1]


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
