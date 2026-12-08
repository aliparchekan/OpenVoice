"""The user's notes folders, indexed on the device (Listen: local knowledge base).

OPENVOICE_NOTES names a JSON settings file (host/notes.example.json). Notes are split into short passages, embedded
by the local `embed` route, and kept in a SQLite file in the host's data folder. Respond mode answers from the passages
that match a request; dictation borrows their names and terms as spellings to keep.
Nothing here logs a path, a passage, a query or a term: counts, timings and error types only.
"""
import asyncio
import hashlib
import json
import logging
import os
import re
import sqlite3
import stat
import time
from collections import defaultdict
from dataclasses import dataclass
from pathlib import Path

import numpy as np
from typing import Annotated

from pydantic import Field, StringConstraints

from .options import Fields

log = logging.getLogger("openvoice.notes")
PASSAGE_CHARS = 800
SETTINGS_MAX_BYTES = 256 * 1024

Word = Annotated[str, StringConstraints(min_length=1, max_length=100)]


class UseFor(Fields):
    answers: bool = True
    dictation: bool = True


class Settings(Fields):
    folders: list[Annotated[str, StringConstraints(min_length=1, max_length=4096)]] = Field(min_length=1, max_length=20)
    extensions: list[Annotated[str, StringConstraints(pattern=r"^\.[A-Za-z0-9]{1,10}$")]] = Field(
        default_factory=lambda: [".md", ".markdown", ".txt"], min_length=1, max_length=20)
    max_file_kb: int = Field(default=1024, ge=1, le=102400)
    max_files: int = Field(default=5000, ge=1, le=100000)
    min_score: float = Field(default=0.45, ge=0, le=1)
    rescan_minutes: float = Field(default=5, ge=0.5, le=1440)
    use_for: UseFor = Field(default_factory=UseFor)
    exclude_terms: list[Word] = Field(default_factory=list, max_length=500)
    extra_terms: list[Word] = Field(default_factory=list, max_length=500)


def load_settings(path):
    """The settings file, or None when it is missing, too large or invalid (logged without its content)."""
    try:
        path = Path(path).expanduser()
        st = path.stat()
        if not stat.S_ISREG(st.st_mode) or st.st_size > SETTINGS_MAX_BYTES:
            raise ValueError
        return Settings.model_validate_json(path.read_bytes())
    except Exception:  # never let a broken file break the host
        log.warning("OPENVOICE_NOTES is missing or not a valid notes settings file")
        return None


class SettingsFile:
    """The settings file, re-read when it changes; an invalid edit keeps the last valid settings."""

    def __init__(self, path):
        self.path, self.key, self.value = Path(path).expanduser(), None, None

    def get(self):
        try:
            st = self.path.stat()
            key = (st.st_mtime_ns, st.st_size, st.st_ino)
        except OSError:
            key = None
        if key != self.key:
            self.key = key
            self.value = load_settings(self.path) or self.value
        return self.value


def note_files(settings):
    """(absolute paths of the notes to index, how many were skipped for size or count). Hidden files and folders and
    symbolic links are never followed, so nothing outside the chosen folders is read."""
    exts = {e.lower() for e in settings.extensions}
    found, seen, skipped, limit = [], set(), 0, settings.max_file_kb * 1024
    for folder in settings.folders:
        root = Path(folder).expanduser().resolve()
        if not root.is_dir():
            continue
        for d, dirs, files in os.walk(root, followlinks=False):
            dirs[:] = sorted(x for x in dirs if not x.startswith("."))
            for name in sorted(files):
                p = Path(d) / name
                if name.startswith(".") or p.suffix.lower() not in exts or p in seen:
                    continue
                try:
                    st = p.lstat()
                except OSError:
                    continue
                if not stat.S_ISREG(st.st_mode):
                    continue  # a symbolic link, a device or a pipe
                if st.st_size > limit or len(found) >= settings.max_files:
                    skipped += 1
                    continue
                seen.add(p)
                found.append(p)
    return found, skipped


HEADING = re.compile(r"^#{1,6}\s+(.*?)[\s#]*$")
SENTENCE_END = re.compile(r"(?<=[.!?。！？])\s*")


def pieces(paragraph):
    """A paragraph in pieces of at most PASSAGE_CHARS, split at sentence ends, else cut."""
    if len(paragraph) <= PASSAGE_CHARS:
        return [paragraph]
    out, buf = [], ""
    for sentence in filter(None, SENTENCE_END.split(paragraph)):
        while len(sentence) > PASSAGE_CHARS:
            if buf:
                out, buf = out + [buf], ""
            out.append(sentence[:PASSAGE_CHARS])
            sentence = sentence[PASSAGE_CHARS:]
        if buf and len(buf) + 1 + len(sentence) > PASSAGE_CHARS:
            out, buf = out + [buf], ""
        buf = f"{buf} {sentence}" if buf else sentence
    return out + [buf] if buf else out


def passages(text):
    """(heading, text) passages of at most PASSAGE_CHARS: Markdown headings start a new one, paragraphs are packed."""
    out, heading, paragraphs, lines = [], "", [], []

    def end_paragraph():
        if lines:
            paragraphs.append("\n".join(lines))
            lines.clear()

    def flush():
        end_paragraph()
        buf = ""
        for piece in (p for para in paragraphs for p in pieces(para)):
            if buf and len(buf) + 2 + len(piece) > PASSAGE_CHARS:
                out.append((heading, buf))
                buf = ""
            buf = f"{buf}\n\n{piece}" if buf else piece
        if buf:
            out.append((heading, buf))
        paragraphs.clear()

    for line in text.splitlines():
        if m := HEADING.match(line):
            flush()
            heading = m[1][:200]
        elif line.strip():
            lines.append(line.strip())
        else:
            end_paragraph()
    flush()
    return out


# Capitalised words that are not names worth keeping (they start many sentences or are calendar words).
COMMON = set("""i ok am pm tbd faq etc monday tuesday wednesday thursday friday saturday sunday january february march
april may june july august september october november december""".split())
TOKEN = re.compile(r"[A-Za-z][A-Za-z0-9]*")


def terms(text, exclude=()):
    """Distinctive terms in a passage, first seen first, at most 20: words with an inner capital (openJiuwen), letters
    with digits (Qwen3, GB10), acronyms (MCP) and capitalised words inside a sentence (names).
    shortcut: Latin-script terms only; Chinese names need a segmenter, add one if users ask."""
    skip = {e.casefold() for e in exclude}
    out = []
    for m in TOKEN.finditer(text):
        tok = m[0]
        if tok.casefold() in COMMON or tok.casefold() in skip or tok in out or len(tok) > 40:
            continue
        before = text[:m.start()].rstrip(" \t\"'(“‘*_>#-")
        starts = not before or before[-1] in ".!?。！？\n:"
        inner = any(c.isupper() for c in tok[1:]) and any(c.islower() for c in tok)
        mixed = any(c.isdigit() for c in tok)
        acronym = 2 <= len(tok) <= 6 and tok.isupper()
        name = len(tok) > 1 and tok[0].isupper() and tok[1:].islower() and not starts
        if inner or mixed or acronym or name:
            out.append(tok)
            if len(out) == 20:
                break
    return out


def spoken(term):
    """How a term is heard and recognised, as a dictionary alias: openJiuwen -> "open jiuwen", Qwen3 -> "qwen 3";
    None when it is said as written (Sam, MCP)."""
    parts = re.findall(r"[A-Z]+(?![a-z])|[A-Z]?[a-z]+|[0-9]+", term)
    return " ".join(parts).lower() if len(parts) > 1 else None


QUERY = ("Instruct: Given a request or a dictated sentence, retrieve passages from the user's notes about the same "
         "subject\nQuery: ")
BATCH = 32
QUERY_SECONDS = 2  # a request waits this long for the embedding server, then goes on without notes
NOTED = 10_000  # answers written from notes that are remembered (by hash), newest first


def noted_key(text):
    """An answer's fingerprint: the same whether the app sends it back, cut at 8000 characters, or a labelled
    session keeps it as "[To S1] ...". Only the hash is stored, never the text."""
    plain = re.sub(r"^\[To [^\]]*\]\s*", "", text.strip())
    return hashlib.sha256(plain[:2000].encode()).hexdigest()


@dataclass
class Hit:
    path: str
    heading: str
    text: str
    terms: list
    score: float


def read_note(path):
    """The note's text, or "" for a binary file (a NUL byte early on); undecodable bytes are replaced."""
    data = path.read_bytes()
    return "" if b"\0" in data[:8192] else data.decode("utf-8", errors="replace")


class Index:
    """The passages of the user's notes and their vectors: SQLite on disk, one matrix in memory.
    embed: async (texts) -> vectors, from the local embedding server; it may raise. model: the embedding model's name;
    vectors from another model can't be compared, so a different one starts the index again."""

    def __init__(self, path, embed, model):
        self.path, self.embed = Path(path), embed
        self.path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        try:
            self.open(model)
        except (sqlite3.DatabaseError, ValueError) as exc:  # damaged: it is only a copy of the notes, so start again
            log.warning("Notes index unreadable (%s); starting it again", type(exc).__name__)
            self.db.close()
            self.path.unlink()
            self.open(model)
        self.lock, self.folders, self.skipped = asyncio.Lock(), [], 0
        self.state = "ready" if self.passages else "indexing"

    def open(self, model):
        self.db = sqlite3.connect(self.path, check_same_thread=False)
        os.chmod(self.path, 0o600)  # the folder may be open to other users; the passages are the user's notes
        self.db.executescript("""
            CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT);
            CREATE TABLE IF NOT EXISTS files(path TEXT PRIMARY KEY, mtime_ns INTEGER, size INTEGER);
            CREATE TABLE IF NOT EXISTS passages(id INTEGER PRIMARY KEY, path TEXT, heading TEXT, text TEXT,
                                                terms TEXT, vector BLOB);
            CREATE INDEX IF NOT EXISTS passages_path ON passages(path);
            CREATE TABLE IF NOT EXISTS noted(key TEXT PRIMARY KEY, at REAL);""")
        row = self.db.execute("SELECT value FROM meta WHERE key = 'model'").fetchone()
        if row is None or row[0] != model:
            with self.db:
                self.db.execute("DELETE FROM passages")
                self.db.execute("DELETE FROM files")
                self.db.execute("INSERT OR REPLACE INTO meta VALUES ('model', ?)", (model,))
        self.load()

    def load(self):
        """The in-memory copy: passage rows and one normalised float32 matrix."""
        rows = self.db.execute("SELECT path, heading, text, terms, vector FROM passages ORDER BY id").fetchall()
        self.rows = [(p, h, t, json.loads(terms)) for p, h, t, terms, _ in rows]
        self.matrix = np.vstack([np.frombuffer(v, dtype=np.float32) for *_, v in rows]) if rows else None
        self.files = self.db.execute("SELECT COUNT(*) FROM files").fetchone()[0]
        self.passages = len(rows)

    def remember(self, answer):
        """Note that `answer` was written with the user's notes in the prompt (see carries)."""
        with self.db:
            self.db.execute("INSERT OR REPLACE INTO noted VALUES (?, ?)", (noted_key(answer), time.time()))
            self.db.execute("DELETE FROM noted WHERE key NOT IN (SELECT key FROM noted ORDER BY at DESC LIMIT ?)",
                            (NOTED,))

    def carries(self, answers):
        """Whether any of these earlier answers (a conversation's history) was written from the user's notes."""
        keys = [noted_key(a) for a in answers]
        return bool(keys) and self.db.execute(
            f"SELECT 1 FROM noted WHERE key IN ({','.join('?' * len(keys))}) LIMIT 1", keys).fetchone() is not None

    async def scan(self, settings):
        """One pass: index new and changed notes, drop vanished ones. Stops (state "failed") when the embedding
        server fails; the next pass retries what is left."""
        async with self.lock:
            self.state, started, changed = "indexing", time.monotonic(), False
            self.folders = [Path(f).expanduser().resolve() for f in settings.folders]
            try:
                found, self.skipped = await asyncio.to_thread(note_files, settings)
                current = {}
                for p in found:
                    try:
                        st = p.stat()
                    except OSError:
                        continue
                    current[str(p)] = (st.st_mtime_ns, st.st_size)
                known = {p: (m, s) for p, m, s in self.db.execute("SELECT path, mtime_ns, size FROM files")}
                gone, new = known.keys() - current.keys(), sorted(k for k in current if known.get(k) != current[k])
                changed = bool(gone or new)
                with self.db:
                    for p in gone:
                        self.db.execute("DELETE FROM passages WHERE path = ?", (p,))
                        self.db.execute("DELETE FROM files WHERE path = ?", (p,))
                for p in new:
                    await self.add(p, current[p])
                self.state = "ready"
            except Exception as exc:  # the embedding server or the disk: keep serving what is indexed
                log.warning("Notes scan stopped: %s", type(exc).__name__)
                self.state = "failed"
            finally:
                if changed:  # rebuilding the matrix takes ~0.1 s per 4,000 notes on the event loop
                    self.load()
            log.info("Notes: %d files, %d passages, %d skipped, scan %.1f s",
                     self.files, self.passages, self.skipped, time.monotonic() - started)

    async def add(self, path, stamp):
        try:
            text = await asyncio.to_thread(read_note, Path(path))
        except OSError:
            return  # gone or unreadable since the walk; the next pass sees it again
        parts = passages(text)
        vectors = []
        for i in range(0, len(parts), BATCH):
            vectors += await self.embed([f"{h}\n{t}" if h else t for h, t in parts[i:i + BATCH]])
        if len(vectors) != len(parts):
            raise ValueError("embedding count")
        with self.db:
            self.db.execute("DELETE FROM passages WHERE path = ?", (path,))
            for (heading, body), vector in zip(parts, vectors):
                v = np.asarray(vector, dtype=np.float32)
                v /= np.linalg.norm(v) or 1
                self.db.execute("INSERT INTO passages(path, heading, text, terms, vector) VALUES (?, ?, ?, ?, ?)",
                                (path, heading, body, json.dumps(terms(f"{heading}. {body}")), v.tobytes()))
            self.db.execute("INSERT OR REPLACE INTO files VALUES (?, ?, ?)", (path, *stamp))

    def search(self, vector, k, min_score):
        if self.matrix is None:
            return []
        q = np.asarray(vector, dtype=np.float32)
        if q.shape != self.matrix.shape[1:]:
            return []
        scores = self.matrix @ (q / (np.linalg.norm(q) or 1))
        best = np.argsort(-scores)[:k]
        return [Hit(*self.rows[i], float(scores[i])) for i in best if scores[i] >= min_score]

    async def query(self, text, k, min_score):
        """The best passages for a request or utterance; [] when the embedding server fails."""
        if self.matrix is None:
            return []
        try:
            vector = (await asyncio.wait_for(self.embed([QUERY + text]), QUERY_SECONDS))[0]
        except Exception as exc:
            log.warning("Notes query failed: %s", type(exc).__name__)
            return []
        return self.search(vector, k, min_score)

    def label(self, path):
        """What the model is shown for a note: its folder's name and the path inside it."""
        p = Path(path)
        for folder in self.folders:
            if p.is_relative_to(folder):
                return f"{folder.name}/{p.relative_to(folder).as_posix()}"
        return p.name

    def term_list(self, exclude=(), extra=()):
        """The terms found in the notes, by how many files use them, for the user to review."""
        skip, files = {e.casefold() for e in exclude}, defaultdict(set)
        for path, _, _, found in self.rows:
            for t in found:
                if t.casefold() not in skip:
                    files[t].add(path)
        ranked = sorted(files, key=lambda t: (-len(files[t]), t.casefold()))[:2000]
        return dict(terms=[dict(term=t, alias=spoken(t), files=len(files[t])) for t in ranked],
                    excluded=list(exclude), extra=list(extra))


DICTATION_TERMS = 20


def dictation_terms(hits, settings, known):
    """Spelling hints for a dictation from its best 3 matching passages: their terms, plus extra_terms a passage
    mentions, without exclude_terms or terms already in `known` (case-folded), at most 20."""
    skip = {e.casefold() for e in settings.exclude_terms} | {k.casefold() for k in known}
    best = hits[:3]
    mentioned = " ".join(h.text for h in best).casefold()
    found = [t for h in best for t in h.terms] + [t for t in settings.extra_terms if t.casefold() in mentioned]
    out = []
    for t in found:
        if t.casefold() not in skip:
            skip.add(t.casefold())
            out.append(t)
    return out[:DICTATION_TERMS]


def worth_looking_up(text):
    """A dictation long enough to say what it is about: 3 words, or 6 Han characters."""
    return len(re.findall(r"[^\W\d_]+|\d+", re.sub(r"[\u4e00-\u9fff]", " ", text))) >= 3 or \
        len(re.findall(r"[\u4e00-\u9fff]", text)) >= 6
