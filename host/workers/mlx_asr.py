"""Speech worker on mlx-audio (Apple silicon): Qwen3-ASR, Cohere Transcribe 2 and Transcribe 2 Nano.

Serves what the host's speech route calls: GET /v1/models and POST /v1/audio/transcriptions
(form fields `file`, `model`, optional `language`, `prompt` and `transcript_mode`), answering {"text", "language"}.
Needs mlx-audio 0.6.10 or later, fastapi, uvicorn and python-multipart. The macOS app's bundled runtime has them.
The app runs Qwen3-ASR here by default (Model tab → Run speech models with: MLX), on port 8100, and the fast model
on port 8103 from the same files with `--bits 4`; a Cohere model always runs here
(docs/subsystems/asr-pipeline.md, "Choosing a speech model"). By hand:

    python host/workers/mlx_asr.py <Qwen3-ASR-1.7B folder> --name Qwen/Qwen3-ASR-1.7B --port 8100
    python host/workers/mlx_asr.py <Qwen3-ASR-1.7B folder> --name Qwen3-ASR-1.7B-4bit --bits 4 --port 8103
    python host/workers/mlx_asr.py <model folder> --name cohere-transcribe-2.0-nano --port 8100

with the model from `hf download mlx-community/cohere-transcribe-2.0-nano-8bit` (565 MB) or
`hf download nativ-community/cohere-transcribe-2.0-8bit` (2.6 GB). Then start the host with
OPENVOICE_ASR_MODEL=cohere-transcribe-2.0-nano and OPENVOICE_ASR_FAST_URL=none.
`--mode clean` (Cohere) leaves out fillers ("uh", "um") and repeated words; the default, verbatim, keeps them.
Qwen3-ASR takes the host's `prompt` (dictionary terms) as its context, as it does on vLLM.
"""
import argparse
import inspect
import io
import threading
import wave

import mlx.core as mx
import mlx.nn as nn
import numpy as np
import uvicorn
from fastapi import FastAPI, File, Form, HTTPException, UploadFile
from mlx_audio.stt.utils import load_model

DETECTED = {"English": "en", "Chinese": "zh"}
LANGUAGES = {"ar", "de", "el", "en", "es", "fr", "it", "ja", "ko", "nl", "pl", "pt", "vi", "zh"}


def language_code(hint):
    """A BCP-47 hint ("en-US", "zh") as the model's code, or "auto" for none or one it does not know."""
    code = (hint or "").split("-")[0].lower()
    return code if code in LANGUAGES else "auto"


def detected(language):
    """Qwen3-ASR's detected language ("English", or a list of one per chunk) as a code, or "" for another."""
    if isinstance(language, list):
        language = language[0] if language else None
    return DETECTED.get(language, "") if isinstance(language, str) else ""


def create_app(model, name, mode):
    app, lock = FastAPI(), threading.Lock()  # one transcription at a time: MLX shares one GPU stream
    takes = inspect.signature(model.generate).parameters
    cohere = "transcript_mode" in takes  # Cohere: verbatim or clean; Qwen3-ASR: a context prompt

    @app.get("/v1/models")
    def models():
        return {"object": "list", "data": [{"id": name, "object": "model"}]}

    @app.post("/v1/audio/transcriptions")
    def transcribe(file: UploadFile = File(...), model_name: str = Form("", alias="model"),
                   language: str = Form(""), prompt: str = Form(""), transcript_mode: str = Form("")):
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
        audio = pcm.astype(np.float32) / 32768
        if cohere:
            code = language_code(language)
            with lock:
                out = model.generate(audio, language=code, transcript_mode=transcript_mode)
            # The model detects the language without naming it, so only a language the client chose is reported.
            return {"text": out.text.strip()} | ({"language": code} if code != "auto" else {})
        code = (language or "").split("-")[0].lower()
        with lock:
            out = model.generate(audio, language=language or None, system_prompt=prompt or None)
        # Detected, as the host reads it from vLLM's "language English<asr_text>" (only the two it maps).
        code = code or detected(getattr(out, "language", None))
        return {"text": out.text.strip()} | ({"language": code} if code else {})

    return app


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("model_dir")
    ap.add_argument("--name", required=True, help="model id the host asks for (OPENVOICE_ASR_MODEL)")
    ap.add_argument("--port", type=int, default=8104)
    ap.add_argument("--mode", choices=("verbatim", "clean"), default="verbatim")
    ap.add_argument("--bits", type=int, choices=(4, 8), help="quantize the text decoder on load (the fast model)")
    args = ap.parse_args()
    assert language_code("en-US") == "en" and language_code("zh") == "zh" and language_code("auto") == "auto"
    assert language_code("sv") == "auto" and language_code(None) == "auto"
    assert detected(["Chinese"]) == "zh" and detected("English") == "en" and detected(["French"]) == "" and detected(None) == ""
    model = load_model(args.model_dir)
    if args.bits:
        # Only the text decoder, as quantize_asr.py does for vLLM: the audio encoder stays in full precision.
        nn.quantize(model.model, group_size=64, bits=args.bits)
        mx.eval(model.parameters())
    uvicorn.run(create_app(model, args.name, args.mode), host="127.0.0.1", port=args.port, log_level="warning")


if __name__ == "__main__":
    main()
