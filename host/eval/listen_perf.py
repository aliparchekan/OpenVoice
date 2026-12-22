"""Replay push-to-talk with previews on/off without touching a running app, any ports or a user's data.

Run python -m host.eval.listen_perf for a synthetic request-volume check. On Apple silicon, add
--model-dir /path/to/local/Qwen3-ASR-1.7B --fast /path/to/clips/*.wav for a paced, in-process
MLX run. Input is 16 kHz mono PCM16. Measures stop to host final, excluding macOS paste.
"""
import argparse
import json
import math
import os
import statistics
import tempfile
import time
import wave
from pathlib import Path
from unittest.mock import patch

import httpx
from fastapi.testclient import TestClient

from host.sessions.app import create_app

START = {"type": "start", "audio": {"encoding": "pcm_s16le", "sample_rate": 16000, "channels": 1},
         "options": {"mode": "transcribe"}}


def read_pcm(path):
    with wave.open(str(path)) as f:
        if (f.getframerate(), f.getnchannels(), f.getsampwidth()) != (16000, 1, 2) or not 0 < f.getnframes() < 600 * 16000:
            raise ValueError("Expected a non-empty 16 kHz mono PCM16 WAV under ten minutes.")
        return f.readframes(f.getnframes())


def replay(client, pcm, partials, paced):
    with client.websocket_connect("ws://127.0.0.1/v1/listen") as ws:
        ws.send_json({**START, "vad": {"model": "off", "partials": partials}})
        if ws.receive_json()["type"] != "ready":
            raise RuntimeError("Listen did not start")
        started = time.monotonic()
        for i in range(0, len(pcm), 3200):
            frame = pcm[i:i + 3200]
            if paced:
                time.sleep(max(0, started + (i + len(frame)) / 32000 - time.monotonic()))
            ws.send_bytes(frame)
        stop = time.monotonic()
        ws.send_json({"type": "stop"})
        previews = 0
        while True:
            event = ws.receive_json()
            if event["type"] == "partial":
                previews += 1
            if event["type"] in ("done", "error"):
                raise RuntimeError("Session failed to produce a final")
            if event["type"] == "final":
                elapsed = round((time.monotonic() - stop) * 1000, 1)
                result = event["result"]
                if ws.receive_json()["type"] != "done":
                    raise RuntimeError("Expected exactly one utterance")
                return result, elapsed, previews


def run(args):
    model_id = "Qwen3-ASR-1.7B-4bit" if args.fast else "Qwen/Qwen3-ASR-1.7B"
    os.environ.update(OPENVOICE_ASR_FAST_URL="none", OPENVOICE_ASR_MODEL=model_id, OPENVOICE_WARM_UP="0")
    if args.model_dir:
        import mlx.core as mx
        import mlx.nn as nn
        from mlx_audio.stt.utils import load_model

        from host.workers import mlx_asr
        model = load_model(str(args.model_dir.resolve()))
        if args.fast:
            nn.quantize(model.model, group_size=64, bits=4)
            mx.eval(model.parameters())
        transport = httpx.ASGITransport(app=mlx_asr.create_app(model, model_id, "verbatim"))
    else:
        def fake(req):
            # The host sends one WAV per request, with a 36-byte RIFF overhead excluding marker and size.
            sizes.append(int.from_bytes(req.read().split(b"RIFF", 1)[1][:4], "little") - 36)
            return httpx.Response(200, json={"text": "ok"})
        transport = httpx.MockTransport(fake)
    timings = {False: [], True: []}
    with TestClient(create_app(transport), base_url="http://127.0.0.1") as client:
        if args.model_dir:
            replay(client, read_pcm(args.clips[0])[:32000], False, False)  # unmeasured warm-up
        for i in range(args.repeat):
            for j, clip in enumerate(args.clips or [2, 5, 10, 30, 60]):
                pcm = read_pcm(clip) if args.model_dir else b"\1\0" * (16000 * clip)
                pair = {}
                for partials in ((False, True) if (i + j) % 2 else (True, False)):
                    sizes = []
                    result, ms, count = replay(client, pcm, partials, bool(args.model_dir))
                    pair[partials] = result["raw"]
                    row = dict(clip=j, repeat=i, seconds=len(pcm)/32000, partials=partials, previews=count)
                    if args.model_dir:
                        row.update(stop_to_final_ms=ms, timings_ms=result["timings_ms"], tokens=result.get("asr_tokens"))
                        timings[partials].append(ms)
                    else:
                        if sizes[-1] != len(pcm):
                            raise RuntimeError("Final input length changed")
                        row.update(preview_requests=len(sizes)-1, preview_audio_s=sum(sizes[:-1])/32000)
                    print(json.dumps(row), flush=True)
                if args.model_dir:
                    print(json.dumps(dict(clip=j, repeat=i, identical_final=pair[True] == pair[False])))
    for partials, samples in timings.items():
        if samples:
            print(json.dumps(dict(partials=partials, n=len(samples), median_ms=statistics.median(samples),
                                  p90_ms=sorted(samples)[math.ceil(.9 * len(samples)) - 1])))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model-dir", type=Path)
    parser.add_argument("--fast", action="store_true")
    parser.add_argument("--repeat", type=int, default=1)
    parser.add_argument("clips", nargs="*", type=Path)
    args = parser.parse_args()
    if args.repeat < 1 or bool(args.model_dir) != bool(args.clips) or (args.model_dir and not args.model_dir.is_dir()):
        parser.error("Use a positive repeat count and supply both a local model directory and WAV clips, or neither.")
    env = {k: v for k, v in os.environ.items() if not k.startswith("OPENVOICE_")}
    with tempfile.TemporaryDirectory() as root, patch.dict(os.environ, env, clear=True):
        os.environ.update(OPENVOICE_DATA_DIR=root, HF_HUB_OFFLINE="1", OPENVOICE_ASR_PROFILE="1")
        run(args)


if __name__ == "__main__":
    main()
