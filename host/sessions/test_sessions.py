import asyncio
import json
import threading
import time

import httpx
import pytest
from fastapi.testclient import TestClient

from .app import create_app, wav


@pytest.fixture
def backend(monkeypatch):
    for k in ("HOST", "TOKEN", "ASR_URL", "ASR_MODEL", "ASR_FAST_URL", "ASR_FAST_MODEL"):
        monkeypatch.delenv("OPENVOICE_" + k, raising=False)
    monkeypatch.setenv("OPENVOICE_MAX_AUDIO_SECONDS", "5")
    monkeypatch.setenv("OPENVOICE_ASR_FAST_URL", "none")
    calls = []
    def serve(req):
        calls.append(req)
        body = req.read()
        if req.url.path == "/v1/models":
            return httpx.Response(200, json={"data": [{"id": "Qwen/Qwen3-ASR-1.7B"}]})
        assert req.url.path == "/v1/audio/transcriptions"
        if b"offline" in body:
            raise httpx.ConnectError("offline")
        if b"broken" in body:
            return httpx.Response(500)
        return httpx.Response(200, json={"text": "language English<asr_text>um hi there"})
    return httpx.MockTransport(serve), calls


def connect(backend):
    return TestClient(create_app(backend[0]), base_url="http://127.0.0.1")


def post(client, opts=None, data=None):
    return client.post("/v1/dictate", files={"audio": ("clip.wav", wav(b"\1\0"*1600) if data is None else data)},
                       data={"options": json.dumps(opts or {})})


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


def test_dictate(backend):
    with connect(backend) as c:
        caps = c.get("/v1/capabilities").json()
        assert caps["contract"] == "0.7" and caps["modes"] == ["transcribe"] and caps["audio_formats"] == ["wav", "m4a", "webm", "mp3"]
        assert not caps["listen"]["available"] and caps["speeds"] == ["accurate"]
        opts = {"dictionary": [{"term": "OpenVoice", "aliases": ["open voice"]}], "language": "en"}
        result = post(c, opts).json()
        assert (result["text"], result["raw"], result["language"], result["mode"]) == ("um hi there", "um hi there", "en", "transcribe")
        assert result["warnings"] == [] and result["models"] == {"asr": "Qwen/Qwen3-ASR-1.7B"}
        assert b"OpenVoice" in backend[1][-1].content  # dictionary terms go to the speech model as hints
        assert post(c).json()["request_id"] != post(c).json()["request_id"]


def test_speed_switch_picks_the_fast_model(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_ASR_FAST_URL", "http://fast")
    with connect(backend) as c:
        assert c.get("/v1/capabilities").json()["speeds"] == ["accurate", "fast"]
        assert list(c.get("/v1/health").json()["backends"]) == ["asr", "asr_fast"]
        body = post(c, {"speed": "fast"}).json()
        asr_calls = [r for r in backend[1] if r.url.path.endswith("transcriptions")]
        assert asr_calls[-1].url.host == "fast" and body["models"]["asr"] == "Qwen3-ASR-1.7B-4bit"
        post(c)
        assert [r for r in backend[1] if r.url.path.endswith("transcriptions")][-1].url.host == "127.0.0.1"


def test_the_fast_route_defaults_to_the_start_script_server(monkeypatch):
    from .. import router
    monkeypatch.delenv("OPENVOICE_ASR_FAST_URL", raising=False)
    assert router.load()["asr_fast"].url == "http://127.0.0.1:8103"
    monkeypatch.setenv("OPENVOICE_ASR_FAST_URL", "none")
    assert "asr_fast" not in router.load()


def test_retry_gets_the_kept_result(backend):
    with connect(backend) as c:
        result = post(c, {"request_id": "abc"}).json()
        asr_calls = len(backend[1])
        assert post(c, {"request_id": "abc"}, b"").json() == result  # same id: no second recognition
        assert len(backend[1]) == asr_calls


def test_kept_results_are_bounded_and_expire(backend, monkeypatch):
    from . import app as app_module
    monkeypatch.setattr(app_module, "KEEP_MAX", 2)
    with connect(backend) as c:
        for key in ("a", "b", "c"):  # "a" is dropped to make room for "c"
            post(c, {"request_id": key})
        calls = len(backend[1])
        post(c, {"request_id": "c"})
        assert len(backend[1]) == calls  # still kept
        post(c, {"request_id": "a"})
        assert len(backend[1]) == calls + 1  # recognised again
    monkeypatch.setattr(app_module, "KEEP_SECONDS", 0)
    with connect(backend) as c:
        post(c, {"request_id": "x"})
        calls = len(backend[1])
        post(c, {"request_id": "x"})
        assert len(backend[1]) == calls + 1  # expired: recognised again


def test_simultaneous_requests_with_one_id_share_one_recognition(backend):
    import asyncio
    app = create_app(backend[0])

    async def run():
        async with app.router.lifespan_context(app), httpx.AsyncClient(
                transport=httpx.ASGITransport(app), base_url="http://127.0.0.1") as c:
            return await asyncio.gather(*(c.post(
                "/v1/dictate", files={"audio": ("a.wav", wav(b"\1\0" * 1600))},
                data={"options": json.dumps({"request_id": "same"})}) for _ in range(3)))
    texts = {r.json()["text"] for r in asyncio.run(run())}
    assert texts == {"um hi there"} and len(backend[1]) == 1


def test_session_limit(monkeypatch):
    monkeypatch.delenv("OPENVOICE_TOKEN", raising=False)
    monkeypatch.setenv("OPENVOICE_MAX_SESSIONS", "1")
    async def slow(req):
        await asyncio.sleep(0.5)
        return httpx.Response(200, json={"text": "hi"})
    with TestClient(create_app(httpx.MockTransport(slow)), base_url="http://127.0.0.1") as c:
        first = []
        worker = threading.Thread(target=lambda: first.append(post(c)))
        worker.start()
        time.sleep(0.2)
        busy = post(c)
        assert busy.status_code == 429 and busy.headers["retry-after"] and busy.json()["error"]["retryable"]
        worker.join()
        assert first[0].status_code == 200 and post(c).status_code == 200  # the slot is free again


@pytest.mark.parametrize("opts,audio,status,code", [
    ({"mode": "polish"}, b"", 400, "unsupported_option"),  # arrives with the clean-up PR
    ({"mode": "command"}, b"", 400, "unsupported_option"), ({"output_language": "en"}, b"", 400, "unsupported_option"),
    ({"speed": "fast"}, None, 400, "unsupported_option"),  # this host has no fast speech model
    ({"dictionary": [{}]}, b"", 400, "bad_request"), ({}, b"invalid", 415, "bad_audio"),
    ({}, wav(b"\1\0" * (5 * 16000 + 1)), 413, "audio_too_long"),  # the fixture allows 5 s
    ({"dictionary": [{"term": "offline"}]}, None, 503, "backend_unavailable"),
    ({"dictionary": [{"term": "broken"}]}, None, 502, "asr_failed")])
def test_errors(backend, opts, audio, status, code):
    with connect(backend) as c:
        r = post(c, opts, audio)
        assert r.status_code == status and r.json()["error"]["code"] == code


def upload(app, pieces, pause=0.0):
    """Sends a chunked multipart upload (no Content-Length) straight to the ASGI app, 64 KB at a time.
    Returns (status, error code, pieces the host read)."""
    import asyncio
    head = b'--b\r\nContent-Disposition: form-data; name="audio"; filename="a.wav"\r\n\r\n'
    chunks = [head] + [bytes(64 * 1024)] * pieces + [b"\r\n--b--\r\n"]
    read, out = [], []

    async def receive():
        await asyncio.sleep(pause)
        read.append(1)
        return {"type": "http.request", "body": chunks[len(read) - 1], "more_body": len(read) < len(chunks)}

    async def send(message):
        out.append(message)

    scope = {"type": "http", "asgi": {"version": "3.0"}, "http_version": "1.1", "method": "POST", "scheme": "http",
             "path": "/v1/dictate", "raw_path": b"/v1/dictate", "query_string": b"", "root_path": "",
             "headers": [(b"host", b"127.0.0.1"), (b"content-type", b"multipart/form-data; boundary=b")],
             "client": ("127.0.0.1", 1), "server": ("127.0.0.1", 8765)}
    asyncio.run(app(scope, receive, send))
    body = json.loads(b"".join(m.get("body", b"") for m in out if m["type"] == "http.response.body"))
    return out[0]["status"], body["error"]["code"], len(read)


def test_an_oversized_upload_is_refused_while_it_arrives(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_MAX_AUDIO_SECONDS", "1")  # 32 KB of PCM plus 1 MB for the form
    with connect(backend) as c:
        r = c.post("/v1/dictate", files={"audio": ("a.wav", bytes(2 * 1024 * 1024))})  # declared size: refused unread
        assert (r.status_code, r.json()["error"]["code"]) == (413, "audio_too_long")
    status, code, read = upload(create_app(backend[0]), pieces=200)  # 12.5 MB, size not declared
    assert (status, code) == (413, "audio_too_long") and read < 20  # stopped near the limit


def test_a_slow_upload_times_out(backend, monkeypatch):
    from . import app as app_module
    monkeypatch.setattr(app_module, "UPLOAD_SECONDS", 0.3)
    status, code, read = upload(create_app(backend[0]), pieces=10, pause=0.1)
    assert (status, code) == (408, "upload_timeout") and read < 6


def test_compressed_upload(backend):
    import subprocess
    encoded = subprocess.run(
        ["ffmpeg", "-loglevel", "error", "-i", "pipe:0", "-f", "mp3", "pipe:1"],
        input=wav(b"\0\x40" * 8000), capture_output=True, check=True).stdout
    with connect(backend) as c:
        assert post(c, data=encoded).json()["text"] == "um hi there"
        assert b"RIFF" in backend[1][0].content  # the speech model always gets WAV


def test_silence_and_bad_forms(backend):
    with connect(backend) as c:
        for audio in (b"", wav(b""), wav(bytes(640))):
            result = post(c, data=audio).json()
            assert result["raw"] == result["text"] == ""
        assert not backend[1]  # silence never reaches the speech model
        assert c.post("/v1/dictate").json()["error"]["code"] == "bad_request"
        assert c.post("/v1/dictate", files={"audio": ("a", b"")}, data={"options": "{"}).status_code == 400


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
        assert c.get("/v1/capabilities", headers=evil).status_code == 403
        assert post(c).status_code == 200 and c.post("/v1/dictate", headers=evil).status_code == 403


def test_other_origins_work_with_the_token(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_TOKEN", "test")
    with connect(backend) as c:
        assert c.get("/v1/health", headers={"origin": "tauri://localhost", "Authorization": "Bearer test"}).status_code == 200
