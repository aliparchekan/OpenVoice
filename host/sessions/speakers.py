"""Optional, on-device speaker attribution for one hands-free session."""

import hashlib
import json
import os
import tempfile
from functools import lru_cache
from importlib.util import find_spec
from pathlib import Path
from threading import Lock

import numpy as np

MODEL_ID = "3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced"
MODEL_SHA256 = "53cab20ba8f2eb2f6e2d89ecc18e88ef3222169b61b4419cbc13666744a4574b"
THRESHOLD = 0.35
_load_lock = Lock()


def available():
    path = os.getenv("OPENVOICE_SPEAKER_MODEL")
    return bool(path and Path(path).is_file() and find_spec("sherpa_onnx"))


def unit(vector):
    vector = np.asarray(vector, dtype=np.float32)
    norm = np.linalg.norm(vector)
    if vector.ndim != 1 or not np.isfinite(norm) or norm < 1e-8:
        raise ValueError("Invalid speaker embedding")
    return vector / norm


class Embedder:
    def __init__(self, path):
        import sherpa_onnx

        config = sherpa_onnx.SpeakerEmbeddingExtractorConfig(
            model=str(path), num_threads=4, provider="cpu"
        )
        self.extractor = sherpa_onnx.SpeakerEmbeddingExtractor(config)
        self.lock = Lock()

    def __call__(self, pcm):
        # Bound CPU cost on long turns. Session PCM is 16 kHz mono signed little-endian.
        audio = np.frombuffer(pcm, dtype="<i2")
        start = max(0, (len(audio) - 40000) // 2)
        audio = audio[start : start + 40000].astype(np.float32) / 32768
        if len(audio) < 3200 or not np.any(audio):
            raise ValueError("Insufficient voiced audio")
        with self.lock:
            stream = self.extractor.create_stream()
            stream.accept_waveform(16000, audio)
            stream.input_finished()
            if not self.extractor.is_ready(stream):
                raise ValueError("Insufficient audio for embedding")
            return unit(self.extractor.compute(stream))


ENROL_BYTES = 320000  # 10 s of 16 kHz PCM16 speech, as calibrated in T20


def enrol_vector(embed, pcm):
    """One reference voiceprint: the mean of four 2.5 s embeddings over the first 10 s of speech (T20 method)."""
    if len(pcm) < ENROL_BYTES:
        raise ValueError("Supply ten seconds of single-speaker speech")
    pcm = pcm[:ENROL_BYTES]
    return unit(np.mean([embed(pcm[i : i + 80000]) for i in range(0, ENROL_BYTES, 80000)], axis=0))


def store_path():
    return Path(os.getenv("OPENVOICE_SPEAKERS") or Path.home() / ".openvoice" / "speakers.json")


def read_store(path=None):
    """Enrolled voices {name: vector}; empty when there is no store. Refuses a store made with another model."""
    path = Path(path or store_path())
    if not path.is_file():
        return {}
    store = json.loads(path.read_text())
    if store.get("model") != MODEL_ID:
        raise ValueError("Enrolment belongs to another speaker model")
    return store["voices"]


def write_store(voices, path=None):
    """Replace the store atomically, readable only by this user (voiceprints are biometric data)."""
    path = Path(path or store_path())
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=path.parent, suffix=".tmp")  # created 0600
    try:
        with os.fdopen(fd, "w") as f:
            json.dump({"model": MODEL_ID, "voices": voices}, f)
        os.replace(tmp, path)
    except BaseException:
        os.unlink(tmp)
        raise


@lru_cache(maxsize=1)
def _load(path):
    digest = hashlib.sha256()
    with open(path, "rb") as model:
        for block in iter(lambda: model.read(1024 * 1024), b""):
            digest.update(block)
    if digest.hexdigest() != MODEL_SHA256:
        raise ValueError("Speaker checkpoint does not match the calibrated model")
    return Embedder(path)


def load_embedder():
    with _load_lock:
        return _load(os.environ["OPENVOICE_SPEAKER_MODEL"])


class SpeakerSession:
    def __init__(self, embedder, *, enrolled=None, threshold=THRESHOLD):
        self.embedder = embedder
        self.threshold = threshold
        if enrolled is None:
            enrolled = read_store()
        self.names = list(enrolled)
        self.sums = [unit(enrolled[name]) for name in self.names]

    def label(self, pcm):
        return self.assign(self.embedder(pcm))

    def assign(self, vector):
        vector = unit(vector)
        scores = [float(unit(total) @ vector) for total in self.sums]
        index = int(np.argmax(scores)) if scores else 0
        if not scores or scores[index] < self.threshold:
            index = len(self.sums)
            self.sums.append(vector.copy())
            score = 0.0  # First observation has no previous match.
        else:
            score = min(1.0, scores[index])
            if index >= len(self.names):  # Keep opt-in enrolment references fixed.
                self.sums[index] += vector
        result = {"id": f"S{index + 1}", "score": round(score, 3)}
        if index < len(self.names):
            result["name"] = self.names[index]
        return result
