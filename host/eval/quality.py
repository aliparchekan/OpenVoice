"""Answer-quality check for clean-up (polish) and respond, on typed transcripts so speech recognition is held fixed.

python -m host.eval.quality --llm http://127.0.0.1:8101 --model <llm> --host http://127.0.0.1:8765 --out run.jsonl

Polish runs the host's own gate, prompt and guard against the LLM; respond goes through the host's /v1/respond.
Every check is automatic and listed per case; read the failures, the checks are heuristics.
"""
import argparse
import json
import re
from pathlib import Path

import httpx

from host.sessions import prompts
from host.sessions.options import Options

CASES = Path(__file__).with_name("cases.jsonl")
FILLER = re.compile(r"\b(?:um+|uh+|hmm+|erm+)\b|[呃嗯]", re.I)
MARKDOWN = re.compile(r"\*|^#+\s|^\s*[-•]\s", re.M)
PREAMBLE = re.compile(r"^(?:sure|certainly|of course|okay|ok|here(?:'s| is| are)|absolutely|great question|好的|当然|没问题|以下是)", re.I)
LIST = re.compile(r"^\s*(?:\d+[.)、]|[一二三四五]、)", re.M)


def han(s):
    return sum("一" <= c <= "鿿" for c in s) / max(1, len(re.sub(r"\s", "", s)))


def polish(client, args, case):
    opts = Options()
    raw = case["raw"]
    text, path = raw, "skipped"
    if prompts.needs_polish(raw, opts):
        r = client.post(args.llm + "/v1/chat/completions", json={
            "model": args.model, "messages": prompts.messages(raw, opts), "temperature": 0})
        r.raise_for_status()
        choice = r.json()["choices"][0]
        candidate = choice["message"]["content"]
        ok = choice.get("finish_reason", "stop") == "stop" and prompts.accepted(raw, candidate, opts.dictionary)
        text, path = (candidate.strip(), "model") if ok else (raw, "fallback")
    fails = [f"left: {g}" for g in case.get("gone", []) if g in text]
    fails += [f"lost: {k}" for k in case.get("keep", []) if k.casefold() not in text.casefold()]
    if path == "fallback":
        fails.append("guard rejected the edit")
    if (han(raw) > 0.3) != (han(text) > 0.3):
        fails.append("language changed")
    return dict(id=case["id"], kind="polish", input=raw, output=text, path=path, fails=fails)


def check_respond(case, text):
    fails = []
    if re.search(r"[ \t]\n", text):
        fails.append("trailing spaces")
    if not text:
        fails.append("empty")
    if MARKDOWN.search(text):
        fails.append("markdown")
    if PREAMBLE.search(text):
        fails.append("preamble")
    if text[:1] in "\"'“「" :
        fails.append("quoted")
    if case["lang"] == "zh" and han(text) < 0.3 or case["lang"] == "en" and han(text) > 0.05:
        fails.append(f"not in {case['lang']}")
    if case.get("expect") and not any(e.casefold() in text.casefold() for e in case["expect"]):
        fails.append(f"missing one of {case['expect']}")
    if case.get("list") and len(LIST.findall(text)) < 2:
        fails.append("no numbered list")
    if case.get("max_chars") and len(text) > case["max_chars"]:
        fails.append(f"over {case['max_chars']} chars")
    if case.get("no_echo") and case["no_echo"].casefold() in text.casefold():
        fails.append("echoed the selected text")
    return fails


def respond(client, args, case):
    body = dict(text=case["text"])
    if case.get("output_language"):
        body["output_language"] = case["output_language"]
    if case.get("selected"):
        body["context"] = dict(selected_text=case["selected"])
    if case.get("history"):
        body["history"] = case["history"]
    r = client.post(args.host + "/v1/respond", json=body)
    r.raise_for_status()
    out = r.json()
    text = out["text"]
    if "tool" in case:  # tool choice only: actions are declined here (no way to confirm), so the text is not checked
        used = {c["name"]: json.dumps(c["arguments"], ensure_ascii=False) for c in out.get("tool_calls", [])}
        fails = [] if (case["tool"] in used if case["tool"] else not used) else [f"called {sorted(used) or 'nothing'}"]
        fails += [f"arguments lack {a}" for a in case.get("args_has", []) if a not in used.get(case["tool"], "")]
        text = f"{text}  [tools: {used}]"
    else:
        fails = check_respond(case, text)
    return dict(id=case["id"], kind="tools" if "tool" in case else "respond", input=case["text"], output=text,
                ms=out.get("timings_ms", {}).get("respond"), fails=fails)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--llm", default="http://127.0.0.1:8101")
    parser.add_argument("--model", default="mlx-community/Qwen3-4B-Instruct-2507-4bit")  # what start_local.sh serves
    parser.add_argument("--host", default="http://127.0.0.1:8765")
    parser.add_argument("--out", type=Path)
    parser.add_argument("--rescore", type=Path, help="re-check the respond rows of an earlier run with the current checks")
    args = parser.parse_args()
    if args.rescore:
        cases = {c["id"]: c for c in map(json.loads, CASES.read_text(encoding="utf-8").splitlines())}
        rows = [json.loads(line) for line in args.rescore.read_text(encoding="utf-8").splitlines()]
        for r in rows:
            if r["kind"] == "respond":
                r["fails"] = check_respond(cases[r["id"]], r["output"])
        return report(rows, args.out)
    rows = []
    with httpx.Client(timeout=60, trust_env=False) as client:
        offered = client.get(args.host + "/v1/capabilities").json()["tools"].get("mcp", [])
        for case in map(json.loads, CASES.read_text(encoding="utf-8").splitlines()):
            if "tool" in case and (case["tool"] or case["needs"]) not in offered:
                continue  # tool-choice cases need the example MCP server (host/mcp.example.json)
            rows.append((polish if case["kind"] == "polish" else respond)(client, args, case))
            row = rows[-1]
            print(f"{row['id']} {'ok ' if not row['fails'] else 'FAIL'} {row['output'][:90]!r} {'; '.join(row['fails'])}")
    report(rows, args.out)


def report(rows, out):
    for kind in ("polish", "respond", "tools"):
        part = [r for r in rows if r["kind"] == kind]
        if not part:
            continue
        print(f"{kind}: {sum(not r['fails'] for r in part)}/{len(part)} pass")
    if out:
        out.write_text("".join(json.dumps(r, ensure_ascii=False) + "\n" for r in rows), encoding="utf-8")


if __name__ == "__main__":
    main()
