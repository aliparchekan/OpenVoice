// The task loop's pure helpers, as in the Python prototype's
// `host/sessions/desktop.py`: reading the model's reply (`_parse`), an
// action's worker arguments (`_args`), the date note, and a read's window
// title. Compared with the Python functions themselves
// (tests/fixtures/desktop-parity.json).

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::noise::space;

/// Steps in one plan.
pub const MAX_PLAN: usize = 12;
pub const EXAMPLE: &str = r#"{"actions": [{"op": "open_app", "app": "com.apple.calculator"}], "say": "Opening Calculator"}"#;

/// Where a parsed action keeps the order its `fields` came in: this crate's
/// JSON objects sort their keys, and a form is filled in the order the
/// model wrote it. No reply holds this key by itself (it has a NUL in it).
pub const FIELDS_ORDER: &str = "fields\u{0}order";

/// A JSON value as serde_json reads it, with its keys in the order they
/// were written when it is an object. An object that holds a `fields`
/// object gets that order under `FIELDS_ORDER`.
struct Ordered(Value, Vec<String>);

impl<'de> serde::Deserialize<'de> for Ordered {
    fn deserialize<D: serde::Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Read;
        impl<'de> serde::de::Visitor<'de> for Read {
            type Value = Ordered;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_bool<E>(self, v: bool) -> Result<Ordered, E> {
                Ok(Ordered(json!(v), Vec::new()))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Ordered, E> {
                Ok(Ordered(json!(v), Vec::new()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Ordered, E> {
                Ok(Ordered(json!(v), Vec::new()))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Ordered, E> {
                Ok(Ordered(json!(v), Vec::new()))
            }
            fn visit_str<E>(self, v: &str) -> Result<Ordered, E> {
                Ok(Ordered(json!(v), Vec::new()))
            }
            fn visit_unit<E>(self) -> Result<Ordered, E> {
                Ok(Ordered(Value::Null, Vec::new()))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Ordered, A::Error> {
                let mut out = Vec::new();
                while let Some(Ordered(item, _)) = seq.next_element()? {
                    out.push(item);
                }
                Ok(Ordered(Value::Array(out), Vec::new()))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Ordered, A::Error> {
                let (mut out, mut order) = (Map::new(), Vec::new());
                while let Some(key) = map.next_key::<String>()? {
                    if key == FIELDS_ORDER {
                        // Ours alone: JSON can spell it too.
                        return Err(serde::de::Error::custom("reserved key"));
                    }
                    let Ordered(value, keys) = map.next_value()?;
                    if key == "fields" && value.is_object() {
                        out.insert(FIELDS_ORDER.to_owned(), json!(keys));
                    }
                    if !order.contains(&key) {
                        order.push(key.clone());
                    }
                    out.insert(key, value);
                }
                Ok(Ordered(Value::Object(out), order))
            }
        }
        from.deserialize_any(Read)
    }
}

/// Python's `_objects`: the top-level JSON objects in `s`, in order; text
/// between them is skipped.
fn objects(s: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let mut at = s.find('{');
    while let Some(i) = at {
        let mut stream = serde_json::Deserializer::from_str(&s[i..]).into_iter::<Ordered>();
        let end = match stream.next() {
            Some(Ok(Ordered(value, _))) => {
                if value.is_object() {
                    out.push(value);
                }
                i + stream.byte_offset()
            }
            _ => i + 1,
        };
        at = s[end..].find('{').map(|next| end + next);
    }
    out
}

/// Python's `str()` of a JSON value in a `done` list.
/// shortcut: exact for strings, whole numbers, true, false and null; a
/// fraction or a nested list is written as JSON. Upgrade if a model sends
/// those.
pub(crate) fn py_str(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Null => "None".into(),
        other => other.to_string(),
    }
}

/// Python's `_parse`: the model's reply as a plan, actions or done; or
/// what was wrong with it.
pub fn parse(raw: &str) -> Result<Value, String> {
    static SAY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#""say"[\s\x1c-\x1f]*:[\s\x1c-\x1f]*("(?:[^"\\]|\\.)*")"#).unwrap()
    });
    let str_at = |v: &Value, key: &str| v.get(key).is_some_and(Value::is_string);
    let mut s = raw.trim_matches(space);
    if s.starts_with("```") {
        s = s.trim_matches('`');
        s = s.strip_prefix("json").unwrap_or(s).trim_matches(space);
    }
    let mut r = match serde_json::from_str::<Ordered>(s) {
        Ok(Ordered(r, _)) => r,
        Err(_) => {
            // A small model dropped the wrapper:
            // '{"op": ...}, {"op": ...}, "say": "..."}'.
            let mut objs = objects(s);
            let acts: Vec<Value> = objs.iter().filter(|o| str_at(o, "op")).cloned().collect();
            if !acts.is_empty() {
                let say = SAY
                    .captures_iter(s)
                    .last()
                    .and_then(|m| serde_json::from_str::<String>(&m[1]).ok())
                    .unwrap_or_default();
                return Ok(json!({"actions": acts, "say": say}));
            }
            if objs.len() != 1 {
                return Err("it is not JSON".into());
            }
            objs.remove(0) // one object with words around it
        }
    };
    if let Some(list) = r.get("done").and_then(Value::as_array) {
        // A list answer: five file names came back as invalid.
        let joined = list.iter().map(py_str).collect::<Vec<_>>().join(", ");
        r["done"] = json!(joined);
    }
    if r.as_object().is_some_and(|o| o.len() == 1) && str_at(&r, "say") {
        // "The map window has been closed." after quitting.
        r = json!({"done": r["say"]});
    }
    if r["look"].as_str().is_some_and(|look| !look.is_empty()) && r.get("plan").is_none() {
        r = json!({"plan": [r], "say": ""}); // a look step sent on its own
    }
    if str_at(&r, "done") {
        return Ok(r);
    }
    let step = |x: &Value| {
        x.is_object() && (str_at(x, "op") || x["look"].as_str().is_some_and(|l| !l.is_empty()))
    };
    if let Some(steps) = r.get("plan").and_then(Value::as_array)
        && (1..=MAX_PLAN).contains(&steps.len())
        && steps.iter().all(step)
    {
        let say = r["say"].as_str().unwrap_or_default();
        return Ok(json!({"plan": steps, "say": say}));
    }
    if str_at(&r, "op") && r.get("actions").is_none() {
        // One bare action, a common small-model reply.
        return Ok(json!({"actions": [r], "say": ""}));
    }
    if let Some(acts) = r.get("actions").and_then(Value::as_array)
        && !acts.is_empty()
        && r.get("say").is_none_or(Value::is_string)
        && acts.iter().all(|a| a.is_object() && str_at(a, "op"))
    {
        return Ok(r);
    }
    Err(format!(
        r#"expected {{"plan": [steps], "say": "..."}}, {{"actions": [1 to 6 action objects], "say": "..."}} or {{"done": "..."}}, for example {EXAMPLE}"#
    ))
}

/// The arguments each action takes (Python's `_ARGS`); `None` for an
/// action the model made up.
fn wanted(op: &str) -> Option<&'static [&'static str]> {
    Some(match op {
        "list_apps" | "list_shortcuts" | "trash_files" | "mail_draft" => &[],
        "open_app" | "menu" | "quit_app" | "hide_app" | "read" => &["app"],
        "open_folder" | "open_file" | "read_file" | "list_files" => &["path"],
        "new_folder" => &["parent", "name"],
        "move_files" => &["to"],
        "save_text" => &["path", "text"],
        "new_document" | "copy_text" => &["text"],
        "open_url" => &["url"],
        "run_shortcut" | "zip_files" => &["name"],
        "find_files" => &["query"],
        "rename_file" | "copy_file" => &["path", "name"],
        "click" => &["app", "ref"],
        "click_point" => &["app", "x", "y"],
        "type_text" | "paste" => &["app", "ref", "text"],
        "press_key" => &["app", "key"],
        "scroll" => &["app", "direction"],
        "fill_form" => &["fields"],
        _ => return None,
    })
}

/// Whether the model may send this action.
pub fn known(op: &str) -> bool {
    wanted(op).is_some()
}

/// Python's `_args`: the worker arguments of a model action, or `None`
/// when they are malformed (or the action is not one of ours).
pub fn args(op: &str, action: &Value) -> Option<Map<String, Value>> {
    let mut out = Map::new();
    for &key in wanted(op)? {
        let given = action.get(key);
        let value = match (key, given) {
            ("x" | "y", Some(n)) if n.is_number() => n.clone(),
            // A whole number for a ref is its text.
            ("ref", Some(n)) if n.is_i64() || n.is_u64() => json!(n.to_string()),
            ("x" | "y", _) => return None,
            (_, Some(Value::String(s))) if !s.is_empty() => json!(s),
            _ => return None,
        };
        out.insert(key.to_owned(), value);
    }
    // shortcut: Python's str.isdigit() also takes digits of other scripts;
    // the engine's refs are ASCII numbers.
    let digits = |v: &Value| {
        v.as_str()
            .is_some_and(|s| s.bytes().all(|b| b.is_ascii_digit()))
    };
    if out.get("ref").is_some_and(|r| !digits(r)) {
        return None;
    }
    let direction = out.get("direction").and_then(Value::as_str);
    if direction.is_some_and(|d| !["up", "down", "left", "right"].contains(&d)) {
        return None;
    }
    if op == "type_text" && action["replace"] == true {
        out.insert("replace".into(), json!(true));
    }
    if op == "click" && action["count"].as_f64() == Some(2.0) {
        out.insert("count".into(), json!(2));
    }
    Some(out)
}

/// Days since 1970-01-01 of a date, and back (proleptic Gregorian).
pub(super) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

pub(super) fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

pub const MONTHS: [&str; 12] = [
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

/// Python's `today_note`: today and the next two weeks by weekday. Small
/// models got "this Friday" wrong by a day or two.
pub fn today_note(year: i64, month: i64, day: i64) -> String {
    const DAYS: [&str; 7] = [
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
    ];
    let today = days_from_civil(year, month, day);
    // 1970-01-01 was a Thursday.
    let weekday = |n: i64| DAYS[n.rem_euclid(7) as usize];
    let name = |m: i64| MONTHS[(m - 1) as usize];
    let ahead: Vec<String> = (1..15)
        .map(|n| {
            let (y, m, d) = civil_from_days(today + n);
            let other_year = if y == year {
                String::new()
            } else {
                format!(", {y}")
            };
            format!("{} {} {d}{other_year}", weekday(today + n), name(m))
        })
        .collect();
    format!(
        "Today is {}, {} {day:02}, {year:04}. Coming days: tomorrow {}.",
        weekday(today),
        name(month),
        ahead.join("; ")
    )
}

/// Python's `_window_title`: the title of the window a read shows; "" when
/// it shows none. The title is on the "Window" line, or, in the engine's
/// newer reads, on the window's own row.
pub fn window_title(text: &str) -> String {
    static TITLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?m)^(?:Window(?: \d+)?: ("(?:[^"\\]|\\.)*"|.*?), App: |[\s\x1c-\x1f]*\d+ [a-z ]*\bwindow ([^\n]+?)(?:, (?:Actions|Document|Help|Value): |$))"#,
        )
        .unwrap()
    });
    let Some(found) = TITLE.captures(text) else {
        return String::new();
    };
    let group = found
        .get(1)
        .filter(|m| !m.is_empty())
        .or_else(|| found.get(2))
        .map_or("", |m| m.as_str());
    let title = group.trim_matches(space);
    match serde_json::from_str::<String>(title) {
        Ok(quoted) if title.starts_with('"') => quoted,
        _ => title.to_owned(),
    }
}

/// Python's `_plain`: a control's name as a person says it. A file row's
/// "Value: a.pdf" is "a.pdf".
pub fn plain(name: &str) -> String {
    let name = name.trim_matches(space);
    name.strip_prefix("Value: ")
        .unwrap_or(name)
        .trim_matches(space)
        .trim_matches('"')
        .trim_matches(space)
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Value {
        serde_json::from_str(include_str!("../../tests/fixtures/desktop-parity.json")).unwrap()
    }

    fn cases(name: &str, at_least: usize) -> Vec<Value> {
        let cases = fixture()[name].as_array().unwrap().clone();
        assert!(cases.len() >= at_least, "{name}: {}", cases.len());
        cases
    }

    #[test]
    fn replies_are_read_as_python_reads_them() {
        for case in cases("parse", 40) {
            let (reply, wrong) = match parse(case[0].as_str().unwrap()) {
                Ok(reply) => (reply, String::new()),
                Err(wrong) => (Value::Null, wrong),
            };
            assert_eq!(
                json!([reply, wrong]),
                json!([case[1], case[2]]),
                "{}",
                case[0]
            );
        }
    }

    /// Python raises on an invalid escape in a wrapper-less reply's say;
    /// here the actions are kept and the say is empty.
    #[test]
    fn a_form_keeps_the_order_its_fields_were_written_in() {
        let form = r#"{"op": "fill_form", "fields": {"Where to?": "Paris", "From": "Toronto", "Date": "x"}}"#;
        for raw in [
            format!(r#"{{"actions": [{form}], "say": ""}}"#),
            format!("{form}, {form}"),
        ] {
            let reply = parse(&raw).unwrap();
            let action = &reply["actions"][0];
            assert_eq!(
                action[FIELDS_ORDER],
                json!(["Where to?", "From", "Date"]),
                "{raw}"
            );
            assert_eq!(action["fields"]["From"], "Toronto");
        }
        // Other replies are read as before.
        assert_eq!(parse(r#"{"done": "ok"}"#).unwrap(), json!({"done": "ok"}));
        assert_eq!(
            parse(r#"{"op": "read", "fields": 3, "n": [1.5, -2, null, true]}"#).unwrap()["actions"]
                [0],
            json!({"op": "read", "fields": 3, "n": [1.5, -2, null, true]})
        );
    }

    #[test]
    fn a_say_that_is_no_json_string_is_dropped() {
        let reply = parse(r#"{"op": "read", "app": "a"} "say": "bad \x""#).unwrap();
        assert_eq!(
            reply,
            json!({"actions": [{"op": "read", "app": "a"}], "say": ""})
        );
    }

    #[test]
    fn action_arguments_match_python() {
        for case in cases("args", 40) {
            let got = args(case[0].as_str().unwrap(), &case[1]);
            assert_eq!(got.map_or(Value::Null, Value::Object), case[2], "{case}");
        }
        assert!(known("fill_form") && !known("run_code"));
        assert_eq!(args("run_code", &json!({})), None);
    }

    #[test]
    fn the_date_note_matches_python() {
        for case in cases("today_note", 8) {
            let ymd = |i: usize| case[0][i].as_i64().unwrap();
            assert_eq!(today_note(ymd(0), ymd(1), ymd(2)), case[1], "{case}");
        }
    }

    #[test]
    fn window_titles_and_plain_names_match_python() {
        for case in cases("window_title", 10) {
            assert_eq!(window_title(case[0].as_str().unwrap()), case[1], "{case}");
        }
        for case in cases("plain", 8) {
            assert_eq!(plain(case[0].as_str().unwrap()), case[1], "{case}");
        }
    }

    #[test]
    fn a_reply_cannot_write_the_order_itself() {
        // The same key written as JSON can: "email" would go unnoticed.
        let own = r#""fields\u0000order": ["name", "name"]"#;
        let fields = r#""fields": {"name": "Dana", "email": "d@x.org"}"#;
        for action in [
            format!(r#"{{"op": "fill_form", {fields}, {own}}}"#),
            format!(r#"{{"op": "fill_form", {own}, {fields}}}"#),
            format!(r#"{{"op": "fill_form", {own}}}"#),
            r#"{"op": "fill_form", "fields": {"name": "Dana", "fields\u0000order": "x"}}"#.into(),
        ] {
            for reply in [format!(r#"{{"actions": [{action}]}}"#), action.clone()] {
                assert!(parse(&reply).is_err(), "{reply}");
            }
        }
        // A label written twice is one field, in its first place.
        let twice =
            r#"{"actions": [{"op": "fill_form", "fields": {"b": "1", "a": "2", "b": "3"}}]}"#;
        let action = &parse(twice).unwrap()["actions"][0];
        assert_eq!(action[FIELDS_ORDER], json!(["b", "a"]));
        assert_eq!(action["fields"], json!({"a": "2", "b": "3"}));
    }
}
