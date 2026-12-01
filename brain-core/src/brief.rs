//! The daily brief, assembled by code.
//!
//! "Code gathers and ranks; the model judges and words." Everything in a
//! brief that is a fact (which commitment, which date, why it surfaced,
//! where it came from) is decided here, from the memory notes, with no
//! model involved. A model may then reword the result, and a recipe can run
//! on a small local model that cannot call a single tool. If there is no
//! model at all, the brief written here is still a complete brief.
//!
//! Six slots, each filled with at most one item, and no item used twice:
//!
//!   1. one thing not to miss
//!   2. a promise you made
//!   3. an opportunity that is closing
//!   4. someone to follow up with
//!   5. one action for your main goal
//!   6. one thing that is safe to let go
//!
//! Most promises found in old notes name nobody and have no date. When no
//! promise to a person fills slot 2, the next open commitment does, so a
//! vault with open commitments does not get an empty brief.
//!
//! A slot with nothing in it is left out. After several days without a
//! brief it becomes a short "welcome back": what changed, and at most
//! three things.
//!
//! Wording rules (they are tested): dates are stated plainly, and nothing
//! here blames the user. An item is "past its date", never "overdue".

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::Serialize;

use crate::memory::{
    self, fm_str, load_objects, open_loops, opportunities, parse_date, LoopFilter, MemoryObject,
    OpenLoop, Opportunity, OpportunityFilter,
};

/// Where briefs are saved, one note per day.
pub const BRIEFS_DIR: &str = "brain/briefs";
/// Days without a brief after which the next one is a "welcome back".
pub const WELCOME_BACK_DAYS: i64 = 3;
/// "Closing soon" means a deadline within this many days.
const CLOSING_DAYS: i64 = 14;
/// "Not to miss" looks this many days ahead.
const NEAR_DAYS: i64 = 3;
/// An undated, goal-less commitment must be at least this old before the
/// brief suggests letting it go.
const LET_GO_AFTER_DAYS: i64 = 14;
/// Below this confidence an item is labelled "inferred".
const SURE: f64 = 0.8;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BriefItem {
    /// `must_not_miss`, `promise`, `closing`, `follow_up`, `goal` or `let_go`.
    pub slot: &'static str,
    pub heading: &'static str,
    pub title: String,
    /// The memory note this line is about (vault-relative).
    pub path: String,
    /// Why it surfaced, in plain words.
    pub reason: String,
    pub next_step: String,
    /// The note the item was originally read from, if recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Filed by an agent and not yet confirmed by the user, or low confidence.
    pub inferred: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WelcomeBack {
    pub days_away: i64,
    pub last_brief: String,
    /// Commitments recorded since the last brief.
    pub new_commitments: usize,
    /// Open commitments whose date passed since the last brief.
    pub passed_their_date: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Brief {
    /// `YYYY-MM-DD`.
    pub date: String,
    /// For example `Monday 30 Nov 2026`.
    pub day: String,
    pub items: Vec<BriefItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub welcome_back: Option<WelcomeBack>,
    pub open_commitments: usize,
    pub past_their_date: usize,
    pub live_opportunities: usize,
    pub waiting_for_review: usize,
    /// What the user's calendar has today and tomorrow, when the caller
    /// has one to offer (see `add_calendar`). Empty otherwise.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub calendar: Vec<BriefEvent>,
    /// Events left out because a day had more than `MAX_EVENTS_A_DAY`.
    #[serde(skip_serializing_if = "is_zero")]
    pub calendar_more: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// One calendar entry in the brief.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BriefEvent {
    /// `Today` or `Tomorrow`.
    pub when: &'static str,
    /// `09:00 to 09:30`, `14:00` or `All day`.
    pub time: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
}

/// A day in the brief lists at most this many calendar entries.
pub const MAX_EVENTS_A_DAY: usize = 8;

/// Put today's and tomorrow's events into a brief. The events come from
/// the user's calendar feed, which the app reads; this crate never
/// fetches anything.
pub fn add_calendar(brief: &mut Brief, events: &[crate::calendar::Event], today: i64) {
    brief.calendar.clear();
    brief.calendar_more = 0;
    for (day, when) in [(today, "Today"), (today + 1, "Tomorrow")] {
        let on_day: Vec<&crate::calendar::Event> = events.iter().filter(|e| e.day == day).collect();
        brief.calendar_more += on_day.len().saturating_sub(MAX_EVENTS_A_DAY);
        for e in on_day.into_iter().take(MAX_EVENTS_A_DAY) {
            brief.calendar.push(BriefEvent {
                when,
                time: e.time_text(),
                title: e.title.clone(),
                location: e.location.clone(),
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Plain dates
// ---------------------------------------------------------------------------

const WEEKDAYS: [&str; 7] = [
    "Thursday", "Friday", "Saturday", "Sunday", "Monday", "Tuesday", "Wednesday",
];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// `Friday 5 Dec` for a day count since the Unix epoch (a Thursday).
pub fn plain_date(days: i64) -> String {
    let (_, m, d) = memory::civil_from_days(days);
    format!(
        "{} {d} {}",
        WEEKDAYS[days.rem_euclid(7) as usize],
        MONTHS[(m as usize).clamp(1, 12) - 1]
    )
}

fn plural(n: i64, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

/// When something is due, relative to today. `None` when it has no date.
fn when(days_until: Option<i64>, today: i64, verb_past: &str, verb: &str) -> Option<String> {
    let left = days_until?;
    let date = plain_date(today + left);
    Some(match left {
        n if n < 0 => format!("{} past its date ({verb_past} {date}).", plural(-n, "day")),
        0 => format!("{verb} today."),
        1 => format!("{verb} tomorrow, {date}."),
        n => format!("{verb} in {n} days, {date}."),
    })
}

// ---------------------------------------------------------------------------
// Assembly
// ---------------------------------------------------------------------------

struct Facts<'a> {
    by_path: HashMap<&'a str, &'a MemoryObject>,
}

impl Facts<'_> {
    fn inferred(&self, path: &str, confidence: Option<f64>) -> bool {
        let confirmed = self
            .by_path
            .get(path)
            .and_then(|o| o.frontmatter.get("confirmed"))
            .and_then(|v| match v {
                serde_json::Value::Bool(b) => Some(*b),
                serde_json::Value::String(s) => s.trim().parse::<bool>().ok(),
                _ => None,
            });
        match confirmed {
            // The user has said it is theirs: the agent's doubt no longer matters.
            Some(true) => false,
            Some(false) => true,
            None => confidence.is_some_and(|c| c < SURE),
        }
    }

    /// The day an object was recorded: its `created` date, else the file's
    /// last change.
    fn created(&self, path: &str) -> Option<i64> {
        let o = self.by_path.get(path)?;
        fm_str(&o.frontmatter, "created")
            .as_deref()
            .and_then(parse_date)
            .or_else(|| (o.mtime > 0).then_some((o.mtime / 86_400) as i64))
    }
}

fn same_ref(reference: Option<&str>, goal: &MemoryObject) -> bool {
    reference.is_some_and(|r| {
        let n = memory::norm(&memory::strip_link(r));
        n == memory::norm(&goal.stem) || n == memory::norm(&goal.title)
    })
}

fn loop_item(
    slot: &'static str,
    heading: &'static str,
    l: &OpenLoop,
    reason: String,
    next_step: String,
    facts: &Facts,
) -> BriefItem {
    BriefItem {
        slot,
        heading,
        title: l.title.clone(),
        path: l.path.clone(),
        reason,
        next_step,
        source: l.source.clone(),
        inferred: facts.inferred(&l.path, l.confidence),
    }
}

fn opportunity_item(
    slot: &'static str,
    heading: &'static str,
    o: &Opportunity,
    reason: String,
    fallback_step: &str,
    facts: &Facts,
) -> BriefItem {
    BriefItem {
        slot,
        heading,
        title: o.title.clone(),
        path: o.path.clone(),
        reason,
        next_step: o.next_action.clone().unwrap_or_else(|| fallback_step.to_string()),
        source: o.source.clone(),
        inferred: facts.inferred(&o.path, o.confidence),
    }
}

/// The latest brief saved before `today`, as a day count.
fn last_brief_day(workspace: &Path, today: i64) -> Option<i64> {
    std::fs::read_dir(workspace.join(BRIEFS_DIR))
        .ok()?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let name = name.to_str()?;
            let stem = name.strip_suffix(".md")?;
            (stem.len() == 10).then(|| parse_date(stem)).flatten()
        })
        .filter(|d| *d < today)
        .max()
}

/// Assemble today's brief from the memory notes. No model, no network.
pub fn daily_brief(workspace: &Path, today: i64) -> Brief {
    let objects = load_objects(workspace, None);
    let facts = Facts {
        by_path: objects.iter().map(|o| (o.rel_path.as_str(), o)).collect(),
    };
    // Commitment notes only; soonest first, undated last.
    let loops = open_loops(workspace, today, &LoopFilter::default());
    // Live ones only; best score first.
    let opps = opportunities(workspace, today, &OpportunityFilter::default());

    let mut used: HashSet<String> = HashSet::new();
    let mut items: Vec<BriefItem> = Vec::new();
    let mut take = |item: BriefItem, used: &mut HashSet<String>| {
        used.insert(item.path.clone());
        items.push(item);
    };

    // 1. One thing not to miss: the commitment furthest past its date,
    //    else the one due soonest, else an opportunity about to close.
    const DO_FIVE: &str = "Open the note and do the first five minutes, or give it a new date.";
    let pressing = loops
        .iter()
        .find(|l| l.days_until_due.is_some_and(|d| d < 0))
        .or_else(|| loops.iter().find(|l| l.days_until_due.is_some_and(|d| d <= NEAR_DAYS)));
    if let Some(l) = pressing {
        let mut reason = when(l.days_until_due, today, "was due", "Due").unwrap_or_default();
        if l.overdue {
            reason.push_str(" Still recoverable.");
        }
        take(
            loop_item("must_not_miss", "One thing not to miss", l, reason, DO_FIVE.into(), &facts),
            &mut used,
        );
    } else if let Some(o) = opps
        .iter()
        .find(|o| o.days_left.is_some_and(|d| (0..=NEAR_DAYS).contains(&d)))
    {
        let reason = when(o.days_left, today, "closed", "Closes").unwrap_or_default();
        take(
            opportunity_item(
                "must_not_miss",
                "One thing not to miss",
                o,
                reason,
                "Decide today whether to go for it.",
                &facts,
            ),
            &mut used,
        );
    }

    // 2. A promise you made: the next open commitment to a person.
    if let Some(l) = loops
        .iter()
        .find(|l| l.person.is_some() && l.status != "waiting" && !used.contains(&l.path))
    {
        let person = l.person.as_deref().unwrap_or_default();
        let date = when(l.days_until_due, today, "was due", "Due")
            .unwrap_or_else(|| "No date set.".into());
        take(
            loop_item(
                "promise",
                "A promise you made",
                l,
                format!("You told {person} you would do this. {date}"),
                DO_FIVE.into(),
                &facts,
            ),
            &mut used,
        );
    }

    // 3. Closing soon: the best-scored opportunity with a near deadline.
    if let Some(o) = opps.iter().find(|o| {
        o.days_left.is_some_and(|d| (0..=CLOSING_DAYS).contains(&d)) && !used.contains(&o.path)
    }) {
        let mut reason = when(o.days_left, today, "closed", "Closes").unwrap_or_default();
        if let Some(why) = o.why.as_deref().filter(|w| !w.trim().is_empty()) {
            reason.push_str(&format!(" {}", why.trim()));
        }
        take(
            opportunity_item(
                "closing",
                "Closing soon",
                o,
                reason,
                "Decide this week whether to go for it.",
                &facts,
            ),
            &mut used,
        );
    }

    // 4. Someone to follow up with: something another person owes the user.
    if let Some(l) = loops
        .iter()
        .find(|l| l.status == "waiting" && !used.contains(&l.path))
    {
        let person = l.person.clone().unwrap_or_else(|| "Someone".into());
        let since = facts
            .created(&l.path)
            .map(|c| format!(" Recorded {}.", plain_date(c)))
            .unwrap_or_default();
        let date = when(l.days_until_due, today, "was expected", "Expected").unwrap_or_default();
        let reason = format!("{person} owes you this.{since} {date}").trim().to_string();
        let step = match l.person.as_deref() {
            Some(p) => format!("Send {p} a one-line reminder."),
            None => "Send a one-line reminder.".into(),
        };
        take(
            loop_item("follow_up", "Someone to follow up with", l, reason, step, &facts),
            &mut used,
        );
    }

    // 5. One action for the main goal: the active goal with the most open
    //    commitments (the most recently changed one on a tie).
    let main_goal = objects
        .iter()
        .filter(|o| o.kind == "goal" && matches!(o.status.as_str(), "" | "active"))
        .max_by_key(|g| {
            let linked = loops.iter().filter(|l| same_ref(l.goal.as_deref(), g)).count();
            (linked, g.mtime)
        });
    if let Some(goal) = main_goal {
        let reason = format!("Moves your goal \"{}\".", goal.title);
        if let Some(l) = loops
            .iter()
            .find(|l| same_ref(l.goal.as_deref(), goal) && !used.contains(&l.path))
        {
            let date = when(l.days_until_due, today, "was due", "Due").unwrap_or_default();
            take(
                loop_item(
                    "goal",
                    "For your main goal",
                    l,
                    format!("{reason} {date}").trim().to_string(),
                    "Do the first five minutes of it.".into(),
                    &facts,
                ),
                &mut used,
            );
        } else if let Some(o) = opps
            .iter()
            .find(|o| same_ref(o.goal.as_deref(), goal) && !used.contains(&o.path))
        {
            take(
                opportunity_item(
                    "goal",
                    "For your main goal",
                    o,
                    reason,
                    "Take the first small step on it.",
                    &facts,
                ),
                &mut used,
            );
        }
    }

    // 6. Safe to let go: the oldest commitment with no date and no goal.
    let stale = loops
        .iter()
        .filter(|l| {
            l.due.is_none() && l.goal.is_none() && l.status != "waiting" && !used.contains(&l.path)
        })
        .filter_map(|l| facts.created(&l.path).map(|c| (today - c, l)))
        .filter(|(age, _)| *age >= LET_GO_AFTER_DAYS)
        .max_by_key(|(age, _)| *age);

    // 2, again: no promise to a person filled the slot. The next open
    // commitment does (soonest date first), unless it is the one about to
    // be offered as safe to let go.
    if !items.iter().any(|i| i.slot == "promise") {
        let keep_for_let_go = stale.map(|(_, l)| l.path.as_str());
        if let Some(l) = loops.iter().find(|l| {
            l.status != "waiting" && !used.contains(&l.path) && Some(l.path.as_str()) != keep_for_let_go
        }) {
            let date = when(l.days_until_due, today, "was due", "Due")
                .unwrap_or_else(|| "No date set.".into());
            let item = loop_item(
                "promise",
                "A promise you made",
                l,
                format!("Something you said you would do. {date}"),
                DO_FIVE.into(),
                &facts,
            );
            used.insert(item.path.clone());
            let at = usize::from(items.first().is_some_and(|i| i.slot == "must_not_miss"));
            items.insert(at, item);
        }
    }

    if let Some((age, l)) = stale {
        let item = loop_item(
            "let_go",
            "Safe to let go",
            l,
            format!("Open for {age} days with no date and no goal."),
            "Decide whether it still matters. If not, mark it dropped.".into(),
            &facts,
        );
        used.insert(item.path.clone());
        items.push(item);
    }

    // After several days without a brief: say what changed, and keep it to
    // three things.
    let welcome_back = last_brief_day(workspace, today)
        .filter(|last| today - last >= WELCOME_BACK_DAYS)
        .map(|last| WelcomeBack {
            days_away: today - last,
            last_brief: memory::format_date(last),
            new_commitments: loops
                .iter()
                .filter(|l| facts.created(&l.path).is_some_and(|c| c > last))
                .count(),
            passed_their_date: loops
                .iter()
                .filter(|l| {
                    l.days_until_due
                        .is_some_and(|d| d < 0 && today + d > last)
                })
                .count(),
        });
    if welcome_back.is_some() {
        items.truncate(3);
    }

    let (y, _, _) = memory::civil_from_days(today);
    Brief {
        date: memory::format_date(today),
        day: format!("{} {y}", plain_date(today)),
        items,
        welcome_back,
        open_commitments: loops.len(),
        past_their_date: loops.iter().filter(|l| l.overdue).count(),
        live_opportunities: opps.len(),
        waiting_for_review: memory::review_queue(workspace, false).len(),
        calendar: Vec::new(),
        calendar_more: 0,
    }
}

// ---------------------------------------------------------------------------
// As a note
// ---------------------------------------------------------------------------

fn stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(".md").unwrap_or(name)
}

/// The brief as Markdown: what is saved to `brain/briefs/`, and what a
/// model is given to reword. Every line carries its source.
pub fn brief_markdown(brief: &Brief) -> String {
    let mut out = format!("# Brief for {}\n", brief.day);

    if let Some(w) = &brief.welcome_back {
        let since = parse_date(&w.last_brief).map(plain_date).unwrap_or_default();
        out.push_str(&format!(
            "\nWelcome back. Your last brief was {} ago ({since}).",
            plural(w.days_away, "day")
        ));
        let mut changes: Vec<String> = Vec::new();
        if w.new_commitments > 0 {
            changes.push(format!("{} recorded", plural(w.new_commitments as i64, "new commitment")));
        }
        if w.passed_their_date > 0 {
            changes.push(format!(
                "{} went past {} date",
                w.passed_their_date,
                if w.passed_their_date == 1 { "its" } else { "their" }
            ));
        }
        if changes.is_empty() {
            out.push_str(" Nothing new was recorded while you were away.");
        } else {
            out.push_str(&format!(" Since then: {}.", changes.join(", ")));
        }
        if !brief.items.is_empty() {
            out.push_str(" These are the things that matter most now.");
        }
        out.push('\n');
    }

    if brief.items.is_empty() {
        out.push_str(
            "\nNothing is pressing today. No commitment is close to its date and no opportunity is about to close.\n",
        );
    }
    for item in &brief.items {
        out.push_str(&format!("\n## {}\n\n**{}**", item.heading, item.title));
        if item.inferred {
            out.push_str(" (inferred)");
        }
        out.push_str(&format!("\n{}\nSmallest next step: {}\n", item.reason.trim(), item.next_step.trim()));
        out.push_str(&format!("Source: [[{}]]", stem(&item.path)));
        if let Some(src) = item.source.as_deref().filter(|s| !s.trim().is_empty()) {
            out.push_str(&format!(", from [[{}]]", stem(&src.replace('\\', "/"))));
        }
        out.push('\n');
    }

    if !brief.calendar.is_empty() {
        out.push_str("\n## On the calendar\n");
        for when in ["Today", "Tomorrow"] {
            let lines: Vec<&BriefEvent> = brief.calendar.iter().filter(|e| e.when == when).collect();
            if lines.is_empty() {
                continue;
            }
            out.push_str(&format!("\n{when}:\n"));
            for e in lines {
                let place = e.location.as_deref().map(|l| format!(" ({l})")).unwrap_or_default();
                out.push_str(&format!("- {}: {}{place}\n", e.time, e.title));
            }
        }
        if brief.calendar_more > 0 {
            out.push_str(&format!("\nAnd {} more on the calendar.\n", brief.calendar_more));
        }
    }

    let mut counts: Vec<String> = Vec::new();
    if brief.open_commitments > 0 {
        counts.push(plural(brief.open_commitments as i64, "open commitment"));
    }
    if brief.past_their_date > 0 {
        counts.push(format!("{} past {} date", brief.past_their_date, if brief.past_their_date == 1 { "its" } else { "their" }));
    }
    if brief.live_opportunities > 0 {
        counts.push(plural(brief.live_opportunities as i64, "live opportunity").replace("opportunitys", "opportunities"));
    }
    if brief.waiting_for_review > 0 {
        counts.push(format!("{} waiting for your review", brief.waiting_for_review));
    }
    if !counts.is_empty() {
        out.push_str(&format!("\n---\n{}\n", counts.join(" · ")));
    }
    out
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    // Monday 30 Nov 2026.
    fn today() -> i64 {
        parse_date("2026-11-30").unwrap()
    }
    fn day(offset: i64) -> String {
        memory::format_date(today() + offset)
    }

    fn vault(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "prodigy-brief-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn put(root: &Path, rel: &str, content: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }

    fn slots(b: &Brief) -> Vec<(&str, &str)> {
        b.items.iter().map(|i| (i.slot, i.title.as_str())).collect()
    }

    #[test]
    fn dates_are_stated_plainly() {
        assert_eq!(plain_date(0), "Thursday 1 Jan");
        assert_eq!(plain_date(today()), "Monday 30 Nov");
        assert_eq!(plain_date(parse_date("2026-12-05").unwrap()), "Saturday 5 Dec");
        assert_eq!(plain_date(parse_date("1969-12-31").unwrap()), "Wednesday 31 Dec");
        let t = today();
        assert_eq!(when(Some(-2), t, "was due", "Due").unwrap(), "2 days past its date (was due Saturday 28 Nov).");
        assert_eq!(when(Some(-1), t, "was due", "Due").unwrap(), "1 day past its date (was due Sunday 29 Nov).");
        assert_eq!(when(Some(0), t, "was due", "Due").unwrap(), "Due today.");
        assert_eq!(when(Some(1), t, "was due", "Due").unwrap(), "Due tomorrow, Tuesday 1 Dec.");
        assert_eq!(when(Some(4), t, "closed", "Closes").unwrap(), "Closes in 4 days, Friday 4 Dec.");
        assert_eq!(when(None, t, "was due", "Due"), None);
    }

    #[test]
    fn an_empty_vault_gives_a_calm_two_line_brief() {
        let v = vault("empty");
        let b = daily_brief(&v, today());
        assert!(b.items.is_empty());
        assert_eq!(b.date, "2026-11-30");
        assert_eq!(b.day, "Monday 30 Nov 2026");
        let md = brief_markdown(&b);
        assert!(md.starts_with("# Brief for Monday 30 Nov 2026\n"), "{md}");
        assert!(md.contains("Nothing is pressing today."), "{md}");
        assert!(!md.contains("---"), "no counts line when there is nothing to count: {md}");
        let _ = std::fs::remove_dir_all(&v);
    }

    fn full_vault() -> PathBuf {
        let v = vault("full");
        put(&v, "brain/goals/launch-beta.md", "---\ntype: goal\ntitle: Launch beta\nstatus: active\n---\n# Launch beta\n");
        put(&v, "brain/goals/learn-piano.md", "---\ntype: goal\ntitle: Learn piano\nstatus: active\n---\n# Learn piano\n");
        // Two days past its date, to a person, for the main goal.
        put(&v, "brain/commitments/send-deck.md", &format!(
            "---\ntype: commitment\nstatus: open\ndue: {}\nperson: \"[[Anna]]\"\ngoal: \"[[Launch beta]]\"\nsource: \"[[Daily/2026-11-26]]\"\nconfirmed: false\ncreated: {}\n---\n# Send the deck to Anna\n",
            day(-2), day(-4)));
        // The next promise to a person.
        put(&v, "brain/commitments/intro-dee.md", &format!(
            "---\ntype: commitment\nstatus: open\ndue: {}\nperson: \"[[Dee]]\"\ncreated: {}\n---\n# Introduce Dee to Sam\n",
            day(5), day(-1)));
        // Someone owes the user.
        put(&v, "brain/commitments/contract.md", &format!(
            "---\ntype: commitment\nstatus: waiting\nperson: \"[[Ben]]\"\ncreated: {}\n---\n# Ben sends the contract\n",
            day(-9)));
        // For the main goal, no person.
        put(&v, "brain/commitments/pricing.md", &format!(
            "---\ntype: commitment\nstatus: open\ndue: {}\ngoal: \"[[launch-beta]]\"\nconfidence: 0.6\ncreated: {}\n---\n# Draft the pricing page\n",
            day(9), day(-3)));
        // Old, undated, attached to nothing.
        put(&v, "brain/commitments/old-idea.md", &format!(
            "---\ntype: commitment\nstatus: open\ncreated: {}\n---\n# Reorganise the bookshelf\n", day(-40)));
        // Too young to suggest letting go.
        put(&v, "brain/commitments/new-idea.md", &format!(
            "---\ntype: commitment\nstatus: open\ncreated: {}\n---\n# Look at standing desks\n", day(-3)));
        // Done: never shown.
        put(&v, "brain/commitments/done.md", &format!(
            "---\ntype: commitment\nstatus: done\ndue: {}\nperson: \"[[Anna]]\"\n---\n# Already sent\n", day(-20)));
        put(&v, "brain/opportunities/grant.md", &format!(
            "---\ntype: opportunity\nstatus: active\ndeadline: {}\nvalue: 8\neffort: 4\nwhy: It would fund the beta.\nnext_action: Read the eligibility page.\n---\n# Founder grant\n",
            day(6)));
        put(&v, "brain/opportunities/podcast.md", "---\ntype: opportunity\nstatus: active\nvalue: 9\neffort: 2\n---\n# Podcast invitation\n");
        v
    }

    #[test]
    fn each_slot_gets_one_item_and_no_item_is_used_twice() {
        let v = full_vault();
        let b = daily_brief(&v, today());
        assert_eq!(
            slots(&b),
            vec![
                ("must_not_miss", "Send the deck to Anna"),
                ("promise", "Introduce Dee to Sam"),
                ("closing", "Founder grant"),
                ("follow_up", "Ben sends the contract"),
                ("goal", "Draft the pricing page"),
                ("let_go", "Reorganise the bookshelf"),
            ]
        );
        let paths: HashSet<&str> = b.items.iter().map(|i| i.path.as_str()).collect();
        assert_eq!(paths.len(), b.items.len());

        let first = &b.items[0];
        assert_eq!(first.reason, "2 days past its date (was due Saturday 28 Nov). Still recoverable.");
        assert!(first.inferred, "filed by an agent, not confirmed");
        assert_eq!(first.source.as_deref(), Some("Daily/2026-11-26"));
        assert_eq!(b.items[1].reason, "You told Dee you would do this. Due in 5 days, Saturday 5 Dec.");
        assert!(!b.items[1].inferred);
        assert_eq!(b.items[2].reason, "Closes in 6 days, Sunday 6 Dec. It would fund the beta.");
        assert_eq!(b.items[2].next_step, "Read the eligibility page.");
        assert_eq!(b.items[3].reason, "Ben owes you this. Recorded Saturday 21 Nov.");
        assert_eq!(b.items[3].next_step, "Send Ben a one-line reminder.");
        assert_eq!(b.items[4].reason, "Moves your goal \"Launch beta\". Due in 9 days, Wednesday 9 Dec.");
        assert!(b.items[4].inferred, "confidence below 0.8");
        // Once the user says an item is useful it is theirs, and the label goes.
        memory::give_feedback(&v, &v.join("brain/commitments/pricing.md"), "useful").unwrap();
        memory::give_feedback(&v, &v.join("brain/commitments/send-deck.md"), "useful").unwrap();
        let again = daily_brief(&v, today());
        assert!(again.items.iter().all(|i| !i.inferred), "{:?}", slots(&again));
        assert_eq!(b.items[5].reason, "Open for 40 days with no date and no goal.");

        assert_eq!((b.open_commitments, b.past_their_date, b.live_opportunities), (6, 1, 2));
        assert_eq!(b.welcome_back, None, "no earlier brief, so not a welcome back");
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn the_note_names_every_source_and_never_blames() {
        let v = full_vault();
        put(&v, "brain/review/x.md", "---\ntype: review\ntitle: X\nstatus: pending\nproposed: commitment\n---\n# X\n");
        let md = brief_markdown(&daily_brief(&v, today()));
        for heading in [
            "## One thing not to miss",
            "## A promise you made",
            "## Closing soon",
            "## Someone to follow up with",
            "## For your main goal",
            "## Safe to let go",
        ] {
            assert!(md.contains(heading), "missing {heading}: {md}");
        }
        assert!(md.contains("**Send the deck to Anna** (inferred)\n2 days past its date"), "{md}");
        assert!(md.contains("Source: [[send-deck]], from [[2026-11-26]]\n"), "{md}");
        assert!(md.contains("Smallest next step: Read the eligibility page.\n"), "{md}");
        assert_eq!(md.matches("Smallest next step:").count(), 6);
        assert_eq!(md.matches("Source: [[").count(), 6);
        assert!(md.ends_with("\n---\n6 open commitments · 1 past its date · 2 live opportunities · 1 waiting for your review\n"), "{md}");

        let lower = md.to_lowercase();
        for banned in ["overdue", "you failed", "behind", "forgot", "ignored", "!"] {
            assert!(!lower.contains(banned), "the brief must not say {banned:?}: {md}");
        }
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn an_opportunity_fills_the_first_slot_when_no_commitment_is_near() {
        let v = vault("opp-first");
        put(&v, "brain/commitments/later.md", &format!(
            "---\ntype: commitment\nstatus: open\ndue: {}\ncreated: {}\n---\n# Renew the passport\n", day(30), day(-1)));
        put(&v, "brain/opportunities/talk.md", &format!(
            "---\ntype: opportunity\nstatus: active\ndeadline: {}\n---\n# Conference talk\n", day(1)));
        put(&v, "brain/opportunities/expired.md", &format!(
            "---\ntype: opportunity\nstatus: active\ndeadline: {}\n---\n# Missed thing\n", day(-1)));
        let b = daily_brief(&v, today());
        assert_eq!(
            slots(&b),
            vec![("must_not_miss", "Conference talk"), ("promise", "Renew the passport")]
        );
        assert_eq!(b.items[0].reason, "Closes tomorrow, Tuesday 1 Dec.");
        assert_eq!(b.items[0].next_step, "Decide today whether to go for it.");
        assert_eq!(b.items[1].reason, "Something you said you would do. Due in 30 days, Wednesday 30 Dec.");
        let _ = std::fs::remove_dir_all(&v);
    }

    /// What a first scan of an old folder leaves: promises that name nobody
    /// and mostly have no date, all recorded today.
    #[test]
    fn promises_to_nobody_still_make_a_brief() {
        let v = vault("nobody");
        for (stem, title, due) in [
            ("trademark", "Check the trademark", None),
            ("briefs", "Write ten briefs by hand", Some(day(31))),
            ("mac", "Test the Mac build", None),
        ] {
            let due = due.map(|d| format!("due: {d}\n")).unwrap_or_default();
            put(&v, &format!("brain/commitments/{stem}.md"), &format!(
                "---\ntype: commitment\nstatus: open\n{due}confirmed: false\ncreated: {}\n---\n# {title}\n", day(0)));
        }
        let b = daily_brief(&v, today());
        // The dated one first; one item, not three: the rest are behind "What am I forgetting?".
        assert_eq!(slots(&b), vec![("promise", "Write ten briefs by hand")]);
        assert_eq!(b.items[0].reason, "Something you said you would do. Due in 31 days, Thursday 31 Dec.");
        assert!(b.items[0].inferred);
        assert_eq!(b.open_commitments, 3);

        // With no date anywhere it still says something, and says so plainly.
        std::fs::remove_file(v.join("brain/commitments/briefs.md")).unwrap();
        let b = daily_brief(&v, today());
        assert_eq!(b.items.len(), 1);
        assert_eq!(b.items[0].slot, "promise");
        assert_eq!(b.items[0].reason, "Something you said you would do. No date set.");

        // One old, undated commitment alone is still offered as safe to let go, not as a promise.
        let w = vault("only-old");
        put(&w, "brain/commitments/old.md", &format!(
            "---\ntype: commitment\nstatus: open\ncreated: {}\n---\n# Reorganise the bookshelf\n", day(-40)));
        assert_eq!(slots(&daily_brief(&w, today())), vec![("let_go", "Reorganise the bookshelf")]);
        let _ = std::fs::remove_dir_all(&v);
        let _ = std::fs::remove_dir_all(&w);
    }

    #[test]
    fn after_days_away_the_brief_is_a_short_welcome_back() {
        let v = full_vault();
        // Yesterday's brief exists: an ordinary day.
        put(&v, &format!("{BRIEFS_DIR}/{}.md", day(-1)), "# Brief\n");
        put(&v, &format!("{BRIEFS_DIR}/notes.md"), "not a dated brief\n");
        assert_eq!(daily_brief(&v, today()).welcome_back, None);
        std::fs::remove_file(v.join(format!("{BRIEFS_DIR}/{}.md", day(-1)))).unwrap();

        // The last one was six days ago. Today's own file does not count.
        put(&v, &format!("{BRIEFS_DIR}/{}.md", day(-6)), "# Brief\n");
        put(&v, &format!("{BRIEFS_DIR}/{}.md", day(0)), "# Brief\n");
        let b = daily_brief(&v, today());
        let w = b.welcome_back.clone().expect("welcome back");
        assert_eq!(w.days_away, 6);
        assert_eq!(w.last_brief, day(-6));
        // Recorded since: send-deck (-4), intro-dee (-1), pricing (-3), new-idea (-3).
        assert_eq!(w.new_commitments, 4);
        assert_eq!(w.passed_their_date, 1);
        assert_eq!(b.items.len(), 3, "at most three things");
        let md = brief_markdown(&b);
        assert!(
            md.contains("Welcome back. Your last brief was 6 days ago (Tuesday 24 Nov). Since then: 4 new commitments recorded, 1 went past its date. These are the things that matter most now."),
            "{md}"
        );
        assert!(!md.contains("## Safe to let go"), "{md}");
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn the_calendar_is_part_of_the_brief_when_there_is_one() {
        use crate::calendar::Event;
        let v = vault("calendar");
        let today = parse_date("2026-12-01").unwrap();
        let mut brief = daily_brief(&v, today);
        // No calendar: the brief says nothing about one.
        assert!(!brief_markdown(&brief).contains("calendar"));
        assert!(serde_json::to_value(&brief).unwrap().get("calendar").is_none());

        let mut events = vec![
            Event { day: today, start: Some(540), end: Some(570), title: "Standup".into(), location: Some("Room 2".into()) },
            Event { day: today + 1, start: None, end: None, title: "Conference".into(), location: None },
            Event { day: today + 2, start: Some(600), end: None, title: "Not shown: the day after".into(), location: None },
        ];
        for n in 0..10 {
            events.push(Event { day: today, start: Some(600 + n), end: None, title: format!("Call {n}"), location: None });
        }
        add_calendar(&mut brief, &events, today);
        assert_eq!(brief.calendar.iter().filter(|e| e.when == "Today").count(), MAX_EVENTS_A_DAY);
        assert_eq!(brief.calendar_more, 3);
        let md = brief_markdown(&brief);
        for part in [
            "\n## On the calendar\n\nToday:\n- 09:00 to 09:30: Standup (Room 2)\n- 10:00: Call 0\n",
            "\nTomorrow:\n- All day: Conference\n",
            "\nAnd 3 more on the calendar.\n",
        ] {
            assert!(md.contains(part), "missing {part:?} in\n{md}");
        }
        assert!(!md.contains("Not shown"), "{md}");
    }
}
