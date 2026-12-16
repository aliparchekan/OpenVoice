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
    ok = {"com.example.editor"}
    t = Target("com.example.editor", window_title="New Message")
    assert check("press_key", t, approval="task", approved=ok, text="cmd+return")[0] == "ask_action"
    assert check("press_key", Target("com.example.editor", window_title="Inbox"), approval="task", approved=ok,
                 text="return")[0] == "allow"


def test_sending_keys_ask_in_messaging_apps_and_compose_windows():
    def verdict(bundle, key, title=""):
        return check("press_key", Target(bundle, window_title=title), approval="task", approved={bundle}, text=key)[0]
    assert verdict("com.apple.MobileSMS", "return") == "ask_action"
    assert verdict("com.apple.mail", "⇧⌘D", "Re: lunch") == "ask_action"
    assert verdict("com.apple.mail", "⌘Return", "Re: lunch") == "ask_action"
    assert verdict("com.example.editor", "⇧⌘D", "Re: lunch") == "ask_action"  # the title alone
    assert verdict("com.example.editor", "ctrl+s", "FWD: notes") == "ask_action"
    assert verdict("com.example.editor", "enter", "回复 Dana") == "ask_action"
    assert verdict("com.example.editor", "return", "Score: 5") == "allow"  # "re:" inside a word is no reply
    assert verdict("com.example.editor", "cmd+a", "Notes") == "allow"
    assert verdict("com.apple.MobileSMS", "down") == "allow"
    t = Target("com.apple.MobileSMS")
    assert check("press_key", t, approval="auto", approved=set(), text="return")[0] == "allow"  # auto never asks


@pytest.mark.parametrize("approval", ["task", "auto"])
def test_a_single_character_key_is_refused(approval):
    ok, t = {"com.example.editor"}, Target("com.example.editor")
    assert check("press_key", t, approval=approval, approved=ok, text="a") == ("refuse", "type text with type_text")
    assert check("press_key", t, approval=approval, approved=ok, text="shift+A")[0] == "refuse"
    for key in ("cmd+a", "space", "down", "escape"):
        assert check("press_key", t, approval=approval, approved=ok, text=key)[0] == "allow"


@pytest.mark.parametrize("bundle", ["com.apple.Passwords", "com.1password.1password", "com.agilebits.onepassword7",
                                    "com.bitwarden.desktop", "com.apple.SecurityAgent", "com.apple.coreservices.uiagent",
                                    "com.apple.Terminal", "com.googlecode.iterm2", "com.apple.ScriptEditor2"])
def test_password_managers_terminals_and_system_prompts_refused_in_auto(bundle):
    assert check("click", Target(bundle), approval="auto", approved={bundle}) == (
        "refuse", "This app is off limits to the agent.")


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
