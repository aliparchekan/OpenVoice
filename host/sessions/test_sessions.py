import httpx
import pytest
from fastapi.testclient import TestClient

from .app import create_app


@pytest.fixture
def backend(monkeypatch):
    for k in ("HOST", "TOKEN", "ASR_URL", "ASR_MODEL"):
        monkeypatch.delenv("OPENVOICE_" + k, raising=False)
    calls = []
    def serve(req):
        calls.append(req)
        assert req.url.path == "/v1/models"
        return httpx.Response(200, json={"data": [{"id": "Qwen/Qwen3-ASR-1.7B"}]})
    return httpx.MockTransport(serve), calls


def connect(backend):
    return TestClient(create_app(backend[0]), base_url="http://127.0.0.1")


def test_health(backend):
    with connect(backend) as c:
        assert c.get("/v1/health").json() == dict(
            status="ok", version="0.1.0", backends=dict(asr=dict(ok=True, model="Qwen/Qwen3-ASR-1.7B")))


def test_health_down(monkeypatch):
    monkeypatch.delenv("OPENVOICE_TOKEN", raising=False)
    def offline(req):
        raise httpx.ConnectError("offline")
    with TestClient(create_app(httpx.MockTransport(offline)), base_url="http://127.0.0.1") as c:
        assert c.get("/v1/health").json()["status"] == "down"


def test_auth(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_HOST", "0.0.0.0")
    with pytest.raises(ValueError):
        create_app()
    monkeypatch.setenv("OPENVOICE_TOKEN", "test")
    with connect(backend) as c:
        r = c.get("/v1/health")
        assert r.status_code == 401 and r.json()["error"]["code"] == "unauthorized"
        assert c.get("/v1/health", headers={"Authorization": "Bearer wrong"}).status_code == 401
        assert c.get("/v1/health", headers={"Authorization": "Bearer test"}).status_code == 200


def test_other_web_pages_cannot_use_the_host(backend):
    with connect(backend) as c:
        evil = {"origin": "http://evil.example"}
        assert c.get("/v1/health", headers=evil).json()["error"]["code"] == "forbidden_origin"
        assert c.get("/v1/health", headers={"host": "evil.example"}).status_code == 403  # DNS rebinding
        assert c.get("/v1/health", headers={"origin": "http://127.0.0.1"}).status_code == 200  # the host's own page


def test_other_origins_work_with_the_token(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_TOKEN", "test")
    with connect(backend) as c:
        assert c.get("/v1/health", headers={"origin": "tauri://localhost", "Authorization": "Bearer test"}).status_code == 200
