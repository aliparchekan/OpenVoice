import json

import httpx
import pytest
from fastapi.testclient import TestClient

from .app import create_app, wav


def sse_chat(content="", tool_calls=None):
    """A streamed chat completion as vLLM sends it: content in pieces, then any tool calls, then [DONE]."""
    chunks = [{"content": piece} for piece in (content.split(" ") if content else [])]
    chunks = [{"content": c["content"] + (" " if i < len(chunks) - 1 else "")} for i, c in enumerate(chunks)]
    chunks += [{"tool_calls": [dict(index=i, id=t["id"], function=t["function"])]} for i, t in enumerate(tool_calls or [])]
    body = "".join(f"data: {json.dumps({'choices': [{'delta': d}]})}\n\n" for d in chunks) + "data: [DONE]\n\n"
    return httpx.Response(200, text=body, headers={"content-type": "text/event-stream"})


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
            return httpx.Response(200, json={"text": "language English<asr_text>um hi there"})
        assert req.url.path == "/v1/chat/completions"
        if b"fail-polish" in body:
            return httpx.Response(200, json={"choices": []})
        if json.loads(body).get("stream"):
            return sse_chat("Hi there.")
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
        assert (result["text"], result["raw"], result["language"]) == ("Hi there.", "um hi there", "en")
        assert result["warnings"] == []
        asr, llm = backend[1][-2:]
        assert b"OpenVoice" in asr.content and b"Notes" in llm.content and b"open voice" in llm.content
        assert post(c, opts, b"").json() == result
        assert len(backend[1]) == 4
        assert post(c, {"mode": "transcribe"}).json()["text"] == "um hi there"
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
            busy = c.post("/v1/dictate?stream=true", files={"audio": ("clip.wav", wav(b"\1\0"*1600))})
            assert busy.status_code == 429  # refused before the upload is decoded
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
    raw = "Um, what's your major and your hobbies?"  # a filler, so the model is called and the guard is tested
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


# --- translate (stage 1) ---

def test_dictate_translate_returns_translation_and_keeps_source(backend):
    with connect(backend) as c:
        r = post(c, {"mode": "translate", "output_language": "zh"})
    assert r.status_code == 200
    body = r.json()
    assert body["raw"] == "um hi there" and body["text"] == "Hi there." and body["models"]["mt"]
    assert "translate" in body["timings_ms"] and body["warnings"] == []
    prompt = json.loads(backend[1][-1].read())["messages"][0]["content"]
    assert "into Simplified Chinese" in prompt and prompt.endswith(":hi there")  # fillers dropped first


def test_translate_clean_up_can_be_turned_off(backend):
    with connect(backend) as c:
        assert post(c, {"mode": "translate", "output_language": "zh", "clean_up": False}).status_code == 200
    assert json.loads(backend[1][-1].read())["messages"][0]["content"].endswith(":um hi there")


def test_translate_needs_supported_language_and_only_in_translate_mode(backend):
    with connect(backend) as c:
        assert post(c, {"mode": "translate"}).json()["error"]["code"] == "unsupported_option"
        assert post(c, {"mode": "translate", "output_language": "xx"}).json()["error"]["code"] == "unsupported_option"
        assert post(c, {"mode": "polish", "output_language": "en"}).json()["error"]["code"] == "unsupported_option"


def test_translate_failure_keeps_the_transcript(backend):
    with connect(backend) as c:
        r = post(c, {"mode": "translate", "output_language": "en", "dictionary": [{"term": "fail-polish"}]})
    assert r.json()["text"] == "um hi there" and "translate_failed" in r.json()["warnings"]


def test_translate_text_endpoint(backend):
    with connect(backend) as c:
        _translate_text_checks(c, backend)


def _translate_text_checks(c, backend):
    r = c.post("/v1/translate", json={"text": "你好", "output_language": "en", "dictionary": [{"term": "WorkSwarm"}]})
    assert r.status_code == 200 and r.json()["text"] == "Hi there." and r.json()["source"] == "你好"
    assert "WorkSwarm translates to WorkSwarm" in json.loads(backend[1][-1].read())["messages"][0]["content"]
    assert c.post("/v1/translate", json={"text": "x", "output_language": "xx"}).status_code == 400
    assert c.post("/v1/translate", json={"text": "fail-polish", "output_language": "en"}).json()["error"]["code"] == "mt_failed"
    assert "translate" in c.get("/v1/capabilities").json()["modes"]



def test_demo_page_served_on_loopback(backend):
    with connect(backend) as c:
        r = c.get("/demo")
        assert r.status_code == 200 and "OpenVoice host demo" in r.text


# --- clean-up gate: skip the model when the transcript has nothing to fix (T17) ---

def test_needs_polish_gate():
    from .options import Options
    from .prompts import needs_polish
    o = Options()
    assert not needs_polish("What's your major and your hobbies?", o)
    assert not needs_polish("我想做 robotics 相关的事情。", o)
    for raw in ["Um. Actually, I found a job.", "I I think so", "And I don't, I don't do it.", "呃，更具有一点。",
                "我们专业专业课", "我这个，我这个车", "那个你们那个专业的", "就是很多人"]:
        assert needs_polish(raw, o), raw
    assert needs_polish("clean text", Options(style="formal"))
    assert needs_polish("call work swarm now", Options(dictionary=[{"term": "WorkSwarm", "aliases": ["work swarm"]}]))


def test_clean_transcript_skips_the_model(backend, monkeypatch):
    def serve(req):
        if req.url.path == "/v1/audio/transcriptions":
            return httpx.Response(200, json={"text": "language English<asr_text>See you at three."})
        raise AssertionError("the clean-up model must not be called")
    with TestClient(create_app(httpx.MockTransport(serve)), base_url="http://127.0.0.1") as c:
        body = post(c).json()
    assert body["text"] == body["raw"] == "See you at three." and body["warnings"] == ["polish_not_needed"]



# --- speed switch: accurate (default) or fast speech model (T17) ---

def test_speed_switch_picks_the_fast_model(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_ASR_FAST_URL", "http://fast")
    with connect(backend) as c:
        assert c.get("/v1/capabilities").json()["speeds"] == ["accurate", "fast"]
        body = post(c, {"speed": "fast", "mode": "transcribe"}).json()
        asr_calls = [r for r in backend[1] if r.url.path.endswith("transcriptions")]
        assert asr_calls[-1].url.host == "fast" and body["models"]["asr"] == "Qwen3-ASR-1.7B-4bit"
        post(c, {"mode": "transcribe"})
        assert [r for r in backend[1] if r.url.path.endswith("transcriptions")][-1].url.host == "127.0.0.1"


def test_fast_without_a_fast_model_is_rejected(backend):
    with connect(backend) as c:
        assert c.get("/v1/capabilities").json()["speeds"] == ["accurate"]
        assert post(c, {"speed": "fast"}).json()["error"]["code"] == "unsupported_option"


# --- respond mode: answers and rewrites, with tools (T18) ---

def test_respond_calls_a_tool_then_answers(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_TOOLS", "1")
    seen = []
    def serve(req):
        body = req.read()
        if req.url.path == "/v1/audio/transcriptions":
            return httpx.Response(200, json={"text": "language English<asr_text>How's the weather in Toronto? Answer in Chinese."})
        if req.url.host == "wttr.in":
            return httpx.Response(200, json={"current_condition": [{"weatherDesc": [{"value": "Sunny"}], "temp_C": "5",
                "FeelsLikeC": "2", "humidity": "60", "windspeedKmph": "10"}], "weather": [{"mintempC": "1", "maxtempC": "7"}],
                "nearest_area": [{"areaName": [{"value": "Toronto"}]}]})
        msgs = json.loads(body)["messages"]
        seen.append(msgs)
        if msgs[-1]["role"] == "user":
            return sse_chat(tool_calls=[{"id": "c1", "function": {"name": "get_weather", "arguments": "{\"location\": \"Toronto\"}"}}])
        assert msgs[-1]["role"] == "tool" and "Sunny, 5°C" in msgs[-1]["content"]
        return sse_chat("多伦多现在晴，5°C。")
    with TestClient(create_app(httpx.MockTransport(serve)), base_url="http://127.0.0.1") as c:
        body = post(c, {"mode": "respond"}).json()
    assert body["text"] == "多伦多现在晴，5°C。" and body["raw"].startswith("How's the weather")
    assert body["tool_calls"][0]["name"] == "get_weather" and body["tool_calls"][0]["arguments"] == {"location": "Toronto"}
    assert "respond" in body["timings_ms"] and "Selected text" not in seen[0][1]["content"]


def test_respond_uses_selected_text_and_reply_language(backend):
    with connect(backend) as c:
        r = post(c, {"mode": "respond", "output_language": "zh", "context": {"selected_text": "See you at 3."}})
    assert r.status_code == 200 and r.json()["text"] == "Hi there."
    sent = json.loads(backend[1][-1].read())["messages"]
    assert "Simplified Chinese" in sent[0]["content"] and "Selected text:\nSee you at 3." in sent[1]["content"]


def test_respond_failure_keeps_the_transcript(backend):
    with connect(backend) as c:
        body = post(c, {"mode": "respond", "context": {"selected_text": "fail-polish"}}).json()
    assert body["raw"] and body["text"] == "" and "respond_failed" in body["warnings"]


def test_web_search_reads_wikipedia_summaries():
    import asyncio
    from . import tools
    def serve(req):
        assert req.url.host == "en.wikipedia.org" and req.url.params["gsrsearch"] == "F1 champion"
        return httpx.Response(200, json={"query": {"pages": {"2": {"index": 2, "title": "B", "extract": "second"},
                                                             "1": {"index": 1, "title": "A", "extract": "first"}}}})
    async def go():
        async with httpx.AsyncClient(transport=httpx.MockTransport(serve)) as client:
            return await tools.run(client, "web_search", {"query": "F1 champion"})
    assert asyncio.run(go()) == "A: first\n\nB: second"



# --- streaming answers and follow-ups (T19) ---

def events(response):
    """Parse a server-sent-event body into [(event, data)]."""
    out = []
    for block in response.text.strip().split("\n\n"):
        lines = dict(line.split(": ", 1) for line in block.splitlines())
        out.append((lines["event"], json.loads(lines["data"])))
    return out


def test_respond_streams_transcript_then_answer_pieces(backend):
    with connect(backend) as c:
        r = c.post("/v1/dictate?stream=1", files={"audio": ("a.wav", wav(b"\1\0" * 1600))},
                   data={"options": json.dumps({"mode": "respond"})})
    assert r.headers["content-type"].startswith("text/event-stream")
    ev = events(r)
    assert ev[0] == ("transcript", {"raw": "um hi there", "language": "en"})
    assert [d["text"] for k, d in ev if k == "delta"] == ["Hi ", "there."]
    assert ev[-1][0] == "final" and ev[-1][1]["text"] == "Hi there."


def test_streamed_tool_call_is_announced_then_answered(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_TOOLS", "1")
    def serve(req):
        body = req.read()
        if req.url.host == "wttr.in":
            return httpx.Response(200, json={"current_condition": [{"weatherDesc": [{"value": "Rain"}], "temp_C": "3",
                "FeelsLikeC": "0", "humidity": "90", "windspeedKmph": "20"}], "weather": [{"mintempC": "1", "maxtempC": "4"}]})
        msgs = json.loads(body)["messages"]
        if msgs[-1]["role"] == "user":
            return sse_chat(tool_calls=[{"id": "c1", "function": {"name": "get_weather", "arguments": "{\"location\": \"Oslo\"}"}}])
        return sse_chat("Rainy, 3°C.")
    with TestClient(create_app(httpx.MockTransport(serve)), base_url="http://127.0.0.1") as c:
        ev = events(c.post("/v1/respond?stream=1", json={"text": "weather in Oslo?"}))
    kinds = [k for k, _ in ev]
    assert kinds[0] == "tool" and kinds[-1] == "final" and set(kinds[1:-1]) == {"delta"}
    assert "".join(d["text"] for k, d in ev if k == "delta") == "Rainy, 3°C."
    assert ev[0][1] == {"name": "get_weather", "arguments": {"location": "Oslo"}}
    assert ev[-1][1]["text"] == "Rainy, 3°C." and ev[-1][1]["tool_calls"][0]["name"] == "get_weather"


def test_follow_up_sends_the_conversation(backend):
    history = [{"role": "user", "content": "Write a note saying I'm late."}, {"role": "assistant", "content": "I'm running late."}]
    with connect(backend) as c:
        r = c.post("/v1/respond", json={"text": "Now in Chinese.", "history": history})
    assert r.status_code == 200 and r.json()["text"] == "Hi there."
    sent = json.loads(backend[1][-1].read())["messages"]
    assert [m["role"] for m in sent] == ["system", "user", "assistant", "user"] and sent[-1]["content"] == "Now in Chinese."
    with connect(backend) as c:
        assert c.post("/v1/respond", json={"text": "x", "history": [{"role": "tool", "content": "y"}]}).status_code == 400



def test_tools_are_off_unless_opted_in(backend):
    with connect(backend) as c:
        assert c.get("/v1/capabilities").json()["tools"] == {"enabled": False, "mcp": []}
        post(c, {"mode": "respond"})
    sent = json.loads([r for r in backend[1] if r.url.path == "/v1/chat/completions"][-1].read())
    assert "tools" not in sent  # nothing can leave the device without OPENVOICE_TOOLS=1


# --- listening sessions: VAD, partials, follow-ups (hands-free) ---

from .vad import CHUNK_BYTES, Segmenter, SileroVAD


def test_segmenter_finds_an_utterance_with_pre_roll():
    seg, quiet, loud = Segmenter(end_chunks=4), b"\0" * CHUNK_BYTES, b"\1\0" * (CHUNK_BYTES // 2)
    events = [seg.feed(quiet, 0.0) for _ in range(10)]
    events += [seg.feed(loud, 0.9) for _ in range(8)]
    events += [seg.feed(quiet, 0.1) for _ in range(4)]
    kinds = [e[0] for e in events if e]
    assert kinds == ["start", "end"]
    audio = [e for e in events if e and e[0] == "end"][0][1]
    assert len(audio) == (8 + 5 + 4) * CHUNK_BYTES  # pre-roll (5 quiet + 3 loud) + 5 loud + 4 quiet


def test_segmenter_drops_blips_and_flushes_at_stop():
    seg = Segmenter(end_chunks=3)
    assert [seg.feed(b"x" * CHUNK_BYTES, p) for p in (0.9, 0.9, 0.9)][-1] == ("start", None)
    assert [seg.feed(b"x" * CHUNK_BYTES, 0.0) for _ in range(3)][-1] == ("drop", None)  # 3 chunks < 192 ms of speech
    for p in [0.9] * 10:
        seg.feed(b"y" * CHUNK_BYTES, p)
    assert seg.flush()[0] == "end" and not seg.active


def test_silero_ignores_noise():
    import numpy as np
    vad, seg = SileroVAD(), Segmenter()
    noise = np.random.default_rng(0).normal(0, 3000, 16000 * 2).astype("<i2").tobytes()
    events = [seg.feed(noise[i:i + CHUNK_BYTES], vad(noise[i:i + CHUNK_BYTES])) for i in range(0, len(noise), CHUNK_BYTES)]
    assert not any(events)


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


@pytest.mark.parametrize("start_fields", [{}, {"speakers": False}])
def test_listen_session_transcribes_each_utterance(backend, start_fields):
    def unused_speakers():
        pytest.fail("Speaker labelling needs an explicit opt-in")

    app = create_app(backend[0], vad_factory=FakeVAD, speaker_factory=unused_speakers)
    with TestClient(app, base_url="http://127.0.0.1") as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({"type": "start", "options": {"mode": "polish"}, **start_fields,
                      "audio": {"encoding": "pcm_s16le", "sample_rate": 16000, "channels": 1}})
        assert ws.receive_json()["type"] == "ready"
        speak(ws)
        events = listen_events(ws, "final")
        kinds = [e["type"] for e in events]
        assert all("speaker" not in e for e in events)
        assert kinds[0] == "speech_start" and "speech_end" in kinds and "transcript" in kinds
        assert events[-1]["utterance"] == 1 and events[-1]["result"]["text"] == "Hi there."
        ws.send_text(json.dumps({"type": "stop"}))
        assert listen_events(ws, "done")[-1]["type"] == "done"


@pytest.mark.parametrize("enrolled", [False, True])
def test_listen_labels_two_voices(backend, tmp_path, monkeypatch, enrolled):
    import numpy as np
    from . import speakers

    monkeypatch.delenv("OPENVOICE_SPEAKERS", raising=False)
    if enrolled:
        store = tmp_path / "speakers.json"
        store.write_text(json.dumps({"model": speakers.MODEL_ID, "voices": {"Ali": [1., 0.]}}))
        monkeypatch.setenv("OPENVOICE_SPEAKERS", str(store))

    def embed(pcm):
        return np.array([1., 0.] if max(pcm) == 1 else [0., 1.])

    app = create_app(backend[0], vad_factory=FakeVAD, speaker_factory=lambda: speakers.SpeakerSession(embed))
    with TestClient(app, base_url="http://127.0.0.1") as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        assert c.get("/v1/capabilities").json()["listen"]["speakers"] is True
        ws.send_json({"type": "start", "options": {"mode": "transcribe"}, "speakers": True,
                      "audio": {"encoding": "pcm_s16le", "sample_rate": 16000, "channels": 1}})
        assert ws.receive_json()["type"] == "ready"
        labels = []
        for voice in (b"\1\0", b"\2\0", b"\1\0"):
            speak(ws, voice=voice)
            events = listen_events(ws, "final")
            label = events[-1]["speaker"]
            assert next(e for e in events if e["type"] == "transcript")["speaker"] == label
            assert isinstance(label["score"], (float, int))
            labels.append(label)
        assert labels[0]["id"] == labels[2]["id"] != labels[1]["id"]
        assert labels[0].get("name") == ("Ali" if enrolled else None)
        assert "name" not in labels[1]
        if not enrolled:
            assert [label["id"] for label in labels] == ["S1", "S2", "S1"]


def enrol_app(backend, tmp_path, monkeypatch):
    import numpy as np
    from . import speakers

    monkeypatch.setenv("OPENVOICE_SPEAKERS", str(tmp_path / "voices" / "speakers.json"))
    def embed(pcm):
        return np.array([1., 0.] if max(pcm) == 1 else [0., 1.])
    return create_app(backend[0], vad_factory=FakeVAD, speaker_embedder=embed,
                      speaker_factory=lambda: speakers.SpeakerSession(embed))


def enrol(c, name="Ali", consent="true", seconds=11, voice=b"\1\0"):
    pcm = b"\0\0" * 16000 + voice * 16000 * seconds + b"\0\0" * 16000  # silence is dropped before embedding
    return c.post("/v1/speakers", data=dict(name=name, consent=consent), files={"audio": ("a.wav", wav(pcm), "audio/wav")})


def test_enrol_list_label_delete(backend, tmp_path, monkeypatch):
    from . import speakers

    app = enrol_app(backend, tmp_path, monkeypatch)
    with TestClient(app, base_url="http://127.0.0.1") as c:
        assert enrol(c, name="  Ali ").json() == {"id": "Ali", "name": "Ali"}
        assert enrol(c, name="Ali").status_code == 200  # re-enrolling replaces
        store = tmp_path / "voices" / "speakers.json"
        assert store.stat().st_mode & 0o777 == 0o600 and store.parent.stat().st_mode & 0o777 == 0o700
        listed = c.get("/v1/speakers").json()
        assert listed == {"model": speakers.MODEL_ID, "speakers": [{"id": "Ali", "name": "Ali"}]}  # never vectors
        with c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
            ws.send_json({"type": "start", "options": {"mode": "transcribe"}, "speakers": True,
                          "audio": {"encoding": "pcm_s16le", "sample_rate": 16000, "channels": 1}})
            assert ws.receive_json()["type"] == "ready"
            speak(ws, voice=b"\1\0")
            assert listen_events(ws, "final")[-1]["speaker"]["name"] == "Ali"
        assert c.delete("/v1/speakers/Ali").json() == {"id": "Ali", "deleted": True}
        assert c.get("/v1/speakers").json()["speakers"] == []
        assert c.delete("/v1/speakers/Ali").status_code == 404
        assert enrol(c, name="Ali/Work").status_code == 200  # a "/" in the name must not make it undeletable
        assert c.delete("/v1/speakers/Ali%2FWork").json() == {"id": "Ali/Work", "deleted": True}
        assert c.get("/v1/speakers").json()["speakers"] == []


@pytest.mark.parametrize("kwargs,code", [
    (dict(consent="false"), "bad_request"), (dict(name=" "), "bad_request"), (dict(name="A\nB"), "bad_request"),
    (dict(name="x" * 65), "bad_request"), (dict(seconds=5), "too_little_speech")])
def test_enrol_refuses(backend, tmp_path, monkeypatch, kwargs, code):
    with TestClient(enrol_app(backend, tmp_path, monkeypatch), base_url="http://127.0.0.1") as c:
        r = enrol(c, **kwargs)
        assert (r.status_code, r.json()["error"]["code"]) == (400, code)
        assert not (tmp_path / "voices" / "speakers.json").exists()


def test_store_of_another_model_is_refused(backend, tmp_path, monkeypatch):
    app = enrol_app(backend, tmp_path, monkeypatch)
    store = tmp_path / "voices" / "speakers.json"
    store.parent.mkdir()
    store.write_text(json.dumps({"model": "other-model", "voices": {"Bo": [1., 0.]}}))
    with TestClient(app, base_url="http://127.0.0.1") as c:
        assert enrol(c).status_code == 409
        assert c.get("/v1/speakers").status_code == 409
        assert c.delete("/v1/speakers/Bo").status_code == 409
    assert "other-model" in store.read_text()  # left untouched

def test_speaker_endpoints_off_without_a_model(backend, monkeypatch):
    monkeypatch.delenv("OPENVOICE_SPEAKER_MODEL", raising=False)
    with TestClient(create_app(backend[0]), base_url="http://127.0.0.1") as c:
        r = c.get("/v1/speakers")
        assert (r.status_code, r.json()["error"]["code"]) == (400, "unsupported_option")


def test_listen_slow_speaker_still_sends_final(backend):
    from threading import Event

    release = Event()
    calls = []
    class SlowSpeaker:
        def label(self, pcm):
            calls.append(len(pcm))
            release.wait(timeout=3)
            return {"id": "S1", "score": 1.}

    app = create_app(backend[0], vad_factory=FakeVAD, speaker_factory=SlowSpeaker)
    with TestClient(app, base_url="http://127.0.0.1") as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({"type": "start", "options": {"mode": "transcribe"}, "speakers": True,
                      "audio": {"encoding": "pcm_s16le", "sample_rate": 16000, "channels": 1}})
        assert ws.receive_json()["type"] == "ready"
        try:
            for _ in range(2):
                speak(ws)
                assert all("speaker" not in e for e in listen_events(ws, "final"))
            assert len(calls) == 1
        finally:
            release.set()


def test_listen_respond_keeps_the_conversation(backend):
    with TestClient(create_app(backend[0], vad_factory=FakeVAD), base_url="http://127.0.0.1") as c, \
            c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_text(json.dumps({"type": "start", "options": {"mode": "respond"}, "vad": {"partials": False},
                                 "audio": {"encoding": "pcm_s16le", "sample_rate": 16000, "channels": 1}}))
        ws.receive_json()
        speak(ws)
        listen_events(ws, "final")
        speak(ws)
        listen_events(ws, "final")
        ws.send_text(json.dumps({"type": "stop"}))
        listen_events(ws, "done")
    chat = [json.loads(r.read()) for r in backend[1] if r.url.path == "/v1/chat/completions"]
    assert [m["role"] for m in chat[-1]["messages"]] == ["system", "user", "assistant", "user"]
    assert chat[-1]["messages"][2]["content"] == "Hi there."
    assert "Several people" not in chat[-1]["messages"][0]["content"]  # unlabelled sessions keep the plain prompt


def test_listen_respond_tells_the_model_who_spoke(backend):
    import numpy as np
    from . import speakers
    embed = lambda pcm: np.array([1., 0.] if max(pcm) == 1 else [0., 1.])
    app = create_app(backend[0], vad_factory=FakeVAD, speaker_factory=lambda: speakers.SpeakerSession(embed))
    with TestClient(app, base_url="http://127.0.0.1") as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({"type": "start", "options": {"mode": "respond"}, "speakers": True, "vad": {"partials": False},
                      "audio": {"encoding": "pcm_s16le", "sample_rate": 16000, "channels": 1}})
        ws.receive_json()
        for voice in (b"\1\0", b"\2\0", b"\1\0"):
            speak(ws, voice=voice)
            assert listen_events(ws, "final")[-1]["result"]["raw"] == "um hi there"  # the client still gets plain text
        ws.send_json({"type": "stop"})
        listen_events(ws, "done")
    last = [json.loads(r.read()) for r in backend[1] if r.url.path == "/v1/chat/completions"][-1]["messages"]
    assert "Several people" in last[0]["content"]
    assert [m["content"] for m in last if m["role"] == "user"] == ["[Speaker S1] um hi there", "[Speaker S2] um hi there", "[Speaker S1] um hi there"]
    assert [m["content"] for m in last if m["role"] == "assistant"] == ["[To S1] Hi there.", "[To S2] Hi there."]


def test_listen_streaming_labeller_hears_all_audio_and_labels_by_time(backend):
    class FakeDiarizer:
        """Like diarizer.DiarSession: fed every 32 ms piece, asked for the speaker over a time span."""
        wait_s = 0.2
        def __init__(self):
            self.voices, self.spans, self.closed = [], [], False
        def feed(self, piece):
            self.voices.append(max(piece))
        def label(self, pcm, span):
            self.spans.append(span)
            heard = {v for v in self.voices[int(span[0] / 0.032):int(span[1] / 0.032)] if v}
            return {"id": "S1" if heard == {1} else "S2", "score": 1.0, **({"also": ["S1"]} if 2 in heard else {})}
        def close(self):
            self.closed = True

    fake = FakeDiarizer()
    app = create_app(backend[0], vad_factory=FakeVAD, speaker_factory=lambda: fake)
    with TestClient(app, base_url="http://127.0.0.1") as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({"type": "start", "options": {"mode": "transcribe"}, "speakers": True, "vad": {"partials": False},
                      "audio": {"encoding": "pcm_s16le", "sample_rate": 16000, "channels": 1}})
        assert ws.receive_json()["type"] == "ready"
        labels = []
        for voice in (b"\1\0", b"\2\0"):
            speak(ws, voice=voice)  # 0.3 s quiet, 1 s speech, 0.8 s quiet
            labels.append(listen_events(ws, "final")[-1]["speaker"])
        ws.send_json({"type": "stop"})
        listen_events(ws, "done")
    assert labels == [{"id": "S1", "score": 1.0}, {"id": "S2", "score": 1.0, "also": ["S1"]}]
    assert len(fake.voices) >= 125  # every piece, silence included: 4.2 s of audio
    assert fake.spans[0][0] <= 0.3 and abs(fake.spans[0][1] - 1.3) < 0.1  # the speech, without the ending pause
    assert fake.closed


def test_diarizer_pick_main_speaker_and_overlap():
    from .diarizer import pick
    segs = [(0.0, 2.0, 1), (1.5, 1.9, 2), (5.0, 6.0, 3)]
    assert pick(segs, 0.0, 2.0) == {"id": "S1", "score": 0.833, "also": ["S2"]}
    assert pick(segs, 0.0, 4.0) == {"id": "S1", "score": 0.833}  # 0.4 s is under 15% of a 4 s sentence
    assert pick(segs, 3.0, 4.0) is None


def test_untag_strips_the_reply_tag_even_mid_stream():
    from .prompts import untag
    assert untag("[To S2] You prefer sushi.") == untag(" [To Ali] You prefer sushi.") == "You prefer sushi."
    assert untag("[To S") == untag("[") == ""  # held back until the tag is complete
    assert untag("[1] is a footnote") == "[1] is a footnote" and untag("Hi") == "Hi"


def test_level_vad_learns_the_room_and_flags_loud_chunks():
    import numpy as np
    from .vad import LevelVAD
    vad, rng = LevelVAD(), np.random.default_rng(0)
    quiet = lambda: rng.normal(0, 100, 512).astype("<i2").tobytes()
    assert [vad(quiet()) for _ in range(20)] == [0.0] * 20
    assert vad(rng.normal(0, 3000, 512).astype("<i2").tobytes()) == 1.0  # loud: speech or not, it counts


def test_listen_level_vad_and_pause_are_chosen_per_session(backend):
    with TestClient(create_app(backend[0], vad_factory=FakeVAD), base_url="http://127.0.0.1") as c, \
            c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({"type": "start", "options": {"mode": "polish"}, "vad": {"model": "level", "end_silence_ms": 800},
                      "audio": {"encoding": "pcm_s16le", "sample_rate": 16000, "channels": 1}})
        assert ws.receive_json()["type"] == "ready"
        speak(ws, voice=b"\0\x30", seconds_quiet_after=1.0)  # loud square-ish signal, then 1 s of silence
        assert listen_events(ws, "final")[-1]["result"]["text"] == "Hi there."
    with TestClient(create_app(backend[0], vad_factory=FakeVAD), base_url="http://127.0.0.1") as c, \
            c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({"type": "start", "vad": {"model": "webrtc"},
                      "audio": {"encoding": "pcm_s16le", "sample_rate": 16000, "channels": 1}})
        assert ws.receive_json()["error"]["code"] == "bad_request"


def test_listen_rejects_bad_start(backend):
    with TestClient(create_app(backend[0], vad_factory=FakeVAD), base_url="http://127.0.0.1") as c, \
            c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_text(json.dumps({"type": "start", "audio": {"encoding": "pcm_s16le", "sample_rate": 16000, "channels": 1},
                                 "vad": {"end_silence_ms": 50}}))
        assert ws.receive_json()["error"]["code"] == "bad_request"


# --- MCP tools and confirmations ---

from .mcp_tools import MCPTools
from .prompts import yes_or_no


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
    """LLM asks for `tool` on the user's turn, then answers with the tool result; ASR returns `asr` in turn."""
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


def test_mcp_action_waits_for_confirmation(backend):
    mcp = FakeMCP()
    with TestClient(create_app(mcp_backend("open_url"), mcp=mcp), base_url="http://127.0.0.1") as c:
        assert c.get("/v1/capabilities").json()["tools"]["mcp"] == ["now", "open_url", "web__now"]
        ev = []
        with c.stream("POST", "/v1/respond?stream=1", json={"text": "open example.com"}) as r:
            for line in r.iter_lines():
                if line.startswith("data: "):
                    ev.append(json.loads(line[6:]))
                    if "label" in ev[-1]:  # the confirm event: nothing ran yet
                        assert mcp.ran == [] and ev[-1]["label"] == "mac: open_url"
                        assert c.post("/v1/confirm", json={"id": ev[-1]["id"], "approve": True}).status_code == 200
        assert c.post("/v1/confirm", json={"id": "gone", "approve": True}).status_code == 404
    assert mcp.ran == [("open_url", {"url": "https://example.com"})]
    assert ev[-1]["text"] == "Result: Opened." and ev[-1]["tool_calls"][0]["approved"] is True


def test_mcp_action_is_declined_without_a_way_to_ask(backend):
    mcp = FakeMCP()
    with TestClient(create_app(mcp_backend("open_url"), mcp=mcp), base_url="http://127.0.0.1") as c:
        body = c.post("/v1/respond", json={"text": "open example.com"}).json()
    assert mcp.ran == [] and body["tool_calls"][0]["approved"] is False and "confirmation" in body["text"]


def test_read_only_mcp_tool_runs_without_asking(backend):
    mcp = FakeMCP()
    with TestClient(create_app(mcp_backend("now"), mcp=mcp), base_url="http://127.0.0.1") as c:
        body = c.post("/v1/respond", json={"text": "what time is it"}).json()
    assert mcp.ran == [("now", {"url": "https://example.com"})] and body["text"] == "Result: 14:05"


def test_listen_session_takes_a_spoken_yes(backend):
    mcp = FakeMCP()
    app = create_app(mcp_backend("open_url", asr=("open example.com", "yes please")), vad_factory=FakeVAD, mcp=mcp)
    with TestClient(app, base_url="http://127.0.0.1") as c, c.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_text(json.dumps({"type": "start", "options": {"mode": "respond"}, "vad": {"partials": False},
                                 "audio": {"encoding": "pcm_s16le", "sample_rate": 16000, "channels": 1}}))
        speak(ws)
        assert listen_events(ws, "confirm")[-1]["name"] == "open_url" and mcp.ran == []
        speak(ws)
        got = listen_events(ws, "final")
        ws.send_text(json.dumps({"type": "stop"}))
        listen_events(ws, "done")
    assert {"type": "transcript", "utterance": 2, "raw": "yes please", "answer": "yes"} in got
    assert mcp.ran and got[-1]["utterance"] == 1 and got[-1]["result"]["text"] == "Result: Opened."


@pytest.mark.parametrize("heard,answer", [("Yes.", True), ("Yeah, go ahead", True), ("好的。", True), ("um okay", True),
    ("No.", False), ("Cancel that", False), ("算了", False), ("What's the weather tomorrow?", None), ("", None),
    ("Okay no, cancel that", False), ("yes, don't", False), ("好的，不要了", False), ("嗯", None), ("嗯。", None),
    ("okay what time is it", None)])
def test_yes_or_no(heard, answer):
    assert yes_or_no(heard) is answer


def test_mcp_results_tell_the_model_what_happened():
    import asyncio
    from types import SimpleNamespace as NS
    class Session:
        async def call_tool(self, tool, args):
            return NS(isError=tool == "bad", content=[NS(type="text", text=f"{tool} ok")])
    m = MCPTools()
    for tool, action in (("now", False), ("add", True), ("bad", True)):
        m.add("mac", tool, "", None, Session(), action)
    run = lambda name: asyncio.run(m.call(name, {}))
    assert run("now") == "now ok"
    assert run("add").startswith("Done. add ok") and "did not work" in run("bad")


def test_reminder_due_accepts_bare_times():
    from datetime import datetime
    from host.mcp_servers.mac import parse_due
    now = datetime(2026, 12, 3, 14, 50)
    assert parse_due("2026-12-03T15:00:00-05:00", now) == datetime(2026, 12, 3, 15, 0)
    assert parse_due("15:00", now) == datetime(2026, 12, 3, 15, 0)
    assert parse_due("3 pm", now) == parse_due("3:00 PM", now) == datetime(2026, 12, 3, 15, 0)
    assert parse_due("9:30am", now) == datetime(2026, 12, 4, 9, 30)  # already past today: tomorrow
    with pytest.raises(ValueError):
        parse_due("later", now)


# --- review fixes (PR #3) ---

def test_other_web_pages_cannot_use_the_host(backend):
    with connect(backend) as c:
        evil = {"origin": "http://evil.example"}
        assert c.get("/v1/capabilities", headers=evil).status_code == 403
        assert c.post("/v1/translate", json={"text": "hi", "target_language": "fr"}, headers=evil).status_code == 403
        assert c.get("/v1/capabilities", headers={"host": "evil.example"}).status_code == 403  # DNS rebinding
        assert c.get("/v1/capabilities", headers={"origin": "http://127.0.0.1"}).status_code == 200  # the demo page
        for path in ("/v1/dictate/stream", "/v1/listen"):
            with c.websocket_connect("ws://127.0.0.1" + path, headers=evil) as ws:
                assert ws.receive_json()["error"]["code"] == "forbidden_origin"


def test_other_origins_work_with_the_token(backend, monkeypatch):
    monkeypatch.setenv("OPENVOICE_TOKEN", "test")
    with connect(backend) as c:
        assert c.get("/v1/capabilities", headers={"origin": "tauri://localhost", "Authorization": "Bearer test"}).status_code == 200


def test_tools_not_offered_are_not_run(backend, monkeypatch):
    from . import tools
    ran = []
    async def run(client, name, args):
        ran.append(name)
        return "sunny"
    monkeypatch.setattr(tools, "run", run)
    def serve(req):
        msgs = json.loads(req.read())["messages"]
        if msgs[-1]["role"] == "user":  # OPENVOICE_TOOLS is unset, so no tools were offered
            return sse_chat(tool_calls=[{"id": "c1", "function": {"name": "get_weather", "arguments": "{}"}}])
        return sse_chat("I can't check that.")
    with TestClient(create_app(httpx.MockTransport(serve)), base_url="http://127.0.0.1") as c:
        body = c.post("/v1/respond", json={"text": "weather?"}).json()
    assert ran == [] and body["text"] == "I can't check that."


def test_last_round_offers_no_tools(backend):
    mcp, sent = FakeMCP(), []
    def serve(req):
        body = json.loads(req.read())
        sent.append("tools" in body)
        if "tools" in body:  # a model that keeps calling tools
            return sse_chat(tool_calls=[{"id": f"c{len(sent)}", "function": {"name": "now", "arguments": "{}"}}])
        return sse_chat("It is 14:05.")
    with TestClient(create_app(httpx.MockTransport(serve), mcp=mcp), base_url="http://127.0.0.1") as c:
        body = c.post("/v1/respond", json={"text": "time?"}).json()
    assert sent == [True, True, False] and body["text"] == "It is 14:05." and len(mcp.ran) == 2


def test_mcp_clash_is_checked_on_the_model_facing_name():
    m = MCPTools()
    m.add("a", "open_url", "", None, None, confirm=True)
    m.add("b", "open.url", "", None, None, confirm=False)
    m.add("c", "open_url", "", None, None, confirm=False)
    m.add("c", "open url", "", None, None, confirm=False)
    assert m.needs_confirm("open_url") and m.label("open_url") == "a: open_url"
    assert sorted(m.tools) == ["b__open_url", "c__open_url", "c__open_url_2", "open_url"]
    assert len({t["function"]["name"] for t in m.specs}) == 4


def test_diarizer_that_died_drops_audio_and_fails_fast():
    import time
    from . import diarizer
    class Lib:
        nemo_speech_diar_stream_open = lambda self, handle, out: 0
        nemo_speech_diar_stream_push_f32 = lambda self, *a: 1  # the C library fails on the first push
        nemo_speech_diar_stream_close = lambda self, stream: None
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
