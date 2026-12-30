"""Engine worker: runs under the openJiuwen Computer Use venv's Python, not the host's.

Protocol: one JSON object per line on stdin/stdout.
  request  {"id": int, "op": str, "args": {...}}
  reply    {"id": int, "ok": true, "result": {...}} | {"id": int, "ok": false, "error": {"code", "detail"}}
Nothing here imports host.*; the engine is imported lazily so the module loads without it.
Only the fixed ops below are accepted; model output never reaches exec or the engine's code tool.
"""
import asyncio
import base64
import ctypes
import difflib
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from urllib.parse import urlsplit

_S = {"computer": None, "input": "background", "apps": {}, "last": {}, "shot": {},
      "preview": None, "stream": None, "base": None, "named": set()}
# One ref segment: `<ref> <role> [(states)] [name][, Field: v]`. The engine joins refs on a line with " | "
# and path steps with " > ", may prefix "Toolbar: ", and prints AXIdentifier as "ID: value".
_ROLES = ("menu bar item", "menu item", "menu button", "secure text field", "text field", "text area", "search field",
          "radio button", "radio group", "pop up button", "check box", "combo box", "standard window", "scroll area",
          "split group", "tab group", "disclosure triangle", "full screen button", "web area")
_REF = re.compile(r'^(?:[A-Z][\w ]*: )?(\d+)\s+(' + "|".join(r + r"\b" for r in _ROLES) + r'|\S+)(.*)$')
_TEXT_FOCUS = re.compile(r"(\d+) (?:secure text field|text field|text area|search field|combo box) \([^)]*reports focus")
_STATES = re.compile(r'^\s*(?:[a-z_-]+\s+)?\([^)]*\)')
_IDENT = re.compile(r'(?:^|[,\s])ID: ("(?:[^"\\]|\\.)*"|[^,]+)')
_FIELD = re.compile(r', [A-Z][\w ]*: ')
# The engine's number for the window read, the same for as long as it runs: "Window 0, App: ..." when it is the only one
# or was named, "Window 2: (current, reports input)" among several; and for the one that keys would go to.
_WINDOW = re.compile(r"(?m)^\s*Window (\d+)(?:, App: |: \(current\b)")
_ACTIVE = re.compile(r"(?m)^\s*Reported (?:AX )?focus in window (\d+) at capture")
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
        # Tree lines start with a ref (root, column 0) or a tab (render/lines.rs node_line/text_block); any other
        # line is a summary (App:, Selected:, Focus flags:, Reported focus:, ...) and never defines a target.
        if not line.startswith("\t") and not line[:1].isdigit():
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


def _named(a):
    """The window an op names; with none, the engine takes the one it dealt with last."""
    if a.get("window") is None:
        return {}
    _S["named"].add(a["app"])
    return {"window": int(a["window"])}


def _front(a):
    """For a read that names no window. Once one was named, the engine stays with it, also when another has come to the
    front, so the front one is named then. The engine lists the windows on this desktop, front to back."""
    if a["app"] not in _S["named"]:
        return {}
    try:
        bundle = _bundle(a["app"])
        info = next(x for x in _comp().list_apps() if x.identifier == bundle)
        windows = _comp().list_windows(app_name=info.display_name).windows
        return {"window": next(w.window_ref for w in windows if w.app_id == info.id)}
    except Exception:  # none on this desktop, or no list: the read itself tells what is wrong
        return {}


def _read(a):
    app = _app(a["app"])
    view = a.get("view", "tree")
    if view not in ("tree", "both"):
        raise Err("bad_args", "view")
    menu = a.get("menu_path")
    if menu is not None:  # a menu's items: no window baseline, no image
        if not (isinstance(menu, list) and 1 <= len(menu) <= 2 and all(isinstance(x, str) and x for x in menu)):
            raise Err("bad_args", "menu_path")
        text = app.read(view="tree", menu_path=menu).text or ""
        return {"bundle_id": _bundle(a["app"]), "text": text, "diff": "", "image_b64": None, "targets": _targets(text)}
    obs = app.read(view=view, **(_named(a) or _front(a)))
    text = obs.text or ""
    window, active = _WINDOW.search(text), _ACTIVE.search(text)
    old = _S["last"].get(a["app"], "")
    _S["last"][a["app"]] = text
    # shortcut: line diff against the last text we sent, not the engine's MCP baseline diff; switch if diffs turn out noisy.
    diff = "".join(difflib.unified_diff(old.splitlines(True), text.splitlines(True), "before", "after"))
    shot = obs.screenshot
    if shot:
        _S["shot"][a["app"]] = bytes(shot)
    # The focus summary line names the container (a list), not the rename field inside it that takes the text.
    focus = _TEXT_FOCUS.findall(text)
    return {"bundle_id": _bundle(a["app"]), "text": text, "diff": diff,
            "window": int(window[1]) if window else None, "active": int(active[1]) if active else None,
            "image_b64": base64.b64encode(bytes(shot)).decode() if shot else None,
            "targets": _targets(text), "focus": focus[-1] if focus else None}


def _scroll(a):
    app = _app(a["app"])
    if a["app"] not in _S["shot"]:
        _read({"app": a["app"], "view": "both"})
    # shortcut: scrolls at the centre of the app's last image (the SDK has no "main area" lookup); a centre over a
    # sidebar or a second pane scrolls that instead. Switch when the SDK can name the main scroll area.
    w, h = _png_size(_S["shot"][a["app"]])
    app.scroll(a["direction"], at=app.point((w / 2, h / 2)))
    return {}


def _paste(a):
    if _S["input"] != "foreground":
        raise Err("foreground_only", "paste needs foreground input")
    _app(a["app"]).element(int(a["ref"])).paste(a["text"])
    return {}


def _open(*args):
    """An `open` command: in the background (-g) so the user's window stays in front, unless the task runs in the
    foreground, where the app it opens comes forward."""
    return ["open", *(["-g"] if _S["input"] != "foreground" else []), *args]


def _show(cmd):
    """Shows what was done already: a window that does not come in time changes nothing about that."""
    try:
        subprocess.run(cmd, check=False, timeout=10)
    except subprocess.TimeoutExpired:
        pass


def _to_front(bundle_id):
    """Foreground tasks only: brings a running app forward (the user watches it work)."""
    if _S["input"] == "foreground":
        _show(["open", "-b", bundle_id])


def _start(a):
    from computer_use import Computer  # lazy: only exists in the engine venv

    if _S["computer"] is not None:
        _S["computer"].close()
    _S.update(apps={}, last={}, shot={}, named=set())
    _S["input"] = a.get("input", "background")
    _S["computer"] = Computer(allow_global_input=_S["input"] == "foreground")
    return {}


async def _feed_open(a):
    from computer_use_mcp.preview import window_preview

    await _feed_close({})
    if a.get("app"):
        _app(a["app"])  # follow this target: the feed opens before the first read
    # Without an app (a listen session opens it before any task), the feed follows the next operation's target.
    cm = window_preview(_comp())
    _S["stream"] = await cm.__aenter__()
    _S["preview"] = cm
    return {}


async def _feed_close(_):
    cm, _S["preview"], _S["stream"], _S["base"] = _S["preview"], None, None, None
    if cm is not None:
        await cm.__aexit__(None, None, None)
    return {}


async def _feed_wait(a):
    """Waits for a frame newer than the last action, or the timeout. The stream also bumps its sequence when an idle
    lease clears the frame (no image), so a bump alone is no new screen. Each snapshot keeps the lease alive."""
    s = _S["stream"]
    if s is None:
        raise Err("no_feed", "feed_open first")
    end = time.monotonic() + a["timeout_ms"] / 1000
    while True:
        snap = await s.snapshot()
        if _S["base"] is None:
            _S["base"] = snap["sequence"]
        if snap["sequence"] > _S["base"] and snap["available"]:
            return {"sequence": snap["sequence"], "changed": True}
        if time.monotonic() >= end:
            return {"sequence": snap["sequence"], "changed": False}
        await asyncio.sleep(0.1)


def _type_text(a):
    """`direct`: the engine wrote the box's text itself instead of sending keys, which Safari can accept and ignore."""
    if "ref" not in a:  # into the app's own input (Calculator takes "23*47=" as keys)
        _app(a["app"]).type_text(a["text"], **_named(a))
        return {}
    r = _app(a["app"]).element(int(a["ref"])).type_text(a["text"], replace=a.get("replace") is True)
    tried = r.impact.attempts if getattr(r, "impact", None) else ()
    return {"direct": bool(tried) and "native_text_edit" in repr(tried[-1])}


def _click(a):
    from computer_use import ClickOption  # lazy: only exists in the engine venv
    el = _app(a["app"]).element(int(a["ref"]))
    el.click(ClickOption(count=2)) if a.get("count") == 2 else el.click()
    return {}


def _open_folder(a):
    """Opens a folder in a Finder window without bringing Finder forward. Only a folder: opening a file could run it.
    A folder in the home folder, never Library or a hidden one, as every other path here."""
    p = _home_path(a.get("path"))
    if not p.is_dir():
        raise Err("not_a_folder", "no folder at that path")
    subprocess.run(_open("-a", "Finder", str(p)), check=True, timeout=10)
    return {}


def _home_path(raw):
    """A path in the home folder ("~/x", "x" and absolute paths), never under Library or a hidden folder."""
    if not isinstance(raw, str) or not raw.strip():
        raise Err("bad_args", "path")
    raw, home = raw.strip(), Path.home().resolve()
    p = home / raw[2:] if raw.startswith("~/") else home if raw == "~" else Path(raw)
    p = (p if p.is_absolute() else home / p).resolve()
    try:
        parts = p.relative_to(home).parts
    except ValueError:
        raise Err("outside_home", "only paths in the home folder") from None
    # Any case: on the Mac's usual case-insensitive volume "~/library" is the same folder.
    if parts and (parts[0].casefold() == "library" or any(x.startswith(".") for x in parts)):
        raise Err("off_limits", "not in Library or hidden folders")
    return p


def _new_folder(a):
    name = a.get("name")
    if not isinstance(name, str) or not name.strip() or "/" in name or name.strip().startswith("."):
        raise Err("bad_args", "name")
    parent = _home_path(a.get("parent"))
    if not parent.is_dir():
        raise Err("not_a_folder", "no folder at that path")
    try:
        (parent / name.strip()).mkdir()
    except FileExistsError:
        raise Err("exists", "that name is taken") from None
    return {}


def _show_in_textedit(path):
    _show(_open("-a", "TextEdit", str(path)))


def _save_text(a):
    """Writes a new .txt or .md file in a home folder (never overwriting) and shows it in TextEdit."""
    text = a.get("text")
    if not isinstance(text, str) or len(text) > 100_000:
        raise Err("bad_args", "text")
    p = _home_path(a.get("path"))
    if p.suffix.lower() not in (".txt", ".md") or p.name.startswith("."):
        raise Err("bad_args", "path must end in .txt or .md")
    if not p.parent.is_dir():
        raise Err("not_a_folder", "no folder at that path")
    try:
        with open(p, "x", encoding="utf-8") as f:  # "x": fails if the file exists
            f.write(text)
    except FileExistsError:
        raise Err("exists", "a file of that name is already there") from None
    _show_in_textedit(p)
    return {}


# A new untitled document with the text in it: nothing is saved, the user decides. Text goes in as argv.
_NEW_DOCUMENT = """on run argv
  tell application "TextEdit" to make new document with properties {text:(item 1 of argv)}
end run"""


def _new_document(a):
    """Opens a new untitled TextEdit document holding `text` (typing it by clicks took the 8B 5+ steps or failed)."""
    text = a.get("text")
    if not isinstance(text, str) or len(text) > 100_000:
        raise Err("bad_args", "text")
    _tool(["osascript", "-e", _NEW_DOCUMENT, "--", text], timeout=30)  # "--": text may start with "-"
    _to_front("com.apple.TextEdit")
    return {}


# Links open_url takes: web pages, and links that open a Mail draft (never sent), Maps, Music, Spotify or a Zoom
# meeting. Not shortcuts:// (run_shortcut asks first) or Settings links (Settings is off limits).
LINK_SCHEMES = ("http", "https", "mailto", "maps", "music", "spotify", "zoommtg")


def _open_url(a):
    """Opens a link in an app, in the background: one action instead of the address bar, which took seconds a read
    and refused Return in the background."""
    url, app = a.get("url"), a.get("app")
    url = url.strip().replace(" ", "%20") if isinstance(url, str) else url  # the model wrote maps://?q=CN Tower
    parts = urlsplit(url) if isinstance(url, str) and len(url) <= 2000 else None
    if not (parts and parts.scheme in LINK_SCHEMES and (parts.hostname or parts.scheme not in ("http", "https"))):
        raise Err("bad_args", "url must be a full https:// address, or a mailto:, maps:, music:, spotify: or zoommtg: link")
    if not (isinstance(app, str) and re.fullmatch(r"[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+", app)):
        raise Err("bad_args", "app must be a bundle id")
    if subprocess.run(_open("-b", app, url), check=False, timeout=10).returncode:
        raise Err("failed", "the app did not take the link")
    return {}


def _shortcuts(*args, text=None, timeout=60):
    done = subprocess.run(["shortcuts", *args], input=text, capture_output=True, text=True, timeout=timeout)
    if done.returncode:
        raise Err("failed", (done.stderr or done.stdout).strip()[:300] or "the shortcut failed")
    return done.stdout.strip()


def _run_shortcut(a):
    """Runs one of the user's shortcuts by its exact name, with optional text input; returns what it printed."""
    name, text = a.get("name"), a.get("input") or ""
    if not (isinstance(name, str) and name.strip() and len(name) <= 200 and isinstance(text, str) and len(text) <= 10_000):
        raise Err("bad_args", "name")
    extra = ["--input-path", "-"] if text else []
    return {"output": _shortcuts("run", name, *extra, text=text or None)[:2000]}


def _find_files(a):
    """Spotlight search of the home folder: up to 20 files, newest first, none in Library or hidden folders."""
    query = a.get("query")
    if not (isinstance(query, str) and query.strip() and len(query) <= 200):
        raise Err("bad_args", "query")
    home = Path.home().resolve()
    out = subprocess.run(["mdfind", "-onlyin", str(home), query], capture_output=True, text=True, timeout=10).stdout
    found = []
    for line in out.splitlines():
        try:
            p = _home_path(line)
        except Err:
            continue
        if p.is_file():
            found.append(p)
    found.sort(key=lambda p: p.stat().st_mtime, reverse=True)
    return {"files": ["~/" + str(p.relative_to(home)) for p in found[:20]]}


# What open_file may open: documents, pictures, sound and video. A list of what is allowed, because a double-click runs
# more kinds of file than anyone can name (.command, .terminal, .jar, .pkg, .inetloc, a program with no extension) and
# the path may come from text on the screen. Not .html or .svg (scripts), nor Office files with macros (.docm, .xlsm).
_OPENS = frozenset((
    ".pdf", ".txt", ".md", ".rtf", ".csv", ".tsv", ".json", ".log", ".doc", ".docx", ".xls", ".xlsx", ".ppt", ".pptx",
    ".odt", ".ods", ".odp", ".pages", ".numbers", ".key", ".epub", ".png", ".jpg", ".jpeg", ".gif", ".heic", ".tif",
    ".tiff", ".bmp", ".webp", ".mp3", ".m4a", ".wav", ".aif", ".aiff", ".flac", ".mp4", ".m4v", ".mov"))


def _open_file(a):
    """Opens a document in the home folder in its usual app, in the background, as a double-click in Finder would."""
    p = _home_path(a.get("path"))  # links followed: the type checked is the real file's
    if not p.is_file():
        raise Err("not_found", "no file at that path")
    if p.suffix.lower() not in _OPENS:
        raise Err("off_limits", "only documents, pictures, sound and video can be opened")
    subprocess.run(_open(str(p)), check=False, timeout=10)
    return {}


_BUNDLE_ID = re.compile(r"[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+")
READ_CHARS = 20_000  # of a file's text, for the model: a long PDF would fill its context
DOC_BYTES = 50 * 1024 * 1024  # a document or PDF larger than this is not converted
_PLAIN = (".txt", ".md", ".csv", ".json", ".log")
_TEXTUTIL = (".rtf", ".rtfd", ".doc", ".docx", ".odt", ".html", ".htm", ".webarchive")
# PDFKit and NSRunningApplication through osascript's JavaScript bridge: no PyObjC in the engine venv, and unlike
# AppleScript "tell application" they need no Automation permission.
_PDF_TEXT = ("function run(argv) { ObjC.import('PDFKit'); "
             "var d = $.PDFDocument.alloc.initWithURL($.NSURL.fileURLWithPath(argv[0])); "
             "return d.isNil() ? '' : ObjC.unwrap(d.string); }")
_APP_DO = ("function run(argv) { ObjC.import('AppKit'); "
           "var a = $.NSRunningApplication.runningApplicationsWithBundleIdentifier(argv[0]); "
           "if (a.count == 0) return 'not running'; var x = a.objectAtIndex(0); "
           "return (argv[1] == 'quit' ? x.terminate : x.hide) ? 'ok' : 'refused'; }")
# A visible draft: the user reads it and presses Send. Values come in as argv, never pasted into the script.
_MAIL_DRAFT = """on run argv
  tell application "Mail"
    set m to make new outgoing message with properties {subject:(item 2 of argv), content:(item 3 of argv), visible:true}
    if (item 1 of argv) is not "" then
      tell m to make new to recipient at end of to recipients with properties {address:(item 1 of argv)}
    end if
    repeat with i from 4 to (count of argv)
      tell content of m to make new attachment with properties {file name:(POSIX file (item i of argv))} at after last paragraph
    end repeat
  end tell
end run"""


def _tilde(p):
    return "~/" + str(p.relative_to(Path.home().resolve()))


def _name(raw):
    """A new file name: one name, not a path, not hidden."""
    if not (isinstance(raw, str) and raw.strip() and len(raw) <= 255 and "/" not in raw and ":" not in raw
            and not raw.strip().startswith(".")):
        raise Err("bad_args", "name must be a plain file name")
    return raw.strip()


# Both write a name that must be free, and the write itself says whether it is: a look before it (`exists()`) misses a
# dangling link, which a copy then follows out of the home folder, and whatever appears in between.
_TAKEN = "a file of that name is already there"
_RENAME_EXCL = 4  # <sys/stdio.h>


def _rename_new(p, q):
    rename = getattr(ctypes.CDLL(None, use_errno=True), "renamex_np", None)
    try:
        if rename is None:  # not a Mac: these tests on CI
            if os.path.lexists(q):
                raise FileExistsError
            os.rename(p, q)
        elif rename(os.fsencode(p), os.fsencode(q), _RENAME_EXCL):
            raise OSError(ctypes.get_errno(), "rename failed")
    except FileExistsError:
        raise Err("exists", _TAKEN) from None


def _copy_new(p, q):
    try:
        out = open(q, "xb")  # follows no link
    except FileExistsError:
        raise Err("exists", _TAKEN) from None
    try:
        with out, open(p, "rb") as f:
            shutil.copyfileobj(f, out, 1 << 20)
        shutil.copystat(p, q)
    except BaseException:
        os.unlink(q)  # half a copy
        raise


def _file(raw):
    p = _home_path(raw)
    if not p.is_file():
        raise Err("not_found", "no file at that path")
    return p


def _files(raw, most=50):
    if not (isinstance(raw, list) and 1 <= len(raw) <= most):
        raise Err("bad_args", "files")
    return [_file(f) for f in raw]  # all checked before any is touched


def _tool(cmd, text=None, timeout=20):
    done = subprocess.run(cmd, input=text, capture_output=True, text=True, timeout=timeout)
    if done.returncode:
        raise Err("failed", (done.stderr or done.stdout).strip()[:300] or f"{cmd[0]} failed")
    return done.stdout


def _list_files(a):
    """A folder's files and folders, newest first (50 at most), without hidden ones."""
    d = _home_path(a.get("path"))
    if not d.is_dir():
        raise Err("not_a_folder", "no folder at that path")
    items = sorted((p for p in d.iterdir() if not p.name.startswith(".")), key=lambda p: p.stat().st_mtime, reverse=True)
    return {"files": [{"path": _tilde(p) + ("/" if p.is_dir() else ""), "kb": 0 if p.is_dir() else -(-p.stat().st_size // 1024),
                       "modified": time.strftime("%Y-%m-%d %H:%M", time.localtime(p.stat().st_mtime))} for p in items[:50]]}


def _rename_file(a):
    p = _file(a.get("path"))
    q = p.with_name(_name(a.get("name")))
    _rename_new(p, q)
    return {"path": _tilde(q)}


def _copy_file(a):
    p = _file(a.get("path"))
    q = p.with_name(_name(a.get("name")))
    _copy_new(p, q)
    return {"path": _tilde(q)}


def _trash_files(a):
    """Moves files into the Trash (~/.Trash), under a new name when one there has theirs. Never deletes."""
    trash = Path.home().resolve() / ".Trash"
    trash.mkdir(exist_ok=True)
    for p in _files(a.get("files")):
        q, n = trash / p.name, 1
        while os.path.lexists(q):
            q, n = trash / f"{p.stem} {time.strftime('%H.%M.%S')}{' ' + str(n) if n > 1 else ''}{p.suffix}", n + 1
        _rename_new(p, q)
    return {}


def _read_file(a):
    p = _file(a.get("path"))
    kind = p.suffix.lower()
    if kind not in _PLAIN and p.stat().st_size > DOC_BYTES:
        raise Err("too_large", "the document is too large to read")  # its converter would hold all of it
    if kind in _PLAIN:
        with open(p, encoding="utf-8", errors="replace") as f:
            text = f.read(READ_CHARS)  # not the whole file: a log can be gigabytes
    elif kind in _TEXTUTIL:
        text = _tool(["textutil", "-convert", "txt", "-stdout", str(p)])
    elif kind == ".pdf":
        text = _tool(["osascript", "-l", "JavaScript", "-e", _PDF_TEXT, "--", str(p)], timeout=30)
    else:
        raise Err("bad_args", "only text, documents (.docx .rtf .html) and PDFs can be read")
    return {"text": text[:READ_CHARS]}


def _zip_files(a):
    files = _files(a.get("files"))
    raw = a.get("name")
    out = files[0].parent / (_name(raw.removesuffix(".zip") if isinstance(raw, str) else raw) + ".zip")
    if os.path.lexists(out):
        raise Err("exists", _TAKEN)
    with tempfile.TemporaryDirectory(prefix=".", dir=out.parent) as d:  # zip itself writes over what is there
        _tool(["zip", "-j", "-q", str(Path(d) / out.name), *map(str, files)], timeout=60)
        _rename_new(Path(d) / out.name, out)
    return {"path": _tilde(out)}


def _mail_draft(a):
    fields = [a.get(k) if a.get(k) is not None else "" for k in ("to", "subject", "body")]
    if not all(isinstance(v, str) and len(v) <= 20_000 for v in fields):
        raise Err("bad_args", "to, subject and body are text")
    attached = _files(a.get("attachments"), most=10) if a.get("attachments") else []
    _tool(["osascript", "-e", _MAIL_DRAFT, "--", *fields, *map(str, attached)], timeout=30)
    return {}


def _app_do(action):
    def do(a):
        app = a.get("app")
        if not (isinstance(app, str) and _BUNDLE_ID.fullmatch(app)):
            raise Err("bad_args", "app must be a bundle id")
        out = _tool(["osascript", "-l", "JavaScript", "-e", _APP_DO, "--", app, action]).strip()
        if out and out != "ok" and (action, out) != ("quit", "not running"):  # closed already is what a quit is for
            raise Err("failed", out)
        return {}
    return do


def _copy_text(a):
    text = a.get("text")
    if not (isinstance(text, str) and len(text) <= 100_000):
        raise Err("bad_args", "text")
    _tool(["pbcopy"], text=text)
    return {}


def _copied(a):
    """Whether the clipboard still holds this text. What else is on it is the user's: it is not sent."""
    return {"same": subprocess.run(["pbpaste"], capture_output=True, timeout=5, env={**os.environ, "LC_CTYPE": "UTF-8"}).stdout
            == str(a.get("text")).encode()}


def _move_files(a):
    """Moves files (not folders) into a folder; checks every one before moving any, and never overwrites."""
    files = a.get("files")
    if not (isinstance(files, list) and 1 <= len(files) <= 50):
        raise Err("bad_args", "files")
    to = _home_path(a.get("to"))
    if not to.is_dir():
        raise Err("not_a_folder", "no folder at that path")
    srcs = [_home_path(f) for f in files]
    if any(not p.is_file() for p in srcs):
        raise Err("not_found", "no file at " + next(str(p) for p in srcs if not p.is_file()))
    names = [p.name for p in srcs]
    if len(set(names)) < len(names) or any(os.path.lexists(to / n) for n in names):
        raise Err("exists", _TAKEN)
    for p in srcs:
        _rename_new(p, to / p.name)
    return {"moved": names}


# Sync ops run in a thread (the SDK blocks); feed ops run on the loop.
_SYNC = {
    "start": _start,
    "list_apps": lambda a: [{"id": x.id, "name": x.display_name, "bundle_id": x.identifier, "running": x.is_running,
                             "windows": list(getattr(x, "window_titles", None) or ())} for x in _comp().list_apps()],
    # reopen() refuses an app that isn't running; a read launches it first.
    "open_app": lambda a: (_app(a["bundle_id"]).read(), _app(a["bundle_id"]).reopen(), _to_front(a["bundle_id"]), {})[3],
    "read": _read,
    "click": _click,
    "open_folder": _open_folder,
    "new_folder": _new_folder,
    "move_files": _move_files,
    "save_text": _save_text,
    "new_document": _new_document,
    "open_url": _open_url,
    "list_shortcuts": lambda a: {"names": [n for n in _shortcuts("list", timeout=20).splitlines() if n][:200]},
    "run_shortcut": _run_shortcut,
    "find_files": _find_files,
    "open_file": _open_file,
    "list_files": _list_files,
    "rename_file": _rename_file,
    "copy_file": _copy_file,
    "trash_files": _trash_files,
    "read_file": _read_file,
    "zip_files": _zip_files,
    "mail_draft": _mail_draft,
    "quit_app": _app_do("quit"),
    "hide_app": _app_do("hide"),
    "copy_text": _copy_text,
    "copied": _copied,
    "type_text": _type_text,
    "focus": lambda a: (_app(a["app"]).element(int(a["ref"])).focus(), {})[1],
    "press_key": lambda a: (_app(a["app"]).press_key(a["key"]), {})[1],
    "scroll": _scroll,
    "click_point": lambda a: (_app(a["app"]).click(at=_app(a["app"]).point((a["x"], a["y"])), force_pointer=False), {})[1],
    "paste": _paste,
}
_ASYNC = {"feed_open": _feed_open, "feed_wait": _feed_wait, "feed_close": _feed_close}
_ACTIONS = ("open_app", "open_folder", "new_folder", "move_files", "save_text", "new_document", "open_url", "run_shortcut", "open_file", "rename_file", "copy_file", "trash_files", "zip_files",
            "mail_draft", "quit_app", "hide_app", "click", "type_text", "focus", "press_key", "scroll", "click_point", "paste")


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
            if op == "start":
                await _feed_close({})  # the feed belongs to the Computer that start replaces
            if op in _ACTIONS and _S["stream"] is not None:
                _S["base"] = (await _S["stream"].snapshot())["sequence"]  # feed_wait waits for a frame after this
            try:
                result = await asyncio.to_thread(_SYNC[op], args)
            except Exception as e:
                sel = args.get("app") or args.get("bundle_id")
                if getattr(e, "code", "") != "stale_target" or sel not in _S["apps"]:
                    raise
                del _S["apps"][sel]  # the app was quit (and maybe opened again): its cached handle is gone
                if op not in ("open_app", "read"):  # an action's ref belongs to the old handle's read
                    raise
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
    # The protocol gets a private copy of fd 1; fd 1 itself then points at stderr, so anything else that writes to
    # stdout (the SDK's prints, native code) can't corrupt a reply.
    out = os.fdopen(os.dup(1), "w")
    os.dup2(2, 1)
    sys.stdout = sys.stderr
    asyncio.run(_loop(out))


if __name__ == "__main__":
    main()
