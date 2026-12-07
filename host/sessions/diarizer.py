"""Optional live speaker labels (a Labs feature until Meetings) from Nemotron-3-Diarization, streamed through the
NeMo-Speech.cpp C library.

The diarizer hears the whole session: every 32 ms of audio is pushed into one stream, and a sentence's label is read
from the speakers it found over that sentence's time. It keeps people apart for a whole meeting and also reports a
second person talking over the first. Labels are advisory and never authorise anything.
Labels trail the audio by 0.1-1.1 s (steps of ~1 s of audio, ~0.15 s CPU each), so a label is ready about when
the end-of-sentence pause is over. No enrolment: speakers are S1..S8 in order of appearance.

Needs OPENVOICE_DIAR_LIB (libnemo_speech_asr_c dylib from the NeMo-Speech.cpp release) and OPENVOICE_DIAR_MODEL
(Nemotron-3-Diarization.q8_0.gguf, SHA-256 checked).
"""
import ctypes as C
import hashlib
import os
import queue
import threading
import time
from functools import lru_cache
from pathlib import Path

import numpy as np

MODEL_ID = "nemotron-3-diarization-q8_0"
MODEL_SHA256 = "08456d9e22cd9a323c0364d98375f3746d6e68507ebb705cd46438c534c7a3a1"
WAIT_S = 1.5  # longest a sentence waits for its label: measured lag max 1.12 s + one 0.16 s model step
ALSO_S = 0.3  # someone else counts as "also speaking" after this much talk inside the sentence...
ALSO_SHARE = 0.15  # ...and this share of it


def available():
    lib, model = os.getenv("OPENVOICE_DIAR_LIB"), os.getenv("OPENVOICE_DIAR_MODEL")
    return bool(lib and model and Path(lib).is_file() and Path(model).is_file())


def pick(segments, start, end):
    """The label for [start, end) from (begin, end, speaker) segments: who spoke most, and who else spoke enough."""
    talk = {}
    for a, b, s in segments:
        overlap = min(b, end) - max(a, start)
        if overlap > 0:
            talk[s] = talk.get(s, 0.0) + overlap
    if not talk:
        return None
    main = max(talk, key=talk.get)
    total = sum(talk.values())
    label = {"id": f"S{main}", "score": round(talk[main] / total, 3)}
    also = [f"S{s}" for s in sorted(talk) if s != main and talk[s] >= max(ALSO_S, ALSO_SHARE * (end - start))]
    if also:
        label["also"] = also
    return label


class _Cfg(C.Structure):
    _fields_ = [("size", C.c_size_t), ("model_path", C.c_char_p), ("gpu", C.c_int32), ("preset", C.c_char_p),
                ("chunk_frames", C.c_int32), ("right_context_frames", C.c_int32), ("left_context_frames", C.c_int32),
                ("fifo_frames", C.c_int32), ("spkcache_frames", C.c_int32), ("update_period_frames", C.c_int32)]


class _Seg(C.Structure):
    _fields_ = [("start_time", C.c_double), ("end_time", C.c_double), ("speaker", C.c_int32)]


class _Model:
    """One loaded diarizer, shared by sessions (the library serialises compute internally)."""

    def __init__(self, lib_path, model_path):
        lib = C.CDLL(lib_path)
        lib.nemo_speech_diar_frame_count.restype = C.c_int64
        lib.nemo_speech_diar_seconds_per_frame.restype = C.c_double
        lib.nemo_speech_asr_last_error.restype = C.c_char_p
        self.lib = lib
        cfg = _Cfg(size=C.sizeof(_Cfg), model_path=str(model_path).encode(), gpu=-1, preset=None, left_context_frames=-1)
        self.handle = C.c_void_p()
        self.check(lib.nemo_speech_diar_create(C.byref(cfg), C.byref(self.handle)))
        self.seconds_per_frame = lib.nemo_speech_diar_seconds_per_frame(self.handle)

    def check(self, status):
        if status:
            raise RuntimeError(f"diarizer: {self.lib.nemo_speech_asr_last_error()!r}")


@lru_cache(maxsize=1)
def _load(lib_path, model_path):
    digest = hashlib.sha256()
    with open(model_path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            digest.update(block)
    if digest.hexdigest() != MODEL_SHA256:
        raise ValueError("Diarization checkpoint does not match the measured model")
    return _Model(lib_path, model_path)


def load():
    return _load(os.environ["OPENVOICE_DIAR_LIB"], os.environ["OPENVOICE_DIAR_MODEL"])


class DiarSession:
    """One listen session's stream. feed() never blocks; label() waits until the sentence is labelled.
    The C stream is single-threaded by contract, so every call on it happens on this session's own thread."""

    wait_s = WAIT_S

    def __init__(self, model):
        self.model, self.jobs, self.dead = model, queue.Queue(), False
        self.stream = C.c_void_p()
        model.check(model.lib.nemo_speech_diar_stream_open(model.handle, C.byref(self.stream)))
        self.thread = threading.Thread(target=self._run, daemon=True, name="diarizer")
        self.thread.start()

    def feed(self, pcm):
        if not self.dead:  # nobody reads the queue once the thread has died
            self.jobs.put(pcm)

    def label(self, pcm, span=None):
        """span: (start, speech end) in session seconds. Returns {"id", "score", "also"?} or raises ValueError."""
        if span is None:
            raise ValueError("The diarizer needs the sentence's time span")
        if self.dead:
            raise ValueError("The diarizer stopped")
        done = threading.Event()
        box = {}
        self.jobs.put((span, done, box))
        if not done.wait(self.wait_s + 0.5):
            raise ValueError("Diarizer fell behind")
        if box.get("label") is None:
            raise ValueError("No speaker found in this sentence")
        return box["label"]

    def close(self):
        self.jobs.put(None)

    def _run(self):
        lib, pending = self.model.lib, []
        try:
            while True:
                try:
                    job = self.jobs.get(timeout=0.05)
                except queue.Empty:
                    job = ()
                if job is None:
                    break
                if isinstance(job, bytes):
                    x = np.frombuffer(job, "<i2").astype(np.float32) / 32768
                    self.model.check(lib.nemo_speech_diar_stream_push_f32(
                        self.stream, x.ctypes.data_as(C.POINTER(C.c_float)), len(x), 16000))
                elif job:
                    pending.append((time.monotonic(), *job))
                if pending:
                    labelled = lib.nemo_speech_diar_frame_count(self.stream) * self.model.seconds_per_frame
                    now, keep = time.monotonic(), []
                    for asked, span, done, box in pending:
                        if labelled >= span[1] or now - asked >= self.wait_s:
                            box["label"] = pick(self._segments(), *span)
                            done.set()
                        else:
                            keep.append((asked, span, done, box))
                    pending = keep
        finally:
            self.dead = True
            while not self.jobs.empty():  # free the memory and any label() that is still waiting
                job = self.jobs.get_nowait()
                if isinstance(job, tuple) and job:
                    pending.append((0, *job))
            for _, _, done, _ in pending:
                done.set()
            lib.nemo_speech_diar_stream_close(self.stream)

    def _segments(self):
        lib, n = self.model.lib, C.c_size_t()
        self.model.check(lib.nemo_speech_diar_segments(self.stream, None, None, 0, C.byref(n)))
        buf = (_Seg * max(n.value, 1))()
        self.model.check(lib.nemo_speech_diar_segments(self.stream, None, buf, n.value, C.byref(n)))
        return [(s.start_time, s.end_time, s.speaker) for s in buf[:n.value]]
