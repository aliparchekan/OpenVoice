"""Make a vllm-metal STT snapshot from the official Qwen3-ASR HF-layout weights."""
import argparse
import json
import shutil
from pathlib import Path

import mlx.core as mx

p = argparse.ArgumentParser(description=__doc__)
p.add_argument("source", type=Path)
p.add_argument("destination", type=Path)
p.add_argument("bits", type=int, choices=(4, 8))
a = p.parse_args()
a.destination.mkdir(exist_ok=False)
config = json.loads((a.source / "config.json").read_text())
config["quantization"] = {"group_size": 64, "bits": a.bits, "mode": "affine"}
(a.destination / "config.json").write_text(json.dumps(config))
for f in a.source.iterdir():
    if f.suffix in (".txt", ".json") and f.name != "config.json" and ".index." not in f.name:
        shutil.copyfile(f, a.destination / f.name)
# Keep the encoder in HF layout. The Metal loader itself transposes its convolutions.
weights = {}
count = 0
for f in sorted(a.source.glob("*.safetensors")):
    for name, value in mx.load(str(f)).items():
        if name.startswith("thinker.model.") and name.endswith(".weight") and value.ndim == 2:
            q, scales, biases = mx.quantize(value, group_size=64, bits=a.bits)
            prefix = name.removesuffix("weight")
            weights.update({name: q, prefix+"scales": scales, prefix+"biases": biases})
            count += 1
        else:
            weights[name] = value
assert count == 197, f"Unexpected decoder layout: {count} matrices"
mx.save_safetensors(str(a.destination / "model.safetensors"), weights)
