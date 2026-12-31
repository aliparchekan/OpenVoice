// Talking with the Agent: the rules that need no model. What counts as a
// listener's "yeah", when a sentence sounds unfinished, how an answer is cut
// into pieces to speak, what the voice is given for figures, and what the
// user heard of an answer that was cut off.
//
// Ported from a Python prototype of the feature, which was never part of
// the Python host: its functions are in tests/fixtures/talk_prototype.py,
// and tests/fixtures/talk_parity.py writes what they give for the cases in
// talk-parity.json, which the tests here check. "Python's" below means
// those functions. Figures are matched as ASCII digits; Python's `\d` also
// takes other scripts' digits, which the voice is never given here.

use crate::{noise::casefold, polish::chinese};
use regex::{Captures, Regex};
use serde_json::Value;
use std::sync::LazyLock;

/// Milliseconds of quiet after which the host starts on the answer, shows
/// or speaks it, and how long it waits when the words sound unfinished.
pub const THINK_MS: u64 = 160;
pub const HOLD_MS: u64 = 400;
pub const HOLD_LONG_MS: u64 = 1200;
/// A reply interrupted before this much of it was played came too early:
/// both parts are one turn.
pub const JOIN_MS: u64 = 1000;

const BACKCHANNEL: &[&str] = &[
    "mm",
    "mhm",
    "mmhm",
    "uhhuh",
    "hmm",
    "ah",
    "oh",
    "yeah",
    "yes",
    "yep",
    "yup",
    "right",
    "sure",
    "ok",
    "okay",
    "cool",
    "nice",
    "great",
    "wow",
    "really",
    "isee",
    "嗯",
    "嗯嗯",
    "对",
    "对对",
    "对对对",
    "对啊",
    "哦",
    "哦哦",
    "好",
    "好的",
    "是",
    "是的",
    "是啊",
    "确实",
    "um",
    "uh",
    "er",
    "eh",
    "呃",
    "啊",
];
const STOP: &[&str] = &[
    "stop",
    "wait",
    "pause",
    "hang on",
    "hold on",
    "never mind",
    "nevermind",
    "be quiet",
    "shut up",
    "enough",
    "停",
    "停下",
    "停一下",
    "等等",
    "等一下",
    "别说了",
];
/// What announces a question and is none itself.
const OPENERS: &[&str] = &[
    "actually",
    "also",
    "another question",
    "another thing",
    "anyway",
    "before i forget",
    "by the way",
    "come to think of it",
    "first of all",
    "on another note",
    "one more question",
    "one more thing",
    "quick question",
    "speaking of which",
    "that reminds me",
    "you know what",
    "对了",
    "还有",
    "顺便问一下",
];
/// What may stand before an opener.
const FILLERS: &[&str] = &[
    "oh", "so", "and", "okay", "ok", "well", "hey", "um", "uh", "yeah", "just",
];
const NEVER_LAST: &[&str] = &[
    "and", "but", "so", "or", "because", "um", "uh", "the", "a", "an", "my", "your", "if", "i",
    "i'm", "is", "are", "can", "should", "would", "could",
];
// But "What is it like?" and "Where are you from?".
const SELDOM_LAST: &[&str] = &[
    "to", "of", "with", "for", "about", "in", "on", "at", "from", "like", "that",
];
const ONES: [&str; 20] = [
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
];
const TENS: [&str; 8] = [
    "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
];

// Python's `\w` (str.isalnum or "_"), close enough for speech.
fn word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The letters and figures of `text`, case folded: what two hearings of
/// the same words have in common.
pub fn bare(text: &str) -> String {
    casefold(text)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// "Yeah", "mm-hm", "okay, okay" or nothing recognized: the listener is
/// following, not interrupting.
pub fn is_backchannel(text: &str) -> bool {
    let known = |word: &str| BACKCHANNEL.contains(&word);
    known(&bare(text))
        || text
            .split(|c: char| c.is_whitespace() || ",.!?，。！？-".contains(c))
            .map(bare)
            .filter(|word| !word.is_empty())
            .all(|word| known(&word))
}

/// "Stop.", "Hang on, ...": the first clause is a word or two that must
/// always reach us, so no model is asked whether it was meant for us.
pub fn is_stop(text: &str) -> bool {
    let lower = text.trim().to_lowercase();
    let clause = lower
        .split(|c: char| ",.!?;:，。！？；：".contains(c))
        .next()
        .unwrap_or_default();
    let words: Vec<&str> = clause.split_whitespace().collect();
    words.len() <= 3
        && (1..=words.len().min(2)).any(|n| STOP.contains(&words[..n].join(" ").as_str()))
}

/// "By the way." or "Oh, before I forget," alone: the user has more to say.
pub fn is_opener(text: &str) -> bool {
    let lower = text.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !(word_char(c) || c == '\'' || c == '’'))
        .filter(|word| !word.is_empty())
        .collect();
    let from = words.iter().take_while(|w| FILLERS.contains(w)).count();
    OPENERS.contains(&words[from..].join(" ").as_str())
}

/// About how many words `text` has; Chinese has about two characters to
/// a word.
pub fn length(text: &str) -> usize {
    let han = text.chars().filter(|&c| dense(c)).count();
    let words = text.split_whitespace();
    han.div_ceil(2) + words.filter(|w| !w.chars().any(dense)).count()
}

/// What was said after `before` in `text`, which begins with it: the
/// recognizer may write those words differently now, so they are counted.
/// All of it when nothing is left.
/// shortcut: all of it for text without spaces, count characters when
/// Chinese talks need this.
pub fn rest<'a>(text: &'a str, before: Option<&str>) -> &'a str {
    let said = before.map_or(0, |before| before.split_whitespace().count());
    let Some(last) = said.checked_sub(1) else {
        return text;
    };
    text.split_whitespace()
        .nth(last)
        .map(|word| word.as_ptr() as usize - text.as_ptr() as usize + word.len())
        .map(|end| text[end..].trim_start())
        .filter(|part| !part.is_empty() && !text.chars().any(dense))
        .unwrap_or(text)
}

/// The user stopped on a word that promises more ("and", "to the"). The
/// recognizer writes "?" and "." after half sentences too, so only the last
/// word counts. English only.
pub fn sounds_unfinished(text: &str) -> bool {
    let lower = text.to_lowercase().replace('’', "'");
    let words: Vec<&str> = lower
        .split(|c: char| !(word_char(c) || c == '\''))
        .filter(|word| !word.is_empty())
        .collect();
    let (Some(first), Some(last)) = (words.first(), words.last()) else {
        return false;
    };
    let end = text.trim_end();
    is_opener(text)
        || NEVER_LAST.contains(last)
        || end.ends_with("...")
        || end.ends_with(',')
        || end.ends_with('…')
        || (SELDOM_LAST.contains(last) && !["what", "what's", "where", "who"].contains(first))
}

/// (clause, rest) once `buf` holds something worth speaking: a sentence, or
/// for the first piece a clause of three or more words.
pub fn split_clause(buf: &str, first: bool) -> (Option<String>, String) {
    let chars: Vec<(usize, char)> = buf.char_indices().collect();
    for (k, &(at, c)) in chars.iter().enumerate() {
        let before_space = chars
            .get(k + 1)
            .is_some_and(|&(_, next)| next.is_whitespace());
        let sentence = ".!?".contains(c) && before_space || "。！？".contains(c);
        let clause = first && (",;:".contains(c) && before_space || "，；：".contains(c));
        if !(sentence || clause) {
            continue;
        }
        let end = at + c.len_utf8();
        let done = &buf[..end];
        if sentence
            || done.split_whitespace().count() >= 3
            || bare(done).chars().count() >= 6 && !done.is_ascii()
        {
            return (Some(done.trim().to_owned()), buf[end..].to_owned());
        }
    }
    (None, buf.to_owned())
}

/// Without emoji and Markdown marks, which the voice would stumble on.
/// Python tells them by Unicode 15.0's categories; characters first assigned
/// later may differ.
pub fn speakable(text: &str) -> String {
    static MARKS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\p{So}\p{Co}\p{Cn}\p{Mn}\p{Sk}*#_`]").unwrap());
    let kept: String = text
        .chars()
        .filter(|&c| c == '°' || !MARKS.is_match(c.encode_utf8(&mut [0; 4])))
        .collect();
    kept.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A number in words. Python's is meant for 0 to 999,999.
pub fn number(n: u64) -> String {
    match n {
        0..20 => ONES[n as usize].to_owned(),
        20..100 if n.is_multiple_of(10) => TENS[(n / 10 - 2) as usize].to_owned(),
        20..100 => format!(
            "{}-{}",
            TENS[(n / 10 - 2) as usize],
            ONES[(n % 10) as usize]
        ),
        100..1000 if n.is_multiple_of(100) => format!("{} hundred", ONES[(n / 100) as usize]),
        100..1000 => format!("{} hundred {}", ONES[(n / 100) as usize], number(n % 100)),
        _ if n.is_multiple_of(1000) => format!("{} thousand", number(n / 1000)),
        _ => format!("{} thousand {}", number(n / 1000), number(n % 1000)),
    }
}

/// Each figure by its name: "0199" is "zero one nine nine".
fn digits(figures: &str) -> String {
    figures
        .bytes()
        .map(|b| ONES[(b - b'0') as usize])
        .collect::<Vec<_>>()
        .join(" ")
}

fn digit_at(text: &[char], at: usize) -> bool {
    text.get(at).is_some_and(char::is_ascii_digit)
}

fn figures(text: &[char], from: usize, to: usize) -> u64 {
    text[from..to]
        .iter()
        .filter(|c| c.is_ascii_digit())
        .fold(0u64, |n, c| {
            // A figure too long to count stays the largest number.
            n.saturating_mul(10)
                .saturating_add(u64::from(*c as u8 - b'0'))
        })
}

/// "$1,250.50" in words. Python's pattern is
/// `\$(\d{1,3}(?:,\d{3})+|\d+)(?:\.(\d\d))?(?!\d)`; its matches are tried
/// here in the same order, so "$12.345" is "twelve dollars.345".
fn money(text: &str) -> String {
    let c: Vec<char> = text.chars().collect();
    let run = |from: usize| (from..).take_while(|&k| digit_at(&c, k)).count();
    // The end of the amount at `from`, and where its cents begin (if any).
    let amount = |from: usize| -> Option<(usize, Option<usize>)> {
        let cents = |end: usize| {
            let with = c.get(end) == Some(&'.') && digit_at(&c, end + 1) && digit_at(&c, end + 2);
            let fits = |to: usize| !digit_at(&c, to);
            if with && fits(end + 3) {
                Some((end, Some(end + 1)))
            } else {
                fits(end).then_some((end, None))
            }
        };
        let first = run(from);
        // Thousands in groups: one to three figures, then ",ddd" at least once.
        for lead in (1..=first.min(3)).rev() {
            let mut ends = Vec::new();
            let mut at = from + lead;
            while c.get(at) == Some(&',') && run(at + 1) >= 3 {
                at += 4;
                ends.push(at);
            }
            if let Some(found) = ends.into_iter().rev().find_map(cents) {
                return Some(found);
            }
        }
        (1..=first).rev().find_map(|len| cents(from + len))
    };
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        if c[i] == '$'
            && digit_at(&c, i + 1)
            && let Some((end, cents)) = amount(i + 1)
        {
            let last = cents.map_or(end, |at| at + 2);
            let dollars = figures(&c, i + 1, end);
            if dollars > 999_999 {
                out.extend(&c[i..last]);
            } else {
                out += &number(dollars);
                out += if dollars == 1 { " dollar" } else { " dollars" };
                let pennies = cents.map_or(0, |at| figures(&c, at, at + 2));
                if pennies > 0 {
                    out += &format!(" and {}", number(pennies));
                    out += if pennies == 1 { " cent" } else { " cents" };
                }
            }
            i = last;
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    out
}

/// "3/15" as "three fifteen": Python's
/// `(?<![\d/])(\d{1,2})/(\d{1,2})(?![\d/])`.
fn short_dates(text: &str) -> String {
    let c: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    'scan: while i < c.len() {
        let free = i == 0 || !(c[i - 1].is_ascii_digit() || c[i - 1] == '/');
        if free && digit_at(&c, i) {
            let first = if digit_at(&c, i + 1) { 2 } else { 1 };
            if c.get(i + first) == Some(&'/') {
                let second = i + first + 1;
                for len in [2, 1] {
                    let end = second + len;
                    if (second..end).all(|k| digit_at(&c, k))
                        && !digit_at(&c, end)
                        && c.get(end) != Some(&'/')
                    {
                        out += &number(figures(&c, i, i + first));
                        out.push(' ');
                        out += &number(figures(&c, second, end));
                        i = end;
                        continue 'scan;
                    }
                }
            }
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

/// A path's slashes as pauses: "~/a/b" is "a, b".
fn paths(text: &str) -> String {
    let c: Vec<char> = text.replace("~/", "").chars().collect();
    let mut out = String::new();
    for (k, &x) in c.iter().enumerate() {
        let between = k > 0 && word_char(c[k - 1]) && c.get(k + 1).is_some_and(|&n| word_char(n));
        if x == '/' && between {
            out += ", ";
        } else {
            out.push(x);
        }
    }
    out
}

/// "3 hrs" and "approx." written out. Small letters only, and hours and
/// minutes only after a figure: "HR Team" was said as "hour Team".
fn abbreviations(text: &str) -> String {
    const AFTER_A_FIGURE: [(&str, &str); 3] =
        [("hrs", "hours"), ("hr", "hour"), ("mins", "minutes")];
    const ALONE: [(&str, &str); 4] = [
        ("approx.", "approximately"),
        ("e.g.", "for example"),
        ("i.e.", "that is"),
        ("vs.", "versus"),
    ];
    let c: Vec<char> = text.chars().collect();
    let ends_at = |at: usize, short: &str| {
        let end = at + short.len();
        let same = c.len() >= end && c[at..end].iter().copied().eq(short.chars());
        (same && !c.get(end).is_some_and(|&n| word_char(n))).then_some(end)
    };
    let mut out = String::new();
    let mut i = 0;
    'scan: while i < c.len() {
        let after_figure = i >= 2 && c[i - 1] == ' ' && c[i - 2].is_ascii_digit();
        let alone = i == 0 || !(word_char(c[i - 1]) || c[i - 1] == '.');
        let tries = [(after_figure, &AFTER_A_FIGURE[..]), (alone, &ALONE[..])];
        for (applies, shorts) in tries {
            for &(short, long) in shorts.iter().filter(|_| applies) {
                if let Some(end) = ends_at(i, short) {
                    out += long;
                    i = end;
                    continue 'scan;
                }
            }
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

/// English text as the voice should be given it. Measured on the 0.6B voice:
/// it said "10:42" as "ten to forty-two", lost the end of a sentence with a
/// phone number or "3/15" in it, and stumbled on "v0.5", a sum of money and a
/// file path. What is shown stays as written.
pub fn for_voice(text: &str) -> String {
    static EMAIL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b([\w.+-]+)@([\w-]+(?:\.[\w-]+)+)\b").unwrap());
    static PHONE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b([0-9]{3})[-. ]([0-9]{3})[-. ]([0-9]{4})\b").unwrap());
    static VERSION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\bv([0-9]+(?:\.[0-9]+)+)\b").unwrap());
    static HALF_OF_DAY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"([0-9])\s?([AaPp])\.?[Mm]\b\.?").unwrap());
    static CLOCK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b([0-9]{1,2}):([0-9]{2})\b").unwrap());
    if chinese(text) {
        return text.to_owned();
    }
    let text = EMAIL.replace_all(text, |m: &Captures| {
        format!("{} at {}", &m[1], m[2].replace('.', " dot "))
    });
    let text = PHONE.replace_all(&text, |m: &Captures| {
        [digits(&m[1]), digits(&m[2]), digits(&m[3])].join(", ")
    });
    let text = money(&text);
    // A part with a leading zero, or too long for a number, is read figure
    // by figure: "v0.05" is "zero point zero five".
    let text = VERSION.replace_all(&text, |m: &Captures| {
        let parts: Vec<String> = m[1]
            .split('.')
            .map(|part| {
                if part.len() > 6 || part.len() > 1 && part.starts_with('0') {
                    digits(part)
                } else {
                    number(part.parse().unwrap_or(0))
                }
            })
            .collect();
        format!("version {}", parts.join(" point "))
    });
    let text = HALF_OF_DAY.replace_all(&text, |m: &Captures| {
        format!("{} {}.m.", &m[1], m[2].to_lowercase())
    });
    let mut said = String::new();
    let mut from = 0;
    for m in CLOCK.captures_iter(&text) {
        let whole = m.get(0).unwrap();
        let (hour, minute): (u64, u64) = (m[1].parse().unwrap_or(99), m[2].parse().unwrap_or(99));
        said += &text[from..whole.start()];
        from = whole.end();
        let rest = &text[whole.end()..];
        let half_named = rest.starts_with(" a.m.") || rest.starts_with(" p.m.");
        said += &match (hour, minute) {
            (24.., _) | (_, 60..) => whole.as_str().to_owned(),
            (_, 0) if half_named => number(hour),
            (0..=12, 0) => format!("{} o'clock", number(hour)),
            (_, 0) => format!("{} hundred", number(hour)),
            (_, 1..10) => format!("{} oh {}", number(hour), number(minute)),
            _ => format!("{} {}", number(hour), number(minute)),
        };
    }
    said += &text[from..];
    abbreviations(&paths(&short_dates(&said)))
}

/// Python's `not value`.
pub fn falsy(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(b) => !b,
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
    }
}

/// What is asked aloud before an action: its name and what it is given, so
/// a yes is to something the user heard. `order`: the names of what it is
/// given, as the model wrote them (what only repeats the tool's own default
/// is not among them: see `respond`). A computer-use task's question
/// (`kind`) comes with its own words. Lists and objects are given as JSON,
/// where Python writes them its own way.
pub fn question(action: &Value, order: &[String]) -> String {
    if !falsy(&action["kind"]) {
        let label: String = action["label"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(300)
            .collect();
        let label = label.trim_end();
        return if label.ends_with('?') {
            label.to_owned()
        } else {
            format!("{label}. Shall I go ahead?")
        };
    }
    // A 0 or a false that was given is said; only what is missing or empty
    // is not.
    let missing = |value: &Value| match value {
        Value::Null => true,
        Value::String(_) | Value::Array(_) | Value::Object(_) => falsy(value),
        Value::Bool(_) | Value::Number(_) => false,
    };
    let given: Vec<String> = order
        .iter()
        .map(|key| (key, &action["arguments"][key]))
        .filter(|(_, value)| !missing(value))
        .map(|(key, value)| match value {
            Value::String(text) => when(text),
            // A yes or no means nothing without its name: "mute: no".
            Value::Bool(yes) => {
                let said = if *yes { "yes" } else { "no" };
                format!("{}: {said}", key.replace('_', " "))
            }
            other => other.to_string(),
        })
        .collect();
    let mut given = given.join(", ");
    if given.chars().count() > 150 {
        // So a yes is never to details that were silently left out.
        given = given
            .chars()
            .take(150)
            .collect::<String>()
            .trim_end()
            .to_owned()
            + " and more";
    }
    let name = action["name"]
        .as_str()
        .unwrap_or_default()
        .replace('_', " ");
    let mut letters = name.chars();
    let name: String = letters
        .next()
        .into_iter()
        .flat_map(char::to_uppercase)
        .chain(letters.flat_map(char::to_lowercase))
        .collect();
    let colon = if given.is_empty() { "" } else { ": " };
    format!("{name}{colon}{given}. Shall I go ahead?")
}

/// A date and time a tool is given ("2026-12-23 17:00"), as one would say
/// it; anything else as it is.
pub fn when(value: &str) -> String {
    static SHAPE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([0-9]{4})-([0-9]{2})-([0-9]{2})[ T]([0-9]{2}):([0-9]{2})(?::[0-9]{2})?$")
            .unwrap()
    });
    const DAYS: [&str; 7] = [
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
    ];
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let Some(m) = SHAPE.captures(value) else {
        return value.to_owned();
    };
    let part = |k: usize| m[k].parse::<i64>().unwrap_or(-1);
    let (year, month, day, hour, minute) = (part(1), part(2), part(3), part(4), part(5));
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let length = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if year < 1 || !(1..=12).contains(&month) || !(1..=length).contains(&day) {
        return value.to_owned();
    }
    if hour > 23 || minute > 59 {
        return value.to_owned();
    }
    // Days since 1 January 1970, a Thursday (Howard Hinnant's days_from_civil).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let of_era = y - era * 400;
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468;
    let minutes = if minute == 0 {
        String::new()
    } else {
        format!(":{minute:02}")
    };
    format!(
        "{}, {} {day} at {}{minutes} {}",
        DAYS[days.rem_euclid(7) as usize],
        MONTHS[(month - 1) as usize],
        if hour % 12 == 0 { 12 } else { hour % 12 },
        if hour < 12 { "AM" } else { "PM" }
    )
}

/// What the user heard of `chunks` (text, milliseconds of audio) after
/// `played` milliseconds, cut at a word; at a character in a script without
/// spaces, where a clause is one word.
pub fn heard_text(chunks: &[(&str, f64)], mut played: f64) -> String {
    let mut out: Vec<String> = Vec::new();
    for &(text, ms) in chunks {
        if played < ms {
            let letters = text.chars().count();
            let part = played / ms.max(60.0 * letters as f64);
            if text.chars().any(dense) {
                let heard = (letters as f64 * part) as usize;
                let cut: String = text.chars().take(heard).collect();
                out.push(cut.trim().to_owned());
            } else {
                let words: Vec<&str> = text.split_whitespace().collect();
                let heard = (words.len() as f64 * part) as usize;
                out.push(words[..heard.min(words.len())].join(" "));
            }
            break;
        }
        out.push(text.to_owned());
        played -= ms;
    }
    out.retain(|piece| !piece.is_empty());
    out.join(" ")
}

/// A character of a script without spaces between words.
fn dense(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}')
}

/// The words of `text`, each character of a script without spaces as a
/// word of its own.
fn units(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for word in text
        .to_lowercase()
        .split(|c: char| !word_char(c))
        .filter(|word| !word.is_empty())
    {
        let mut run = String::new();
        for c in word.chars() {
            if dense(c) {
                out.extend((!run.is_empty()).then(|| std::mem::take(&mut run)));
                out.push(c.to_string());
            } else {
                run.push(c);
            }
        }
        out.extend((!run.is_empty()).then_some(run));
    }
    out
}

/// The microphone caught the voice itself: most of what was heard are words
/// it is saying. A client whose echo cancelling lets some through would
/// otherwise have the Agent interrupt itself. A "no", "don't" or "stop" the
/// voice is not saying is the user's own, however many other words match:
/// "Do not send the email to Dana." over "I will send the email to Dana."
/// is an interruption.
pub fn echo(heard: &str, said: &str) -> bool {
    // Any "n't" is heard as two words, the second "t": "can", "t".
    const NEGATIONS: [&str; 16] = [
        "no", "nope", "not", "t", "dont", "cant", "wont", "cannot", "cancel", "stop", "never",
        "wait", "不", "别", "停", "don",
    ];
    let (words, mine) = (units(heard), units(said));
    let own = |word: &String| NEGATIONS.contains(&word.as_str()) && !mine.contains(word);
    if words.iter().any(own)
        || ["取消", "算了"]
            .iter()
            .any(|no| heard.contains(no) && !said.contains(no))
    {
        return false;
    }
    let shared = words.iter().filter(|word| mine.contains(word)).count();
    words.len() >= 2 && shared as f64 >= 0.7 * words.len() as f64
}

/// Bytes of near-silence at the start of 16-bit audio, all but the last
/// 20 ms of it: the voice starts most pieces with up to 0.45 s of silence.
pub fn quiet_start(pcm: &[u8]) -> usize {
    const LEVEL: i32 = 650;
    const KEEP: usize = 480;
    pcm.as_chunks::<2>()
        .0
        .iter()
        .position(|s| i32::from(i16::from_le_bytes(*s)).abs() > LEVEL)
        .map_or(pcm.len(), |first| 2 * first.saturating_sub(KEEP))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Value {
        serde_json::from_str(include_str!("../tests/fixtures/talk-parity.json")).unwrap()
    }

    /// Every case of one of the fixture's lists, with what this port gives
    /// where it differs from the prototype.
    fn differences(list: &str, ours: impl Fn(&Value) -> (Value, Value)) -> Vec<String> {
        let f = fixture();
        let cases = f[list].as_array().unwrap();
        assert!(!cases.is_empty(), "{list}");
        cases
            .iter()
            .filter_map(|case| {
                let (got, want) = ours(case);
                (got != want).then(|| format!("{case}: got {got}"))
            })
            .collect()
    }

    fn text(case: &Value) -> &str {
        case["text"].as_str().unwrap()
    }

    #[test]
    fn a_stop_word_needs_no_model() {
        for stop in [
            "Stop.",
            "wait",
            "Hang on, stop there.",
            "Pause a second, I'm getting a pen.",
            "停",
            "等一下，",
        ] {
            assert!(is_stop(stop), "{stop}");
        }
        for other in [
            "",
            "Stop by the shop on your way home",
            "The bus stop is there",
            "Can you wait?",
        ] {
            assert!(!is_stop(other), "{other}");
        }
    }

    #[test]
    fn an_opener_alone_is_unfinished() {
        for opener in [
            "By the way.",
            "Oh, before I forget,",
            "Actually",
            "Okay, one more thing.",
            "对了，",
        ] {
            assert!(is_opener(opener) && sounds_unfinished(opener), "{opener}");
        }
        for whole in [
            "",
            "Oh.",
            "By the way, who won?",
            "One more time.",
            "Actually no.",
        ] {
            assert!(!is_opener(whole), "{whole}");
        }
    }

    #[test]
    fn what_was_said_before_is_left_out() {
        let text = "I ordered something last week.  Where is it?";
        assert_eq!(
            rest(text, Some("I ordered something last weekend.")),
            "Where is it?"
        );
        assert_eq!(rest(text, None), text);
        assert_eq!(
            rest("And of Spain?", Some("Two sugars, please.")),
            "And of Spain?"
        );
        assert_eq!(rest("Oh.", Some("Oh, I see.")), "Oh.");
        assert_eq!(
            rest("我买了东西。在哪里？", Some("我买了东西。")),
            "我买了东西。在哪里？"
        );
    }

    #[test]
    fn length_counts_words_in_either_script() {
        assert_eq!(length("Can you grab"), 3);
        assert_eq!(length("你能帮我开门吗"), 4);
        assert_eq!(length("打开 Safari"), 2);
    }

    #[test]
    fn a_listeners_word_is_told_as_the_prototype_tells_it() {
        let wrong = differences("backchannel", |case| {
            let ours = serde_json::json!([bare(text(case)), is_backchannel(text(case))]);
            let theirs = serde_json::json!([case["bare"], case["is_backchannel"]]);
            (ours, theirs)
        });
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn an_unfinished_sentence_is_told_as_the_prototype_tells_it() {
        let wrong = differences("unfinished", |case| {
            (
                sounds_unfinished(text(case)).into(),
                case["sounds_unfinished"].clone(),
            )
        });
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn an_answer_is_cut_into_the_same_pieces_as_the_prototype() {
        let wrong = differences("clauses", |case| {
            let pair = |(clause, rest): (Option<String>, String)| serde_json::json!([clause, rest]);
            let mut all = Vec::new();
            let (mut buf, mut first) = (text(case).to_owned(), true);
            while let (Some(clause), rest) = split_clause(&buf, first) {
                all.push(clause);
                (buf, first) = (rest, false);
            }
            let ours = serde_json::json!([
                pair(split_clause(text(case), true)),
                pair(split_clause(text(case), false)),
                all,
                buf
            ]);
            let theirs =
                serde_json::json!([case["first"], case["later"], case["all"], case["rest"]]);
            (ours, theirs)
        });
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn what_the_voice_is_given_matches_the_prototype() {
        let wrong = differences("speakable", |case| {
            (speakable(text(case)).into(), case["speakable"].clone())
        });
        assert!(wrong.is_empty(), "{wrong:#?}");
        let wrong = differences("for_voice", |case| {
            (for_voice(text(case)).into(), case["for_voice"].clone())
        });
        assert!(wrong.is_empty(), "{wrong:#?}");
        let wrong = differences("number", |case| {
            (
                number(case["n"].as_u64().unwrap()).into(),
                case["words"].clone(),
            )
        });
        assert!(wrong.is_empty(), "{wrong:#?}");
        let wrong = differences("when", |case| {
            (
                when(case["value"].as_str().unwrap()).into(),
                case["when"].clone(),
            )
        });
        assert!(wrong.is_empty(), "{wrong:#?}");
        let wrong = differences("question", |case| {
            let order: Vec<String> = serde_json::from_value(case["order"].clone()).unwrap();
            (
                question(&case["action"], &order).into(),
                case["question"].clone(),
            )
        });
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn what_was_heard_matches_the_prototype() {
        let wrong = differences("heard", |case| {
            let chunks: Vec<(&str, f64)> = case["chunks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| (c[0].as_str().unwrap(), c[1].as_f64().unwrap()))
                .collect();
            let played = case["played"].as_f64().unwrap();
            (heard_text(&chunks, played).into(), case["heard"].clone())
        });
        assert!(wrong.is_empty(), "{wrong:#?}");
        let wrong = differences("echo", |case| {
            let (heard, said) = (
                case["heard"].as_str().unwrap(),
                case["said"].as_str().unwrap(),
            );
            (echo(heard, said).into(), case["echo"].clone())
        });
        assert!(wrong.is_empty(), "{wrong:#?}");
        let wrong = differences("quiet_start", |case| {
            let pcm: Vec<u8> = case["samples"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|s| (s.as_i64().unwrap() as i16).to_le_bytes())
                .collect();
            (quiet_start(&pcm).into(), case["start"].clone())
        });
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}
