"""The one-process worker's scheduling and API, without MLX."""
import json
import threading
import time
from types import SimpleNamespace

import httpx
import numpy as np
import pytest
import uvicorn
from fastapi.testclient import TestClient

from host.workers.mlx_agent import AHEAD, CUT, HEAR, JOBS, SPEAK, WRITE, Busy, Ears, Gpu, Kept, ToolCalls, create_app, readable, voice

NAMES = ["ears", "text", "voice"]


def words(text, finish="stop"):
    pieces = text.split(" ")
    for i, w in enumerate(pieces):
        yield w + (" " if i + 1 < len(pieces) else ""), finish if i + 1 == len(pieces) else None


def test_the_voice_goes_before_text_already_being_written_and_speech_before_both():
    gpu, order, go = Gpu(), [], threading.Event()

    def job(name, steps):
        def run():
            for _ in range(steps):
                order.append(name)
                if name == "text" and len(order) == 2:
                    go.wait(5)  # the others arrive now
                yield name
        return run
    text = gpu.submit(WRITE, job("text", 4))[0]
    next(text)
    voice, ears = gpu.submit(SPEAK, job("voice", 3))[0], gpu.submit(HEAR, job("ears", 1))[0]
    go.set()
    assert list(ears) == ["ears"] and len(list(voice)) == 3 and len(list(text)) == 3
    assert order == ["text", "text", "ears", "voice", "voice", "voice", "text", "text"]


def test_a_one_word_decision_does_not_wait_for_a_long_answer():
    """The voice waits for its style: queued behind the answer, it started up to 1.6 s late."""
    order, go = [], threading.Event()

    def write(req):
        for n in range(req.max_tokens):
            order.append(req.max_tokens)
            if len(order) == 2:
                go.wait(5)
            yield "x", None
    gpu = Gpu()
    with TestClient(create_app(gpu, NAMES, write, None)) as c:
        long = threading.Thread(target=lambda: ask(c, max_tokens=50))
        long.start()
        while len(order) < 2:
            time.sleep(0.001)
        short = threading.Thread(target=lambda: ask(c, max_tokens=1))
        short.start()
        while gpu.inbox.empty() and short.is_alive():  # a fixed 0.1 s was too short for a busy machine
            time.sleep(0.001)
        go.set()
        short.join()
        long.join()
    assert order.index(1) == 2 and len(order) == 51


def test_a_caller_that_leaves_stops_its_job_and_an_error_reaches_only_its_caller():
    gpu, made, closed = Gpu(), [], threading.Event()

    def endless():
        try:
            while True:
                made.append(1)
                time.sleep(0.001)
                yield 1
        finally:
            closed.set()

    def broken():
        raise RuntimeError("no")
        yield
    values, stop = gpu.submit(WRITE, endless)
    next(values)
    stop()
    assert closed.wait(5)
    with pytest.raises(RuntimeError):
        next(gpu.submit(WRITE, broken)[0])
    assert gpu.call(HEAR, lambda: 7) == 7


def test_a_job_that_fails_as_it_is_ended_does_not_stop_the_worker(capsys):
    """The text model's cleanup puts its cache back: work that can fail, on the only model thread."""
    gpu = Gpu()

    def answer():
        try:
            while True:
                yield 1
        finally:
            raise RuntimeError("private words")
    values, stop = gpu.submit(WRITE, answer)
    next(values)
    stop()
    heard = []
    after = threading.Thread(target=lambda: heard.append(gpu.call(HEAR, lambda: "heard")), daemon=True)
    after.start()
    after.join(5)
    said = capsys.readouterr().err
    assert heard == ["heard"] and "RuntimeError" in said and "private" not in said


def test_the_words_so_far_are_the_draft_for_the_same_recording_when_it_is_longer():
    drafts = []

    def write(model, audio, draft, language, prompt):
        drafts.append(list(draft))
        return f"{len(audio)} samples", [len(audio)]
    ears, sound = Ears(Gpu(), None, write), np.arange(9, dtype=np.float32)
    assert ears.generate(sound[:3], "en").text == "3 samples"
    ears.generate(sound[:6], "en")
    ears.generate(sound, "en")
    ears.generate(sound, "zh")  # asked otherwise
    ears.generate(sound + 1, "zh")  # another recording
    ears.generate(sound[:4] + 1, "zh")  # shorter
    assert drafts == [[], [3], [6], [], [], []]
    # Longer than a turn of a talk: as the recognizer does it by itself.
    ears.model = SimpleNamespace(generate=lambda audio, language, system_prompt: SimpleNamespace(text="long"))
    assert ears.generate(np.zeros(61 * 16000, np.float32), "en").text == "long" and len(drafts) == 6


@pytest.fixture
def client():
    def write(req):
        said = req.messages[-1]["content"]
        if said == "too long":
            raise ValueError("The conversation is longer than 4096 tokens.")
        if req.logprobs:
            req._top = [dict(token="Hi", logprob=-0.1), dict(token="Bye", logprob=-3.0)][:req.top_logprobs]
        yield from words('Let me look. <tool_call>\n{"name": "web", "arguments": {"q": "tea"}}\n</tool_call>' if req.tools else "Hi there.",
                         "length" if said == "cut" else "stop")

    def synthesize(req):
        if req.input == "broken":
            raise RuntimeError
        yield b"\1\0" * 10
        yield b"\2\0" * 10
        if req.input == "never ends":
            yield CUT
    with TestClient(create_app(Gpu(), NAMES, write, synthesize)) as c:
        yield c


def ask(client, content="hello", **more):
    return client.post("/v1/chat/completions", json=dict(model="text", messages=[dict(role="user", content=content)], **more))


def test_chat_answers_whole_and_streamed(client):
    assert ask(client).json()["choices"][0] == dict(index=0, message=dict(role="assistant", content="Hi there."), finish_reason="stop")
    assert ask(client, "cut").json()["choices"][0]["finish_reason"] == "length"
    lines = [x[6:] for x in ask(client, stream=True).text.split("\n\n") if x]
    chunks = [json.loads(x)["choices"][0] for x in lines[:-1]]
    assert lines[-1] == "[DONE]" and "".join(c["delta"].get("content", "") for c in chunks) == "Hi there."
    assert [c["finish_reason"] for c in chunks if c["finish_reason"]] == ["stop"]
    assert ask(client, "too long", stream=True).status_code == 400


def test_how_sure_the_first_word_is_comes_only_when_asked_for(client):
    choice = ask(client, logprobs=True, top_logprobs=2).json()["choices"][0]
    first = choice["logprobs"]["content"][0]
    assert first["token"] == "Hi" and [t["token"] for t in first["top_logprobs"]] == ["Hi", "Bye"]
    assert "logprobs" not in ask(client).json()["choices"][0]
    assert ask(client, logprobs=True, top_logprobs=21).status_code == 422


def test_a_tool_call_is_not_shown_as_text(client):
    tools = [dict(type="function", function=dict(name="web", parameters={}))]
    message = ask(client, tools=tools).json()["choices"][0]
    assert message["finish_reason"] == "tool_calls" and message["message"]["content"] == "Let me look. "
    assert message["message"]["tool_calls"][0]["function"] == dict(name="web", arguments='{"q": "tea"}')
    body = ask(client, tools=tools, stream=True).text
    assert "<tool_call>" not in body and '"index": 0' in body and "web" in body


def test_an_answer_that_was_cut_off_is_never_a_finished_tool_call(client):
    """The host runs no tool for an answer that ended with "length"; "tool_calls" would hide that it was cut."""
    tools = [dict(type="function", function=dict(name="web", parameters={}))]
    assert ask(client, "cut", tools=tools).json()["choices"][0]["finish_reason"] == "length"
    chunks = [json.loads(x[6:])["choices"][0] for x in ask(client, "cut", tools=tools, stream=True).text.split("\n\n") if x and "[DONE]" not in x]
    assert [c["finish_reason"] for c in chunks if c["finish_reason"]] == ["length"]
    calls = ToolCalls()  # never closed, though what is there reads as a whole call
    assert calls.feed('Wait. <tool_call>{"name": "web", "arguments": {"q": "tea"}}') + calls.feed("", end=True) == (
        'Wait. {"name": "web", "arguments": {"q": "tea"}}') and not calls.calls


def test_tool_calls_split_anywhere_and_a_broken_one_is_text():
    text = 'a <b> <tool_call>{"name": "x"}</tool_call><tool_call>oops</tool_call>'
    for size in (1, 3, 50):
        calls = ToolCalls()
        shown = "".join(calls.feed(text[i:i + size]) for i in range(0, len(text), size)) + calls.feed("", end=True)
        assert shown == "a <b> oops" and [c["function"]["arguments"] for c in calls.calls] == ["{}"]


def test_a_call_in_the_history_is_given_as_an_object():
    call = dict(id="1", type="function", function=dict(name="web", arguments='{"q": 1}'))
    assert readable([dict(role="assistant", content=None, tool_calls=[call])])[0] == dict(
        role="assistant", content="", tool_calls=[dict(call, function=dict(name="web", arguments=dict(q=1)))])


def test_speech_is_whole_wav_or_pcm_as_it_is_made(client):
    pcm = b"\1\0" * 10 + b"\2\0" * 10
    say = lambda **more: client.post("/v1/audio/speech", json=dict(input="hi", **more))  # noqa: E731
    assert say().content[:4] == b"RIFF" and say().content.endswith(pcm)
    assert say(response_format="pcm", stream=True).content == pcm
    assert say(stream=True).status_code == 400 and say(model="other").status_code == 404
    assert client.post("/v1/audio/speech", json=dict(input="broken")).status_code == 500
    assert [m["id"] for m in client.get("/v1/models").json()["data"]] == NAMES


def test_speech_the_model_did_not_finish_is_marked_and_never_passed_off_as_whole(client):
    pcm = b"\1\0" * 10 + b"\2\0" * 10
    say = lambda text, **more: client.post("/v1/audio/speech", json=dict(input=text, **more))  # noqa: E731
    assert "x-audio-truncated" not in say("hi").headers and "x-audio-truncated" not in say("hi", response_format="pcm").headers
    cut = say("never ends")
    assert cut.headers["x-audio-truncated"] == "true" and cut.content.endswith(pcm)
    assert say("never ends", response_format="pcm").headers["x-audio-truncated"] == "true"
    assert say("never ends", response_format="pcm", stream=True).content == pcm  # a stream just ends: no mark in its audio


def test_a_voice_library_without_what_the_worker_needs_stops_it_at_start_up():
    # Through the model thread, as main() loads it: an error lost there left start-up waiting for ever.
    failed = []

    def start():
        try:
            Gpu().call(HEAR, lambda: voice(object(), "aiden"))
        except Exception as exc:
            failed.append(str(exc))
    starting = threading.Thread(target=start, daemon=True)
    starting.start()
    starting.join(5)
    assert failed and "_generate_with_instruct" in failed[0]


def test_a_caller_that_stops_reading_holds_up_only_its_own_job():
    gpu, made = Gpu(), []

    def endless():
        for i in range(10_000):
            made.append(i)
            yield i
    values, stop = gpu.submit(WRITE, endless)
    assert next(values) == 0  # the caller takes one value, and then reads no more
    time.sleep(0.3)
    assert len(made) <= AHEAD + 2  # not ten thousand: the job waits for its caller
    assert gpu.call(SPEAK, lambda: "said") == "said" and gpu.call(WRITE, lambda: "written") == "written"  # others go on
    assert [next(values) for _ in range(50)] == list(range(1, 51))  # and it goes on when read, with nothing lost
    stop()


def test_requests_past_what_the_worker_can_hold_are_refused():
    gpu, stops = Gpu(), []

    def endless():
        while True:
            yield 0
    with pytest.raises(Busy):
        for _ in range(2 * JOBS + 8):  # JOBS running (each waiting for a caller that never reads) and JOBS waiting
            stops.append(gpu.submit(WRITE, endless)[1])
            time.sleep(0.002)
    assert JOBS <= len(stops) <= 2 * JOBS + 1
    for stop in stops:
        stop()
    time.sleep(0.3)
    assert gpu.call(HEAR, lambda: "heard") == "heard"  # once they are gone, there is room again


def test_a_listener_that_hangs_up_frees_the_worker():
    """Over a real connection: an interrupted answer's voice must not be made to its end first."""
    made = []

    def synthesize(req):
        for _ in range(100):
            made.append(1)
            time.sleep(0.02)
            yield b"\1\0" * 500
    server = uvicorn.Server(uvicorn.Config(create_app(Gpu(), NAMES, None, synthesize), port=0, log_level="error"))
    threading.Thread(target=server.run, daemon=True).start()
    while not server.started:
        time.sleep(0.01)
    url = f"http://127.0.0.1:{server.servers[0].sockets[0].getsockname()[1]}/v1/audio/speech"
    with httpx.stream("POST", url, json=dict(input="hi", response_format="pcm", stream=True)) as reply:
        next(reply.iter_bytes())
    time.sleep(0.2)
    count = len(made)
    time.sleep(0.2)
    server.should_exit = True
    assert len(made) == count < 20


@pytest.mark.parametrize("path, body", [
    ("chat/completions", dict(messages=[dict(role="user", content="hi")], stream=True)),
    ("chat/completions", dict(messages=[dict(role="user", content="hi")])),
    ("audio/speech", dict(input="hi", response_format="pcm", stream=True)),
])
def test_a_caller_that_hangs_up_before_the_first_word_frees_the_worker(path, body):
    """Over a real connection: an answer begun too early is thrown away before it has said anything. Its job is still
    queued then, behind another, and must not be done at all."""
    started, busy, go = [], threading.Event(), threading.Event()

    def make(req):
        started.append(1)
        yield b"" if path == "audio/speech" else ("x", "stop")

    def other():
        busy.set()
        go.wait(10)
        yield 1
    gpu = Gpu()
    server = uvicorn.Server(uvicorn.Config(create_app(gpu, NAMES, make, make), port=0, log_level="error"))
    threading.Thread(target=server.run, daemon=True).start()
    while not server.started:
        time.sleep(0.01)
    first = gpu.submit(HEAR, other)[0]
    assert busy.wait(5)
    with pytest.raises(httpx.ReadTimeout):
        httpx.post(f"http://127.0.0.1:{server.servers[0].sockets[0].getsockname()[1]}/v1/{path}", json=body, timeout=0.3)
    time.sleep(0.3)
    go.set()
    assert list(first) == [1] and gpu.call(WRITE, lambda: "next") == "next"
    server.should_exit = True
    assert not started


def test_an_abandoned_job_ends_before_the_next_one_starts():
    """Or the next answer finds the conversation's cache still taken, and reads it all again."""
    gpu, order, go = Gpu(), [], threading.Event()

    def answer(name, steps):
        def run():
            try:
                for _ in range(steps):
                    order.append(name)
                    if order == ["first"]:
                        go.wait(5)
                    yield name
            finally:
                order.append(name + " ended")
        return run
    first, stop = gpu.submit(WRITE, answer("first", 100))
    while not order:
        time.sleep(0.001)
    second = gpu.submit(HEAR, answer("second", 1))[0]
    stop()
    go.set()
    assert list(second) == ["second"] and order[:3] == ["first", "first ended", "second"]


def test_short_requests_do_not_cost_a_conversation_its_beginning():
    kept, made = Kept(lambda: made.append(1) or len(made), budget=3000), []
    agent, style, warm = list(range(1000)), list(range(5000, 5080)), [1, 2, 3]

    def ask(ids, answer=()):
        entry, same = kept.take(ids)
        entry[0] = [*ids, *answer]
        kept.put(entry)
        return same
    assert ask(agent + [7001]) == 0
    for n in range(20):
        ask(style + [6000 + n] * 5)
        ask(warm)
        assert ask(agent + [8000 + n] * 30) == 1000 and len(made) <= 3
    other = kept.take(agent + [1])[0]  # a second answer while the first is still being written: its own cache
    assert kept.take(agent + [2])[1] == 0
    kept.put(other)
    for n in range(5):
        ask([n * 10000 + i for i in range(1000)])
    assert sum(len(k[0]) for k in kept.all) <= 3000
