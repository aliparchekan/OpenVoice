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
from fastapi import FastAPI, Request
from fastapi.responses import JSONResponse
from starlette.datastructures import UploadFile
from starlette.exceptions import HTTPException

from .. import router
from .options import Options

# Transcription only for now; clean-up, translation and answers arrive with the PRs that follow.
MODES = ("transcribe",)


class Fault(Exception):
    def __init__(self, status, code, message):
        self.status = status
        self.detail = dict(code=code, message=message, retryable=status >= 500 or status == 429)


def invalid():
    return Fault(400, "bad_request", "Invalid request or options.")


UPLOAD_SECONDS = 60  # longest a request body may take to arrive
KEEP_SECONDS, KEEP_MAX = 600, 1000  # finished results kept for retries: how long, and at most how many


class BodyLimit:
    """Stops a request body at `limit` bytes or UPLOAD_SECONDS while it arrives. Multipart parsing would
    otherwise write the whole upload to temporary files before any check on the audio runs."""

    def __init__(self, app, limit):
        self.app, self.limit = app, limit

    async def __call__(self, scope, receive, send):
        if scope["type"] != "http":
            return await self.app(scope, receive, send)
        length = dict(scope["headers"]).get(b"content-length", b"0")
        if length.isdigit() and int(length) > self.limit:
            return await JSONResponse({"error": too_long().detail}, status_code=413)(scope, receive, send)
        size, done, deadline = 0, False, time.monotonic() + UPLOAD_SECONDS

        async def limited():
            nonlocal size, done
            if done:  # the body is in; later receives only watch for a disconnect
                return await receive()
            try:
                async with asyncio.timeout(max(0, deadline - time.monotonic())):
                    message = await receive()
            except TimeoutError:
                raise Fault(408, "upload_timeout", "The upload took too long.") from None
            if message["type"] == "http.request":
                size += len(message.get("body", b""))
                if size > self.limit:
                    raise too_long()
                done = not message.get("more_body", False)
            return message

        await self.app(scope, limited, send)


def too_long():
    return Fault(413, "audio_too_long", "Audio exceeds the configured duration.")


def options(data):
    if isinstance(data, dict) and data.get("mode", "transcribe") not in MODES:
        raise Fault(400, "unsupported_option", "Unsupported mode.")
    try:
        opts = Options.model_validate(data)
    except ValueError:
        raise invalid() from None
    if opts.output_language:
        raise Fault(400, "unsupported_option", "output_language needs translate or respond mode.")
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
    routes = router.load()
    urls = {k: r.url for k, r in routes.items()}
    models = {k: r.model for k, r in routes.items()}
    limit = int(os.getenv("OPENVOICE_MAX_AUDIO_SECONDS", "600"))
    capacity = int(os.getenv("OPENVOICE_MAX_SESSIONS", "4"))
    if min(limit, capacity) < 1:
        raise ValueError("Duration and session limits must be positive.")
    cache, pending = {}, {}  # cache: request_id -> (expiry, result), oldest first

    def kept(key):
        entry = cache.get(key)
        return entry[1] if entry and entry[0] > time.monotonic() else None

    def keep(key, result):
        now = time.monotonic()
        cache.pop(key, None)  # an expired entry is replaced at the end, keeping the order by expiry
        while cache and (len(cache) >= KEEP_MAX or next(iter(cache.values()))[0] <= now):
            del cache[next(iter(cache))]  # the oldest goes: memory stays bounded however many ids arrive
        cache[key] = (now + KEEP_SECONDS, result)
        return result
    active = 0

    @asynccontextmanager
    async def lifespan(app):
        async with httpx.AsyncClient(transport=transport, timeout=60, trust_env=False) as client:
            app.state.client = client
            yield
        cache.clear()

    app = FastAPI(lifespan=lifespan, docs_url=None, redoc_url=None, openapi_url=None)
    app.add_middleware(BodyLimit, limit=limit * 32000 + 1024 * 1024)  # PCM at the duration limit, plus room for the form

    def auth(conn, query=False):
        header = conn.headers.get("authorization", "")
        supplied = header[7:] if header[:7].lower() == "bearer " else ""
        if query and not supplied:
            supplied = conn.query_params.get("token", "")
        local = conn.scope.get("server", (None,))[0] == "127.0.0.1"
        if (token and not hmac.compare_digest(supplied.encode(), token.encode())) or (not token and not local):
            raise Fault(401, "unauthorized", "Bearer token required.")
        # Without a token, only this host's own pages may call it: any web page the user opens can reach
        # 127.0.0.1, and a rebound DNS name (evil.example -> 127.0.0.1) would look same-origin.
        host, origin = conn.headers.get("host", ""), conn.headers.get("origin")
        if not token and (host.rsplit(":", 1)[0] not in ("127.0.0.1", "localhost", "[::1]")
                          or origin is not None and origin.split("://", 1)[-1] != host):
            raise Fault(403, "forbidden_origin", "Requests from other web pages need the host's token.")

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
        return JSONResponse({"error": Fault(500, "internal", "Host error.").detail}, status_code=500)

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
        backends = {k: dict(ok=await probe(k), model=models[k]) for k in ("asr", "asr_fast") if k in urls}
        return dict(status="ok" if backends["asr"]["ok"] else "down", version="0.1.0", backends=backends)

    @app.get("/v1/capabilities")
    async def capabilities(request: Request):
        auth(request)
        return dict(contract="0.7", modes=list(MODES), listen=dict(available=False, speakers=False, speaker_model=None),
                    speeds=["accurate", "fast"] if "asr_fast" in urls else ["accurate"], languages=["auto", "en", "zh"], max_audio_seconds=limit,
                    max_dictionary_terms=500, audio_formats=["wav", "m4a", "webm", "mp3"])

    async def process(opts, pcm, start, decode_ms):
        if opts.speed == "fast" and "asr_fast" not in urls:
            raise Fault(400, "unsupported_option", "This host has no fast speech model.")
        warnings = []
        raw, language = "", opts.language
        timings = dict(decode=decode_ms, asr=0)
        asr = "asr_fast" if opts.speed == "fast" else "asr"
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
            if language == "auto":
                warnings.append("language_uncertain")
        timings["total"] = round((time.monotonic()-start)*1000)
        return dict(request_id=opts.request_id, mode=opts.mode, raw=raw, text=raw, language=language,
                    warnings=warnings, timings_ms=timings, models=dict(asr=models[asr]))

    async def finish(opts, audio, start):
        """A retry with the same request_id within 10 minutes gets the kept result, not a second recognition."""
        key = opts.request_id
        if (result := kept(key)) is not None:
            return result
        if key in pending:
            await pending[key].wait()
            return await finish(opts, audio, start)
        done = pending[key] = asyncio.Event()
        try:
            t = time.monotonic()
            pcm = b"" if audio.size == 0 else await decode(audio, limit)
            return keep(key, await process(opts, pcm, start, round((time.monotonic()-t)*1000)))
        finally:
            pending.pop(key)
            done.set()

    @app.post("/v1/dictate")
    async def dictate(request: Request):
        auth(request)
        start = time.monotonic()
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

    return app
