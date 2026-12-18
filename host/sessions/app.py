import asyncio
import collections
import contextlib
import re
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
from .desktop import ACTION_SECONDS, DesktopTask, is_stop
from .desktop_client import DesktopWorker, WorkerError
from .mcp_tools import MCPTools
from .noise import without_noise
from .options import Options, RespondRequest, SpeakRequest, SummarizeRequest, Term, TranslateRequest, Turn

MODES = ("transcribe", "polish", "translate", "respond", "summarize")


class Fault(Exception):
    def __init__(self, status, code, message):
        self.status = status
        self.detail = dict(code=code, message=message, retryable=status >= 500 or status == 429)


def invalid():
    return Fault(400, "bad_request", "Invalid request or options.")


UPLOAD_SECONDS = 60  # longest a request body may take to arrive
KEEP_SECONDS, KEEP_MAX = 600, 1000  # finished results kept for retries: how long, and at most how many
QUEUED_UTTERANCES = 4  # per listening session, waiting for recognition
HOLD_SECONDS = 3  # how long after the speech a request a pause cut off waits for the rest of it
CHOICES = ("session", "always", "yes", "no")  # answers to a computer-use task's question
TASK_ASK_SECONDS = 120  # a computer-use task's plan and app questions; its action questions wait 60 s, as MCP ones do
DO_ON_MAC = {"type": "function", "function": {
    "name": "do_on_mac",
    # The 30B answered "use calculator to work out 23 times 47" itself, and a later task repeated an earlier one.
    "description": "Do a task in the apps on the user's Mac: open apps, click, type, for example reply to an email or "
                   "make a folder. Use it whenever the user names an app or asks for something done in one, even "
                   "when you could answer yourself. Give only the newest request, in the user's words; never repeat "
                   "an earlier task. Returns what was done: tell the user only what it says, never content it does not give.",
    "parameters": {"type": "object", "properties": {"task": {"type": "string"}}, "required": ["task"]}}}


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
# Labs computer use on a model on this Mac: macOS swapped the idle 30B out within minutes (44-65 s to page it back).
KEEP_WARM_S = 20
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


def _mac_answers_file():
    return Path(os.getenv("OPENVOICE_DATA_DIR", "~/.openvoice")).expanduser() / "mac-answers.json"


def load_mac_answers():
    try:
        answers = json.loads(_mac_answers_file().read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return []
    return [a for a in answers if isinstance(a, str) and re.fullmatch(r"[0-9a-f]{64}", a)] if isinstance(answers, list) else []


def save_mac_answers(answers):
    """Only the answers' hashes (notes.noted_key), never their text: an answer can quote the user's files."""
    f = _mac_answers_file()
    try:
        f.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        f.write_text(json.dumps(list(answers)), encoding="utf-8")
        os.chmod(f, 0o600)
    except OSError:
        pass  # only follow-ups lose their marking


def as_mac_calls(history, answers):
    """History messages with each answer a Mac task gave (`answers`: their hashes) preceded by its do_on_mac call
    and result."""
    out = []
    for i, t in enumerate(history):
        if t["role"] == "assistant" and notes_module.noted_key(t["content"]) in answers and out and out[-1]["role"] == "user":
            cid = f"mac-{i}"
            out += [{"role": "assistant", "content": "", "tool_calls": [{"id": cid, "type": "function", "function": {
                        "name": "do_on_mac", "arguments": json.dumps({"task": out[-1]["content"]})}}]},
                    {"role": "tool", "tool_call_id": cid, "content": t["content"]}]
        out.append(t)
    return out


def create_app(transport=None, vad_factory=None, mcp=None, speaker_factory=None, desktop=None):
    """vad_factory: makes one voice-activity scorer per listening session (tests inject a fake).
    mcp: MCP tools to offer in respond mode; by default the servers listed in the OPENVOICE_MCP file.
    speaker_factory: makes one speaker labeller per listening session (tests inject a fake; default: the diarizer).
    desktop: the computer-use worker (tests inject a fake; default: one on OPENVOICE_CUA_PYTHON)."""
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
    # Respond-mode lookups send their query off the device: opt-in only (Local First, AGENTS.md).
    tools_on = os.getenv("OPENVOICE_TOOLS") == "1"
    styles_path = os.getenv("OPENVOICE_STYLES")  # the user's per-app and per-field styles (design: app-aware styles)
    # Later-milestone features land behind Labs, off by default (AGENTS.md): speaker labels until Meetings.
    labels_on = os.getenv("OPENVOICE_LABS") == "1" and (speaker_factory is not None or diarizer.available())
    speaker_factory = speaker_factory or (lambda: diarizer.DiarSession(diarizer.load()))
    speak_on = os.getenv("OPENVOICE_LABS") == "1" and "tts" in urls  # speech output, until Speak
    # Computer use in Agent mode (Labs): the cua route exists only with OPENVOICE_LABS=1; the engine is the user's build.
    cua_python = os.getenv("OPENVOICE_CUA_PYTHON", "")
    cua_on = "cua" in routes and os.path.isfile(cua_python)
    desk = dict(task=None, owner=None, feeds=0)  # the one task this host runs, the asyncio task running it, feed users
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
        r = await app.state.client.post(urls["embed"] + "/v1/embeddings", json={"model": models["embed"], "input": texts})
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
        """One tiny real request to a model server; failures are ignored (a real request reports them)."""
        if not warm_on or time.monotonic() - warmed.get(name, -WARM_GAP) < WARM_GAP:
            return
        warmed[name] = time.monotonic()
        for attempt in range(tries):
            try:
                if name.startswith("asr"):
                    r = await app.state.client.post(urls[name] + "/v1/audio/transcriptions", data={"model": models[name]},
                                                    files={"file": ("warm.wav", wav(WARM_AUDIO), "audio/wav")})
                elif name == "embed":
                    r = await app.state.client.post(urls[name] + "/v1/embeddings", json={"model": models[name], "input": ["hi"]})
                else:
                    r = await app.state.client.post(urls[name] + "/v1/chat/completions", json={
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
        if "mt" in names and (urls["mt"], models["mt"]) == (urls["llm"], models["llm"]):
            names[names.index("mt")] = "llm"  # one model serves both
        for n in names:
            task = asyncio.create_task(warm(n))
            warming.add(task)  # a task nobody holds can be collected before it runs
            task.add_done_callback(warming.discard)

    async def keep_warm(name):
        """A tiny request every KEEP_WARM_S keeps the model's pages in memory (about 0.1 s of GPU each)."""
        while True:
            await asyncio.sleep(KEEP_WARM_S)
            warmed.pop(name, None)
            await warm(name)

    confirmations = {}  # confirm id -> (Future, choices: None for an MCP action), while it waits for the user
    speaker_jobs = set()  # labelling threads in flight, across sessions; they can outlive a disconnect

    @asynccontextmanager
    async def lifespan(app):
        # Model servers are local unless the user set one (no proxy either way); each route's API key goes only to
        # its own server. The built-in tools go to the internet, through the system proxy if set.
        async with httpx.AsyncClient(transport=transport, timeout=60, trust_env=False, auth=router.Keys(routes)) as client, \
                httpx.AsyncClient(transport=transport, timeout=60) as web, AsyncExitStack() as stack:
            app.state.client, app.state.web = client, web
            # One worker and one "This session" approval set for the host's lifetime: approvals last until OpenVoice quits.
            app.state.desktop = (desktop or DesktopWorker(cua_python, action_timeout=ACTION_SECONDS)) if cua_on else None
            app.state.session_apps = set()
            # answers a do_on_mac task gave, for follow-ups; kept on disk so a restart doesn't turn them back into
            # plain sentences, which the 8B copied ("I have opened Text Edit, ..." with no task)
            if not cua_on:
                with contextlib.suppress(OSError):  # an unusable data folder must not stop the host
                    _mac_answers_file().unlink(missing_ok=True)
            app.state.mac_answers = collections.deque(load_mac_answers() if cua_on else [], maxlen=50)
            app.state.desktop_input = None  # the input the engine was last started with; None: start it before use
            if mcp is None and os.getenv("OPENVOICE_MCP"):
                await mcp_tools.start(os.environ["OPENVOICE_MCP"], stack)
            keeper = asyncio.create_task(keep_notes()) if index else None
            names = [k for k in ("asr", "asr_fast", "llm") if k in urls] + (["embed"] if index else [])
            names += ["mt"] if (urls["mt"], models["mt"]) != (urls["llm"], models["llm"]) else []
            warmers = [asyncio.create_task(warm(n, WARM_TRIES)) for n in names]
            if cua_on and routes["cua"].local:
                warmers.append(asyncio.create_task(keep_warm("cua")))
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
                if app.state.desktop:
                    await app.state.desktop.close()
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
        async def probe(k):
            try:
                response = await app.state.client.get(urls[k] + "/v1/models", timeout=3)
                response.raise_for_status()
                return any(row["id"] == models[k] for row in response.json()["data"])
            except (httpx.HTTPError, KeyError, TypeError, ValueError):
                return False
        names = [k for k in ("asr", "llm", "asr_fast") if k in urls] + (["embed"] if index else []) + (["tts"] if speak_on else [])
        if (urls["mt"], models["mt"]) != (urls["llm"], models["llm"]):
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
                r = await app.state.client.get(urls[k] + "/v1/models", timeout=3)
                contexts[k] = next((row.get("max_model_len") for row in r.json()["data"] if row["id"] == models[k]), None)
            except (httpx.HTTPError, KeyError, TypeError, ValueError):
                return wanted  # unknown for now; asked again next time
        return min(wanted, contexts[k] or wanted)

    async def translate(text, target, dictionary):
        """Returns (translation, None) or (None, warning). Never raises for model trouble: callers keep the source."""
        try:
            r = await app.state.client.post(urls["mt"] + "/v1/chat/completions", json={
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
            r = await app.state.client.post(urls["llm"] + "/v1/chat/completions", json={
                "model": models["llm"], "messages": prompts.messages(raw, opts), "temperature": 0})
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
            r = await app.state.client.post(urls["llm"] + "/v1/chat/completions", json={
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

    def names_allowed_app(raw, opts):
        """Whether the request names an app computer use may use ("calculator" for com.apple.calculator)."""
        w = re.findall(r"[a-z]+", raw.lower())
        # and up to three adjacent words joined: speech gives "Text Edit" for com.apple.TextEdit
        words = {"".join(w[i:i + n]) for n in (1, 2, 3) for i in range(len(w))}
        return any(b.rsplit(".", 1)[-1].lower() in words for b in {*opts.computer.apps, *app.state.session_apps})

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
        own = not opts.context.selected_text and not private
        specs = (tools.SPECS if tools_on and own else []) + actions
        specs += [DO_ON_MAC] if cua_on and opts.computer.enabled and own else []
        offered = {t["function"]["name"] for t in specs}
        shown = [(index.label(h.path), h.heading, h.text) for h in notes]
        messages, calls = prompts.respond(raw, opts, actions=bool(actions) or "do_on_mac" in offered,
                                          mac="do_on_mac" in offered, speakers=speakers, notes=shown,
                                          unmatched=carried and not notes and searches_notes(opts)), []
        if "do_on_mac" in offered:
            # shown as plain sentences, earlier Mac answers were copied: the 8B wrote "I have opened Text Edit, ..." and
            # ran no task; shown as the call and its result, it calls do_on_mac again
            messages[1:-1] = as_mac_calls(messages[1:-1], app.state.mac_answers)
        mac_task = raw  # the user's words: the model's rewrite turned "summarise the report" into "open the report"
        if "do_on_mac" in offered and isinstance(messages[-1]["content"], str):
            last = opts.history[-1].content if opts.history and opts.history[-1].role == "assistant" else None
            if names_allowed_app(raw, opts):
                # the system rule alone lost to a history whose earlier Calculator answer read as plain text
                # "if it asks": a plain "call do_on_mac" ran a task for "Is Calculator better than a spreadsheet?"
                messages[-1]["content"] += "\n(This names an app on the Mac: if it asks for something to be done there, call do_on_mac.)"
            elif last is not None and notes_module.noted_key(last) in app.state.mac_answers:
                # after "YouTube is open in Safari.", "search for cat videos" was answered "Searching..." with no task
                messages[-1]["content"] += "\n(The last request was done on the Mac: if this one asks for more there, call do_on_mac.)"
                earlier = next((t.content for t in reversed(opts.history) if t.role == "user"), None)
                if earlier:  # so "now zip it" still says what "it" is
                    mac_task = f"{raw}\n(The request before this one, done on the Mac: {earlier})"
        try:
            for turn in range(3):  # at most two tool rounds, then a final answer without tools
                text, shown, pending, last, finish = "", 0, {}, turn == 2, None
                async with app.state.client.stream("POST", urls["llm"] + "/v1/chat/completions", json={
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
                    if answer and any(c["name"] == "do_on_mac" for c in calls):
                        app.state.mac_answers.append(notes_module.noted_key(answer))
                        save_mac_answers(app.state.mac_answers)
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
                    if c["name"] == "do_on_mac" and any(x["name"] == "do_on_mac" for x in calls):
                        # a retried task doubles the wait and repeats what just failed
                        messages.append({"role": "tool", "tool_call_id": c["id"], "content":
                                         "Not done: a task already ran for this request. Tell the user its result."})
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
                    result = await (do_on_mac(mac_task, opts, emit, can_ask) if c["name"] == "do_on_mac"
                                    else mcp_tools.call(c["name"], args) if c["name"] in mcp_tools
                                    else tools.run(app.state.web, c["name"], args))
                    calls.append(dict(name=c["name"], arguments=args, ms=round((time.monotonic()-t)*1000),
                                      **({} if approved is None else dict(approved=True))))
                    messages.append({"role": "tool", "tool_call_id": c["id"], "content": result})
        except (httpx.HTTPError, ValueError, IndexError, KeyError, TypeError):
            pass
        return None, calls

    async def ask(emit, name, args, wait=60, kind=None, label=None, choices=None):
        """Sends a `confirm` event and waits for POST /v1/confirm, a listen-session answer, or the timeout (= no).
        An MCP action's question returns True or False; a task's (`kind` and `choices`) returns one of the choices."""
        cid = uuid.uuid4().hex
        answer = asyncio.get_running_loop().create_future()
        confirmations[cid] = (answer, choices)
        try:
            await emit("confirm", dict(id=cid, name=name, label=label or mcp_tools.label(name), arguments=args,
                                       timeout_s=wait, **(dict(kind=kind, choices=choices) if choices else {})))
            return await asyncio.wait_for(answer, wait)
        except TimeoutError:
            return "no" if choices else False
        finally:
            confirmations.pop(cid, None)

    def resolve(cid, answer):
        """answer: approve (True/False) or a choice. approve true is a task question's mildest yes ("yes" or
        "session"); a choice the question doesn't offer is a no."""
        entry = confirmations.get(cid)
        if entry is None or entry[0].done():
            return False
        future, choices = entry
        said = "yes" if answer is True else answer
        if choices is None:
            future.set_result(said == "yes")
        else:
            future.set_result(said if said in choices else choices[0] if said == "yes" else "no")
        return True

    def lost(e):
        """A worker that died (and restarts on its next call) has no engine: the next use starts it again."""
        if e.code in ("worker_failed", "not_started"):
            app.state.desktop_input = None

    async def engine(computer, feed_open):
        """Starts the engine only when it isn't running with this input, so the Computer and its feed are reused;
        opens the feed after a start or when asked."""
        worker = app.state.desktop
        fresh = app.state.desktop_input != computer.input
        if fresh:
            app.state.desktop_input = None
            await worker.call("start", input=computer.input)
            app.state.desktop_input = computer.input
        if fresh or feed_open:
            try:
                await worker.call("feed_open")
            except WorkerError as e:  # without the feed (no Screen Recording), steps wait less precisely
                lost(e)
                if e.code == "worker_failed":
                    raise

    def stop_task():
        """Stops the running task and answers its waiting question no, so it ends now, stopped. MCP confirms (no
        choices) are left alone. Returns whether a task was running."""
        if desk["task"] is None:
            return False
        desk["task"].stop()  # first, so the "no" wakes a stopped task
        for cid, (_, choices) in list(confirmations.items()):
            if choices:
                resolve(cid, "no")
        return True

    async def feed_off():
        """One user of the window feed is done; the last one closes it (capture runs only while Agent does)."""
        desk["feeds"] -= 1
        if not desk["feeds"]:
            try:
                await app.state.desktop.call("feed_close")
            except WorkerError as e:
                lost(e)

    async def do_on_mac(text, opts, emit, can_ask):
        """Runs one computer-use task (Labs) and returns its result line, for the model. One task per host at a time."""
        if not isinstance(text, str) or not text.strip():
            return "Not done: no task was given."
        if desk["task"] is not None:
            return "Not done: the Mac is busy with another task. Tell the user to wait for it or stop it."
        worker = app.state.desktop

        async def asked(kind, label, choices):
            if not can_ask:
                return "no"  # a plain request cannot ask: Auto mode, which never asks, still works there
            wait = TASK_ASK_SECONDS if kind in ("plan", "app") else 60
            return await ask(emit, "do_on_mac", {}, wait, kind, label, choices)
        task = DesktopTask(text, opts.computer, worker=worker, client=app.state.client, route=routes["cua"], emit=emit,
                           ask=asked, session_apps=app.state.session_apps)
        desk.update(task=task, owner=asyncio.current_task(), feeds=desk["feeds"] + 1)
        try:
            await emit("task", dict(state="started", text=text))
            try:
                await engine(opts.computer, desk["feeds"] == 1)  # alone: a typed task opens the feed for itself
                out = await task.run()
            except WorkerError as e:
                lost(e)
                out = dict(status="failed", result=f"Failed: {e.code}", always_apps=[])
            if out["status"] == "failed":
                app.state.desktop_input = None  # run() reports worker errors as results: start afresh next time
            await emit("task", dict(state="ended", text=out["result"], status=out["status"],
                                    always_apps=out["always_apps"]))
            # A done line is written from the screen. A text model off this device that isn't also the computer-use
            # model has no consent to see it: it is told only that the task is done (other results are built by code).
            if out["status"] == "done" and not routes["llm"].local and routes["cua"].url != routes["llm"].url:
                return "Done."
            return out["result"]
        finally:
            desk.update(task=None, owner=None)
            await feed_off()

    async def process(opts, pcm, start, decode_ms, emit=None, speaker=None, session_terms=None, before="", hold=False):
        """speaker: in a labelled listen session, returns this utterance's label (or None) once the transcript is
        out, so the model is told who is talking. session_terms: in a listen session, terms from the user's notes
        found in earlier utterances; the recognizer gets them after the user's own.
        before: the start of the request, heard before a pause cut it off. hold: a request that stops mid-sentence
        is returned unanswered with the warning held_unfinished, its transcript in raw, to be joined to the next."""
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
            heard, raw = raw, without_noise(raw)
            if raw != heard:
                warnings.append("noise_removed")  # a cough or sneeze written as a word, or only hesitation
            if language == "auto":  # the recognizer reported none: read it from the transcript
                language = prompts.spoken_language(raw) or "auto"
            if emit:
                await emit("transcript", dict(raw=heard, language=language))
            if language == "auto":
                warnings.append("language_uncertain")
        if before:
            heard, raw = f"{before} {heard}".strip(), f"{before} {raw}".strip()
        if hold and raw and prompts.unfinished(raw):
            warnings.append("held_unfinished")
            return dict(request_id=opts.request_id, mode=opts.mode, raw=raw, text="", language=language,
                        warnings=warnings, timings_ms=timings, models=used)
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
                audio = await speech.synthesize(app.state.client, urls["tts"], models["tts"], req.text, req.voice,
                                                req.language)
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
                            history=[t.model_dump() for t in req.history], context=req.context.model_dump(),
                            computer=req.computer.model_dump()))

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
        return JSONResponse(None, status_code=204)

    @app.post("/v1/confirm")
    async def confirm(request: Request):
        """The answer to a `confirm` event: {"id": ..., "approve": true|false} or {"id": ..., "choice": ...}."""
        auth(request)
        try:
            body = json.loads(await request.body())
            key = "choice" if "choice" in body else "approve"
            cid, answer = body["id"], body[key]
            if not isinstance(cid, str) or (answer not in CHOICES if key == "choice" else not isinstance(answer, bool)):
                raise ValueError
        except (ValueError, KeyError, TypeError):
            raise invalid() from None
        if not resolve(cid, answer):
            raise Fault(404, "not_found", "No action is waiting for that id.")
        return {"id": cid, key: answer}

    @app.post("/v1/task/stop")
    async def task_stop(request: Request):
        """Stops the running computer-use task before its next action (the Stop button)."""
        auth(request)
        return dict(stopped=stop_task())

    @app.websocket("/v1/listen")
    async def listen(ws: WebSocket):
        """Hands-free session: the client streams the microphone; the host finds utterances with a VAD model,
        sends live partial text while the user speaks, and processes each utterance in the chosen mode.
        In respond mode the session keeps the conversation, so each utterance is a follow-up."""
        await ws.accept()
        # Bounded: while recognition lags, reading the socket pauses, so audio can't pile up (backpressure).
        lock, queue, tasks, labeller = asyncio.Lock(), asyncio.Queue(maxsize=QUEUED_UTTERANCES), [], None
        waiting = [None]  # id of the action this session was last asked to confirm
        worker, feed = None, False  # the utterances task (it runs this session's computer-use task); a feed held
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
                if cua_on and opts.computer.enabled and opts.mode == "respond":
                    # Agent with computer use: the window feed runs for the whole session, so a task needs no warm-up.
                    feed, desk["feeds"] = True, desk["feeds"] + 1

                    async def feed_on():
                        if desk["task"] is None:  # a running task has the feed open, on its own Computer
                            try:
                                await engine(opts.computer, True)
                            except WorkerError as e:
                                lost(e)
                    tasks.append(asyncio.create_task(feed_on()))
                await send(dict(type="ready", request_id=opts.request_id))

                history = list(opts.history)
                session_terms = []  # spelling hints from the user's notes, for the recognizer's next utterances

                async def rest():
                    """The utterance after one a pause cut off, or "alone" when none starts within HOLD_SECONDS."""
                    quiet = time.monotonic()
                    while True:
                        try:
                            return await asyncio.wait_for(queue.get(), 0.25)
                        except TimeoutError:
                            if seg.active:
                                quiet = time.monotonic()
                            elif time.monotonic() - quiet > HOLD_SECONDS:
                                return "alone"

                async def utterances():
                    cut = ""  # a request a pause cut off ("calculate twenty three times, ah,"): it waits for the rest
                    while (item := await (rest() if cut else queue.get())) is not None:
                        if item == "reset":  # queued, so it applies after the utterances spoken before it
                            history.clear()
                            cut = ""
                            await send(dict(type="reset"))
                            continue
                        before, alone, cut = cut, item == "alone", ""
                        n, pcm, job = (current[0], b"", None) if alone else item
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
                                                   session_terms=session_terms, before=before,
                                                   hold=opts.mode == "respond" and not alone and not labeller)
                        except Fault as fault:
                            await send(dict(type="error", utterance=n, error=fault.detail))
                            continue
                        if "held_unfinished" in result["warnings"]:
                            cut = result["raw"]
                            # nothing to show yet: the rest of the request comes with the next utterance's final
                            result.update(raw="", text="")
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
                    if desk["owner"] is worker and is_stop(heard):  # stops this session's task, not just its question
                        await to_task(n, job, heard)
                        return
                    said = prompts.yes_or_no(heard)
                    resolve(cid, said is True)
                    if said is None:
                        await (to_task(n, job, heard) if desk["owner"] is worker else queue.put((n, pcm, job)))
                    else:
                        await send(dict(type="transcript", utterance=n, raw=heard, answer="yes" if said else "no",
                                        **await speaker_fields(job)))

                async def to_task(n, job, heard):
                    """Speech while this session's task runs: a stop word stops it, anything else goes to its next step."""
                    if stop := is_stop(heard):
                        stop_task()
                    else:
                        desk["task"].say(heard)
                    await send(dict(type="transcript", utterance=n, raw=heard, task="stop" if stop else "said",
                                    **await speaker_fields(job)))

                async def during_task(n, pcm, job):
                    p = opts.model_copy(update=dict(mode="transcribe", output_language="", **partial_route))
                    try:
                        heard = (await process(p, pcm, time.monotonic(), 0))["text"]  # without coughs
                    except Fault:
                        heard = ""
                    if heard and desk["owner"] is worker:
                        await to_task(n, job, heard)
                    elif heard:  # the task ended while this was recognised: a new request
                        await queue.put((n, pcm, job))

                async def partial(n, pcm):
                    p = opts.model_copy(update=dict(mode="transcribe", output_language="", **partial_route))
                    try:
                        result = await process(p, pcm, time.monotonic(), 0, session_terms=list(session_terms))
                        if result["text"] and seg.active and current[0] == n:
                            await send(dict(type="partial", utterance=n, text=result["text"]))
                    except Fault:
                        pass  # a missed partial is harmless; the final transcript follows

                worker = asyncio.create_task(utterances())
                tasks.append(worker)
                buf, current, last_partial, partial_task = bytearray(), [0], 0, None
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
                        elif event[0] == "end" and desk["owner"] is worker:  # on a side path: the queue waits for the task
                            tasks.append(asyncio.create_task(during_task(current[0], event[1],
                                                                         start_label(event[1], pause))))
                        elif event[0] == "end":
                            await queue.put((current[0], event[1], start_label(event[1], pause)))
                    elif seg.active and partials:
                        heard = len(seg.audio())
                        if heard - last_partial >= 19200 and not (partial_task and not partial_task.done()):
                            last_partial = heard  # about every 0.6 s of new speech, one at a time
                            partial_task = asyncio.create_task(partial(current[0], seg.audio()))
                            tasks.append(partial_task)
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
                            choice = msg.get("choice")
                            resolve(msg.get("id"), choice if choice in CHOICES else msg.get("approve") is True)
                            continue
                        if msg == {"type": "task_stop"}:
                            stop_task()
                            continue
                        if msg != {"type": "stop"}:
                            raise invalid()
                        if desk["owner"] is worker:
                            stop_task()  # the session ends: its task stops, then is answered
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
            if worker is not None and desk["owner"] is worker:
                stop_task()  # before its next action; the cancel below ends the wait for this one
            for task in tasks:
                task.cancel()
            if labeller:
                labeller.close()
            if feed:
                await feed_off()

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
