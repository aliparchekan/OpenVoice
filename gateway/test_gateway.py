import json

import httpx
import pytest
from fastapi.testclient import TestClient

from .app import create_app, wav


@pytest.fixture
def backend(monkeypatch):
    for k in ("HOST", "TOKEN", "ASR_MODEL", "LLM_MODEL"):
        monkeypatch.delenv("OPENVOICE_" + k, raising=False)
    monkeypatch.setenv("OPENVOICE_MAX_AUDIO_SECONDS", "1")
    calls = []
    def serve(req):
        calls.append(req)
        body = req.read()
        if req.url.path == "/v1/models":
            return httpx.Response(200, json={"data": [{"id": "Qwen/Qwen3-ASR-1.7B"}]})
        if req.url.path == "/v1/audio/transcriptions":
            if b"offline" in body:
                raise httpx.ConnectError("offline")
            if b"broken" in body:
                return httpx.Response(500)
            return httpx.Response(200, json={"text": "language English<asr_text>hi there"})
        assert req.url.path == "/v1/chat/completions"
        if b"fail-polish" in body:
            return httpx.Response(200, json={"choices": []})
        return httpx.Response(200, json={"choices": [{"message": {"content": "Hi there."}}]})
    return httpx.MockTransport(serve), calls


def connect(backend):
    return TestClient(create_app(backend[0]), base_url="http://127.0.0.1")


def post(client, opts=None, data=None):
    return client.post("/v1/dictate", files={"audio": ("clip.wav", wav(b"\1\0"*1600) if data is None else data)},
                       data={"options": json.dumps(opts or {})})


def test_http_and_retry(backend):
    with connect(backend) as c:
        assert c.get("/v1/health").json()["status"] == "degraded"
        assert not c.get("/v1/capabilities").json()["streaming"]["partials"]
        opts = {"request_id": "abc", "dictionary": [{"term": "OpenVoice", "aliases": ["open voice"]}],
                "context": {"app_name": "Notes"}, "language": "en"}
        result = post(c, opts).json()
        assert (result["text"], result["raw"], result["language"]) == ("Hi there.", "hi there", "en")
        assert result["warnings"] == []
        asr, llm = backend[1][-2:]
        assert b"OpenVoice" in asr.content and b"Notes" in llm.content and b"open voice" in llm.content
        assert post(c, opts, b"").json() == result
        assert len(backend[1]) == 4
        assert post(c, {"mode": "transcribe"}).json()["text"] == "hi there"
        result = post(c, {"instructions": "fail-polish"}).json()
        assert result["text"] == result["raw"] and result["warnings"] == ["polish_failed"]


@pytest.mark.parametrize("opts,audio,status,code", [
    ({"mode":"command"}, b"", 400, "unsupported_option"), ({"output_language":"en"}, b"", 400, "unsupported_option"),
    ({"dictionary":[{}]}, b"", 400, "bad_request"), ({}, b"invalid", 415, "bad_audio"),
    ({}, wav(b"\1\0"*16001), 413, "audio_too_long"),
    ({"dictionary":[{"term":"offline"}]}, None, 503, "backend_unavailable"),
    ({"dictionary":[{"term":"broken"}]}, None, 502, "asr_failed")])
def test_errors(backend, opts, audio, status, code):
    with connect(backend) as c:
        r = post(c, opts, audio)
        assert r.status_code == status and r.json()["error"]["code"] == code


def test_empty_and_bad_form(backend):
    with connect(backend) as c:
        for audio in (b"", wav(b""), wav(bytes(640))):
            result = post(c, data=audio).json()
            assert result["raw"] == result["text"] == ""
        assert not backend[1]
        assert c.post("/v1/dictate").json()["error"]["code"] == "bad_request"
        assert c.post("/v1/dictate", files={"audio": ("a", b"")}, data={"options":"{"}).status_code == 400


START = {"type": "start", "audio": {"encoding": "pcm_s16le", "sample_rate": 16000, "channels": 1}}


def test_stream_and_http_retry(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_MAX_SESSIONS", "1")
    with connect(backend) as c:
        with c.websocket_connect("ws://127.0.0.1/v1/dictate/stream") as ws:
            ws.send_json(START)
            ready = ws.receive_json()
            assert ready["type"] == "ready"
            busy = post(c)
            assert busy.status_code == 429 and busy.headers["retry-after"]
            ws.send_bytes(b"\1\0"*320)
            ws.send_json({"type":"stop"})
            final = ws.receive_json()
            assert final["type"] == "final"
        assert post(c, {"request_id": ready["request_id"]}).json() == final["result"]
        assert len(backend[1]) == 2


@pytest.mark.parametrize("frame,kind", [(b"x", "error"), ({"type":"cancel"}, "cancelled")])
def test_stream_termination(backend, frame, kind):
    with connect(backend) as c, c.websocket_connect("ws://127.0.0.1/v1/dictate/stream") as ws:
        ws.send_json(START)
        assert ws.receive_json()["type"] == "ready"
        (ws.send_bytes if isinstance(frame, bytes) else ws.send_json)(frame)
        assert ws.receive_json()["type"] == kind
        assert not backend[1]


def test_auth(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_HOST", "0.0.0.0")
    with pytest.raises(ValueError):
        create_app()
    monkeypatch.setenv("OPENVOICE_TOKEN", "test")
    with connect(backend) as c:
        assert c.get("/v1/health").status_code == 401
        assert c.get("/v1/health", headers={"Authorization":"Bearer test"}).status_code == 200
        with c.websocket_connect("/v1/dictate/stream") as ws:
            assert ws.receive_json()["error"]["code"] == "unauthorized"
        with c.websocket_connect("/v1/dictate/stream?token=test") as ws:
            ws.send_json(START)
            assert ws.receive_json()["type"] == "ready"


def test_recorded_answer_falls_back(backend):
    raw = "What's your major and your hobbies?"
    def reply(req):
        if req.url.path.endswith("transcriptions"):
            return httpx.Response(200, json={"text": raw, "language": "en"})
        return httpx.Response(200, json={"choices":[{"message":{"content":
            "My major is artificial intelligence. My hobbies include playing chess, reading, and coding."}}]})
    with connect((httpx.MockTransport(reply), [])) as c:
        result = post(c).json()
        assert result["raw"] == result["text"] == raw
        assert result["warnings"] == ["polish_failed"]


def test_compressed_upload(backend):
    import subprocess
    encoded = subprocess.run(
        ["ffmpeg", "-loglevel", "error", "-i", "pipe:0", "-f", "mp3", "pipe:1"],
        input=wav(b"\0\x40" * 8000), capture_output=True, check=True).stdout
    with connect(backend) as c:
        result = post(c, data=encoded).json()
        assert result["text"] == "Hi there."
        assert b"RIFF" in backend[1][0].content


def test_dictionary_in_question():
    from .options import Term
    from .prompts import accepted
    terms = [Term(term="WorkSwarm", aliases=["work swarm"])]
    assert accepted("Can work swarm do this?", "Can WorkSwarm do this?", terms)
    assert not accepted("Um, can work swarm do this", "Can WorkSwarm do this? Yes.", terms)


# --- /v1/converse: full-duplex relay to a vLLM-Omni realtime server (faked here) ---

import threading

from websockets.sync.server import serve


@pytest.fixture
def duplex(monkeypatch):
    """A fake realtime server that answers each text frame with an echo event, and closes on {"type":"bye"}."""
    def handler(conn):
        for message in conn:
            event = json.loads(message)
            if event["type"] == "bye":
                conn.close()
                return
            conn.send(json.dumps({"type": "echo", "of": event}))
    server = serve(handler, "127.0.0.1", 0)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    monkeypatch.setenv("OPENVOICE_DUPLEX_URL", f"ws://127.0.0.1:{server.socket.getsockname()[1]}/v1/realtime?duplex=1")
    yield
    server.shutdown()


def test_converse_relays_both_ways_and_ends_with_the_model(backend, duplex):
    with connect(backend).websocket_connect("ws://127.0.0.1/v1/converse") as ws:
        ws.send_text(json.dumps({"type": "session.update", "session": {"instructions": "hi"}}))
        assert ws.receive_json() == {"type": "echo", "of": {"type": "session.update", "session": {"instructions": "hi"}}}
        ws.send_text(json.dumps({"type": "bye"}))
        assert ws.receive()["type"] == "websocket.close"


def test_converse_capability_follows_config(backend, duplex, monkeypatch):
    assert connect(backend).get("/v1/capabilities").json()["converse"]["available"] is True
    monkeypatch.delenv("OPENVOICE_DUPLEX_URL")
    with connect(backend).websocket_connect("ws://127.0.0.1/v1/converse") as ws:
        assert ws.receive_json()["error"]["code"] == "backend_unavailable"


def test_converse_rejects_binary_frames(backend, duplex):
    with connect(backend).websocket_connect("ws://127.0.0.1/v1/converse") as ws:
        ws.send_bytes(b"\0\0")
        assert ws.receive_json()["error"]["code"] == "bad_request"


def test_converse_needs_token(backend, duplex, monkeypatch):
    monkeypatch.setenv("OPENVOICE_TOKEN", "secret")
    with connect(backend).websocket_connect("ws://127.0.0.1/v1/converse") as ws:
        assert ws.receive_json()["error"]["code"] == "unauthorized"
    with connect(backend).websocket_connect("ws://127.0.0.1/v1/converse?token=secret") as ws:
        ws.send_text(json.dumps({"type": "ping"}))
        assert ws.receive_json()["type"] == "echo"


def test_converse_reports_unreachable_model(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_DUPLEX_URL", "ws://127.0.0.1:9/v1/realtime")
    with connect(backend).websocket_connect("ws://127.0.0.1/v1/converse") as ws:
        assert ws.receive_json()["error"]["code"] == "backend_unavailable"
