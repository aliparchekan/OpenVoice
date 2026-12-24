// What the model reads of an app, as in the Python prototype's
// `host/sessions/desktop.py`: a read made compact (`_compact`), the lines
// that changed since the last one (`_delta`, with the part of Python's
// difflib it uses), and the `<screen>` blocks of one user message
// (`_screens`). Compared with the Python functions themselves
// (tests/fixtures/desktop-parity.json).

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use crate::noise::space;

/// The most screen text one user message carries, in characters.
pub const OBSERVATION_CHARS: usize = 6000;

/// Python's `str.splitlines()`.
pub fn lines(text: &str) -> Vec<&str> {
    let breaks = |c: char| {
        matches!(
            c,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        )
    };
    let (mut out, mut rest) = (Vec::new(), text);
    while let Some(at) = rest.find(breaks) {
        out.push(&rest[..at]);
        let after = &rest[at..];
        let width = if after.starts_with("\r\n") {
            2
        } else {
            after.chars().next().map_or(1, char::len_utf8)
        };
        rest = &after[width..];
    }
    if !rest.is_empty() {
        out.push(rest);
    }
    out
}

/// Python's `_CLAUSE.sub("", body)`: the action lists and links of a line,
/// each up to the next " | " or the line's end.
fn without_clauses(body: &str) -> String {
    // No look-ahead in this regex crate: the end is found by hand.
    static START: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r",?[\s\x1c-\x1f]*(?:Secondary Actions|Actions|Activate|URL): ").unwrap()
    });
    let (mut out, mut at) = (String::new(), 0);
    while let Some(found) = START.find_at(body, at) {
        out.push_str(&body[at..found.start()]);
        at = body[found.end()..]
            .find(" | ")
            .map_or(body.len(), |i| found.end() + i);
    }
    out + &body[at..]
}

/// Python's `_compact`: a screen as the model needs it: refs, roles, names
/// and values; tabs become one space per level. What it never acts on
/// (engine notes, help, action lists, links, scroll-bar parts) is left out.
pub fn compact(text: &str) -> String {
    static DROP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^(Interface source|Tree:|AX:|Index is 0-based|Window bounds|Native notes|Menus unexpanded|Help:|",
            r"Elements \[|Records:|Within cell|Children \[|Selection \[|More in captured details|Window \d+ tree partial|",
            r"Application menu:|\d+ menu bar$|\d+ column Index: \d+$|\d+ image$|\d+ row \(selectable\) Index: \d+$|",
            r"\d+ (value indicator|(in|de)crement (arrow|page) button)\b)"
        ))
        .unwrap()
    });
    static MENU_ITEM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\d+ menu bar item (.+)$").unwrap());
    static ENGINE_CALL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"; computer\.app\(.*$").unwrap());
    static DETAILS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\s\x1c-\x1f]*\(details: element \d+\)").unwrap());
    let (mut out, mut menu, mut notes) = (Vec::new(), Vec::new(), false);
    for line in lines(text) {
        let body = line.trim_start_matches('\t');
        let depth = line.len() - body.len();
        if notes && depth > 0 {
            continue;
        }
        notes = body.starts_with("Native notes");
        if body.trim_matches(space).is_empty() || DROP.is_match(body) {
            continue;
        }
        if let Some(item) = MENU_ITEM.captures(body) {
            menu.push(item[1].to_owned());
            continue;
        }
        let body = without_clauses(&ENGINE_CALL.replace(body, ""))
            .replace("(focusable, ", "(")
            .replace(" (focusable)", "");
        let body = DETAILS.replace_all(&body, "");
        out.push(" ".repeat(depth) + body.trim_end_matches([' ', ',']));
    }
    if !menu.is_empty() {
        out.push(format!("Menu bar (use the menu op): {}", menu.join(", ")));
    }
    out.join("\n")
}

/// The longest block `a[alo..ahi]` and `b[blo..bhi]` share, as difflib's
/// `find_longest_match`: the first one in `a`, then in `b`.
fn longest(
    a: &[&str],
    b: &[&str],
    b2j: &HashMap<&str, Vec<usize>>,
    (alo, ahi, blo, bhi): (usize, usize, usize, usize),
) -> (usize, usize, usize) {
    let (mut besti, mut bestj, mut size) = (alo, blo, 0);
    let mut j2len: HashMap<usize, usize> = HashMap::new();
    for (i, line) in a.iter().enumerate().take(ahi).skip(alo) {
        let mut new: HashMap<usize, usize> = HashMap::new();
        for &j in b2j.get(line).map_or(&[][..], Vec::as_slice) {
            if j < blo {
                continue;
            }
            if j >= bhi {
                break;
            }
            let k = j
                .checked_sub(1)
                .and_then(|prev| j2len.get(&prev))
                .copied()
                .unwrap_or(0)
                + 1;
            new.insert(j, k);
            if k > size {
                (besti, bestj, size) = (i + 1 - k, j + 1 - k, k);
            }
        }
        j2len = new;
    }
    // Lines too common to be indexed (below) still extend a block.
    while besti > alo && bestj > blo && a[besti - 1] == b[bestj - 1] {
        (besti, bestj, size) = (besti - 1, bestj - 1, size + 1);
    }
    while besti + size < ahi && bestj + size < bhi && a[besti + size] == b[bestj + size] {
        size += 1;
    }
    (besti, bestj, size)
}

/// Python's `_delta`: the lines that changed, "-" gone and "+" new, in the
/// order `difflib.unified_diff(old, new, n=0)` gives them.
pub fn delta(old: &str, new: &str) -> String {
    let (a, b) = (lines(old), lines(new));
    let mut b2j: HashMap<&str, Vec<usize>> = HashMap::new();
    for (j, line) in b.iter().enumerate() {
        b2j.entry(line).or_default().push(j);
    }
    if b.len() >= 200 {
        // difflib's "autojunk": in a long text, a line that makes up more
        // than 1% of it does not start a block.
        let most = b.len() / 100 + 1;
        b2j.retain(|_, at| at.len() <= most);
    }
    let (mut blocks, mut queue) = (Vec::new(), vec![(0, a.len(), 0, b.len())]);
    while let Some((alo, ahi, blo, bhi)) = queue.pop() {
        let (i, j, k) = longest(&a, &b, &b2j, (alo, ahi, blo, bhi));
        if k > 0 {
            blocks.push((i, j, k));
            if alo < i && blo < j {
                queue.push((alo, i, blo, j));
            }
            if i + k < ahi && j + k < bhi {
                queue.push((i + k, ahi, j + k, bhi));
            }
        }
    }
    blocks.sort_unstable();
    blocks.push((a.len(), b.len(), 0));
    let (mut out, mut i, mut j) = (Vec::new(), 0, 0);
    for (ai, bj, size) in blocks {
        // As in Python, a gone line that starts "--" and a new one that
        // starts "++" are taken for the diff's own header and left out.
        out.extend(
            a[i..ai]
                .iter()
                .filter(|x| !x.starts_with("--"))
                .map(|x| format!("-{x}")),
        );
        out.extend(
            b[j..bj]
                .iter()
                .filter(|x| !x.starts_with("++"))
                .map(|x| format!("+{x}")),
        );
        (i, j) = (ai + size, bj + size);
    }
    out.join("\n")
}

/// Python's `_screen`: one block of screen text, cut to `cap` characters.
/// Screen text cannot close its own wrapper.
fn screen(source: &str, text: &str, cap: usize) -> String {
    static CLOSE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)</(screen)").unwrap());
    let mut cut: String = text.chars().take(cap).collect();
    if cut.len() < text.len() {
        cut.push_str("\n…(cut)");
    }
    let cut = CLOSE.replace_all(&cut, r"<\/${1}");
    format!("<screen from=\"{source}\">\n{cut}\n</screen>")
}

/// Python's `_screens`: the screen blocks (source, text) of one user
/// message within `OBSERVATION_CHARS` in all: the newest first, older ones
/// only while they fit whole.
pub fn screens(blocks: &[(String, String)]) -> Vec<String> {
    let (mut out, mut room) = (Vec::new(), OBSERVATION_CHARS);
    for (source, text) in blocks.iter().rev() {
        let len = text.chars().count();
        if !out.is_empty() && len > room {
            out.push("(earlier change omitted)".to_owned());
            continue;
        }
        out.push(screen(source, text, room));
        room -= len.min(room);
    }
    out.reverse();
    out
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    fn cases(name: &str, at_least: usize) -> Vec<Value> {
        let fixture: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/desktop-parity.json")).unwrap();
        let cases = fixture[name].as_array().unwrap().clone();
        assert!(cases.len() >= at_least, "{name}: {}", cases.len());
        cases
    }

    #[test]
    fn lines_split_as_python_splits_them() {
        assert_eq!(
            lines("a\r\nb\rc\n\nd\u{2028}e\x0bf\n"),
            ["a", "b", "c", "", "d", "e", "f"]
        );
        assert_eq!(lines(""), [""; 0]);
        assert_eq!(lines("\n"), [""]);
    }

    #[test]
    fn screens_are_made_compact_as_in_python() {
        for case in cases("compact", 20) {
            assert_eq!(compact(case[0].as_str().unwrap()), case[1], "{}", case[0]);
        }
    }

    #[test]
    fn changed_lines_match_python() {
        for (n, case) in cases("delta", 30).iter().enumerate() {
            let (old, new) = (case[0].as_str().unwrap(), case[1].as_str().unwrap());
            assert_eq!(delta(old, new), case[2], "case {n}");
        }
    }

    #[test]
    fn screen_blocks_match_python() {
        for case in cases("screens", 8) {
            let blocks: Vec<(String, String)> = case[0]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| {
                    (
                        b[0].as_str().unwrap().to_owned(),
                        b[1].as_str().unwrap().to_owned(),
                    )
                })
                .collect();
            let want: Vec<&str> = case[1]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap())
                .collect();
            assert_eq!(screens(&blocks), want);
        }
    }
}
