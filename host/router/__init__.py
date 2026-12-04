"""Provider router: which local model serves each stage of a request.

Phase 1 routes by stage and requested speed; every route is a local OpenAI-compatible server (vllm-metal on a Mac,
vLLM on a GPU). Configured by environment variables, so a model can be swapped without code changes.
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
    routes = {
        "asr": Route(env("OPENVOICE_ASR_URL", "http://127.0.0.1:8100").rstrip("/"), env("OPENVOICE_ASR_MODEL", "Qwen/Qwen3-ASR-1.7B")),
        "llm": Route(env("OPENVOICE_LLM_URL", "http://127.0.0.1:8101").rstrip("/"), env("OPENVOICE_LLM_MODEL", "Qwen/Qwen3-4B-Instruct-2507")),
    }
    # Faster speech model, chosen per request with speed="fast" (Qwen3-ASR with a 4-bit decoder).
    if env("OPENVOICE_ASR_FAST_URL"):
        routes["asr_fast"] = Route(env("OPENVOICE_ASR_FAST_URL").rstrip("/"), env("OPENVOICE_ASR_FAST_MODEL", "Qwen3-ASR-1.7B-4bit"))
    # Translation model (e.g. a Hy-MT2 build); defaults to the clean-up LLM, so one LLM covers every stage.
    routes["mt"] = Route(env("OPENVOICE_MT_URL", routes["llm"].url).rstrip("/"), env("OPENVOICE_MT_MODEL", routes["llm"].model))
    return routes


def asr_for(routes, speed):
    """The speech route for a request; None when it asks for a speed this host does not serve."""
    return routes["asr_fast" if speed == "fast" else "asr"] if speed != "fast" or "asr_fast" in routes else None
