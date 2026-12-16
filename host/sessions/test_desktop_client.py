import asyncio
import importlib.util
import sys
import types
from pathlib import Path

import pytest

from .desktop_client import DesktopWorker, WorkerError

FAKE = '''
import json, os, sys, time
for line in sys.stdin:
    r = json.loads(line)
    op = r["op"]
    if op == "click":
        time.sleep(30)
    if op == "read":
        os._exit(1)
    if op == "bad":
        out = {"id": r["id"], "ok": False, "error": {"code": "not_found", "detail": "x"}}
    elif op == "close":
        out = {"id": r["id"], "ok": True, "result": {}}
    else:
        out = {"id": r["id"], "ok": True, "result": {"apps": [{"id": 1}], "pid": os.getpid()}}
    print(json.dumps(out), flush=True)
'''


@pytest.fixture
def worker(tmp_path, monkeypatch):
    script = tmp_path / "fake.py"
    script.write_text(FAKE)
    from . import desktop_client
    monkeypatch.setattr(desktop_client, "_WORKER", script)
    return lambda **kw: DesktopWorker(sys.executable, **kw)


def test_call_round_trip(worker):
    async def go():
        w = worker()
        try:
            return await w.call("list_apps")
        finally:
            await w.close()
    assert asyncio.run(go())["apps"] == [{"id": 1}]


def test_error_reply_raises(worker):
    async def go():
        w = worker()
        try:
            await w.call("bad")
        finally:
            await w.close()
    with pytest.raises(WorkerError) as e:
        asyncio.run(go())
    assert e.value.code == "not_found"


def test_hang_times_out_and_restarts(worker):
    async def go():
        w = worker(action_timeout=0.5)
        try:
            pid1 = (await w.call("list_apps"))["pid"]
            t0 = asyncio.get_running_loop().time()
            with pytest.raises(WorkerError) as e:
                await w.call("click")
            assert e.value.code == "worker_failed" and asyncio.get_running_loop().time() - t0 < 1.0
            assert (await w.call("list_apps"))["pid"] != pid1
        finally:
            await w.close()
    asyncio.run(go())


def test_crash_restarts(worker):
    async def go():
        w = worker()
        try:
            with pytest.raises(WorkerError) as e:
                await w.call("read")
            assert e.value.code == "worker_failed"
            assert (await w.call("list_apps"))["apps"]
        finally:
            await w.close()
    asyncio.run(go())


@pytest.fixture
def desktop_worker(monkeypatch):
    mod = types.ModuleType("computer_use")
    mod.Computer = lambda **kw: types.SimpleNamespace(close=lambda: None, kw=kw)
    monkeypatch.setitem(sys.modules, "computer_use", mod)
    path = Path(__file__).resolve().parent.parent / "workers" / "desktop_worker.py"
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
