"""Voice activity detection for listening sessions: Silero VAD (MIT, ONNX, 16 kHz) plus an endpointer.

The model scores each 32 ms chunk for speech; the Segmenter turns scores into utterances. A model, not loudness,
decides, so typing, music and room noise do not start an utterance, and a turn can end after a shorter pause.
"""
from dataclasses import dataclass, field
from pathlib import Path

import numpy as np

CHUNK = 512           # samples per model step: 32 ms at 16 kHz
CHUNK_BYTES = CHUNK * 2
MODEL = Path(__file__).with_name("models") / "silero_vad_16k_op15.onnx"


class SileroVAD:
    """Speech probability per 512-sample chunk of 16 kHz PCM16. One instance per stream (it keeps state)."""

    def __init__(self, path=MODEL):
        import onnxruntime as ort  # imported here so the host still starts without it when listening is unused
        options = ort.SessionOptions()
        options.intra_op_num_threads = options.inter_op_num_threads = 1
        self.session = ort.InferenceSession(str(path), options, providers=["CPUExecutionProvider"])
        self.reset()

    def reset(self):
        self.state = np.zeros((2, 1, 128), dtype=np.float32)
        self.context = np.zeros((1, 64), dtype=np.float32)  # Silero v5+: each chunk is scored with the last 64 samples

    def __call__(self, chunk: bytes) -> float:
        x = np.frombuffer(chunk, dtype="<i2").astype(np.float32)[None, :] / 32768.0
        x = np.concatenate([self.context, x], axis=1)
        out, self.state = self.session.run(None, {"input": x, "state": self.state, "sr": np.array(16000, dtype=np.int64)})
        self.context = x[:, -64:]
        return float(out[0, 0])


class LevelVAD:
    """The PR #2 demo page's loudness detector, for comparison: a chunk is speech when it is 3x louder than the
    room's learned background level (and above a floor). Noise, typing and music count as speech too."""

    def __init__(self, floor=0.015, ratio=3.0):
        self.floor, self.ratio, self.noise = floor, ratio, 0.005

    def __call__(self, chunk: bytes) -> float:
        x = np.frombuffer(chunk, dtype="<i2").astype(np.float32) / 32768.0
        rms = float(np.sqrt(np.mean(x * x)))
        if rms < max(self.floor, self.noise * self.ratio):
            self.noise = 0.95 * self.noise + 0.05 * rms  # learn the background from quiet chunks only
            return 0.0
        return 1.0


@dataclass
class Segmenter:
    """Speech probabilities in, utterances out. Times are in 32 ms chunks."""
    start_prob: float = 0.5
    end_prob: float = 0.35
    start_chunks: int = 3          # ~96 ms of speech starts an utterance
    end_chunks: int = 16           # ~512 ms of quiet ends it
    pre_roll: int = 8              # ~256 ms kept from before the start, so the first word is whole
    min_speech_chunks: int = 6     # ~192 ms: shorter blips (a click, a cough) are dropped
    max_chunks: int = 30 * 1000 // 32
    _ring: list = field(default_factory=list)
    _audio: list = field(default_factory=list)
    _loud: int = 0
    _quiet: int = 0
    _speech: int = 0
    active: bool = False

    def feed(self, chunk: bytes, prob: float):
        """Returns ("start", None), ("end", pcm), ("drop", None) or None."""
        if not self.active:
            self._ring = (self._ring + [chunk])[-self.pre_roll:]
            self._loud = self._loud + 1 if prob >= self.start_prob else 0
            if self._loud >= self.start_chunks:
                self.active, self._audio, self._quiet, self._speech = True, list(self._ring), 0, self._loud
                self._ring = []
                return ("start", None)
            return None
        self._audio.append(chunk)
        if prob >= self.end_prob:
            self._quiet, self._speech = 0, self._speech + 1
        else:
            self._quiet += 1
        if self._quiet >= self.end_chunks or len(self._audio) >= self.max_chunks:
            return self.flush()
        return None

    def flush(self):
        """Ends the current utterance now (end of stream)."""
        if not self.active:
            return None
        audio, speech = b"".join(self._audio), self._speech
        self.active, self._audio, self._loud, self._quiet, self._speech = False, [], 0, 0, 0
        return ("end", audio) if speech >= self.min_speech_chunks else ("drop", None)

    def audio(self) -> bytes:
        """Audio of the utterance so far (for live partial transcripts)."""
        return b"".join(self._audio)
