import asyncio
import os
import re
import time
import zlib

import pytest

from .notes import QUERY, Hit, Index, Settings, dictation_terms, load_settings, note_files, passages, spoken, terms


def test_settings_need_folders_and_take_defaults(tmp_path):
    f = tmp_path / "notes.json"
    assert load_settings(f) is None
    f.write_text('{"folders": []}')
    assert load_settings(f) is None
    f.write_text("{oops")
    assert load_settings(f) is None
    f.write_text('{"folders": ["~/n"], "min_score": 2}')
    assert load_settings(f) is None
    f.write_text('{"folders": ["~/n"], "colour": "blue"}')
    assert load_settings(f) is None
    f.write_text('{"folders": ["~/n"]}')
    s = load_settings(f)
    assert s.extensions == [".md", ".markdown", ".txt"] and s.use_for.answers and s.use_for.dictation
    assert (s.min_score, s.rescan_minutes, s.max_files, s.max_file_kb) == (0.45, 5, 5000, 1024)


def test_note_files_stay_inside_the_folders(tmp_path):
    notes, outside = tmp_path / "notes", tmp_path / "outside"
    (notes / ".hidden").mkdir(parents=True)
    outside.mkdir()
    (notes / "a.md").write_text("alpha")
    (notes / "b.txt").write_text("beta")
    (notes / "c.pdf").write_text("x")
    (notes / ".d.md").write_text("hidden file")
    (notes / ".hidden" / "e.md").write_text("hidden folder")
    (outside / "f.md").write_text("outside")
    (notes / "link").symlink_to(outside)
    (notes / "g.md").symlink_to(outside / "f.md")
    (notes / "big.md").write_text("x" * 3000)
    found, skipped = note_files(Settings(folders=[str(notes)], max_file_kb=2))
    assert sorted(p.name for p in found) == ["a.md", "b.txt"] and skipped == 1
    assert all(p.is_absolute() for p in found)


def test_note_files_stop_at_the_file_limit(tmp_path):
    for i in range(5):
        (tmp_path / f"{i}.md").write_text("x")
    found, skipped = note_files(Settings(folders=[str(tmp_path)], max_files=3))
    assert (len(found), skipped) == (3, 2)


def test_passages_keep_headings_and_stay_short():
    text = "# Launch\n\nWe ship on Monday.\n\nSam owns the demo.\n\n## Budget\n\n" + "Costs rise. " * 120
    ps = passages(text)
    assert ps[0] == ("Launch", "We ship on Monday.\n\nSam owns the demo.")
    assert len(ps) > 2 and all(h == "Budget" for h, _ in ps[1:]) and all(len(t) <= 800 for _, t in ps)
    assert passages("") == [] and passages("no heading here") == [("", "no heading here")]
    assert all(len(t) <= 800 for _, t in passages("x" * 2000))  # no sentence end: cut hard


def test_terms_pick_names_and_jargon():
    t = terms("We moved openJiuwen to the GB10 box on Monday. Then Sam ran Qwen3 with MCP. The plan is fine.")
    assert t == ["openJiuwen", "GB10", "Sam", "Qwen3", "MCP"]
    assert terms("Sam met Sam.", exclude=["sam"]) == []
    assert len(terms(" ".join(f"Name{i}" for i in range(40)))) == 20


@pytest.mark.parametrize("term, alias", [("openJiuwen", "open jiuwen"), ("Qwen3", "qwen 3"), ("GB10", "gb 10"),
                                         ("WorkSwarm", "work swarm"), ("Sam", None), ("MCP", None)])
def test_spoken_alias(term, alias):
    assert spoken(term) == alias


def fake_embed(calls, down=None):
    """A hashed bag of words in 64 dimensions; `down[0] = True` makes it fail like an unreachable server."""
    async def embed(texts):
        calls.append(list(texts))
        if down and down[0]:
            raise ConnectionError("down")
        out = []
        for t in texts:
            v = [0.0] * 64
            for w in re.findall(r"\w+", t.lower()):
                v[zlib.crc32(w.encode()) % 64] += 1
            out.append(v)
        return out
    return embed


def notes_folder(tmp_path):
    d = tmp_path / "notes"
    d.mkdir()
    (d / "launch.md").write_text("# Launch\n\nWe ship the launch on Monday. Sam owns the demo of openJiuwen.")
    (d / "cat.txt").write_text("My cat likes fish and sleeps all day.")
    return d


def run(coro):
    return asyncio.run(coro)


def test_scan_indexes_and_search_finds_the_passage(tmp_path):
    d, calls = notes_folder(tmp_path), []
    index = Index(tmp_path / "data" / "notes.sqlite", fake_embed(calls), "m")
    run(index.scan(Settings(folders=[str(d)])))
    hits = run(index.query("when do we ship the launch", 4, 0.1))
    assert hits[0].path == str(d / "launch.md") and hits[0].heading == "Launch" and "Monday" in hits[0].text
    assert "openJiuwen" in hits[0].terms and hits[0].score > hits[-1].score or len(hits) == 1
    assert (index.state, index.files, index.passages, index.skipped) == ("ready", 2, 2, 0)
    assert oct((tmp_path / "data").stat().st_mode & 0o777) == "0o700"


def test_query_uses_the_instruction_and_passages_do_not(tmp_path):
    d, calls = notes_folder(tmp_path), []
    index = Index(tmp_path / "notes.sqlite", fake_embed(calls), "m")
    run(index.scan(Settings(folders=[str(d)])))
    assert not any(t.startswith(QUERY) for batch in calls for t in batch)
    run(index.query("ship date", 4, 0))
    assert calls[-1] == [QUERY + "ship date"]


def test_scan_reembeds_only_changed_files_and_drops_deleted(tmp_path):
    d, calls = notes_folder(tmp_path), []
    index = Index(tmp_path / "notes.sqlite", fake_embed(calls), "m")
    s = Settings(folders=[str(d)])
    run(index.scan(s))
    calls.clear()
    run(index.scan(s))
    assert calls == []
    (d / "cat.txt").write_text("My cat now likes chicken.")
    os.utime(d / "cat.txt", ns=(1, 1))
    run(index.scan(s))
    assert len(calls) == 1 and "chicken" in calls[0][0]
    (d / "launch.md").unlink()
    run(index.scan(s))
    assert index.files == 1 and all(h.path.endswith("cat.txt") for h in run(index.query("launch Monday", 4, 0)))


def test_two_readmes_stay_distinct(tmp_path):
    a, b = tmp_path / "folder-a", tmp_path / "folder-b"
    a.mkdir()
    b.mkdir()
    (a / "README.md").write_text("Alpha project notes.")
    (b / "README.md").write_text("Beta project notes.")
    index = Index(tmp_path / "notes.sqlite", fake_embed([]), "m")
    run(index.scan(Settings(folders=[str(a), str(b)])))
    paths = {h.path for h in run(index.query("project notes", 4, 0))}
    assert paths == {str(a / "README.md"), str(b / "README.md")}
    assert {index.label(p) for p in paths} == {"folder-a/README.md", "folder-b/README.md"}


def test_embedding_failure_keeps_serving(tmp_path):
    d, down = notes_folder(tmp_path), [True]
    index = Index(tmp_path / "notes.sqlite", fake_embed([], down), "m")
    run(index.scan(Settings(folders=[str(d)])))
    assert index.state == "failed" and run(index.query("launch", 4, 0)) == []
    down[0] = False
    run(index.scan(Settings(folders=[str(d)])))
    assert index.state == "ready" and run(index.query("launch", 4, 0))


def test_index_survives_a_restart_and_a_model_change_resets_it(tmp_path):
    d, calls = notes_folder(tmp_path), []
    run(Index(tmp_path / "notes.sqlite", fake_embed(calls), "m").scan(Settings(folders=[str(d)])))
    calls.clear()
    again = Index(tmp_path / "notes.sqlite", fake_embed(calls), "m")
    assert again.passages == 2 and run(again.query("launch", 4, 0)) and calls == [[QUERY + "launch"]]
    other = Index(tmp_path / "notes.sqlite", fake_embed([]), "another-model")
    assert other.passages == 0 and run(other.query("launch", 4, 0)) == []


def test_binary_and_undecodable_files_cost_no_crash(tmp_path):
    d = tmp_path / "n"
    d.mkdir()
    (d / "blob.md").write_bytes(b"\x00\x01\x02binary")
    (d / "latin.txt").write_bytes(b"caf\xe9 with Sam")
    index = Index(tmp_path / "notes.sqlite", fake_embed([]), "m")
    run(index.scan(Settings(folders=[str(d)])))
    assert index.state == "ready" and index.files == 2 and index.passages == 1


def test_term_list_counts_files_and_applies_edits(tmp_path):
    d = notes_folder(tmp_path)
    (d / "more.md").write_text("Then Sam met Priya about openJiuwen.")
    index = Index(tmp_path / "notes.sqlite", fake_embed([]), "m")
    run(index.scan(Settings(folders=[str(d)])))
    body = index.term_list(exclude=["priya"], extra=["WorkSwarm"])
    rows = {r["term"]: r for r in body["terms"]}
    assert rows["openJiuwen"] == {"term": "openJiuwen", "alias": "open jiuwen", "files": 2}
    assert rows["Sam"]["files"] == 1 and "Priya" not in rows  # in launch.md "Sam" starts a sentence
    assert body["excluded"] == ["priya"] and body["extra"] == ["WorkSwarm"]


def test_a_damaged_index_file_starts_again(tmp_path):
    db = tmp_path / "notes.sqlite"
    db.write_bytes(b"not a database at all" * 100)
    index = Index(db, fake_embed([]), "m")
    assert index.passages == 0
    run(index.scan(Settings(folders=[str(notes_folder(tmp_path))])))
    assert index.state == "ready" and index.passages == 2


def test_the_index_file_is_private_even_in_an_open_folder(tmp_path):
    data = tmp_path / "data"
    data.mkdir(mode=0o755)
    Index(data / "notes.sqlite", fake_embed([]), "m")
    assert oct((data / "notes.sqlite").stat().st_mode & 0o777) == "0o600"


def test_a_hung_embedding_server_does_not_hold_a_query(tmp_path, monkeypatch):
    from . import notes
    monkeypatch.setattr(notes, "QUERY_SECONDS", 0.05)
    slow, fast = [False], fake_embed([])
    async def embed(texts):
        if slow[0]:
            await asyncio.sleep(5)
        return await fast(texts)
    index = Index(tmp_path / "notes.sqlite", embed, "m")
    run(index.scan(Settings(folders=[str(notes_folder(tmp_path))])))
    slow[0] = True
    started = time.monotonic()
    assert run(index.query("launch", 4, 0)) == []
    assert time.monotonic() - started < 1


def test_answers_written_from_notes_are_recognised_later(tmp_path):
    index = Index(tmp_path / "notes.sqlite", fake_embed([]), "m")
    assert not index.carries(["Monday."])
    index.remember("Monday.")
    assert index.carries(["What?", "  Monday. "]) and index.carries(["[To S1] Monday."])  # a labelled session's reply
    assert not index.carries(["Tuesday."]) and not index.carries([])
    again = Index(tmp_path / "notes.sqlite", fake_embed([]), "another-model")  # kept across a restart, any model
    assert again.carries(["Monday."])


def test_an_unchanged_scan_does_not_rebuild_the_index(tmp_path, monkeypatch):
    d = notes_folder(tmp_path)
    index = Index(tmp_path / "notes.sqlite", fake_embed([]), "m")
    run(index.scan(Settings(folders=[str(d)])))
    loads = []
    monkeypatch.setattr(index, "load", lambda: loads.append(1))
    run(index.scan(Settings(folders=[str(d)])))
    assert loads == []
    (d / "cat.txt").unlink()
    run(index.scan(Settings(folders=[str(d)])))
    assert loads == [1]


def test_dictation_terms_rules():
    hits = [Hit("a", "", "Sam ran Qwen3 for WorkSwarm.", ["Sam", "Qwen3"], 0.9),
            Hit("b", "", "Priya met the MCP people.", ["Priya", "MCP", "qwen3"], 0.8),
            Hit("c", "", "x", ["GB10"], 0.7),
            Hit("d", "", "x", ["Late"], 0.6)]
    s = Settings(folders=["~/n"], exclude_terms=["priya"], extra_terms=["WorkSwarm", "Nowhere"])
    got = dictation_terms(hits, s, known={"sam"})
    assert got == ["Qwen3", "MCP", "GB10", "WorkSwarm"]
    many = [Hit("a", "", "", [f"Name{i}" for i in range(30)], 0.9)]
    assert len(dictation_terms(many, s, set())) == 20 and dictation_terms([], s, set()) == []
