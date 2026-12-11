"""Speech worker for Cohere Transcribe 2 and Transcribe 2 Nano (MLX weights, Apple silicon).

Serves what the host's speech route calls: GET /v1/models and POST /v1/audio/transcriptions
(form fields `file`, `model`, optional `language` and `transcript_mode`), answering {"text", "language"}.
Needs mlx-audio 0.6.10 or later, fastapi, uvicorn and python-multipart. The macOS app's bundled runtime has them,
and the app runs this on port 8100 when the user picks a Cohere speech model in the Model tab
(docs/subsystems/asr-pipeline.md, "Choosing a speech model"). By hand:

    python host/workers/cohere_asr.py <model folder> --name cohere-transcribe-2.0-nano --port 8100

with the model from `hf download mlx-community/cohere-transcribe-2.0-nano-8bit` (565 MB) or
`hf download nativ-community/cohere-transcribe-2.0-8bit` (2.6 GB). Then start the host with
OPENVOICE_ASR_MODEL=cohere-transcribe-2.0-nano and OPENVOICE_ASR_FAST_URL=none.
`--mode clean` leaves out fillers ("uh", "um") and repeated words; the default, verbatim, keeps them.
"""
import argparse
import io
import threading
import wave

import numpy as np
import uvicorn
from fastapi import FastAPI, File, Form, HTTPException, UploadFile
from mlx_audio.stt.utils import load_model

LANGUAGES = {"ar", "de", "el", "en", "es", "fr", "it", "ja", "ko", "nl", "pl", "pt", "vi", "zh"}


def language_code(hint):
    """A BCP-47 hint ("en-US", "zh") as the model's code, or "auto" for none or one it does not know."""
    code = (hint or "").split("-")[0].lower()
    return code if code in LANGUAGES else "auto"


def create_app(model, name, mode):
    app, lock = FastAPI(), threading.Lock()  # one transcription at a time: MLX shares one GPU stream

    @app.get("/v1/models")
    def models():
        return {"object": "list", "data": [{"id": name, "object": "model"}]}

    @app.post("/v1/audio/transcriptions")
    def transcribe(file: UploadFile = File(...), model_name: str = Form("", alias="model"),
                   language: str = Form(""), transcript_mode: str = Form("")):
        if model_name and model_name != name:
            raise HTTPException(404, f"This worker serves {name}.")
        transcript_mode = transcript_mode or mode
        if transcript_mode not in ("verbatim", "clean"):
            raise HTTPException(400, "transcript_mode must be verbatim or clean.")
        try:  # the host always sends 16 kHz mono 16-bit WAV
            with wave.open(io.BytesIO(file.file.read())) as w:
                if (w.getframerate(), w.getnchannels(), w.getsampwidth()) != (16000, 1, 2):
                    raise ValueError
                pcm = np.frombuffer(w.readframes(w.getnframes()), dtype=np.int16)
        except (wave.Error, EOFError, ValueError):
            raise HTTPException(400, "Send 16 kHz mono 16-bit WAV.") from None
        code = language_code(language)
        with lock:
            out = model.generate(pcm.astype(np.float32) / 32768, language=code, transcript_mode=transcript_mode)
        # The model detects the language without naming it, so only a language the client chose is reported.
        return {"text": out.text.strip()} | ({"language": code} if code != "auto" else {})

    return app


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("model_dir")
    ap.add_argument("--name", required=True, help="model id the host asks for (OPENVOICE_ASR_MODEL)")
    ap.add_argument("--port", type=int, default=8104)
    ap.add_argument("--mode", choices=("verbatim", "clean"), default="verbatim")
    args = ap.parse_args()
    assert language_code("en-US") == "en" and language_code("zh") == "zh" and language_code("auto") == "auto"
    assert language_code("sv") == "auto" and language_code(None) == "auto"
    uvicorn.run(create_app(load_model(args.model_dir), args.name, args.mode), host="127.0.0.1", port=args.port,
                log_level="warning")


if __name__ == "__main__":
    main()
