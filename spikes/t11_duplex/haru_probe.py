"""Haru frame transport for duplex_probe.py. Install haru-speech on the probe client."""
import asyncio
import time

import aiohttp
import numpy as np
import soundfile as sf
from haru.audio import decode_audio
from haru.prompt import card_templates, render_card
from haru.backends import FRAME_SAMPLES, SAMPLE_RATE, SessionSettings, VllmConversation


async def ask_haru(url, wav_path, out_wav, realtime, reference):
    pcm = decode_audio(wav_path.read_bytes(), SAMPLE_RATE)
    card = render_card({
        "name": "Vivian", "gender": "female", "other_name": "Sam",
        "persona": "Vivian is a bilingual university student. She speaks English and Mandarin.",
        "relationship": "Two students getting to know each other.",
        "situation": "A conversation about their studies and interests. Vivian responds in the speaker's language.",
    }, card_templates()["templates"]["en"])
    settings = SessionSettings(
        system_prompt=card,
        reference=decode_audio(reference.read_bytes(), SAMPLE_RATE), seed=42,
    )
    period = FRAME_SAMPLES / SAMPLE_RATE
    speech_frames = (len(pcm) + FRAME_SAMPLES - 1) // FRAME_SAMPLES
    # Haru emits silence as audio packets. Save the whole timeline and time voiced frames separately.
    pcm = np.pad(pcm, (0, speech_frames * FRAME_SAMPLES - len(pcm) + 75 * FRAME_SAMPLES))
    first = last = end = None
    transcript = []
    async with asyncio.timeout(120), aiohttp.ClientSession() as http:
        client = VllmConversation(http, url, settings)
        try:
            await client.start()
            start = time.perf_counter()
            with sf.SoundFile(out_wav, "w", SAMPLE_RATE, 1, subtype="PCM_16") as output:
                for i, samples in enumerate(pcm.reshape(-1, FRAME_SAMPLES)):
                    if realtime:
                        await asyncio.sleep(max(0, start + (i + 1) * period - time.perf_counter()))
                    if i + 1 == speech_frames:
                        end = time.perf_counter()
                    frame = await client.step(samples)
                    received = time.perf_counter()
                    output.write(frame.audio)
                    if frame.text:
                        transcript.append(frame.text)
                    if np.sqrt(np.mean(frame.audio**2)) >= 0.01:
                        first = first or received
                        last = received
        finally:
            await client.close()
    return {"send_s": round(end - start, 3), "first_audio_ms": round(1000 * (first - end)) if first else None,
            "last_voiced_ms": round(1000 * (last - end)) if last else None,
            "transcript": "".join(transcript), "capture_tail_s": 75 * period}
