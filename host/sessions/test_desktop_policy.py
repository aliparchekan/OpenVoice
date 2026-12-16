import pytest

from .. import router
from .desktop_policy import RISKY_WORDS, Target, check
from .options import Options, RespondRequest


def test_password_field_refused_even_in_auto():
    t = Target("com.apple.Safari", role="AXSecureTextField")
    assert check("type_text", t, approval="auto", approved={"com.apple.Safari"})[0] == "refuse"
    assert check("type_text", Target("com.apple.Safari", role="axsecuretextfield"), approval="auto",
                 approved={"com.apple.Safari"})[0] == "refuse"
    t = Target("com.apple.Safari", name="Your Password")
    assert check("type_text", t, approval="auto", approved={"com.apple.Safari"})[0] == "refuse"


@pytest.mark.parametrize("bundle", ["com.apple.systempreferences", "com.apple.keychainaccess", "dev.openvoice.app",
                                     "com.openjiuwen.cua", "com.apple.UserNotificationCenter",
                                     "com.apple.universalAccessAuthWarn"])
@pytest.mark.parametrize("approval", ["task", "auto"])
def test_system_settings_refused(bundle, approval):
    assert check("click", Target(bundle), approval=approval, approved={bundle})[0] == "refuse"


def test_unapproved_app_asks_in_task_mode_and_runs_in_auto():
    t = Target("com.example.app")
    assert check("click", t, approval="task", approved=set())[0] == "ask_app"
    assert check("click", t, approval="auto", approved=set())[0] == "allow"


def test_approval_matches_bundle_id_not_name():
    approved = {"com.apple.mail"}
    assert check("click", Target("com.apple.mail", name="邮件"), approval="task", approved=approved)[0] == "allow"
    assert check("click", Target("com.example.mail", name="Mail"), approval="task", approved=approved)[0] == "ask_app"


def test_risky_click_asks_in_task_mode():
    ok = {"com.apple.mail"}
    def verdict(name):
        return check("click", Target("com.apple.mail", name=name), approval="task", approved=ok)[0]
    assert verdict("Send") == "ask_action"
    assert verdict("发送") == "ask_action"
    assert verdict("Empty Trash") == "ask_action"
    assert verdict("Sending options") == "allow"


def test_risky_words_are_found_inside_identifiers():
    ok = {"com.apple.mail"}
    def verdict(**kw):
        return check("click", Target("com.apple.mail", **kw), approval="task", approved=ok)[0]
    assert verdict(identifier="send_button") == "ask_action"
    assert verdict(identifier="sendButton") == "ask_action"
    assert verdict(identifier="signOutButton") == "ask_action"
    assert verdict(identifier="sendingOptions") == "allow"
    assert verdict(identifier="resendCount") == "allow"


def test_return_in_a_compose_window_asks():
    ok = {"com.apple.mail"}
    t = Target("com.apple.mail", window_title="New Message")
    assert check("press_key", t, approval="task", approved=ok, text="cmd+return")[0] == "ask_action"
    assert check("press_key", Target("com.apple.mail", window_title="Inbox"), approval="task", approved=ok,
                 text="return")[0] == "allow"


def test_risky_click_runs_in_auto():
    t = Target("com.apple.mail", name="Send")
    assert check("click", t, approval="auto", approved={"com.apple.mail"})[0] == "allow"
    assert "send" in RISKY_WORDS


def test_cua_route_only_with_labs(monkeypatch):
    for k in ("OPENVOICE_LABS", "OPENVOICE_CUA_URL", "OPENVOICE_CUA_KEY", "OPENVOICE_CUA_MODEL"):
        monkeypatch.delenv(k, raising=False)
    assert "cua" not in router.load()
    monkeypatch.setenv("OPENVOICE_LABS", "1")
    routes = router.load()
    assert routes["cua"].url == routes["llm"].url and routes["cua"].model == routes["llm"].model
    monkeypatch.setenv("OPENVOICE_CUA_URL", "http://x")
    monkeypatch.setenv("OPENVOICE_CUA_KEY", "sk-test")
    with pytest.raises(ValueError, match="https"):
        router.load()


def test_cua_images_flag(monkeypatch):
    monkeypatch.delenv("OPENVOICE_CUA_IMAGES", raising=False)
    assert router.cua_images() is False
    monkeypatch.setenv("OPENVOICE_CUA_IMAGES", "1")
    assert router.cua_images() is True


def test_options_reject_unknown_computer_fields():
    with pytest.raises(ValueError):
        Options(computer={"enabled": True, "extra": 1})
    assert Options().computer.input == "background" and RespondRequest(text="hi").computer.approval == "task"
