//! Calendar by feed: read iCalendar text (the `.ics` a calendar publishes)
//! and say what is on a given day.
//!
//! Only reading. The address of the feed is the caller's business and is
//! never kept in the vault; this module is handed the text.
//!
//! What is understood: single events, all-day and multi-day events,
//! cancelled events, and repeats that are daily, weekly (with chosen
//! weekdays), monthly (same day, chosen days, or "second Tuesday") or
//! yearly, with an interval, a count, an end date, skipped dates and
//! moved single occurrences.
//!
//! One known limit: a time written with a named time zone is taken as
//! written, which is right when the calendar and the device are in the
//! same zone. Times written in UTC are converted to the device's time.

use std::collections::HashSet;

use serde::Serialize;

use crate::memory::{civil_from_days, parse_date};

/// The longest an event title or place is shown.
const MAX_TEXT: usize = 80;
/// A repeat is walked at most this many steps.
const MAX_STEPS: usize = 20_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Event {
    /// The day it is on, as days since the Unix epoch, device time.
    pub day: i64,
    /// Minutes after midnight. `None`: an all-day event.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<i64>,
    /// Minutes after midnight on the same day, when it ends that day.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<i64>,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
}

impl Event {
    /// `09:00 to 09:30`, `14:00` or `All day`.
    pub fn time_text(&self) -> String {
        let hm = |m: i64| format!("{:02}:{:02}", m / 60, m % 60);
        match (self.start, self.end) {
            (Some(s), Some(e)) if e > s => format!("{} to {}", hm(s), hm(e)),
            (Some(s), _) => hm(s),
            (None, _) => "All day".into(),
        }
    }
}

// ---------------------------------------------------------------------------
// Reading the text
// ---------------------------------------------------------------------------

/// One `NAME;PARAM=..:VALUE` line.
struct Prop {
    name: String,
    params: String,
    value: String,
}

/// Lines with their continuations joined (a line that starts with a space
/// or a tab continues the one before).
fn unfold(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.replace("\r\n", "\n").replace('\r', "\n").split('\n') {
        if let Some(rest) = line.strip_prefix(' ').or_else(|| line.strip_prefix('\t')) {
            if let Some(last) = out.last_mut() {
                last.push_str(rest);
                continue;
            }
        }
        out.push(line.to_string());
    }
    out
}

fn prop(line: &str) -> Option<Prop> {
    // The value starts at the first colon that is not inside quotes.
    let mut quoted = false;
    let colon = line.char_indices().find_map(|(i, c)| match c {
        '"' => {
            quoted = !quoted;
            None
        }
        ':' if !quoted => Some(i),
        _ => None,
    })?;
    let (head, value) = (&line[..colon], &line[colon + 1..]);
    let (name, params) = head.split_once(';').unwrap_or((head, ""));
    Some(Prop { name: name.trim().to_uppercase(), params: params.to_uppercase(), value: value.trim().to_string() })
}

/// Text as the calendar wrote it, made safe to show on one line.
fn clean(value: &str) -> String {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('n') | Some('N') => out.push(' '),
                Some(other) => out.push(other),
                None => {}
            },
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    let one_line = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() > MAX_TEXT {
        one_line.chars().take(MAX_TEXT - 1).collect::<String>() + "…"
    } else {
        one_line
    }
}

/// A moment in device time: the day, and minutes after midnight (`None`
/// for a date without a time).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct When {
    day: i64,
    minutes: Option<i64>,
}

fn ymd(s: &str) -> Option<i64> {
    if s.len() < 8 || !s.as_bytes()[..8].iter().all(u8::is_ascii_digit) {
        return None;
    }
    parse_date(&format!("{}-{}-{}", &s[0..4], &s[4..6], &s[6..8]))
}

/// `20261201`, `20261201T090000` or `20261201T090000Z`.
fn when(value: &str, utc_offset_min: i64) -> Option<When> {
    let v = value.trim();
    let day = ymd(v)?;
    let Some(t) = v.get(8..).and_then(|rest| rest.strip_prefix('T')) else {
        return Some(When { day, minutes: None });
    };
    if t.len() < 4 || !t.as_bytes()[..4].iter().all(u8::is_ascii_digit) {
        return Some(When { day, minutes: None });
    }
    let minutes: i64 = t[0..2].parse::<i64>().ok()? * 60 + t[2..4].parse::<i64>().ok()?;
    if t.ends_with('Z') || t.ends_with('z') {
        let total = day * 1440 + minutes + utc_offset_min;
        return Some(When { day: total.div_euclid(1440), minutes: Some(total.rem_euclid(1440)) });
    }
    Some(When { day, minutes: Some(minutes) })
}

// ---------------------------------------------------------------------------
// Repeats
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct Rule {
    freq: String,
    interval: i64,
    count: Option<usize>,
    until: Option<i64>,
    /// `(ordinal, weekday)`: weekday 0 is Monday; ordinal 0 means "every".
    by_day: Vec<(i64, i64)>,
    by_month_day: Vec<i64>,
}

fn weekday_code(code: &str) -> Option<i64> {
    ["MO", "TU", "WE", "TH", "FR", "SA", "SU"].iter().position(|c| *c == code).map(|i| i as i64)
}

/// Monday is 0. Day 0 of the epoch was a Thursday.
fn weekday(day: i64) -> i64 {
    (day + 3).rem_euclid(7)
}

fn rule(value: &str, utc_offset_min: i64) -> Rule {
    let mut r = Rule { interval: 1, ..Default::default() };
    for part in value.split(';') {
        let Some((k, v)) = part.split_once('=') else { continue };
        match k.trim().to_uppercase().as_str() {
            "FREQ" => r.freq = v.trim().to_uppercase(),
            "INTERVAL" => r.interval = v.trim().parse::<i64>().unwrap_or(1).max(1),
            "COUNT" => r.count = v.trim().parse().ok(),
            "UNTIL" => r.until = when(v, utc_offset_min).map(|w| w.day),
            "BYDAY" => {
                r.by_day = v
                    .split(',')
                    .filter_map(|d| {
                        let d = d.trim().to_uppercase();
                        if d.len() < 2 {
                            return None;
                        }
                        let (n, code) = d.split_at(d.len() - 2);
                        Some((n.parse::<i64>().unwrap_or(0), weekday_code(code)?))
                    })
                    .collect()
            }
            "BYMONTHDAY" => r.by_month_day = v.split(',').filter_map(|d| d.trim().parse().ok()).collect(),
            _ => {}
        }
    }
    r
}

fn days_in_month(y: i64, m: i64) -> i64 {
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    day_of(ny, nm, 1) - day_of(y, m, 1)
}

fn day_of(y: i64, m: i64, d: i64) -> i64 {
    parse_date(&format!("{y:04}-{m:02}-01")).unwrap_or(0) + d - 1
}

/// The days a repeat falls on within one month, in order.
fn month_days(r: &Rule, y: i64, m: i64, start_dom: i64) -> Vec<i64> {
    let len = days_in_month(y, m);
    let first = day_of(y, m, 1);
    let mut out: Vec<i64> = Vec::new();
    if !r.by_month_day.is_empty() {
        for &d in &r.by_month_day {
            let dom = if d < 0 { len + 1 + d } else { d };
            if (1..=len).contains(&dom) {
                out.push(first + dom - 1);
            }
        }
    } else if !r.by_day.is_empty() {
        for &(n, wd) in &r.by_day {
            let hits: Vec<i64> = (0..len).map(|i| first + i).filter(|d| weekday(*d) == wd).collect();
            match n {
                0 => out.extend(hits),
                n if n > 0 => out.extend(hits.get(n as usize - 1)),
                n => out.extend(hits.len().checked_sub((-n) as usize).and_then(|i| hits.get(i))),
            }
        }
    } else if start_dom <= len {
        out.push(first + start_dom - 1);
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Every day the repeat falls on from its start up to `last`, in order.
fn repeat_days(r: &Rule, start: i64, last: i64) -> Vec<i64> {
    let mut out: Vec<i64> = Vec::new();
    let done = |out: &Vec<i64>| r.count.is_some_and(|c| out.len() >= c);
    let within = |d: i64| d >= start && d <= last && r.until.is_none_or(|u| d <= u);
    let (sy, sm, sd) = civil_from_days(start);
    let (sm, sd) = (sm as i64, sd as i64);
    match r.freq.as_str() {
        "DAILY" => {
            let mut d = start;
            for _ in 0..MAX_STEPS {
                if d > last || done(&out) || r.until.is_some_and(|u| d > u) {
                    break;
                }
                if r.by_day.is_empty() || r.by_day.iter().any(|(_, wd)| *wd == weekday(d)) {
                    out.push(d);
                }
                d += r.interval;
            }
        }
        "WEEKLY" => {
            let mut days: Vec<i64> = r.by_day.iter().map(|(_, wd)| *wd).collect();
            if days.is_empty() {
                days.push(weekday(start));
            }
            days.sort_unstable();
            days.dedup();
            let mut monday = start - weekday(start);
            'weeks: for _ in 0..MAX_STEPS {
                if monday > last {
                    break;
                }
                for wd in &days {
                    let d = monday + wd;
                    if done(&out) || r.until.is_some_and(|u| d > u) {
                        break 'weeks;
                    }
                    if within(d) {
                        out.push(d);
                    }
                }
                monday += 7 * r.interval;
            }
        }
        "MONTHLY" | "YEARLY" => {
            let step = if r.freq == "YEARLY" { 12 * r.interval } else { r.interval };
            let mut month_index = sy * 12 + (sm - 1);
            'months: for _ in 0..MAX_STEPS {
                let (y, m) = (month_index.div_euclid(12), month_index.rem_euclid(12) + 1);
                if day_of(y, m, 1) > last {
                    break;
                }
                for d in month_days(r, y, m, sd) {
                    if done(&out) || r.until.is_some_and(|u| d > u) {
                        break 'months;
                    }
                    if within(d) {
                        out.push(d);
                    }
                }
                month_index += step;
            }
        }
        // A repeat this module does not understand: the first one only.
        _ => out.push(start),
    }
    out
}

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Raw {
    uid: String,
    title: String,
    location: String,
    cancelled: bool,
    start: Option<When>,
    end: Option<When>,
    rule: Option<Rule>,
    skipped: Vec<When>,
    /// Set on an occurrence that was moved or changed on its own: the
    /// moment of the occurrence it replaces.
    replaces: Option<When>,
}

fn raw_events(ics: &str, utc_offset_min: i64) -> Vec<Raw> {
    let mut out: Vec<Raw> = Vec::new();
    let mut current: Option<Raw> = None;
    // Alarms and the like sit inside an event and have their own fields.
    let mut nested = 0usize;
    for line in unfold(ics) {
        let Some(p) = prop(&line) else { continue };
        match (p.name.as_str(), p.value.to_uppercase().as_str()) {
            ("BEGIN", "VEVENT") => {
                current = Some(Raw::default());
                nested = 0;
                continue;
            }
            ("END", "VEVENT") => {
                if let Some(e) = current.take() {
                    out.push(e);
                }
                continue;
            }
            ("BEGIN", _) => {
                nested += 1;
                continue;
            }
            ("END", _) => {
                nested = nested.saturating_sub(1);
                continue;
            }
            _ => {}
        }
        let Some(e) = current.as_mut() else { continue };
        if nested > 0 {
            continue;
        }
        match p.name.as_str() {
            "UID" => e.uid = p.value,
            "SUMMARY" => e.title = clean(&p.value),
            "LOCATION" => e.location = clean(&p.value),
            "STATUS" => e.cancelled = p.value.eq_ignore_ascii_case("CANCELLED"),
            "DTSTART" => e.start = when(&p.value, utc_offset_min),
            "DTEND" => e.end = when(&p.value, utc_offset_min),
            "RRULE" => e.rule = Some(rule(&p.value, utc_offset_min)),
            "EXDATE" => e.skipped.extend(p.value.split(',').filter_map(|v| when(v, utc_offset_min))),
            "RECURRENCE-ID" => e.replaces = when(&p.value, utc_offset_min),
            _ => {}
        }
        let _ = &p.params;
    }
    out
}

/// What is on between two days (both included), earliest first. Times are
/// in device time; `utc_offset_min` is how far the device is ahead of UTC.
pub fn events_between(ics: &str, from: i64, to: i64, utc_offset_min: i64) -> Vec<Event> {
    let raws = raw_events(ics, utc_offset_min);
    // Occurrences that were replaced by an event of their own.
    let replaced: HashSet<(&str, i64)> = raws
        .iter()
        .filter_map(|e| e.replaces.map(|w| (e.uid.as_str(), w.day)))
        .collect();
    let mut out: Vec<Event> = Vec::new();
    for e in &raws {
        let Some(start) = e.start else { continue };
        if e.cancelled {
            continue;
        }
        // How many days it covers: an all-day event ends on the morning
        // after its last day; a timed one is shown on the day it starts.
        let span = match (start.minutes, e.end) {
            (None, Some(end)) => (end.day - start.day).max(1),
            _ => 1,
        };
        let end_minutes = match (start.minutes, e.end) {
            (Some(_), Some(end)) if end.day == start.day => end.minutes,
            _ => None,
        };
        let firsts: Vec<i64> = match (&e.rule, e.replaces) {
            (Some(r), None) => repeat_days(r, start.day, to)
                .into_iter()
                .filter(|d| !e.skipped.iter().any(|s| s.day == *d))
                .filter(|d| !replaced.contains(&(e.uid.as_str(), *d)))
                .collect(),
            _ => vec![start.day],
        };
        for first in firsts {
            for day in first..first + span {
                if day < from || day > to {
                    continue;
                }
                out.push(Event {
                    day,
                    start: start.minutes,
                    end: end_minutes,
                    title: if e.title.is_empty() { "(no title)".into() } else { e.title.clone() },
                    location: Some(e.location.clone()).filter(|l| !l.is_empty()),
                });
            }
        }
    }
    out.sort_by(|a, b| {
        a.day
            .cmp(&b.day)
            .then_with(|| a.start.unwrap_or(-1).cmp(&b.start.unwrap_or(-1)))
            .then_with(|| a.title.cmp(&b.title))
    });
    out.dedup();
    out
}

/// Does the text look like a calendar at all? For checking a feed address
/// before it is kept.
pub fn looks_like_calendar(text: &str) -> bool {
    text.trim_start_matches('\u{feff}').trim_start().to_uppercase().starts_with("BEGIN:VCALENDAR")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> i64 {
        parse_date(s).unwrap()
    }
    fn cal(events: &str) -> String {
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{}END:VCALENDAR\r\n", events.replace('\n', "\r\n"))
    }
    fn on(ics: &str, day: &str, offset: i64) -> Vec<String> {
        events_between(ics, d(day), d(day), offset)
            .iter()
            .map(|e| format!("{} {}", e.time_text(), e.title))
            .collect()
    }

    #[test]
    fn single_events_are_read_in_device_time() {
        let ics = cal(
            "BEGIN:VEVENT\nUID:1\nSUMMARY:Standup\nDTSTART:20261201T030000Z\nDTEND:20261201T033000Z\nLOCATION:Room 2\\, third floor\nEND:VEVENT\n\
             BEGIN:VEVENT\nUID:2\nSUMMARY:Dentist\nDTSTART;TZID=Asia/Dhaka:20261201T150000\nDTEND;TZID=Asia/Dhaka:20261201T160000\nBEGIN:VALARM\nTRIGGER:-PT15M\nSUMMARY:Reminder\nEND:VALARM\nEND:VEVENT\n\
             BEGIN:VEVENT\nUID:3\nSUMMARY:Conference\nDTSTART;VALUE=DATE:20261130\nDTEND;VALUE=DATE:20261203\nEND:VEVENT\n\
             BEGIN:VEVENT\nUID:4\nSUMMARY:Called off\nSTATUS:CANCELLED\nDTSTART:20261201T100000Z\nEND:VEVENT\n\
             BEGIN:VEVENT\nUID:5\nSUMMARY:Late call that is tomorrow here\nDTSTART:20261201T200000Z\nDTEND:20261201T210000Z\nEND:VEVENT\n",
        );
        // Six hours ahead of UTC.
        assert_eq!(on(&ics, "2026-12-01", 360), vec!["All day Conference", "09:00 to 09:30 Standup", "15:00 to 16:00 Dentist"]);
        assert_eq!(on(&ics, "2026-12-02", 360), vec!["All day Conference", "02:00 to 03:00 Late call that is tomorrow here"]);
        assert_eq!(on(&ics, "2026-12-03", 360), Vec::<String>::new());
        // The same feed read five hours behind UTC.
        assert_eq!(on(&ics, "2026-11-30", -300), vec!["All day Conference", "22:00 to 22:30 Standup"]);
        let first = &events_between(&ics, d("2026-12-01"), d("2026-12-01"), 360)[1];
        assert_eq!(first.location.as_deref(), Some("Room 2, third floor"));
    }

    #[test]
    fn repeats_fall_on_the_right_days() {
        let ics = cal(
            // Mondays, Wednesdays and Fridays, with one skipped and one moved.
            "BEGIN:VEVENT\nUID:gym\nSUMMARY:Gym\nDTSTART;TZID=X:20261102T070000\nDTEND;TZID=X:20261102T080000\nRRULE:FREQ=WEEKLY;BYDAY=MO,WE,FR\nEXDATE;TZID=X:20261204T070000\nEND:VEVENT\n\
             BEGIN:VEVENT\nUID:gym\nRECURRENCE-ID;TZID=X:20261202T070000\nSUMMARY:Gym (moved)\nDTSTART;TZID=X:20261203T180000\nDTEND;TZID=X:20261203T190000\nEND:VEVENT\n\
             BEGIN:VEVENT\nUID:rent\nSUMMARY:Pay rent\nDTSTART;VALUE=DATE:20260101\nRRULE:FREQ=MONTHLY;BYMONTHDAY=1\nEND:VEVENT\n\
             BEGIN:VEVENT\nUID:board\nSUMMARY:Board meeting\nDTSTART:20260113T140000\nRRULE:FREQ=MONTHLY;BYDAY=2TU\nEND:VEVENT\n\
             BEGIN:VEVENT\nUID:review\nSUMMARY:Fortnightly review\nDTSTART:20261119T160000\nRRULE:FREQ=WEEKLY;INTERVAL=2\nEND:VEVENT\n\
             BEGIN:VEVENT\nUID:bday\nSUMMARY:Anna's birthday\nDTSTART;VALUE=DATE:20201208\nRRULE:FREQ=YEARLY\nEND:VEVENT\n\
             BEGIN:VEVENT\nUID:course\nSUMMARY:Course\nDTSTART:20261123T190000\nRRULE:FREQ=DAILY;COUNT=5\nEND:VEVENT\n\
             BEGIN:VEVENT\nUID:old\nSUMMARY:Ended series\nDTSTART:20260105T090000\nRRULE:FREQ=WEEKLY;UNTIL=20260601T000000Z\nEND:VEVENT\n\
             BEGIN:VEVENT\nUID:last\nSUMMARY:Last Friday drinks\nDTSTART:20260130T170000\nRRULE:FREQ=MONTHLY;BYDAY=-1FR\nEND:VEVENT\n",
        );
        assert_eq!(on(&ics, "2026-11-30", 0), vec!["07:00 to 08:00 Gym"]);
        assert_eq!(on(&ics, "2026-12-01", 0), vec!["All day Pay rent"]);
        // Wednesday's session was moved to Thursday evening.
        assert_eq!(on(&ics, "2026-12-02", 0), Vec::<String>::new());
        assert_eq!(on(&ics, "2026-12-03", 0), vec!["16:00 Fortnightly review", "18:00 to 19:00 Gym (moved)"]);
        // Friday's was skipped.
        assert_eq!(on(&ics, "2026-12-04", 0), Vec::<String>::new());
        assert_eq!(on(&ics, "2026-12-07", 0), vec!["07:00 to 08:00 Gym"]);
        assert_eq!(on(&ics, "2026-12-08", 0), vec!["All day Anna's birthday", "14:00 Board meeting"]);
        // The other week of a fortnightly event, and a course that ran out.
        assert_eq!(on(&ics, "2026-11-26", 0), vec!["19:00 Course"]);
        assert_eq!(on(&ics, "2026-11-27", 0), vec!["07:00 to 08:00 Gym", "17:00 Last Friday drinks", "19:00 Course"]);
        assert_eq!(on(&ics, "2026-11-28", 0), Vec::<String>::new());
        assert_eq!(on(&ics, "2026-12-10", 0), Vec::<String>::new());
        assert_eq!(on(&ics, "2026-12-25", 0), vec!["07:00 to 08:00 Gym", "17:00 Last Friday drinks"]);
    }

    #[test]
    fn odd_text_is_kept_harmless() {
        let long = "x".repeat(300);
        let ics = format!(
            "BEGIN:VCALENDAR\nBEGIN:VEVENT\nSUMMARY:Lunch with\n  Ben\\nand Carla\\; maybe\nDTSTART:20261201T120000\nEND:VEVENT\nBEGIN:VEVENT\nSUMMARY:{long}\nDTSTART:20261201T130000\nEND:VEVENT\nBEGIN:VEVENT\nDTSTART:20261201T140000\nEND:VEVENT\nBEGIN:VEVENT\nSUMMARY:No date\nEND:VEVENT\nnot a line\nEND:VCALENDAR\n"
        );
        let events = events_between(&ics, d("2026-12-01"), d("2026-12-01"), 0);
        assert_eq!(events.len(), 3);
        // A folded line is joined, an escaped line break becomes a space.
        assert_eq!(events[0].title, "Lunch with Ben and Carla; maybe");
        assert_eq!(events[1].title.chars().count(), MAX_TEXT);
        assert!(events[1].title.ends_with('…'));
        assert_eq!(events[2].title, "(no title)");
        assert!(looks_like_calendar("\u{feff}begin:vcalendar\nEND:VCALENDAR"));
        assert!(!looks_like_calendar("<html><body>Sign in</body></html>"));
        assert!(events_between("", 0, 10, 0).is_empty());
    }
}
