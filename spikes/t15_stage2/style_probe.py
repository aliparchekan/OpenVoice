"""Render identical bilingual lines in three styles and time full WAV responses."""
import argparse
import hashlib
import io
import json
import time
import wave
from pathlib import Path
from urllib.request import Request, urlopen

LINES = {"English": "The train leaves at seven tonight.", "Chinese": "今天晚上的火车七点出发。"}
STYLES = {
    "calm": "Speak slowly, softly and calmly, as if reassuring a friend.",
    "excited": "Speak with joyful excitement, bright high pitch and energetic emphasis.",
    "stern": "Speak in a low, stern voice, with firm, clipped words.",
}

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("url")
    parser.add_argument("model")
    parser.add_argument("out", type=Path)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    task = args.model.rsplit("-", 1)[1]
    def render(lang, style):
        payload = dict(model=args.model, input=LINES[lang], language=lang,
                       task_type=task, instructions=STYLES[style], response_format="wav", seed=42)
        if task == "CustomVoice":
            payload["voice"] = "Vivian"
        req = Request(args.url.rstrip("/") + "/v1/audio/speech", data=json.dumps(payload).encode(),
                      headers={"Content-Type": "application/json"})
        start = time.perf_counter()
        with urlopen(req, timeout=300) as response:
            audio = response.read()
        elapsed = time.perf_counter() - start
        with wave.open(io.BytesIO(audio)) as wav:
            seconds = wav.getnframes() / wav.getframerate()
            assert seconds > 0
        return audio, {"language": lang, "style": style, "latency_s": round(elapsed, 3),
                       "audio_s": round(seconds, 3), "sha256": hashlib.sha256(audio).hexdigest()}
    render("English", "calm")  # Warm the model before timing.
    with (args.out / "timings.jsonl").open("w") as log:
        for lang in LINES:
            for style in STYLES:
                audio, row = render(lang, style)
                (args.out / f"{lang}-{style}.wav").write_bytes(audio)
                print(json.dumps(row), file=log, flush=True)
