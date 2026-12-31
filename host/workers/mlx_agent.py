"""Speech in, text and speech out for talking with the Agent, in one process on MLX (Apple silicon).

Three servers side by side are too slow for a conversation: macOS moves each one's memory on and off the GPU as they take
turns, and a voice that starts in 0.15 s alone took 0.8 s after the text model. Here one thread does all the model work a
small step at a time, and always takes the most urgent step: recognition, then a one-word decision, then voice, then text. So the text model waits
while the voice is made, and the other way round never.

Serves what the host calls: GET /v1/models, POST /v1/audio/transcriptions (mlx_asr.py), POST /v1/chat/completions (streamed
or not, with tools, for Qwen3 models) and POST /v1/audio/speech (`voice`, `language`, `instructions` for the tone of voice;
WAV, or 24 kHz mono 16-bit PCM as it is made with `"stream": true, "response_format": "pcm"`). By hand:

    python host/workers/mlx_agent.py --asr <Qwen3-ASR-1.7B folder> --asr-bits 4 --llm <Qwen3-4B-Instruct-2507-4bit folder> \
        --tts <Qwen3-TTS-12Hz-0.6B-CustomVoice folder> --port 8107

then start the host with OPENVOICE_LABS=1, OPENVOICE_ASR_FAST_URL, OPENVOICE_LLM_URL and OPENVOICE_TTS_URL set to
http://127.0.0.1:8107, and OPENVOICE_TTS_MODEL=Qwen/Qwen3-TTS-12Hz-0.6B-CustomVoice.
"""
import argparse
import asyncio
import io
import json
import queue
import sys
import threading
import time
import uuid
import wave
from itertools import chain
from types import SimpleNamespace
from typing import Literal

import uvicorn
from fastapi import FastAPI, HTTPException, Request
from fastapi.concurrency import run_in_threadpool
from fastapi.responses import Response, StreamingResponse
from pydantic import BaseModel, Field, PrivateAttr

RATE = 24000
FRAMES_PER_S = 12.5  # audio tokens the voice model writes per second of speech
STAY_WARM_S = 600
CONTEXT = 4096  # tokens of prompt and answer, as start_local.sh gives the text model on vLLM
HEAR, DECIDE, SPEAK, WRITE = range(4)  # most urgent first; DECIDE: a text request for a word or two, which something waits for
AHEAD = 8  # values a job may make before its caller has taken one: pieces of voice of 0.32 s, or pieces of text
JOBS = 32  # jobs running, and as many again waiting to start; past that a request is refused
CUT = object()  # the last value of a voice the model did not finish: it stopped at the length a text may take (longest)


class Busy(Exception):
    """Too many requests are waiting for the models."""


class Gpu:
    """One thread for all model work: MLX keeps its GPU stream per thread. Jobs are generators, advanced a step at a time,
    the most urgent first, and in the order they came within a kind."""

    def __init__(self, idle=lambda: None, tick=0.5):
        self.idle, self.tick, self.inbox, self.jobs = idle, tick, queue.Queue(JOBS), []
        threading.Thread(target=self.work, daemon=True).start()

    def submit(self, urgency, steps):
        """steps: called on the model thread for the generator. Returns (iterator of its values, stop)."""
        # A caller that reads slowly, or has stopped reading, gets no further than AHEAD values: its job waits, and the
        # others go on. Without the limit a paused listener had its whole answer made and kept in memory.
        out, gone = queue.Queue(AHEAD + 1), threading.Event()  # and room for the end
        try:
            self.inbox.put_nowait([urgency, steps, None, out, gone])
        except queue.Full:
            raise Busy from None

        def values():
            try:
                while (item := out.get())[0] == "value":
                    yield item[1]
                if item[0] == "error":
                    raise item[1]
            finally:
                gone.set()  # the caller left: no more steps for it
        return values(), gone.set

    def call(self, urgency, fn):
        """fn() on the model thread, as one step."""
        def once():
            yield fn()
        return next(self.submit(urgency, once)[0])

    def work(self):
        last = -STAY_WARM_S
        while True:
            try:
                while len(self.jobs) < JOBS:
                    self.jobs.append(self.inbox.get(block=not self.jobs, timeout=self.tick))
            except queue.Empty:
                if not self.jobs:
                    # macOS takes an idle model's memory back from the GPU after about 15 s; the next request then took
                    # up to 2.8 s. A tiny step twice a second prevents it.
                    if time.monotonic() - last < STAY_WARM_S:
                        self.idle()
                    continue
            # One whose caller left ends before anything else starts, so what it held (a conversation's cache) is free again.
            # Then the first of the most urgent kind whose caller has room for another value.
            job = next((j for j in self.jobs if j[4].is_set()), None) or min(
                (j for j in self.jobs if j[3].qsize() < AHEAD), key=lambda j: j[0], default=None)
            if job is None:  # every caller is behind: wait for one to read
                time.sleep(0.005)
                continue
            urgency, steps, running, out, gone = job
            try:
                if gone.is_set():
                    raise StopIteration
                if running is None:
                    running = job[2] = steps()
                out.put_nowait(("value", next(running)))
            except StopIteration:
                self.jobs.remove(job)
                self.last(out, self.closed(running))
            except Exception as exc:  # the caller gets it; the worker goes on
                self.jobs.remove(job)
                self.last(out, ("error", exc))
            last = time.monotonic()

    @staticmethod
    def closed(running):
        """Ends a job that is over or whose caller left. What it does then (the text model puts its cache back) can fail
        too, and must not take the only model thread with it."""
        try:
            if running is not None:
                running.close()
        except Exception as exc:
            print(f"mlx_agent: a job failed as it was ended: {type(exc).__name__}", file=sys.stderr)
            return "error", exc
        return "end", None

    @staticmethod
    def last(out, item):
        """A job's end, for its caller. One that left reads nothing more, and its queue may be full."""
        try:
            out.put_nowait(item)
        except queue.Full:
            pass


class Speech(BaseModel):
    input: str = Field(min_length=1, max_length=2000)
    model: str = ""
    voice: str = ""
    language: str = "auto"
    instructions: str = Field(default="", max_length=500)
    response_format: Literal["wav", "pcm"] = "wav"
    stream: bool = False


class Chat(BaseModel):
    messages: list[dict] = Field(min_length=1)
    model: str = ""
    temperature: float = Field(default=0, ge=0, le=2)
    max_tokens: int = Field(default=512, ge=1)
    tools: list[dict] = Field(default_factory=list)
    stream: bool = False
    # As OpenAI's, for the first token only and not in a stream: how sure a one-word answer is.
    logprobs: bool = False
    top_logprobs: int = Field(default=0, ge=0, le=20)
    _top: list = PrivateAttr(default_factory=list)


def longest(text):
    """Audio tokens a text may take: the voice model sometimes never stops (35 s for three words was seen), so 2 s plus
    0.6 s a word, or 0.4 s a character in a script without spaces or a figure, which is said as a word of its own
    ("416-555-0199" lost its end, and the rest of the sentence)."""
    dense = sum("\u3040" <= c <= "\u9fff" or "\uac00" <= c <= "\ud7af" or c.isdigit() for c in text)
    return int(FRAMES_PER_S * (2 + 0.6 * len(text.split()) + 0.4 * dense))


class ToolCalls:
    """Splits what a Qwen3 model writes into text to show and the calls in <tool_call>{...}</tool_call>."""
    OPEN, CLOSE = "<tool_call>", "</tool_call>"

    def __init__(self):
        self.held, self.calls = "", []

    def feed(self, piece, end=False):
        """The text that can be shown now; what may be the start of a call is held back."""
        self.held += piece
        shown = ""
        while True:
            at = self.held.find(self.OPEN)
            if at < 0:
                keep = 0 if end else next((n for n in range(len(self.OPEN) - 1, 0, -1) if self.held.endswith(self.OPEN[:n])), 0)
                cut = len(self.held) - keep
                shown, self.held = shown + self.held[:cut], self.held[cut:]
                return shown
            close = self.held.find(self.CLOSE, at)
            if close < 0:
                shown, self.held = shown + self.held[:at], self.held[at:]
                if end:  # never closed, so perhaps not all of it: text, not a call to run
                    shown, self.held = shown + self.held[len(self.OPEN):], ""
                return shown
            body = self.held[at + len(self.OPEN):close]
            shown, self.held = shown + self.held[:at], self.held[close + len(self.CLOSE):]
            try:
                call = json.loads(body)
                self.calls.append(dict(id="call-" + uuid.uuid4().hex[:12], type="function", function=dict(
                    name=call["name"], arguments=json.dumps(call.get("arguments") or {}, ensure_ascii=False))))
            except (ValueError, KeyError, TypeError):
                shown += body  # not a call after all: the host can still read it


def readable(messages):
    """As Qwen3's chat template wants them: a call's arguments as an object, not as the JSON text the API uses."""
    out = []
    for m in messages:
        m = dict(m, content=m.get("content") or "")
        if m.get("tool_calls"):
            m["tool_calls"] = [dict(c, function=dict(c["function"], arguments=json.loads(c["function"].get("arguments") or "{}")))
                               for c in m["tool_calls"]]
        out.append(m)
    return out


async def unless_gone(request, wait, stop):
    """wait() in a thread. The answer is waited for before the response begins, so a caller that hangs up while its job
    is queued, or the prompt is still being read, is noticed here: its job is stopped, which ends the wait."""
    waiting = asyncio.ensure_future(run_in_threadpool(wait))
    try:
        while not (await asyncio.wait([waiting], timeout=0.05))[0]:
            if await request.is_disconnected():
                stop()
        return waiting.result()
    finally:
        if not waiting.done():
            stop()


async def while_connected(request, values, stop):
    """`values` for a streamed reply, until the caller hangs up: an interrupted answer must free the GPU at once."""
    try:
        while (value := await run_in_threadpool(next, values, None)) is not None and not await request.is_disconnected():
            yield value
    finally:
        stop()


def create_app(gpu, names, write, synthesize, transcriptions=None):
    """names: the model ids served. write(Chat) -> generator of (text piece, finish reason or None). synthesize(Speech) ->
    generator of 16-bit PCM pieces. transcriptions: the router of mlx_asr.py's app."""
    app = FastAPI()

    @app.exception_handler(Busy)
    def busy(request, exc):
        return Response('{"detail": "Too many requests are waiting for the models."}', 503, media_type="application/json")

    def known(name):
        if name and name not in names:
            raise HTTPException(404, f"This worker serves {', '.join(names)}.")

    @app.get("/v1/models")
    def models():
        return {"object": "list", "data": [{"id": n, "object": "model", "max_model_len": CONTEXT} for n in names]}

    @app.post("/v1/chat/completions")
    async def chat(req: Chat, request: Request):
        known(req.model)
        try:
            readable(req.messages)
        except (ValueError, KeyError, TypeError):
            raise HTTPException(400, "Invalid messages.") from None
        written, stop = gpu.submit(DECIDE if req.max_tokens <= 3 else WRITE, lambda: write(req))
        calls, reason = ToolCalls(), "length"

        def deltas():
            nonlocal reason
            for piece, finish in written:
                reason = finish or reason
                if text := calls.feed(piece):
                    yield text
            if text := calls.feed("", end=True):
                yield text
        texts = deltas()
        try:
            # The first piece, so a prompt that can't be answered is an HTTP error, not a broken stream.
            first = await unless_gone(request, lambda: next(texts, "") if req.stream else "".join(texts), stop)
        except ValueError as exc:
            raise HTTPException(400, str(exc)) from None

        def end():
            # Cut off stays cut off, whatever was called before that: the host then runs none of it.
            return "tool_calls" if calls.calls and reason != "length" else reason
        if not req.stream:
            message = dict(role="assistant", content=first)
            if calls.calls:
                message["tool_calls"] = calls.calls
            choice = dict(index=0, message=message, finish_reason=end())
            if req._top:
                choice["logprobs"] = {"content": [dict(req._top[0], top_logprobs=req._top)]}
            return {"object": "chat.completion", "model": req.model, "choices": [choice]}

        def events():
            def event(delta, finish=None):
                return "data: " + json.dumps({"object": "chat.completion.chunk", "model": req.model, "choices": [
                    dict(index=0, delta=delta, finish_reason=finish)]}, ensure_ascii=False) + "\n\n"
            if first:
                yield event(dict(content=first))
            for text in texts:
                yield event(dict(content=text))
            if calls.calls:
                yield event(dict(tool_calls=[dict(c, index=i) for i, c in enumerate(calls.calls)]))
            yield event({}, end())
            yield "data: [DONE]\n\n"
        return StreamingResponse(while_connected(request, events(), stop), media_type="text/event-stream")

    @app.post("/v1/audio/speech")
    async def speech(req: Speech, request: Request):
        known(req.model)
        if req.stream and req.response_format != "pcm":
            raise HTTPException(400, "Streaming needs response_format pcm.")
        made, stop = gpu.submit(SPEAK, lambda: synthesize(req))
        try:
            pieces = await unless_gone(request, lambda: [next(made, b"")] if req.stream else list(made), stop)
        except Exception as exc:
            raise HTTPException(500, "The model could not speak this text.") from exc
        if req.stream:
            # A stream has begun before its end is known, so it can't say that it was cut: it just ends.
            whole = (piece for piece in chain(pieces, made) if piece is not CUT)
            return StreamingResponse(while_connected(request, whole, stop), media_type="audio/pcm")
        # As vLLM-Omni marks a clip the model did not finish; the host answers 413 text_too_long for it (speech.py).
        cut = {"X-Audio-Truncated": "true"} if CUT in pieces else {}
        pcm = b"".join(piece for piece in pieces if piece is not CUT)
        if req.response_format == "pcm":
            return Response(pcm, media_type="audio/pcm", headers=cut)
        buf = io.BytesIO()
        with wave.open(buf, "wb") as w:
            w.setnchannels(1)
            w.setsampwidth(2)
            w.setframerate(RATE)
            w.writeframes(pcm)
        return Response(buf.getvalue(), media_type="audio/wav", headers=cut)

    if transcriptions:
        app.include_router(transcriptions)
    return app


def common(a, b):
    return next((i for i, (x, y) in enumerate(zip(a, b)) if x != y), min(len(a), len(b)))


class Kept:
    """The conversations whose beginning the text model has already read: [tokens, cache], the latest last. With tools
    offered, reading the beginning again takes over a second, so a short request (a style, a warm-up) must not cost the
    Agent its own."""

    def __init__(self, new, budget=2 * CONTEXT):
        self.new, self.budget, self.all = new, budget, []

    def take(self, ids):
        """The entry to go on from, and how many of its tokens fit; it is no longer kept until put back."""
        ids = ids[:-1]  # the last token is always read, to write from
        best = max(self.all, key=lambda k: common(k[0], ids), default=None)
        fits = common(best[0], ids) if best else 0
        # Not another conversation's for the few words every prompt begins with.
        if not fits or fits < len(ids) and fits < max(16, len(best[0]) // 4):
            return [[], self.new()], 0
        self.all = [k for k in self.all if k is not best]
        return best, fits

    def put(self, entry):
        self.all.append(entry)
        while sum(len(k[0]) for k in self.all) > self.budget and len(self.all) > 1:
            self.all.pop(0)


def writer(model, tok):
    """Qwen3 on mlx-lm. Keeps the work on the beginnings of the latest conversations, so a follow-up reads only what is new."""
    import mlx.core as mx
    from mlx_lm import stream_generate
    from mlx_lm.models.cache import make_prompt_cache, trim_prompt_cache
    from mlx_lm.sample_utils import make_sampler
    kept = Kept(lambda: make_prompt_cache(model))

    def write(req):
        ids = tok.apply_chat_template(readable(req.messages), tools=req.tools or None, add_generation_prompt=True, enable_thinking=False)
        if len(ids) + 1 > CONTEXT:
            raise ValueError(f"The conversation is longer than {CONTEXT} tokens.")
        (tokens, cache), same = kept.take(ids)
        trim_prompt_cache(cache, len(tokens) - same)
        tokens = tokens[:same] + ids[same:]
        try:
            for r in stream_generate(model, tok, ids[same:], max_tokens=min(req.max_tokens, CONTEXT - len(ids)),
                                     sampler=make_sampler(temp=req.temperature), prompt_cache=cache):
                if req.logprobs and req.top_logprobs and not req._top:
                    best = mx.argsort(-r.logprobs)[:req.top_logprobs].tolist()
                    req._top = [dict(token=tok.decode([i]), logprob=float(r.logprobs[i])) for i in best]
                if r.finish_reason != "stop":
                    tokens.append(r.token)
                yield r.text, r.finish_reason
        finally:  # also when the caller left. The cache may hold a token more or fewer than were counted: trust its own length.
            tokens = tokens[:cache[0].offset]
            trim_prompt_cache(cache, cache[0].offset - len(tokens))
            kept.put([tokens, cache])
    return write


def voice(model, default_voice):
    if not callable(getattr(model, "_generate_with_instruct", None)):  # private to mlx-audio, so a version may lack it: say so at start-up, not at the first sentence
        raise RuntimeError("this mlx-audio's voice model has no _generate_with_instruct, which the worker needs (checked with mlx-audio 0.6.9)")
    import numpy as np

    def synthesize(req):
        most, written = longest(req.input), 0
        # Not model.generate(): it drops the instructions for the 0.6B model, which does follow them.
        for r in model._generate_with_instruct(
                text=req.input, speaker=req.voice or default_voice, language=req.language or "auto", instruct=req.instructions or None,
                temperature=0.9, top_k=50, top_p=1.0, repetition_penalty=1.05, max_tokens=most, verbose=False,
                stream=True, streaming_interval=0.32):
            written += r.token_count
            yield (np.clip(np.array(r.audio, np.float32).reshape(-1), -1, 1) * 32767).astype("<i2").tobytes()
        if written >= most:
            yield CUT  # it used every audio token it was allowed: the speech is not whole
    return synthesize


def drafted(model, audio, draft, language=None, system_prompt=None):
    """Qwen3-ASR on `audio`, starting from `draft`, the tokens it wrote for the first part of it: one pass over the whole
    recording checks them, and only what comes after the first it would now write otherwise is written. So the text is
    what it writes without a draft. Returns (the text as model.generate gives it, its tokens)."""
    import mlx.core as mx
    from mlx_lm.models.cache import trim_prompt_cache
    features, mask, count = model._preprocess_audio(audio)
    prompt = model._build_prompt(count, language, system_prompt).reshape(1, -1)
    ids = mx.concatenate([prompt, mx.array([draft], prompt.dtype)], 1) if draft else prompt
    cache, ends = model.make_cache(), model._eos_token_ids()
    embedded = model._build_inputs_embeds(ids, model.get_audio_features(features, mask))
    asked = prompt.shape[1] - 1
    model.model(inputs_embeds=embedded[:, :asked], cache=cache)  # scores for every word there is only where one is written
    best = mx.argmax(model._forward_with_embeds(embedded[:, asked:], cache)[0], -1).tolist()
    right = common(draft, best)
    trim_prompt_cache(cache, len(draft) - right)
    tokens, token = draft[:right], best[right]
    while token not in ends and len(tokens) < CONTEXT:
        tokens.append(token)
        token = int(mx.argmax(model._forward_with_embeds(model.model.embed_tokens(mx.array([[token]])), cache)[0, -1]).item())
    text = model._tokenizer.decode(tokens, skip_special_tokens=True)
    return (text if language else model.extract_language(text)[1]).strip(), tokens


class Ears:
    """The recognizer, run on the model thread, for mlx_asr.py's app. While the user speaks the host asks for the words so
    far, every 0.6 s, and then for all of them. Each time the recording begins with the one before, so its tokens are the
    draft for the next: at the end little is left to write. A longer recording than a turn (60 s) is no part of a talk."""

    def __init__(self, gpu, model, write=drafted):
        self.gpu, self.model, self.write, self.last = gpu, model, write, None

    def generate(self, audio, language=None, system_prompt=None):
        def hear():
            if len(audio) > 60 * 16000:
                return self.model.generate(audio, language=language, system_prompt=system_prompt)
            asked, draft = (language, system_prompt), []
            if self.last and self.last[0] == asked and (audio[:len(self.last[1])] == self.last[1][:len(audio)]).all() \
                    and len(audio) >= len(self.last[1]):
                draft = self.last[2]
            text, tokens = self.write(self.model, audio, draft, language, system_prompt)
            self.last = asked, audio, tokens
            return SimpleNamespace(text=text)
        return self.gpu.call(HEAR, hear)


def main():
    global CONTEXT
    import mlx.core as mx
    import mlx.nn as nn
    import numpy as np
    from mlx_audio.stt.utils import load_model as load_asr
    from mlx_audio.tts.utils import load_model as load_tts
    from mlx_lm import load as load_llm

    import mlx_asr
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--asr", required=True)
    ap.add_argument("--asr-bits", type=int, choices=(4, 8), help="quantize the recognizer's text decoder on load")
    ap.add_argument("--asr-name", default="Qwen3-ASR-1.7B-4bit")
    ap.add_argument("--llm", required=True)
    ap.add_argument("--llm-name", default="mlx-community/Qwen3-4B-Instruct-2507-4bit")
    ap.add_argument("--context", type=int, default=CONTEXT, help="tokens of prompt and answer of the text model")
    ap.add_argument("--tts", required=True)
    ap.add_argument("--tts-name", default="Qwen/Qwen3-TTS-12Hz-0.6B-CustomVoice")
    ap.add_argument("--voice", default="aiden", help="used when a request names none")
    ap.add_argument("--port", type=int, default=8107)
    args = ap.parse_args()
    CONTEXT = args.context
    gpu = Gpu(idle=lambda: mx.eval(mx.ones(8) + 1))

    def setup():
        mx.set_wired_limit(mx.device_info()["max_recommended_working_set_size"])  # keeps the weights on the GPU while in use
        mx.set_cache_limit(256 << 20)  # freed buffers kept for reuse; without a limit long recordings grew it by gigabytes
        asr = load_asr(args.asr)
        if args.asr_bits:
            nn.quantize(asr.model, group_size=64, bits=args.asr_bits)  # as mlx_asr.py: the audio encoder stays as it is
            mx.eval(asr.parameters())
        write, speak = writer(*load_llm(args.llm)), voice(load_tts(args.tts), args.voice)
        # Compiles each model's first run before anyone waits for it.
        asr.generate(np.zeros(16000, np.float32), language="en")
        list(write(Chat(messages=[dict(role="user", content="Hi")], max_tokens=4)))
        list(speak(Speech(input="Hello there, how are you today?")))
        return asr, write, speak
    asr, write, speak = gpu.call(HEAR, setup)
    app = create_app(gpu, [args.asr_name, args.llm_name, args.tts_name], write, speak,
                     mlx_asr.create_app(Ears(gpu, asr), args.asr_name, "verbatim").router)
    uvicorn.run(app, host="127.0.0.1", port=args.port, log_level="warning")


if __name__ == "__main__":
    main()
