"""The engine worker (desktop_worker.py) with a stand-in engine: it accepts only its fixed operations, keeps file
operations in the home folder, and never runs code from a request."""
import asyncio
import importlib.util
import sys
import types
from pathlib import Path

import pytest


@pytest.fixture
def desktop_worker(monkeypatch):
    mod = types.ModuleType("computer_use")
    infos = [types.SimpleNamespace(id=1, display_name="Mail", identifier="com.apple.mail", is_running=True),
             types.SimpleNamespace(id=2, display_name="Twin", identifier="com.a.twin", is_running=True),
             types.SimpleNamespace(id=3, display_name="Twin", identifier="com.b.twin", is_running=True)]
    mod.Computer = lambda **kw: types.SimpleNamespace(
        close=lambda: None, kw=kw, list_apps=lambda: infos,
        app=lambda sel: types.SimpleNamespace(sel=sel, press_key=lambda key: None))
    monkeypatch.setitem(sys.modules, "computer_use", mod)
    path = Path(__file__).with_name("desktop_worker.py")
    spec = importlib.util.spec_from_file_location("desktop_worker_under_test", path)
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


def test_worker_refuses_unknown_op(desktop_worker):
    r = asyncio.run(desktop_worker.handle({"id": 1, "op": "exec", "args": {"code": "1"}}))
    assert r["ok"] is False and r["error"]["code"] == "unknown_op"


def test_worker_paste_needs_foreground(desktop_worker):
    async def go():
        assert (await desktop_worker.handle({"id": 1, "op": "start", "args": {"input": "background"}}))["ok"]
        return await desktop_worker.handle({"id": 2, "op": "paste", "args": {"app": "a", "ref": 1, "text": "t"}})
    r = asyncio.run(go())
    assert r["error"]["code"] == "foreground_only"


def test_targets_real_line_shapes(desktop_worker):
    text = "\n".join([
        'Window: "Demo", App: Test.',
        "0 window Demo",
        "\t1 text field (text-input, focused) 名称, Focus flag: false",
        "\t\t2 button Open | 3 button 保存",
        '\tToolbar: 4 toolbar Tools',
        '\t5 container "A > B" > 6 button Go, ID: com.x.go',
        "\t7 text_field password (protected) Password",
        "\t8",
        "\t\t| a",
    ])
    t = desktop_worker._targets(text)
    assert t["7"]["role"] == "AXSecureTextField" and t["7"]["name"] == "Password"
    assert t["2"] == {"role": "button", "name": "Open", "identifier": ""} and t["3"]["name"] == "保存"
    assert t["5"]["name"] == "A > B" and t["6"] == {"role": "button", "name": "Go", "identifier": "com.x.go"}
    assert t["4"]["name"] == "Tools" and t["1"]["name"] == "名称"
    assert t["8"] == {"role": "unknown", "name": "", "identifier": ""}
    assert "id=1 valid=2" not in t and desktop_worker._targets("1 button X valid=2")["1"]["identifier"] == ""


def test_worker_app_resolution(desktop_worker):
    async def go():
        await desktop_worker.handle({"id": 1, "op": "start", "args": {}})
        return [await desktop_worker.handle({"id": 2, "op": "open_app", "args": {"bundle_id": s}})
                for s in ("Twin", "Nope", "Mail", "com.b.twin")]
    r = asyncio.run(go())
    assert r[0]["error"]["code"] == "not_found" and r[1]["error"]["code"] == "not_found"
    assert desktop_worker._bundle("Mail") == "com.apple.mail" and desktop_worker._bundle("com.b.twin") == "com.b.twin"


def test_targets_repeats_and_escapes(desktop_worker):
    f = desktop_worker._targets("\t7 secure text field PIN, Protected: true\n\n"
                                "Reported focus: 7 secure text field PIN; text selection: empty at UTF-16 offset 0")
    assert f["7"]["role"] == "AXSecureTextField"
    e = desktop_worker._targets('\t\t2 button "5\\" screen" | 3 button X')
    assert e["2"]["name"] == '5" screen' and e["3"]["name"] == "X"
    assert desktop_worker._targets("1 button A\n1 link B")["1"]["role"] == "unknown"
    assert desktop_worker._targets("1 button A\n1 button B")["1"]["name"] == "A"
    p = desktop_worker._targets("2 button Next\n3 text Page | 2 of 5")
    assert p["2"]["role"] == "unknown"


def test_targets_skip_summaries_and_keep_names(desktop_worker):
    t = desktop_worker._targets("\t3 dialog Save changes\nInteraction: 3 modal in window 0")
    assert t["3"]["role"] == "dialog" and t["3"]["name"] == "Save changes"
    t = desktop_worker._targets("Selected: 4 row Foo; 5 row Delete all\n\t4 row Foo")
    assert t["4"]["role"] == "row" and t["4"]["name"] == "Foo" and "5" not in t
    t = desktop_worker._targets("\t2 button Delete\n\t3 text Page | 2 of 5")
    assert t["2"]["role"] == "unknown" and "Delete" in t["2"]["name"]
    t = desktop_worker._targets("\tToolbar: 1 toolbar Tools")
    assert t["1"]["name"] == "Tools"
    t = desktop_worker._targets("\t3 button Delete\nFocus flags: 3 (node reports; not confirmed input focus).")
    assert t["3"] == {"role": "button", "name": "Delete", "identifier": ""}
    assert desktop_worker._targets("Something new: 4 row X") == {}


def test_worker_feed_opens_without_an_app_and_start_closes_it(desktop_worker, monkeypatch):
    """The listen session opens the feed before any app is chosen; a task's start closes it with the old Computer."""
    events = []

    class Preview:
        async def __aenter__(self):
            events.append("open")
            return "stream"

        async def __aexit__(self, *exc):
            events.append("close")
    mod = types.ModuleType("computer_use_mcp.preview")
    mod.window_preview = lambda computer: Preview()
    monkeypatch.setitem(sys.modules, "computer_use_mcp", types.ModuleType("computer_use_mcp"))
    monkeypatch.setitem(sys.modules, "computer_use_mcp.preview", mod)

    async def go():
        await desktop_worker.handle({"id": 1, "op": "start", "args": {}})
        assert (await desktop_worker.handle({"id": 2, "op": "feed_open", "args": {}}))["ok"]
        await desktop_worker.handle({"id": 3, "op": "start", "args": {"input": "background"}})
        return (await desktop_worker.handle({"id": 4, "op": "feed_wait", "args": {"after": 0, "timeout_ms": 0}}))
    r = asyncio.run(go())
    assert events == ["open", "close"] and r["error"]["code"] == "no_feed"


class IdleStream:
    """Like the engine's PreviewStream: an idle lease clears the frame, which bumps `sequence` with no image."""
    def __init__(self, frame_at=None):
        self.sequence, self.available, self.snaps, self.frame_at = 5, True, 0, frame_at

    async def snapshot(self, after=None):
        self.snaps += 1
        if self.snaps == 2:  # the lease lapsed while the action ran: cleared, no frame
            self.sequence, self.available = self.sequence + 1, False
        if self.snaps == self.frame_at:
            self.sequence, self.available = self.sequence + 1, True
        return {"generation": 0, "sequence": self.sequence, "name": "", "available": self.available, "image": None}


@pytest.mark.parametrize("frame_at,changed", [(None, False), (4, True)])
def test_feed_wait_waits_for_a_frame_after_the_action(desktop_worker, frame_at, changed):
    async def go():
        await desktop_worker.handle({"id": 1, "op": "start", "args": {}})
        desktop_worker._S["stream"] = IdleStream(frame_at)
        await desktop_worker.handle({"id": 2, "op": "press_key", "args": {"app": "Mail", "key": "down"}})
        t0 = asyncio.get_running_loop().time()
        r = await desktop_worker.handle({"id": 3, "op": "feed_wait", "args": {"timeout_ms": 400}})
        return r, asyncio.get_running_loop().time() - t0
    r, took = asyncio.run(go())
    assert r["ok"] and r["result"]["changed"] is changed
    assert took >= 0.35 if not changed else took < 0.35


def test_open_app_launches_a_closed_app(desktop_worker, monkeypatch):
    # The engine's reopen() refuses an app that isn't running ("input_unavailable"); a read launches it.
    calls = []
    app = types.SimpleNamespace(read=lambda: calls.append("read"), reopen=lambda: calls.append("reopen"))
    monkeypatch.setattr(desktop_worker, "_app", lambda sel: app)
    r = asyncio.run(desktop_worker.handle({"id": 1, "op": "open_app", "args": {"bundle_id": "com.apple.calculator"}}))
    assert r["ok"] and calls == ["read", "reopen"]


def test_type_text_replace_reaches_the_engine(desktop_worker, monkeypatch):
    got = []
    el = types.SimpleNamespace(type_text=lambda text, replace=False: got.append((text, replace)))
    monkeypatch.setattr(desktop_worker, "_app", lambda sel: types.SimpleNamespace(element=lambda ref: el))
    for args in ({"app": "a", "ref": "3", "text": "x"}, {"app": "a", "ref": "3", "text": "y", "replace": True}):
        assert asyncio.run(desktop_worker.handle({"id": 1, "op": "type_text", "args": args}))["ok"]
    assert got == [("x", False), ("y", True)]
    app = types.SimpleNamespace(type_text=lambda text: got.append(("app", text)))
    monkeypatch.setattr(desktop_worker, "_app", lambda sel: app)
    assert asyncio.run(desktop_worker.handle({"id": 1, "op": "type_text", "args": {"app": "a", "text": "23*47="}}))["ok"]
    assert got[-1] == ("app", "23*47=")  # no ref: typed into the app (Calculator has no text field)


def test_double_click_and_open_folder(desktop_worker, monkeypatch, tmp_path):
    got, ran = [], []
    monkeypatch.setattr(sys.modules["computer_use"], "ClickOption", lambda count: ("option", count), raising=False)
    el = types.SimpleNamespace(click=lambda *o: got.append(o))
    monkeypatch.setattr(desktop_worker, "_app", lambda sel: types.SimpleNamespace(element=lambda ref: el))
    for args in ({"app": "a", "ref": "3"}, {"app": "a", "ref": "3", "count": 2}):
        assert asyncio.run(desktop_worker.handle({"id": 1, "op": "click", "args": args}))["ok"]
    assert got == [(), (("option", 2),)]
    monkeypatch.setattr(desktop_worker.subprocess, "run", lambda cmd, **kw: ran.append(cmd))
    monkeypatch.setattr(desktop_worker.Path, "home", lambda: tmp_path)
    (tmp_path / "Downloads").mkdir()
    (tmp_path / "x.command").write_text("")
    assert asyncio.run(desktop_worker.handle({"id": 2, "op": "open_folder", "args": {"path": "Downloads"}}))["ok"]
    assert ran == [["open", "-g", "-a", "Finder", str(tmp_path / "Downloads")]]
    for path in ("x.command", "nope", "~/x.command"):  # only a folder opens: a file could run something
        r = asyncio.run(desktop_worker.handle({"id": 3, "op": "open_folder", "args": {"path": path}}))
        assert r["error"]["code"] == "not_a_folder"
    assert len(ran) == 1


def test_menu_read_passes_the_path_and_keeps_the_diff_baseline(desktop_worker, monkeypatch):
    seen = []
    obs = lambda text: types.SimpleNamespace(text=text, screenshot=None)
    app = types.SimpleNamespace(read=lambda view, menu_path=None: (seen.append(menu_path), obs("menu" if menu_path else "win"))[1])
    monkeypatch.setattr(desktop_worker, "_app", lambda sel: app)
    monkeypatch.setattr(desktop_worker, "_bundle", lambda sel: sel)
    read = lambda **kw: asyncio.run(desktop_worker.handle({"id": 1, "op": "read", "args": {"app": "a", **kw}}))["result"]
    read()
    assert read(menu_path=["File"])["text"] == "menu"
    assert read()["diff"] == ""  # the menu read is not the window's last text
    assert seen == [None, ["File"], None]


def test_targets_keep_multi_word_roles(desktop_worker):
    t = desktop_worker._targets("\t224 menu item New Folder, Shortcut: x\n\t67 text field Value: Downloads\n\t13 button All Clear")
    assert t["224"] == {"role": "menu item", "name": "New Folder", "identifier": ""}
    assert t["67"]["role"] == "text field" and t["13"] == {"role": "button", "name": "All Clear", "identifier": ""}


def test_read_reports_the_focused_text_input(desktop_worker, monkeypatch):
    text = ("Reported AX focus in window 0 at capture: element 63.\n\t63 outline (focusable, reports focus) list view\n"
            "\t\t273 text field (text-input, reports focus) Value: untitled folder")
    app = types.SimpleNamespace(read=lambda view: types.SimpleNamespace(text=text, screenshot=None))
    monkeypatch.setattr(desktop_worker, "_app", lambda sel: app)
    monkeypatch.setattr(desktop_worker, "_bundle", lambda sel: sel)
    r = asyncio.run(desktop_worker.handle({"id": 1, "op": "read", "args": {"app": "a"}}))["result"]
    assert r["focus"] == "273"


def test_new_folder_and_move_files_stay_in_home_and_never_overwrite(desktop_worker, monkeypatch, tmp_path):
    monkeypatch.setattr(desktop_worker.Path, "home", lambda: tmp_path)
    d = tmp_path / "demo" / "Downloads"
    d.mkdir(parents=True)
    for n in ("a.pdf", "b.pdf", "c.txt"):
        (d / n).write_text(n)
    call = lambda op, **a: asyncio.run(desktop_worker.handle({"id": 1, "op": op, "args": a}))
    assert call("new_folder", parent="demo", name="Receipts")["ok"] and (tmp_path / "demo" / "Receipts").is_dir()
    assert call("new_folder", parent="demo", name="Receipts")["error"]["code"] == "exists"
    for bad in ("a/b", ".hidden", "", ".."):
        assert call("new_folder", parent="demo", name=bad)["error"]["code"] == "bad_args"
    r = call("move_files", files=["demo/Downloads/a.pdf", str(d / "b.pdf")], to="~/demo/Receipts")
    assert r["result"] == {"moved": ["a.pdf", "b.pdf"]} and sorted(p.name for p in (tmp_path / "demo/Receipts").iterdir()) == ["a.pdf", "b.pdf"]
    (d / "a.pdf").write_text("new")
    assert call("move_files", files=["demo/Downloads/a.pdf"], to="demo/Receipts")["error"]["code"] == "exists"
    assert (d / "a.pdf").exists()  # nothing moved: the target had that name
    outside = tmp_path.parent / "elsewhere.txt"
    outside.write_text("x")
    for files, to in (([str(outside)], "demo/Receipts"), (["demo/Downloads/c.txt"], "/tmp"),
                      (["demo/Downloads/c.txt"], "Library"), (["demo/Downloads/nope.pdf"], "demo/Receipts")):
        assert not call("move_files", files=files, to=to)["ok"]
    assert outside.exists() and (d / "c.txt").exists()


def test_an_app_that_was_quit_and_reopened_gets_a_fresh_handle(desktop_worker, monkeypatch):
    # After Calculator was quit, every call on its cached handle failed with stale_target until the host restarted.
    class Stale(Exception):
        code, detail = "stale_target", "gone"
    made, calls = [], []

    def app(ident):
        n = len(made)
        def reopen():
            calls.append(("reopen", n))
            if n == 0:
                raise Stale()
        h = types.SimpleNamespace(read=lambda **k: "x", reopen=reopen,
                                  press_key=lambda k: (_ for _ in ()).throw(Stale()))
        made.append(h)
        return h
    comp = types.SimpleNamespace(list_apps=lambda: [types.SimpleNamespace(identifier="com.apple.calculator",
                                                                           display_name="Calculator")], app=app)
    monkeypatch.setitem(desktop_worker._S, "computer", comp)
    monkeypatch.setitem(desktop_worker._S, "apps", {})
    call = lambda op, **a: asyncio.run(desktop_worker.handle({"id": 1, "op": op, "args": a}))
    assert call("open_app", bundle_id="com.apple.calculator")["ok"]  # the stale handle was dropped and tried again
    assert calls == [("reopen", 0), ("reopen", 1)]
    r = call("press_key", app="com.apple.calculator", key="a")  # not retried: a key may need a new read first
    assert r["error"]["code"] == "stale_target" and "com.apple.calculator" not in desktop_worker._S["apps"]


def test_save_text_writes_a_new_text_file_in_home_and_shows_it(desktop_worker, monkeypatch, tmp_path):
    # TextEdit's Save sheet took clicks badly in the background (input_unavailable): 17 steps, never saved.
    monkeypatch.setattr(desktop_worker.Path, "home", lambda: tmp_path)
    shown = []
    monkeypatch.setattr(desktop_worker, "_show_in_textedit", shown.append)
    (tmp_path / "Downloads").mkdir()
    call = lambda op, **a: asyncio.run(desktop_worker.handle({"id": 1, "op": op, "args": a}))
    r = call("save_text", path="~/Downloads/Shopping list.txt", text="Milk\nEggs\n")
    assert r["ok"] and (tmp_path / "Downloads/Shopping list.txt").read_text() == "Milk\nEggs\n"
    assert shown == [tmp_path / "Downloads/Shopping list.txt"]
    assert call("save_text", path="~/Downloads/Shopping list.txt", text="x")["error"]["code"] == "exists"
    for path in ("~/Downloads/a.sh", "~/Library/a.txt", "/tmp/a.txt", "~/Nope/a.txt", "~/Downloads/.a.txt"):
        assert not call("save_text", path=path, text="x")["ok"]
    assert call("save_text", path="~/Downloads/b.txt", text=5)["error"]["code"] == "bad_args"
    assert (tmp_path / "Downloads/Shopping list.txt").read_text() == "Milk\nEggs\n" and len(shown) == 1


def test_open_url_opens_a_web_address_in_the_browser_in_the_background(desktop_worker, monkeypatch):
    # Safari by clicks: 13 s to open, 4-7 s a read, Return refused in the background; 91 s and YouTube never opened.
    runs = []
    monkeypatch.setattr(desktop_worker.subprocess, "run", lambda cmd, **k: runs.append(cmd) or types.SimpleNamespace(returncode=0))
    call = lambda op, **a: asyncio.run(desktop_worker.handle({"id": 1, "op": op, "args": a}))
    assert call("open_url", app="com.apple.Safari", url="https://www.youtube.com/results?search_query=cat+videos")["ok"]
    assert runs == [["open", "-g", "-b", "com.apple.Safari", "https://www.youtube.com/results?search_query=cat+videos"]]
    for url in ("file:///etc/passwd", "javascript:alert(1)", "youtube.com", "https://", 5, "https://a.b/" + "x" * 3000):
        assert call("open_url", app="com.apple.Safari", url=url)["error"]["code"] == "bad_args"
    assert call("open_url", app="-a Terminal", url="https://a.b")["error"]["code"] == "bad_args"
    assert len(runs) == 1
    monkeypatch.setattr(desktop_worker.subprocess, "run", lambda cmd, **k: types.SimpleNamespace(returncode=1))
    assert call("open_url", app="com.apple.Safari", url="https://a.b")["error"]["code"] == "failed"  # macOS refused it


def test_in_foreground_an_opened_app_comes_to_the_front(desktop_worker, monkeypatch, tmp_path):
    # Background mode opens with -g so the user's window stays in front; Foreground mode brings the app forward.
    runs, call = _faked(desktop_worker, monkeypatch, tmp_path)
    (tmp_path / "Documents").mkdir()
    (tmp_path / "Documents/CV.pdf").write_text("x")
    shown = []
    monkeypatch.setattr(desktop_worker, "_app", lambda b: types.SimpleNamespace(read=lambda: None, reopen=lambda: shown.append(b)))
    monkeypatch.setitem(desktop_worker._S, "input", "foreground")
    assert call("open_url", app="com.apple.Safari", url="https://www.google.com/travel/flights?q=Flights+to+Paris")["ok"]
    assert call("open_folder", path="~/Documents")["ok"] and call("open_file", path="~/Documents/CV.pdf")["ok"]
    assert call("open_app", bundle_id="com.apple.Maps")["ok"] and call("new_document", text="Milk")["ok"]
    cmds = [r[0] for r in runs]
    assert ["open", "-b", "com.apple.Safari", "https://www.google.com/travel/flights?q=Flights+to+Paris"] in cmds
    assert any(c[:3] == ["open", "-a", "Finder"] for c in cmds) and ["open", str(tmp_path / "Documents/CV.pdf")] in cmds
    assert ["open", "-b", "com.apple.Maps"] in cmds and ["open", "-b", "com.apple.TextEdit"] in cmds
    assert not any(c[:2] == ["open", "-g"] for c in cmds) and shown == ["com.apple.Maps"]
    runs.clear()
    monkeypatch.setitem(desktop_worker._S, "input", "background")
    assert call("open_app", bundle_id="com.apple.Maps")["ok"] and call("new_document", text="Milk")["ok"]
    assert [r[0][0] for r in runs] == ["osascript"]  # nothing brought forward in the background


def test_open_url_takes_mail_maps_music_and_meeting_links(desktop_worker, monkeypatch):
    runs = []
    monkeypatch.setattr(desktop_worker.subprocess, "run", lambda cmd, **k: runs.append(cmd) or types.SimpleNamespace(returncode=0))
    call = lambda op, **a: asyncio.run(desktop_worker.handle({"id": 1, "op": op, "args": a}))
    for app, url in (("com.apple.mail", "mailto:dana@example.com?subject=Hi"), ("com.apple.Maps", "maps://?q=CN Tower"),
                     ("com.apple.Music", "music://music.apple.com/search?term=jazz"), ("us.zoom.xos", "zoommtg://zoom.us/join?confno=1")):
        assert call("open_url", app=app, url=url)["ok"]
    assert [r[-1] for r in runs] == ["mailto:dana@example.com?subject=Hi", "maps://?q=CN%20Tower",
                                     "music://music.apple.com/search?term=jazz", "zoommtg://zoom.us/join?confno=1"]
    for url in ("shortcuts://run-shortcut?name=x", "x-apple.systempreferences:com.apple.preference.security", "ssh://a"):
        assert call("open_url", app="com.apple.Safari", url=url)["error"]["code"] == "bad_args"


def test_shortcuts_are_listed_and_run_by_name(desktop_worker, monkeypatch):
    runs = []

    def run(cmd, **k):
        runs.append((cmd, k.get("input")))
        out = "Focus on\nLights off\n" if cmd[1] == "list" else "done" if cmd[2] == "Lights off" else ""
        return desktop_worker.subprocess.CompletedProcess(cmd, 0 if out else 1, out, "" if out else "no shortcut")
    monkeypatch.setattr(desktop_worker.subprocess, "run", run)
    call = lambda op, **a: asyncio.run(desktop_worker.handle({"id": 1, "op": op, "args": a}))
    assert call("list_shortcuts")["result"] == {"names": ["Focus on", "Lights off"]}
    assert call("run_shortcut", name="Lights off", input="kitchen")["result"] == {"output": "done"}
    assert runs[-1] == (["shortcuts", "run", "Lights off", "--input-path", "-"], "kitchen")
    assert call("run_shortcut", name="Nope")["error"]["code"] == "failed"
    assert call("run_shortcut", name="")["error"]["code"] == "bad_args"


def test_files_are_found_in_home_and_opened(desktop_worker, monkeypatch, tmp_path):
    monkeypatch.setattr(desktop_worker.Path, "home", lambda: tmp_path)
    for name in ("Documents/CV.pdf", "Library/Mail/CV.pdf", ".hidden/CV.pdf"):
        (tmp_path / name).parent.mkdir(parents=True, exist_ok=True)
        (tmp_path / name).write_text("x")
    found = "\n".join(str(tmp_path / n) for n in ("Library/Mail/CV.pdf", ".hidden/CV.pdf", "Documents/CV.pdf", "/etc/CV.pdf"))
    runs = []

    def run(cmd, **k):
        runs.append(cmd)
        return desktop_worker.subprocess.CompletedProcess(cmd, 0, found if cmd[0] == "mdfind" else "", "")
    monkeypatch.setattr(desktop_worker.subprocess, "run", run)
    call = lambda op, **a: asyncio.run(desktop_worker.handle({"id": 1, "op": op, "args": a}))
    assert call("find_files", query="CV")["result"] == {"files": ["~/Documents/CV.pdf"]}
    assert runs[0] == ["mdfind", "-onlyin", str(tmp_path), "CV"]
    assert call("open_file", path="~/Documents/CV.pdf")["ok"] and runs[-1] == ["open", "-g", str(tmp_path / "Documents/CV.pdf")]
    for path in ("~/Library/Mail/CV.pdf", "~/Documents/none.pdf", "/etc/hosts"):
        assert not call("open_file", path=path)["ok"]
    assert call("find_files", query=" ")["error"]["code"] == "bad_args"


def _faked(desktop_worker, monkeypatch, tmp_path, stdout=""):
    """The worker with home at tmp_path and every subprocess recorded (command, input) instead of run."""
    monkeypatch.setattr(desktop_worker.Path, "home", lambda: tmp_path)
    runs = []

    def run(cmd, **k):
        runs.append((cmd, k.get("input")))
        if cmd[0] == "zip":  # zip -j -q out files...: make the archive so the result path exists
            Path(cmd[3]).write_bytes(b"PK")
        return desktop_worker.subprocess.CompletedProcess(cmd, 0, stdout, "")
    monkeypatch.setattr(desktop_worker.subprocess, "run", run)
    return runs, lambda op, **a: asyncio.run(desktop_worker.handle({"id": 1, "op": op, "args": a}))


def test_files_are_renamed_and_copied_never_over_another(desktop_worker, monkeypatch, tmp_path):
    _, call = _faked(desktop_worker, monkeypatch, tmp_path)
    (tmp_path / "Downloads").mkdir()
    (tmp_path / "Downloads/a.pdf").write_text("A")
    (tmp_path / "Downloads/taken.pdf").write_text("T")
    assert call("rename_file", path="~/Downloads/a.pdf", name="report.pdf")["result"] == {"path": "~/Downloads/report.pdf"}
    assert call("copy_file", path="~/Downloads/report.pdf", name="report copy.pdf")["result"] == {"path": "~/Downloads/report copy.pdf"}
    assert (tmp_path / "Downloads/report.pdf").read_text() == (tmp_path / "Downloads/report copy.pdf").read_text() == "A"
    for op in ("rename_file", "copy_file"):
        assert call(op, path="~/Downloads/report.pdf", name="taken.pdf")["error"]["code"] == "exists"
        for name in ("x/y.pdf", ".hidden", "", ".."):
            assert call(op, path="~/Downloads/report.pdf", name=name)["error"]["code"] == "bad_args"
    assert (tmp_path / "Downloads/taken.pdf").read_text() == "T"


def test_files_go_to_the_trash_never_deleted(desktop_worker, monkeypatch, tmp_path):
    _, call = _faked(desktop_worker, monkeypatch, tmp_path)
    (tmp_path / "Downloads").mkdir()
    (tmp_path / ".Trash").mkdir()
    (tmp_path / ".Trash/a.pdf").write_text("old")
    (tmp_path / "Downloads/a.pdf").write_text("new")
    assert call("trash_files", files=["~/Downloads/a.pdf"])["ok"]
    assert not (tmp_path / "Downloads/a.pdf").exists() and (tmp_path / ".Trash/a.pdf").read_text() == "old"
    assert [p.read_text() for p in (tmp_path / ".Trash").glob("a *.pdf")] == ["new"]
    assert call("trash_files", files=["~/Library/x"])["error"]["code"] == "off_limits"


def test_a_files_text_is_read_and_cut(desktop_worker, monkeypatch, tmp_path):
    runs, call = _faked(desktop_worker, monkeypatch, tmp_path, stdout="from the tool")
    (tmp_path / "Documents").mkdir()
    for name in ("n.txt", "d.docx", "p.pdf"):
        (tmp_path / "Documents" / name).write_text("x" * 30_000 if name == "n.txt" else "bin")
    assert call("read_file", path="~/Documents/n.txt")["result"]["text"] == "x" * 20_000
    assert call("read_file", path="~/Documents/d.docx")["result"]["text"] == "from the tool"
    assert runs[-1][0] == ["textutil", "-convert", "txt", "-stdout", str(tmp_path / "Documents/d.docx")]
    assert call("read_file", path="~/Documents/p.pdf")["result"]["text"] == "from the tool"
    assert runs[-1][0][:3] == ["osascript", "-l", "JavaScript"] and runs[-1][0][-1] == str(tmp_path / "Documents/p.pdf")
    assert call("read_file", path="~/Documents/missing.txt")["error"]["code"] == "not_found"


def test_files_are_zipped_into_a_new_archive(desktop_worker, monkeypatch, tmp_path):
    runs, call = _faked(desktop_worker, monkeypatch, tmp_path)
    (tmp_path / "Downloads").mkdir()
    for n in ("a.png", "b.png"):
        (tmp_path / "Downloads" / n).write_text(n)
    files = ["~/Downloads/a.png", "~/Downloads/b.png"]
    assert call("zip_files", files=files, name="shots")["result"] == {"path": "~/Downloads/shots.zip"}
    # Made in a folder of its own, then given its name.
    assert Path(runs[-1][0][3]).name == "shots.zip" and (tmp_path / "Downloads/shots.zip").is_file()
    assert runs[-1][0][:3] + runs[-1][0][4:] == ["zip", "-j", "-q",
                           str(tmp_path / "Downloads/a.png"), str(tmp_path / "Downloads/b.png")]
    assert call("zip_files", files=files, name="shots")["error"]["code"] == "exists"
    assert call("zip_files", files=files, name="../x")["error"]["code"] == "bad_args"


def test_a_mail_draft_gets_its_attachments_and_is_never_sent(desktop_worker, monkeypatch, tmp_path):
    runs, call = _faked(desktop_worker, monkeypatch, tmp_path)
    (tmp_path / "Downloads").mkdir()
    (tmp_path / "Downloads/r.pdf").write_text("r")
    assert call("mail_draft", to="dana@example.com", subject="Report", body="Here it is",
                attachments=["~/Downloads/r.pdf"])["ok"]
    cmd = runs[-1][0]
    assert cmd[:2] == ["osascript", "-e"] and "send" not in cmd[2].replace("sender", "")
    assert cmd[3:] == ["--", "dana@example.com", "Report", "Here it is", str(tmp_path / "Downloads/r.pdf")]  # argv, not the script
    assert call("mail_draft", to="", subject="s", body="b", attachments=["~/Library/x.pdf"])["error"]["code"] == "off_limits"
    assert len(runs) == 1


def test_a_new_document_opens_in_textedit_with_the_text_and_saves_nothing(desktop_worker, monkeypatch, tmp_path):
    runs, call = _faked(desktop_worker, monkeypatch, tmp_path)
    assert call("new_document", text="Shopping list\nMilk")["ok"]
    cmd = runs[-1][0]
    assert cmd[:2] == ["osascript", "-e"] and "TextEdit" in cmd[2] and "save" not in cmd[2]
    assert cmd[3:] == ["--", "Shopping list\nMilk"]  # argv, not the script
    # text that starts with a dash would be read as an option of osascript without the "--" before it
    assert call("new_document", text="- Milk\n- Eggs")["ok"] and runs[-1][0][3:] == ["--", "- Milk\n- Eggs"]
    assert call("new_document", text=5)["error"]["code"] == "bad_args" and len(runs) == 2
    assert not any(tmp_path.rglob("*.txt"))


def test_apps_are_quit_or_hidden_and_text_copied(desktop_worker, monkeypatch, tmp_path):
    runs, call = _faked(desktop_worker, monkeypatch, tmp_path)
    assert call("quit_app", app="com.apple.Music")["ok"] and call("hide_app", app="com.apple.Music")["ok"]
    assert [r[0][:3] + r[0][-2:] for r in runs] == [["osascript", "-l", "JavaScript", "com.apple.Music", "quit"],
                                                    ["osascript", "-l", "JavaScript", "com.apple.Music", "hide"]]
    assert call("quit_app", app="-e x")["error"]["code"] == "bad_args"
    assert call("copy_text", text="hello")["ok"] and runs[-1] == (["pbcopy"], "hello")


def test_only_whether_the_clipboard_still_holds_a_text_is_told(desktop_worker, monkeypatch):
    held = ["héllo “你好”\n".encode()]
    monkeypatch.setattr(desktop_worker.subprocess, "run", lambda cmd, **k: types.SimpleNamespace(stdout=held[0] if cmd == ["pbpaste"] else b""))
    call = lambda text: asyncio.run(desktop_worker.handle({"id": 1, "op": "copied", "args": {"text": text}}))["result"]
    assert call("héllo “你好”\n") == {"same": True}
    held[0] = b"the user's own"
    assert call("héllo “你好”\n") == {"same": False}


def test_a_folders_files_are_listed_newest_first(desktop_worker, monkeypatch, tmp_path):
    import os
    _, call = _faked(desktop_worker, monkeypatch, tmp_path)
    (tmp_path / "Downloads/sub").mkdir(parents=True)
    for i, n in enumerate(("old.pdf", "new.pdf", ".hidden")):
        (tmp_path / "Downloads" / n).write_text("x" * 2048)
        os.utime(tmp_path / "Downloads" / n, (1_700_000_000 + i, 1_700_000_000 + i))
    os.utime(tmp_path / "Downloads/sub", (1_600_000_000, 1_600_000_000))
    files = call("list_files", path="~/Downloads")["result"]["files"]
    assert [f["path"] for f in files] == ["~/Downloads/new.pdf", "~/Downloads/old.pdf", "~/Downloads/sub/"]
    assert files[0]["kb"] == 2 and files[0]["modified"].startswith("2023-11-14")
    assert call("list_files", path="~/Library")["error"]["code"] == "off_limits"


def test_quitting_an_app_that_is_not_running_is_no_failure_but_hiding_it_is(desktop_worker, monkeypatch):
    monkeypatch.setattr(desktop_worker, "_tool", lambda *a, **k: "not running\n")
    ask = lambda op: asyncio.run(desktop_worker.handle({"id": 1, "op": op, "args": {"app": "com.apple.calculator"}}))
    assert ask("quit_app")["ok"] and not ask("hide_app")["ok"]
    monkeypatch.setattr(desktop_worker, "_tool", lambda *a, **k: "refused\n")
    assert not ask("quit_app")["ok"]


def test_open_folder_stays_in_the_home_folder_like_every_other_path(desktop_worker, monkeypatch, tmp_path):
    # It expanded "~" itself and skipped the guard: any folder opened, and the test above passed only on a machine
    # whose real home has a Documents folder.
    runs, call = _faked(desktop_worker, monkeypatch, tmp_path)
    for name in ("Documents", "Library", ".ssh"):
        (tmp_path / name).mkdir()
    assert call("open_folder", path="~/Documents")["ok"]
    assert runs[-1][0][-1] == str(tmp_path / "Documents") and len(runs) == 1
    for path, code in (("~/Library", "off_limits"), ("~/.ssh", "off_limits"), ("/", "outside_home"),
                       ("~/Documents/../..", "outside_home"), ("~/Missing", "not_a_folder")):
        assert call("open_folder", path=path)["error"]["code"] == code, path
    assert len(runs) == 1


def test_library_is_off_limits_in_any_case(desktop_worker, monkeypatch, tmp_path):
    # The Mac's usual volume ignores case, so "~/library" is the Library folder too.
    _, call = _faked(desktop_worker, monkeypatch, tmp_path)
    (tmp_path / "library").mkdir()
    (tmp_path / "library/x.txt").write_text("secret")
    for path in ("~/library/x.txt", "~/LIBRARY/x.txt", "~/Library/x.txt"):
        assert call("read_file", path=path)["error"]["code"] == "off_limits", path
    assert call("list_files", path="~/library")["error"]["code"] == "off_limits"


def test_a_file_is_never_read_whole(desktop_worker, monkeypatch, tmp_path):
    _, call = _faked(desktop_worker, monkeypatch, tmp_path, stdout="from the tool")
    (tmp_path / "big.log").write_text("x" * (desktop_worker.READ_CHARS + 500))
    reads = []
    real_open = open

    def counted(*a, **k):
        f = real_open(*a, **k)
        read = f.read
        f.read = lambda n=-1: (reads.append(n), read(n))[1]
        return f
    monkeypatch.setattr("builtins.open", counted)
    assert len(call("read_file", path="~/big.log")["result"]["text"]) == desktop_worker.READ_CHARS
    assert reads == [desktop_worker.READ_CHARS]  # asked for that much, not for the file
    monkeypatch.undo()
    _, call = _faked(desktop_worker, monkeypatch, tmp_path, stdout="from the tool")
    monkeypatch.setattr(desktop_worker, "DOC_BYTES", 10)
    (tmp_path / "small.docx").write_bytes(b"12345")
    (tmp_path / "large.docx").write_bytes(b"x" * 11)
    (tmp_path / "large.pdf").write_bytes(b"x" * 11)
    assert call("read_file", path="~/small.docx")["result"]["text"] == "from the tool"
    assert call("read_file", path="~/large.docx")["error"]["code"] == "too_large"
    assert call("read_file", path="~/large.pdf")["error"]["code"] == "too_large"


def test_open_file_opens_documents_and_nothing_that_could_run(desktop_worker, monkeypatch, tmp_path):
    # `open` on a script starts Terminal and runs it, and the path may come from text on the screen.
    runs, call = _faked(desktop_worker, monkeypatch, tmp_path)
    for name in ("Report.PDF", "photo.heic", "notes.txt"):
        (tmp_path / name).write_text("x")
        assert call("open_file", path=f"~/{name}")["ok"], name
    assert len(runs) == 3
    for name in ("run.command", "run.COMMAND", "x.terminal", "x.tool", "x.sh", "x.py", "x.jar", "x.pkg", "x.dmg",
                 "x.inetloc", "x.webloc", "x.mobileconfig", "x.scpt", "x.shortcut", "x.html", "x.docm", "program",
                 "report.pdf.command"):
        (tmp_path / name).write_text("x")
        assert call("open_file", path=f"~/{name}")["error"]["code"] == "off_limits", name
    # A link named like a document is judged by the file it leads to.
    (tmp_path / "invoice.pdf").symlink_to(tmp_path / "run.command")
    assert call("open_file", path="~/invoice.pdf")["error"]["code"] == "off_limits"
    assert len(runs) == 3


def test_no_file_is_written_through_a_link_or_over_anything(desktop_worker, monkeypatch, tmp_path):
    """A dangling link counts as taken: `exists()` says no file is there, and a copy followed it out of the home
    folder (review of #377)."""
    home, outside = tmp_path / "home", tmp_path / "outside"
    d, to = home / "Downloads", home / "Receipts"
    for folder in (d, to, outside, home / ".Trash"):
        folder.mkdir(parents=True)
    monkeypatch.setenv("HOME", str(home))
    run = desktop_worker.subprocess.run
    monkeypatch.setattr(desktop_worker.subprocess, "run", lambda cmd, **kw: (
        Path(cmd[3]).write_text("archive"), types.SimpleNamespace(returncode=0, stdout="", stderr=""))[1]
        if cmd[0] == "zip" else run(cmd, **kw))
    (d / "a.pdf").write_text("a")
    (outside / "real.txt").write_text("theirs")
    for link in (d / "taken", d / "taken.zip", to / "a.pdf", home / ".Trash/a.pdf"):
        link.symlink_to(outside / "made.txt")
    (d / "live").symlink_to(outside / "real.txt")
    call = lambda op, **args: asyncio.run(desktop_worker.handle({"id": 1, "op": op, "args": args}))
    for op, args in [("copy_file", {"path": "~/Downloads/a.pdf", "name": "taken"}),
                     ("copy_file", {"path": "~/Downloads/a.pdf", "name": "live"}),
                     ("rename_file", {"path": "~/Downloads/a.pdf", "name": "taken"}),
                     ("rename_file", {"path": "~/Downloads/a.pdf", "name": "live"}),
                     ("new_folder", {"parent": "~/Downloads", "name": "taken"}),
                     ("zip_files", {"files": ["~/Downloads/a.pdf"], "name": "taken"}),
                     ("move_files", {"files": ["~/Downloads/a.pdf"], "to": "~/Receipts"})]:
        assert call(op, **args)["error"]["code"] == "exists", op
        assert (d / "a.pdf").read_text() == "a", op
    assert not (outside / "made.txt").exists() and (outside / "real.txt").read_text() == "theirs"
    assert (d / "taken").is_symlink() and (to / "a.pdf").is_symlink()
    # Nothing half made is left behind.
    assert sorted(p.name for p in d.iterdir()) == ["a.pdf", "live", "taken", "taken.zip"]
    # The Trash takes it under another name.
    assert call("trash_files", files=["~/Downloads/a.pdf"])["ok"] and not (d / "a.pdf").exists()
    assert (home / ".Trash/a.pdf").is_symlink() and len(list((home / ".Trash").iterdir())) == 2
    assert not (outside / "made.txt").exists()


def test_a_file_that_appears_after_the_check_is_not_overwritten(desktop_worker, monkeypatch, tmp_path):
    """The operation itself refuses, not a look before it."""
    a, b = tmp_path / "a.txt", tmp_path / "b.txt"
    a.write_text("a")
    b.write_text("b")
    if sys.platform == "darwin":  # elsewhere (these tests on CI) the rename has only the look
        monkeypatch.setattr(desktop_worker.os.path, "lexists", lambda p: False)
    for write in (desktop_worker._rename_new, desktop_worker._copy_new):
        with pytest.raises(desktop_worker.Err) as e:
            write(a, b)
        assert e.value.code == "exists" and (a.read_text(), b.read_text()) == ("a", "b")


def test_what_was_made_is_not_failed_by_a_window_that_stays_behind(desktop_worker, monkeypatch, tmp_path):
    """The document is there, the file is written: showing it comes after, and may take too long (review of #399).
    The program that makes it running out of time is another thing: nobody knows whether it did."""
    monkeypatch.setattr(desktop_worker.Path, "home", lambda: tmp_path)
    desktop_worker._S["input"] = "foreground"
    slow, runs = {"open"}, []

    def run(cmd, timeout=None, **k):
        runs.append(cmd[0])
        if cmd[0] in slow:
            raise desktop_worker.subprocess.TimeoutExpired(cmd, timeout)
        return desktop_worker.subprocess.CompletedProcess(cmd, 0, "", "")
    monkeypatch.setattr(desktop_worker.subprocess, "run", run)
    call = lambda op, **a: asyncio.run(desktop_worker.handle({"id": 1, "op": op, "args": a}))
    assert call("new_document", text="a list")["ok"] and runs == ["osascript", "open"]
    assert call("save_text", path="~/list.txt", text="a list")["ok"] and (tmp_path / "list.txt").read_text() == "a list"
    slow = {"osascript", "shortcuts", "zip"}
    (tmp_path / "a.txt").write_text("a")
    for op, args in [("new_document", {"text": "a list"}), ("run_shortcut", {"name": "Pay rent"}),
                     ("mail_draft", {"to": "", "subject": "Hi", "body": ""}),
                     ("zip_files", {"files": ["~/a.txt"], "name": "a"})]:
        # The task loop ends a task at this detail (task.rs, `Task::call`).
        assert call(op, **args)["error"] == {"code": "error", "detail": "TimeoutExpired"}, op
    assert not (tmp_path / "a.zip").exists()


def test_keys_and_reads_go_to_the_window_named_and_a_direct_write_is_told(desktop_worker, monkeypatch):
    got = []
    made = lambda *routes: types.SimpleNamespace(impact=types.SimpleNamespace(attempts=[{"route": r} for r in routes]))
    el = types.SimpleNamespace(type_text=lambda text, replace=False: made(*text.split()), focus=lambda: got.append("focus"))
    app = types.SimpleNamespace(element=lambda ref: el, type_text=lambda text, **k: got.append((text, k)), read=lambda view, **k: got.append(
        (view, k)) or types.SimpleNamespace(text='Window 3, App: "Safari"; more\n1 button Go', screenshot=None))
    monkeypatch.setattr(desktop_worker, "_app", lambda sel: app)
    monkeypatch.setattr(desktop_worker, "_bundle", lambda sel: "com.apple.Safari")
    do = lambda op, **a: asyncio.run(desktop_worker.handle({"id": 1, "op": op, "args": {"app": "a", **a}}))["result"]
    assert do("read")["window"] == 3 and do("read", window=3)["window"] == 3 and do("type_text", text="hi", window=3) == {}
    assert got == [("tree", {}), ("tree", {"window": 3}), ("hi", {"window": 3})]
    several = ('App: "Safari".\nWindow 0: "Other" (not expanded); window=0\nWindow 2: (current, reports input); window=2\n'
               "Reported AX focus in window 0 at capture: element 40.\n90 standard window Form")
    app.read = lambda view, **k: types.SimpleNamespace(text=several, screenshot=None)
    assert (do("read")["window"], do("read")["active"]) == (2, 0)
    assert do("type_text", ref="5", text="key_sequence native_text_edit") == {"direct": True}
    assert do("type_text", ref="5", text="native_text_edit key_sequence") == {"direct": False}  # prepared, then keys
    assert do("focus", ref="5") == {} and got[-1] == "focus"


def test_after_a_window_was_named_a_read_without_one_is_of_the_front_window(desktop_worker, monkeypatch):
    """A form is filled in its own window, by number. The engine's next read with no window was still of that one: a
    second form, open in front of it, was not found (real Safari)."""
    got, front = [], [5]
    info = types.SimpleNamespace(id=9, display_name="Safari", identifier="com.apple.Safari", is_running=True)
    app = types.SimpleNamespace(read=lambda view, **k: got.append(k.get("window")) or types.SimpleNamespace(
        text=f"Window {k.get('window', 0)}, App: \"Safari\"; more", screenshot=None), type_text=lambda text, **k: None)
    choice = lambda ref, app_id=9: types.SimpleNamespace(app_id=app_id, window_ref=ref)
    comp = types.SimpleNamespace(list_apps=lambda: [info], app=lambda sel: app, list_windows=lambda app_name: types.SimpleNamespace(
        windows=(choice(1, 4), *map(choice, front))))
    monkeypatch.setattr(desktop_worker, "_comp", lambda: comp)
    do = lambda op, **a: asyncio.run(desktop_worker.handle({"id": 1, "op": op, "args": {"app": "com.apple.Safari", **a}}))
    do("read")
    assert got == [None]  # nothing was named: the engine finds the front one itself
    do("read", window=3)
    assert do("read")["result"]["window"] == 5 and got == [None, 3, 5]  # not 1: that is another app's
    front[:] = [7, 5]
    do("read")
    assert got[-1] == 7
    front.clear()  # none on this desktop
    do("read")
    assert got[-1] is None
    do("start", input="background")  # a new engine
    front[:] = [7]
    do("read")
    assert got[-1] is None
