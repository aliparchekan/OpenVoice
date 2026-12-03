"""Haru's own web demo (mic, playback, barge-in in the browser) on the authors' MLX runtime, 8-bit.

shortcut: talks to the model in-process, not through the OpenVoice gateway; a realtime adapter is needed for /v1/converse.
Usage: python serve_haru_mlx_web.py --host 127.0.0.1 --port 8998   (all haru.server options apply)
"""
import haru.server as server
from haru_mlx.backends import LocalBackend

# haru.server builds a PyTorch LocalBackend; hand it the MLX one (same Backend protocol) instead.
server.LocalBackend = lambda model, *args, **kwargs: LocalBackend(model, quantize=8)
server.main()
