import asyncio
import hmac
import io
import json
import os
import shutil
import time
import uuid
import wave
from contextlib import AsyncExitStack, asynccontextmanager, contextmanager, suppress
from pathlib import Path

import httpx
from fastapi import FastAPI, Request, WebSocket, WebSocketDisconnect
from fastapi.responses import JSONResponse, Response, StreamingResponse
from starlette.datastructures import UploadFile
from starlette.exceptions import HTTPException

from .. import jobs as jobs_module, router
from . import diarizer, notes as notes_module, prompts, speech, tools, vad as vad_module
from .mcp_tools import MCPTools
from .noise import without_noise
from .options import Options, RespondRequest, SpeakRequest, SummarizeRequest, Term, TranslateRequest, Turn

MODES = ("transcribe", "polish", "translate", "respond", "summarize")


LONG_S = 20  # /v1/audio/transcriptions: a recording longer than this is cut at pauses into pieces
PARALLEL = 3  # pieces of one recording recognized at a time


class Fault(Exception):
    def __init__(self, status, code, message):
        self.status = status
        self.detail = dict(code=code, message=message, retryable=status >= 500 or status == 429)


def invalid():
    return Fault(400, "bad_request", "Invalid request or options.")


UPLOAD_SECONDS = 60  # longest a request body may take to arrive
KEEP_SECONDS, KEEP_MAX = 600, 1000  # finished results kept for retries: how long, and at most how many
QUEUED_UTTERANCES = 4  # per listening session, waiting for recognition


class BodyLimit:
    """Stops a request body at `limit` bytes or UPLOAD_SECONDS while it arrives. Multipart parsing would
    otherwise write the whole upload to temporary files before any check on the audio runs."""

    def __init__(self, app, limit, jobs):
        self.app, self.limit, self.jobs = app, limit, jobs

    async def __call__(self, scope, receive, send):
        if scope["type"] != "http":
            return await self.app(scope, receive, send)
        # A job's recording may be hours long: a larger limit, and ten times as long to arrive.
        job = scope["path"] == "/v1/jobs"
        limit = self.jobs if job else self.limit
        length = dict(scope["headers"]).get(b"content-length", b"0")
        if length.isdigit() and int(length) > limit:
            return await JSONResponse({"error": too_long().detail}, status_code=413)(scope, receive, send)
        size, done, deadline = 0, False, time.monotonic() + UPLOAD_SECONDS * (10 if job else 1)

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
                if size > limit:
                    raise too_long()
                done = not message.get("more_body", False)
            return message

        await self.app(scope, limited, send)


def too_long():
    return Fault(413, "audio_too_long", "Audio exceeds the configured duration.")


def options(data):
    if isinstance(data, dict) and data.get("mode", "polish") not in MODES:
        raise Fault(400, "unsupported_option", "Unsupported mode.")
    try:
        opts = Options.model_validate(data)
    except ValueError:
        raise invalid() from None
    if (opts.mode == "translate" and not opts.output_language) or (opts.output_language and (
            opts.mode not in ("translate", "respond") or opts.output_language not in prompts.LANGUAGES)):
        raise Fault(400, "unsupported_option", "translate needs a supported output_language; respond may take one; other modes none.")
    if "form" in opts.model_fields_set and opts.mode != "summarize":
        raise Fault(400, "unsupported_option", "form is a summarize option.")
    if not opts.request_id:
        opts.request_id = uuid.uuid4().hex
    return opts


# Warm-up: the first real request a model server gets is slow (~1.2 s more on a fresh vllm-metal server), and so is
# the first after a pause once macOS has swapped the weights out (2.5-5 s). A tiny request pays that instead of the user.
WARM_GAP = 30  # seconds: a model warmed this recently is not warmed again when a session opens
WARM_RETRY = 5  # seconds between tries while a model server is still starting
WARM_TRIES = 120  # at start-up, keep trying for 10 minutes: the app may still be starting the servers
WARM_AUDIO = b"\x40\x00\xc0\xff" * 8000  # 1 s of a quiet 4 kHz square wave, 16 kHz PCM16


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
    """A turn as the model sees it in a labelled session: "[Speaker S1] I like pizza", and its reply "[To S1] ..."."""
    return f"[{tag} {speaker.get('name') or speaker['id']}] {text}" if speaker else text


def create_app(transport=None, vad_factory=None, mcp=None, speaker_factory=None):
    """vad_factory: makes one voice-activity scorer per listening session (tests inject a fake).
    mcp: MCP tools to offer in respond mode; by default the servers listed in the OPENVOICE_MCP file.
    speaker_factory: makes one speaker labeller per listening session (tests inject a fake; default: the diarizer)."""
    vad_factory = vad_factory or vad_module.SileroVAD
    host = os.getenv("OPENVOICE_HOST", "127.0.0.1")
    token = os.getenv("OPENVOICE_TOKEN", "")
    # Set by the macOS app to its own CFBundleShortVersionString when it starts the host (issue #218);
    # unset when the host runs on its own, as start_local.sh does.
    app_version = os.getenv("OPENVOICE_APP_VERSION", "0.1.0")
    if host != "127.0.0.1" and not token:
        raise ValueError("Set OPENVOICE_TOKEN for a non-loopback listener.")
    routes = router.load()
    urls = {k: r.url for k, r in routes.items()}
    models = {k: r.model for k, r in routes.items()}
    separate_mt = routes["mt"] != routes["llm"]
    # Respond-mode lookups send their query off the device: opt-in only (Local First, AGENTS.md).
    tools_on = os.getenv("OPENVOICE_TOOLS") == "1"
    styles_path = os.getenv("OPENVOICE_STYLES")  # the user's per-app and per-field styles (design: app-aware styles)
    # Later-milestone features land behind Labs, off by default (AGENTS.md): speaker labels until Meetings.
    labels_on = os.getenv("OPENVOICE_LABS") == "1" and (speaker_factory is not None or diarizer.available())
    speaker_factory = speaker_factory or (lambda: diarizer.DiarSession(diarizer.load()))
    speak_on = os.getenv("OPENVOICE_LABS") == "1" and "tts" in urls  # speech output, until Speak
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
    warm_on = os.getenv("OPENVOICE_WARM_UP", "1") != "0"
    warmed, warming = {}, set()  # route -> when it was last warmed (time.monotonic); warm-ups in flight
    mcp_tools = mcp or MCPTools()
    # The user's notes folders (Listen: local knowledge base): off, and nothing stored, unless OPENVOICE_NOTES is set.
    notes_db = Path(os.getenv("OPENVOICE_DATA_DIR", "~/.openvoice")).expanduser() / "notes.sqlite"
    notes_file = notes_module.SettingsFile(os.environ["OPENVOICE_NOTES"]) if os.getenv("OPENVOICE_NOTES") else None
    if notes_file is None:
        notes_db.unlink(missing_ok=True)  # turned off: the index goes; the notes themselves are never touched
    # Durable jobs, for long recordings: off, and nothing stored, unless OPENVOICE_JOBS=1. Turned off, they go.
    jobs_on = os.getenv("OPENVOICE_JOBS") == "1"
    job_limit = int(os.getenv("OPENVOICE_MAX_JOB_SECONDS", "14400"))
    jobs = jobs_module.Jobs(notes_db.parent / "jobs")
    if not jobs_on:
        shutil.rmtree(jobs.folder, ignore_errors=True)
    job_queue, job_tasks = asyncio.Queue(), {}  # ids waiting to run; id -> the task working on it

    async def embed(texts):
        r = await app.state.client.post(urls["embed"] + "/v1/embeddings", headers=routes["embed"].headers,
                                        json={"model": models["embed"], "input": texts})
        r.raise_for_status()
        return [row["embedding"] for row in sorted(r.json()["data"], key=lambda row: row["index"])]
    index = None
    if notes_file:
        try:
            index = notes_module.Index(notes_db, embed, models["embed"])
        except OSError as exc:  # the data folder can't be written: run without notes
            notes_module.log.warning("Notes off: data folder unusable (%s)", type(exc).__name__)
    rescan = asyncio.Event()

    async def keep_notes():
        """Index at start-up, then every rescan_minutes or on POST /v1/notes/reindex."""
        while True:
            rescan.clear()
            settings = notes_file.get()
            try:
                if settings:
                    await index.scan(settings)
            except Exception as exc:  # keep the loop: the next pass may work
                notes_module.log.warning("Notes pass failed: %s", type(exc).__name__)
            with suppress(TimeoutError):
                await asyncio.wait_for(rescan.wait(), (settings.rescan_minutes if settings else 5) * 60)

    def notes_settings():
        """The notes settings, or None when notes are off or no valid settings file was ever read."""
        return notes_file.get() if index else None

    def searches_notes(opts):
        """Whether notes_for looks in the notes for this request: not for selected text, nor with answers off."""
        settings = notes_settings()
        return bool(settings and settings.use_for.answers and not opts.context.selected_text)

    async def notes_for(raw, opts):
        """Passages from the user's notes that match a request, at most 4 and about 3,000 characters."""
        if not searches_notes(opts):
            return []
        settings = notes_settings()
        found, room_left = [], 3000
        for hit in await index.query(raw, 4, settings.min_score):
            if len(hit.text) > room_left:
                break
            found.append(hit)
            room_left -= len(hit.text)
        return found

    async def learn_terms(raw, opts, session_terms):
        """After an utterance's final: terms from notes that match it join the session's (the latest 20), for the
        recognizer's next utterances. Off the dictation's path: after a pause the embedding server can take a second."""
        settings = notes_settings()
        if opts.mode not in ("polish", "translate", "summarize") or not raw or not settings \
                or not settings.use_for.dictation or not notes_module.worth_looking_up(raw):
            return
        hits = await index.query(raw, 3, settings.min_score)
        new = notes_module.dictation_terms(hits, settings, {item.term for item in opts.dictionary})
        kept = [t for t in session_terms if t not in new]
        session_terms[:] = (kept + new)[-notes_module.DICTATION_TERMS:]

    async def warm(name, tries=1):
        """One tiny real request to a model server; failures are ignored (a real request reports them). Only servers on
        this device: a cloud model has no weights here to page in, and each warm-up would be a billed request."""
        if name == "asr_fast" and routes[name] == routes["asr"]:
            name = "asr"  # Fast-only installs can point both routes (including credentials) at one worker.
        if not warm_on or not routes[name].local or time.monotonic() - warmed.get(name, -WARM_GAP) < WARM_GAP:
            return
        warmed[name] = time.monotonic()
        for attempt in range(tries):
            try:
                if name.startswith("asr"):
                    r = await app.state.client.post(urls[name] + "/v1/audio/transcriptions",
                                                    headers=routes[name].headers | {"X-OpenVoice-Work": "warm"},
                                                    data={"model": models[name]},
                                                    files={"file": ("warm.wav", wav(WARM_AUDIO), "audio/wav")})
                elif name == "embed":
                    r = await app.state.client.post(urls[name] + "/v1/embeddings", headers=routes[name].headers,
                                                    json={"model": models[name], "input": ["hi"]})
                else:
                    r = await app.state.client.post(urls[name] + "/v1/chat/completions", headers=routes[name].headers, json={
                        "model": models[name], "messages": [{"role": "user", "content": "Hi"}], "max_tokens": 1})
                r.raise_for_status()
                return
            except httpx.RequestError:  # not up yet
                if attempt + 1 < tries:
                    await asyncio.sleep(WARM_RETRY)
            except httpx.HTTPError:
                return

    def warm_for(opts):
        """Warms, in the background, the models a session in this mode will use, while the user starts to speak."""
        names = ["asr_fast" if opts.speed == "fast" else "asr"]
        names += ["mt"] if opts.mode == "translate" else ["llm"] if opts.mode in ("polish", "summarize", "respond") else []
        names += ["embed"] if opts.mode == "respond" and index else []
        if "mt" in names and not separate_mt:
            names[names.index("mt")] = "llm"  # one model serves both
        for n in names:
            task = asyncio.create_task(warm(n))
            warming.add(task)  # a task nobody holds can be collected before it runs
            task.add_done_callback(warming.discard)

    confirmations = {}  # confirm id -> Future[bool], while an action waits for the user
    speaker_jobs = set()  # labelling threads in flight, across sessions; they can outlive a disconnect

    @asynccontextmanager
    async def lifespan(app):
        # Model servers are local unless the user set one (no proxy either way); each route's API key goes only to
        # its own server. The built-in tools go to the internet, through the system proxy if set.
        async with httpx.AsyncClient(transport=transport, timeout=60, trust_env=False, follow_redirects=False) as client, \
                httpx.AsyncClient(transport=transport, timeout=60) as web, AsyncExitStack() as stack:
            app.state.client, app.state.web = client, web
            if mcp is None and os.getenv("OPENVOICE_MCP"):
                await mcp_tools.start(os.environ["OPENVOICE_MCP"], stack)
            keeper = asyncio.create_task(keep_notes()) if index else None
            names = [k for k in ("asr", "asr_fast", "llm") if k in urls] + (["embed"] if index else [])
            names += ["mt"] if separate_mt else []
            if os.getenv("OPENVOICE_WARM_TEXT_AT_START") == "0":
                # No ten-minute retry loop for a text server intentionally left unloaded by the app.
                names = [n for n in names if n not in ("llm", "mt") or urls[n] != "http://127.0.0.1:8101"]
            warmers = [asyncio.create_task(warm(n, WARM_TRIES)) for n in names]
            worker = asyncio.create_task(work_jobs()) if jobs_on else None
            for job in jobs.all():  # what a restart interrupted resumes, oldest first
                if job["status"] in ("queued", "running"):
                    job_queue.put_nowait(job["id"])
            try:
                yield
            finally:
                if worker:
                    worker.cancel()
                    with suppress(asyncio.CancelledError):
                        await worker
                for w in warmers:
                    w.cancel()
                if keeper:
                    keeper.cancel()
                    with suppress(asyncio.CancelledError):
                        await keeper
        cache.clear()

    app = FastAPI(lifespan=lifespan, docs_url=None, redoc_url=None, openapi_url=None)
    # PCM at the duration limit, plus room for the form
    app.add_middleware(BodyLimit, limit=limit * 32000 + 1024 * 1024, jobs=job_limit * 32000 + 1024 * 1024)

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
        async def listed(k, path):
            try:
                response = await app.state.client.get(urls[k] + path, headers=routes[k].headers, timeout=3)
                response.raise_for_status()
                return {row["id"] for row in response.json()["data"]}
            except (httpx.HTTPError, KeyError, TypeError, ValueError):
                return set()
        # Some cloud servers (OpenRouter) keep a stage's models in a list of its own, apart from /v1/models.
        separate = {"asr": "/v1/audio/transcriptions/models", "asr_fast": "/v1/audio/transcriptions/models",
                    "embed": "/v1/embeddings/models", "tts": "/v1/audio/speech/models"}
        async def probe(k):
            if models[k] in await listed(k, "/v1/models"):
                return True
            # A stage's own list is only tried off this device: a local server answers /v1/models or it is down.
            return (not routes[k].local and k in separate
                    and models[k] in await listed(k, separate[k]))
        names = [k for k in ("asr", "llm", "asr_fast") if k in urls] + (["embed"] if index else []) + (["tts"] if speak_on else [])
        if separate_mt:
            names.append("mt")  # a separate translation model
        # Where each runs: on this device (`local`), or on the server `host` names, the user's own or a cloud model.
        backends = {k: dict(ok=ok, model=models[k], local=routes[k].local, host=routes[k].host)
                    for k, ok in zip(names, await asyncio.gather(*map(probe, names)))}
        # Speech is what the host cannot do without; without the text model only the modes that need it suffer.
        status = "down" if not backends["asr"]["ok"] else "ok" if backends["llm"]["ok"] else "degraded"
        return dict(status=status, version=app_version, backends=backends)

    @app.get("/v1/capabilities")
    async def capabilities(request: Request):
        auth(request)
        notes = dict(enabled=False)
        if notes_settings():
            notes = dict(enabled=True, files=index.files, passages=index.passages, skipped=index.skipped,
                         indexing=index.state)
        return dict(contract="0.9", modes=list(MODES), notes=notes,
                    jobs=dict(enabled=jobs_on, modes=list(JOB_MODES), max_seconds=job_limit),
                    speak=dict(enabled=speak_on, model=models["tts"] if speak_on else None),
                    listen=dict(available=vad_module.MODEL.is_file(), vad="silero", vad_models=["silero", "level", "off"],
                                speakers=labels_on, speaker_model=diarizer.MODEL_ID if labels_on else None),
                    speeds=["accurate", "fast"] if "asr_fast" in urls else ["accurate"], languages=["auto", "en", "zh"],
                    output_languages=sorted(prompts.LANGUAGES), tools=dict(enabled=tools_on, mcp=sorted(mcp_tools.tools)),
                    max_audio_seconds=limit, max_dictionary_terms=500,
                    audio_formats=["wav", "pcm_s16le", "m4a", "webm", "mp3"])

    contexts = {}  # backend -> the context length its server reports (vLLM: max_model_len), looked up once

    async def room(k, wanted):
        """`wanted` output tokens, capped at backend k's context: vLLM refuses a larger max_tokens outright."""
        if k not in contexts:
            try:
                r = await app.state.client.get(urls[k] + "/v1/models", headers=routes[k].headers, timeout=3)
                contexts[k] = next((row.get("max_model_len") for row in r.json()["data"] if row["id"] == models[k]), None)
            except (httpx.HTTPError, KeyError, TypeError, ValueError):
                return wanted  # unknown for now; asked again next time
        return min(wanted, contexts[k] or wanted)

    async def translate(text, target, dictionary):
        """Returns (translation, None) or (None, warning). Never raises for model trouble: callers keep the source."""
        try:
            r = await app.state.client.post(urls["mt"] + "/v1/chat/completions", headers=routes["mt"].headers, json={
                "model": models["mt"], "messages": prompts.translation(text, target, dictionary), "temperature": 0,
                # ~2 tokens per source character leaves room for any target script. Text too long for the server's
                # context is cut off and rejected below, never returned in part.
                "max_tokens": await room("mt", 2 * len(text) + 64)})
            r.raise_for_status()
            choice = r.json()["choices"][0]
            candidate = choice["message"]["content"]
            if choice.get("finish_reason", "stop") != "stop" or not prompts.translated(text, candidate):
                raise ValueError
            return candidate.strip(), None
        except (httpx.HTTPError, ValueError, IndexError, KeyError, TypeError):
            return None, "translate_failed"

    async def clean(raw, opts):
        """The clean-up model's edit of `raw`, or None when it fails or the guard rejects it."""
        try:
            r = await app.state.client.post(urls["llm"] + "/v1/chat/completions", headers=routes["llm"].headers, json={
                "model": models["llm"], "messages": prompts.messages(raw, opts), "temperature": 0,
                "max_tokens": await room("llm", 2 * len(raw) + 64)})
            r.raise_for_status()
            choice = r.json()["choices"][0]
            candidate = choice["message"]["content"]
            if choice.get("finish_reason", "stop") != "stop" or not prompts.accepted(raw, candidate, opts.dictionary):
                return None
            return candidate.strip()
        except (httpx.HTTPError, ValueError, IndexError, KeyError, TypeError):
            return None

    async def summarize(text, form, dictionary):
        """The summary of `text`, or None when the model fails, is cut off or the summary fails the checks."""
        try:
            r = await app.state.client.post(urls["llm"] + "/v1/chat/completions", headers=routes["llm"].headers, json={
                "model": models["llm"], "messages": prompts.summary(text, form, dictionary), "temperature": 0,
                "max_tokens": await room("llm", 600)})
            r.raise_for_status()
            choice = r.json()["choices"][0]
            candidate = prompts.tidy(choice["message"]["content"])
            if choice.get("finish_reason", "stop") != "stop" or not prompts.summarized(text, candidate):
                return None
            return candidate
        except (httpx.HTTPError, ValueError, IndexError, KeyError, TypeError, AttributeError):
            return None

    async def respond(raw, opts, emit=None, speakers=False, notes=()):
        """The answer to the spoken request (or the rewrite of the selected text), calling the built-in tools and MCP
        tools when it needs to. The model is streamed: each piece of the answer goes to `emit("delta", ...)` as it is written.
        notes: passages from the user's notes for the prompt (notes_for).
        Returns (the answer, or None when the model fails; the tool calls made)."""
        can_ask, emit = emit is not None, emit or (lambda kind, data: asyncio.sleep(0))
        # The lookups send what the model writes to the internet, so not while it works on the user's selected text
        # or notes; MCP servers see notes only when the user's MCP config allows it ("notes": true). An earlier
        # answer written from notes carries them into the conversation, so it counts as notes too.
        carried = bool(index and index.carries([t.content for t in opts.history if t.role == "assistant"]))
        private = bool(notes) or carried
        actions = mcp_tools.specs_for(private)
        specs = (tools.SPECS if tools_on and not opts.context.selected_text and not private else []) + actions
        offered = {t["function"]["name"] for t in specs}
        shown = [(index.label(h.path), h.heading, h.text) for h in notes]
        messages, calls = prompts.respond(raw, opts, actions=bool(actions), speakers=speakers, notes=shown,
                                          unmatched=carried and not notes and searches_notes(opts)), []
        try:
            for turn in range(3):  # at most two tool rounds, then a final answer without tools
                text, shown, pending, last, finish = "", 0, {}, turn == 2, None
                async with app.state.client.stream("POST", urls["llm"] + "/v1/chat/completions",
                                            headers=routes["llm"].headers, json={
                        "model": models["llm"], "messages": messages, "temperature": 0,
                        # a rewrite of the selection can be longer than it: ~2 tokens per character, plus a short answer
                        "max_tokens": await room("llm", 400 + 2 * len(opts.context.selected_text)),
                        "stream": True, **({"tools": specs} if specs and not last else {})}) as r:
                    r.raise_for_status()
                    async for line in r.aiter_lines():
                        if not line.startswith("data: ") or line == "data: [DONE]":
                            continue
                        choice = json.loads(line[6:])["choices"][0]
                        finish = choice.get("finish_reason") or finish
                        delta = choice.get("delta") or {}
                        if delta.get("content"):
                            # shortcut: drops Markdown bold the model still emits sometimes; a "*" split across pieces can slip through.
                            text += delta["content"].replace("**", "")
                            visible = prompts.untag(text) if speakers else text
                            if visible.strip() and len(visible) > shown:  # hold back leading whitespace a tool call might follow
                                await emit("delta", dict(text=visible[shown:]))
                                shown = len(visible)
                        for part in delta.get("tool_calls") or []:
                            call = pending.setdefault(part.get("index", 0), dict(id="", name="", arguments=""))
                            call["id"] = part.get("id") or call["id"]
                            call["name"] += (part.get("function") or {}).get("name") or ""
                            call["arguments"] += (part.get("function") or {}).get("arguments") or ""
                if finish == "length":  # cut off: inserting it would replace the selection with part of the text
                    return None, calls
                if last:
                    pending = {}
                written = not last and not pending and prompts.text_call(
                    text, {t["function"]["name"]: t["function"]["parameters"] for t in specs})
                if written:
                    pending, text = {0: dict(id="call-from-text", name=written[0], arguments=json.dumps(written[1]))}, ""
                if not pending:
                    answer = prompts.tidy(prompts.untag(text) if speakers else text) or None  # the deltas were a preview
                    if private and answer:
                        index.remember(answer)  # so a follow-up that matches no note still keeps it on the device
                    return answer, calls
                messages.append({"role": "assistant", "content": text, "tool_calls": [
                    {"id": c["id"], "type": "function", "function": {"name": c["name"], "arguments": c["arguments"]}}
                    for c in pending.values()]})
                for c in pending.values():
                    try:
                        args = json.loads(c["arguments"] or "{}")
                    except ValueError:
                        args = {}
                    if c["name"] not in offered:  # e.g. get_weather written by the model with OPENVOICE_TOOLS unset
                        messages.append({"role": "tool", "tool_call_id": c["id"],
                                         "content": f"There is no {c['name']} tool. Answer without it."})
                        continue
                    approved = None
                    if c["name"] in mcp_tools and mcp_tools.needs_confirm(c["name"]):
                        # An action asks the user first (AGENTS.md safety rules); a plain request cannot ask.
                        approved = can_ask and await ask(emit, c["name"], args)
                    if approved is False:
                        calls.append(dict(name=c["name"], arguments=args, ms=0, approved=False))
                        messages.append({"role": "tool", "tool_call_id": c["id"], "content": (
                            "The user declined this action; it was not done. Say so in a few words." if can_ask else
                            "Not done: this action needs the user's confirmation, which this request cannot ask "
                            "for. Tell the user to ask again in a live session.")})
                        continue
                    await emit("tool", dict(name=c["name"], arguments=args))
                    t = time.monotonic()
                    result = await (mcp_tools.call(c["name"], args) if c["name"] in mcp_tools
                                    else tools.run(app.state.web, c["name"], args))
                    calls.append(dict(name=c["name"], arguments=args, ms=round((time.monotonic()-t)*1000),
                                      **({} if approved is None else dict(approved=True))))
                    messages.append({"role": "tool", "tool_call_id": c["id"], "content": result})
        except (httpx.HTTPError, ValueError, IndexError, KeyError, TypeError):
            pass
        return None, calls

    async def ask(emit, name, args, wait=60):
        """Sends a `confirm` event and waits for POST /v1/confirm, a listen-session answer, or the timeout (= no)."""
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

    async def process(opts, pcm, start, decode_ms, emit=None, speaker=None, session_terms=None, *, preview=False):
        """speaker: in a labelled listen session, returns this utterance's label (or None) once the transcript is
        out, so the model is told who is talking. session_terms: in a listen session, terms from the user's notes
        found in earlier utterances; the recognizer gets them after the user's own."""
        if opts.speed == "fast" and "asr_fast" not in urls:
            raise Fault(400, "unsupported_option", "This host has no fast speech model.")
        warnings, extra = [], {}
        raw = heard = ""  # heard: the recognizer output; raw: the same without coughs or sound tags
        language = opts.language
        timings = dict(decode=decode_ms, asr=0, polish=0)
        asr = "asr_fast" if opts.speed == "fast" else "asr"
        used = {"asr": models[asr]}
        if pcm and pcm.count(0) != len(pcm):
            t = time.monotonic()
            data = {"model": models[asr]}
            if opts.language != "auto":
                data["language"] = opts.language
            own = [item.term for item in opts.dictionary]
            mine = {t.casefold() for t in own}
            words = own + [t for t in session_terms or () if t.casefold() not in mine]
            if words:
                data["prompt"] = ", ".join(words)
            try:
                headers = routes[asr].headers
                if preview and routes[asr].local:
                    headers["X-OpenVoice-Work"] = "partial"
                r = await app.state.client.post(urls[asr] + "/v1/audio/transcriptions", headers=headers, data=data,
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
            if routes[asr].local and isinstance(body.get("timings_ms"), dict):
                for key in ("asr_queue", "asr_infer", "asr_encode", "asr_prefill", "asr_decode"):
                    ms = body["timings_ms"].get(key)
                    if type(ms) is int and 0 <= ms <= timings["asr"]:
                        timings[key] = ms  # components of asr, never added to total
                count = body.get("asr_tokens")
                if type(count) is int and 0 <= count <= 1_000_000:
                    extra["asr_tokens"] = count
            heard, raw = raw, without_noise(raw)
            if raw != heard:
                warnings.append("noise_removed")  # a cough or sneeze written as a word, or only hesitation
            if language == "auto":  # the recognizer reported none: read it from the transcript
                language = prompts.spoken_language(raw) or "auto"
            if emit:
                await emit("transcript", dict(raw=heard, language=language))
            if language == "auto":
                warnings.append("language_uncertain")
        text = raw
        asked = opts  # the clean-up gate sees the request as sent: an inferred style alone doesn't run the model
        if opts.mode == "polish" and "style" not in opts.model_fields_set:
            style = prompts.style_for(opts.context, prompts.user_styles(styles_path))
            if style not in ("literal", opts.style):  # unchanged requests stay as they were sent
                opts = opts.model_copy(update={"style": style})
        else:
            style = opts.style
        # Stuttered speech: the stuttered starts of a word go first, by rule, keeping the word reached ("Joe, Joe,
        # John" -> "John"); the model then sees, and the guard compares with, what is left.
        source = prompts.destuttered(raw) if opts.mode == "polish" and opts.stutter and raw else raw
        if opts.mode == "polish" and raw and style == "literal":
            text = prompts.literal(raw, opts.dictionary)  # a terminal or code: no model, no added capital or full stop
        elif opts.mode == "polish" and raw and not prompts.needs_polish(source, asked):
            text = source
            warnings.append("polish_not_needed")  # nothing for the model to fix: about 190 ms saved
        elif opts.mode == "polish" and raw:
            t = time.monotonic()
            used["llm"] = models["llm"]
            text = await clean(source, opts) or source
            if text is source:
                warnings.append("polish_failed")  # principle 1: the transcript is still returned
            timings["polish"] = round((time.monotonic()-t)*1000)
        elif opts.mode == "polish":
            warnings.append("polish_skipped_empty")
        if opts.mode == "translate" and raw:
            # The raw transcript is translated, not a cleaned-up one: clean-up first risked answering a dictated
            # question or changing its language. Only clear hesitations go first, and a spoken self-correction is
            # resolved by the guarded clean-up, which may only delete words. `raw` keeps what was said.
            t = time.monotonic()
            used["mt"] = models["mt"]
            # Only English and Chinese: "er" is a word in German ("er kommt morgen"), and the cues are English and Chinese.
            cleanable = opts.clean_up and language in ("en", "zh")
            source = prompts.unfill(raw) if cleanable else raw
            if cleanable and prompts.corrected(source):  # "2 p.m. No, 3 p.m.": translate only what was meant
                used["llm"] = models["llm"]
                source = await clean(source, opts) or source
            source = prompts.replaced(source, opts.replacements)
            # What a replacement wrote is kept as it is, like a dictionary term (an address must not be translated).
            kept = [Term(term=r.write) for r in opts.replacements if r.write in source and len(r.write) <= 100]
            translation, problem = await translate(source, opts.output_language, [*opts.dictionary, *kept])
            text = translation or raw
            if problem:
                warnings.append(problem)
            timings["translate"] = round((time.monotonic()-t)*1000)
        if opts.mode == "summarize" and raw:
            # Like translate: only clear hesitations go first, and only in English and Chinese ("er" is German).
            text = prompts.unfill(raw) if language in ("en", "zh") else raw
            if not prompts.worth_summarizing(text):
                warnings.append("summary_not_needed")  # a short dictation is its own summary: no model call
            else:
                t = time.monotonic()
                used["llm"] = models["llm"]
                summary = await summarize(text, opts.form, opts.dictionary)
                if summary is None:
                    warnings.append("summarize_failed")  # principle 1: the transcript is still returned
                text = summary or text
                timings["summarize"] = round((time.monotonic()-t)*1000)
        if opts.mode in ("transcribe", "polish", "summarize"):
            text = prompts.replaced(text, opts.replacements)  # after clean-up, so the model never sees the expansion
        if opts.mode == "respond" and raw:
            t = time.monotonic()
            found = []
            if index:
                found = await notes_for(raw, opts)
                timings["notes"] = round((time.monotonic()-t)*1000)
                used["embed"] = models["embed"]
            if found:
                extra["notes"] = list(dict.fromkeys(h.path for h in found))
            used["llm"] = models["llm"]
            text, extra["tool_calls"] = await respond(spoken_by(raw, speaker and speaker()), opts, emit,
                                                      speakers=speaker is not None, notes=found)
            if text is None:
                text = ""
                warnings.append("respond_failed")
            timings["respond"] = round((time.monotonic()-t)*1000)
        timings["total"] = round((time.monotonic()-start)*1000)
        return dict(request_id=opts.request_id, mode=opts.mode, raw=heard, text=text, language=language,
                    warnings=warnings, timings_ms=timings, models=used, **extra)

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

    @app.post("/v1/translate")
    async def translate_text(request: Request):
        """Typed text in, translation out: the same model and prompt as translate mode, without audio."""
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
        """Text in, a WAV out (Labs: speech output), for example a voice answer for the app to play."""
        auth(request)
        if not speak_on:
            raise Fault(409, "speak_off", "Speech output is a Labs feature: set OPENVOICE_LABS=1 and OPENVOICE_TTS_URL.")
        start = time.monotonic()
        with slot():
            try:
                req = SpeakRequest.model_validate_json(await request.body())
            except ValueError:
                raise invalid() from None
            try:
                audio = await speech.synthesize(app.state.client, routes["tts"], req.text, req.voice, req.language)
            except (httpx.RequestError, TimeoutError):
                raise Fault(503, "backend_unavailable", "The speech output model is not reachable or too slow.") from None
            except speech.TooLong:
                raise Fault(413, "text_too_long", "The speech is longer than the model makes in one call: send less text.") from None
            except speech.SpeechFailed:
                raise Fault(502, "tts_failed", "The speech output model returned no whole audio.") from None
        return Response(audio, media_type="audio/wav",
                        headers={"Server-Timing": f"tts;dur={round((time.monotonic()-start)*1000)}"})

    @app.post("/v1/summarize")
    async def summarize_text(request: Request):
        """Typed or selected text in, its summary out: the same model, prompt and checks as summarize mode."""
        auth(request)
        start = time.monotonic()
        with slot():
            try:
                req = SummarizeRequest.model_validate_json(await request.body())
            except ValueError:
                raise invalid() from None
            warnings, used, text = [], {}, req.text
            if not prompts.worth_summarizing(req.text):
                warnings.append("summary_not_needed")
            else:
                used["llm"] = models["llm"]
                text = await summarize(req.text, req.form, req.dictionary)
                if text is None:
                    text = req.text  # fail soft, like the spoken mode: the app can still show the text
                    warnings.append("summarize_failed")
            ms = round((time.monotonic()-start)*1000)
            return dict(request_id=req.request_id or uuid.uuid4().hex, source=req.text, text=text, form=req.form,
                        warnings=warnings, timings_ms=dict(summarize=ms, total=ms), models=used)

    def sse(work):
        """Runs `work(emit)` and streams its events as server-sent events; the last one is `final` or `error`."""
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
                task.cancel()  # the client went away: stop the model too
        return StreamingResponse(events(), media_type="text/event-stream", headers={"Cache-Control": "no-cache"})

    @app.post("/v1/respond")
    async def respond_text(request: Request, stream: bool = False):
        """A typed request or follow-up in respond mode: the same answers as speech, without audio."""
        auth(request)
        try:
            req = RespondRequest.model_validate_json(await request.body())
        except ValueError:
            raise invalid() from None
        opts = options(dict(mode="respond", request_id=req.request_id, output_language=req.output_language,
                            history=[t.model_dump() for t in req.history], context=req.context.model_dump()))

        async def work(emit=None):
            start = time.monotonic()
            found = await notes_for(req.text, opts) if index else []
            looked = round((time.monotonic()-start)*1000)
            text, calls = await respond(req.text, opts, emit, notes=found)
            result = dict(request_id=opts.request_id, mode="respond", raw=req.text, text=text or "",
                          warnings=[] if text else ["respond_failed"], tool_calls=calls,
                          timings_ms=dict(respond=round((time.monotonic()-start)*1000)), models=dict(llm=models["llm"]))
            if index:
                result["timings_ms"]["notes"] = looked
                result["models"]["embed"] = models["embed"]
            if found:
                result["notes"] = list(dict.fromkeys(h.path for h in found))
            return result
        if stream:
            return sse(work)
        with slot():
            return await work()

    def notes_on():
        settings = notes_settings()
        if not settings:
            raise Fault(409, "notes_off", "Notes are off: set OPENVOICE_NOTES to a valid settings file.")
        return settings

    @app.get("/v1/notes/terms")
    async def notes_terms(request: Request):
        """The terms found in the user's notes, so they can choose what to exclude (exclude_terms)."""
        auth(request)
        settings = notes_on()
        return index.term_list(settings.exclude_terms, settings.extra_terms)

    @app.post("/v1/notes/reindex")
    async def notes_reindex(request: Request):
        auth(request)
        notes_on()
        rescan.set()  # the indexing loop starts a pass now, or right after the one running
        return JSONResponse({"started": True}, status_code=202)

    @app.post("/v1/dictate")
    async def dictate(request: Request, stream: bool = False):
        auth(request)
        start = time.monotonic()
        if stream:
            # The upload is closed with the form, so decode it first; recognition and the answer then stream.
            try:
                with slot():  # the decode (ffmpeg, up to the audio limit) counts against the session limit too
                    async with request.form(max_files=1, max_fields=1) as form:
                        audio = form.get("audio")
                        if not isinstance(audio, UploadFile):
                            raise invalid()
                        opts = options(json.loads(form.get("options", "{}")))
                        t = time.monotonic()
                        pcm = b"" if audio.size == 0 or kept(opts.request_id) is not None else await decode(audio, limit)
            except (ValueError, TypeError, HTTPException):
                raise invalid() from None
            decode_ms = round((time.monotonic()-t)*1000)

            async def work(emit):
                # shortcut: a streamed request is kept for retries, but two identical ones at once both run.
                result = kept(opts.request_id)
                return result if result is not None else keep(opts.request_id, await process(opts, pcm, start, decode_ms, emit))
            return sse(work)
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

    @app.post("/v1/audio/transcriptions")
    async def openai_transcriptions(request: Request):
        """The OpenAI speech-to-text shape, for apps that only speak that (a chat app's mic button): dictation's
        clean-up (polish), or the plain transcript when the model asked for is "transcribe"."""
        auth(request)
        start = time.monotonic()
        with slot():
            try:
                async with request.form(max_files=1, max_fields=8) as form:
                    audio = form.get("file")
                    if not isinstance(audio, UploadFile):
                        raise invalid()
                    mode = "transcribe" if form.get("model") == "transcribe" else "polish"
                    t = time.monotonic()
                    pcm = b"" if audio.size == 0 else await decode(audio, limit)
                    decode_ms = round((time.monotonic() - t) * 1000)
                    if mode == "polish" and len(pcm) > LONG_S * 32000:
                        # Long: cut in the middle of the VAD's pauses and recognize the pieces a few at a time. The
                        # clean-up model took ~4 s on 46 s of speech, and its guard then threw the answer away; now
                        # fillers go by rule, and it sees only a piece dictation would send it (a repeat, a spoken
                        # correction).
                        cut = await asyncio.to_thread(vad_module.pieces, pcm, vad_factory())
                        plain, polish, gate = options({"mode": "transcribe"}), options({}), asyncio.Semaphore(PARALLEL)

                        async def piece(p):
                            async with gate:
                                said = prompts.unfill((await process(plain, p, start, decode_ms))["text"])
                                return (await clean(said, polish) or said) if prompts.needs_polish(said, polish) else said
                        tasks = [asyncio.create_task(piece(p)) for p in cut]
                        try:  # inside slot(): a failed piece cancels the rest before the slot is given back
                            done, _ = await asyncio.wait(tasks, return_when=asyncio.FIRST_EXCEPTION)
                            for task in done:
                                if task.exception():
                                    raise task.exception()
                            text = jobs_module.joined([task.result() for task in tasks])
                        finally:
                            for task in tasks:
                                task.cancel()
                            await asyncio.gather(*tasks, return_exceptions=True)
                    else:
                        text = (await process(options({"mode": mode}), pcm, start, decode_ms))["text"]
                    as_text = form.get("response_format") == "text"
            except (ValueError, TypeError, HTTPException):
                raise invalid() from None
        return Response(text, media_type="text/plain") if as_text else {"text": text}

    JOB_MODES = ("transcribe", "polish", "translate")

    async def run_job(job):
        """Each piece not done yet, as /v1/dictate would do it; saved after each, so a restart loses at most one."""
        opts = options(job["options"])
        for i in range(len(job["pieces"]), len(job["bounds"]) - 1):
            pcm = jobs.audio(job, i)
            for attempt in range(WARM_TRIES):
                try:
                    result = await process(opts, pcm, time.monotonic(), 0)
                    break
                except Fault as fault:  # a model server still starting, after a restart say: wait, up to 10 minutes
                    if fault.status != 503 or attempt + 1 == WARM_TRIES:
                        raise
                    await asyncio.sleep(WARM_RETRY)
            job["pieces"].append(dict(raw=result["raw"], text=result["text"]))
            jobs.save(job)
        jobs.end(job, "done")

    async def work_jobs():
        """The jobs, one at a time, oldest first. They share the model servers with live dictation."""
        while True:
            job = jobs.load(await job_queue.get())
            if not job or job["status"] not in ("queued", "running"):
                continue  # cancelled or deleted while it waited
            job["status"] = "running"
            jobs.save(job)
            task = job_tasks[job["id"]] = asyncio.create_task(run_job(job))
            try:
                await task
            except asyncio.CancelledError:
                if asyncio.current_task().cancelling():
                    raise  # the host is stopping: the job stays "running" and resumes at the next start
                # else cancelled by the user: the cancel route ends it
            except Fault as fault:
                jobs.end(job, "failed", fault.detail["message"])
            except Exception:
                jobs.end(job, "failed", "Host error.")
            finally:
                job_tasks.pop(job["id"], None)

    def find_job(jid):
        if not jobs_on:
            raise Fault(409, "jobs_off", "Jobs are off: set OPENVOICE_JOBS=1.")
        job = jobs.load(jid)
        if job is None:
            raise Fault(404, "not_found", "No job with that id.")
        return job

    async def stop_job(jid):
        """Stops the job's model request where it is (the request is cancelled, not left to finish)."""
        if task := job_tasks.get(jid):
            task.cancel()
            await asyncio.wait([task])

    @app.post("/v1/jobs")
    async def create_job(request: Request):
        """A long recording, worked through in the background: 202 at once, then GET /v1/jobs/{id}."""
        auth(request)
        if not jobs_on:
            raise Fault(409, "jobs_off", "Jobs are off: set OPENVOICE_JOBS=1.")
        with slot():  # the decode (ffmpeg) counts against the session limit
            try:
                async with request.form(max_files=1, max_fields=1) as form:
                    audio = form.get("audio")
                    if not isinstance(audio, UploadFile):
                        raise invalid()
                    sent = json.loads(form.get("options", "{}"))
                    opts = options(sent)
                    if opts.mode not in JOB_MODES:
                        raise Fault(400, "unsupported_option", "A job transcribes, cleans up or translates.")
                    pcm = await decode(audio, job_limit) if audio.size else b""
            except (ValueError, TypeError, HTTPException):
                raise invalid() from None
        if not pcm:
            raise Fault(400, "bad_audio", "The audio is empty.")
        job = await asyncio.to_thread(jobs.create, pcm, sent)  # cutting and writing hours of audio takes a while
        job_queue.put_nowait(job["id"])
        return JSONResponse(jobs.view(job), status_code=202)

    @app.get("/v1/jobs")
    async def list_jobs(request: Request):
        auth(request)
        if not jobs_on:
            raise Fault(409, "jobs_off", "Jobs are off: set OPENVOICE_JOBS=1.")
        return dict(jobs=[jobs.view(j) for j in jobs.all()])

    @app.get("/v1/jobs/{id}")
    async def get_job(request: Request, id: str):
        auth(request)
        return jobs.view(find_job(id))

    @app.post("/v1/jobs/{id}/cancel")
    async def cancel_job(request: Request, id: str):
        """Stops the job; the text of the pieces done so far is kept."""
        auth(request)
        job = find_job(id)
        if job["status"] in ("queued", "running"):
            await stop_job(id)
            job = jobs.load(id)
            if job["status"] in ("queued", "running"):  # it may have finished while it was being stopped
                jobs.end(job, "cancelled")
        return jobs.view(job)

    @app.post("/v1/jobs/{id}/retry")
    async def retry_job(request: Request, id: str):
        """Runs a failed job again, from the first piece not done; its recording was kept for this."""
        auth(request)
        job = find_job(id)
        if job["status"] != "failed":
            raise Fault(409, "not_failed", "Only a failed job can be retried.")
        job.update(status="queued", error=None)
        jobs.save(job)
        job_queue.put_nowait(id)
        return JSONResponse(jobs.view(job), status_code=202)

    @app.delete("/v1/jobs/{id}")
    async def delete_job(request: Request, id: str):
        """Stops the job if it runs, and deletes its audio and text."""
        auth(request)
        find_job(id)
        await stop_job(id)
        jobs.delete(id)
        return Response(status_code=204)

    @app.post("/v1/confirm")
    async def confirm(request: Request):
        """The answer to a `confirm` event: {"id": ..., "approve": true|false}."""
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

    @app.websocket("/v1/listen")
    async def listen(ws: WebSocket):
        """Hands-free session: the client streams the microphone; the host finds utterances with a VAD model,
        sends live partial text while the user speaks, and processes each utterance in the chosen mode.
        In respond mode the session keeps the conversation, so each utterance is a follow-up."""
        await ws.accept()
        # Bounded: while recognition lags, reading the socket pauses, so audio can't pile up (backpressure).
        lock, queue, tasks, labeller = asyncio.Lock(), asyncio.Queue(maxsize=QUEUED_UTTERANCES), [], None
        partial_task = None
        waiting = [None]  # id of the action this session was last asked to confirm
        # With the utterance queue full, reading the socket pauses, so a spoken answer or a confirm message may only be
        # read after the 60 s wait: the action is then declined (safe). POST /v1/confirm still answers in time.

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
                warm_for(opts)
                tuning = msg.get("vad") or {}
                end_ms = tuning.get("end_silence_ms", 512)
                if not isinstance(end_ms, int) or not 200 <= end_ms <= 4000:  # up to 4 s: blocks in stuttered speech
                    raise invalid()
                partials = tuning.get("partials", True) is not False
                model = tuning.get("model", "silero")
                if model not in ("silero", "level", "off"):
                    raise invalid()
                if not isinstance(msg.get("speakers", False), bool):
                    raise invalid()
                if msg.get("speakers") and not labels_on:
                    raise Fault(400, "unsupported_option",
                                "Speaker labels are unavailable: a Labs feature (OPENVOICE_LABS=1) that needs a speaker model.")
                if msg.get("speakers"):  # hears all of the session's audio, labels each utterance by its time span
                    labeller = await asyncio.to_thread(speaker_factory)

                def start_label(pcm, trailing_ms):
                    """Labels the utterance in a thread while it is transcribed; None when labels are off or busy.
                    trailing_ms: the pause that ended it, which is not part of the speech."""
                    if labeller is None or len(speaker_jobs) >= capacity:
                        return None
                    span = ((fed - len(pcm)) / 32000, (fed - trailing_ms * 32) / 32000)  # session seconds
                    def label():
                        try:
                            return {"speaker": labeller.label(pcm, span)}
                        except Exception:
                            return {}  # optional labelling must never discard a transcript
                    job = asyncio.get_running_loop().run_in_executor(None, label)
                    speaker_jobs.add(job)
                    job.add_done_callback(speaker_jobs.discard)
                    return job

                async def speaker_fields(job):
                    if job is not None:
                        done, _ = await asyncio.wait([job], timeout=labeller.wait_s + 0.045)
                        if done:
                            return job.result()
                    return {}
                if model == "off":  # push-to-talk: everything between start and stop is one utterance
                    vad = lambda chunk: 1.0  # noqa: E731
                    seg = vad_module.Segmenter(start_chunks=1, min_speech_chunks=0, max_chunks=limit * 1000 // 32)
                    pause = 0  # an utterance ends at stop, or at the audio limit, never on a pause
                else:
                    vad = vad_module.LevelVAD() if model == "level" else vad_factory()
                    seg = vad_module.Segmenter(end_chunks=max(1, end_ms // 32),
                                               max_chunks=min(30, limit) * 1000 // 32)
                    pause = max(1, end_ms // 32) * 32
                partial_route = dict(speed="fast") if "asr_fast" in urls else {}
                await send(dict(type="ready", request_id=opts.request_id))

                history = list(opts.history)
                session_terms = []  # spelling hints from the user's notes, for the recognizer's next utterances

                async def utterances():
                    while (item := await queue.get()) is not None:
                        if item == "reset":  # queued, so it applies after the utterances spoken before it
                            history.clear()
                            await send(dict(type="reset"))
                            continue
                        n, pcm, job = item
                        fields = {}
                        async def emit(kind, data, n=n, job=job, fields=fields):
                            if kind == "transcript":
                                fields.update(await speaker_fields(job))
                                data.update(fields)
                            await send(dict(type=kind, utterance=n, **data))
                        u = opts.model_copy(update=dict(history=history[-20:], request_id=f"{opts.request_id}-{n}"))
                        try:
                            result = await process(u, pcm, time.monotonic(), 0, emit,
                                                   speaker=(lambda: fields.get("speaker")) if labeller else None,
                                                   session_terms=session_terms)
                        except Fault as fault:
                            await send(dict(type="error", utterance=n, error=fault.detail))
                            continue
                        await send(dict(type="final", utterance=n, result=result, **fields))
                        # In the background: the next utterance must not wait for the embedding server either.
                        tasks.append(asyncio.create_task(learn_terms(result["raw"], u, session_terms)))
                        if opts.mode == "respond" and result["raw"] and result["text"]:
                            speaker = fields.get("speaker")
                            history.extend([Turn(role="user", content=spoken_by(result["raw"], speaker)[:8000]),
                                            Turn(role="assistant", content=spoken_by(result["text"], speaker, "To")[:8000])])

                async def reply(n, pcm, cid, job):
                    """An utterance while action `cid` waits: a yes or no answers it; anything else declines it and is
                    processed as a new request. Once `cid` is answered or expired, nothing here can resolve another."""
                    p = opts.model_copy(update=dict(mode="transcribe", output_language="", **partial_route))
                    try:
                        heard = (await process(p, pcm, time.monotonic(), 0))["text"]  # without coughs
                    except Fault:
                        heard = ""
                    if not heard:
                        return  # a cough, or nothing recognised: the action keeps waiting
                    said = prompts.yes_or_no(heard)
                    resolve(cid, said is True)
                    if said is None:
                        await queue.put((n, pcm, job))
                    else:
                        await send(dict(type="transcript", utterance=n, raw=heard, answer="yes" if said else "no",
                                        **await speaker_fields(job)))

                async def partial(n, pcm):
                    p = opts.model_copy(update=dict(mode="transcribe", output_language="", **partial_route))
                    try:
                        result = await process(p, pcm, time.monotonic(), 0, session_terms=list(session_terms), preview=True)
                        if result["text"] and seg.active and current[0] == n:
                            await send(dict(type="partial", utterance=n, text=result["text"]))
                    except Fault:
                        pass  # a missed partial is harmless; the final transcript follows

                worker = asyncio.create_task(utterances())
                tasks.append(worker)
                buf, current, last_partial = bytearray(), [0], 0
                fed = started = 0  # bytes of audio scored so far; where the current utterance began (32 bytes = 1 ms)

                def span():
                    return dict(start_ms=started // 32, end_ms=fed // 32)

                async def step(piece, prob):
                    nonlocal fed, started, last_partial, partial_task
                    if labeller:
                        labeller.feed(piece)
                    event = seg.feed(piece, prob)
                    fed += len(piece)
                    if event and event[0] == "start":
                        current[0] += 1
                        last_partial, started = 0, fed - len(seg.audio())  # the audio includes the pre-roll
                        await send(dict(type="speech_start", utterance=current[0], start_ms=started // 32))
                    elif event and event[0] in ("end", "drop"):
                        if partial_task:
                            partial_task.cancel()
                        await send(dict(type="speech_end" if event[0] == "end" else "speech_dropped", utterance=current[0],
                                        **span()))
                        if event[0] == "end" and waiting[0] in confirmations:
                            # the action asked about now, not whichever is waiting once the reply is recognised
                            tasks.append(asyncio.create_task(reply(current[0], event[1], waiting[0],
                                                                   start_label(event[1], pause))))
                        elif event[0] == "end":
                            await queue.put((current[0], event[1], start_label(event[1], pause)))
                    elif seg.active and partials and prob >= seg.end_prob:
                        # Only join the chunks when sending a preview. As the prefix gets more expensive,
                        # space full re-decodes 0.6–2 s apart. Keep the first previews responsive.
                        heard = fed - started
                        interval = max(19200, min(64000, last_partial // 5))
                        if heard - last_partial >= interval and (partial_task is None or partial_task.done()):
                            last_partial = heard
                            partial_task = asyncio.create_task(partial(current[0], seg.audio()))
                while True:
                    frame = await asyncio.wait_for(ws.receive(), timeout=30)
                    if frame["type"] == "websocket.disconnect":
                        return
                    chunk = frame.get("bytes")
                    if chunk is None:
                        msg = json.loads(frame.get("text") or "null")
                        if msg == {"type": "reset"}:
                            await queue.put("reset")
                            continue
                        if isinstance(msg, dict) and msg.get("type") == "confirm":
                            resolve(msg.get("id"), msg.get("approve") is True)
                            continue
                        if msg != {"type": "stop"}:
                            raise invalid()
                        partials = False  # the last short piece must not launch another preview
                        if partial_task:
                            partial_task.cancel()
                        if buf:  # the last piece, under 32 ms: scored padded, kept at its real length
                            await step(bytes(buf), vad(bytes(buf).ljust(vad_module.CHUNK_BYTES, b"\0")))
                        event = seg.flush()
                        if event:  # every speech_start gets its speech_end or speech_dropped, even when stop cuts a blip short
                            await send(dict(type="speech_end" if event[0] == "end" else "speech_dropped", utterance=current[0],
                                            **span()))
                            if event[0] == "end":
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
                        await step(piece, vad(piece))
        except WebSocketDisconnect:
            return
        except Exception as exc:
            await ws_fail(ws, exc)
        finally:
            if partial_task:
                partial_task.cancel()
            for task in tasks:
                task.cancel()
            if labeller:
                labeller.close()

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
