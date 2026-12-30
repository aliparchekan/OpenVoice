// What the agent may do on the Mac, decided before every action, as
// the prototype's `host/sessions/desktop_policy.py`. An action in an app the
// user has not approved asks for the app; one that looks like it sends, buys
// or deletes asks for the action; the never list is refused whatever was
// approved. Approval is keyed on the bundle id: an app's display name is
// localized and can be shared by two apps, so it never decides anything.
// The prototype also has an approval "auto" that asks nothing; this host has
// no such mode (D-009: a tool that changes anything asks first). Pure
// functions, no I/O.

use std::{collections::HashSet, sync::LazyLock};

use regex::Regex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    AskApp,
    AskAction,
    Refuse,
}

/// English entries match whole tokens (identifiers like send_button or
/// sendButton are split first); CJK entries match as substrings (no spaces
/// between words). shortcut: matches the control's name and identifier, not
/// what it does; a button labelled with an icon only passes, so extend the
/// words when one is found.
const RISKY_ENGLISH: &[&str] = &[
    " send ",
    " submit ",
    " post ",
    " publish ",
    " buy ",
    " pay ",
    " order ",
    " checkout ",
    " delete ",
    " remove ",
    " empty trash ",
    " sign out ",
    " log out ",
    " quit ",
    " to trash ",
    " to bin ",
];
const RISKY_CJK: &[&str] = &[
    "发送",
    "提交",
    "发布",
    "购买",
    "支付",
    "下单",
    "删除",
    "移除",
    "退出",
    "废纸篓",
];

const NEVER_PREFIXES: &[&str] = &["com.apple.systempreferences", "com.apple.keychainaccess"];
/// Password managers, system authentication prompts, and apps that run what
/// is typed into them (a model must never run code). shortcut: named list,
/// not a category check; extend when a new password manager/terminal shows up.
const NEVER_BUNDLES: &[&str] = &[
    "dev.openvoice.app",
    "com.openjiuwen.cua",
    "com.apple.passwords",
    "com.1password.1password",
    "com.agilebits.onepassword7",
    "com.agilebits.onepassword-osx",
    "com.bitwarden.desktop",
    "com.apple.securityagent",
    "com.apple.coreservices.uiagent",
    "com.apple.terminal",
    "com.googlecode.iterm2",
    "com.apple.scripteditor2",
];
/// macOS permission dialogs.
const NEVER_PROCESSES: &[&str] = &["usernotificationcenter", "universalaccessauthwarn"];
/// Where Return or a ⌘/⌃ shortcut can send a message. shortcut: named apps,
/// extend when another messaging app shows up.
const MESSAGING: &[&str] = &[
    "com.apple.mobilesms",
    "com.apple.mail",
    "com.microsoft.outlook",
    "com.tinyspeck.slackmacgap",
    "com.microsoft.teams2",
    "net.whatsapp.whatsapp",
    "ru.keepcoder.telegram",
    "com.tencent.xinwechat",
];
/// Browsers, their web apps too, by how the bundle id starts: a site gets what
/// is typed there. shortcut: a named list, extend when another browser shows
/// up.
const BROWSERS: &[&str] = &[
    "com.apple.safari",
    "com.google.chrome",
    "org.chromium.chromium",
    "com.microsoft.edgemac",
    "org.mozilla.firefox",
    "org.mozilla.nightly",
    "com.brave.browser",
    "company.thebrowser.",
    "com.operasoftware.",
    "com.vivaldi.vivaldi",
    "com.duckduckgo.macos.browser",
    "com.kagi.kagimacos",
    "ai.perplexity.comet",
    "com.openai.atlas",
];
/// The shortcuts that only look, move about or copy, modifiers sorted. Every
/// other ⌘ or ⌃ shortcut asks: what it does depends on the app, and it can be
/// what a dedicated action asks for (⌘Q quits, ⌘⌫ moves to the Trash).
/// shortcut: one list for all apps; an app that gives one of these another
/// meaning is not asked about, take it out when one is found.
const HARMLESS: &[&str] = &[
    "cmd+a",
    "cmd+c",
    "cmd+f",
    "cmd+g",
    "cmd+shift+g",
    "cmd+h",
    "cmd+l",
    "cmd+m",
    "cmd+t",
    "cmd+[",
    "cmd+]",
    "cmd+shift+[",
    "cmd+shift+]",
    "ctrl+tab",
    "ctrl+shift+tab",
    "cmd+-",
    "cmd+=",
    "cmd+0",
    "cmd+1",
    "cmd+2",
    "cmd+3",
    "cmd+4",
    "cmd+5",
    "cmd+6",
    "cmd+7",
    "cmd+8",
    "cmd+9",
];
const SENDS: &str = "This looks like it sends, buys or deletes something. Go ahead?";
const CHANGES: &str = "This key can change or delete something. Go ahead?";
const PASTES: &str = "This pastes what is on the clipboard. Go ahead?";
const MODIFIERS: &[(&str, &str)] = &[
    ("⌘", "cmd+"),
    ("⌃", "ctrl+"),
    ("⌥", "alt+"),
    ("⇧", "shift+"),
];

/// What an action acts on. `bundle_id` decides approval; the rest feeds the
/// never list and the risky check.
#[derive(Debug, Default, Clone, Copy)]
pub struct Target<'a> {
    pub bundle_id: &'a str,
    pub role: &'a str,
    pub name: &'a str,
    pub identifier: &'a str,
    pub window_title: &'a str,
}

/// Lowercase words of a label, space-padded so a phrase like " sign out "
/// matches consecutive tokens. camelCase and ACRONYMWord are split first.
fn tokens(label: &str) -> String {
    let chars: Vec<char> = label.chars().collect();
    let mut split = String::with_capacity(label.len() + 8);
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 && c.is_ascii_uppercase() {
            let before = chars[i - 1];
            let lower_next = chars.get(i + 1).is_some_and(char::is_ascii_lowercase);
            if before.is_ascii_lowercase()
                || before.is_ascii_digit()
                || (before.is_ascii_uppercase() && lower_next)
            {
                split.push(' ');
            }
        }
        split.push(c);
    }
    let lower = split.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()))
        .filter(|w| !w.is_empty())
        .collect();
    format!(" {} ", words.join(" "))
}

/// Whether a site gets what is typed in this app.
pub fn browses(bundle_id: &str) -> bool {
    let bundle = bundle_id.to_lowercase();
    BROWSERS.iter().any(|b| bundle.starts_with(b))
}

fn never(target: &Target) -> &'static str {
    let bundle = target.bundle_id.to_lowercase();
    if NEVER_PREFIXES.iter().any(|p| bundle.starts_with(p))
        || NEVER_BUNDLES.contains(&bundle.as_str())
        || NEVER_PROCESSES.iter().any(|p| bundle.ends_with(p))
    {
        return "This app is off limits to the agent.";
    }
    let labels = format!("{} {} {}", target.role, target.name, target.identifier).to_lowercase();
    if target.role.to_lowercase() == "axsecuretextfield" || labels.contains("password") {
        return "The agent never touches password fields.";
    }
    ""
}

/// The modifiers and the key of a press_key key, written "cmd+shift+d" or
/// "⇧⌘D".
fn key(text: &str) -> (HashSet<String>, String) {
    let mut s = text.to_lowercase();
    for (symbol, word) in MODIFIERS {
        s = s.replace(symbol, word);
    }
    // Python's str.strip() also strips the separators U+001C to U+001F.
    let strip = |p: &str| {
        p.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
            .to_owned()
    };
    let mut parts: Vec<String> = s.split('+').map(strip).collect();
    let key = parts.pop().unwrap_or_default();
    (parts.into_iter().collect(), key)
}

/// Why this action needs the user's yes, or None.
fn risky(action: &str, target: &Target, text: &str) -> Option<&'static str> {
    // shortcut: a compose window is recognised by its title only; misses one
    // titled after its subject alone.
    static COMPOSE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)compose|reply|new message|(?:^|[^a-z])(?:re|fwd?):|写邮件|回复|新邮件")
            .unwrap()
    });
    if action.contains("click") {
        let named = [target.name, target.identifier].iter().any(|label| {
            let words = tokens(label);
            RISKY_ENGLISH.iter().any(|w| words.contains(w))
                || RISKY_CJK.iter().any(|w| label.contains(w))
        });
        let pastes = tokens(target.name).contains(" paste ") || target.name.contains("粘贴");
        return match named {
            true => Some(SENDS),
            false => pastes.then_some(PASTES),
        };
    }
    if action == "press_key" {
        // text carries the key, e.g. "return", "cmd+return" or "⇧⌘D"
        let (mods, key) = key(text);
        let mut mods: Vec<&str> = (mods.iter())
            .map(|m| match m.as_str() {
                "command" | "super" => "cmd",
                "control" => "ctrl",
                other => other,
            })
            .collect();
        mods.sort_unstable();
        // A modifier this doesn't know makes a shortcut too.
        let shortcut = (mods.iter()).any(|m| !["", "shift", "alt", "option"].contains(m));
        let messages = MESSAGING.contains(&target.bundle_id.to_lowercase().as_str())
            || COMPOSE.is_match(target.window_title);
        if messages && (shortcut || key == "return" || key == "enter") {
            return Some(SENDS);
        }
        if mods.contains(&"cmd") && key == "v" {
            return Some(PASTES);
        }
        mods.push(&key);
        let changes = shortcut && !HARMLESS.contains(&mods.join("+").as_str());
        return (changes || key == "delete" || key == "backspace").then_some(CHANGES);
    }
    None
}

/// shortcut: Python's str.isprintable() also counts format and unassigned
/// characters as not printable; here such a key is refused as text, which
/// only makes the check stricter. Upgrade if a real key is refused.
fn printable(s: &str) -> bool {
    s.chars()
        .all(|c| c == ' ' || !(c.is_control() || c.is_whitespace()))
}

/// A key that types a character: text belongs in type_text, which is
/// checked against its field.
fn types_text(text: &str) -> bool {
    let (mods, key) = key(text);
    (text.chars().count() == 1 && printable(text))
        || (key.chars().count() == 1
            && printable(&key)
            && mods.iter().all(|m| m == "shift" || m.is_empty()))
}

/// Verdict for one action plus a short reason for the user. `text` is the
/// key for press_key; typed text is never inspected here.
pub fn check(
    action: &str,
    target: &Target,
    approved: &HashSet<String>,
    text: &str,
) -> (Verdict, &'static str) {
    let reason = never(target);
    if !reason.is_empty() {
        return (Verdict::Refuse, reason);
    }
    if action == "press_key" && types_text(text) {
        return (Verdict::Refuse, "type text with type_text");
    }
    if !approved.contains(target.bundle_id) {
        return (Verdict::AskApp, "Allow the agent to use this app?");
    }
    if let Some(reason) = risky(action, target, text) {
        return (Verdict::AskAction, reason);
    }
    (Verdict::Allow, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    const OFF_LIMITS: &str = "This app is off limits to the agent.";

    fn only(bundle: &str) -> HashSet<String> {
        HashSet::from([bundle.to_owned()])
    }

    fn app(bundle_id: &str) -> Target<'_> {
        Target {
            bundle_id,
            ..Target::default()
        }
    }

    fn verdict(action: &str, target: Target, text: &str) -> Verdict {
        check(action, &target, &only(target.bundle_id), text).0
    }

    #[test]
    fn password_fields_are_refused() {
        for target in [
            Target {
                role: "AXSecureTextField",
                ..app("com.apple.Safari")
            },
            Target {
                role: "axsecuretextfield",
                ..app("com.apple.Safari")
            },
            Target {
                name: "Your Password",
                ..app("com.apple.Safari")
            },
        ] {
            assert_eq!(verdict("type_text", target, ""), Verdict::Refuse);
        }
    }

    #[test]
    fn off_limits_apps_are_refused() {
        for bundle in [
            "com.apple.systempreferences",
            "com.apple.keychainaccess",
            "dev.openvoice.app",
            "com.openjiuwen.cua",
            "com.apple.UserNotificationCenter",
            "com.apple.universalAccessAuthWarn",
            "com.apple.Passwords",
            "com.1password.1password",
            "com.agilebits.onepassword7",
            "com.bitwarden.desktop",
            "com.apple.SecurityAgent",
            "com.apple.coreservices.uiagent",
            "com.apple.Terminal",
            "com.googlecode.iterm2",
            "com.apple.ScriptEditor2",
        ] {
            assert_eq!(
                check("click", &app(bundle), &only(bundle), ""),
                (Verdict::Refuse, OFF_LIMITS),
                "{bundle}"
            );
        }
    }

    #[test]
    fn an_app_that_is_not_approved_asks() {
        let target = app("com.example.app");
        assert_eq!(
            check("click", &target, &HashSet::new(), "").0,
            Verdict::AskApp
        );
    }

    #[test]
    fn approval_matches_bundle_id_not_name() {
        let approved = only("com.apple.mail");
        let mail = Target {
            name: "邮件",
            ..app("com.apple.mail")
        };
        let other = Target {
            name: "Mail",
            ..app("com.example.mail")
        };
        assert_eq!(check("click", &mail, &approved, "").0, Verdict::Allow);
        assert_eq!(check("click", &other, &approved, "").0, Verdict::AskApp);
    }

    #[test]
    fn a_risky_click_asks() {
        let click = |name| {
            let target = Target {
                name,
                ..app("com.apple.mail")
            };
            verdict("click", target, "")
        };
        assert_eq!(click("Send"), Verdict::AskAction);
        assert_eq!(click("发送"), Verdict::AskAction);
        assert_eq!(click("Empty Trash"), Verdict::AskAction);
        assert_eq!(click("Sending options"), Verdict::Allow);
    }

    #[test]
    fn risky_words_are_found_inside_identifiers() {
        let click = |identifier| {
            let target = Target {
                identifier,
                ..app("com.apple.mail")
            };
            verdict("click", target, "")
        };
        assert_eq!(click("send_button"), Verdict::AskAction);
        assert_eq!(click("sendButton"), Verdict::AskAction);
        assert_eq!(click("signOutButton"), Verdict::AskAction);
        assert_eq!(click("HTTPSendButton"), Verdict::AskAction);
        assert_eq!(click("sendingOptions"), Verdict::Allow);
        assert_eq!(click("resendCount"), Verdict::Allow);
    }

    #[test]
    fn sending_keys_ask_in_messaging_apps_and_compose_windows() {
        let press = |bundle_id, key, window_title| {
            let target = Target {
                window_title,
                ..app(bundle_id)
            };
            verdict("press_key", target, key)
        };
        assert_eq!(
            press("com.apple.MobileSMS", "return", ""),
            Verdict::AskAction
        );
        assert_eq!(
            press("com.apple.mail", "⇧⌘D", "Re: lunch"),
            Verdict::AskAction
        );
        assert_eq!(
            press("com.apple.mail", "⌘Return", "Re: lunch"),
            Verdict::AskAction
        );
        // the title alone
        assert_eq!(
            press("com.example.editor", "⇧⌘D", "Re: lunch"),
            Verdict::AskAction
        );
        assert_eq!(
            press("com.example.editor", "ctrl+s", "FWD: notes"),
            Verdict::AskAction
        );
        assert_eq!(
            press("com.example.editor", "enter", "回复 Dana"),
            Verdict::AskAction
        );
        assert_eq!(
            press("com.example.editor", "cmd+return", "New Message"),
            Verdict::AskAction
        );
        // "re:" inside a word is no reply
        assert_eq!(
            press("com.example.editor", "return", "Score: 5"),
            Verdict::Allow
        );
        assert_eq!(
            press("com.example.editor", "return", "Inbox"),
            Verdict::Allow
        );
        assert_eq!(
            press("com.example.editor", "cmd+a", "Notes"),
            Verdict::Allow
        );
        assert_eq!(press("com.apple.MobileSMS", "down", ""), Verdict::Allow);
    }

    #[test]
    fn a_shortcut_that_may_change_something_asks_in_every_app() {
        let press = |key| verdict("press_key", app("com.apple.finder"), key);
        // Quit, move to the Trash, empty it, close, save, undo, paste, and
        // the names the engine takes for ⌘.
        for key in [
            "cmd+q",
            "super+q",
            "⌘Q",
            "command+q",
            "cmd+BackSpace",
            "shift+cmd+BackSpace",
            "alt+cmd+v",
            "cmd+w",
            "cmd+s",
            "cmd+z",
            "cmd+v",
            "cmd+return",
            "ctrl+k",
            "hyper+q",
            // No shortcut, but what is selected goes: a photo, an event.
            "Delete",
            "BackSpace",
            "alt+BackSpace",
        ] {
            assert_eq!(press(key), Verdict::AskAction, "{key}");
        }
        for key in [
            "cmd+a",
            "super+c",
            "⌘F",
            "shift+cmd+g",
            "cmd+shift+]",
            "cmd+3",
            "cmd+=",
            "ctrl+tab",
            "shift+ctrl+tab",
            "tab",
            "down",
            "escape",
        ] {
            assert_eq!(press(key), Verdict::Allow, "{key}");
        }
        // Where a shortcut can send, the harmless ones ask too.
        assert_eq!(
            verdict("press_key", app("com.apple.mail"), "super+c"),
            Verdict::AskAction
        );
    }

    #[test]
    fn a_browser_and_its_web_apps_are_known_by_their_id() {
        for id in [
            "com.apple.Safari",
            "com.apple.Safari.WebApp.1",
            "com.google.Chrome.app.x",
            "company.thebrowser.Browser",
        ] {
            assert!(browses(id), "{id}");
        }
        assert!(!browses("com.apple.TextEdit"));
    }

    #[test]
    fn pasting_asks_by_key_and_from_a_menu() {
        let ask = |action, name, key| {
            let target = Target {
                name,
                ..app("com.apple.Safari")
            };
            check(action, &target, &only("com.apple.Safari"), key)
        };
        let asks = (Verdict::AskAction, PASTES);
        for name in ["Paste", "Paste and Go", "Paste and Match Style", "粘贴"] {
            assert_eq!(ask("click", name, ""), asks, "{name}");
        }
        for key in ["cmd+v", "⌘V", "alt+shift+cmd+v"] {
            assert_eq!(ask("press_key", "", key), asks, "{key}");
        }
        assert_eq!(ask("click", "Copy", "").0, Verdict::Allow);
    }

    #[test]
    fn quitting_or_moving_to_the_trash_from_a_menu_asks() {
        let click = |name| {
            let target = Target {
                name,
                role: "menu item",
                ..app("com.apple.finder")
            };
            verdict("click", target, "")
        };
        for name in [
            "Quit Safari",
            "Force Quit…",
            "Move to Trash",
            "Move to Bin",
            "退出 Safari",
            "移到废纸篓",
        ] {
            assert_eq!(click(name), Verdict::AskAction, "{name}");
        }
        // The folder itself is only opened.
        for name in ["Trash", "Quite long", "Binary"] {
            assert_eq!(click(name), Verdict::Allow, "{name}");
        }
    }

    #[test]
    fn a_single_character_key_is_refused() {
        let editor = app("com.example.editor");
        assert_eq!(
            check("press_key", &editor, &only(editor.bundle_id), "a"),
            (Verdict::Refuse, "type text with type_text")
        );
        assert_eq!(verdict("press_key", editor, "shift+A"), Verdict::Refuse);
        for key in ["cmd+a", "space", "down", "escape"] {
            assert_eq!(verdict("press_key", editor, key), Verdict::Allow, "{key}");
        }
    }
}
