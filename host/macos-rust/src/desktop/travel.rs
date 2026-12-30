// Google's flight and hotel pages take a request in plain words in their
// address (`?q=flight from Toronto to Paris on 2027-01-10`). So when the
// model opens one of them, the places and days the user named go into it and
// the results show, without the page's form. Nothing else the user said goes
// to Google. Not in the Python prototype.
// shortcut: English only, and places by their capital letter; any other
// request opens the page as the model wrote it, with its form.

use std::sync::LazyLock;

use regex::Regex;
use reqwest::Url;

use super::reply::{civil_from_days, days_from_civil};

type Date = (i64, i64, i64);

const MONTH: &str = "jan(?:uary)?|feb(?:ruary)?|mar(?:ch)?|apr(?:il)?|may|june?|july?|aug(?:ust)?|sept?(?:ember)?|oct(?:ober)?|nov(?:ember)?|dec(?:ember)?";
const WEEKDAY: &str = "mon(?:day)?|tue(?:s(?:day)?)?|wed(?:nesday)?|thu(?:rs(?:day)?)?|fri(?:day)?|sat(?:urday)?|sunday"; // "Sun Valley" is a place
const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
/// Day 0, 1 January 1970, was a Thursday.
const WEEKDAYS: [&str; 7] = ["thu", "fri", "sat", "sun", "mon", "tue", "wed"];
const ORDINALS: [&str; 20] = [
    "first",
    "second",
    "third",
    "fourth",
    "fifth",
    "sixth",
    "seventh",
    "eighth",
    "ninth",
    "tenth",
    "eleventh",
    "twelfth",
    "thirteenth",
    "fourteenth",
    "fifteenth",
    "sixteenth",
    "seventeenth",
    "eighteenth",
    "nineteenth",
    "twentieth",
];

fn re(pattern: &str) -> Regex {
    Regex::new(&format!("(?i){pattern}")).unwrap()
}

/// To the end of the sentence. The dots of "St. John's", "D.C." and "Jan. 5"
/// end none.
const REST: &str = r"(?:\b(?:st|mt|ft|[a-z])\.|\b(?:jan|feb|mar|apr|may|jun|jul|aug|sept?|oct|nov|dec|mon|tues?|wed|thu|thurs|fri|sat|sun)\.\s*(?-i:[a-z0-9])|[^.?!\n)])*";

static FLIGHT: LazyLock<Regex> = LazyLock::new(|| re(r"\bflights?\b"));
static WAY: LazyLock<Regex> = LazyLock::new(|| re(r"\b(?:from|to)\s+\w"));
static HOTEL: LazyLock<Regex> = LazyLock::new(|| re(r"\bhotels?\b"));
static AT: LazyLock<Regex> = LazyLock::new(|| re(r"\b(?:in|near|at)\s+\w"));
static SENTENCE: LazyLock<Regex> = LazyLock::new(|| re(&format!("^{REST}")));
static DAY: LazyLock<Regex> = LazyLock::new(|| re(&day()));
/// What follows the cities: when, or another thought.
static AFTER: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"[,;]|\b(?:leaving|departing|arriving|going|returning|coming|on|for|this|next|in|and|return|between|starting|before|after|by|around|about|with|at|near|where|then|I)\b|{}",
        day()
    ))
});
/// A time that is left over once the days are taken out: "Jan 23", "1/15",
/// "in May", "next week", or any "tenth". Then the search is not clear.
static LEFT: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"\b(?:{MONTH}|{WEEKDAY}|sun)\b|\d(?:st|nd|rd|th)\b|\b\d{{1,4}}[/-]\d{{1,2}}\b|\b{}\b|\b(?:days?|nights?|weeks?|weekends?|months?|years?|spring|summer|autumn|fall|winter|holidays?|christmas|easter|thanksgiving|birthday)\b",
        ordinal()
    ))
});

/// A name: capital letters, and the small words inside ("Rio de Janeiro").
fn place() -> String {
    let word = r"(?-i:(?:St|Mt|Ft)\.|(?:[A-Z]\.)+|[A-ZÀ-ÖØ-Þ][\w'’-]*)";
    format!(r"(?:the\s+)?{word}(?:\s+(?:(?:of|de|la|del|da|do|di|du)\s+)*{word})*")
}

/// Whether "the 15th" between `before` and `after` is a day: only right
/// after the cities, a word of travel or another day, and in front of the
/// words below. "Take the first" is a flight.
fn alone(before: &str, after: &str) -> bool {
    static BEFORE: LazyLock<Regex> = LazyLock::new(|| {
        let cities = format!(r"\b(?:from|to)\s+{}", place());
        let travel = r"\b(?:leaving|departing|arriving|returning|back)";
        re(&format!(
            r"(?:(?:^\W*(?:(?:and|what about|how about)\s+)?|(?:{cities}|{travel}|\b(?:go|going|leave|fly|flying|return|coming|travel))[,.]?\s+)(?:on|for|from)|{cities}|{travel})\s+the\s+$|(?:\b(?:{MONTH})|\d(?:st|nd|rd|th)?|\b{})\s+(?:and|or|to|through|until|till)\s+(?:on\s+)?(?:the\s+)?$",
            ordinal()
        ))
    });
    static AFTER: LazyLock<Regex> = LazyLock::new(|| {
        re(&format!(
            r"^\s*(?:$|[,.;:!?)]|(?:and|or|to|through|until|till|from|for|please|if|with|at|then|instead)\b|in the (?:morning|afternoon|evening)\b|(?:return|returning|back|coming|leaving)\s+(?:back\s+)?(?:on|the|next|to|{MONTH}|{WEEKDAY})\b|one[ -]way\s*(?:$|[,.;:!?)]|please\b))"
        ))
    });
    BEFORE.is_match(before) && AFTER.is_match(after)
}

fn day() -> String {
    let number = r"(\d{1,2})(?:st|nd|rd|th)?";
    let year = r"(?:,?\s+(20\d\d))?";
    // "Friday, January 8" and "next Friday the 8th" are one day.
    let named = format!(r"(?:(?:(?:next|this)\s+)?(?:{WEEKDAY})\.?,?\s+)?");
    format!(
        r"\b(?:(day after tomorrow|tomorrow|today|tonight)|{named}(?:({MONTH})\.?\s+(?:the\s+)?{number}{year}|(?:the\s+)?{number}\s+(?:of\s+)?({MONTH}){year}|the\s+(\d{{1,2}})(?:st|nd|rd|th))|(?:(next)\s+)?({WEEKDAY}))\b"
    )
}

/// A spoken day of the month: "tenth", "twenty-first".
fn ordinal() -> String {
    format!(
        "(?:(?:twenty|thirty)[ -])?(?:{}|thirtieth)",
        ORDINALS.join("|")
    )
}

/// "January fifteenth" as "January 15th": Google takes no spoken ordinals.
/// Any other "first" stays a word.
fn figures(text: &str) -> String {
    static ORDINAL: LazyLock<Regex> = LazyLock::new(|| {
        let one = ORDINALS.join("|");
        re(&format!(r"\b(?:(twenty|thirty)[ -])?({one}|thirtieth)\b"))
    });
    static MONTH_BEFORE: LazyLock<Regex> =
        LazyLock::new(|| re(&format!(r"\b(?:{MONTH})\.?\s+(?:the\s+)?$")));
    static MONTH_AFTER: LazyLock<Regex> =
        LazyLock::new(|| re(&format!(r"^\s+(?:of\s+)?(?:{MONTH})\b")));
    ORDINAL
        .replace_all(text, |m: &regex::Captures| {
            let all = m.get(0).unwrap();
            let (before, after) = (&text[..all.start()], &text[all.end()..]);
            let word = m[2].to_lowercase();
            let n = ORDINALS
                .iter()
                .position(|o| *o == word)
                .map_or(30, |i| i as i64 + 1);
            let tens = match m.get(1).map(|t| t.as_str().to_lowercase()).as_deref() {
                Some("twenty") => 20,
                Some(_) => 30,
                None => 0,
            };
            let n = tens + n;
            let day = MONTH_BEFORE.is_match(before)
                || MONTH_AFTER.is_match(after)
                || alone(before, after);
            if !day {
                return all.as_str().to_owned();
            }
            let end = match (n / 10, n % 10) {
                (0 | 2 | 3, 1) => "st",
                (0 | 2, 2) => "nd",
                (0 | 2, 3) => "rd",
                _ => "th",
            };
            format!("{n}{end}")
        })
        .into_owned()
}

/// The days a text names, each with where it stands, counted from 1 January
/// 1970. Each is the first one after the day named before it, or after
/// today; "next Friday" is not one of this week, as Google reads it.
fn days(text: &str, today: Date) -> Vec<(usize, usize, i64)> {
    let now = days_from_civil(today.0, today.1, today.2);
    let real = |y, m, d| {
        let n = days_from_civil(y, m, d);
        (civil_from_days(n) == (y, m, d)).then_some(n) // no "February 30"
    };
    static SECOND: LazyLock<Regex> =
        LazyLock::new(|| re(r"^\s*(?:-|–|to|and|through|until|till)\s*(\d{1,2})(?:st|nd|rd|th)\b"));
    let mut out: Vec<(usize, usize, i64)> = Vec::new();
    for m in DAY.captures_iter(text) {
        let part = |i: usize| m.get(i).map(|g| g.as_str().to_lowercase());
        let all = m.get(0).unwrap();
        let before = out.last().map_or(now, |d| d.2.max(now));
        let n = if let Some(word) = part(1) {
            Some(match word.as_str() {
                "tomorrow" => now + 1,
                "day after tomorrow" => now + 2,
                _ => now,
            })
        } else if let Some(weekday) = part(10) {
            let wanted = WEEKDAYS
                .iter()
                .position(|w| weekday.starts_with(w))
                .unwrap() as i64;
            if let Some(last) = out.last_mut().filter(|d| (d.2 - wanted).rem_euclid(7) == 0) {
                // "January 8, a Friday"
                let gap = text[last.1..all.start()].trim_matches([' ', ',', '(']);
                if gap.is_empty() || gap.eq_ignore_ascii_case("a") {
                    last.1 = all.end();
                    continue;
                }
            }
            let n = before + (wanted - before - 1).rem_euclid(7) + 1;
            // Weeks start on Monday.
            let week = |n: i64| (n + 3).div_euclid(7);
            let this_week = week(n) == week(now);
            Some(if part(9).is_some() && this_week {
                n + 7
            } else {
                n
            })
        } else if let Some(only) = part(8) {
            let only: i64 = only.parse().unwrap();
            (before + 1..before + 63)
                .find(|n| civil_from_days(*n).2 == only)
                .filter(|_| {
                    // "Friday the 8th" needs nothing in front of it.
                    let named = !all.as_str().to_lowercase().starts_with("the");
                    let before = if named {
                        "on the "
                    } else {
                        &text[..m.get(8).unwrap().start()]
                    };
                    alone(before, &text[all.end()..])
                })
        } else {
            let (month, number, year) = if part(2).is_some() {
                (part(2), part(3), part(4))
            } else {
                (part(6), part(5), part(7))
            };
            let (month, number) = (month.unwrap(), number.unwrap().parse().unwrap());
            let month = MONTHS.iter().position(|x| month.starts_with(x)).unwrap() as i64 + 1;
            match year {
                Some(year) => real(year.parse().unwrap(), month, number),
                None => (today.0..today.0 + 3)
                    .filter_map(|y| real(y, month, number))
                    .find(|n| *n >= before),
            }
        };
        let Some(n) = n else { continue };
        out.push((all.start(), all.end(), n));
        // "January 5th and 10th"
        if let Some(m) = SECOND
            .captures(&text[all.end()..])
            .filter(|_| part(10).is_none())
        {
            let number: i64 = m[1].parse().unwrap();
            if let Some(n) = (n + 1..n + 63).find(|n| civil_from_days(*n).2 == number) {
                out.push((all.end(), all.end() + m[0].len(), n));
            }
        }
    }
    out
}

static ONE_WAY: LazyLock<Regex> = LazyLock::new(|| re(r"\bone[ -]way\b"));

/// Where a request speaks of the way back; "a return flight" does not.
fn back(text: &str) -> bool {
    static BACK: LazyLock<Regex> = LazyLock::new(|| re(r"\b(?:return(?:ing)?|back)\b"));
    static TICKET: LazyLock<Regex> = LazyLock::new(|| re(r"^\s+(?:flight|ticket|trip)s?\b"));
    BACK.find_iter(text)
        .any(|m| !TICKET.is_match(&text[m.end()..]))
}

/// The places alone, behind `kind` ("flight"): "flight from Toronto to
/// Paris". `None` when anything but names stands there, or when a place
/// further on would be lost: "from Toronto on Friday to Paris", "to London,
/// Ontario".
fn places(ask: &str, kind: &Regex, start: &Regex) -> Option<String> {
    static NAMES: LazyLock<Regex> = LazyLock::new(|| {
        let place = place();
        re(&format!(
            r"^(from|to|in|near|at)\s+{place}(?:\s+(from|to)\s+{place})?$"
        ))
    });
    static MORE: LazyLock<Regex> = LazyLock::new(|| re(r"^,\s*(?-i:[A-HJ-ZÀ-ÖØ-Þ]|I\w)"));
    static OTHER_END: LazyLock<Regex> =
        LazyLock::new(|| re(&format!(r"\b(?:from|to)\s+{}", place())));
    let start = start.find(ask)?;
    let end = AFTER
        .find_at(ask, start.end())
        .map_or(ask.len(), |m| m.start());
    let names = ask[start.start()..end].trim();
    // "to Paris from" January 5 to January 10.
    let names = names.strip_suffix(" from").unwrap_or(names);
    let found = NAMES.captures(names)?;
    let both = found.get(2);
    // "to Paris to Rome"
    if both.is_some_and(|other| other.as_str().eq_ignore_ascii_case(&found[1])) {
        return None;
    }
    let rest = DAY.replace_all(&ask[end..], "");
    if MORE.is_match(&rest) || both.is_none() && OTHER_END.is_match(&rest) {
        return None;
    }
    Some(format!("{} {names}", kind.find(ask)?.as_str()))
}

/// Whether `said`, without its days, names a time.
fn timed(said: &str) -> bool {
    static CLASS: LazyLock<Regex> = LazyLock::new(|| re(r"\bfirst[ -](?:class|time)\b"));
    LEFT.is_match(&CLASS.replace_all(said, ""))
}

/// No day is named, and no other time: Google picks one and shows it.
fn undated(said: &str) -> bool {
    static WHEN: LazyLock<Regex> = LazyLock::new(|| {
        re(
            r"\b(?:leaving|departing|returning|coming|next|this|between|starting|before|after|around)\b",
        )
    });
    let said = figures(said);
    !DAY.is_match(&said) && !timed(&said) && !WHEN.is_match(&said)
}

/// The cities of `ask` with the days of `said` as dates: Google takes no two
/// weekdays, and "I want to go tomorrow and return on January fifteenth" is a
/// sentence of its own. Half a trip understood would be a wrong search:
/// `None` then, and with more than two days.
fn flights(ask: &str, said: &str, one_way: bool, today: Date) -> Option<String> {
    static OR: LazyLock<Regex> = LazyLock::new(|| re(r"\bor\b"));
    static NOT_ON: LazyLock<Regex> =
        LazyLock::new(|| re(r"\b(?:before|after|by|around|about|not)\s+(?:on\s+)?$"));
    // "January 5 to 10"
    static ON_TO: LazyLock<Regex> =
        LazyLock::new(|| re(r"^\s*(?:-|–|to|and|or|through|until|till)\s*(?:the\s+)?\d{1,2}\b"));
    let (ask, said) = (figures(ask), figures(said));
    let route = places(&ask, &FLIGHT, &WAY)?;
    // In front of the cities, "one way" makes Google lose them.
    let one_way = if one_way { " one way" } else { "" };
    if undated(&said) {
        return Some(format!("{route}{one_way}"));
    }
    let found = days(&said, today);
    let mut left = said.clone();
    for (start, end, _) in found.iter().rev() {
        left.replace_range(*start..*end, " ");
    }
    let mut dates: Vec<i64> = found.iter().map(|d| d.2).collect();
    dates.dedup();
    let unclear = !(1..=2).contains(&dates.len())
        || !dates.is_sorted()
        // The day of the way back comes first, or is the only one.
        || back(&said[..found[0].0])
        || OR.is_match(&said[found[0].1..found[found.len() - 1].0.max(found[0].1)])
        || found.iter().enumerate().any(|(i, (start, end, _))| {
            let next = found.get(i + 1).map_or(said.len(), |d| d.0);
            NOT_ON.is_match(&said[..*start]) || ON_TO.is_match(&said[*end..next])
        })
        || timed(&left)
        // The host could not tell the date.
        || today.0 == 1970;
    if unclear {
        return None;
    }
    let dates: Vec<String> = dates
        .into_iter()
        .map(civil_from_days)
        .map(|(y, m, d)| format!("{y}-{m:02}-{d:02}"))
        .collect();
    Some(format!("{route} on {}{one_way}", dates.join(" through ")))
}

/// The user's words from "flight" on, when they say from or to where, and
/// where they start. "Okay, now can you search for" in front of them shows
/// an empty page.
fn flight(said: &str) -> Option<(usize, &str)> {
    let starts: Vec<usize> = FLIGHT.find_iter(said).map(|m| m.start()).collect();
    starts.iter().enumerate().find_map(|(i, start)| {
        let ask = SENTENCE.find(&said[*start..])?.as_str();
        let way = WAY.find(ask)?.start() + start;
        starts
            .get(i + 1)
            .is_none_or(|next| way < *next)
            .then_some((*start, ask))
    })
}

/// What a follow-up that names only another time says: "And next Friday?".
/// "And in London?" and "And next Friday to Vancouver?" name more.
fn when(said: &str) -> Option<String> {
    static WHEN: LazyLock<Regex> = LazyLock::new(|| {
        let one = format!(
            r"(?:(?:on|in|for|this|next|leaving)\s+)*(?:{}|(?:{MONTH}|week|weekend|month|spring|summer|autumn|fall|winter)\b)",
            day()
        );
        re(&format!(
            r"^\W*(?:(?:and|what about|how about)\s+)?(?<when>{one}(?:\s*(?:,|-|and|or|to|through|until)?\s*{one})*)(?:\s+(?:instead|then|please))?\W*$"
        ))
    });
    Some(WHEN.captures(&figures(said))?["when"].to_owned())
}

/// What to ask Google for when the model opens `url`: the page's address
/// with the search in it, and the search. `None` for any other address, one
/// that holds a search already, and a request whose places or days are not
/// clear.
pub fn search(url: &str, said: &str, today: Date) -> Option<(String, String)> {
    static POLITE: LazyLock<Regex> = LazyLock::new(|| re(r"\s*\b(?:for me|please)\b"));
    let url = Url::parse(url).ok()?;
    let host = url.host_str()?;
    let page = url.path().strip_prefix("/travel/")?;
    if host.strip_prefix("www.").unwrap_or(host) != "google.com"
        || !["flight", "hotel", "search"]
            .iter()
            .any(|p| page.starts_with(p))
        || url.query_pairs().any(|(k, v)| k == "q" && !v.is_empty())
    {
        return None;
    }
    // `respond` adds the request before this one in brackets.
    let (now, earlier) = said.split_once("\n(").unwrap_or((said, ""));
    let hotel = HOTEL
        .find(now)
        .and_then(|m| SENTENCE.find(&now[m.start()..]))
        .map(|m| m.as_str())
        .filter(|ask| AT.is_match(ask));
    let trip = flight(now);
    // The model opened the flights page for hotels too.
    let (ask, page) = if hotel.is_some() && (trip.is_none() || !page.starts_with("flight")) {
        let ask = places(&POLITE.replace_all(hotel?, ""), &HOTEL, &AT).filter(|_| undated(now))?;
        (ask, "search")
    } else {
        let one_way = ONE_WAY.is_match(now);
        let ask = if let Some((start, ask)) = trip {
            // Days in front of the request count when it has none itself.
            let own = &now[start..];
            let own = if days(&figures(own), today).is_empty() {
                now
            } else {
                own
            };
            flights(&POLITE.replace_all(ask, ""), own, one_way, today)
        } else {
            let when = when(now)?;
            let before = places(&POLITE.replace_all(flight(earlier)?.1, ""), &FLIGHT, &WAY)?;
            flights(&format!("{before} {when}"), &when, one_way, today)
        };
        (ask?, "flights")
    };
    let to = format!("https://www.google.com/travel/{page}");
    let to = Url::parse_with_params(&to, [("q", &ask)]).ok()?;
    Some((to.into(), ask))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLIGHTS: &str = "https://www.google.com/travel/flights";
    /// A Wednesday.
    const TODAY: Date = (2026, 12, 30);

    fn asked(url: &str, said: &str) -> Option<String> {
        search(url, said, TODAY).map(|(_, ask)| ask)
    }

    #[test]
    fn a_flight_is_asked_for_with_its_cities_and_its_days_as_dates() {
        for (said, ask) in [
            (
                "Okay, now can you search for a flight from Toronto to Paris?",
                "flight from Toronto to Paris",
            ),
            (
                "Search for flights from Toronto to Paris next Friday.",
                "flights from Toronto to Paris on 2027-01-08",
            ),
            (
                "Flights from Toronto on Friday",
                "Flights from Toronto on 2027-01-01",
            ),
            // The days in a sentence of their own.
            (
                "Can you look for flights from Toronto to Paris for me? I want to go tomorrow and return on January fifteenth.",
                "flights from Toronto to Paris on 2026-12-31 through 2027-01-15",
            ),
            (
                "Find a flight to New York on the 3rd of March. Back on the twenty-first.",
                "flight to New York on 2027-03-03 through 2027-03-21",
            ),
            (
                "flights from Rome to Oslo leaving next Friday and coming back on Sunday",
                "flights from Rome to Oslo on 2027-01-08 through 2027-01-10",
            ),
            (
                "search Google Flights for a flight from Tokyo to Rome leaving Jan 23 coming back January 28, thanks.",
                "flight from Tokyo to Rome on 2027-01-23 through 2027-01-28",
            ),
            (
                "flights from Rome to Oslo on Fri, back Sept. 3rd",
                "flights from Rome to Oslo on 2027-01-01 through 2027-09-03",
            ),
            (
                "flights to the Bahamas from Toronto the 15th",
                "flights to the Bahamas from Toronto on 2027-01-15",
            ),
            (
                "flights from Rome to Oslo on March 3, 2028",
                "flights from Rome to Oslo on 2028-03-03",
            ),
            (
                "A one-way flight from Toronto to Paris on Saturday please",
                "flight from Toronto to Paris on 2027-01-02 one way",
            ),
            (
                "a first class flight from Rome to Oslo on January 5",
                "flight from Rome to Oslo on 2027-01-05",
            ),
            (
                "flights from Toronto to St. John's on January 5",
                "flights from Toronto to St. John's on 2027-01-05",
            ),
        ] {
            assert_eq!(asked(FLIGHTS, said).as_deref(), Some(ask), "{said}");
        }
    }

    #[test]
    fn days_are_told_from_other_words() {
        for (said, ask) in [
            // An ordinal that is no day.
            (
                "the first flight from Toronto to Paris on January 5",
                "flight from Toronto to Paris on 2027-01-05",
            ),
            (
                "take the second flight from Toronto to Paris on January 5",
                "flight from Toronto to Paris on 2027-01-05",
            ),
            (
                "flight from Toronto to Paris on January 5 for the first time",
                "flight from Toronto to Paris on 2027-01-05",
            ),
            (
                "the first-class flight from Rome to Oslo on the first",
                "flight from Rome to Oslo on 2027-01-01",
            ),
            (
                "flights from Rome to Oslo on January 5, first class",
                "flights from Rome to Oslo on 2027-01-05",
            ),
            (
                "flights from Rome to Oslo on the 5th, return on the tenth",
                "flights from Rome to Oslo on 2027-01-05 through 2027-01-10",
            ),
            (
                "flights from Rome to Oslo for the fifteenth",
                "flights from Rome to Oslo on 2027-01-15",
            ),
            (
                "flights from Rome to Oslo arriving the tenth",
                "flights from Rome to Oslo on 2027-01-10",
            ),
            // A second day without its month, and one with it.
            (
                "flights from Rome to Oslo on 21 January and twenty-second",
                "flights from Rome to Oslo on 2027-01-21 through 2027-01-22",
            ),
            (
                "flights from Rome to Oslo on 5 January to 8 January",
                "flights from Rome to Oslo on 2027-01-05 through 2027-01-08",
            ),
            (
                "flights from Rome to Oslo on January fifth and tenth",
                "flights from Rome to Oslo on 2027-01-05 through 2027-01-10",
            ),
            (
                "flights from Rome to Oslo on the fifteenth and sixteenth",
                "flights from Rome to Oslo on 2027-01-15 through 2027-01-16",
            ),
            (
                "flights from Rome to Oslo January 28th to 3rd",
                "flights from Rome to Oslo on 2027-01-28 through 2027-02-03",
            ),
            // The dot of a short month ends no sentence.
            (
                "flight on Jan. 5 from Toronto to Paris",
                "flight from Toronto to Paris on 2027-01-05",
            ),
            // The day after one said before it.
            (
                "flight from Toronto to Paris on January 20 returning next Friday",
                "flight from Toronto to Paris on 2027-01-20 through 2027-01-22",
            ),
            (
                "flight from Toronto to Paris on Friday, back next Sunday",
                "flight from Toronto to Paris on 2027-01-01 through 2027-01-10",
            ),
            (
                "flight from Rome to Oslo leaving December 20 and returning January 5",
                "flight from Rome to Oslo on 2027-12-20 through 2028-01-05",
            ),
            // What else is said after a bare day.
            (
                "flight from Toronto to Paris on the first at 3pm",
                "flight from Toronto to Paris on 2027-01-01",
            ),
            (
                "flight from Toronto to Paris on the first in the morning",
                "flight from Toronto to Paris on 2027-01-01",
            ),
            (
                "flight from Toronto to Paris on the first for two people",
                "flight from Toronto to Paris on 2027-01-01",
            ),
            (
                "flight from Toronto to Paris on the first with a meal",
                "flight from Toronto to Paris on 2027-01-01",
            ),
            // One day said twice.
            (
                "flight from Rome to Oslo on Friday, January 8",
                "flight from Rome to Oslo on 2027-01-08",
            ),
            (
                "flight from Rome to Oslo next Friday the 8th",
                "flight from Rome to Oslo on 2027-01-08",
            ),
            (
                "flight from Rome to Oslo on January 8, a Friday",
                "flight from Rome to Oslo on 2027-01-08",
            ),
            (
                "flight to Paris from January 5 to January 10",
                "flight to Paris on 2027-01-05 through 2027-01-10",
            ),
            // Days in front of the request are of something else, unless it has none.
            (
                "I meet Dana tomorrow. Find a flight from Rome to Oslo on Friday",
                "flight from Rome to Oslo on 2027-01-01",
            ),
            (
                "I want to go tomorrow. Find a flight from Rome to Oslo",
                "flight from Rome to Oslo on 2026-12-31",
            ),
            (
                "a return flight from Rome to Oslo on January 5",
                "flight from Rome to Oslo on 2027-01-05",
            ),
        ] {
            assert_eq!(asked(FLIGHTS, said).as_deref(), Some(ask), "{said}");
        }
    }

    #[test]
    fn days_that_are_not_clear_open_the_form() {
        for said in [
            "Find me a cheap flight to Vancouver in March.",
            "the first return flight from Toronto to Paris",
            "the first one-way flight from Toronto to Paris",
            "find a flight that is the first to Paris",
            "flights from Rome to Oslo on the first returning flight",
            "on the first returning flight from Toronto to Paris",
            "flights from Rome to Oslo on January 5, tenth",
            "flights from Rome to Oslo on January 5 then tenth",
            "flights from Rome to Oslo on January fifth and also the tenth",
            "flights from Rome to Oslo on January 5th or 6th",
            "flights from Rome to Oslo on Jan. 5 or Jan. 6",
            "flights from Rome to Oslo in Jan. Show me the cheapest",
            "flights from Rome to Oslo in January",
            "flights from Rome to Oslo on February 30",
            "flights from Rome to Oslo on January 10, back on 1/15",
            "flights from Rome to Oslo on Friday or Saturday",
            "flights from Rome to Oslo, returning January 5",
            "flights from Rome to Oslo on January 5, 6th or January 9 and January 12",
            "flights from Rome to Oslo, back on January 20, leaving next Friday",
            "flights from Rome to Oslo on January 5 to 10",
            "flights from Rome to Oslo January 5-10",
            "flights from Rome to Oslo after January 5",
            "flights from Boise to Sun Valley on January 5",
            "flights from Rome to Oslo on January 5, back in two weeks",
            "flights from Rome to Oslo around Easter",
            "flights from Rome to Oslo next week",
            // The first of the results, not of the month.
            "find a flight from Toronto to Paris, take the first",
            "Find a flight from Toronto to Paris. Take the first.",
            "find a flight from Toronto to Paris and click on the fifth",
            "find a flight from Toronto to Paris, the second",
            "flight from Toronto to Paris, book the tenth",
        ] {
            assert_eq!(asked(FLIGHTS, said), None, "{said}");
        }
        let unknown = search(FLIGHTS, "flights from Rome to Oslo tomorrow", (1970, 1, 1));
        assert_eq!(unknown, None);
    }

    #[test]
    fn only_places_and_days_are_sent() {
        for (said, ask) in [
            (
                "Find a flight from Toronto to Paris and text the price to Dana",
                Some("flight from Toronto to Paris"),
            ),
            (
                "Find a flight from Toronto to Paris for my mom's chemo on Friday or Saturday",
                None,
            ),
            (
                "Book a hotel in Paris near the clinic where I get my IVF treatment",
                Some("hotel in Paris"),
            ),
            (
                "Find a flight from Toronto to Paris on January 5 and text the price to Dana",
                Some("flight from Toronto to Paris on 2027-01-05"),
            ),
            (
                "a flight from Toronto to Paris with my sick mom on January 5",
                Some("flight from Toronto to Paris on 2027-01-05"),
            ),
            (
                "a flight from Toronto to Rio de Janeiro for my mom's chemo",
                Some("flight from Toronto to Rio de Janeiro"),
            ),
            ("Find hotels in Montreal please", Some("hotels in Montreal")),
            // Nothing but a place may stand where the place is.
            (
                "a flight from Toronto to Paris to see my oncologist on January 5",
                None,
            ),
            (
                "a flight from Toronto to Paris hiding from my husband on January 5",
                None,
            ),
            (
                "a flight from Toronto to my divorce lawyer on January 5",
                None,
            ),
            ("a flight to see my oncologist in Paris on January 5", None),
            ("a flight from Toronto to Dana's wedding on January 5", None),
            ("a hotel near the clinic where I get my IVF treatment", None),
            ("a hotel in the town of my rehab", None),
            (
                "a flight and text the price to Dana to New York on January 5",
                None,
            ),
            // A place that would be lost.
            ("a flight from Toronto on January 5 to Paris", None),
            (
                "a flight from Toronto to London, Ontario on January 5",
                None,
            ),
            ("a flight from Washington, D.C. to Paris on January 5", None),
            ("a flight from Toronto to Paris to Rome on January 5", None),
            // Hotels take no days here.
            ("a hotel in Paris on January 5", None),
            ("a hotel in Paris for the weekend", None),
            // The hotel is not what the flights page was opened for.
            (
                "a flight from Toronto to Paris next week and a hotel in Paris",
                None,
            ),
        ] {
            assert_eq!(asked(FLIGHTS, said).as_deref(), ask, "{said}");
        }
    }

    #[test]
    fn a_follow_up_with_another_day_keeps_the_cities() {
        let after = |now: &str| {
            asked(
                FLIGHTS,
                &format!(
                    "{now}\n(The request before this one, done on the Mac: search for a flight from Toronto to Paris tomorrow)"
                ),
            )
        };
        assert_eq!(
            after("And next Friday?").as_deref(),
            Some("flight from Toronto to Paris on 2027-01-08")
        );
        // Another place, or only the way back: the page's form is for these.
        assert_eq!(
            after("And on the fifteenth?").as_deref(),
            Some("flight from Toronto to Paris on 2027-01-15")
        );
        assert_eq!(after("What about in May?"), None);
        assert_eq!(after("How about the second?"), None);
        assert_eq!(after("And to Vancouver?"), None);
        assert_eq!(after("And in London?"), None);
        assert_eq!(after("And in Vancouver?"), None);
        assert_eq!(after("And next Friday to Vancouver?"), None);
        assert_eq!(after("And back on the 20th?"), None);
    }

    #[test]
    fn hotels_have_a_page_of_their_own() {
        let said = "Can you look for hotels in Montreal for me?";
        for url in [
            "https://www.google.com/travel/hotels",
            FLIGHTS,
            "https://google.com/travel/search?hl=en",
        ] {
            let (to, ask) = search(url, said, TODAY).unwrap();
            assert_eq!(ask, "hotels in Montreal");
            assert_eq!(
                to,
                "https://www.google.com/travel/search?q=hotels+in+Montreal"
            );
        }
    }

    #[test]
    fn any_other_address_or_request_is_left_alone() {
        let said = "flights from Rome to Oslo";
        for url in [
            "https://www.google.com/travel/flights?q=mine",
            "https://www.google.com/travel/explore",
            "https://www.google.com/maps",
            "https://www.google.com.evil.example/travel/flights",
            "https://www.kayak.com/flights",
            "not a link",
        ] {
            assert_eq!(asked(url, said), None, "{url}");
        }
        for said in [
            "Open Google Flights",
            "What do flights cost?",
            "flights from",
            "查一下去巴黎的机票",
        ] {
            assert_eq!(asked(FLIGHTS, said), None, "{said}");
        }
    }
}
