"""Run T9's unchanged evaluator and record its per-response HTTP time in order."""
import json
import sys
from pathlib import Path
from unittest.mock import patch

import httpx

from gateway.prompts import evaluate

latencies = []
original = httpx.Client.post


def timed(client, *args, **kwargs):
    response = original(client, *args, **kwargs)
    latencies.append(round(response.elapsed.total_seconds()*1000))
    return response


if __name__ == "__main__":
    with patch.object(httpx.Client, "post", timed):
        evaluate.main()
    output = Path(sys.argv[sys.argv.index("--out")+1])
    rows = [json.loads(line) for line in output.read_text().splitlines()]
    assert len(rows) == len(latencies) == 30
    output.with_name("latencies.json").write_text(json.dumps(dict(zip((r["id"] for r in rows), latencies)))+"\n")
