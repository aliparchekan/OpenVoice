"""Host-side client for host/workers/desktop_worker.py (runs in the engine's Python)."""
import asyncio
import json
import logging
import os
from pathlib import Path

log = logging.getLogger(__name__)
_WORKER = Path(__file__).resolve().parent.parent / "workers" / "desktop_worker.py"


class WorkerError(Exception):
    def __init__(self, code: str, detail: str = ""):
        super().__init__(f"{code}: {detail}")
        self.code, self.detail = code, detail


class DesktopWorker:
    def __init__(self, python: str, *, action_timeout: float = 20.0):
        self.python, self.action_timeout = python, action_timeout
        self._proc = None
        self._id = 0
        self._lock = asyncio.Lock()

    async def _spawn(self):
        # The engine's venv python finds its own packages. The host's PYTHON* settings would point it at the host's,
        # and OPENVOICE_* carries the host's token and API keys, which the engine never needs. Big limit: replies
        # carry base64 images.
        env = {k: v for k, v in os.environ.items() if not k.startswith(("PYTHON", "OPENVOICE_"))}
        # The engine reads the window after every action (up to 5 s; 2 s per click measured); the task reads after
        # each reply anyway, so the engine's own read only costs time.
        env.setdefault("COMPUTER_USE_POSTWRITE_OBSERVATION_MS", "1")
        self._proc = await asyncio.create_subprocess_exec(
            self.python, str(_WORKER), stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.DEVNULL, env=env, limit=64 * 1024 * 1024)

    async def _kill(self):
        p, self._proc = self._proc, None
        if p is None:
            return
        if p.returncode is None:
            p.kill()
        p.stdin.close()
        try:
            await asyncio.wait_for(p.wait(), 2)  # reap, so the pipes and transport close
        except asyncio.TimeoutError:
            pass

    async def call(self, op: str, **args) -> dict:
        async with self._lock:
            if self._proc is None or self._proc.returncode is not None:
                try:
                    await self._spawn()
                except OSError:
                    log.warning("desktop worker op=%s spawn failed", op)
                    raise WorkerError("worker_failed", "cannot start worker") from None
            self._id += 1
            rid, t0 = self._id, asyncio.get_running_loop().time()
            try:
                self._proc.stdin.write((json.dumps({"id": rid, "op": op, "args": args}) + "\n").encode())
                await self._proc.stdin.drain()
                while True:
                    raw = await asyncio.wait_for(self._proc.stdout.readline(), self.action_timeout)
                    if not raw:
                        raise EOFError
                    reply = json.loads(raw)
                    if not isinstance(reply, dict):
                        raise ValueError
                    if reply.get("id") == rid:
                        break
            except asyncio.TimeoutError:
                await self._kill()
                log.warning("desktop worker op=%s timeout", op)
                raise WorkerError("worker_failed", "timeout") from None
            except (EOFError, OSError, ValueError):
                await self._kill()
                log.warning("desktop worker op=%s died", op)
                raise WorkerError("worker_failed", "worker exited") from None
            log.info("desktop worker op=%s ok=%s %.2fs%s", op, reply.get("ok"), asyncio.get_running_loop().time() - t0,
                     "" if reply.get("ok") else f" code={(reply.get('error') or {}).get('code')}")  # a fixed word
            if not reply.get("ok"):
                e = reply.get("error") or {}
                raise WorkerError(e.get("code", "error"), e.get("detail", ""))
            return reply["result"]

    async def close(self) -> None:
        if self._proc is not None and self._proc.returncode is None:
            try:
                await self.call("close")
            except WorkerError:
                pass
        await self._kill()
