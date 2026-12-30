// Google's flight and hotel pages take a request in plain words in their
// address (`?q=flight from Toronto to Paris on 2027-01-10`). So when the
// model opens one of them, the user's own words go into it and the results
// show, without the page's form. Not in the Python prototype.
// shortcut: English only; any other request opens the page as the model
// wrote it, with its form.

use std::sync::LazyLock;

use regex::Regex;
use reqwest::Url;

use super::reply::{civil_from_days, days_from_civil};

type Date = (i64, i64, i64);

const MONTH: &str = "jan(?:uary)?|feb(?:ruary)?|mar(?:ch)?|apr(?:il)?|may|june?|july?|aug(?:ust)?|sept?(?:ember)?|oct(?:ober)?|nov(?:ember)?|dec(?:ember)?";
const WEEKDAY: &str = "mon(?:day)?|tue(?:s(?:day)?)?|wed(?:nesday)?|thu(?:rs(?:day)?)?|fri(?:day)?|sat(?:urday)?|sun(?:day)?";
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

/// To the end of the sentence; the dots of "St. John's" and "D.C." end none.
const REST: &str = r"(?:\b(?:st|mt|ft|[a-z])\.|[^.?!\n)])*";

static FLIGHT: LazyLock<Regex> = LazyLock::new(|| re(r"\bflights?\b"));
static WAY: LazyLock<Regex> = LazyLock::new(|| re(r"\b(?:from|to)\s+\w"));
static HOTEL: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"\bhotels?\b[^.?!\n)]*\b(?:in|near|at)\s+\w{REST}"
    ))
});
static SENTENCE: LazyLock<Regex> = LazyLock::new(|| re(&format!("^{REST}")));
static DAY: LazyLock<Regex> = LazyLock::new(|| re(&day()));
/// What follows the cities: when, or another thought.
static AFTER: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"[,;]|\b(?:leaving|departing|going|returning|coming|on|for|this|next|in|and|return|I)\b|{}",
        day()
    ))
});
static BACK: LazyLock<Regex> = LazyLock::new(|| re(r"\b(?:return(?:ing)?|back)\b"));
/// What is left of a day that was not understood: "Jan 23", "1/15".
static LEFT: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"\b(?:{MONTH})\.?\s+\d|\d(?:st|nd|rd|th)\b|\b\d{{1,4}}[/-]\d{{1,2}}\b|\b(?:{WEEKDAY})\b"
    ))
});

fn day() -> String {
    let number = r"(\d{1,2})(?:st|nd|rd|th)?";
    let year = r"(?:,?\s+(20\d\d))?";
    format!(
        r"\b(?:(day after tomorrow|tomorrow|today|tonight)|(?:(next)\s+)?({WEEKDAY})|({MONTH})\.?\s+(?:the\s+)?{number}{year}|(?:the\s+)?{number}\s+(?:of\s+)?({MONTH}){year}|the\s+(\d{{1,2}})(?:st|nd|rd|th))\b"
    )
}

/// "January fifteenth" as "January 15th": Google takes no spoken ordinals.
fn figures(text: &str) -> String {
    static ORDINAL: LazyLock<Regex> = LazyLock::new(|| {
        let one = ORDINALS.join("|");
        re(&format!(
            r"\b(?:(twenty|thirty)[ -])?({one}|thirtieth)\b(\s+class\b)?"
        ))
    });
    ORDINAL
        .replace_all(text, |m: &regex::Captures| {
            if m.get(3).is_some() {
                return m[0].to_owned(); // "first class"
            }
            let word = m[2].to_lowercase();
            let n = ORDINALS
                .iter()
                .position(|o| *o == word)
                .map_or(30, |i| i + 1);
            let tens = match m.get(1).map(|t| t.as_str().to_lowercase()).as_deref() {
                Some("twenty") => 20,
                Some(_) => 30,
                None => 0,
            };
            format!("{}th", tens + n)
        })
        .into_owned()
}

/// The days a text names, each with where it stands: "next Friday" is the
/// one of next week, as Google reads it, and "Sunday" after another day the
/// one that follows it. Days are counted from 1 January 1970.
fn days(text: &str, today: Date) -> Vec<(usize, usize, i64)> {
    let now = days_from_civil(today.0, today.1, today.2);
    let real = |y, m, d| {
        let n = days_from_civil(y, m, d);
        (civil_from_days(n) == (y, m, d)).then_some(n) // no "February 30"
    };
    let mut out: Vec<(usize, usize, i64)> = Vec::new();
    for m in DAY.captures_iter(text) {
        let part = |i: usize| m.get(i).map(|g| g.as_str().to_lowercase());
        let before = out.last().map(|d| d.2);
        let n = if let Some(word) = part(1) {
            Some(match word.as_str() {
                "tomorrow" => now + 1,
                "day after tomorrow" => now + 2,
                _ => now,
            })
        } else if let Some(weekday) = part(3) {
            let next = part(2).is_some();
            let after = before.filter(|_| !next).map_or(now, |b| b.max(now));
            let wanted = WEEKDAYS
                .iter()
                .position(|w| weekday.starts_with(w))
                .unwrap() as i64;
            let n = after + (wanted - after - 1).rem_euclid(7) + 1;
            // Weeks start on Monday.
            let week = |n: i64| (n + 3).div_euclid(7);
            Some(if next && week(n) == week(now) {
                n + 7
            } else {
                n
            })
        } else if let Some(only) = part(10) {
            let after = before.unwrap_or(now);
            let only: i64 = only.parse().unwrap();
            (after + 1..after + 63).find(|n| civil_from_days(*n).2 == only)
        } else {
            let (month, number, year) = if part(4).is_some() {
                (part(4), part(5), part(6))
            } else {
                (part(8), part(7), part(9))
            };
            let (month, number) = (month.unwrap(), number.unwrap().parse().unwrap());
            let month = MONTHS.iter().position(|x| month.starts_with(x)).unwrap() as i64 + 1;
            match year {
                Some(year) => real(year.parse().unwrap(), month, number),
                None => real(today.0, month, number)
                    .filter(|n| *n >= now)
                    .or_else(|| real(today.0 + 1, month, number)),
            }
        };
        if let Some(n) = n {
            let all = m.get(0).unwrap();
            out.push((all.start(), all.end(), n));
        }
    }
    out
}

/// A flight request up to its cities: "flight from Toronto to Paris".
fn route(ask: &str) -> &str {
    let from = WAY.find(ask).map_or(0, |m| m.end());
    let end = AFTER.find_at(ask, from).map_or(ask.len(), |m| m.start());
    ask[..end].trim()
}

/// `ask` with the days of `said` as dates. Google takes no two weekdays, and
/// "I want to go tomorrow and return on January fifteenth" is a sentence of
/// its own. Half a trip understood would be a wrong search: then, and with
/// no day or more than two, the words stay as said.
fn with_dates(ask: &str, said: &str, today: Date) -> String {
    let (ask, said) = (figures(ask), figures(said));
    let found = days(&said, today);
    let mut left = said.clone();
    for (start, end, _) in found.iter().rev() {
        left.replace_range(*start..*end, "");
    }
    let mut dates: Vec<i64> = found.iter().map(|d| d.2).collect();
    dates.sort_unstable();
    dates.dedup();
    static OR: LazyLock<Regex> = LazyLock::new(|| re(r"\bor\b"));
    static ONE_WAY: LazyLock<Regex> = LazyLock::new(|| re(r"\bone[ -]way\b"));
    let unclear = match dates.len() {
        // Only the way back has a day.
        1 => BACK.is_match(&said[..found[0].0]),
        2 => OR.is_match(&said[found[0].1..found[found.len() - 1].0]),
        _ => true,
    };
    // Year 1970: the host could not tell the date.
    if unclear || LEFT.is_match(&left) || today.0 == 1970 {
        return ask;
    }
    let dates: Vec<String> = dates
        .into_iter()
        .map(civil_from_days)
        .map(|(y, m, d)| format!("{y}-{m:02}-{d:02}"))
        .collect();
    let route = route(&ask);
    // In front of the cities, "one way" makes Google lose them.
    let one_way = ONE_WAY.is_match(&said) && !ONE_WAY.is_match(route);
    let one_way = if one_way { " one way" } else { "" };
    format!("{route} on {}{one_way}", dates.join(" through "))
}

/// The user's words from "flight" on, when they say from or to where.
/// "Okay, now can you search for" in front of them shows an empty page.
fn flight(said: &str) -> Option<&str> {
    let starts: Vec<usize> = FLIGHT.find_iter(said).map(|m| m.start()).collect();
    starts.iter().enumerate().find_map(|(i, start)| {
        let ask = SENTENCE.find(&said[*start..])?.as_str();
        let way = WAY.find(ask)?.start() + start;
        starts
            .get(i + 1)
            .is_none_or(|next| way < *next)
            .then_some(ask)
    })
}

/// What to ask Google for when the model opens `url`: the page's address
/// with the search in it, and the search. `None` for any other address, one
/// that holds a search already, and a request without a place.
pub fn search(url: &str, said: &str, today: Date) -> Option<(String, String)> {
    static WHEN: LazyLock<Regex> = LazyLock::new(|| {
        re(&format!(
            r"^\W*(?:(?:and|what about|how about)\b\s*)?((?:on|in|for|this|next|leaving)\b.*|(?:{}).*)$",
            day()
        ))
    });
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
    let flights = || {
        if let Some(ask) = flight(now) {
            return Some(with_dates(&POLITE.replace_all(ask, ""), now, today));
        }
        // "And next Friday?" after a flight search: only another day.
        let when = WHEN.captures(now).filter(|_| !BACK.is_match(now))?;
        let when = when[1].trim_end_matches([' ', '?', '.', '!', ',']);
        Some(with_dates(
            &format!(
                "{} {when}",
                route(&POLITE.replace_all(flight(earlier)?, ""))
            ),
            now,
            today,
        ))
    };
    let hotels = || {
        Some(
            POLITE
                .replace_all(HOTEL.find(now)?.as_str(), "")
                .into_owned(),
        )
    };
    // The model opened the flights page for hotels too.
    let (ask, page) = if page.starts_with("flight") {
        flights()
            .map(|a| (a, "flights"))
            .or_else(|| hotels().map(|a| (a, "search")))
    } else {
        hotels()
            .map(|a| (a, "search"))
            .or_else(|| flights().map(|a| (a, "flights")))
    }?;
    let ask = ask.trim_matches([' ', ',']).to_owned();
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
    fn a_flight_is_asked_for_in_the_users_words_with_its_days_as_dates() {
        for (said, ask) in [
            (
                "Okay, now can you search for a flight from Toronto to Paris?",
                "flight from Toronto to Paris",
            ),
            (
                "Find me a cheap flight to Vancouver in March.",
                "flight to Vancouver in March",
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
    fn days_that_are_not_clear_stay_as_said() {
        for said in [
            "flights from Rome to Oslo in January",
            "flights from Rome to Oslo on February 30",
            "flights from Rome to Oslo on January 10, back on 1/15",
            "flights from Rome to Oslo on Friday or Saturday",
            // Only the way back has a day: it is not the way out.
            "flights from Rome to Oslo, returning January 5",
            "flights from Rome to Oslo on January 5, 6th or January 9 and January 12",
        ] {
            assert_eq!(asked(FLIGHTS, said).as_deref(), Some(said));
        }
        let (_, ask) = search(FLIGHTS, "flights from Rome to Oslo tomorrow", (1970, 1, 1)).unwrap();
        assert_eq!(ask, "flights from Rome to Oslo tomorrow");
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
        assert_eq!(
            after("What about in May?").as_deref(),
            Some("flight from Toronto to Paris in May")
        );
        // Another place, or only the way back: the page's form is for these.
        assert_eq!(after("And to Vancouver?"), None);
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
