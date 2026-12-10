"""Durable jobs: a long recording, worked through piece by piece, that survives a host restart
(docs/subsystems/durable-jobs.md).

Each job has a folder: its audio (16 kHz mono PCM16) until the job ends, and job.json, written after every piece,
so a restart resumes from the first piece not done.
"""
import json
import os
import re
import shutil
import time
import uuid

import numpy as np

RATE, FRAME = 16000, 1600  # samples per second; the 100 ms frames a cut is placed in
PIECE_S, SLACK_S = 30, 5  # a piece is about 30 s: cut at the quietest 100 ms within 5 s of that
ID = re.compile(r"[0-9a-f]{32}")
CJK = re.compile(r"[　-鿿가-힯＀-￯]")


def cuts(pcm):
    """Where to cut a recording into pieces, in samples: about every PIECE_S, at the quietest 100 ms, so a cut
    falls between words rather than in one."""
    x = np.frombuffer(pcm, dtype="<i2")
    out, at = [], 0
    while len(x) - at > (PIECE_S + SLACK_S) * RATE:
        lo = at + (PIECE_S - SLACK_S) * RATE
        loud = np.abs(x[lo:lo + 2 * SLACK_S * RATE].astype(np.int32)).reshape(-1, FRAME).sum(axis=1)
        at = lo + int(loud.argmin()) * FRAME + FRAME // 2
        out.append(at)
    return out


def joined(texts):
    """The pieces' text as one: a space between words, none next to Chinese, Japanese or Korean."""
    out = ""
    for t in filter(None, (t.strip() for t in texts)):
        out += t if not out or CJK.match(out[-1]) or CJK.match(t[0]) else " " + t
    return out


class Jobs:
    """The jobs on disk, in `folder` (made 0700; files 0600)."""

    def __init__(self, folder):
        self.folder = folder

    def create(self, pcm, options):
        job = dict(id=uuid.uuid4().hex, status="queued", created=time.time(), options=options,
                   bounds=[0, *cuts(pcm), len(pcm) // 2], pieces=[], error=None)
        self.folder.mkdir(mode=0o700, parents=True, exist_ok=True)
        (self.folder / job["id"]).mkdir(mode=0o700)
        self._write(self.folder / job["id"] / "audio.pcm", pcm)
        self.save(job)
        return job

    def load(self, jid):
        try:
            return json.loads((self.folder / jid / "job.json").read_text()) if ID.fullmatch(jid) else None
        except (OSError, ValueError):
            return None

    def all(self):
        found = [self.load(p.name) for p in self.folder.iterdir()] if self.folder.is_dir() else []
        return sorted((j for j in found if j), key=lambda j: j["created"])

    def save(self, job):
        """Written whole, then renamed over the old one: a crash leaves one or the other, never half."""
        path = self.folder / job["id"] / "job.json"
        self._write(path.with_suffix(".tmp"), json.dumps(job, ensure_ascii=False).encode())
        os.replace(path.with_suffix(".tmp"), path)

    def audio(self, job, i):
        """Piece i's audio."""
        start, end = job["bounds"][i], job["bounds"][i + 1]
        with open(self.folder / job["id"] / "audio.pcm", "rb") as f:
            f.seek(2 * start)
            return f.read(2 * (end - start))

    def end(self, job, status, error=None):
        """Done, failed or cancelled: the audio goes; the text stays until the job is deleted."""
        job.update(status=status, error=error)
        self.save(job)
        (self.folder / job["id"] / "audio.pcm").unlink(missing_ok=True)

    def delete(self, jid):
        shutil.rmtree(self.folder / jid, ignore_errors=True)

    @staticmethod
    def view(job):
        """A job as GET /v1/jobs/{id} shows it."""
        done = job["bounds"][len(job["pieces"])]
        return dict(id=job["id"], status=job["status"], created=job["created"],
                    mode=job["options"].get("mode", "polish"),
                    progress=dict(done_ms=done // 16, total_ms=job["bounds"][-1] // 16),
                    raw=joined(p["raw"] for p in job["pieces"]), text=joined(p["text"] for p in job["pieces"]),
                    error=job["error"])

    @staticmethod
    def _write(path, data):
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "wb") as f:
            f.write(data)
