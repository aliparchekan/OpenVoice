"""Regression cases for the clean-up guard."""
import pytest

from . import accepted, chinese, text_call, tidy, unfill


def test_real_t1_answer_is_rejected():
    # Recorded on the M1 Max (T1): the clean-up model answered a dictated question instead of copying it.
    raw = "What's your major and your hobbies?"
    polished = "My major is artificial intelligence. My hobbies include playing chess, reading, and coding."
    assert accepted(raw, raw)
    assert not accepted(raw, polished)


@pytest.mark.parametrize("raw,clean,answer", [
    ("um can you check the build", "Can you check the build?", "Yes, I can check the build."),
    ("你明天去吗", "你明天去吗？", "我明天去。"),
    ("你会去 gym 吗？", "你会去 gym 吗？", "你会去 gym 吗？我会。"),
    ("What's your major?", "What's your major?", "What's your major? I study math."),
])
def test_questions_remain_dictation(raw, clean, answer):
    assert accepted(raw, clean)
    assert not accepted(raw, answer)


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


URL = {"open_url": {"type": "object", "properties": {"url": {"type": "string"}}}}


@pytest.mark.parametrize("text,call", [
    ('open_url("https://www.youtube.com")', ("open_url", {"url": "https://www.youtube.com"})),
    ('open_url{"url": "https://a.org"}', ("open_url", {"url": "https://a.org"})),
    ("open_url(url='https://a.org')", ("open_url", {"url": "https://a.org"})),
    ('Sure: open_url("https://a.org")', None),            # prose around it: an answer, not a call
    ('delete_all("x")', None),                              # not an offered tool
])
def test_text_call(text, call):
    assert text_call(text, URL) == call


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
