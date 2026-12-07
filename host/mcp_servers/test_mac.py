import asyncio
from datetime import datetime

import pytest

from .mac import mcp, open_url, parse_due


def test_only_the_read_only_tools_are_marked_read_only():
    tools = {t.name: t.annotations.readOnlyHint for t in asyncio.run(mcp.list_tools())}
    assert tools == {"now": True, "list_shortcuts": True, "run_shortcut": False, "open_url": False, "create_reminder": False}


def test_open_url_opens_only_web_links():
    with pytest.raises(ValueError):
        open_url("file:///etc/passwd")


def test_reminder_due_accepts_bare_times():
    now = datetime(2026, 12, 3, 14, 50)
    assert parse_due("2026-12-03T15:00:00-05:00", now) == datetime(2026, 12, 3, 15, 0)
    assert parse_due("15:00", now) == datetime(2026, 12, 3, 15, 0)
    assert parse_due("3 pm", now) == parse_due("3:00 PM", now) == datetime(2026, 12, 3, 15, 0)
    assert parse_due("9:30am", now) == datetime(2026, 12, 4, 9, 30)  # already past today: tomorrow
    with pytest.raises(ValueError):
        parse_due("later", now)


def test_the_example_config_starts_this_server(monkeypatch):
    from pathlib import Path

    import httpx
    from fastapi.testclient import TestClient

    from ..sessions.app import create_app
    root = Path(__file__).resolve().parents[2]
    monkeypatch.chdir(root)  # the example runs `python -m host.mcp_servers.mac` from the repository root
    monkeypatch.setenv("OPENVOICE_MCP", str(root / "host" / "mcp.example.json"))
    with TestClient(create_app(httpx.MockTransport(lambda req: httpx.Response(503))), base_url="http://127.0.0.1") as c:
        assert c.get("/v1/capabilities").json()["tools"]["mcp"] == [
            "create_reminder", "list_shortcuts", "now", "open_url", "run_shortcut"]
