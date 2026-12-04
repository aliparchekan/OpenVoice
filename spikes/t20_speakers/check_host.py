"""Paired in-process listen check with real VAD/embedding and zero-network mocked ASR."""

import argparse
import json
import time
from collections import defaultdict
from pathlib import Path

import httpx
import numpy as np
from fastapi.testclient import TestClient

from host.sessions.app import create_app
from host.sessions.speakers import SpeakerSession, load_embedder
from spikes.t20_speakers.benchmark import pcm


def run(data):
    rows_all = [
        json.loads(line) for line in (data / "manifest.jsonl").read_text().splitlines()
    ]
    sessions = defaultdict(list)
    for row in rows_all:
        if row["split"] == "test" and row["role"] == "test":
            sessions[row["session"]].append(row)

    def backend(request):
        assert request.url.path == "/v1/audio/transcriptions"
        return httpx.Response(200, json={"text": "language English<asr_text>OK"})

    host = create_app(httpx.MockTransport(backend))
    marks = {}

    async def traced(scope, receive, send):
        async def capture(message):
            if message["type"] == "websocket.send" and "text" in message:
                e = json.loads(message["text"])
                marks[e["type"], e.get("utterance")] = time.perf_counter()
            await send(message)

        await host(scope, receive, capture)

    deltas, labelled = [], 0
    with TestClient(traced, base_url="http://127.0.0.1") as client:
        for rows in sessions.values():
            for index, row in enumerate(rows[:8]):
                latencies = {}
                for enabled in (bool(index % 2), not bool(index % 2)):
                    marks.clear()
                    with client.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
                        ws.send_json(
                            {
                                "type": "start",
                                "speakers": enabled,
                                "options": {"mode": "transcribe"},
                                "vad": {"partials": False},
                                "audio": {
                                    "encoding": "pcm_s16le",
                                    "sample_rate": 16000,
                                    "channels": 1,
                                },
                            }
                        )
                        first = ws.receive_json()
                        assert first["type"] == "ready", first
                        audio = pcm(row["path"])
                        for i in range(0, len(audio), 3200):
                            ws.send_bytes(audio[i : i + 3200])
                        ws.send_json({"type": "stop"})
                        while True:
                            event = ws.receive_json()
                            if event["type"] == "done":
                                break
                            if event["type"] == "final" and event["utterance"] == 1:
                                labelled += enabled and "speaker" in event
                                latencies[enabled] = 1000 * (
                                    marks["final", 1] - marks["speech_end", 1]
                                )
                if len(latencies) == 2:
                    deltas.append(latencies[True] - latencies[False])
    # One enrolled speaker at a time. Count false names on other people's turns.
    embed = load_embedder()
    positives = hits = negatives = false_names = 0
    for scope_rows in sessions.values():
        sid = scope_rows[0]["session"]
        vectors = [embed(pcm(r["path"])) for r in scope_rows]
        for ref in rows_all:
            if ref["role"] != "enroll" or ref["session"] != sid:
                continue
            audio = pcm(ref["path"])
            voice = np.mean(
                [embed(audio[i : i + 80000]) for i in range(0, 320000, 80000)], axis=0
            )
            speaker = ref["speaker"]
            session = SpeakerSession(embed, enrolled={speaker: voice})
            for r, vector in zip(scope_rows, vectors, strict=True):
                named = session.assign(vector).get("name") == speaker
                if r["speaker"] == speaker:
                    positives += 1
                    hits += named
                else:
                    negatives += 1
                    false_names += named
    print(
        json.dumps(
            dict(
                pairs=len(deltas),
                labelled=labelled,
                added_ms_p50_p90_max=[*np.percentile(deltas, [50, 90]), max(deltas)],
                positives=positives,
                hits=hits,
                negatives=negatives,
                false_names=false_names,
            )
        )
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("data", type=Path)
    run(parser.parse_args().data)
