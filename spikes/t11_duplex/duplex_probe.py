"""Probe a vLLM-Omni full-duplex server (MiniCPM-o 4.5): stream a spoken question, time the spoken answer.

Measures, per clip: response delay (end of the user's audio -> first answer audio), total time, answer length, transcript.
Usage (in an env with vllm_omni): python duplex_probe.py --url ws://127.0.0.1:8097/v1/realtime?duplex=1 --manifest eval/manifest.jsonl --ids a,b --out out.jsonl
"""
import argparse, asyncio, json, statistics, time, wave
from pathlib import Path

from vllm_omni.clients.duplex import DuplexClient, read_pcm16_wav
from vllm_omni.clients.minicpmo_4_5 import create_duplex_session_config


async def ask(url, model, wav_path, out_wav, realtime):
    async with asyncio.timeout(90), DuplexClient(url, model=model, config=create_duplex_session_config()) as client:
        pcm = read_pcm16_wav(Path(wav_path))
        marks = {}

        async def listen():  # consume concurrently, so an answer that starts during the trailing silence is timed right
            async for response in client.responses():
                if response.decision == "listen":
                    continue
                frames = 0
                with wave.open(str(out_wav), "wb") as w:
                    w.setnchannels(1); w.setsampwidth(2); w.setframerate(24000)
                    async for chunk in response.audio():
                        marks.setdefault("first", time.perf_counter())
                        w.writeframes(chunk); frames += len(chunk) // 2
                await response.wait()
                marks["done"] = time.perf_counter()
                return frames, response.transcript

        listener = asyncio.create_task(listen())
        t0 = time.perf_counter()
        await client.stream_pcm(pcm, chunk_ms=200, realtime=realtime)  # the client paces at real time itself
        t_end = time.perf_counter()
        # A live microphone keeps sending after the user stops; the model decides when to answer.
        await client.stream_pcm(bytes(16000 * 2 * 3), chunk_ms=200, realtime=realtime)
        await client.commit(create_response=False)
        frames, transcript = await listener
        first = marks.get("first")
        return {"send_s": round(t_end - t0, 2), "first_audio_ms": round((first - t_end) * 1000) if first else None,
                "total_s": round(marks["done"] - t_end, 2), "answer_audio_s": round(frames / 24000, 2), "transcript": transcript}


async def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", required=True)
    ap.add_argument("--model", default="openbmb/MiniCPM-o-4_5")
    ap.add_argument("--manifest", type=Path, required=True)
    ap.add_argument("--ids", required=True)
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--realtime", action="store_true")
    ap.add_argument("--haru-reference", type=Path, help="Select Haru's frame protocol and supply an authorized voice WAV.")
    a = ap.parse_args()
    rows = {r["id"]: r for r in map(json.loads, a.manifest.open())}
    root, results = a.manifest.parent.parent, []
    for cid in a.ids.split(","):
        r = rows[cid]
        try:
            clip = root / r["path"]
            reply = a.out.with_name(f"{cid}.reply.wav")
            if a.haru_reference:
                from haru_probe import ask_haru
                res = await ask_haru(a.url, clip, reply, a.realtime, a.haru_reference)
            else:
                res = await ask(a.url, a.model, clip, reply, a.realtime)
        except Exception as e:  # keep going; report the failure per clip
            res = {"error": repr(e)[:300]}
        results.append({"id": cid, "question": r["ref"], **res})
        print(json.dumps(results[-1], ensure_ascii=False), flush=True)
    a.out.write_text("".join(json.dumps(x, ensure_ascii=False) + "\n" for x in results))
    firsts = [x["first_audio_ms"] for x in results if x.get("first_audio_ms") is not None]
    if firsts:
        print(json.dumps({"answered": len(firsts), "of": len(results), "median_first_audio_ms": round(statistics.median(firsts))}))


if __name__ == "__main__":
    asyncio.run(main())
