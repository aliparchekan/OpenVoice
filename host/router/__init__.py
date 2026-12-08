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
    routes = {
        "asr": Route(env("OPENVOICE_ASR_URL", "http://127.0.0.1:8100").rstrip("/"), env("OPENVOICE_ASR_MODEL", "Qwen/Qwen3-ASR-1.7B")),
        "llm": Route(env("OPENVOICE_LLM_URL", "http://127.0.0.1:8101").rstrip("/"), env("OPENVOICE_LLM_MODEL", "mlx-community/Qwen3-4B-Instruct-2507-4bit")),
    }
    # Translation model (e.g. a Hy-MT2 build); defaults to the text model, so one model covers every stage.
    routes["mt"] = Route(env("OPENVOICE_MT_URL", routes["llm"].url).rstrip("/"), env("OPENVOICE_MT_MODEL", routes["llm"].model))
    # Faster speech model, chosen per request with speed="fast" (Qwen3-ASR with a 4-bit decoder). The default is the
    # server host/workers/start_local.sh starts; "none" turns the fast route off.
    fast = env("OPENVOICE_ASR_FAST_URL", "http://127.0.0.1:8103")
    if fast != "none":
        routes["asr_fast"] = Route(fast.rstrip("/"), env("OPENVOICE_ASR_FAST_MODEL", "Qwen3-ASR-1.7B-4bit"))
    # Embedding model for the user's notes (host/sessions/notes.py); used only when OPENVOICE_NOTES is set.
    routes["embed"] = Route(env("OPENVOICE_EMBED_URL", "http://127.0.0.1:8106").rstrip("/"),
                            env("OPENVOICE_EMBED_MODEL", "Qwen/Qwen3-Embedding-0.6B"))
    return routes
