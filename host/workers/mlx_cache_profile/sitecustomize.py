"""Opt-in for ASR server processes only: bound unused MLX buffers."""
import os

if os.environ.get("OPENVOICE_MLX_CACHE_MIB"):
    import mlx.core as mx

    mx.set_cache_limit(int(os.environ["OPENVOICE_MLX_CACHE_MIB"]) * 1024**2)
