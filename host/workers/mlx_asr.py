"""Speech worker on mlx-audio (Apple silicon): Qwen3-ASR, Cohere Transcribe 2 and Transcribe 2 Nano.

Serves what the host's speech route calls: GET /v1/models and POST /v1/audio/transcriptions
(form fields `file`, `model`, optional `language`, `prompt` and `transcript_mode`), answering {"text", "language"}.
Needs mlx-audio 0.6.10 or later, fastapi, uvicorn and python-multipart. The macOS app's bundled runtime has them.
The app runs Qwen3-ASR here by default (Model tab → Run speech models with: MLX), on port 8100, and the fast model
on port 8103 from the same files with `--bits 4`; a Cohere model always runs here
(docs/subsystems/asr-pipeline.md, "Choosing a speech model"). By hand:

    python host/workers/mlx_asr.py <Qwen3-ASR-1.7B folder> --name Qwen/Qwen3-ASR-1.7B --port 8100
    python host/workers/mlx_asr.py <Qwen3-ASR-1.7B folder> --name Qwen3-ASR-1.7B-4bit --bits 4 --port 8103
    python host/workers/mlx_asr.py <model folder> --name cohere-transcribe-2.0-nano --port 8100

with the model from `hf download mlx-community/cohere-transcribe-2.0-nano-8bit` (565 MB) or
`hf download nativ-community/cohere-transcribe-2.0-8bit` (2.6 GB). Then start the host with
OPENVOICE_ASR_MODEL=cohere-transcribe-2.0-nano and OPENVOICE_ASR_FAST_URL=none.
`--mode clean` (Cohere) leaves out fillers ("uh", "um") and repeated words; the default, verbatim, keeps them.
Qwen3-ASR takes the host's `prompt` (dictionary terms) as its context, as it does on vLLM.
"""
import argparse
import asyncio
import inspect
import io
import os
import threading
import time
import wave
from collections.abc import Callable
from contextlib import contextmanager
from dataclasses import dataclass, field

import numpy as np
import uvicorn
from fastapi import FastAPI, File, Form, HTTPException, Request, UploadFile

LANGUAGES = {"ar", "de", "el", "en", "es", "fr", "it", "ja", "ko", "nl", "pl", "pt", "vi", "zh"}


def language_code(hint):
    """A BCP-47 hint ("en-US", "zh") as the model's code, or "auto" for none or one it does not know."""
    code = (hint or "").split("-")[0].lower()
    return code if code in LANGUAGES else "auto"


@dataclass(eq=False)
class Work:
    kind: str
    infer: Callable[[threading.Event], dict]
    result: asyncio.Future
    queued: float = field(default_factory=time.monotonic)
    stop: threading.Event = field(default_factory=threading.Event)


@contextmanager
def qwen_profile(generate, enabled):
    """Optional wall times at mlx-audio 0.6.13 Qwen boundaries. No extra synchronization or class patches.

    The loaded Model may delegate generate to a nested Qwen3ASRModel. Instrument just that instance,
    for one serialized call. Skip models with a different API and non-sequential decode paths.
    """
    times = {}
    target = getattr(generate, "__self__", None)
    names = ("get_audio_features", "_build_inputs_embeds", "stream_generate")
    if not enabled or not hasattr(target, "__dict__") or any(
            key in vars(target) or not callable(getattr(target, key, None)) for key in names):
        yield times
        return
    encode, embed, tokens = (getattr(target, key) for key in names)
    totals = dict(asr_encode=0., asr_prefill=0., asr_decode=0.)
    encoded = embedded = None

    def features(*args, **kwargs):
        nonlocal encoded
        encoded = time.monotonic()
        return encode(*args, **kwargs)

    def embeddings(*args, **kwargs):
        nonlocal embedded
        # mlx-audio evaluates the audio features before building the text embeddings.
        embedded = time.monotonic()
        return embed(*args, **kwargs)

    def generate_tokens(*args, **kwargs):
        nonlocal encoded, embedded
        encoded = embedded = first = None
        for item in tokens(*args, **kwargs):
            if first is None:
                first = time.monotonic()  # the first sampled, evaluated token
            yield item
        if encoded is not None and embedded is not None and first is not None:
            totals["asr_encode"] += embedded - encoded
            totals["asr_prefill"] += first - embedded
            totals["asr_decode"] += time.monotonic() - first
            times.update({k: round(v * 1000) for k, v in totals.items()})

    # Shadow ordinary methods only. Never touch MLX parameter dictionaries or global model classes.
    try:
        vars(target).update(zip(names, (features, embeddings, generate_tokens)))
        yield times
    finally:
        for key in names:
            vars(target).pop(key, None)


class SpeechQueue:
    """One MLX call at a time, even if its HTTP client goes away. Only the event loop edits the queue."""

    priority = {"final": 0, "partial": 1, "warm": 2}

    def __init__(self):
        self.pending = []
        self.active = self.runner = None

    async def submit(self, kind, infer):
        # Leave room for real transcripts. A background request is expendable when a final is waiting.
        final = kind == "final"
        if len(self.pending) >= (16 if final else 2) or (not final and any(w.kind == "final" for w in self.pending)):
            raise HTTPException(503, "Speech worker busy.")
        work = Work(kind, infer, asyncio.get_running_loop().create_future())
        self.pending.append(work)
        if self.active and self.priority[kind] < self.priority[self.active.kind]:
            self.active.stop.set()
        if self.runner is None:
            self.runner = asyncio.create_task(self._drain())
        try:
            return await work.result
        finally:
            work.stop.set()
            if work in self.pending:
                self.pending.remove(work)

    async def _drain(self):
        try:
            while self.pending:
                work = min(self.pending, key=lambda w: self.priority[w.kind])  # FIFO within priority
                self.pending.remove(work)
                if work.result.cancelled():
                    continue
                self.active = work
                started = time.monotonic()
                try:
                    body = await asyncio.to_thread(work.infer, work.stop)
                    if work.stop.is_set():
                        raise HTTPException(503, "Background recognition superseded.")
                    body.setdefault("timings_ms", {}).update(
                        asr_queue=round(1000 * (started - work.queued)),
                        asr_infer=round(1000 * (time.monotonic() - started)))
                    if not work.result.done():
                        work.result.set_result(body)
                except Exception as exc:
                    if not work.result.done():
                        work.result.set_exception(exc)
                finally:
                    self.active = None
        finally:
            self.runner = None


async def watch_disconnect(request, task):
    # FastAPI has consumed the whole multipart body. No polling and no competing reader.
    while (await request.receive())["type"] != "http.disconnect":
        pass
    task.cancel()


def create_app(model, name, mode):
    app, queue = FastAPI(), SpeechQueue()
    profile = os.getenv("OPENVOICE_ASR_PROFILE") == "1"
    takes = inspect.signature(model.generate).parameters
    cohere = "transcript_mode" in takes  # Cohere: verbatim or clean; Qwen3-ASR: a context prompt

    @app.get("/v1/models")
    def models():
        return {"object": "list", "data": [{"id": name, "object": "model"}]}

    @app.post("/v1/audio/transcriptions")
    async def transcribe(request: Request, file: UploadFile = File(...), model_name: str = Form("", alias="model"),
                         language: str = Form(""), prompt: str = Form(""), transcript_mode: str = Form("")):
        if model_name and model_name != name:
            raise HTTPException(404, f"This worker serves {name}.")
        transcript_mode = transcript_mode or mode
        if transcript_mode not in ("verbatim", "clean"):
            raise HTTPException(400, "transcript_mode must be verbatim or clean.")
        try:  # the host always sends 16 kHz mono 16-bit WAV
            with wave.open(io.BytesIO(await file.read())) as w:
                if (w.getframerate(), w.getnchannels(), w.getsampwidth()) != (16000, 1, 2):
                    raise ValueError
                pcm = np.frombuffer(w.readframes(w.getnframes()), dtype=np.int16)
        except (wave.Error, EOFError, ValueError):
            raise HTTPException(400, "Send 16 kHz mono 16-bit WAV.") from None
        kind = request.headers.get("X-OpenVoice-Work")
        if kind not in ("partial", "warm"):
            kind = "final"

        def infer(stop):
            if stop.is_set():
                raise HTTPException(499, "Speech request cancelled.")
            result = {}
            audio = pcm.astype(np.float32) / 32768
            if cohere:
                code = language_code(language)
                text = model.generate(audio, language=code, transcript_mode=transcript_mode).text
                if code == "auto":
                    code = ""
            else:
                code = (language or "").split("-")[0].lower()
                args = dict(language=language or None, system_prompt=prompt or None)
                if kind != "final" and "stream" in takes:
                    # mlx-audio yields text deltas. Give the GPU back at the next delta when a final arrives.
                    parts = []
                    stream = model.generate(audio, stream=True, **args)
                    try:
                        for delta in stream:
                            if stop.is_set():
                                break
                            parts.append(delta.text)
                    finally:
                        stream.close()
                    text = "".join(parts)
                else:
                    with qwen_profile(model.generate, profile and kind == "final") as times:
                        out = model.generate(audio, **args)
                    text = out.text
                    result["timings_ms"] = times
                    count = getattr(out, "generation_tokens", None)
                    if type(count) is int and count >= 0:
                        result["asr_tokens"] = count
            # Only report an explicit language. The host infers the rest from the transcript.
            return result | {"text": text.strip()} | ({"language": code} if code else {})

        job = asyncio.create_task(queue.submit(kind, infer))
        watcher = asyncio.create_task(watch_disconnect(request, job))
        try:
            return await job
        except asyncio.CancelledError:
            if asyncio.current_task().cancelling():
                raise
            raise HTTPException(499, "Speech client disconnected.") from None
        finally:
            watcher.cancel()

    return app


def main():
    import mlx.core as mx
    import mlx.nn as nn
    from mlx_audio.stt.utils import load_model

    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("model_dir")
    ap.add_argument("--name", required=True, help="model id the host asks for (OPENVOICE_ASR_MODEL)")
    ap.add_argument("--port", type=int, default=8104)
    ap.add_argument("--mode", choices=("verbatim", "clean"), default="verbatim")
    ap.add_argument("--bits", type=int, choices=(4, 8), help="quantize the text decoder on load (the fast model)")
    args = ap.parse_args()
    assert language_code("en-US") == "en" and language_code("zh") == "zh" and language_code("auto") == "auto"
    assert language_code("sv") == "auto" and language_code(None) == "auto"
    model = load_model(args.model_dir)
    if args.bits:
        # Only the text decoder, as quantize_asr.py does for vLLM: the audio encoder stays in full precision.
        nn.quantize(model.model, group_size=64, bits=args.bits)
        mx.eval(model.parameters())
    uvicorn.run(create_app(model, args.name, args.mode), host="127.0.0.1", port=args.port, log_level="warning")


if __name__ == "__main__":
    main()
