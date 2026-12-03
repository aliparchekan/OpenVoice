"""Run from the repository root with python -m spikes.t20_speakers.benchmark."""

import argparse
import itertools
import json
import resource
import sys
import time
import wave
from collections import Counter, defaultdict
from pathlib import Path

import numpy as np
from scipy.optimize import linear_sum_assignment

from host.sessions import vad
from host.sessions.speakers import Embedder, SpeakerSession


def pcm(path):
    with wave.open(str(path), "rb") as w:
        assert (w.getnchannels(), w.getsampwidth(), w.getframerate()) == (1, 2, 16000)
        return w.readframes(w.getnframes())


def match(matrix):
    if not matrix.size:
        return 0
    a, b = linear_sum_assignment(matrix, maximize=True)
    return matrix[a, b].sum()


def classify(rows, threshold, enroll):
    refs = defaultdict(list)
    if enroll:
        for row in rows:
            if row["role"] == "enroll":
                refs[row["speaker"]].extend(row["vectors"])
    session = SpeakerSession(
        None,
        threshold=threshold,
        enrolled={s: np.mean(v, axis=0) for s, v in refs.items()},
    )
    pairs = []
    named = 0
    for r in rows:
        if r["role"] != "test":
            continue
        label = session.assign(r["vectors"][0])
        pairs.append((r["speaker"], label["id"]))
        named += label.get("name") == r["speaker"]
    truth = sorted({a for a, _ in pairs})
    found = sorted({b for _, b in pairs})
    counts = Counter(pairs)
    matrix = np.array([[counts[a, b] for b in found] for a in truth])
    return dict(
        n=len(pairs),
        correct=int(match(matrix)),
        named=named,
        split=sum((matrix > 0).sum(axis=1) > 1).item(),
        speakers=len(truth),
        merge=sum((matrix > 0).sum(axis=0) > 1).item(),
        clusters=len(found),
    )


def diarize(audio, embedder, threshold):
    detector, endpointer = vad.SileroVAD(), vad.Segmenter()
    session = SpeakerSession(embedder, enrolled={}, threshold=threshold)
    hyp = []
    voiced = []
    for start in range(0, len(audio), vad.CHUNK_BYTES):
        block = audio[start : start + vad.CHUNK_BYTES].ljust(vad.CHUNK_BYTES, b"\0")
        t = start / 32000
        probability = detector(block)
        if probability >= endpointer.end_prob:
            voiced.append(t)
        event = endpointer.feed(block, probability)
        if start + vad.CHUNK_BYTES >= len(audio) and event is None:
            event = endpointer.flush()
        if event and event[0] == "end":
            payload = event[1]
            end = t + 0.032
            begin = max(0, end - len(payload) / 32000)
            active = [v for v in voiced if v >= begin - 1e-6]
            if active:
                label = session.label(payload)["id"]
                hyp.append(
                    (active[0], min(end, active[-1] + 0.032, len(audio) / 32000), label)
                )
            voiced.clear()
    return hyp


def error_times(ref, hyp, duration, collar=0.25):
    # Exact piecewise-constant integration. Exclude +/- collar at reference boundaries.
    boundaries = {t for a, b, _ in ref for t in (a, b)}
    edges = {0.0, duration} | {t for a, b, _ in [*ref, *hyp] for t in (a, b)}
    for t in boundaries:
        edges.update((t - collar, t + collar))
    edges = sorted(x for x in edges if 0 <= x <= duration)
    speakers = sorted({s for _, _, s in ref})
    labels = sorted({s for _, _, s in hyp})
    co = np.zeros((len(speakers), len(labels)))
    miss = fa = common = total = 0.0
    for a, b in itertools.pairwise(edges):
        t = (a + b) / 2
        if any(abs(t - edge) < collar for edge in boundaries):
            continue
        r = {s for x, y, s in ref if x <= t < y}
        h = {s for x, y, s in hyp if x <= t < y}
        dt = b - a
        for s in r:
            for label in h:
                co[speakers.index(s), labels.index(label)] += dt
        miss += dt * max(0, len(r) - len(h))
        fa += dt * max(0, len(h) - len(r))
        common += dt * min(len(r), len(h))
        total += dt * len(r)
    confusion = max(0.0, common - match(co))
    return dict(ref_s=total, miss_s=miss, fa_s=fa, confusion_s=confusion)


def main():
    args = argparse.ArgumentParser()
    args.add_argument("data", type=Path)
    args.add_argument("model", type=Path)
    args.add_argument("output", type=Path)
    opts = args.parse_args()
    rows = [
        json.loads(s) for s in (opts.data / "manifest.jsonl").read_text().splitlines()
    ]
    start = time.perf_counter()
    embed = Embedder(opts.model)
    load_ms = (time.perf_counter() - start) * 1000
    groups = defaultdict(list)
    timings = []
    cold = None
    timer_cluster = SpeakerSession(None, enrolled={})
    for row in rows:
        audio = pcm(row["path"])
        chunks = [audio]
        if row["role"] == "enroll":
            assert len(audio) >= 320000
            chunks = [audio[i : i + 80000] for i in range(0, 320000, 80000)]
        vectors = []
        for chunk in chunks:
            t = time.perf_counter()
            vec = embed(chunk)
            if cold is None:
                cold = load_ms + (time.perf_counter() - t) * 1000
            if row["role"] == "test":
                timer_cluster.assign(vec)
                timings.append((time.perf_counter() - t) * 1000)
            vectors.append(vec)
        groups[row["split"], row["session"]].append(dict(row, vectors=vectors))

    def dev_score(t):
        result = [
            classify(g, t, enrolled)
            for (split, _), g in groups.items()
            if split == "dev"
            for enrolled in (False, True)
        ]
        assert result
        return sum(
            r["correct"] if i % 2 == 0 else r["named"] for i, r in enumerate(result)
        )

    grid = [round(i / 100, 2) for i in range(20, 81, 5)]
    threshold = max(grid, key=dev_score)
    live = {
        s: {
            k: classify(g, threshold, e)
            for k, e in [("anon", False), ("enrolled", True)]
        }
        for (split, s), g in groups.items()
        if split == "test"
    }
    result = dict(
        threshold=threshold,
        dev_scores={str(t): dev_score(t) for t in grid},
        load_ms=load_ms,
        cold_ms=cold,
        latency_n=len(timings),
        latency_ms=np.percentile(timings, [50, 90]).tolist(),
        live=live,
        recordings={},
    )
    for line in (opts.data / "recordings.jsonl").read_text().splitlines():
        rec = json.loads(line)
        if rec["session"] not in live:
            continue
        audio = pcm(rec["path"])
        hyp = diarize(audio, embed, threshold)
        result["recordings"][rec["session"]] = error_times(
            rec["segments"], hyp, len(audio) / 32000
        )
    result["peak_rss_mib"] = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / (
        1024**2 if sys.platform == "darwin" else 1024
    )
    opts.output.write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    assert error_times([(0, 3, "a"), (1, 2, "b")], [(0, 3, "x")], 3, 0)["miss_s"] == 1
    main()
