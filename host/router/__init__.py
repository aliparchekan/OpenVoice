"""Provider router: which local model serves each stage of a request.

Every route is a local OpenAI-compatible server (vllm-metal on a Mac, vLLM on a GPU). Configured by environment
variables, so a model can be swapped without code changes.
"""
import os
from dataclasses import dataclass


@dataclass(frozen=True)
class Route:
    url: str
    model: str


def load():
    """Stage -> Route from the environment. Optional stages appear only when configured."""
    env = os.environ.get
    return {
        "asr": Route(env("OPENVOICE_ASR_URL", "http://127.0.0.1:8100").rstrip("/"), env("OPENVOICE_ASR_MODEL", "Qwen/Qwen3-ASR-1.7B")),
    }
