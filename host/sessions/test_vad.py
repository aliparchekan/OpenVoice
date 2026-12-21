import hashlib

import numpy as np

from .vad import CHUNK_BYTES, MODEL, LevelVAD, Segmenter, SileroVAD, pieces


def test_bundled_model_is_the_pinned_one():
    assert hashlib.sha256(MODEL.read_bytes()).hexdigest() == "59892301a48e373121ff29ef512598b4e5ff7ebba1a461e05d490fb3c21b354b"


def test_segmenter_finds_an_utterance_with_pre_roll():
    seg, quiet, loud = Segmenter(end_chunks=4), b"\0" * CHUNK_BYTES, b"\1\0" * (CHUNK_BYTES // 2)
    events = [seg.feed(quiet, 0.0) for _ in range(10)]
    events += [seg.feed(loud, 0.9) for _ in range(8)]
    events += [seg.feed(quiet, 0.1) for _ in range(4)]
    kinds = [e[0] for e in events if e]
    assert kinds == ["start", "end"]
    audio = [e for e in events if e and e[0] == "end"][0][1]
    assert len(audio) == (8 + 5 + 4) * CHUNK_BYTES  # pre-roll (5 quiet + 3 loud) + 5 loud + 4 quiet


def test_segmenter_drops_blips_and_flushes_at_stop():
    seg = Segmenter(end_chunks=3)
    assert [seg.feed(b"x" * CHUNK_BYTES, p) for p in (0.9, 0.9, 0.9)][-1] == ("start", None)
    assert [seg.feed(b"x" * CHUNK_BYTES, 0.0) for _ in range(3)][-1] == ("drop", None)  # 3 chunks < 192 ms of speech
    for p in [0.9] * 10:
        seg.feed(b"y" * CHUNK_BYTES, p)
    assert seg.flush()[0] == "end" and not seg.active


def talk(*parts):
    """(seconds, loud) pairs as 16 kHz PCM; a 'quiet' sample of 1 that the level VAD below calls silence."""
    return b"".join((b"\1\2" if loud else b"\1\0") * int(16000 * s) for s, loud in parts)


def level(chunk):
    return 0.9 if b"\2" in chunk else 0.0


def test_pieces_keep_all_the_audio_and_cut_in_the_middle_of_pauses():
    pcm = talk((10, True), (1, False), (10, True), (1, False), (10, True))
    out = pieces(pcm, level)
    assert b"".join(out) == pcm  # the quiet, and anything said below the VAD's threshold, is kept
    assert len(out) == 3 and all(abs(len(p) / 32000 - 10.7) < 0.5 for p in out[:2])


def test_pieces_cut_a_recording_that_ends_mid_speech():
    """The last utterance is flushed at the end of the stream, not by a pause; it still gets its own piece."""
    for seconds in (10, 20):
        pcm = talk((seconds, True), (1, False), (seconds, True))
        out = pieces(pcm, level)
        assert b"".join(out) == pcm and len(out) == 2


def test_pieces_keep_a_long_pause_split_between_them():
    """The quiet is kept, so a long pause makes long pieces (the example on #284)."""
    pcm = talk((5, True), (120, False), (5, True))
    out = pieces(pcm, level)
    assert b"".join(out) == pcm and len(out) == 2
    assert all(abs(len(p) / 32000 - 65) < 1 for p in out)


def test_pieces_between_two_long_pauses_hold_half_of_each():
    pcm = talk((5, True), (120, False), (5, True), (120, False), (5, True))
    out = pieces(pcm, level)
    assert b"".join(out) == pcm
    assert [round(len(p) / 32000) for p in out] == [65, 125, 65]


def test_pieces_cut_the_pause_after_a_30_s_utterance():
    """An utterance cut short at 30 s isn't ended by a pause, but the quiet after it is still cut in the middle."""
    pcm = talk((30, True), (120, False), (5, True))
    out = pieces(pcm, level)
    assert b"".join(out) == pcm
    assert [round(len(p) / 32000) for p in out] == [30, 60, 65]


def test_pieces_without_a_pause_is_the_whole_recording():
    pcm = talk((12, True))
    assert pieces(pcm, level) == [pcm]


def test_silero_ignores_noise():
    vad, seg = SileroVAD(), Segmenter()
    noise = np.random.default_rng(0).normal(0, 3000, 16000 * 2).astype("<i2").tobytes()
    events = [seg.feed(noise[i:i + CHUNK_BYTES], vad(noise[i:i + CHUNK_BYTES])) for i in range(0, len(noise), CHUNK_BYTES)]
    assert not any(events)


def test_level_vad_learns_the_room_and_flags_loud_chunks():
    vad, rng = LevelVAD(), np.random.default_rng(0)
    quiet = lambda: rng.normal(0, 100, 512).astype("<i2").tobytes()  # noqa: E731
    assert [vad(quiet()) for _ in range(20)] == [0.0] * 20
    assert vad(rng.normal(0, 3000, 512).astype("<i2").tobytes()) == 1.0  # loud: speech or not, it counts
