from datetime import datetime

import pytest

from ..options import Options, Term, Turn
from . import accepted, chinese, needs_polish, respond, text_call, tidy, unfill


@pytest.mark.parametrize("raw, clean", [
    ("Um, I uh think we should, uh, meet tomorrow at, ah, ten.", "I think we should meet tomorrow at ten."),
    ("So, um, the build is broken, uh.", "So the build is broken."),
    ("Hmm, errm, where is Ahmed?", "where is Ahmed?"),  # names and words that start like a filler stay
    ("呃，那个，我们明天，嗯，开会吧。", "那个，我们明天开会吧。"),
    ("嗯", "嗯"),  # nothing left: keep what was said
    ("So, um, the build is, ah, broken again. Hmm. Can you, ah, check it?", "So the build is broken again. Can you check it?"),
    ("Hmm. 我们走吧。", "我们走吧。"),
    ("好了。嗯。走吧。", "好了。走吧。"),
    ("Wait... um, okay.", "Wait... okay."),
    ("Uhm, the umbrella is in the hmmm hall.", "the umbrella is in the hall."),
])
def test_unfill_drops_only_clear_fillers(raw, clean):
    assert unfill(raw) == clean


@pytest.mark.parametrize("answer,clean", [
    ('当然可以，以下是一个简洁得体的回复，你可以直接发送：\n\n"好的，我们把会议改到周五。"', "好的，我们把会议改到周五。"),
    ("Sure, here's a reply:\n\nCount me in for Friday.", "Count me in for Friday."),
    ("可以，我来帮你写个回复：\n\n会议改到周五。", "会议改到周五。"),
    ("1. Boil water.  \n2. Add tea.", "1. Boil water.\n2. Add tea."),
    ("好的，会议改到周五。", "好的，会议改到周五。"),          # no colon line: an answer, kept
    ("Here is why: it rains.", "Here is why: it rains."),  # colon but no line break: kept
])
def test_tidy_removes_only_an_intro_line(answer, clean):
    assert tidy(answer) == clean


def test_language_hint():
    assert chinese("我们明天的 meeting 要 reschedule 吗？") and chinese("那我专业是那个ISM，Information Systems Management。")
    assert not chinese("Please email the 鼎泰丰 team about Friday.") and not chinese("Um, translate this into Chinese.")


def test_the_date_is_given_only_for_time_questions():
    today = f"Today is {datetime.now():%A %d %B %Y}."
    ask = lambda q, history=(): respond(q, Options(mode="respond", history=list(history)))[0]["content"]  # noqa: E731
    assert today in ask("what's the date today") and today in ask("今天星期几") and today in ask("how many days until Friday")
    assert today not in ask("What's 15% of 80?")  # a date in the prompt made the model answer 10.4
    assert today in ask("And after that?", [Turn(role="user", content="What day is it?"), Turn(role="assistant", content="Monday.")])


URL = {"open_url": {"type": "object", "properties": {"url": {"type": "string"}}}}


@pytest.mark.parametrize("text,call", [
    ('open_url("https://a.org")', ("open_url", {"url": "https://a.org"})),
    ('open_url{"url": "https://a.org"}', ("open_url", {"url": "https://a.org"})),
    ("open_url(url='https://a.org')", ("open_url", {"url": "https://a.org"})),
    ('Sure: open_url("https://a.org")', None),            # prose around it: an answer, not a call
    ('delete_all("x")', None),                              # not an offered tool
])
def test_text_call(text, call):
    assert text_call(text, URL) == call


def test_a_recorded_answer_is_rejected():
    # Recorded on an M1 Max: the clean-up model answered a dictated question instead of copying it.
    raw = "What's your major and your hobbies?"
    assert accepted(raw, raw)
    assert not accepted(raw, "My major is artificial intelligence. My hobbies include playing chess, reading, and coding.")


@pytest.mark.parametrize("raw,clean,answer", [
    ("um can you check the build", "Can you check the build?", "Yes, I can check the build."),
    ("你明天去吗", "你明天去吗？", "我明天去。"),
    ("你会去 gym 吗？", "你会去 gym 吗？", "你会去 gym 吗？我会。"),
    ("What's your major?", "What's your major?", "What's your major? I study math."),
])
def test_questions_remain_dictation(raw, clean, answer):
    assert accepted(raw, clean)
    assert not accepted(raw, answer)


def test_an_alias_replaced_by_its_term_is_not_a_change():
    from ..options import Term
    terms = [Term(term="OpenVoice", aliases=["open voice"])]
    assert accepted("what is open voice", "What is OpenVoice?", terms)
    assert not accepted("what is open voice", "What is OpenVoice?")


@pytest.mark.parametrize("raw", ["Um. Actually, I found a job.", "I I think so", "And I don't, I don't do it.", "呃，更具有一点。",
                                 "我们专业专业课", "我这个，我这个车", "那个你们那个专业的", "就是很多人",
                                 "Book it at 2 p.m. No, 3 p.m.", "两点的会，不对，三点"])
def test_the_gate_sends_what_needs_fixing(raw):
    assert needs_polish(raw, Options())


def test_the_gate_skips_clean_text_unless_asked_for_more():
    assert not needs_polish("What's your major and your hobbies?", Options())
    assert not needs_polish("我想做 robotics 相关的事情。", Options())
    assert needs_polish("clean text", Options(style="formal")) and needs_polish("clean text", Options(instructions="Bullets."))
    assert needs_polish("call open voice now", Options(dictionary=[Term(term="OpenVoice", aliases=["open voice"])]))
