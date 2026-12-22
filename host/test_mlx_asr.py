"""Exercise the real HTTP worker and queue with stand-ins for the Apple-only models."""
import asyncio
import threading
import time
from types import SimpleNamespace

import httpx
import pytest
from fastapi import HTTPException
from fastapi.testclient import TestClient

from .sessions.app import wav
from .workers.mlx_asr import SpeechQueue, create_app

WAV = {"file": ("audio.wav", wav(b"\x01\x00" * 16000), "audio/wav")}
PATH = "/v1/audio/transcriptions"
PARTIAL = {"X-OpenVoice-Work": "partial"}


def test_worker_preserves_final_route_and_cohere_mode():
    class Cohere:
        def generate(self, audio, language, transcript_mode):
            assert len(audio) == 16000 and audio[0] == 1 / 32768
            return SimpleNamespace(text=f" {language} {transcript_mode} ")

    with TestClient(create_app(Cohere(), "cohere", "clean")) as client:
        result = client.post(PATH, files=WAV, data={"language": "en-US"}).json()
        assert result["text"] == "en clean" and result["language"] == "en"
        assert set(result["timings_ms"]) == {"asr_queue", "asr_infer"}
        result = client.post(PATH, files=WAV, data={"transcript_mode": "verbatim"}, headers=PARTIAL).json()
        assert result["text"] == "auto verbatim" and "language" not in result
        assert client.post(PATH, files=WAV, data={"model": "wrong"}).status_code == 404
        assert client.post(PATH, files={"file": ("bad.wav", b"")}).status_code == 400


def test_worker_final_preempts_stream_without_overlapping_model_calls():
    started, closed = threading.Event(), threading.Event()
    calls = []

    def tokens():
        try:
            started.set()
            for i in range(200):
                time.sleep(0.005)
                yield SimpleNamespace(text=str(i))
        finally:
            closed.set()

    class Qwen:
        def generate(self, audio, language, system_prompt, stream=False):
            assert system_prompt == "OpenVoice" and language == "zh"
            calls.append(stream)
            if stream:
                return tokens()
            assert closed.is_set()
            return SimpleNamespace(text=" finished ")

    async def run():
        transport = httpx.ASGITransport(app=create_app(Qwen(), "qwen", "verbatim"))
        async with httpx.AsyncClient(transport=transport, base_url="http://127.0.0.1") as c:
            data = {"prompt": "OpenVoice", "language": "zh"}
            preview = asyncio.create_task(c.post(PATH, files=WAV, data=data, headers=PARTIAL))
            assert await asyncio.to_thread(started.wait, 2)
            final = await c.post(PATH, files=WAV, data=data)
            assert (await preview).status_code == 503
            assert final.json()["text"] == "finished" and final.json()["language"] == "zh"
            assert calls == [True, False]

    asyncio.run(run())


def test_worker_streamed_preview_accumulates_deltas():
    class Qwen:
        def generate(self, audio, language, system_prompt, stream=False):
            assert stream and language is None and system_prompt is None
            for text in ("hi", " there", ""):
                yield SimpleNamespace(text=text)

    with TestClient(create_app(Qwen(), "qwen", "verbatim")) as c:
        assert c.post(PATH, files=WAV, headers=PARTIAL).json()["text"] == "hi there"


def test_queue_priority_limits_and_cancelled_waiter():
    async def run():
        queue = SpeechQueue()
        started, release = threading.Event(), threading.Event()
        order = []

        def hold(stop):
            started.set()
            assert release.wait(3) and not stop.is_set()
            return {}

        def add(kind, name):
            return asyncio.create_task(queue.submit(kind, lambda stop: order.append(name) or {}))

        active = asyncio.create_task(queue.submit("final", hold))
        assert await asyncio.to_thread(started.wait, 2)
        try:
            warm = add("warm", "warm")
            stale = add("partial", "stale")
            await asyncio.sleep(0)
            with pytest.raises(HTTPException) as full:
                await queue.submit("partial", None)
            assert full.value.status_code == 503
            stale.cancel()
            with pytest.raises(asyncio.CancelledError):
                await stale
            preview = add("partial", "preview")
            finals = [add("final", n) for n in range(14)]
            await asyncio.sleep(0)
            with pytest.raises(HTTPException) as full:
                await queue.submit("final", None)
            assert full.value.status_code == 503
        finally:
            release.set()
        await asyncio.gather(active, *finals, preview, warm)
        assert order == [*range(14), "preview", "warm"]
        assert not queue.pending and queue.active is None

    asyncio.run(run())


def test_cancelled_caller_does_not_release_model_early_or_wedge_queue():
    async def run():
        queue = SpeechQueue()
        started, finished = threading.Event(), threading.Event()

        def hold(stop):
            started.set()
            assert stop.wait(2)
            time.sleep(0.01)
            finished.set()
            return {}

        def fail(stop):
            assert finished.is_set()
            raise ValueError("model error")

        busy = asyncio.create_task(queue.submit("partial", hold))
        assert await asyncio.to_thread(started.wait, 2)
        busy.cancel()
        with pytest.raises(asyncio.CancelledError):
            await busy
        with pytest.raises(ValueError, match="model error"):
            await queue.submit("final", fail)
        assert (await queue.submit("final", lambda stop: {"text": "ok"}))["text"] == "ok"

    asyncio.run(run())


def test_opt_in_stage_timers_cover_the_bound_model_and_restore_after_failure(monkeypatch):
    from .workers.mlx_asr import qwen_profile

    class Qwen:
        def get_audio_features(self):
            pass

        def _build_inputs_embeds(self):
            pass

        def stream_generate(self):
            self.get_audio_features()
            self._build_inputs_embeds()
            yield 2
            yield 3

        def generate(self, audio, language, system_prompt):
            return SimpleNamespace(text=str(sum(self.stream_generate())), generation_tokens=2)

    model = Qwen()
    # Like mlx-audio's Model, a wrapper delegates to a bound method of its inner model.
    wrapper = SimpleNamespace(generate=model.generate)
    with pytest.raises(ValueError), qwen_profile(wrapper.generate, True):
        raise ValueError("failed generation")
    assert not vars(model)
    for setting in ("0", "1"):
        monkeypatch.setenv("OPENVOICE_ASR_PROFILE", setting)
        with TestClient(create_app(wrapper, "qwen", "verbatim")) as c:
            body = c.post(PATH, files=WAV).json()
            assert body["text"] == "5" and body["asr_tokens"] == 2
            assert not vars(model)
            keys = {"asr_encode", "asr_prefill", "asr_decode"}
            assert set(body["timings_ms"]) == {"asr_queue", "asr_infer"} | (keys if setting == "1" else set())


def test_worker_abandons_queued_http_request_on_disconnect():
    from .workers.mlx_asr import watch_disconnect

    async def run():
        queue = SpeechQueue()
        started, release = threading.Event(), threading.Event()
        called = []

        def hold(stop):
            started.set()
            assert release.wait(3)
            return {}

        async def disconnected():
            return {"type": "http.disconnect"}

        active = asyncio.create_task(queue.submit("final", hold))
        assert await asyncio.to_thread(started.wait, 2)
        try:
            stale = asyncio.create_task(queue.submit("partial", lambda stop: called.append("stale")))
            await asyncio.sleep(0)
            assert len(queue.pending) == 1
            await watch_disconnect(SimpleNamespace(receive=disconnected), stale)
            with pytest.raises(asyncio.CancelledError):
                await stale
            assert not queue.pending
        finally:
            release.set()
        await active
        assert not called

    asyncio.run(run())
