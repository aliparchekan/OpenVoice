import asyncio
import json
import stat
import time

import httpx
import numpy as np
import pytest
from fastapi.testclient import TestClient

from . import Jobs, cuts, joined
from ..sessions.app import create_app, wav


def speech(seconds, quiet_at=()):
    """Loud noise, with 200 ms of silence at each of `quiet_at` (seconds)."""
    x = np.random.default_rng(0).integers(-8000, 8000, seconds * 16000, dtype=np.int16)
    for at in quiet_at:
        x[int(at * 16000) - 1600:int(at * 16000) + 1600] = 0
    return x.tobytes()


def test_a_recording_is_cut_in_its_quiet_moments():
    assert cuts(speech(34)) == []  # short enough for one piece
    found = [c / 16000 for c in cuts(speech(95, quiet_at=(28, 61)))]
    assert len(found) == 2 and abs(found[0] - 28) < 0.1 and abs(found[1] - 61) < 0.1


def test_pieces_are_joined_with_spaces_except_next_to_chinese():
    assert joined(["Hello there.", "", " See you. "]) == "Hello there. See you."
    assert joined(["你好。", "明天见。"]) == "你好。明天见。"
    assert joined(["OpenVoice", "很好用。"]) == "OpenVoice很好用。"


@pytest.fixture
def host(tmp_path, monkeypatch):
    for k in ("TOKEN", "HOST", "ASR_URL", "ASR_KEY", "NOTES", "MCP", "LABS"):
        monkeypatch.delenv("OPENVOICE_" + k, raising=False)
    monkeypatch.setenv("OPENVOICE_DATA_DIR", str(tmp_path))
    monkeypatch.setenv("OPENVOICE_JOBS", "1")
    monkeypatch.setenv("OPENVOICE_WARM_UP", "0")
    monkeypatch.setenv("OPENVOICE_ASR_FAST_URL", "none")
    return tmp_path


def recognizer(heard):
    """A speech model that hears "piece 1", "piece 2", ... in turn; `heard` counts its requests."""
    def serve(req):
        if req.url.path != "/v1/audio/transcriptions":
            return httpx.Response(200, json={"data": []})
        heard.append(req)
        return httpx.Response(200, json={"text": f"language English<asr_text>piece {len(heard)}."})
    return httpx.MockTransport(serve)


def wait_for(client, jid, *statuses):
    for _ in range(200):
        job = client.get(f"/v1/jobs/{jid}").json()
        if job["status"] in statuses:
            return job
        time.sleep(0.02)
    raise AssertionError(job)


def submit(client, pcm, **opts):
    return client.post("/v1/jobs", files={"audio": ("long.wav", wav(pcm))},
                       data={"options": json.dumps(dict(mode="transcribe") | opts)})


def test_a_long_recording_is_worked_through_piece_by_piece(host):
    heard = []
    with TestClient(create_app(recognizer(heard)), base_url="http://127.0.0.1") as c:
        assert c.get("/v1/capabilities").json()["jobs"] == dict(enabled=True, modes=["transcribe", "polish", "translate"],
                                                                max_seconds=14400)
        r = submit(c, speech(70, quiet_at=(29, 58)))
        assert r.status_code == 202 and r.json()["status"] in ("queued", "running")
        job = wait_for(c, r.json()["id"], "done")
        assert job["text"] == "piece 1. piece 2. piece 3." and job["progress"] == dict(done_ms=70000, total_ms=70000)
        assert [j["id"] for j in c.get("/v1/jobs").json()["jobs"]] == [job["id"]]
    folder = host / "jobs" / job["id"]
    assert not (folder / "audio.pcm").exists()  # the recording goes once the job ends; the text stays
    assert stat.S_IMODE(folder.stat().st_mode) == 0o700 and stat.S_IMODE((folder / "job.json").stat().st_mode) == 0o600


def test_a_restart_resumes_from_the_first_piece_not_done(host):
    jobs = Jobs(host / "jobs")
    job = jobs.create(speech(70, quiet_at=(29, 58)), dict(mode="transcribe"))
    job.update(status="running", pieces=[dict(raw="before the restart.", text="before the restart.")])
    jobs.save(job)  # as a host that stopped after the first piece left it
    heard = []
    with TestClient(create_app(recognizer(heard)), base_url="http://127.0.0.1") as c:
        done = wait_for(c, job["id"], "done")
    assert len(heard) == 2 and done["text"] == "before the restart. piece 1. piece 2."


def test_cancel_stops_the_model_request_and_keeps_the_text_so_far(host):
    started, stopped = [], []

    async def serve(req):
        if req.url.path != "/v1/audio/transcriptions":
            return httpx.Response(200, json={"data": []})
        started.append(req)
        try:
            await asyncio.sleep(60)  # a model that takes its time
        except asyncio.CancelledError:
            stopped.append(req)
            raise
    with TestClient(create_app(httpx.MockTransport(serve)), base_url="http://127.0.0.1") as c:
        jid = submit(c, speech(40)).json()["id"]
        wait_for(c, jid, "running")
        for _ in range(100):
            if started:
                break
            time.sleep(0.02)
        t = time.monotonic()
        job = c.post(f"/v1/jobs/{jid}/cancel").json()
        assert job["status"] == "cancelled" and time.monotonic() - t < 2 and stopped
        assert c.delete(f"/v1/jobs/{jid}").status_code == 204
        assert c.get(f"/v1/jobs/{jid}").status_code == 404
    assert not (host / "jobs" / jid).exists()


def test_jobs_are_off_unless_turned_on_and_turning_them_off_deletes_them(host, monkeypatch):
    Jobs(host / "jobs").create(speech(5), dict(mode="transcribe"))
    monkeypatch.delenv("OPENVOICE_JOBS")
    with TestClient(create_app(recognizer([])), base_url="http://127.0.0.1") as c:
        assert submit(c, speech(5)).json()["error"]["code"] == "jobs_off"
        assert c.get("/v1/capabilities").json()["jobs"]["enabled"] is False
    assert not (host / "jobs").exists()


def test_a_job_only_transcribes_cleans_up_or_translates(host):
    with TestClient(create_app(recognizer([])), base_url="http://127.0.0.1") as c:
        assert submit(c, speech(5), mode="respond").json()["error"]["code"] == "unsupported_option"
        assert submit(c, b"").json()["error"]["code"] in ("bad_audio", "bad_request")
        assert c.get("/v1/jobs/../../etc").status_code == 404
