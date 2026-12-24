// Computer use (Labs), as the Python prototype's `host/sessions/desktop.py`:
// Agent mode does a task in the apps on this Mac. Here so far: the stop
// words, and in `policy` the checks made before every action. Nothing calls
// them yet. "Python" in these comments is the Python prototype of computer
// use (kept in tests/fixtures/desktop_prototype), not the Python host in this repository,
// which has none. Each part is compared with the prototype's code itself
// (tests/fixtures/desktop-parity.json).

use std::sync::LazyLock;

use regex::Regex;

pub mod policy;

const STOP_WORDS: &[&str] = &[
    "stop",
    "cancel",
    "nevermind",
    "停",
    "停止",
    "停下",
    "停一下",
    "别做了",
    "算了",
    "取消",
];
const FILLERS: &[&str] = &["um", "uh", "umm", "uhm"];
/// "No, stop" during a question is a stop.
const SOFTENERS: &[&str] = &["it", "that", "please", "now", "okay", "ok", "no"];

/// Python's `is_stop`: an utterance of stop words only, perhaps with fillers
/// (um, 呃, 嗯) and softeners (please, it, now, no) around them: "please stop
/// it" stops, "stop the timer at five" doesn't.
pub fn is_stop(heard: &str) -> bool {
    static PUNCT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\w\s']|_").unwrap());
    static NEVER_MIND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bnever\s+mind\b").unwrap());
    let lower = heard.to_lowercase();
    let text = PUNCT.replace_all(&lower, " ");
    let text = NEVER_MIND.replace_all(&text, "nevermind");
    let words: Vec<&str> = text
        .split_whitespace()
        .map(|w| w.trim_matches(['呃', '嗯']))
        .filter(|w| !w.is_empty())
        .collect();
    words.iter().any(|w| STOP_WORDS.contains(w))
        && words
            .iter()
            .all(|w| STOP_WORDS.contains(w) || FILLERS.contains(w) || SOFTENERS.contains(w))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_words_alone_stop() {
        for heard in ["stop", "嗯 停", "算了", "Never mind.", "um, cancel"] {
            assert!(is_stop(heard), "{heard}");
        }
        for heard in ["stop the timer at five", "", "don't stop"] {
            assert!(!is_stop(heard), "{heard}");
        }
    }

    #[test]
    fn softeners_around_a_stop_word_still_stop() {
        for heard in [
            "stop it",
            "Please stop.",
            "Okay, stop.",
            "cancel that",
            "No, stop.",
            "停下",
            "停一下",
            "stop now please",
            "OK stop",
            "nevermind",
        ] {
            assert!(is_stop(heard), "{heard}");
        }
    }

    #[test]
    fn softeners_alone_or_other_words_do_not_stop() {
        for heard in [
            "no",
            "please",
            "okay now",
            "stop the timer at five",
            "stop by the shop",
            "不要停",
        ] {
            assert!(!is_stop(heard), "{heard}");
        }
    }

    /// `check` and `is_stop` against what the Python functions gave
    /// (tests/fixtures/desktop_parity.py).
    #[test]
    fn checks_and_stop_words_match_python() {
        use super::policy::{Target, Verdict, check};
        use std::collections::HashSet;
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/desktop-parity.json")).unwrap();
        for row in fixture["is_stop"].as_array().unwrap() {
            assert_eq!(is_stop(row[0].as_str().unwrap()), row[1], "{row}");
        }
        let rows = fixture["check"].as_array().unwrap();
        assert!(rows.len() > 1500);
        // The prototype asks about keys only where they can send; this host
        // asks about these in every app.
        let mut stricter = HashSet::new();
        for row in rows {
            let s = |i: usize| row[i].as_str().unwrap();
            let target = Target {
                bundle_id: s(1),
                role: s(2),
                name: s(3),
                identifier: s(4),
                window_title: s(5),
            };
            let approved: HashSet<String> = row[7]
                .as_bool()
                .unwrap()
                .then(|| s(1).to_owned())
                .into_iter()
                .collect();
            let (verdict, reason) = check(s(0), &target, &approved, s(6));
            let verdict = match verdict {
                Verdict::Allow => "allow",
                Verdict::AskApp => "ask_app",
                Verdict::AskAction => "ask_action",
                Verdict::Refuse => "refuse",
            };
            if s(0) == "press_key" && (verdict, s(8)) == ("ask_action", "allow") {
                stricter.insert(s(6));
                continue;
            }
            assert_eq!((verdict, reason), (s(8), s(9)), "{row}");
        }
        let expected = ["⇧⌘D", "⌘Return", "ctrl+s", "control+s", "command+return"];
        assert_eq!(stricter, HashSet::from(expected));
    }
}
