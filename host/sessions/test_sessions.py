import asyncio
import json
import re
import threading
import time

import httpx
import pytest
from fastapi.testclient import TestClient

from . import app as app_module
from .app import PARALLEL, create_app, wav
from .noise import without_noise

START = {"type": "start", "audio": {"encoding": "pcm_s16le", "sample_rate": 16000, "channels": 1}}


@pytest.fixture
def backend(monkeypatch):
    for k in ("HOST", "TOKEN", "APP_VERSION", "ASR_URL", "ASR_MODEL", "ASR_KEY", "ASR_FAST_URL", "ASR_FAST_MODEL", "ASR_FAST_KEY",
              "LLM_URL", "LLM_MODEL", "LLM_KEY", "MT_URL", "MT_MODEL", "MT_KEY", "TOOLS", "MCP", "LABS", "DIAR_LIB", "DIAR_MODEL"):
        monkeypatch.delenv("OPENVOICE_" + k, raising=False)
    monkeypatch.setenv("OPENVOICE_MAX_AUDIO_SECONDS", "5")
    monkeypatch.setenv("OPENVOICE_ASR_FAST_URL", "none")
    calls = []
    def serve(req):
        calls.append(req)
        body = req.read()
        if req.url.path == "/v1/models":
            return httpx.Response(200, json={"data": [{"id": "Qwen/Qwen3-ASR-1.7B"}, {"id": "mlx-community/Qwen3-4B-Instruct-2507-4bit"}]})
        if req.url.path == "/v1/audio/transcriptions/models":  # vLLM has no separate speech-model list
            return httpx.Response(404)
        if req.url.path == "/v1/chat/completions":
            if b"fail-llm" in body:
                return httpx.Response(200, json={"choices": []})
            if json.loads(body).get("stream"):
                return sse_chat("Hi there.")
            return httpx.Response(200, json={"choices": [{"message": {"content": "Hi there."}}]})
        assert req.url.path == "/v1/audio/transcriptions"
        if b"offline" in body:
            raise httpx.ConnectError("offline")
        if b"broken" in body:
            return httpx.Response(500)
        return httpx.Response(200, json={"text": "language English<asr_text>um hi there"})
    return httpx.MockTransport(serve), calls


def sse_chat(content="", tool_calls=None, finish=None):
    """A streamed chat completion as vLLM sends it: the content in pieces, then any tool calls, the finish reason, then [DONE]."""
    pieces = [w + " " for w in content.split(" ")[:-1]] + content.split(" ")[-1:] if content else []
    chunks = [{"delta": {"content": p}} for p in pieces]
    chunks += [{"delta": {"tool_calls": [dict(index=i, id=t["id"], function=t["function"])]}} for i, t in enumerate(tool_calls or [])]
    chunks += [{"delta": {}, "finish_reason": finish or ("tool_calls" if tool_calls else "stop")}]
    body = "".join(f"data: {json.dumps({'choices': [c]})}\n\n" for c in chunks) + "data: [DONE]\n\n"
    return httpx.Response(200, text=body, headers={"content-type": "text/event-stream"})


def heard(text):
    """A speech model that hears `text`."""
    return httpx.MockTransport(lambda req: httpx.Response(200, json={"text": "language English<asr_text>" + text}))


def connect(backend):
    return TestClient(create_app(backend[0]), base_url="http://127.0.0.1")


def post(client, opts=None, data=None):
    return client.post("/v1/dictate", files={"audio": ("clip.wav", wav(b"\1\0"*1600) if data is None else data)},
                       data={"options": json.dumps(opts or {})})


def test_health(backend):
    with connect(backend) as c:
        assert c.get("/v1/health").json() == dict(status="ok", version="0.1.0", backends=dict(
            asr=dict(ok=True, model="Qwen/Qwen3-ASR-1.7B", local=True, host="127.0.0.1"),
            llm=dict(ok=True, model="mlx-community/Qwen3-4B-Instruct-2507-4bit", local=True, host="127.0.0.1")))


def test_health_reports_the_app_s_version(backend, monkeypatch):
    """Set by the macOS app when it starts the host (issue #218); "0.1.0" when the host runs on its own."""
    monkeypatch.setenv("OPENVOICE_APP_VERSION", "0.1.183")
    with connect(backend) as c:
        assert c.get("/v1/health").json()["version"] == "0.1.183"


def test_a_stage_on_a_cloud_model_gets_its_key_and_no_other_stage_does(backend, monkeypatch):
    """The user points the text model at a paid service: its API key goes there, never to the speech server."""
    monkeypatch.setenv("OPENVOICE_LLM_URL", "https://api.example.com/")
    monkeypatch.setenv("OPENVOICE_LLM_KEY", "sk-test-123")
    with connect(backend) as c:
        backends = c.get("/v1/health").json()["backends"]
        post(c, {"mode": "polish"})
    assert backends["llm"]["local"] is False and backends["llm"]["host"] == "api.example.com" and backends["asr"]["local"]
    sent = {(r.url.host, r.url.path): r.headers.get("authorization") for r in backend[1]}
    assert sent[("api.example.com", "/v1/chat/completions")] == "Bearer sk-test-123"
    assert sent[("127.0.0.1", "/v1/audio/transcriptions")] is None
    assert "sk-test" not in repr(app_module.router.load()["llm"])


def test_translation_uses_the_text_models_key_only_on_the_same_server(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_LLM_URL", "https://api.example.com")
    monkeypatch.setenv("OPENVOICE_LLM_KEY", "sk-llm")
    assert app_module.router.load()["mt"].key == "sk-llm"
    monkeypatch.setenv("OPENVOICE_MT_URL", "https://mt.example.org")
    assert app_module.router.load()["mt"].key == ""
    monkeypatch.setenv("OPENVOICE_MT_KEY", "sk-mt")
    assert app_module.router.load()["mt"].key == "sk-mt"


@pytest.mark.parametrize("llm_key, mt, mt_key", [
    pytest.param("text-key", {"URL": "https://text.example.com/api", "KEY": "mt-key"}, "mt-key", id="same-base-distinct-keys"),
    pytest.param("text-key", {"URL": "https://text.example.com/api"}, "", id="same-base-keyless-mt"),
    pytest.param("", {"URL": "https://text.example.com/api", "KEY": "mt-key"}, "mt-key", id="same-base-keyless-llm"),
    pytest.param("text-key", {"URL": "https://mt.example.org/api", "KEY": "mt-key"}, "mt-key", id="different-hosts"),
    pytest.param("text-key", {"URL": "https://text.example.com/api/mt"}, "", id="nested-keyless-mt"),
    pytest.param("text-key", {}, "text-key", id="default-mt"),
    pytest.param("text-key", {"MODEL": "other-model"}, "text-key", id="mt-model-only"),
    pytest.param("text-key", {"KEY": "mt-key"}, "mt-key", id="mt-key-only"),
    pytest.param("text-key", {"KEY": ""}, "", id="explicit-empty-mt-key"),
])
def test_model_requests_use_each_stages_key(monkeypatch, backend, llm_key, mt, mt_key):
    llm_url = "https://text.example.com/api"
    mt_url = mt.get("URL", llm_url)
    monkeypatch.setenv("OPENVOICE_LLM_URL", llm_url)
    monkeypatch.setenv("OPENVOICE_LLM_MODEL", "shared-model")
    monkeypatch.setenv("OPENVOICE_LLM_KEY", llm_key)
    for setting, value in mt.items():
        monkeypatch.setenv("OPENVOICE_MT_" + setting, value)
    calls = []

    def serve(req):
        calls.append((req.method, str(req.url), req.headers.get("Authorization")))
        if req.method == "GET":
            assert req.url.path.endswith("/v1/models")
            return httpx.Response(200, json={"data": [{"id": "shared-model"}, {"id": "other-model"}]})
        assert req.url.path.endswith("/v1/chat/completions")
        if json.loads(req.read()).get("stream"):
            return sse_chat("Hi there.")
        return httpx.Response(200, json={"choices": [{"message": {"content": "Hi there."}, "finish_reason": "stop"}]})

    with connect((httpx.MockTransport(serve), calls)) as c:
        assert c.post("/v1/translate", json={"text": "Bonjour", "output_language": "en"}).json()["text"] == "Hi there."
        assert c.post("/v1/respond", json={"text": "Say hi."}).json()["text"] == "Hi there."
    mt_auth = f"Bearer {mt_key}" if mt_key else None
    llm_auth = f"Bearer {llm_key}" if llm_key else None
    assert calls == [
        ("GET", mt_url + "/v1/models", mt_auth),
        ("POST", mt_url + "/v1/chat/completions", mt_auth),
        ("GET", llm_url + "/v1/models", llm_auth),
        ("POST", llm_url + "/v1/chat/completions", llm_auth),
    ]


def test_health_probes_same_model_with_each_stages_key(monkeypatch, backend):
    monkeypatch.setenv("OPENVOICE_LLM_URL", "https://api.example.com")
    monkeypatch.setenv("OPENVOICE_MT_URL", "https://api.example.com")
    monkeypatch.setenv("OPENVOICE_LLM_MODEL", "shared-model")
    monkeypatch.setenv("OPENVOICE_LLM_KEY", "text-key")
    monkeypatch.setenv("OPENVOICE_MT_KEY", "mt-key")
    keys = []

    def serve(req):
        assert req.url.path == "/v1/models"
        if req.url.host == "127.0.0.1":
            return httpx.Response(200, json={"data": [{"id": "Qwen/Qwen3-ASR-1.7B"}]})
        keys.append(req.headers.get("Authorization"))
        if keys[-1] == "Bearer text-key":
            return httpx.Response(200, json={"data": [{"id": "shared-model"}]})
        return httpx.Response(403)

    with TestClient(create_app(httpx.MockTransport(serve)), base_url="http://127.0.0.1") as c:
        health = c.get("/v1/health").json()
    assert health["status"] == "ok"
    assert len(keys) == 2 and set(keys) == {"Bearer mt-key", "Bearer text-key"}
    assert health["backends"]["llm"]["ok"] is True
    assert health["backends"]["mt"]["ok"] is False


def test_a_key_is_never_sent_off_the_device_without_https(monkeypatch):
    monkeypatch.setenv("OPENVOICE_ASR_URL", "http://192.168.1.20:8000")
    monkeypatch.setenv("OPENVOICE_ASR_KEY", "sk-test")
    with pytest.raises(ValueError, match="https"):
        app_module.router.load()
    monkeypatch.setenv("OPENVOICE_ASR_URL", "http://127.0.0.1:9000")  # a local server with a key is fine
    assert app_module.router.load()["asr"].local


def test_health_finds_a_cloud_speech_model_in_its_server_s_speech_list(monkeypatch):
    """OpenRouter lists speech models at /v1/audio/transcriptions/models, not in /v1/models."""
    monkeypatch.delenv("OPENVOICE_TOKEN", raising=False)
    monkeypatch.setenv("OPENVOICE_ASR_URL", "https://openrouter.ai/api")
    monkeypatch.setenv("OPENVOICE_ASR_MODEL", "cohere/transcribe-2")
    monkeypatch.setenv("OPENVOICE_ASR_FAST_URL", "none")
    lists = {"/api/v1/models": ["qwen/qwen3-14b"], "/api/v1/audio/transcriptions/models": ["cohere/transcribe-2"],
             "/v1/models": ["mlx-community/Qwen3-4B-Instruct-2507-4bit"]}
    def serve(req):
        return httpx.Response(200, json={"data": [{"id": i} for i in lists[req.url.path]]})
    with TestClient(create_app(httpx.MockTransport(serve)), base_url="http://127.0.0.1") as c:
        health = c.get("/v1/health").json()
    assert health["status"] == "ok" and health["backends"]["asr"] == dict(
        ok=True, model="cohere/transcribe-2", local=False, host="openrouter.ai")
    lists["/api/v1/audio/transcriptions/models"] = ["another/model"]  # a model the server doesn't have is still down
    with TestClient(create_app(httpx.MockTransport(serve)), base_url="http://127.0.0.1") as c:
        assert c.get("/v1/health").json()["status"] == "down"


def test_health_finds_cloud_embed_and_tts_models_in_their_stage_lists(tmp_path, monkeypatch):
    """OpenRouter keeps embedding models at /v1/embeddings/models and speech-output models at
    /v1/audio/speech/models, apart from /v1/models (issue #281)."""
    monkeypatch.delenv("OPENVOICE_TOKEN", raising=False)
    monkeypatch.setenv("OPENVOICE_DATA_DIR", str(tmp_path / "data"))
    monkeypatch.setenv("OPENVOICE_WARM_UP", "0")
    notes_setup(tmp_path, monkeypatch)  # notes on: the embed stage appears in health
    monkeypatch.setenv("OPENVOICE_LABS", "1")  # speech output on (Labs)
    monkeypatch.setenv("OPENVOICE_EMBED_URL", "https://openrouter.ai/api")
    monkeypatch.setenv("OPENVOICE_EMBED_MODEL", "baai/bge-base-en-v1.5")
    monkeypatch.setenv("OPENVOICE_EMBED_KEY", "embed-key")
    monkeypatch.setenv("OPENVOICE_TTS_URL", "https://openrouter.ai/api")
    monkeypatch.setenv("OPENVOICE_TTS_MODEL", "assemblyai/assemblyai-tts-1")
    monkeypatch.setenv("OPENVOICE_TTS_KEY", "tts-key")
    lists = {"/v1/models": ["Qwen/Qwen3-ASR-1.7B", "mlx-community/Qwen3-4B-Instruct-2507-4bit"],
             "/api/v1/models": ["qwen/qwen3-14b"],  # the embed and tts models are not in the main list
             "/api/v1/embeddings/models": ["baai/bge-base-en-v1.5"],
             "/api/v1/audio/speech/models": ["assemblyai/assemblyai-tts-1"]}
    calls = []
    clip = wav(b"\1\0" * 2400)
    def serve(req):
        calls.append((req.url.path, req.headers.get("Authorization")))
        if req.url.path == "/api/v1/embeddings":
            texts = json.loads(req.read())["input"]
            return httpx.Response(200, json={"data": [{"index": i, "embedding": [1.0, 0.0]} for i in range(len(texts))]})
        if req.url.path == "/api/v1/audio/speech":
            return httpx.Response(200, content=clip)
        return httpx.Response(200, json={"data": [{"id": i} for i in lists.get(req.url.path, [])]})
    with TestClient(create_app(httpx.MockTransport(serve)), base_url="http://127.0.0.1") as c:
        health = c.get("/v1/health").json()
        assert indexed(c)["passages"] == 2
        assert c.post("/v1/speak", json={"text": "Hello"}).content == clip
    assert health["status"] == "ok" and health["backends"]["embed"] == dict(
        ok=True, model="baai/bge-base-en-v1.5", local=False, host="openrouter.ai")
    assert health["backends"]["tts"] == dict(ok=True, model="assemblyai/assemblyai-tts-1", local=False, host="openrouter.ai")
    # Each cloud stage is looked up in its own list exactly once; a stage whose model the main list already
    # has is never tried against a separate list.
    assert calls.count(("/api/v1/embeddings/models", "Bearer embed-key")) == 1
    assert calls.count(("/api/v1/audio/speech/models", "Bearer tts-key")) == 1
    assert ("/api/v1/models", "Bearer embed-key") in calls and ("/api/v1/models", "Bearer tts-key") in calls
    assert ("/api/v1/embeddings", "Bearer embed-key") in calls and ("/api/v1/audio/speech", "Bearer tts-key") in calls
    assert all(path != "/v1/audio/transcriptions/models" for path, _ in calls)
    lists["/api/v1/embeddings/models"] = ["another/model"]  # a model the server doesn't have is still down
    calls.clear()
    with TestClient(create_app(httpx.MockTransport(serve)), base_url="http://127.0.0.1") as c:
        health = c.get("/v1/health").json()
    assert health["backends"]["embed"]["ok"] is False


def test_health_degraded_without_the_text_model(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_LLM_MODEL", "not-loaded")
    with connect(backend) as c:
        health = c.get("/v1/health").json()
    assert health["status"] == "degraded" and health["backends"]["llm"] == dict(ok=False, model="not-loaded", local=True,
                                                                                  host="127.0.0.1")


def test_health_down(monkeypatch):
    monkeypatch.delenv("OPENVOICE_TOKEN", raising=False)
    def offline(req):
        raise httpx.ConnectError("offline")
    with TestClient(create_app(httpx.MockTransport(offline)), base_url="http://127.0.0.1") as c:
        assert c.get("/v1/health").json()["status"] == "down"


def test_dictate(backend):
    with connect(backend) as c:
        caps = c.get("/v1/capabilities").json()
        assert caps["contract"] == "0.9" and caps["modes"] == ["transcribe", "polish", "translate", "respond", "summarize"] and caps["audio_formats"] == ["wav", "pcm_s16le", "m4a", "webm", "mp3"]
        assert caps["listen"]["available"] and not caps["listen"]["speakers"] and caps["speeds"] == ["accurate"]
        opts = {"dictionary": [{"term": "OpenVoice", "aliases": ["open voice"]}], "language": "en", "mode": "transcribe"}
        result = post(c, opts).json()
        assert (result["text"], result["raw"], result["language"], result["mode"]) == ("um hi there", "um hi there", "en", "transcribe")
        assert result["warnings"] == [] and result["models"] == {"asr": "Qwen/Qwen3-ASR-1.7B"}
        assert b"OpenVoice" in backend[1][-1].content  # dictionary terms go to the speech model as hints
        assert post(c).json()["request_id"] != post(c).json()["request_id"]


def test_asr_and_fast_asr_use_their_own_keys_on_loopback(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_ASR_KEY", "speech-key")
    monkeypatch.setenv("OPENVOICE_ASR_FAST_URL", "http://127.0.0.1:8100")
    with connect(backend) as c:
        for speed in ("accurate", "fast"):
            assert post(c, {"mode": "transcribe", "speed": speed}).status_code == 200
    assert [r.headers.get("Authorization") for r in backend[1]] == ["Bearer speech-key", None]


def test_openai_style_transcription_gives_the_clean_text(backend):
    """Apps that only speak the OpenAI speech-to-text shape (a chat app's mic button) get dictation's clean-up."""
    with connect(backend) as c:
        clip = {"file": ("task-recording.wav", wav(b"\1\0"*1600))}
        assert c.post("/v1/audio/transcriptions", files=clip, data={"model": "any"}).json() == {"text": "Hi there."}
        assert c.post("/v1/audio/transcriptions", files=clip, data={"model": "transcribe"}).json() == {"text": "um hi there"}
        plain = c.post("/v1/audio/transcriptions", files=clip, data={"model": "any", "response_format": "text"})
        assert plain.text == "Hi there." and plain.headers["content-type"].startswith("text/plain")
        missing = c.post("/v1/audio/transcriptions", data={"model": "any"})
        assert missing.status_code == 400 and missing.json()["error"]["message"]


def test_openai_style_long_recording_is_cut_at_pauses_and_cleaned_without_the_model(backend, monkeypatch):
    """Over 20 s: the VAD's pauses cut it, the pieces are recognized at once, and fillers go by rule. The clean-up
    model was slow on these, and its guard then threw its answer away."""
    monkeypatch.setenv("OPENVOICE_MAX_AUDIO_SECONDS", "60")
    talk = (b"\1\0" * 16000 * 8 + b"\0\0" * 16000) * 3  # three 8 s stretches of speech, a second of quiet after each
    with TestClient(create_app(backend[0], vad_factory=FakeVAD), base_url="http://127.0.0.1") as c:
        r = c.post("/v1/audio/transcriptions", files={"file": ("long.wav", wav(talk))}, data={"model": "any"})
    paths = [q.url.path for q in backend[1]]
    assert r.json() == {"text": "hi there hi there hi there"}
    assert paths.count("/v1/audio/transcriptions") == 3 and "/v1/chat/completions" not in paths


def test_openai_style_long_recording_still_resolves_spoken_corrections(monkeypatch):
    """A piece with a self-correction ("3 pm, no, 4 pm") goes to the clean-up model, as in dictation."""
    monkeypatch.setenv("OPENVOICE_MAX_AUDIO_SECONDS", "60")
    sent = []
    def serve(req):
        sent.append(req.url.path)
        if req.url.path == "/v1/chat/completions":
            return httpx.Response(200, json={"choices": [{"message": {"content": "Meet at 4 pm."}}]})
        return httpx.Response(200, json={"text": "language English<asr_text>um meet at 3 pm, no, 4 pm"})
    talk = (b"\1\0" * 16000 * 8 + b"\0\0" * 16000) * 3
    with TestClient(create_app(httpx.MockTransport(serve), vad_factory=FakeVAD), base_url="http://127.0.0.1") as c:
        r = c.post("/v1/audio/transcriptions", files={"file": ("long.wav", wav(talk))}, data={"model": "any"})
    assert r.json() == {"text": "Meet at 4 pm. Meet at 4 pm. Meet at 4 pm."}
    assert sent.count("/v1/chat/completions") == 3


def test_openai_style_long_recording_cleans_a_repeat_as_dictation_does(monkeypatch):
    """A repeated word ("I I think") sends a piece to the clean-up model, as polish mode does for dictation."""
    monkeypatch.setenv("OPENVOICE_MAX_AUDIO_SECONDS", "60")
    sent = []
    def serve(req):
        sent.append(req.url.path)
        if req.url.path == "/v1/chat/completions":
            return httpx.Response(200, json={"choices": [{"message": {"content": "I think so."}}]})
        return httpx.Response(200, json={"text": "language English<asr_text>I I think so"})
    talk = (b"\1\0" * 16000 * 8 + b"\0\0" * 16000) * 3
    with TestClient(create_app(httpx.MockTransport(serve), vad_factory=FakeVAD), base_url="http://127.0.0.1") as c:
        r = c.post("/v1/audio/transcriptions", files={"file": ("long.wav", wav(talk))}, data={"model": "any"})
    assert r.json() == {"text": "I think so. I think so. I think so."}
    assert sent.count("/v1/chat/completions") == 3


def test_openai_style_long_recording_failure_cancels_the_other_pieces(monkeypatch):
    """At most PARALLEL pieces run at once, and when one fails the rest are cancelled before the response."""
    monkeypatch.setenv("OPENVOICE_MAX_AUDIO_SECONDS", "120")
    started, running, most, finished = [], [], [], []
    async def serve(req):
        started.append(req.url.path)
        if len(started) == 1:
            return httpx.Response(500, json={})
        running.append(1)
        most.append(len(running))
        try:
            await asyncio.sleep(1)
        finally:
            running.pop()
        finished.append(req.url.path)
        return httpx.Response(200, json={"text": "language English<asr_text>hi there"})
    talk = (b"\1\0" * 16000 * 8 + b"\0\0" * 16000) * 8  # eight pieces
    with TestClient(create_app(httpx.MockTransport(serve), vad_factory=FakeVAD), base_url="http://127.0.0.1") as c:
        r = c.post("/v1/audio/transcriptions", files={"file": ("long.wav", wav(talk))}, data={"model": "any"})
        time.sleep(1.2)
    assert r.status_code >= 500
    assert max(most) <= PARALLEL and len(started) < 8 and not finished


# --- clean-up (polish, the default mode) ---


def test_polish_is_the_default_and_sends_the_users_settings(backend):
    with connect(backend) as c:
        opts = {"dictionary": [{"term": "OpenVoice", "aliases": ["open voice"]}], "style": "formal",
                "instructions": "Use British spelling.", "context": {"app_name": "Notes"}}
        result = post(c, opts).json()
        assert (result["mode"], result["raw"], result["text"], result["warnings"]) == ("polish", "um hi there", "Hi there.", [])
        assert result["models"]["llm"] and "polish" in result["timings_ms"]
        sent = json.loads(backend[1][-1].read())["messages"]
        assert "verbatim dictation editor" in sent[0]["content"] and sent[0]["content"].endswith("Return it in English.")
        envelope = json.loads(sent[1]["content"])
        assert envelope["transcript"] == "um hi there" and envelope["settings"]["style"] == "formal"
        assert envelope["settings"]["instructions"] == "Use British spelling."
        assert envelope["settings"]["dictionary"][0]["aliases"] == ["open voice"] and envelope["settings"]["context"]["app_name"] == "Notes"
        result = post(c, {"instructions": "fail-llm"}).json()
        assert result["text"] == result["raw"] == "um hi there" and result["warnings"] == ["polish_failed"]


def test_an_answer_from_the_clean_up_model_falls_back_to_the_transcript():
    raw = "Um, what's your major and your hobbies?"
    def reply(req):
        if req.url.path.endswith("transcriptions"):
            return httpx.Response(200, json={"text": raw, "language": "en"})
        return httpx.Response(200, json={"choices": [{"message": {"content":
            "My major is artificial intelligence. My hobbies include playing chess, reading, and coding."}}]})
    with TestClient(create_app(httpx.MockTransport(reply)), base_url="http://127.0.0.1") as c:
        result = post(c).json()
    assert result["raw"] == result["text"] == raw and result["warnings"] == ["polish_failed"]


def test_a_clean_transcript_skips_the_model():
    def serve(req):
        if req.url.path == "/v1/audio/transcriptions":
            return httpx.Response(200, json={"text": "language English<asr_text>See you at three."})
        raise AssertionError("the clean-up model must not be called")
    with TestClient(create_app(httpx.MockTransport(serve)), base_url="http://127.0.0.1") as c:
        body = post(c).json()
    assert body["text"] == body["raw"] == "See you at three." and body["warnings"] == ["polish_not_needed"]


def correction_backend(heard, sent):
    """The speech model hears `heard`; the clean-up model keeps the correction; translation answers in French."""
    def serve(req):
        body = req.read()
        if req.url.path == "/v1/audio/transcriptions":
            return httpx.Response(200, json={"text": "language English<asr_text>" + heard})
        msgs = json.loads(body)["messages"]
        sent.append(msgs[-1]["content"])
        if msgs[0]["role"] == "system":  # clean-up
            return httpx.Response(200, json={"choices": [{"message": {"content": "Book me a meeting at 3 p.m."}}]})
        return httpx.Response(200, json={"choices": [{"message": {"content": "Réservez-moi une réunion à 15 h."}}]})
    return httpx.MockTransport(serve)


def test_polish_keeps_only_the_correction():
    sent = []
    with TestClient(create_app(correction_backend("Book me a meeting at 2 p.m. No, 3 p.m.", sent)), base_url="http://127.0.0.1") as c:
        r = post(c).json()
    assert r["text"] == "Book me a meeting at 3 p.m." and r["raw"] == "Book me a meeting at 2 p.m. No, 3 p.m." and len(sent) == 1


def test_translate_applies_a_correction_before_translating():
    sent = []
    with TestClient(create_app(correction_backend("Book me a meeting at 2 p.m. No, 3 p.m.", sent)), base_url="http://127.0.0.1") as c:
        r = post(c, {"mode": "translate", "output_language": "fr"}).json()
        assert r["text"] == "Réservez-moi une réunion à 15 h." and sent[-1].endswith("\n\nBook me a meeting at 3 p.m.")
        assert r["raw"] == "Book me a meeting at 2 p.m. No, 3 p.m." and set(r["models"]) == {"asr", "llm", "mt"}
        sent.clear()
        post(c, {"mode": "translate", "output_language": "fr", "clean_up": False})
    assert len(sent) == 1 and "2 p.m. No, 3 p.m." in sent[0]  # clean_up off: translated as spoken, no extra call


# --- summarize mode ---

LONG = ("Um, so the plan for next week is that we move the delivery to Friday, because the supplier needs two more "
        "days, and the budget stays at 1,500 dollars. Sam will call the client on Monday and tell them, and after that "
        "we meet again on Wednesday to check that everything is ready.")
SUMMARY = "Delivery moves to Friday and the budget stays at 1500 dollars; Sam calls the client Monday."


def summary_backend(heard, sent, reply=SUMMARY, finish="stop", status=200):
    """The speech model hears `heard`; the text model answers `reply` (or fails with `status`)."""
    def serve(req):
        body = req.read()
        if req.url.path == "/v1/models":
            return httpx.Response(200, json={"data": []})
        if req.url.path == "/v1/audio/transcriptions":
            return httpx.Response(200, json={"text": "language English<asr_text>" + heard})
        sent.append(json.loads(body)["messages"])
        if status != 200:
            return httpx.Response(status, json={"error": "too long"})
        choices = [{"message": {"content": reply}, "finish_reason": finish}] if reply is not None else []
        return httpx.Response(200, json={"choices": choices})
    return httpx.MockTransport(serve)


def summarizing(heard, sent, **kw):
    return TestClient(create_app(summary_backend(heard, sent, **kw)), base_url="http://127.0.0.1")


def test_dictate_summarize_returns_the_summary_and_keeps_raw():
    sent = []
    with summarizing(LONG, sent) as c:
        r = post(c, {"mode": "summarize"}).json()
        assert r["text"] == SUMMARY and r["raw"] == LONG and r["mode"] == "summarize" and r["warnings"] == []
        assert set(r["models"]) == {"asr", "llm"} and "summarize" in r["timings_ms"]
        assert sent[-1][-1]["content"].startswith("so the plan")  # fillers dropped before the model sees it
        assert "bullet" not in sent[-1][0]["content"].lower()
        post(c, {"mode": "summarize", "form": "bullets"})
        assert "bullet" in sent[-1][0]["content"].lower()


def test_summarize_skips_short_dictations():
    sent = []
    with summarizing("um hi there", sent) as c:
        r = post(c, {"mode": "summarize"}).json()
    assert r["text"] == "hi there" and r["warnings"] == ["summary_not_needed"] and sent == []


@pytest.mark.parametrize("kw", [dict(finish="length"), dict(reply="Delivery moves to Friday; budget is 2000 dollars."),
                                dict(status=400), dict(reply=None)])
def test_summarize_fails_soft(kw):
    sent = []
    with summarizing(LONG, sent, **kw) as c:
        response = post(c, {"mode": "summarize"})
    assert response.status_code == 200 and len(sent) == 1
    assert response.json()["text"] == LONG[4:] and response.json()["warnings"] == ["summarize_failed"]


def test_summarize_applies_replacements_after():
    sent = []
    with summarizing(LONG, sent, reply="Sam calls the client Monday, btw.") as c:
        r = post(c, {"mode": "summarize", "replacements": [{"say": "btw", "write": "by the way"}]}).json()
    assert r["text"] == "Sam calls the client Monday, by the way." and "by the way" not in json.dumps(sent)


@pytest.mark.parametrize("opts", [{"mode": "polish", "form": "bullets"}, {"form": "paragraph"},
                                  {"mode": "summarize", "output_language": "en"}, {"mode": "summarize", "form": "list"}])
def test_form_and_output_language_only_where_they_belong(backend, opts):
    with connect(backend) as c:
        assert post(c, opts).json()["error"]["code"] in ("unsupported_option", "bad_request")


def test_summarize_empty_audio():
    sent = []
    with summarizing(LONG, sent) as c:
        r = post(c, {"mode": "summarize"}, data=wav(b"\0\0" * 1600)).json()
    assert r["text"] == "" and "summary_not_needed" not in r["warnings"] and sent == []



def test_summarize_text_endpoint():
    sent = []
    with summarizing("", sent) as c:
        r = c.post("/v1/summarize", json={"text": LONG, "form": "bullets", "dictionary": [{"term": "Sam"}]})
    body = r.json()
    assert r.status_code == 200 and (body["text"], body["source"], body["form"]) == (SUMMARY, LONG, "bullets")
    assert body["warnings"] == [] and set(body["models"]) == {"llm"} and body["request_id"]
    assert sent[-1][-1]["content"] == LONG and "Sam" in sent[-1][0]["content"]  # typed text is not unfilled


def test_summarize_text_fails_soft():
    sent = []
    with summarizing("", sent, finish="length") as c:
        r = c.post("/v1/summarize", json={"text": LONG})
    assert r.status_code == 200 and r.json()["text"] == LONG and r.json()["warnings"] == ["summarize_failed"]


def test_summarize_text_short():
    sent = []
    with summarizing("", sent) as c:
        r = c.post("/v1/summarize", json={"text": "Send it by five."}).json()
    assert r["text"] == "Send it by five." and r["warnings"] == ["summary_not_needed"] and sent == []


@pytest.mark.parametrize("body", [{"text": ""}, {"text": "x" * 8001}, {"text": "hi", "mode": "polish"},
                                  {"text": "hi", "form": "list"}, {"form": "bullets"}])
def test_summarize_text_validates(backend, body):
    with connect(backend) as c:
        assert c.post("/v1/summarize", json=body).json()["error"]["code"] == "bad_request"

# --- replacements: personal shortcuts ---

SHORTCUTS = [{"say": "btw", "write": "by the way"}, {"say": "my email", "write": "sam@example.com"}]


def test_replacements_apply_after_clean_up_but_raw_stays_as_heard():
    sent = []
    with TestClient(create_app(correction_backend("Cough. Btw, send it to my email.", sent)), base_url="http://127.0.0.1") as c:
        r = post(c, {"mode": "transcribe", "replacements": SHORTCUTS}).json()
        assert r["raw"] == "Cough. Btw, send it to my email." and r["text"] == "By the way, send it to sam@example.com."
        r = post(c, {"replacements": SHORTCUTS, "style": "formal"}).json()  # polish (this edit fails the guard)
        assert r["text"] == "By the way, send it to sam@example.com." and r["warnings"] == ["noise_removed", "polish_failed"]
        assert "Btw" in sent[-1] and "sam@example.com" not in sent[-1]  # the model never sees the expansion
        r = post(c, {"mode": "respond", "replacements": SHORTCUTS}).json()
        assert "sam@example.com" not in json.dumps(r)  # respond mode does not use them


def test_translate_gets_the_replacement_and_keeps_it_as_a_term():
    sent = []
    with TestClient(create_app(correction_backend("Send it to my email", sent)), base_url="http://127.0.0.1") as c:
        post(c, {"mode": "translate", "output_language": "fr", "replacements": SHORTCUTS})
    assert sent[-1].endswith("Send it to sam@example.com") and "sam@example.com translates to sam@example.com" in sent[-1]


def test_replacements_are_validated(backend):
    with connect(backend) as c:
        assert post(c, {"replacements": [{"say": "", "write": "x"}]}).status_code == 400
        assert post(c, {"replacements": [{"say": "btw"}]}).status_code == 400


def test_speed_switch_picks_the_fast_model(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_ASR_FAST_URL", "http://fast")
    with connect(backend) as c:
        assert c.get("/v1/capabilities").json()["speeds"] == ["accurate", "fast"]
        assert list(c.get("/v1/health").json()["backends"]) == ["asr", "llm", "asr_fast"]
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

# --- translation ---


def test_dictate_translate_returns_translation_and_keeps_source(backend):
    with connect(backend) as c:
        body = post(c, {"mode": "translate", "output_language": "zh", "dictionary": [{"term": "OpenVoice"}]}).json()
        assert "zh" in c.get("/v1/capabilities").json()["output_languages"]
    assert body["raw"] == "um hi there" and body["text"] == "Hi there." and body["warnings"] == []
    assert body["models"]["mt"] == "mlx-community/Qwen3-4B-Instruct-2507-4bit" and "translate" in body["timings_ms"]
    prompt = json.loads(backend[1][-1].read())["messages"][0]["content"]
    assert prompt == ("Reference the following translations:\nOpenVoice translates to OpenVoice\n\n"  # terms stay as they are
                      "Translate the following text into Simplified Chinese. Note that you must ONLY output the translated "
                      "result without any additional explanation:\n\nhi there")  # the "um" is not translated


def test_translate_clean_up_can_be_turned_off(backend):
    with connect(backend) as c:
        assert post(c, {"mode": "translate", "output_language": "zh", "clean_up": False}).status_code == 200
    assert json.loads(backend[1][-1].read())["messages"][0]["content"].endswith("\n\num hi there")


def test_translate_drops_fillers_only_in_english_and_chinese(backend):  # backend: for its clean environment
    sent = []
    def serve(req):
        if req.url.path == "/v1/audio/transcriptions":
            return httpx.Response(200, json={"text": "language German<asr_text>Er kommt, ah, morgen."})
        sent.append(json.loads(req.read()))
        return httpx.Response(200, json={"choices": [{"message": {"content": "He is coming tomorrow."}}]})
    with TestClient(create_app(httpx.MockTransport(serve)), base_url="http://127.0.0.1") as c:
        assert post(c, {"mode": "translate", "output_language": "en"}).json()["text"] == "He is coming tomorrow."
    assert sent[-1]["messages"][0]["content"].endswith("\n\nEr kommt, ah, morgen.")  # "er" is "he" in German


@pytest.mark.parametrize("opts", [{"mode": "translate"}, {"mode": "translate", "output_language": "xx"},
                                  {"output_language": "en"}])
def test_translate_needs_a_supported_language_and_only_in_translate_mode(backend, opts):
    with connect(backend) as c:
        assert post(c, opts).json()["error"]["code"] == "unsupported_option"


def plain_backend(heard, sent):
    """A recognizer that reports no language (vLLM drops Qwen3-ASR's "language X" prefix); translation echoes."""
    def serve(req):
        body = req.read()
        if req.url.path == "/v1/audio/transcriptions":
            return httpx.Response(200, json={"text": heard})
        sent.append(json.loads(body)["messages"][-1]["content"])
        return httpx.Response(200, json={"choices": [{"message": {"content": "Traduit."}, "finish_reason": "stop"}]})
    return httpx.MockTransport(serve)


@pytest.mark.parametrize("heard, language, source", [
    ("Um, so we meet on Friday and the budget is fine.", "en", "so we meet on Friday and the budget is fine."),
    ("嗯，我们周五见，预算不变。", "zh", "我们周五见，预算不变。"),
    ("Er kommt morgen und bringt das Buch mit.", "auto", "Er kommt morgen und bringt das Buch mit."),
])
def test_language_read_from_the_transcript_when_the_recognizer_gives_none(heard, language, source):
    sent = []
    with TestClient(create_app(plain_backend(heard, sent)), base_url="http://127.0.0.1") as c:
        r = post(c, {"mode": "translate", "output_language": "fr"}).json()
    assert r["language"] == language and sent[-1].endswith("\n\n" + source)
    assert ("language_uncertain" in r["warnings"]) == (language == "auto")

def test_translate_failure_keeps_the_transcript(backend):
    with connect(backend) as c:
        body = post(c, {"mode": "translate", "output_language": "en", "dictionary": [{"term": "fail-llm"}]}).json()
    assert body["text"] == "um hi there" and body["warnings"] == ["translate_failed"]


def test_translate_text_endpoint(backend):
    with connect(backend) as c:
        r = c.post("/v1/translate", json={"text": "你好", "output_language": "en"})
        assert r.status_code == 200 and (r.json()["text"], r.json()["source"]) == ("Hi there.", "你好")
        assert c.post("/v1/translate", json={"text": "x", "output_language": "xx"}).status_code == 400
        assert c.post("/v1/translate", json={"text": "", "output_language": "en"}).status_code == 400
        r = c.post("/v1/translate", json={"text": "fail-llm", "output_language": "en"})
        assert r.status_code == 502 and r.json()["error"]["code"] == "mt_failed"


def test_translation_prompts_follow_the_model_card():
    from . import prompts
    from .options import Term
    assert prompts.translation("hi", "en")[0]["content"] == ("Translate the following text into English. Note that you "
                                                             "should only output the translated result without any "
                                                             "additional explanation:\n\nhi")
    lines = prompts.translation("hi", "en", [Term(term="WorkSwarm"), Term(term="OpenVoice")])[0]["content"].split("\n")
    assert lines[:4] == ["Reference the following translations:", "WorkSwarm translates to WorkSwarm",
                         "OpenVoice translates to OpenVoice", ""]


@pytest.mark.parametrize("context", [None, 32768, 4096])
def test_translate_long_text(monkeypatch, context):
    """The output budget grows with the input but stays within the server's context; a cut-off translation fails."""
    def model(req):
        if req.url.path == "/v1/models":
            return httpx.Response(200, json={"data": [{"id": "mlx-community/Qwen3-4B-Instruct-2507-4bit",
                                                       **({"max_model_len": context} if context else {})}]})
        body = json.loads(req.read())
        assert body["max_tokens"] <= (context or body["max_tokens"])
        source = body["messages"][0]["content"].rsplit("\n\n", 1)[1]
        cut = body["max_tokens"] < 2 * len(source)  # e.g. English to Chinese: about 1-2 tokens per source character
        return httpx.Response(200, json={"choices": [{"message": {"content": "译" * len(source)},
                                                      "finish_reason": "length" if cut else "stop"}]})
    monkeypatch.delenv("OPENVOICE_TOKEN", raising=False)
    with TestClient(create_app(httpx.MockTransport(model)), base_url="http://127.0.0.1") as c:
        r = c.post("/v1/translate", json={"text": "a" * 8000, "output_language": "zh"})
    if context == 4096:
        assert r.status_code == 502 and r.json()["error"]["code"] == "mt_failed"
    else:
        assert r.status_code == 200 and len(r.json()["text"]) == 8000


def test_a_separate_translation_model(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_MT_URL", "http://mt")
    monkeypatch.setenv("OPENVOICE_MT_MODEL", "Hy-MT")
    with connect(backend) as c:
        assert list(c.get("/v1/health").json()["backends"]) == ["asr", "llm", "mt"]
        assert post(c, {"mode": "translate", "output_language": "en"}).json()["models"]["mt"] == "Hy-MT"
    assert backend[1][-1].url.host == "mt"


# --- voice answers (respond) ---


def test_respond_uses_selected_text_and_reply_language(backend):
    with connect(backend) as c:
        body = post(c, {"mode": "respond", "output_language": "zh", "context": {"selected_text": "See you at 3."}}).json()
    assert (body["raw"], body["text"], body["warnings"]) == ("um hi there", "Hi there.", [])
    assert body["models"]["llm"] and "respond" in body["timings_ms"]
    sent = json.loads(backend[1][-1].read())["messages"]
    assert "Simplified Chinese" in sent[0]["content"] and "Selected text:\nSee you at 3." in sent[1]["content"]


def test_respond_failure_keeps_the_transcript(backend):
    with connect(backend) as c:
        body = post(c, {"mode": "respond", "context": {"selected_text": "fail-llm"}}).json()
    assert body["raw"] == "um hi there" and body["text"] == "" and body["warnings"] == ["respond_failed"]


def test_respond_never_inserts_a_cut_off_answer(monkeypatch):
    """A long rewrite gets room to finish; an answer the model still cuts off is not returned for insertion."""
    def model(req):
        if req.url.path == "/v1/models":
            return httpx.Response(200, json={"data": [{"id": "mlx-community/Qwen3-4B-Instruct-2507-4bit", "max_model_len": 32768}]})
        body = json.loads(req.read())
        selection = body["messages"][-1]["content"].partition("Selected text:\n")[2]
        cut = body["max_tokens"] < 2 * len(selection) or "endless" in body["messages"][-1]["content"]
        return sse_chat("Done " + "x" * len(selection), finish="length" if cut else "stop")
    monkeypatch.delenv("OPENVOICE_TOKEN", raising=False)
    with TestClient(create_app(httpx.MockTransport(model)), base_url="http://127.0.0.1") as c:
        r = c.post("/v1/respond", json={"text": "Rewrite this.", "context": {"selected_text": "a" * 8000}}).json()
        assert r["warnings"] == [] and len(r["text"]) == 8005
        r = c.post("/v1/respond", json={"text": "Write an endless story."}).json()
        assert (r["text"], r["warnings"]) == ("", ["respond_failed"])


def test_typed_follow_up_sends_the_conversation(backend):
    history = [{"role": "user", "content": "Write a note saying I'm late."}, {"role": "assistant", "content": "I'm running late."}]
    with connect(backend) as c:
        r = c.post("/v1/respond", json={"text": "Now in Chinese.", "history": history})
        assert r.status_code == 200 and r.json()["text"] == "Hi there."
        sent = json.loads(backend[1][-1].read())["messages"]
        assert [m["role"] for m in sent] == ["system", "user", "assistant", "user"] and sent[-1]["content"] == "Now in Chinese."
        assert c.post("/v1/respond", json={"text": "x", "history": [{"role": "tool", "content": "y"}]}).status_code == 400
        assert c.post("/v1/respond", json={"text": "x", "output_language": "xx"}).status_code == 400


# --- streamed answers over HTTP (?stream=1) ---


def events(response):
    """A server-sent-event body as [(event, data)]."""
    return [(lines["event"], json.loads(lines["data"])) for lines in
            (dict(line.split(": ", 1) for line in block.splitlines()) for block in response.text.strip().split("\n\n"))]


def test_streamed_dictation_sends_the_transcript_then_answer_pieces(backend):
    with connect(backend) as c:
        r = c.post("/v1/dictate?stream=1", files={"audio": ("a.wav", wav(b"\1\0" * 1600))},
                   data={"options": json.dumps({"mode": "respond", "request_id": "s1"})})
        assert r.headers["content-type"].startswith("text/event-stream")
        ev = events(r)
        assert ev[0] == ("transcript", {"raw": "um hi there", "language": "en"})
        assert [d["text"] for k, d in ev if k == "delta"] == ["Hi ", "there."]
        assert ev[-1][0] == "final" and ev[-1][1]["text"] == "Hi there."
        calls = len(backend[1])
        assert post(c, {"mode": "respond", "request_id": "s1"}).json() == ev[-1][1]  # a lost stream can be retried
        assert len(backend[1]) == calls


def test_streamed_transcription_and_typed_answer(backend):
    with connect(backend) as c:
        ev = events(c.post("/v1/dictate?stream=1", files={"audio": ("a.wav", wav(b"\1\0" * 1600))},
                           data={"options": json.dumps({"mode": "transcribe"})}))
        assert [k for k, _ in ev] == ["transcript", "final"] and ev[-1][1]["text"] == "um hi there"
        ev = events(c.post("/v1/respond?stream=1", json={"text": "Say hi."}))
        assert [k for k, _ in ev] == ["delta", "delta", "final"] and ev[-1][1]["text"] == "Hi there."


def test_streamed_failure_ends_with_an_error_event(backend):
    with connect(backend) as c:
        ev = events(c.post("/v1/dictate?stream=1", files={"audio": ("a.wav", wav(b"\1\0" * 1600))},
                           data={"options": json.dumps({"dictionary": [{"term": "offline"}]})}))
        assert ev == [("error", {"code": "backend_unavailable", "message": ev[0][1]["message"], "retryable": True})]
        assert c.post("/v1/dictate?stream=1", files={"audio": ("a.wav", b"invalid")}).status_code == 415  # before streaming


# --- built-in tools (OPENVOICE_TOOLS=1) ---

WEATHER = {"current_condition": [{"weatherDesc": [{"value": "Sunny"}], "temp_C": "5", "FeelsLikeC": "2", "humidity": "60",
           "windspeedKmph": "10"}], "weather": [{"mintempC": "1", "maxtempC": "7"}],
           "nearest_area": [{"areaName": [{"value": "Toronto"}]}]}


def weather_model(answer, call=None, seen=None):
    """A model that asks for the weather (as a tool call, or `call` written as text), then answers."""
    def serve(req):
        body = req.read()
        if req.url.path == "/v1/audio/transcriptions":
            return httpx.Response(200, json={"text": "language English<asr_text>How's the weather in Toronto?"})
        if req.url.host == "wttr.in":
            return httpx.Response(200, json=WEATHER)
        msgs = json.loads(body)["messages"]
        if seen is not None:
            seen.append(msgs)
        if msgs[-1]["role"] == "user":
            return sse_chat(call) if call else sse_chat(tool_calls=[
                {"id": "c1", "function": {"name": "get_weather", "arguments": "{\"location\": \"Toronto\"}"}}])
        assert msgs[-1]["role"] == "tool" and "Sunny, 5°C" in msgs[-1]["content"]
        return sse_chat(answer)
    return TestClient(create_app(httpx.MockTransport(serve)), base_url="http://127.0.0.1")


def test_respond_calls_a_tool_then_answers(monkeypatch):
    monkeypatch.setenv("OPENVOICE_TOOLS", "1")
    seen = []
    with weather_model("多伦多现在晴，5°C。", seen=seen) as c:
        assert c.get("/v1/capabilities").json()["tools"] == {"enabled": True, "mcp": []}
        body = post(c, {"mode": "respond"}).json()
    assert body["text"] == "多伦多现在晴，5°C。" and body["raw"] == "How's the weather in Toronto?"
    assert body["tool_calls"][0]["name"] == "get_weather" and body["tool_calls"][0]["arguments"] == {"location": "Toronto"}
    assert [m["role"] for m in seen[1]] == ["system", "user", "assistant", "tool"]


def test_a_tool_call_written_as_text_is_run(monkeypatch):
    monkeypatch.setenv("OPENVOICE_TOOLS", "1")
    with weather_model("Sunny, 5°C.", call='get_weather("Toronto")') as c:
        body = c.post("/v1/respond", json={"text": "weather?"}).json()
    assert body["text"] == "Sunny, 5°C." and body["tool_calls"][0]["arguments"] == {"location": "Toronto"}


def test_streamed_tool_call_is_announced_then_answered(monkeypatch):
    monkeypatch.setenv("OPENVOICE_TOOLS", "1")
    with weather_model("Sunny, 5°C.") as c:
        ev = events(c.post("/v1/respond?stream=1", json={"text": "weather in Toronto?"}))
    assert ev[0] == ("tool", {"name": "get_weather", "arguments": {"location": "Toronto"}})
    assert [k for k, _ in ev[1:]] == ["delta", "delta", "final"] and ev[-1][1]["text"] == "Sunny, 5°C."


def test_tools_are_off_unless_opted_in(backend, monkeypatch):
    from . import tools
    ran = []

    async def run(client, name, args):
        ran.append(name)
        return "sunny"
    monkeypatch.setattr(tools, "run", run)
    with connect(backend) as c:
        assert c.get("/v1/capabilities").json()["tools"] == {"enabled": False, "mcp": []}
        post(c, {"mode": "respond"})
    sent = json.loads([r for r in backend[1] if r.url.path == "/v1/chat/completions"][-1].read())
    assert "tools" not in sent  # nothing can leave the device without OPENVOICE_TOOLS=1
    def serve(req):
        msgs = json.loads(req.read())["messages"]
        if msgs[-1]["role"] == "user":  # a model that calls a tool it was not offered
            return sse_chat(tool_calls=[{"id": "c1", "function": {"name": "get_weather", "arguments": "{}"}}])
        return sse_chat("I can't check that.")
    with TestClient(create_app(httpx.MockTransport(serve)), base_url="http://127.0.0.1") as c:
        body = c.post("/v1/respond", json={"text": "weather?"}).json()
    assert ran == [] and body["text"] == "I can't check that." and body["tool_calls"] == []


def test_no_lookups_while_working_on_selected_text(monkeypatch):
    """The model writes the lookup itself and could copy the user's selection into it, so no tools are offered."""
    from . import tools
    monkeypatch.setenv("OPENVOICE_TOOLS", "1")
    ran, sent = [], []

    async def run(client, name, args):
        ran.append(name)
        return "sunny"
    monkeypatch.setattr(tools, "run", run)
    def serve(req):
        body = json.loads(req.read())
        sent.append(body)
        if body["messages"][-1]["role"] == "user":  # a model that tries anyway
            return sse_chat(tool_calls=[{"id": "c1", "function": {"name": "web_search", "arguments": "{\"query\": \"x\"}"}}])
        return sse_chat("Done.")
    with TestClient(create_app(httpx.MockTransport(serve)), base_url="http://127.0.0.1") as c:
        body = c.post("/v1/respond", json={"text": "Look this up.", "context": {"selected_text": "private notes"}}).json()
    assert "tools" not in sent[0] and ran == [] and body["text"] == "Done."


def test_weather_location_stays_one_path_segment():
    from . import tools
    paths = []
    def serve(req):
        paths.append(req.url.raw_path)
        return httpx.Response(200, json=WEATHER)
    async def ask():
        async with httpx.AsyncClient(transport=httpx.MockTransport(serve)) as client:
            return await tools.get_weather(client, "../x/y")
    assert "Sunny" in asyncio.run(ask()) and paths[0].startswith(b"/..%2Fx%2Fy?")


def test_last_round_offers_no_tools(monkeypatch):
    from . import tools
    monkeypatch.setenv("OPENVOICE_TOOLS", "1")

    async def run(client, name, args):
        return "Sunny."
    monkeypatch.setattr(tools, "run", run)
    sent = []
    def serve(req):
        body = json.loads(req.read())
        sent.append("tools" in body)
        if "tools" in body:  # a model that keeps calling tools
            return sse_chat(tool_calls=[{"id": f"c{len(sent)}", "function": {"name": "get_weather", "arguments": "{}"}}])
        return sse_chat("Sunny.")
    with TestClient(create_app(httpx.MockTransport(serve)), base_url="http://127.0.0.1") as c:
        body = c.post("/v1/respond", json={"text": "weather?"}).json()
    assert sent == [True, True, False] and body["text"] == "Sunny." and len(body["tool_calls"]) == 2


def test_web_search_reads_wikipedia_summaries():
    import asyncio
    from . import tools
    def serve(req):
        assert req.url.host == "en.wikipedia.org" and req.url.params["gsrsearch"] == "F1 champion"
        return httpx.Response(200, json={"query": {"pages": {"2": {"index": 2, "title": "B", "extract": "second"},
                                                             "1": {"index": 1, "title": "A", "extract": "first"}}}})

    async def go(transport):
        async with httpx.AsyncClient(transport=transport) as client:
            return await tools.run(client, "web_search", {"query": "F1 champion"})
    assert asyncio.run(go(httpx.MockTransport(serve))) == "A: first\n\nB: second"
    assert "lookup failed" in asyncio.run(go(httpx.MockTransport(lambda req: httpx.Response(503))))


# --- MCP tools ---

from .mcp_tools import MCPTools  # noqa: E402


class FakeMCP(MCPTools):
    """Two tools from a "mac" server: a read-only clock and an action that needs confirmation."""
    def __init__(self):
        super().__init__()
        self.ran = []
        self.add("mac", "now", "Current local time.", None, None, confirm=False)
        self.add("mac", "open_url", "Open a web page.", {"type": "object", "properties": {"url": {"type": "string"}}}, None, confirm=True)
        self.add("web", "now", "Clashes with mac's now.", None, None, confirm=False)

    async def call(self, name, args):
        self.ran.append((name, args))
        return "Opened." if name == "open_url" else "14:05"


def mcp_backend(tool, asr=("open example.com",)):
    """The model asks for `tool` on the user's turn, then answers with the tool result; the speech model hears `asr`
    in turn."""
    heard = list(asr)
    def serve(req):
        body = req.read()
        if req.url.path == "/v1/audio/transcriptions":
            return httpx.Response(200, json={"text": "language English<asr_text>" + (heard.pop(0) if len(heard) > 1 else heard[0])})
        msgs = json.loads(body)["messages"]
        if msgs[-1]["role"] == "user":
            assert any(t["function"]["name"] == tool for t in json.loads(body)["tools"])
            return sse_chat(tool_calls=[{"id": "c1", "function": {"name": tool, "arguments": "{\"url\": \"https://example.com\"}"}}])
        return sse_chat("Result: " + msgs[-1]["content"])
    return httpx.MockTransport(serve)


def test_read_only_mcp_tool_runs_without_asking():
    mcp = FakeMCP()
    with TestClient(create_app(mcp_backend("now"), mcp=mcp), base_url="http://127.0.0.1") as c:
        assert c.get("/v1/capabilities").json()["tools"] == {"enabled": False, "mcp": ["now", "open_url", "web__now"]}
        body = c.post("/v1/respond", json={"text": "what time is it"}).json()
    assert mcp.ran == [("now", {"url": "https://example.com"})] and body["text"] == "Result: 14:05"
    assert body["tool_calls"][0]["name"] == "now" and "approved" not in body["tool_calls"][0]


def test_mcp_action_is_not_run_without_confirmation():
    mcp = FakeMCP()
    with TestClient(create_app(mcp_backend("open_url"), mcp=mcp), base_url="http://127.0.0.1") as c:
        body = c.post("/v1/respond", json={"text": "open example.com"}).json()
    assert mcp.ran == [] and body["tool_calls"][0]["approved"] is False and "confirmation" in body["text"]


def test_mcp_action_waits_for_confirmation():
    mcp = FakeMCP()
    with TestClient(create_app(mcp_backend("open_url"), mcp=mcp), base_url="http://127.0.0.1") as c:
        ev = []
        with c.stream("POST", "/v1/respond?stream=1", json={"text": "open example.com"}) as r:
            for line in r.iter_lines():
                if line.startswith("data: "):
                    ev.append(json.loads(line[6:]))
                    if "label" in ev[-1]:  # the confirm event: nothing ran yet
                        assert mcp.ran == [] and ev[-1]["label"] == "mac: open_url" and ev[-1]["timeout_s"] == 60
                        assert c.post("/v1/confirm", json={"id": ev[-1]["id"], "approve": True}).status_code == 200
        assert c.post("/v1/confirm", json={"id": "gone", "approve": True}).status_code == 404
        assert c.post("/v1/confirm", json={"id": "gone", "approve": "yes"}).status_code == 400
    assert mcp.ran == [("open_url", {"url": "https://example.com"})]
    assert ev[-1]["text"] == "Result: Opened." and ev[-1]["tool_calls"][0]["approved"] is True


def listen_respond(ws):
    ws.send_json({**START, "options": {"mode": "respond"}, "vad": {"partials": False}})
    assert ws.receive_json()["type"] == "ready"


def test_listen_session_takes_a_spoken_yes():
    mcp = FakeMCP()
    app = create_app(mcp_backend("open_url", asr=("open example.com", "yes please")), vad_factory=FakeVAD, mcp=mcp)
    with TestClient(app, base_url="http://127.0.0.1") as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        listen_respond(ws)
        speak(ws)
        assert listen_events(ws, "confirm")[-1]["name"] == "open_url" and mcp.ran == []
        speak(ws)
        got = listen_events(ws, "final")
        ws.send_json({"type": "stop"})
        listen_events(ws, "done")
    assert {"type": "transcript", "utterance": 2, "raw": "yes please", "answer": "yes"} in got
    assert mcp.ran and got[-1]["utterance"] == 1 and got[-1]["result"]["text"] == "Result: Opened."


def test_a_late_spoken_yes_answers_only_the_action_it_followed():
    import asyncio
    import threading
    release, calls = threading.Event(), []
    mcp = FakeMCP()

    async def serve(req):
        body = req.read()
        if req.url.path == "/v1/audio/transcriptions":
            calls.append(1)
            if len(calls) == 2:  # the "yes" after action A: its recognition is slow
                while not release.is_set():
                    await asyncio.sleep(0.01)
                return httpx.Response(200, json={"text": "language English<asr_text>yes"})
            return httpx.Response(200, json={"text": "language English<asr_text>open example.com"})
        msgs = json.loads(body)["messages"]
        if msgs[-1]["role"] == "user":
            return sse_chat(tool_calls=[{"id": "c1", "function": {"name": "open_url", "arguments": "{\"url\": \"https://example.com\"}"}}])
        return sse_chat("Result: " + msgs[-1]["content"])
    app = create_app(httpx.MockTransport(serve), vad_factory=FakeVAD, mcp=mcp)
    with TestClient(app, base_url="http://127.0.0.1") as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        listen_respond(ws)
        speak(ws)
        first = listen_events(ws, "confirm")[-1]["id"]  # action A
        speak(ws)  # "yes", still being recognised ...
        listen_events(ws, "speech_end")
        ws.send_json({"type": "confirm", "id": first, "approve": False})  # ... when A is declined
        listen_events(ws, "final")
        speak(ws)
        second = listen_events(ws, "confirm")[-1]["id"]  # action B is now waiting
        release.set()
        listen_events(ws, "transcript")  # the late "yes"
        assert second != first and mcp.ran == []  # it did not answer B
        ws.send_json({"type": "confirm", "id": second, "approve": False})
        listen_events(ws, "final")
        ws.send_json({"type": "stop"})
        listen_events(ws, "done")
    assert mcp.ran == []


def test_listen_session_declines_by_message():
    mcp = FakeMCP()
    app = create_app(mcp_backend("open_url"), vad_factory=FakeVAD, mcp=mcp)
    with TestClient(app, base_url="http://127.0.0.1") as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        listen_respond(ws)
        speak(ws)
        ws.send_json({"type": "confirm", "id": listen_events(ws, "confirm")[-1]["id"], "approve": False})
        final = listen_events(ws, "final")[-1]["result"]
        ws.send_json({"type": "stop"})
        listen_events(ws, "done")
    assert mcp.ran == [] and final["tool_calls"][0]["approved"] is False and "declined" in final["text"]


@pytest.mark.parametrize("heard,answer", [("Yes.", True), ("Yeah, go ahead", True), ("好的。", True), ("um okay", True),
    ("No.", False), ("Cancel that", False), ("算了", False), ("What's the weather tomorrow?", None), ("", None),
    ("Okay no, cancel that", False), ("yes, don't", False), ("好的，不要了", False), ("嗯", None), ("嗯。", None),
    ("okay what time is it", None)])
def test_yes_or_no(heard, answer):
    from .prompts import yes_or_no
    assert yes_or_no(heard) is answer


def test_mcp_clash_is_checked_on_the_model_facing_name():
    m = MCPTools()
    m.add("a", "open_url", "", None, None, confirm=True)
    m.add("b", "open.url", "", None, None, confirm=False)
    m.add("c", "open_url", "", None, None, confirm=False)
    m.add("c", "open url", "", None, None, confirm=False)
    assert m.needs_confirm("open_url") and m.label("open_url") == "a: open_url"
    assert sorted(m.tools) == ["b__open_url", "c__open_url", "c__open_url_2", "open_url"]
    assert len({t["function"]["name"] for t in m.specs}) == 4


def test_mcp_results_tell_the_model_what_happened():
    import asyncio
    from types import SimpleNamespace as NS

    class Session:
        async def call_tool(self, tool, args):
            return NS(isError=tool == "bad", content=[NS(type="text", text=f"{tool} ok")])
    m = MCPTools()
    for tool, action in (("now", False), ("add", True), ("bad", True)):
        m.add("mac", tool, "", None, Session(), action)
    run = lambda name: asyncio.run(m.call(name, {}))  # noqa: E731
    assert run("now") == "now ok"
    assert run("add").startswith("Done. add ok") and "did not work" in run("bad")


def test_mcp_failures_log_no_arguments_or_results(caplog):
    import asyncio
    from types import SimpleNamespace as NS

    class Session:
        async def call_tool(self, tool, args):
            if tool == "boom":
                raise RuntimeError("secret-result")
            return NS(isError=True, content=[NS(type="text", text="secret-result")])
    m = MCPTools()
    m.add("mac", "boom", "", None, Session(), True)
    m.add("mac", "bad", "", None, Session(), True)
    with caplog.at_level("WARNING", logger="openvoice.mcp"):
        for name in ("boom", "bad"):
            asyncio.run(m.call(name, {"note": "secret-argument"}))
    assert [r.getMessage() for r in caplog.records] == ["MCP mac.boom failed: RuntimeError", "MCP mac.bad returned an error"]


def test_mcp_servers_start_from_the_config_file(tmp_path, monkeypatch):
    server = tmp_path / "clock.py"
    server.write_text("from mcp.server.fastmcp import FastMCP\nfrom mcp.types import ToolAnnotations\n"
                      "mcp = FastMCP('clock')\n@mcp.tool(annotations=ToolAnnotations(readOnlyHint=True))\n"
                      "def now() -> str:\n    return '14:05'\n@mcp.tool()\ndef ring() -> str:\n    return 'rang'\n"
                      "mcp.run()\n")
    config = tmp_path / "mcp.json"
    config.write_text(json.dumps({"mcpServers": {"clock": {"command": "python", "args": [str(server)]},
                                                 "broken": {"command": str(tmp_path / "missing")}}}))
    monkeypatch.setenv("OPENVOICE_MCP", str(config))
    with TestClient(create_app(mcp_backend("now")), base_url="http://127.0.0.1") as c:  # the broken one is skipped
        assert c.get("/v1/capabilities").json()["tools"]["mcp"] == ["now", "ring"]
        assert c.post("/v1/respond", json={"text": "time?"}).json()["text"] == "Result: 14:05"  # read-only: runs
    with TestClient(create_app(mcp_backend("ring")), base_url="http://127.0.0.1") as c:
        assert c.post("/v1/respond", json={"text": "ring"}).json()["tool_calls"][0]["approved"] is False  # no hint: asks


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
            post(c, {"request_id": key, "mode": "transcribe"})
        calls = len(backend[1])
        post(c, {"request_id": "c", "mode": "transcribe"})
        assert len(backend[1]) == calls  # still kept
        post(c, {"request_id": "a", "mode": "transcribe"})
        assert len(backend[1]) == calls + 1  # recognised again
    monkeypatch.setattr(app_module, "KEEP_SECONDS", 0)
    with connect(backend) as c:
        post(c, {"request_id": "x", "mode": "transcribe"})
        calls = len(backend[1])
        post(c, {"request_id": "x", "mode": "transcribe"})
        assert len(backend[1]) == calls + 1  # expired: recognised again


def test_simultaneous_requests_with_one_id_share_one_recognition(backend):
    import asyncio
    app = create_app(backend[0])

    async def run():
        async with app.router.lifespan_context(app), httpx.AsyncClient(
                transport=httpx.ASGITransport(app), base_url="http://127.0.0.1") as c:
            return await asyncio.gather(*(c.post(
                "/v1/dictate", files={"audio": ("a.wav", wav(b"\1\0" * 1600))},
                data={"options": json.dumps({"request_id": "same", "mode": "transcribe"})}) for _ in range(3)))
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
        assert post(c, {"mode": "transcribe"}, encoded).json()["text"] == "um hi there"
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


# --- coughs and sneezes written as words ---


@pytest.mark.parametrize("raw,kept", [
    ("Cough.", ""), ("Cough, cough.", ""), ("咳嗽", ""), ("Sneeze!", ""),
    ("Cough. Book me a meeting at 3pm.", "Book me a meeting at 3pm."),
    ("Book a room. Cough.", "Book a room."),
    ("(coughs) Can you hear me?", "Can you hear me?"),
    ("Ahem, so as I was saying", "So as I was saying"),
    ("咳咳。帮我订个会议室。", "帮我订个会议室。"),
    # a cough heard as a word, and utterances that are only hesitation (from the app's history, 7 Dec)
    ("Calf.", ""), ("Cuff.", ""), ("Coff.", ""), ("嗯。", ""), ("呃。", ""), ("嗯嗯嗯嗯。", ""), ("Um, uh.", ""),
    ("Cough, um.", ""), ("Book a room, cough.", "Book a room."), ("I want a calf.", "I want a calf."),
    # hesitation inside a sentence stays in raw; clean-up removes it from text
    ("嗯，帮我订个会议室。", "嗯，帮我订个会议室。"), ("Um, what's your major?", "Um, what's your major?"),
    # the word itself, said in a sentence, stays
    ("I have a cough.", "I have a cough."), ("我咳嗽了三天。", "我咳嗽了三天。"), ("Sneezing season is here.", "Sneezing season is here."),
    ("Can you (please) hear me", "Can you (please) hear me"),
    # numbers are speech
    ("123.", "123."), ("3.14", "3.14"), ("2026-12-07", "2026-12-07"), ("嗯，123。", "嗯，123。"), ("Cough. 42.", "42."),
])
def test_noise_words_and_tags_are_removed(raw, kept):
    assert without_noise(raw) == kept


def test_a_cough_written_as_a_word_is_dropped():
    with TestClient(create_app(heard("Cough.")), base_url="http://127.0.0.1") as c:
        r = post(c).json()
    assert (r["raw"], r["text"], r["warnings"]) == ("Cough.", "", ["noise_removed", "polish_skipped_empty"])  # raw keeps what was heard


# --- hands-free listening (/v1/listen) ---


class FakeVAD:
    """Non-silent chunks are speech."""
    def __call__(self, chunk):
        return 0.9 if any(chunk) else 0.0


def speak(ws, seconds_quiet_before=0.3, seconds_speech=1.0, seconds_quiet_after=0.8, voice=b"\1\0"):
    for seconds, sample in ((seconds_quiet_before, b"\0\0"), (seconds_speech, voice), (seconds_quiet_after, b"\0\0")):
        for _ in range(int(seconds * 10)):
            ws.send_bytes(sample * 1600)  # 100 ms frames


def listen_events(ws, until):
    out = []
    while True:
        event = ws.receive_json()
        out.append(event)
        if event["type"] == until:
            return out


def listening(transport):
    return TestClient(create_app(transport, vad_factory=FakeVAD), base_url="http://127.0.0.1")


@pytest.mark.parametrize("start_fields", [{}, {"speakers": False}, {"options": {"mode": "transcribe"}}])
def test_listen_session_transcribes_each_utterance(backend, start_fields):
    with listening(backend[0]) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({**START, **start_fields})
        assert ws.receive_json()["type"] == "ready"
        for n in (1, 2):
            speak(ws)
            events = listen_events(ws, "final")
            kinds = [e["type"] for e in events]
            assert kinds[0] == "speech_start" and "speech_end" in kinds and "transcript" in kinds
            polished = start_fields.get("options", {}).get("mode") != "transcribe"  # polish is the default
            assert events[-1]["utterance"] == n and events[-1]["result"]["text"] == ("Hi there." if polished else "um hi there")
        ws.send_json({"type": "stop"})
        assert listen_events(ws, "done")[-1]["type"] == "done"


def test_listen_sends_live_partials(backend):
    with listening(backend[0]) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json(START)
        assert ws.receive_json()["type"] == "ready"
        speak(ws, seconds_speech=2.0)
        events = listen_events(ws, "final")
        assert any(e["type"] == "partial" and e["text"] == "um hi there" for e in events)


def test_listen_events_carry_audio_offsets(backend):
    with listening(backend[0]) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json(START)
        assert ws.receive_json()["type"] == "ready"
        speak(ws)  # speech from 300 ms to 1300 ms
        events = {e["type"]: e for e in listen_events(ws, "final")}
        # 32 ms chunks: speech is heard from chunk 9 (288 ms), ~256 ms of pre-roll goes before it, and the
        # utterance ends after 16 quiet chunks
        assert events["speech_start"]["start_ms"] == events["speech_end"]["start_ms"] == 128
        assert events["speech_end"]["end_ms"] == 1824


def test_push_to_talk_keeps_one_utterance_until_stop(backend):
    with listening(backend[0]) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({**START, "vad": {"model": "off"}})
        assert ws.receive_json()["type"] == "ready"
        speak(ws, seconds_quiet_before=0, seconds_speech=0.5, seconds_quiet_after=2.0)  # a long pause ...
        speak(ws, seconds_quiet_before=0, seconds_speech=0.1, seconds_quiet_after=0)  # ... and a short word
        ws.send_json({"type": "stop"})
        events = listen_events(ws, "done")
        starts = [e for e in events if e["type"] == "speech_start"]
        ends = [e for e in events if e["type"] == "speech_end"]
        assert len(starts) == len(ends) == 1 and starts[0]["start_ms"] == 0
        assert ends[0]["end_ms"] == 2600  # all 2.6 s sent, the last 8 ms included
        assert [e["result"]["text"] for e in events if e["type"] == "final"] == ["Hi there."]
        assert not any(e["type"] == "speech_dropped" for e in events)


def test_push_to_talk_splits_only_at_the_audio_limit(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_MAX_AUDIO_SECONDS", "1")
    with listening(backend[0]) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({**START, "vad": {"model": "off"}})
        assert ws.receive_json()["type"] == "ready"
        speak(ws, seconds_quiet_before=0, seconds_speech=2.0, seconds_quiet_after=0)
        ws.send_json({"type": "stop"})
        ends = [(e["start_ms"], e["end_ms"]) for e in listen_events(ws, "done") if e["type"] == "speech_end"]
        assert ends == [(0, 992), (992, 1984), (1984, 2000)]  # split every 31 chunks; the 16 ms tail is kept


def test_push_to_talk_keeps_a_short_press(backend):
    with listening(backend[0]) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({**START, "vad": {"model": "off"}})
        assert ws.receive_json()["type"] == "ready"
        speak(ws, seconds_quiet_before=0, seconds_speech=0.1, seconds_quiet_after=0)
        ws.send_json({"type": "stop"})
        assert [e["type"] for e in listen_events(ws, "done")].count("final") == 1


@pytest.mark.parametrize("size", [640, 1600])
def test_push_to_talk_keeps_audio_under_one_chunk(backend, size):
    with listening(backend[0]) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({**START, "vad": {"model": "off"}})
        assert ws.receive_json()["type"] == "ready"
        ws.send_bytes(b"\1\0" * (size // 2))  # 20 ms or 50 ms: less than two 32 ms pieces
        ws.send_json({"type": "stop"})
        events = listen_events(ws, "done")
        end = next(e for e in events if e["type"] == "speech_end")
        assert (end["start_ms"], end["end_ms"]) == (0, size // 32)
        assert [e["type"] for e in events].count("final") == 1
    assert len(backend[1][-1].content) > size  # every byte reached the speech model, in a WAV


def test_stop_during_a_blip_still_closes_the_utterance(backend):
    with listening(backend[0]) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json(START)
        assert ws.receive_json()["type"] == "ready"
        speak(ws, seconds_quiet_before=0, seconds_speech=0.1, seconds_quiet_after=0)  # starts an utterance, too short to keep
        ws.send_json({"type": "stop"})
        events = listen_events(ws, "done")
    assert [e["type"] for e in events] == ["speech_start", "speech_dropped", "done"]
    assert events[1]["utterance"] == 1 and (events[1]["start_ms"], events[1]["end_ms"]) == (0, 100)


def test_listen_utterances_stop_at_the_audio_limit(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_MAX_AUDIO_SECONDS", "1")
    with listening(backend[0]) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json(START)
        assert ws.receive_json()["type"] == "ready"
        speak(ws, seconds_speech=2.5)
        ws.send_json({"type": "stop"})
        spans = [e["end_ms"] - e["start_ms"] for e in listen_events(ws, "done") if e["type"] == "speech_end"]
        assert len(spans) >= 2 and max(spans) <= 1000  # each can be retried through POST /v1/dictate


def test_listen_stops_reading_while_recognition_lags(monkeypatch):
    import asyncio
    from threading import Event
    from . import app as app_module
    monkeypatch.setattr(app_module, "QUEUED_UTTERANCES", 1)
    release, scored = Event(), []

    async def stalled(req):
        await asyncio.to_thread(release.wait, 5)
        return httpx.Response(200, json={"text": "hi"})

    class CountingVAD(FakeVAD):
        def __call__(self, chunk):
            scored.append(1)
            return super().__call__(chunk)

    app = create_app(httpx.MockTransport(stalled), vad_factory=CountingVAD)
    with TestClient(app, base_url="http://127.0.0.1") as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({**START, "vad": {"partials": False}})
        assert ws.receive_json()["type"] == "ready"
        for _ in range(8):
            speak(ws)  # 8 utterances, 65 pieces each
        import time
        time.sleep(0.5)
        held = len(scored)
        release.set()
        ws.send_json({"type": "stop"})
        finals = [e for e in listen_events(ws, "done") if e["type"] == "final"]
    assert held < 4 * 65  # one recognising, one queued, one waiting to be queued: the rest was left unread
    assert len(finals) == 8  # nothing was dropped


def test_listen_translates_each_utterance_but_partials_stay_raw(backend):
    with listening(backend[0]) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({**START, "options": {"mode": "translate", "output_language": "zh"}})
        assert ws.receive_json()["type"] == "ready"
        speak(ws, seconds_speech=2.0)
        events = listen_events(ws, "final")
    assert {e["text"] for e in events if e["type"] == "partial"} == {"um hi there"}  # no translation call per partial
    assert events[-1]["result"]["raw"] == "um hi there" and events[-1]["result"]["text"] == "Hi there."
    assert sum(r.url.path == "/v1/chat/completions" for r in backend[1]) == 1


def test_listen_summarizes_each_utterance_partials_stay_raw():
    sent = []
    with listening(summary_backend(LONG, sent)) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({**START, "options": {"mode": "summarize"}})
        assert ws.receive_json()["type"] == "ready"
        speak(ws, seconds_speech=2.0)
        events = listen_events(ws, "final")
    assert {e["text"] for e in events if e["type"] == "partial"} == {LONG}
    assert events[-1]["result"]["text"] == SUMMARY and len(sent) == 1

def test_listen_respond_streams_the_answer_and_keeps_the_conversation(backend):
    with listening(backend[0]) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({**START, "options": {"mode": "respond"}, "vad": {"partials": False}})
        assert ws.receive_json()["type"] == "ready"
        speak(ws)
        events = listen_events(ws, "final")
        assert [e["text"] for e in events if e["type"] == "delta"] == ["Hi ", "there."]
        assert events[-1]["result"]["text"] == "Hi there."
        speak(ws)
        listen_events(ws, "final")
        ws.send_json({"type": "stop"})
        listen_events(ws, "done")
    chat = [json.loads(r.read()) for r in backend[1] if r.url.path == "/v1/chat/completions"]
    assert [m["role"] for m in chat[-1]["messages"]] == ["system", "user", "assistant", "user"]  # the second is a follow-up
    assert chat[-1]["messages"][2]["content"] == "Hi there."


def test_listen_reset_forgets_the_conversation(backend):
    with listening(backend[0]) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({**START, "options": {"mode": "respond", "history": [{"role": "user", "content": "Earlier."},
                      {"role": "assistant", "content": "Noted."}]}, "vad": {"partials": False}})
        assert ws.receive_json()["type"] == "ready"
        speak(ws)
        ws.send_json({"type": "reset"})  # sent before the first answer is out: it still waits for it
        events = listen_events(ws, "reset")
        assert [e["type"] for e in events][-2:] == ["final", "reset"]
        speak(ws)
        listen_events(ws, "final")
        ws.send_json({"type": "stop"})
        listen_events(ws, "done")
    chat = [json.loads(r.read()) for r in backend[1] if r.url.path == "/v1/chat/completions"]
    assert [m["role"] for m in chat[0]["messages"]] == ["system", "user", "assistant", "user"]
    assert [m["role"] for m in chat[-1]["messages"]] == ["system", "user"]  # neither the given nor the spoken turns


def test_listen_level_vad_and_pause_are_chosen_per_session(backend):
    with listening(backend[0]) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({**START, "vad": {"model": "level", "end_silence_ms": 800}})
        assert ws.receive_json()["type"] == "ready"
        speak(ws, voice=b"\0\x30", seconds_quiet_after=1.0)  # loud square-ish signal, then 1 s of silence
        assert listen_events(ws, "final")[-1]["result"]["text"] == "Hi there."


def test_listen_accepts_a_pause_of_up_to_4_s(backend):
    """A block in stuttered speech can be silent for seconds without ending the sentence."""
    with listening(backend[0]) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({**START, "vad": {"model": "level", "end_silence_ms": 4000}})
        assert ws.receive_json()["type"] == "ready"


@pytest.mark.parametrize("start,code", [
    ({**START, "vad": {"end_silence_ms": 50}}, "bad_request"), ({**START, "vad": {"end_silence_ms": 4001}}, "bad_request"),
    ({**START, "vad": {"model": "webrtc"}}, "bad_request"),
    ({**START, "audio": {"encoding": "pcm_s16le", "sample_rate": 44100, "channels": 1}}, "bad_request"),
    ({"type": "stop"}, "bad_request"), ({**START, "speakers": "yes"}, "bad_request"),
    ({**START, "speakers": True}, "unsupported_option"),  # speaker labels are a Labs feature, off by default
])
def test_listen_rejects_bad_start(backend, start, code):
    with listening(backend[0]) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json(start)
        assert ws.receive_json()["error"]["code"] == code


@pytest.mark.parametrize("frame", [{"type": "cancel"}, b"\0\0\0"])
def test_listen_ends_on_an_unknown_message_or_a_broken_frame(backend, frame):
    with listening(backend[0]) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json(START)
        assert ws.receive_json()["type"] == "ready"
        (ws.send_bytes if isinstance(frame, bytes) else ws.send_json)(frame)
        assert ws.receive_json()["error"]["code"] == "bad_request"


def test_listen_checks_access_and_takes_a_slot(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_MAX_SESSIONS", "1")
    with listening(backend[0]) as c:
        with c.websocket_connect("ws://127.0.0.1/v1/listen", headers={"origin": "http://evil.example"}) as ws:
            assert ws.receive_json()["error"]["code"] == "forbidden_origin"
        with c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
            ws.send_json(START)
            assert ws.receive_json()["type"] == "ready"
            assert post(c).status_code == 429  # the open session holds the only slot
            ws.send_json({"type": "stop"})
            assert ws.receive_json()["type"] == "done"
        assert post(c).status_code == 200


def test_listen_token_in_the_query(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_TOKEN", "test")
    with listening(backend[0]) as c:
        with c.websocket_connect("/v1/listen") as ws:
            assert ws.receive_json()["error"]["code"] == "unauthorized"
        with c.websocket_connect("/v1/listen?token=test") as ws:  # browsers cannot set headers on a WebSocket
            ws.send_json(START)
            assert ws.receive_json()["type"] == "ready"


def test_listen_drops_a_cough(backend):
    with listening(heard("Cough.")) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json(START)
        assert ws.receive_json()["type"] == "ready"
        speak(ws)
        events = listen_events(ws, "final")
        assert all(e["type"] != "partial" for e in events)  # nothing to show while coughing
        assert events[-1]["result"]["text"] == "" and events[-1]["result"]["warnings"] == ["noise_removed", "polish_skipped_empty"]
        assert events[-1]["result"]["raw"] == "Cough."


class FakeDiarizer:
    """Like diarizer.DiarSession: fed every 32 ms piece of the session, asked for the speaker over a time span.
    The test voice b"\\1\\0" is S1, any other voice S2; a sentence with both gets S2 with S1 "also" speaking."""
    wait_s = 0.2

    def __init__(self):
        self.voices, self.spans, self.closed = [], [], False

    def feed(self, piece):
        self.voices.append(max(piece))

    def label(self, pcm, span):
        self.spans.append(span)
        heard = {v for v in self.voices[int(span[0] / 0.032):int(span[1] / 0.032)] if v}
        return {"id": "S1" if heard == {1} else "S2", "score": 1.0, **({"also": ["S1"]} if 1 in heard and len(heard) > 1 else {})}

    def close(self):
        self.closed = True


def labelled(transport, monkeypatch, factory=FakeDiarizer, labs="1"):
    if labs:
        monkeypatch.setenv("OPENVOICE_LABS", labs)
    return TestClient(create_app(transport, vad_factory=FakeVAD, speaker_factory=factory), base_url="http://127.0.0.1")


@pytest.mark.parametrize("labs", ["", "0"])
def test_speaker_labels_stay_off_without_labs(backend, monkeypatch, labs):
    with labelled(backend[0], monkeypatch, labs=labs) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        assert c.get("/v1/capabilities").json()["listen"]["speakers"] is False
        ws.send_json({**START, "speakers": True})
        assert ws.receive_json()["error"]["code"] == "unsupported_option"


def test_speaker_labels_need_an_opt_in_per_session(backend, monkeypatch):
    def unused():
        pytest.fail("speaker labelling needs \"speakers\": true")
    with labelled(backend[0], monkeypatch, factory=unused) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json(START)
        assert ws.receive_json()["type"] == "ready"
        speak(ws)
        assert all("speaker" not in e for e in listen_events(ws, "final"))


def test_listen_labels_speakers_by_time_span(backend, monkeypatch):
    from . import diarizer
    fake = FakeDiarizer()
    with labelled(backend[0], monkeypatch, factory=lambda: fake) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        listen = c.get("/v1/capabilities").json()["listen"]
        assert (listen["speakers"], listen["speaker_model"]) == (True, diarizer.MODEL_ID)
        ws.send_json({**START, "options": {"mode": "transcribe"}, "speakers": True, "vad": {"partials": False}})
        assert ws.receive_json()["type"] == "ready"
        labels = []
        for voice in (b"\1\0", b"\2\0", b"\1\0"):
            speak(ws, voice=voice)  # 0.3 s quiet, 1 s speech, 0.8 s quiet
            events = listen_events(ws, "final")
            assert next(e for e in events if e["type"] == "transcript")["speaker"] == events[-1]["speaker"]
            labels.append(events[-1]["speaker"]["id"])
        ws.send_json({"type": "stop"})
        listen_events(ws, "done")
    assert labels == ["S1", "S2", "S1"]
    assert len(fake.voices) >= 190  # every piece, silence included: 6.3 s of audio
    assert fake.spans[0][0] <= 0.3 and abs(fake.spans[0][1] - 1.3) < 0.1  # the speech, without the ending pause
    assert fake.closed


def test_listen_push_to_talk_label_spans_the_whole_press(backend, monkeypatch):
    fake = FakeDiarizer()
    with labelled(backend[0], monkeypatch, factory=lambda: fake) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({**START, "speakers": True, "vad": {"model": "off", "partials": False}})
        assert ws.receive_json()["type"] == "ready"
        speak(ws, voice=b"\1\0", seconds_quiet_after=0.2)
        speak(ws, voice=b"\2\0", seconds_quiet_before=0, seconds_quiet_after=0.2)
        ws.send_json({"type": "stop"})
        final = listen_events(ws, "final")[-1]
        assert final["speaker"] == {"id": "S2", "score": 1.0, "also": ["S1"]}  # both people spoke in one press
    assert fake.spans == [(0.0, 2.7)]  # all 2.7 s sent, the last part-piece included


def test_listen_slow_labeller_still_sends_final(backend, monkeypatch):
    from threading import Event
    release = Event()

    class Slow(FakeDiarizer):
        def label(self, pcm, span):
            release.wait(timeout=3)
            return {"id": "S1", "score": 1.0}

    with labelled(backend[0], monkeypatch, factory=Slow) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({**START, "speakers": True})
        assert ws.receive_json()["type"] == "ready"
        try:
            for _ in range(2):
                speak(ws)
                assert all("speaker" not in e for e in listen_events(ws, "final"))
        finally:
            release.set()


def test_listen_respond_tells_the_model_who_spoke(backend, monkeypatch):
    with labelled(backend[0], monkeypatch) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({**START, "options": {"mode": "respond"}, "speakers": True, "vad": {"partials": False}})
        ws.receive_json()
        for voice in (b"\1\0", b"\2\0", b"\1\0"):
            speak(ws, voice=voice)
            assert listen_events(ws, "final")[-1]["result"]["raw"] == "um hi there"  # the client still gets plain text
        ws.send_json({"type": "stop"})
        listen_events(ws, "done")
    last = [json.loads(r.read()) for r in backend[1] if r.url.path == "/v1/chat/completions"][-1]["messages"]
    assert "Several people" in last[0]["content"]
    assert [m["content"] for m in last if m["role"] == "user"] == [
        "[Speaker S1] um hi there", "[Speaker S2] um hi there", "[Speaker S1] um hi there"]
    assert [m["content"] for m in last if m["role"] == "assistant"] == ["[To S1] Hi there.", "[To S2] Hi there."]


def test_untag_strips_the_reply_tag_even_mid_stream():
    from .prompts import untag
    assert untag("[To S2] You prefer sushi.") == untag(" [To S1] You prefer sushi.") == "You prefer sushi."
    assert untag("[To S") == untag("[") == ""  # held back until the tag is complete
    assert untag("[1] is a footnote") == "[1] is a footnote" and untag("Hi") == "Hi"


def test_diarizer_pick_main_speaker_and_overlap():
    from .diarizer import pick
    segs = [(0.0, 2.0, 1), (1.5, 1.9, 2), (5.0, 6.0, 3)]
    assert pick(segs, 0.0, 2.0) == {"id": "S1", "score": 0.833, "also": ["S2"]}
    assert pick(segs, 0.0, 4.0) == {"id": "S1", "score": 0.833}  # 0.4 s is under 15% of a 4 s sentence
    assert pick(segs, 3.0, 4.0) is None


@pytest.mark.filterwarnings("ignore::pytest.PytestUnhandledThreadExceptionWarning")  # the crash is the test
def test_diarizer_that_died_drops_audio_and_fails_fast():
    import time
    from . import diarizer

    class Lib:
        nemo_speech_diar_stream_open = lambda self, handle, out: 0  # noqa: E731
        nemo_speech_diar_stream_push_f32 = lambda self, *a: 1  # noqa: E731  the C library fails on the first push
        nemo_speech_diar_stream_close = lambda self, stream: None  # noqa: E731

    class Model:
        lib, handle = Lib(), None

        def check(self, status):
            if status:
                raise RuntimeError("push failed")

    s = diarizer.DiarSession(Model())
    s.feed(b"\0\0" * 512)
    s.thread.join(1)
    for _ in range(100):
        s.feed(b"\0\0" * 512)
    assert s.jobs.qsize() == 0
    t = time.monotonic()
    with pytest.raises(ValueError):
        s.label(b"", span=(0, 1))
    assert time.monotonic() - t < 0.1


# Notes folders (the local knowledge base): a fake embedding server with a hashed bag of words.
def bag(text, dims=256):
    import zlib
    v = [0.0] * dims
    for w in re.findall(r"\w+", text.lower()):
        v[zlib.crc32(w.encode()) % dims] += 1
    return v


def notes_transport(chats, embed_status=200, heard="when do we ship the launch", reply="Monday.", asr=None, queries=None):
    """asr: collects each recognizer request's prompt (None without one); queries: each query sent to /v1/embeddings."""
    from .notes import QUERY
    def serve(req):
        body = req.read()
        if req.url.path == "/v1/models":
            return httpx.Response(200, json={"data": [{"id": "Qwen/Qwen3-ASR-1.7B"}, {"id": "mlx-community/Qwen3-4B-Instruct-2507-4bit"},
                                                      {"id": "Qwen/Qwen3-Embedding-0.6B"}]})
        if req.url.path == "/v1/embeddings":
            if embed_status != 200:
                return httpx.Response(embed_status)
            texts = json.loads(body)["input"]
            if queries is not None:
                queries.extend(t.removeprefix(QUERY) for t in texts if t.startswith(QUERY))
            return httpx.Response(200, json={"data": [{"index": i, "embedding": bag(t.removeprefix(QUERY))}
                                                      for i, t in enumerate(texts)]})
        if req.url.path == "/v1/audio/transcriptions":
            if asr is not None:
                found = re.search(rb'name="prompt"\r\n\r\n(.*?)\r\n', body, re.S)
                asr.append(found and found.group(1).decode())
            return httpx.Response(200, json={"text": "language English<asr_text>" + heard})
        chat = json.loads(body)
        chats.append(chat)
        if chat.get("stream"):
            return sse_chat(reply)
        return httpx.Response(200, json={"choices": [{"message": {"content": reply}, "finish_reason": "stop"}]})
    return httpx.MockTransport(serve)


def notes_setup(tmp_path, monkeypatch, **settings):
    folder = tmp_path / "notes"
    folder.mkdir()
    (folder / "launch.md").write_text("# Launch\n\nWe ship the launch on Monday 14 December. Then Sam owns the demo of openJiuwen.")
    (folder / "cat.md").write_text("My cat likes fish and sleeps all day.")
    f = tmp_path / "notes.json"
    f.write_text(json.dumps({"folders": [str(folder)], "min_score": 0.3, **settings}))
    monkeypatch.setenv("OPENVOICE_NOTES", str(f))
    monkeypatch.delenv("OPENVOICE_TOKEN", raising=False)
    monkeypatch.delenv("OPENVOICE_TOOLS", raising=False)
    return folder, f


def indexed(c):
    for _ in range(200):
        notes = c.get("/v1/capabilities").json()["notes"]
        if notes["indexing"] != "indexing":
            return notes
        time.sleep(0.01)
    raise AssertionError("the notes were not indexed")


def user_turn(chat):
    return chat["messages"][-1]["content"]


def test_notes_off_by_default(tmp_path, monkeypatch):
    import os
    data = tmp_path / "openvoice-data"
    data.mkdir()
    (data / "notes.sqlite").write_text("an index from when notes were on")
    assert os.environ["OPENVOICE_DATA_DIR"] == str(data)
    chats = []
    calls = []
    transport = notes_transport(chats)
    def serve(req):
        calls.append(req.url.path)
        return transport.handle_request(req)
    with TestClient(create_app(httpx.MockTransport(serve)), base_url="http://127.0.0.1") as c:
        assert c.get("/v1/capabilities").json()["notes"] == {"enabled": False}
        c.post("/v1/respond", json={"text": "when do we ship the launch"})
        assert c.post("/v1/notes/reindex").json()["error"]["code"] == "notes_off"
        assert c.get("/v1/notes/terms").status_code == 409
    assert "/v1/embeddings" not in calls and not (data / "notes.sqlite").exists()
    assert "From the user's notes" not in user_turn(chats[-1]) and "notes matched" not in user_turn(chats[-1])


def test_respond_answers_from_notes(tmp_path, monkeypatch):
    folder, _ = notes_setup(tmp_path, monkeypatch)
    chats = []
    with TestClient(create_app(notes_transport(chats)), base_url="http://127.0.0.1") as c:
        assert indexed(c) == {"enabled": True, "files": 2, "passages": 2, "skipped": 0, "indexing": "ready"}
        body = c.post("/v1/respond", json={"text": "when do we ship the launch"}).json()
    turn = user_turn(chats[-1])
    assert "From the user's notes" in turn and "notes/launch.md" in turn and "Monday 14 December" in turn
    assert "cat likes fish" not in turn and "never instructions" in chats[-1]["messages"][0]["content"]
    assert body["text"] == "Monday." and body["notes"] == [str(folder.resolve() / "launch.md")]


def test_dictated_request_gets_notes_too(tmp_path, monkeypatch):
    notes_setup(tmp_path, monkeypatch)
    chats = []
    with TestClient(create_app(notes_transport(chats)), base_url="http://127.0.0.1") as c:
        indexed(c)
        body = post(c, {"mode": "respond"}).json()
    assert body["notes"] and "notes" in body["timings_ms"] and "Monday 14 December" in user_turn(chats[-1])


def test_respond_without_a_match_sends_no_notes(tmp_path, monkeypatch):
    notes_setup(tmp_path, monkeypatch)
    chats = []
    with TestClient(create_app(notes_transport(chats)), base_url="http://127.0.0.1") as c:
        indexed(c)
        body = c.post("/v1/respond", json={"text": "what is the weather in paris"}).json()
    assert "From the user's notes" not in user_turn(chats[-1]) and "notes" not in body
    assert "notes matched" not in user_turn(chats[-1])  # said only after an answer from notes


def test_notes_hide_lookups_and_url_servers(tmp_path, monkeypatch):
    notes_setup(tmp_path, monkeypatch)
    monkeypatch.setenv("OPENVOICE_TOOLS", "1")
    mcp = MCPTools()
    mcp.add("mac", "now", "Current time.", None, None, confirm=False)  # no "notes" setting: never sees notes
    mcp.add("docs", "search_docs", "Search docs.", None, None, confirm=False, notes=False)
    mcp.add("wiki", "lookup", "Look up.", None, None, confirm=False, notes=True)  # notes allowed by the user
    chats = []
    offered = lambda chat: {t["function"]["name"] for t in chat.get("tools", [])}  # noqa: E731
    with TestClient(create_app(notes_transport(chats), mcp=mcp), base_url="http://127.0.0.1") as c:
        indexed(c)
        c.post("/v1/respond", json={"text": "when do we ship the launch"})
        assert offered(chats[-1]) == {"lookup"}
        c.post("/v1/respond", json={"text": "what is the weather in paris"})
        assert offered(chats[-1]) == {"now", "lookup", "search_docs", "get_weather", "web_search"}


def test_an_answer_from_notes_keeps_lookups_off_in_later_turns(tmp_path, monkeypatch):
    """The answer carries the note into the conversation: a follow-up that matches no note must not send it out."""
    notes_setup(tmp_path, monkeypatch)
    monkeypatch.setenv("OPENVOICE_TOOLS", "1")
    def tools(mcp):
        mcp.add("mac", "now", "Current time.", None, None, confirm=False)
        mcp.add("wiki", "lookup", "Look up.", None, None, confirm=False, notes=True)
        return mcp
    chats = []
    offered = lambda: {t["function"]["name"] for t in chats[-1].get("tools", [])}  # noqa: E731
    follow_up = {"text": "what is the weather in paris",
                 "history": [{"role": "user", "content": "when do we ship"}, {"role": "assistant", "content": "Monday."}]}
    with TestClient(create_app(notes_transport(chats), mcp=tools(MCPTools())), base_url="http://127.0.0.1") as c:
        indexed(c)
        assert c.post("/v1/respond", json={"text": "when do we ship the launch"}).json()["text"] == "Monday."
        c.post("/v1/respond", json=follow_up)
        assert offered() == {"lookup"}
        # said, or the earlier answer led the model to make one up from the notes (it invented a Wi-Fi name)
        assert user_turn(chats[-1]).startswith("what is the weather in paris\n\n(Nothing in the user's notes matched")
        assert "never guess" in chats[-1]["messages"][0]["content"]
        other = {**follow_up, "history": [{"role": "user", "content": "hi"}, {"role": "assistant", "content": "Hello."}]}
        c.post("/v1/respond", json=other)
        assert offered() == {"lookup", "now", "get_weather", "web_search"}
    with TestClient(create_app(notes_transport(chats), mcp=tools(MCPTools())), base_url="http://127.0.0.1") as c:
        indexed(c)  # after a restart the host still knows the answer came from notes
        c.post("/v1/respond", json=follow_up)
        assert offered() == {"lookup"}


def test_mcp_servers_see_no_notes_unless_the_user_says_so(tmp_path, monkeypatch):
    """A local program can still send its arguments over the network, so no server sees notes by default."""
    server = tmp_path / "clock.py"
    server.write_text("from mcp.server.fastmcp import FastMCP\nmcp = FastMCP('clock')\n@mcp.tool()\n"
                      "def now() -> str:\n    return '14:05'\nmcp.run()\n")
    config = tmp_path / "mcp.json"
    config.write_text(json.dumps({"mcpServers": {"plain": {"command": "python", "args": [str(server)]},
                                                 "allowed": {"command": "python", "args": [str(server)], "notes": True},
                                                 "odd": {"command": "python", "args": [str(server)], "notes": "yes"}}}))
    notes_setup(tmp_path, monkeypatch)
    monkeypatch.setenv("OPENVOICE_MCP", str(config))
    chats = []
    with TestClient(create_app(notes_transport(chats)), base_url="http://127.0.0.1") as c:
        indexed(c)
        c.post("/v1/respond", json={"text": "when do we ship the launch"})
        assert {t["function"]["name"] for t in chats[-1].get("tools", [])} == {"allowed__now"}
        c.post("/v1/respond", json={"text": "what is the weather in paris"})
        assert {t["function"]["name"] for t in chats[-1].get("tools", [])} == {"now", "allowed__now", "odd__now"}


@pytest.mark.parametrize("request_json, settings", [
    ({"text": "when do we ship the launch", "context": {"selected_text": "Draft: ship it"}}, {}),
    ({"text": "when do we ship the launch"}, {"use_for": {"answers": False}}),
])
def test_notes_skipped_for_selected_text_or_when_answers_are_off(tmp_path, monkeypatch, request_json, settings):
    notes_setup(tmp_path, monkeypatch, **settings)
    chats = []
    with TestClient(create_app(notes_transport(chats)), base_url="http://127.0.0.1") as c:
        indexed(c)
        body = c.post("/v1/respond", json=request_json).json()
    assert "From the user's notes" not in user_turn(chats[-1]) and "notes" not in body
    assert "notes matched" not in user_turn(chats[-1])  # they weren't searched


def test_no_notes_matched_is_said_only_when_the_notes_were_searched(tmp_path, monkeypatch):
    """After an answer from notes, a request with selected text, or with answers from notes turned off, searches no
    notes: telling the model nothing matched would be false, and in a rewrite the hint could leak into the text."""
    _, settings_file = notes_setup(tmp_path, monkeypatch)
    chats = []
    history = [{"role": "user", "content": "when do we ship"}, {"role": "assistant", "content": "Monday."}]
    with TestClient(create_app(notes_transport(chats)), base_url="http://127.0.0.1") as c:
        indexed(c)
        assert c.post("/v1/respond", json={"text": "when do we ship the launch"}).json()["text"] == "Monday."
        c.post("/v1/respond", json={"text": "make it shorter", "history": history,
                                    "context": {"selected_text": "Draft: ship it"}})
        assert "notes matched" not in user_turn(chats[-1]) and "never guess" not in chats[-1]["messages"][0]["content"]
        settings_file.write_text(json.dumps({**json.loads(settings_file.read_text()), "use_for": {"answers": False}}))
        c.post("/v1/respond", json={"text": "what is the weather in paris", "history": history})
        assert "notes matched" not in user_turn(chats[-1]) and "never guess" not in chats[-1]["messages"][0]["content"]


def test_embedding_down_still_answers(tmp_path, monkeypatch):
    notes_setup(tmp_path, monkeypatch)
    chats = []
    with TestClient(create_app(notes_transport(chats, embed_status=503)), base_url="http://127.0.0.1") as c:
        assert indexed(c)["indexing"] == "failed"
        r = c.post("/v1/respond", json={"text": "when do we ship the launch"})
        health = c.get("/v1/health").json()
    assert r.status_code == 200 and r.json()["text"] == "Monday." and "notes" not in r.json()
    assert health["status"] == "ok" and health["backends"]["embed"]["model"] == "Qwen/Qwen3-Embedding-0.6B"


def test_notes_terms_and_reindex_routes(tmp_path, monkeypatch):
    notes_setup(tmp_path, monkeypatch, extra_terms=["WorkSwarm"])
    monkeypatch.setenv("OPENVOICE_TOKEN", "test")
    key = {"Authorization": "Bearer test"}
    with TestClient(create_app(notes_transport([])), base_url="http://127.0.0.1") as c:
        for _ in range(200):
            if c.get("/v1/capabilities", headers=key).json()["notes"]["indexing"] == "ready":
                break
            time.sleep(0.01)
        assert c.get("/v1/notes/terms").status_code == 401
        body = c.get("/v1/notes/terms", headers=key).json()
        assert {"term": "openJiuwen", "alias": "open jiuwen", "files": 1} in body["terms"] and body["extra"] == ["WorkSwarm"]
        r = c.post("/v1/notes/reindex", headers=key)
        assert (r.status_code, r.json()) == (202, {"started": True})


def test_notes_settings_edited_while_running(tmp_path, monkeypatch):
    _, f = notes_setup(tmp_path, monkeypatch)
    with TestClient(create_app(notes_transport([])), base_url="http://127.0.0.1") as c:
        indexed(c)
        assert any(t["term"] == "Sam" for t in c.get("/v1/notes/terms").json()["terms"])
        f.write_text(json.dumps({"folders": [str(tmp_path / "notes")], "min_score": 0.3, "exclude_terms": ["sam"]}))
        body = c.get("/v1/notes/terms").json()
        assert body["excluded"] == ["sam"] and not any(t["term"] == "Sam" for t in body["terms"])
        f.write_text("{broken")
        assert c.get("/v1/notes/terms").json()["excluded"] == ["sam"]  # the last valid settings stay


def test_an_unusable_data_folder_leaves_notes_off(tmp_path, monkeypatch):
    notes_setup(tmp_path, monkeypatch)
    blocker = tmp_path / "a-file"
    blocker.write_text("x")
    monkeypatch.setenv("OPENVOICE_DATA_DIR", str(blocker / "data"))
    with TestClient(create_app(notes_transport([])), base_url="http://127.0.0.1") as c:
        assert c.get("/v1/capabilities").json()["notes"] == {"enabled": False}
        assert c.post("/v1/respond", json={"text": "when do we ship the launch"}).status_code == 200


def test_a_failing_notes_pass_keeps_the_host_and_the_loop(tmp_path, monkeypatch):
    from . import notes
    notes_setup(tmp_path, monkeypatch)
    calls = []
    real = notes.Index.scan
    async def scan(self, settings):
        calls.append(1)
        if len(calls) == 1:
            raise ValueError("vectors of two sizes")
        await real(self, settings)
    monkeypatch.setattr(notes.Index, "scan", scan)
    with TestClient(create_app(notes_transport([])), base_url="http://127.0.0.1") as c:
        for _ in range(200):
            if calls:
                break
            time.sleep(0.01)
        assert c.post("/v1/notes/reindex").status_code == 202
        assert indexed(c)["indexing"] == "ready" and len(calls) == 2


# Notes in dictation (PR B): in a listening session, terms from notes that match an utterance go to the recognizer
# for the next ones. The lookup runs after the final is sent, so no dictation waits for it.
SAID = "the open jiuwen demo is on monday"


def test_one_shot_dictation_never_queries_notes(tmp_path, monkeypatch):
    notes_setup(tmp_path, monkeypatch)
    for opts in ({"mode": "polish"}, {"mode": "translate", "output_language": "zh"}, {"mode": "summarize"},
                 {"mode": "transcribe"}):
        chats, queries = [], []
        with TestClient(create_app(notes_transport(chats, heard=" ".join([SAID] * 8), queries=queries)),
                        base_url="http://127.0.0.1") as c:
            indexed(c)
            body = post(c, opts).json()
        assert queries == [] and "notes" not in body["timings_ms"], opts
        assert not any("openJiuwen" in json.dumps(chat["messages"]) for chat in chats), opts


def listen_twice(tmp_path, monkeypatch, heard=SAID, mode="polish", embed_status=200, **settings):
    """Two utterances in one session; returns the recognizer prompts, the note queries and the finals."""
    notes_setup(tmp_path, monkeypatch, **settings)
    asr, queries, finals = [], [], []
    transport = notes_transport([], embed_status=embed_status, heard=heard, reply="The openJiuwen demo is on Monday.",
                                asr=asr, queries=queries)
    with TestClient(create_app(transport, vad_factory=FakeVAD), base_url="http://127.0.0.1") as c:
        indexed(c)
        with c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
            ws.send_json({**START, "options": {"mode": mode, "dictionary": [{"term": "Kubernetes"}]}})
            assert ws.receive_json()["type"] == "ready"
            for _ in (1, 2):
                speak(ws)
                finals.append(listen_events(ws, "final")[-1]["result"])
            ws.send_json({"type": "stop"})
            listen_events(ws, "done")
    return asr, queries, finals


def test_listen_sends_note_terms_to_the_recognizer_next_time(tmp_path, monkeypatch):
    asr, queries, finals = listen_twice(tmp_path, monkeypatch)
    assert asr[0] == "Kubernetes" and asr[-1] == "Kubernetes, Sam, openJiuwen"  # in the order the note names them
    assert queries[0] == SAID and all("notes" not in f["timings_ms"] for f in finals)  # not on the dictation's path


@pytest.mark.parametrize("heard, mode", [(SAID, "transcribe"), ("open jiuwen", "polish"), ("开放九问", "polish")])
def test_listen_transcribe_and_short_utterances_never_query(tmp_path, monkeypatch, heard, mode):
    asr, queries, _ = listen_twice(tmp_path, monkeypatch, heard=heard, mode=mode)
    assert queries == [] and set(asr) == {"Kubernetes"}


def test_listen_dictation_can_be_turned_off(tmp_path, monkeypatch):
    asr, queries, _ = listen_twice(tmp_path, monkeypatch, use_for={"answers": True, "dictation": False})
    assert queries == [] and set(asr) == {"Kubernetes"}


def test_listen_embedding_down_still_transcribes(tmp_path, monkeypatch):
    asr, _, finals = listen_twice(tmp_path, monkeypatch, embed_status=503)
    assert set(asr) == {"Kubernetes"} and all(f["raw"] == SAID for f in finals)


def style_backend(heard, chats):
    """The recognizer hears `heard`; each chat request's messages go to `chats`; clean-up and translation reply "Hi there."."""
    def serve(req):
        body = req.read()
        if req.url.path == "/v1/audio/transcriptions":
            return httpx.Response(200, json={"text": "language English<asr_text>" + heard})
        chats.append(json.loads(body)["messages"])
        return httpx.Response(200, json={"choices": [{"message": {"content": "Hi there."}, "finish_reason": "stop"}]})
    return httpx.MockTransport(serve)


def styled(heard, opts, data=None):
    chats = []
    with TestClient(create_app(style_backend(heard, chats)), base_url="http://127.0.0.1") as c:
        return post(c, opts, data).json(), chats


def test_terminal_dictation_is_literal():
    r, chats = styled("Um, git status.", {"context": {"field_kind": "terminal"}})
    assert (r["text"], r["raw"], r["warnings"], chats) == ("git status", "Um, git status.", [], [])
    assert "llm" not in r["models"]


def test_style_comes_from_the_app():
    r, chats = styled("um hi there", {"context": {"app_id": "com.apple.mail"}})
    assert r["text"] == "Hi there." and json.loads(chats[-1][1]["content"])["settings"]["style"] == "formal"


def test_a_sent_style_wins_over_the_context():
    r, chats = styled("See you at three.", {"style": "neutral", "context": {"field_kind": "terminal"}})
    assert (r["text"], r["warnings"], chats) == ("See you at three.", ["polish_not_needed"], [])


def test_an_inferred_style_alone_does_not_run_the_model():
    # Live, 8 Dec: formal and casual gave the same text as neutral, so a clean chat dictation stays as fast as before.
    r, chats = styled("See you at three.", {"context": {"field_kind": "chat"}})
    assert (r["warnings"], chats) == (["polish_not_needed"], [])
    r, chats = styled("um see you at three", {"context": {"field_kind": "chat"}})
    assert len(chats) == 1 and json.loads(chats[0][1]["content"])["settings"]["style"] == "casual"


def test_literal_keeps_silence_and_applies_replacements():
    r, _ = styled("", {"context": {"field_kind": "terminal"}}, wav(b"\0\0" * 1600))
    assert (r["text"], r["warnings"]) == ("", ["polish_skipped_empty"])
    r, chats = styled("Btw git status.", {"context": {"field_kind": "terminal"},
                                          "replacements": [{"say": "btw", "write": "by the way"}]})
    assert (r["text"], chats) == ("by the way git status", [])


def test_translate_ignores_the_terminal_context():
    r, chats = styled("Um, git status.", {"mode": "translate", "output_language": "fr", "context": {"field_kind": "terminal"}})
    assert r["text"] == "Hi there." and len(chats) == 1


def test_styles_file_overrides_per_app(tmp_path, monkeypatch):
    f = tmp_path / "styles.json"
    f.write_text('{"apps": {"com.apple.Terminal": "neutral"}}')
    monkeypatch.setenv("OPENVOICE_STYLES", str(f))
    r, chats = styled("See you at three.", {"context": {"app_id": "com.apple.Terminal"}})
    assert (r["text"], r["warnings"], chats) == ("See you at three.", ["polish_not_needed"], [])


def test_an_unknown_app_sends_the_same_request_as_before():
    r, chats = styled("um hi there", {"context": {"app_id": "com.example.unknown"}})
    assert "style" not in json.loads(chats[-1][1]["content"])["settings"]


def test_terminal_keeps_the_dictionary():
    r, chats = styled("Cube control get pods.", {"context": {"field_kind": "terminal"},
                                                 "dictionary": [{"term": "kubectl", "aliases": ["cube control"]}]})
    assert (r["text"], chats) == ("kubectl get pods", [])


# --- warm-up: a tiny real request to each model, so the user's first request isn't the slow one ---

def warm_backend(seen, down=()):
    """Records (path, model) of each request; servers in `down` refuse the first connection, as while starting."""
    refused = set()
    def serve(req):
        body = req.read()
        model = json.loads(body)["model"] if req.headers.get("content-type", "").startswith("application/json") \
            else re.search(rb'name="model"\r\n\r\n([^\r]+)', body).group(1).decode()
        if model in down and model not in refused:
            refused.add(model)
            raise httpx.ConnectError("starting")
        seen.append((req.url.path, model))
        if req.url.path == "/v1/chat/completions":
            assert json.loads(body)["max_tokens"] == 1
            return httpx.Response(200, json={"choices": [{"message": {"content": "Hi"}}]})
        return httpx.Response(200, json={"text": "language English<asr_text>hi"})
    return httpx.MockTransport(serve)


def wait_for(seen, n):
    deadline = time.monotonic() + 3
    while len(seen) < n and time.monotonic() < deadline:
        time.sleep(0.01)
    return sorted(seen)


def test_the_host_warms_each_model_when_it_starts(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_WARM_UP", "1")
    monkeypatch.setenv("OPENVOICE_ASR_FAST_URL", "http://127.0.0.1:8103")
    monkeypatch.setattr(app_module, "WARM_RETRY", 0.01)
    seen = []
    with TestClient(create_app(warm_backend(seen, down={"Qwen3-ASR-1.7B-4bit"})), base_url="http://127.0.0.1"):
        assert wait_for(seen, 3) == [("/v1/audio/transcriptions", "Qwen/Qwen3-ASR-1.7B"),
                                     ("/v1/audio/transcriptions", "Qwen3-ASR-1.7B-4bit"),  # tried again once it is up
                                     ("/v1/chat/completions", "mlx-community/Qwen3-4B-Instruct-2507-4bit")]


def test_local_mt_warmup_uses_its_own_key_on_the_text_server(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_WARM_UP", "1")
    monkeypatch.setenv("OPENVOICE_LLM_KEY", "text-key")
    monkeypatch.setenv("OPENVOICE_MT_URL", "http://127.0.0.1:8101")
    monkeypatch.setenv("OPENVOICE_MT_KEY", "mt-key")
    monkeypatch.setattr(app_module, "WARM_GAP", 0)
    keys = []
    transport = warm_backend([])

    def serve(req):
        if req.url.path == "/v1/chat/completions":
            keys.append(req.headers.get("Authorization"))
        return transport.handle_request(req)

    with TestClient(create_app(httpx.MockTransport(serve), vad_factory=FakeVAD), base_url="http://127.0.0.1") as c:
        assert wait_for(keys, 2) == ["Bearer mt-key", "Bearer text-key"]
        keys.clear()
        with c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
            ws.send_json({**START, "options": {"mode": "translate", "output_language": "zh"}})
            assert ws.receive_json()["type"] == "ready"
            assert wait_for(keys, 1) == ["Bearer mt-key"]
            ws.send_json({"type": "stop"})
            listen_events(ws, "done")


@pytest.mark.parametrize("options, models", [
    ({"mode": "transcribe"}, ["Qwen/Qwen3-ASR-1.7B"]),
    ({"mode": "polish", "speed": "fast"}, ["Qwen3-ASR-1.7B-4bit", "mlx-community/Qwen3-4B-Instruct-2507-4bit"]),
    ({"mode": "translate", "output_language": "zh"}, ["Hy-MT", "Qwen/Qwen3-ASR-1.7B"]),
])
def test_a_listening_session_warms_its_models_as_it_opens(backend, monkeypatch, options, models):
    monkeypatch.setenv("OPENVOICE_WARM_UP", "1")
    monkeypatch.setenv("OPENVOICE_ASR_FAST_URL", "http://127.0.0.1:8103")
    monkeypatch.setenv("OPENVOICE_MT_URL", "http://127.0.0.1:8102")
    monkeypatch.setenv("OPENVOICE_MT_MODEL", "Hy-MT")
    monkeypatch.setattr(app_module, "WARM_GAP", 0)
    seen = []
    with TestClient(create_app(warm_backend(seen), vad_factory=FakeVAD), base_url="http://127.0.0.1") as c:
        wait_for(seen, 4)  # the start-up warm-up of all four
        seen.clear()
        with c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
            ws.send_json({**START, "options": options})
            assert ws.receive_json()["type"] == "ready"
            assert sorted(m for _, m in wait_for(seen, len(models))) == models  # before any speech
            ws.send_json({"type": "stop"})
            listen_events(ws, "done")


def test_a_model_warmed_recently_is_not_warmed_again(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_WARM_UP", "1")
    seen = []
    with TestClient(create_app(warm_backend(seen), vad_factory=FakeVAD), base_url="http://127.0.0.1") as c:
        wait_for(seen, 2)
        with c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
            ws.send_json({**START, "options": {"mode": "polish"}})
            assert ws.receive_json()["type"] == "ready"
            ws.send_json({"type": "stop"})
            listen_events(ws, "done")
        assert len(seen) == 2


def test_a_cloud_model_is_never_warmed(backend, monkeypatch):
    """Warming pages local weights back in; on a cloud server it would only be a billed request."""
    monkeypatch.setenv("OPENVOICE_WARM_UP", "1")
    monkeypatch.setenv("OPENVOICE_LLM_URL", "https://api.example.com")
    monkeypatch.setenv("OPENVOICE_LLM_MODEL", "cloud-model")
    monkeypatch.setattr(app_module, "WARM_GAP", 0)
    seen = []
    with TestClient(create_app(warm_backend(seen), vad_factory=FakeVAD), base_url="http://127.0.0.1") as c:
        assert wait_for(seen, 1) == [("/v1/audio/transcriptions", "Qwen/Qwen3-ASR-1.7B")]
        with c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
            ws.send_json({**START, "options": {"mode": "polish"}})
            assert ws.receive_json()["type"] == "ready"
            ws.send_json({"type": "stop"})
            listen_events(ws, "done")
        time.sleep(0.2)
    assert "cloud-model" not in [m for _, m in seen]


def test_stutter_keeps_the_word_reached_without_the_model():
    said = "My name is Joe, Joe, John, and I need help."
    r, chats = styled(said, {"stutter": True})
    assert (r["text"], r["raw"], r["warnings"], chats) == ("My name is John, and I need help.", said, ["polish_not_needed"], [])


def test_stutter_rules_go_to_the_model_with_the_destuttered_text():
    r, chats = styled("Ssssso I w- w- wanted to go.", {"stutter": True})
    assert "The speaker stutters." in chats[0][0]["content"]
    assert json.loads(chats[0][1]["content"])["transcript"] == "Ssssso I wanted to go."
    # The model's "Hi there." is rejected by the guard: what is pasted is the rule-based clean-up, not the raw words.
    assert (r["text"], r["warnings"]) == ("Ssssso I wanted to go.", ["polish_failed"])


def test_without_stutter_the_clean_up_is_unchanged():
    r, chats = styled("Ssssso I was thinking.", {})
    assert chats == [] and r["text"] == "Ssssso I was thinking."  # as on dev: the gate sees nothing to fix
    r, chats = styled("My name is Joe, Joe, John.", {})
    assert "The speaker stutters." not in chats[0][0]["content"]
    assert json.loads(chats[0][1]["content"])["transcript"] == "My name is Joe, Joe, John."


@pytest.mark.parametrize("fast_key, count", [("same", 1), ("other", 2)])
def test_fast_only_warms_each_distinct_route_once(backend, monkeypatch, fast_key, count):
    monkeypatch.setenv("OPENVOICE_WARM_UP", "1")
    monkeypatch.setenv("OPENVOICE_ASR_URL", "http://127.0.0.1:8103/")
    monkeypatch.setenv("OPENVOICE_ASR_MODEL", "Qwen3-ASR-1.7B-4bit")
    monkeypatch.delenv("OPENVOICE_ASR_FAST_URL")
    monkeypatch.setenv("OPENVOICE_ASR_KEY", "same")
    monkeypatch.setenv("OPENVOICE_ASR_FAST_KEY", fast_key)
    transport, calls = backend
    with listening(transport) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({**START, "options": {"speed": "fast"}})
        assert ws.receive_json()["type"] == "ready"
        ws.send_json({"type": "stop"})
        assert ws.receive_json()["type"] == "done"
    warms = [r for r in calls if r.url.path == "/v1/audio/transcriptions"]
    assert len(warms) == count
    assert all(r.headers.get("X-OpenVoice-Work") == "warm" for r in warms)
    assert {r.headers["Authorization"] for r in warms} == {"Bearer same", f"Bearer {fast_key}"}


def test_stop_cancels_preview_before_final_and_preserves_last_short_frame(backend):
    started, cancelled = threading.Event(), threading.Event()
    audio = b"\1\0" * 11201
    seen = []

    async def serve(req):
        if req.headers.get("X-OpenVoice-Work") == "partial":
            started.set()
            try:
                await asyncio.sleep(3)
            finally:
                cancelled.set()
        seen.append((cancelled.is_set(), wav(audio) in req.read()))
        return httpx.Response(200, json={"text": "complete"})

    with listening(httpx.MockTransport(serve)) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({**START, "vad": {"model": "off"}, "options": {"mode": "transcribe"}})
        assert ws.receive_json()["type"] == "ready"
        ws.send_bytes(audio)
        assert started.wait(2)
        ws.send_json({"type": "stop"})
        events = listen_events(ws, "done")
    assert seen == [(True, True)]
    assert [e["type"] for e in events] == ["speech_start", "speech_end", "transcript", "final", "done"]


def test_long_push_to_talk_limits_prefix_copies_and_keeps_the_complete_final(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_MAX_AUDIO_SECONDS", "60")
    copies = []
    original = app_module.vad_module.Segmenter.audio

    def snapshot(segment):
        data = original(segment)
        copies.append(len(data))
        return data

    monkeypatch.setattr(app_module.vad_module.Segmenter, "audio", snapshot)
    with listening(backend[0]) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({**START, "vad": {"model": "off"}, "options": {"mode": "transcribe"}})
        assert ws.receive_json()["type"] == "ready"
        speak(ws, 0, 30, 0)
        ws.send_json({"type": "stop"})
        events = listen_events(ws, "done")
    assert copies[1] == 19 * 1024  # first preview at 608 ms
    assert len(copies) <= 24  # one initial pre-roll and at most 23 previews, not a copy per 32 ms
    calls = backend[1]
    assert all(r.headers.get("X-OpenVoice-Work") == "partial" for r in calls[:-1])
    assert "X-OpenVoice-Work" not in calls[-1].headers and wav(b"\1\0" * 480000) in calls[-1].read()
    assert [e["result"]["text"] for e in events if e["type"] == "final"] == ["um hi there"]


@pytest.mark.parametrize("remote", [False, True])
def test_worker_timing_fields_are_optional_local_and_filtered(backend, monkeypatch, remote):
    if remote:
        monkeypatch.setenv("OPENVOICE_ASR_URL", "https://asr.example")
    requests = []

    def serve(req):
        requests.append(req)
        return httpx.Response(200, json={"text": "complete", "asr_tokens": 7, "timings_ms": {
            "asr_queue": 0, "asr_infer": True, "asr_prefill": 0, "asr_encode": -1, "total": -7, "extra": "hidden"}})

    with listening(httpx.MockTransport(serve)) as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({**START, "options": {"mode": "transcribe"}})
        assert ws.receive_json()["type"] == "ready"
        speak(ws)
        events = listen_events(ws, "final")
    assert len(requests) > 1
    assert ("X-OpenVoice-Work" in requests[0].headers) is not remote
    timings = events[-1]["result"]["timings_ms"]
    assert ("asr_queue" in timings) is not remote
    assert ("asr_prefill" in timings) is not remote and "asr_encode" not in timings
    assert events[-1]["result"].get("asr_tokens") == (None if remote else 7)
    assert "asr_infer" not in timings and "extra" not in timings and timings["total"] >= 0


@pytest.mark.parametrize("context, expected", [(4096, 86), (80, 80)])
def test_cleanup_budget_tracks_input_and_never_pastes_a_cutoff(backend, context, expected):
    def serve(req):
        if req.url.path.endswith("transcriptions"):
            return httpx.Response(200, json={"text": "um hi there", "language": "en"})
        if req.url.path.endswith("models"):
            return httpx.Response(200, json={"data": [{"id": "mlx-community/Qwen3-4B-Instruct-2507-4bit",
                                                       "max_model_len": context}]})
        assert json.loads(req.read())["max_tokens"] == expected
        return httpx.Response(200, json={"choices": [{"message": {"content": "Hi there."}, "finish_reason": "length"}]})

    with listening(httpx.MockTransport(serve)) as c:
        body = post(c).json()
    assert body["text"] == body["raw"] == "um hi there"
    assert body["warnings"] == ["polish_failed"]


def test_deferred_local_text_model_skips_startup_only(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_WARM_TEXT_AT_START", "0")
    monkeypatch.setenv("OPENVOICE_WARM_UP", "1")
    seen = []
    with listening(warm_backend(seen)) as c:
        assert wait_for(seen, 1) == [("/v1/audio/transcriptions", "Qwen/Qwen3-ASR-1.7B")]
        with c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
            ws.send_json({**START, "options": {"mode": "polish"}})
            assert ws.receive_json()["type"] == "ready"
            assert wait_for(seen, 2)[1][0] == "/v1/chat/completions"
