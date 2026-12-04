import asyncio
import hmac
import io
import json
import os
import time
import unicodedata
import uuid
import wave
from contextlib import AsyncExitStack, asynccontextmanager, contextmanager

import httpx
from fastapi import FastAPI, Request, WebSocket, WebSocketDisconnect
from fastapi.responses import JSONResponse, Response, StreamingResponse
from starlette.datastructures import UploadFile
from starlette.exceptions import HTTPException

from .. import router
from . import prompts, tools
from pathlib import Path

from .options import Options, RespondRequest, TranslateRequest, Turn
from . import diarizer, speakers, vad as vad_module
from .mcp_tools import MCPTools


class Fault(Exception):
    def __init__(self, status, code, message):
        self.status = status
        self.detail = dict(code=code, message=message, retryable=status >= 500 or status == 429)


DEMO = Path(__file__).resolve().parents[2] / "client" / "demo" / "index.html"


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


def spoken_by(text, speaker, tag="Speaker"):
    """A turn as the model sees it in a labelled session: "[Speaker Ali] I like pizza", and its reply "[To Ali] ...".
    With "Ali: ..." the model wrote lines for the other speaker and believed them; without the [To ...] tags on its own
    replies it sometimes answered "I prefer sushi" as if it were the speaker."""
    return f"[{tag} {speaker.get('name') or speaker['id']}] {text}" if speaker else text


def create_app(transport=None, vad_factory=None, mcp=None, speaker_factory=None, speaker_embedder=None):
    """vad_factory: makes one voice-activity scorer per listening session (tests inject a fake).
    speaker_embedder: PCM -> voiceprint for voice enrolment (tests inject a fake; default: the speaker model).
    mcp: MCP tools to offer in respond mode; by default the servers listed in the OPENVOICE_MCP file."""
    vad_factory = vad_factory or vad_module.SileroVAD
    host = os.getenv("OPENVOICE_HOST", "127.0.0.1")
    token = os.getenv("OPENVOICE_TOKEN", "")
    if host != "127.0.0.1" and not token:
        raise ValueError("Set OPENVOICE_TOKEN for a non-loopback listener.")
    routes = router.load()
    urls = {k: r.url for k, r in routes.items()}
    models = {k: r.model for k, r in routes.items()}
    # Respond-mode tools send their query off the device: opt-in only (Local First, AGENTS.md).
    tools_on = os.getenv("OPENVOICE_TOOLS") == "1"
    limit = int(os.getenv("OPENVOICE_MAX_AUDIO_SECONDS", "600"))
    capacity = int(os.getenv("OPENVOICE_MAX_SESSIONS", "4"))
    if min(limit, capacity) < 1:
        raise ValueError("Duration and session limits must be positive.")
    cache, pending = {}, {}
    speaker_jobs = set()  # Threads can finish after a client disconnects.
    active = 0
    mcp_tools = mcp or MCPTools()
    confirmations = {}  # confirm id -> Future[bool], while an action waits for the user

    @asynccontextmanager
    async def lifespan(app):
        async with httpx.AsyncClient(transport=transport, timeout=60, trust_env=False) as client, AsyncExitStack() as stack:
            app.state.client = client
            if mcp is None and os.getenv("OPENVOICE_MCP"):
                await mcp_tools.start(os.environ["OPENVOICE_MCP"], stack)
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

    @app.get("/demo")
    async def demo(request: Request):
        auth(request)  # same rule as the API: open on 127.0.0.1, token elsewhere
        return Response(DEMO.read_bytes(), media_type="text/html")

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
        return dict(status=("down" if not asr else "ok" if llm else "degraded"), version="0.1.0", backends=backends)

    @app.get("/v1/capabilities")
    async def capabilities(request: Request):
        auth(request)
        return dict(contract="0.6", modes=["transcribe", "polish", "translate", "respond"],
                    listen=dict(available=vad_module.MODEL.is_file(), vad="silero", vad_models=["silero", "level"],
                                speakers=speaker_factory is not None or diarizer.available() or speakers.available(),
                                speaker_model=(diarizer.MODEL_ID if diarizer.available() else speakers.MODEL_ID
                                               if speakers.available() else None)),
                    speeds=["accurate", "fast"] if "asr_fast" in urls else ["accurate"],
                    output_languages=sorted(prompts.LANGUAGES), tools=dict(enabled=tools_on, mcp=sorted(mcp_tools.tools)), languages=["auto", "en", "zh"],
                    streaming=dict(available=True, partials=False), max_audio_seconds=limit,
                    max_dictionary_terms=500, audio_formats=["wav", "pcm_s16le", "m4a", "webm", "mp3"])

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

    async def respond(raw, opts, emit=None, speakers=False):
        """Answers the spoken request (or rewrites the selected text), calling tools when it needs to.
        The model is streamed: each piece of the answer is passed to `emit("delta", ...)` as it is written.
        Returns (text or None, tool calls made)."""
        can_ask, emit = emit is not None, emit or (lambda kind, data: asyncio.sleep(0))
        specs = (tools.SPECS if tools_on else []) + mcp_tools.specs
        offered = {t["function"]["name"] for t in specs}
        messages, calls = prompts.respond(raw, opts, actions=bool(mcp_tools.specs), speakers=speakers), []
        try:
            for turn in range(3):  # at most two tool rounds, then a final answer without tools
                text, shown, pending, last = "", 0, {}, turn == 2
                async with app.state.client.stream("POST", urls["llm"] + "/v1/chat/completions", json={
                        "model": models["llm"], "messages": messages, "temperature": 0, "max_tokens": 400,
                        "stream": True, **({"tools": specs} if specs and not last else {})}) as r:
                    r.raise_for_status()
                    async for line in r.aiter_lines():
                        if not line.startswith("data: ") or line == "data: [DONE]":
                            continue
                        delta = json.loads(line[6:])["choices"][0].get("delta") or {}
                        if delta.get("content"):
                            # shortcut: drops Markdown bold the model still emits sometimes; a "*" split across pieces can slip through.
                            delta["content"] = delta["content"].replace("**", "")
                            text += delta["content"]
                            visible = prompts.untag(text) if speakers else text
                            if visible.strip() and len(visible) > shown:  # hold back leading whitespace a tool call might follow
                                await emit("delta", dict(text=visible[shown:]))
                                shown = len(visible)
                        for part in delta.get("tool_calls") or []:
                            call = pending.setdefault(part.get("index", 0), dict(id="", name="", arguments=""))
                            call["id"] = part.get("id") or call["id"]
                            call["name"] += (part.get("function") or {}).get("name") or ""
                            call["arguments"] += (part.get("function") or {}).get("arguments") or ""
                if last:
                    pending = {}
                written = not last and not pending and prompts.text_call(text, {t["function"]["name"]: t["function"]["parameters"] for t in specs})
                if written:
                    pending, text = {0: dict(id="call-from-text", name=written[0], arguments=json.dumps(written[1]))}, ""
                if not pending:
                    return prompts.tidy(prompts.untag(text) if speakers else text) or None, calls  # deltas were a preview; final text is what to insert
                messages.append({"role": "assistant", "content": text, "tool_calls": [
                    {"id": c["id"], "type": "function", "function": {"name": c["name"], "arguments": c["arguments"]}}
                    for c in pending.values()]})
                for c in pending.values():
                    try:
                        args = json.loads(c["arguments"] or "{}")
                    except ValueError:
                        args = {}
                    if c["name"] not in offered:  # e.g. web_search written by the model with OPENVOICE_TOOLS unset
                        messages.append({"role": "tool", "tool_call_id": c["id"],
                                         "content": f"There is no {c['name']} tool. Answer without it."})
                        continue
                    approved = None
                    if c["name"] in mcp_tools and mcp_tools.needs_confirm(c["name"]):
                        approved = can_ask and await ask(emit, c["name"], args)
                    if approved is False:
                        result = ("The user declined this action; it was not done. Say so in a few words." if can_ask else
                                  "Not done: this action needs the user's confirmation, which this request cannot ask "
                                  "for. Tell the user to ask again in a live session.")
                        calls.append(dict(name=c["name"], arguments=args, ms=0, approved=False))
                        messages.append({"role": "tool", "tool_call_id": c["id"], "content": result})
                        continue
                    await emit("tool", dict(name=c["name"], arguments=args))
                    t = time.monotonic()
                    result = await (mcp_tools.call(c["name"], args) if c["name"] in mcp_tools
                                    else tools.run(app.state.client, c["name"], args))
                    calls.append(dict(name=c["name"], arguments=args, ms=round((time.monotonic()-t)*1000),
                                      **({} if approved is None else dict(approved=True))))
                    messages.append({"role": "tool", "tool_call_id": c["id"], "content": result})
        except (httpx.HTTPError, ValueError, IndexError, KeyError, TypeError):
            pass
        return None, calls

    async def ask(emit, name, args, wait=60):
        """Sends a `confirm` event and waits for POST /v1/confirm, a listen-session reply, or the timeout (= no)."""
        cid = uuid.uuid4().hex
        confirmations[cid] = answer = asyncio.get_running_loop().create_future()
        try:
            await emit("confirm", dict(id=cid, name=name, label=mcp_tools.label(name), arguments=args, timeout_s=wait))
            return await asyncio.wait_for(answer, wait)
        except TimeoutError:
            return False
        finally:
            confirmations.pop(cid, None)

    def resolve(cid, approve):
        answer = confirmations.get(cid)
        if answer is None or answer.done():
            return False
        answer.set_result(bool(approve))
        return True

    async def process(opts, pcm, start, decode_ms, emit=None, speaker=None):
        """speaker: in a labelled listen session, returns this utterance's speaker label (or None) once the
        transcript is out, so the model is told who is talking."""
        if opts.speed == "fast" and "asr_fast" not in urls:
            raise Fault(400, "unsupported_option", "This host has no fast speech model.")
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
            text, calls = await respond(spoken_by(raw, speaker and speaker()), opts, emit, speakers=speaker is not None)
            if text is None:
                text = ""
                warnings.append("respond_failed")
            timings["respond"] = round((time.monotonic()-t)*1000)
            extra["tool_calls"] = calls
        if opts.mode == "translate" and raw:
            # Translate the raw transcript, fillers aside: LLM polishing first risks answering or changing the language (T9).
            t = time.monotonic()
            used["mt"] = models["mt"]
            source = prompts.unfill(raw) if opts.clean_up else raw
            translation, problem = await translate(source, opts.output_language, opts.dictionary)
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
                    await emit("error", Fault(500, "internal", "Host error.").detail)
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
                with slot():  # the decode (ffmpeg, up to the audio limit) counts against the session limit too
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

    store_lock = asyncio.Lock()

    def speakers_on():
        if speaker_factory is None and speaker_embedder is None and not speakers.available():
            raise Fault(400, "unsupported_option", "Speaker labels are unavailable.")

    @app.post("/v1/speakers")
    async def enrol(request: Request):
        """Enrol a voice by name: about 10 s of the person's own speech, with their consent. Only the voiceprint is
        kept (in the local store); the audio is discarded. Labels are advisory and never authorise anything."""
        auth(request)
        speakers_on()
        try:
            async with request.form(max_files=1, max_fields=2) as form:
                audio, name = form.get("audio"), str(form.get("name", "")).strip()
                if not isinstance(audio, UploadFile) or form.get("consent") != "true":
                    raise invalid()
                if not 1 <= len(name) <= 64 or any(unicodedata.category(c)[0] == "C" for c in name):
                    raise invalid()
                pcm = await decode(audio, 60)
        except (ValueError, TypeError, HTTPException):
            raise invalid() from None
        vad, size = vad_factory(), vad_module.CHUNK_BYTES
        speech = b"".join(c for c in (pcm[i:i + size] for i in range(0, len(pcm) - size + 1, size)) if vad(c) >= 0.35)
        if len(speech) < speakers.ENROL_BYTES:
            raise Fault(400, "too_little_speech", "Need about 10 s of speech from one person; record a little longer.")
        embed = speaker_embedder or speakers.load_embedder()
        try:
            vector = await asyncio.to_thread(speakers.enrol_vector, embed, speech)
            async with store_lock:
                voices = speakers.read_store()
                voices[name] = vector.tolist()  # re-enrolling a name replaces it
                speakers.write_store(voices)
        except ValueError as exc:
            raise Fault(409 if "another speaker model" in str(exc) else 400, "enrolment_failed", str(exc)) from None
        return dict(id=name, name=name)

    @app.get("/v1/speakers")
    async def enrolled(request: Request):
        auth(request)
        speakers_on()
        try:
            names = list(speakers.read_store())
        except ValueError as exc:
            raise Fault(409, "enrolment_failed", str(exc)) from None
        return dict(model=speakers.MODEL_ID, speakers=[dict(id=n, name=n) for n in names])

    @app.delete("/v1/speakers/{speaker_id:path}")  # names may hold "/"; a voiceprint must always be deletable
    async def unenrol(request: Request, speaker_id: str):
        auth(request)
        speakers_on()
        async with store_lock:
            try:
                voices = speakers.read_store()
            except ValueError as exc:
                raise Fault(409, "enrolment_failed", str(exc)) from None
            if voices.pop(speaker_id, None) is None:
                raise Fault(404, "not_found", "No voice is enrolled under that id.")
            speakers.write_store(voices)
        return dict(id=speaker_id, deleted=True)

    @app.post("/v1/confirm")
    async def confirm(request: Request):
        """Answer to a `confirm` event: {"id": ..., "approve": true|false}."""
        auth(request)
        try:
            body = json.loads(await request.body())
            cid, approve = body["id"], body["approve"]
            if not isinstance(cid, str) or not isinstance(approve, bool):
                raise ValueError
        except (ValueError, KeyError, TypeError):
            raise invalid() from None
        if not resolve(cid, approve):
            raise Fault(404, "not_found", "No action is waiting for that id.")
        return dict(id=cid, approve=approve)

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

    @app.websocket("/v1/listen")
    async def listen(ws: WebSocket):
        """Hands-free session: the client streams the microphone; the host finds utterances with a VAD model,
        sends live partial text while the user speaks, and processes each utterance in the chosen mode.
        In respond mode the session keeps the conversation, so each utterance is a follow-up."""
        await ws.accept()
        lock, queue, tasks, closers = asyncio.Lock(), asyncio.Queue(), [], []

        waiting = [None]  # id of the action this session was last asked to confirm

        async def send(event):
            if event.get("type") == "confirm":
                waiting[0] = event["id"]
            async with lock:
                await ws.send_json(event)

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
                tuning = msg.get("vad") or {}
                end_ms = tuning.get("end_silence_ms", 512)
                if not isinstance(end_ms, int) or not 200 <= end_ms <= 2000:
                    raise invalid()
                partials = tuning.get("partials", True) is not False
                if tuning.get("model", "silero") not in ("silero", "level"):
                    raise invalid()
                vad = vad_module.LevelVAD() if tuning.get("model") == "level" else vad_factory()
                seg = vad_module.Segmenter(end_chunks=max(1, end_ms // 32))
                enabled = msg.get("speakers", False)
                if not isinstance(enabled, bool):
                    raise invalid()
                speaker_session = None
                if enabled:
                    if speaker_factory is None and not (diarizer.available() or speakers.available()):
                        raise Fault(400, "unsupported_option", "Speaker labels are unavailable.")
                    # The streaming diarizer when installed (stable labels for whole meetings, overlap); else CAM++.
                    factory = speaker_factory or (lambda: diarizer.DiarSession(diarizer.load()) if diarizer.available()
                                                  else speakers.SpeakerSession(speakers.load_embedder()))
                    speaker_session = await asyncio.to_thread(factory)
                    if hasattr(speaker_session, "close"):
                        closers.append(speaker_session.close)
                streaming = hasattr(speaker_session, "feed")  # hears all audio; labels by time span
                fed = 0  # 32 ms pieces this session has heard
                previous_job = None

                def start_label(pcm, trailing_s=end_ms / 1000):
                    nonlocal previous_job
                    if (speaker_session is None or len(speaker_jobs) >= capacity
                            or (not streaming and previous_job is not None and not previous_job.done())):
                        return None
                    end = fed * vad_module.CHUNK_BYTES / 32000
                    span = (end - len(pcm) / 32000, end - trailing_s)  # trailing_s: the silence that ended it
                    def label():
                        try:
                            return {"speaker": speaker_session.label(pcm, span) if streaming else speaker_session.label(pcm)}
                        except Exception:
                            return {}  # Optional labelling must never discard a transcript.
                    previous_job = asyncio.get_running_loop().run_in_executor(None, label)
                    speaker_jobs.add(previous_job)
                    previous_job.add_done_callback(speaker_jobs.discard)
                    return previous_job

                async def speaker_fields(job):
                    if job is not None:
                        done, _ = await asyncio.wait([job], timeout=getattr(speaker_session, "wait_s", 0) + 0.045)
                        if done:
                            return job.result()
                    return {}

                history = list(opts.history)
                partial_route = dict(speed="fast") if "asr_fast" in urls else {}
                await send(dict(type="ready", request_id=opts.request_id))

                async def utterances():
                    while (item := await queue.get()) is not None:
                        n, pcm, job = item
                        fields = {}
                        start = time.monotonic()
                        async def emit(kind, data, n=n):
                            if kind == "transcript":
                                fields.update(await speaker_fields(job))
                                data.update(fields)
                            await send(dict(type=kind, utterance=n, **data))
                        u = opts.model_copy(update=dict(history=history[-20:], request_id=f"{opts.request_id}-{n}"))
                        try:
                            result = await process(u, pcm, start, 0, emit,
                                                   speaker=(lambda: fields.get("speaker")) if speaker_session else None)
                        except Fault as fault:
                            await send(dict(type="error", utterance=n, error=fault.detail))
                            continue
                        await send(dict(type="final", utterance=n, result=result, **fields))
                        if opts.mode == "respond" and result["raw"] and result["text"]:
                            history.extend([Turn(role="user", content=spoken_by(result["raw"], fields.get("speaker"))[:8000]),
                                            Turn(role="assistant", content=spoken_by(result["text"], fields.get("speaker"), "To")[:8000])])

                async def reply(n, pcm, job):
                    """An utterance while an action waits: a yes or no answers it; anything else declines it and
                    is processed as a new request."""
                    p = opts.model_copy(update=dict(mode="transcribe", output_language="", **partial_route))
                    try:
                        heard = (await process(p, pcm, time.monotonic(), 0))["raw"]
                    except Fault:
                        heard = ""
                    said = prompts.yes_or_no(heard)
                    resolve(waiting[0], said is True)
                    if said is None:
                        await queue.put((n, pcm, job))
                    else:
                        await send(dict(type="transcript", utterance=n, raw=heard, answer="yes" if said else "no",
                                        **await speaker_fields(job)))

                async def partial(n, pcm):
                    p = opts.model_copy(update=dict(mode="transcribe", output_language="", **partial_route))
                    try:
                        result = await process(p, pcm, time.monotonic(), 0)
                        if result["raw"] and seg.active and current[0] == n:
                            await send(dict(type="partial", utterance=n, text=result["raw"]))
                    except Fault:
                        pass  # a missed partial is harmless; the final transcript follows

                worker = asyncio.create_task(utterances())
                tasks.append(worker)
                buf, current, last_partial, partial_task = bytearray(), [0], 0, None
                while True:
                    frame = await asyncio.wait_for(ws.receive(), timeout=30)
                    if frame["type"] == "websocket.disconnect":
                        return
                    chunk = frame.get("bytes")
                    if chunk is None:
                        msg = json.loads(frame.get("text") or "null")
                        if isinstance(msg, dict) and msg.get("type") == "confirm":
                            resolve(msg.get("id"), msg.get("approve") is True)
                            continue
                        if msg == {"type": "reset"}:
                            history.clear()
                            await send(dict(type="reset"))
                            continue
                        if msg != {"type": "stop"}:
                            raise invalid()
                        event = seg.flush()
                        if event and event[0] == "end":
                            await send(dict(type="speech_end", utterance=current[0]))
                            await queue.put((current[0], event[1], start_label(event[1], 0)))
                        await queue.put(None)
                        await worker
                        await send(dict(type="done"))
                        await ws.close()
                        return
                    if len(chunk) % 2 or len(chunk) > 64000:
                        raise invalid()
                    buf.extend(chunk)
                    while len(buf) >= vad_module.CHUNK_BYTES:
                        piece = bytes(buf[:vad_module.CHUNK_BYTES])
                        del buf[:vad_module.CHUNK_BYTES]
                        if streaming:
                            speaker_session.feed(piece)
                        fed += 1
                        event = seg.feed(piece, vad(piece))
                        if event and event[0] == "start":
                            current[0] += 1
                            last_partial = 0
                            await send(dict(type="speech_start", utterance=current[0]))
                        elif event and event[0] in ("end", "drop"):
                            if partial_task:
                                partial_task.cancel()
                            await send(dict(type="speech_end" if event[0] == "end" else "speech_dropped", utterance=current[0]))
                            if event[0] == "end" and waiting[0] in confirmations:
                                tasks.append(asyncio.create_task(reply(current[0], event[1], start_label(event[1]))))
                            elif event[0] == "end":
                                await queue.put((current[0], event[1], start_label(event[1])))
                        elif seg.active and partials:
                            heard = len(seg.audio())
                            if heard - last_partial >= 19200 and not (partial_task and not partial_task.done()):
                                last_partial = heard  # about every 0.6 s of new speech, one at a time
                                partial_task = asyncio.create_task(partial(current[0], seg.audio()))
                                tasks.append(partial_task)
        except WebSocketDisconnect:
            return
        except Exception as exc:
            await ws_fail(ws, exc)
        finally:
            for task in tasks:
                task.cancel()
            for close in closers:
                close()

    async def ws_fail(ws, exc):
        if isinstance(exc, Fault):
            fault = exc
        elif isinstance(exc, (TimeoutError, ValueError, TypeError)):
            fault = invalid()
        else:
            fault = Fault(500, "internal", "Host error.")
        try:
            await ws.send_json(dict(type="error", error=fault.detail))
            await ws.close(code=1011 if fault.status >= 500 else 1008)
        except (RuntimeError, WebSocketDisconnect):
            pass  # the client is already gone
    return app
