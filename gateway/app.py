import asyncio
import hmac
import io
import json
import os
import time
import uuid
import wave
from contextlib import asynccontextmanager, contextmanager

import httpx
from websockets.asyncio.client import connect as ws_connect
from websockets.exceptions import WebSocketException
from fastapi import FastAPI, Request, WebSocket, WebSocketDisconnect
from fastapi.responses import JSONResponse, Response, StreamingResponse
from starlette.datastructures import UploadFile
from starlette.exceptions import HTTPException

from . import prompts, tools
from pathlib import Path

from .options import Options, RespondRequest, SpeakRequest, TranslateRequest


class Fault(Exception):
    def __init__(self, status, code, message):
        self.status = status
        self.detail = dict(code=code, message=message, retryable=status >= 500 or status == 429)


DEMO = Path(__file__).with_name("demo.html")


def invalid():
    return Fault(400, "bad_request", "Invalid request or options.")


def options(data):
    if isinstance(data, dict) and data.get("mode", "polish") not in ("polish", "transcribe", "translate", "respond"):
        raise Fault(400, "unsupported_option", "Unsupported mode.")
    try:
        opts = Options.model_validate(data)
    except ValueError:
        raise invalid() from None
    if (opts.mode == "translate" and not opts.output_language) or (
            opts.output_language and (opts.mode not in ("translate", "respond") or opts.output_language not in prompts.LANGUAGES)):
        raise Fault(400, "unsupported_option", "translate needs a supported output_language; respond may take one; other modes none.")
    if not opts.request_id:
        opts.request_id = uuid.uuid4().hex
    return opts


def wav(pcm):
    out = io.BytesIO()
    with wave.open(out, "wb") as stream:
        stream.setparams((1, 2, 16000, 0, "NONE", ""))
        stream.writeframes(pcm)
    return out.getvalue()


async def decode(source, seconds):
    # Fast path: the contract's preferred format (PCM16, 16 kHz, mono WAV) needs no ffmpeg (~35 ms saved).
    cap = seconds * 32000 + 65536
    data = await source.read(cap + 1)
    try:
        with wave.open(io.BytesIO(data)) as stream:
            if stream.getparams()[:3] == (1, 2, 16000) and stream.getcomptype() == "NONE":
                pcm = stream.readframes(stream.getnframes())
                if len(data) > cap or len(pcm) > seconds * 32000:
                    raise Fault(413, "audio_too_long", "Audio exceeds the configured duration.")
                return pcm
    except (wave.Error, EOFError):
        pass
    await source.seek(0)
    # Only pipe input is permitted, including for nested FFmpeg protocols.
    proc = await asyncio.create_subprocess_exec(
        "ffmpeg", "-nostdin", "-v", "error", "-xerror", "-protocol_whitelist", "pipe",
        "-i", "pipe:0", "-map", "0:a:0", "-t", str(seconds + 1), "-ac", "1", "-ar",
        "16000", "-f", "s16le", "pipe:1", stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL)
    async def feed():
        try:
            while chunk := await source.read(65536):
                proc.stdin.write(chunk)
                await proc.stdin.drain()
        except (BrokenPipeError, ConnectionResetError):
            pass
        finally:
            proc.stdin.close()

    writer = asyncio.create_task(feed())
    try:
        async with asyncio.timeout(max(30, seconds)):
            pcm = await proc.stdout.read()
            await proc.wait()
            await writer
    except TimeoutError:
        raise Fault(415, "bad_audio", "Audio decoding timed out.") from None
    finally:
        if proc.returncode is None:
            proc.kill()
            await proc.stdout.read()
            await proc.wait()
        writer.cancel()
        await asyncio.gather(writer, return_exceptions=True)
    if len(pcm) > seconds * 32000:
        raise Fault(413, "audio_too_long", "Audio exceeds the configured duration.")
    if proc.returncode:
        raise Fault(415, "bad_audio", "Cannot decode audio.")
    return pcm


def create_app(transport=None):
    host = os.getenv("OPENVOICE_HOST", "127.0.0.1")
    token = os.getenv("OPENVOICE_TOKEN", "")
    if host != "127.0.0.1" and not token:
        raise ValueError("Set OPENVOICE_TOKEN for a non-loopback listener.")
    urls = {k: os.getenv(f"OPENVOICE_{k.upper()}_URL", f"http://127.0.0.1:{port}").rstrip("/")
            for k, port in (("asr", 8100), ("llm", 8101))}
    models = {"asr": os.getenv("OPENVOICE_ASR_MODEL", "Qwen/Qwen3-ASR-1.7B"),
              "llm": os.getenv("OPENVOICE_LLM_MODEL", "Qwen/Qwen3-4B-Instruct-2507")}
    # Optional faster speech model, chosen per request with speed="fast" (e.g. a 4-bit Qwen3-ASR, T17).
    if os.getenv("OPENVOICE_ASR_FAST_URL"):
        urls["asr_fast"] = os.environ["OPENVOICE_ASR_FAST_URL"].rstrip("/")
        models["asr_fast"] = os.getenv("OPENVOICE_ASR_FAST_MODEL", "Qwen3-ASR-1.7B-4bit")
    # Translation model (e.g. tencent/Hy-MT2-7B); defaults to the polish LLM so translate works with one LLM.
    urls["mt"] = os.getenv("OPENVOICE_MT_URL", urls["llm"]).rstrip("/")
    models["mt"] = os.getenv("OPENVOICE_MT_MODEL", models["llm"])
    # Text-to-speech (vLLM-Omni /v1/audio/speech, e.g. Qwen3-TTS). Empty: /v1/speak is off.
    tts_url = os.getenv("OPENVOICE_TTS_URL", "").rstrip("/")
    models["tts"] = os.getenv("OPENVOICE_TTS_MODEL", "Qwen/Qwen3-TTS-12Hz-0.6B-CustomVoice")
    # Full-duplex model (vLLM-Omni /v1/realtime). Empty: /v1/converse is off.
    duplex_url = os.getenv("OPENVOICE_DUPLEX_URL", "").rstrip("/")
    limit = int(os.getenv("OPENVOICE_MAX_AUDIO_SECONDS", "600"))
    capacity = int(os.getenv("OPENVOICE_MAX_SESSIONS", "4"))
    if min(limit, capacity) < 1:
        raise ValueError("Duration and session limits must be positive.")
    cache, pending = {}, {}
    active = 0

    @asynccontextmanager
    async def lifespan(app):
        async with httpx.AsyncClient(transport=transport, timeout=60, trust_env=False) as client:
            app.state.client = client
            yield
        cache.clear()

    app = FastAPI(lifespan=lifespan, docs_url=None, redoc_url=None, openapi_url=None)

    def auth(conn, query=False):
        header = conn.headers.get("authorization", "")
        supplied = header[7:] if header[:7].lower() == "bearer " else ""
        if query and not supplied:
            supplied = conn.query_params.get("token", "")
        local = conn.scope.get("server", (None,))[0] == "127.0.0.1"
        if (token and not hmac.compare_digest(supplied.encode(), token.encode())) or (not token and not local):
            raise Fault(401, "unauthorized", "Bearer token required.")

    @contextmanager
    def slot():
        nonlocal active
        if active >= capacity:
            raise Fault(429, "rate_limited", "Too many active sessions.")
        active += 1
        try:
            yield
        finally:
            active -= 1

    @app.exception_handler(Fault)
    async def failure(request, exc):
        return JSONResponse({"error": exc.detail}, status_code=exc.status,
                            headers={"Retry-After": "1"} if exc.status == 429 else {})

    @app.exception_handler(Exception)
    async def internal(request, exc):
        return JSONResponse({"error": Fault(500, "internal", "Gateway error.").detail}, status_code=500)

    @app.get("/demo")
    async def demo(request: Request):
        auth(request)  # same rule as the API: open on 127.0.0.1, token elsewhere
        return Response(DEMO.read_bytes(), media_type="text/html")

    async def probe_duplex():
        # ws(s)://host:port/... -> http(s)://host:port/health
        base = duplex_url.replace("ws", "http", 1).split("/v1/")[0]
        try:
            return (await app.state.client.get(base + "/health", timeout=3)).status_code == 200
        except httpx.HTTPError:
            return False

    @app.get("/health")
    async def duplex_health(request: Request):
        """vLLM-Omni's health path, so stock realtime clients can use the gateway as their server."""
        auth(request)
        ok = bool(duplex_url) and await probe_duplex()
        return Response(status_code=200 if ok else 503)

    @app.get("/v1/health")
    async def health(request: Request):
        auth(request)
        async def probe(k):
            try:
                response = await app.state.client.get(urls[k] + "/v1/models", timeout=3)
                response.raise_for_status()
                return any(row["id"] == models[k] for row in response.json()["data"])
            except (httpx.HTTPError, KeyError, TypeError, ValueError):
                return False
        asr, llm = await asyncio.gather(probe("asr"), probe("llm"))
        backends = {k: dict(ok=ok, model=models[k]) for k, ok in (("asr", asr), ("llm", llm))}
        if "asr_fast" in urls:
            backends["asr_fast"] = dict(ok=await probe("asr_fast"), model=models["asr_fast"])
        if (urls["mt"], models["mt"]) != (urls["llm"], models["llm"]):
            backends["mt"] = dict(ok=await probe("mt"), model=models["mt"])
        if duplex_url:
            backends["duplex"] = dict(ok=await probe_duplex())
        return dict(status=("down" if not asr else "ok" if llm else "degraded"), version="0.1.0", backends=backends)

    @app.get("/v1/capabilities")
    async def capabilities(request: Request):
        auth(request)
        return dict(contract="0.3", modes=["transcribe", "polish", "translate"],
                    speeds=["accurate", "fast"] if "asr_fast" in urls else ["accurate"],
                    output_languages=sorted(prompts.LANGUAGES), speak=dict(available=bool(tts_url)), languages=["auto", "en", "zh"],
                    streaming=dict(available=True, partials=False), max_audio_seconds=limit,
                    max_dictionary_terms=500, audio_formats=["wav", "pcm_s16le", "m4a", "webm", "mp3"],
                    converse=dict(available=bool(duplex_url), protocol="openai-realtime+vllm-omni-duplex"))

    async def translate(text, target, dictionary):
        """Returns (translation, None) or (None, warning). Never raises for model trouble: callers keep the source."""
        try:
            r = await app.state.client.post(urls["mt"] + "/v1/chat/completions", json={
                "model": models["mt"], "messages": prompts.translation(text, target, dictionary),
                "temperature": 0, "max_tokens": 1024})
            r.raise_for_status()
            choice = r.json()["choices"][0]
            candidate = choice["message"]["content"]
            if choice.get("finish_reason", "stop") != "stop" or not prompts.translated(text, candidate):
                raise ValueError
            return candidate.strip(), None
        except (httpx.HTTPError, ValueError, IndexError, KeyError, TypeError):
            return None, "translate_failed"

    async def respond(raw, opts, emit=None):
        """Voxt-style Ask/Rewrite: the LLM answers the spoken request, calling tools when it needs to.
        The model is streamed: each piece of the answer is passed to `emit("delta", ...)` as it is written.
        Returns (text or None, tool calls made)."""
        emit = emit or (lambda kind, data: asyncio.sleep(0))
        messages, calls = prompts.respond(raw, opts), []
        try:
            for _ in range(3):  # at most two tool rounds, then a final answer
                text, pending = "", {}
                async with app.state.client.stream("POST", urls["llm"] + "/v1/chat/completions", json={
                        "model": models["llm"], "messages": messages, "temperature": 0, "max_tokens": 400,
                        "tools": tools.SPECS, "stream": True}) as r:
                    r.raise_for_status()
                    async for line in r.aiter_lines():
                        if not line.startswith("data: ") or line == "data: [DONE]":
                            continue
                        delta = json.loads(line[6:])["choices"][0].get("delta") or {}
                        if delta.get("content"):
                            # shortcut: drops Markdown bold the model still emits sometimes; a "*" split across pieces can slip through.
                            delta["content"] = delta["content"].replace("**", "")
                            text += delta["content"]
                            if text.strip():  # hold back leading whitespace a tool call might follow
                                await emit("delta", dict(text=delta["content"]))
                        for part in delta.get("tool_calls") or []:
                            call = pending.setdefault(part.get("index", 0), dict(id="", name="", arguments=""))
                            call["id"] = part.get("id") or call["id"]
                            call["name"] += (part.get("function") or {}).get("name") or ""
                            call["arguments"] += (part.get("function") or {}).get("arguments") or ""
                if not pending:
                    return text.strip() or None, calls
                messages.append({"role": "assistant", "content": text, "tool_calls": [
                    {"id": c["id"], "type": "function", "function": {"name": c["name"], "arguments": c["arguments"]}}
                    for c in pending.values()]})
                for c in pending.values():
                    try:
                        args = json.loads(c["arguments"] or "{}")
                    except ValueError:
                        args = {}
                    await emit("tool", dict(name=c["name"], arguments=args))
                    t = time.monotonic()
                    result = await tools.run(app.state.client, c["name"], args)
                    calls.append(dict(name=c["name"], arguments=args, ms=round((time.monotonic()-t)*1000)))
                    messages.append({"role": "tool", "tool_call_id": c["id"], "content": result})
        except (httpx.HTTPError, ValueError, IndexError, KeyError, TypeError):
            pass
        return None, calls

    async def process(opts, pcm, start, decode_ms, emit=None):
        if opts.speed == "fast" and "asr_fast" not in urls:
            raise Fault(400, "unsupported_option", "This gateway has no fast speech model.")
        warnings, extra = [], {}
        raw, text, language = "", "", opts.language
        timings = dict(decode=decode_ms, asr=0, polish=0)
        asr = "asr_fast" if opts.speed == "fast" else "asr"
        used = {"asr": models[asr]}
        if pcm and pcm.count(0) != len(pcm):
            t = time.monotonic()
            data = {"model": models[asr]}
            if opts.language != "auto":
                data["language"] = opts.language
            if opts.dictionary:
                data["prompt"] = ", ".join(item.term for item in opts.dictionary)
            try:
                r = await app.state.client.post(urls[asr] + "/v1/audio/transcriptions", data=data,
                                                files={"file": ("audio.wav", wav(pcm), "audio/wav")})
                if r.status_code == 503:
                    raise Fault(503, "backend_unavailable", "Recognizer is unavailable.")
                r.raise_for_status()
                body = r.json()
                raw = body["text"]
                if not isinstance(raw, str):
                    raise ValueError
                if "<asr_text>" in raw and raw.startswith("language "):
                    prefix, raw = raw.split("<asr_text>", 1)
                    language = {"English": "en", "Chinese": "zh"}.get(prefix[9:].strip(), language)
                raw = raw.strip()
                if isinstance(body.get("language"), str):
                    language = body["language"]
            except httpx.RequestError:
                raise Fault(503, "backend_unavailable", "Recognizer could not be reached.") from None
            except (httpx.HTTPStatusError, ValueError, KeyError, TypeError):
                raise Fault(502, "asr_failed", "Recognizer returned an invalid response.") from None
            timings["asr"] = round((time.monotonic()-t)*1000)
            if emit:
                await emit("transcript", dict(raw=raw.strip(), language=language))
            if language == "auto":
                warnings.append("language_uncertain")
        text = raw
        if opts.mode == "polish" and raw and not prompts.needs_polish(raw, opts):
            warnings.append("polish_not_needed")  # nothing for the model to fix: skip ~190 ms
        elif opts.mode == "polish" and raw:
            t = time.monotonic()
            used["llm"] = models["llm"]
            try:
                r = await app.state.client.post(urls["llm"] + "/v1/chat/completions", json={
                    "model": models["llm"], "messages": prompts.messages(raw, opts), "temperature": 0})
                r.raise_for_status()
                choice = r.json()["choices"][0]
                candidate = choice["message"]["content"]
                if choice.get("finish_reason", "stop") != "stop" or not prompts.accepted(raw, candidate, opts.dictionary):
                    raise ValueError
                text = candidate.strip()
            except (httpx.HTTPError, ValueError, IndexError, KeyError, TypeError):
                warnings.append("polish_failed")
            timings["polish"] = round((time.monotonic()-t)*1000)
        elif opts.mode == "polish":
            warnings.append("polish_skipped_empty")
        if opts.mode == "respond" and raw:
            t = time.monotonic()
            used["llm"] = models["llm"]
            text, calls = await respond(raw, opts, emit)
            if text is None:
                text = ""
                warnings.append("respond_failed")
            timings["respond"] = round((time.monotonic()-t)*1000)
            extra["tool_calls"] = calls
        if opts.mode == "translate" and raw:
            # Translate the raw transcript: polishing first risks answering or changing the language (T9).
            t = time.monotonic()
            used["mt"] = models["mt"]
            translation, problem = await translate(raw, opts.output_language, opts.dictionary)
            text = translation or raw
            if problem:
                warnings.append(problem)
            timings["translate"] = round((time.monotonic()-t)*1000)
        timings["total"] = round((time.monotonic()-start)*1000)
        return dict(request_id=opts.request_id, mode=opts.mode, raw=raw, text=text, language=language,
                    warnings=warnings, timings_ms=timings, models=used, **extra)

    async def finish(opts, audio, start):
        key = opts.request_id
        if key in cache:
            return cache[key]
        if key in pending:
            await pending[key].wait()
            return await finish(opts, audio, start)
        done = pending[key] = asyncio.Event()
        try:
            t = time.monotonic()
            if isinstance(audio, bytearray):
                pcm = bytes(audio)
            elif audio.size == 0:
                pcm = b""
            else:
                pcm = await decode(audio, limit)
            result = await process(opts, pcm, start, round((time.monotonic()-t)*1000))
            cache[key] = result
            asyncio.get_running_loop().call_later(600, cache.pop, key, None)
            return result
        finally:
            pending.pop(key)
            done.set()

    @app.post("/v1/translate")
    async def translate_text(request: Request):
        auth(request)
        start = time.monotonic()
        with slot():
            try:
                req = TranslateRequest.model_validate_json(await request.body())
            except ValueError:
                raise invalid() from None
            if req.output_language not in prompts.LANGUAGES:
                raise Fault(400, "unsupported_option", "Unsupported output_language.")
            translation, problem = await translate(req.text, req.output_language, req.dictionary)
            if problem:
                raise Fault(502, "mt_failed", "The translation model returned no usable translation.")
            ms = round((time.monotonic()-start)*1000)
            return dict(request_id=req.request_id or uuid.uuid4().hex, source=req.text, text=translation,
                        output_language=req.output_language, warnings=[], timings_ms=dict(translate=ms, total=ms),
                        models=dict(mt=models["mt"]))

    @app.post("/v1/speak")
    async def speak(request: Request):
        auth(request)
        if not tts_url:
            raise Fault(503, "backend_unavailable", "Text-to-speech is not configured on this gateway.")
        with slot():
            try:
                req = SpeakRequest.model_validate_json(await request.body())
            except ValueError:
                raise invalid() from None
            body = dict(model=models["tts"], input=req.input, response_format=req.response_format)
            body.update({k: v for k, v in req.model_dump(include={"voice", "language", "instructions"}).items() if v})
            try:
                r = await app.state.client.post(tts_url + "/v1/audio/speech", json=body, timeout=120)
                r.raise_for_status()
            except httpx.RequestError:
                raise Fault(503, "backend_unavailable", "Text-to-speech could not be reached.") from None
            except httpx.HTTPStatusError:
                raise Fault(502, "tts_failed", "Text-to-speech returned an error.") from None
            return Response(r.content, media_type=r.headers.get("content-type", "audio/wav"))

    def sse(work):
        """Run `work(emit)` and stream its events as server-sent events; the last one is `final` or `error`."""
        async def events():
            queue = asyncio.Queue()
            async def emit(kind, data):
                await queue.put((kind, data))
            async def run():
                try:
                    with slot():
                        await emit("final", await work(emit))
                except Fault as fault:
                    await emit("error", fault.detail)
                except Exception:
                    await emit("error", Fault(500, "internal", "Gateway error.").detail)
            task = asyncio.create_task(run())
            try:
                while True:
                    kind, data = await queue.get()
                    yield f"event: {kind}\ndata: {json.dumps(data, ensure_ascii=False)}\n\n"
                    if kind in ("final", "error"):
                        break
            finally:
                task.cancel()
        return StreamingResponse(events(), media_type="text/event-stream", headers={"Cache-Control": "no-cache"})

    @app.post("/v1/dictate")
    async def dictate(request: Request, stream: bool = False):
        auth(request)
        start = time.monotonic()
        if stream:
            # The upload closes when the form does, so decode it now; recognition and the answer stream.
            try:
                async with request.form(max_files=1, max_fields=1) as form:
                    audio = form.get("audio")
                    if not isinstance(audio, UploadFile):
                        raise invalid()
                    opts = options(json.loads(form.get("options", "{}")))
                    t = time.monotonic()
                    pcm = b"" if audio.size == 0 else await decode(audio, limit)
            except (ValueError, TypeError, HTTPException):
                raise invalid() from None
            decode_ms = round((time.monotonic()-t)*1000)
            return sse(lambda emit: process(opts, pcm, start, decode_ms, emit))
        with slot():
            try:
                async with request.form(max_files=1, max_fields=1) as form:
                    audio = form.get("audio")
                    if not isinstance(audio, UploadFile):
                        raise invalid()
                    opts = options(json.loads(form.get("options", "{}")))
                    return await finish(opts, audio, start)
            except (ValueError, TypeError, HTTPException):
                raise invalid() from None

    @app.post("/v1/respond")
    async def respond_text(request: Request, stream: bool = False):
        """Typed request or follow-up in respond mode: same answers and tools as speech, without audio."""
        auth(request)
        try:
            req = RespondRequest.model_validate_json(await request.body())
        except ValueError:
            raise invalid() from None
        opts = options(dict(mode="respond", request_id=req.request_id, output_language=req.output_language,
                            history=[t.model_dump() for t in req.history], context=req.context.model_dump()))
        async def work(emit=None):
            start = time.monotonic()
            text, calls = await respond(req.text, opts, emit)
            return dict(request_id=opts.request_id, mode="respond", raw=req.text, text=text or "",
                        warnings=[] if text else ["respond_failed"], tool_calls=calls,
                        timings_ms=dict(respond=round((time.monotonic()-start)*1000)), models=dict(llm=models["llm"]))
        if stream:
            return sse(work)
        with slot():
            return await work()

    @app.websocket("/v1/dictate/stream")
    async def stream(ws: WebSocket):
        await ws.accept()
        try:
            auth(ws, query=True)
            with slot():
                async with asyncio.timeout(30):
                    first = await ws.receive()
                if first["type"] == "websocket.disconnect":
                    return
                msg = json.loads(first.get("text") or "null")
                if not isinstance(msg, dict) or msg.get("type") != "start" or msg.get("audio") != dict(
                        encoding="pcm_s16le", sample_rate=16000, channels=1):
                    raise invalid()
                opts = options(msg.get("options", {}))
                await ws.send_json(dict(type="ready", request_id=opts.request_id))
                pcm = bytearray()
                while True:
                    frame = await asyncio.wait_for(ws.receive(), timeout=30)
                    if frame["type"] == "websocket.disconnect":
                        return
                    chunk = frame.get("bytes")
                    if chunk is not None:
                        if not 640 <= len(chunk) <= 6400 or len(chunk) % 2:
                            raise invalid()
                        if len(pcm) + len(chunk) > limit * 32000:
                            raise Fault(413, "audio_too_long", "Audio exceeds the configured duration.")
                        pcm.extend(chunk)
                        continue
                    msg = json.loads(frame.get("text") or "null")
                    if msg == {"type": "cancel"}:
                        await ws.send_json(dict(type="cancelled"))
                    elif msg == {"type": "stop"}:
                        result = await finish(opts, pcm, time.monotonic())
                        await ws.send_json(dict(type="final", result=result))
                    else:
                        raise invalid()
                    await ws.close()
                    return
        except WebSocketDisconnect:
            return
        except Exception as exc:
            await ws_fail(ws, exc)

    @app.websocket("/v1/realtime")  # vLLM-Omni's path: stock clients (e.g. Haru's web demo) need no patch
    @app.websocket("/v1/converse")
    async def converse(ws: WebSocket):
        """Full-duplex conversation: relays the vLLM-Omni realtime protocol (JSON text frames) both ways.

        The gateway adds auth and session limits; message contents pass through unchanged (contract v0.2).
        """
        await ws.accept()
        try:
            auth(ws, query=True)
            if not duplex_url:
                raise Fault(503, "backend_unavailable", "Full-duplex is not configured on this gateway.")
            with slot():
                try:
                    upstream = await ws_connect(duplex_url, max_size=8 * 2**20, open_timeout=10)
                except (OSError, TimeoutError, WebSocketException):
                    raise Fault(503, "backend_unavailable", "The full-duplex model is not reachable.")
                async with upstream:
                    async def client_to_model():
                        while True:
                            frame = await ws.receive()
                            if frame["type"] == "websocket.disconnect":
                                return
                            if frame.get("text") is None:
                                raise invalid()  # the realtime protocol is JSON text frames only
                            await upstream.send(frame["text"])

                    async def model_to_client():
                        async for message in upstream:
                            await ws.send_text(message if isinstance(message, str) else message.decode())

                    tasks = [asyncio.create_task(client_to_model()), asyncio.create_task(model_to_client())]
                    done, pending = await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
                    for task in pending:
                        task.cancel()
                    await asyncio.gather(*pending, return_exceptions=True)
                    for task in done:
                        task.result()  # re-raise a relay failure
            await ws.close()
        except WebSocketDisconnect:
            return
        except WebSocketException:
            await ws_fail(ws, Fault(503, "backend_unavailable", "The full-duplex model closed the connection."))
        except Exception as exc:
            await ws_fail(ws, exc)

    async def ws_fail(ws, exc):
        if isinstance(exc, Fault):
            fault = exc
        elif isinstance(exc, (TimeoutError, ValueError, TypeError)):
            fault = invalid()
        else:
            fault = Fault(500, "internal", "Gateway error.")
        try:
            await ws.send_json(dict(type="error", error=fault.detail))
            await ws.close(code=1011 if fault.status >= 500 else 1008)
        except (RuntimeError, WebSocketDisconnect):
            pass  # the client is already gone
    return app
