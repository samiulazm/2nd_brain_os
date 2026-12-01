//! How it is going, in numbers the user can read and choose to share.
//!
//! Telemetry is off and stays off, so the only place these numbers exist
//! is here: counted on demand from the memory notes, plus one small file
//! of the user's own ratings of their briefs. Nothing in this module names
//! a note, a person or a goal; it only counts.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;

use crate::brief::BRIEFS_DIR;
use crate::memory::{self, fm_num, load_objects, parse_date};
use crate::review::REVIEWS_DIR;

/// The user's ratings of their briefs, one number per day.
pub const RATINGS_FILE: &str = ".solomd/brain/ratings.json";
/// "Lately" for the habit counts.
pub const RECENT_DAYS: i64 = 14;

/// The ratings on record: `YYYY-MM-DD` to 1..=5.
pub fn ratings(workspace: &Path) -> BTreeMap<String, u8> {
    std::fs::read_to_string(workspace.join(RATINGS_FILE))
        .ok()
        .and_then(|raw| serde_json::from_str::<BTreeMap<String, u8>>(&raw).ok())
        .map(|all| all.into_iter().filter(|(day, r)| parse_date(day).is_some() && (1..=5).contains(r)).collect())
        .unwrap_or_default()
}

/// Record how useful the user found the brief of one day, 1 to 5.
pub fn rate_brief(workspace: &Path, day: &str, rating: u8) -> Result<(), String> {
    if !(1..=5).contains(&rating) {
        return Err("a rating is a number from 1 to 5".into());
    }
    let day = day.trim();
    if day.len() != 10 || parse_date(day).is_none() {
        return Err(format!("the day must be YYYY-MM-DD, got {day:?}"));
    }
    let mut all = ratings(workspace);
    all.insert(day.to_string(), rating);
    let file = workspace.join(RATINGS_FILE);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(&all).map_err(|e| e.to_string())?;
    std::fs::write(file, text).map_err(|e| format!("could not save the rating: {e}"))
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Numbers {
    /// Items an agent filed, and what the user said about them.
    pub agent_found: usize,
    pub kept: usize,
    pub let_go: usize,
    pub wrong: usize,
    pub not_judged: usize,
    /// Of the items the user judged, the share that were real. 0 to 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub precision: Option<f64>,
    /// Proposals a check held back, and what the user decided.
    pub proposals_accepted: usize,
    pub proposals_dismissed: usize,
    pub proposals_waiting: usize,
    pub commitments_open: usize,
    pub commitments_closed: usize,
    pub opportunities_found: usize,
    /// Opportunities the user acted on: the ones that were not lost.
    pub opportunities_acted: usize,
    /// Follow-ups the user said they sent.
    pub follow_ups_sent: usize,
    pub goals: usize,
    pub people: usize,
    /// Briefs saved, and on how many of the last `RECENT_DAYS` days.
    pub briefs: usize,
    pub brief_days_lately: usize,
    pub briefs_rated: usize,
    /// The average rating, 1 to 5.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brief_rating: Option<f64>,
    /// Today's rating, if the user gave one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rated_today: Option<u8>,
    pub weekly_reviews: usize,
}

/// The days that have a saved note in one of the dated folders.
fn dated_notes(workspace: &Path, dir: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(workspace.join(dir)) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| e.path().file_stem().and_then(|s| s.to_str()).map(str::to_string))
        .collect()
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/// Count everything. `today` is days since the epoch, where the user is.
pub fn numbers(workspace: &Path, today: i64) -> Numbers {
    let mut n = Numbers::default();

    let fb = memory::feedback_summary(workspace);
    let count = |key: &str| fb.get(key).and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    n.agent_found = count("agent_found");
    n.kept = count("kept");
    n.let_go = count("let_go");
    n.wrong = count("wrong");
    n.not_judged = count("not_judged");
    n.precision = fb.get("precision").and_then(|v| v.as_f64());

    for item in memory::review_queue(workspace, true) {
        match item.get("status").and_then(|s| s.as_str()).unwrap_or("pending") {
            "accepted" => n.proposals_accepted += 1,
            "dismissed" => n.proposals_dismissed += 1,
            _ => n.proposals_waiting += 1,
        }
    }

    for o in load_objects(workspace, None) {
        match (o.kind.as_str(), o.status.as_str()) {
            ("commitment", "done") => n.commitments_closed += 1,
            ("commitment", "dropped") => {}
            ("commitment", _) => n.commitments_open += 1,
            ("opportunity", status) => {
                n.opportunities_found += 1;
                if status == "acted" {
                    n.opportunities_acted += 1;
                }
            }
            ("goal", "" | "active") => n.goals += 1,
            ("person", _) => n.people += 1,
            _ => {}
        }
        if o.kind == "commitment" {
            n.follow_ups_sent += fm_num(&o.frontmatter, "nudged_times").unwrap_or(0.0).max(0.0) as usize;
        }
    }

    let briefs = dated_notes(workspace, BRIEFS_DIR);
    n.briefs = briefs.iter().filter(|d| parse_date(d).is_some()).count();
    n.brief_days_lately = briefs
        .iter()
        .filter_map(|d| parse_date(d))
        .filter(|d| *d <= today && today - d < RECENT_DAYS)
        .count();
    n.weekly_reviews = dated_notes(workspace, REVIEWS_DIR).len();

    let rated = ratings(workspace);
    n.briefs_rated = rated.len();
    if !rated.is_empty() {
        n.brief_rating = Some(round2(rated.values().map(|r| f64::from(*r)).sum::<f64>() / rated.len() as f64));
    }
    n.rated_today = rated.get(&memory::format_date(today)).copied();
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn vault(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "prodigy-numbers-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
    fn put(root: &Path, rel: &str, content: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }
    fn note(kind: &str, fields: &str) -> String {
        format!("---\ntype: {kind}\n{fields}\n---\n# A note\n")
    }

    #[test]
    fn a_brief_is_rated_once_a_day_from_one_to_five() {
        let v = vault("rate");
        assert!(ratings(&v).is_empty());
        rate_brief(&v, "2026-12-01", 4).unwrap();
        rate_brief(&v, "2026-11-30", 2).unwrap();
        // A second rating for the same day replaces the first.
        rate_brief(&v, "2026-12-01", 5).unwrap();
        assert_eq!(ratings(&v).into_iter().collect::<Vec<_>>(), vec![("2026-11-30".to_string(), 2), ("2026-12-01".to_string(), 5)]);
        for (day, rating) in [("2026-12-01", 0), ("2026-12-01", 6), ("yesterday", 3), ("2026-12-01T09:00", 3)] {
            assert!(rate_brief(&v, day, rating).is_err(), "{day} {rating}");
        }
        // A file someone edited by hand is read as far as it makes sense.
        put(&v, RATINGS_FILE, r#"{"2026-12-01": 5, "not a day": 3, "2026-11-29": 9}"#);
        assert_eq!(ratings(&v).len(), 1);
        put(&v, RATINGS_FILE, "not json");
        assert!(ratings(&v).is_empty());
    }

    #[test]
    fn everything_is_counted_and_nothing_is_named() {
        let v = vault("count");
        let today = parse_date("2026-12-01").unwrap();
        // Found by an agent: one kept, one wrong, one let go, one not judged.
        put(&v, "brain/commitments/a.md", &note("commitment", "status: open\norigin: \"run-1\"\nconfirmed: true"));
        put(&v, "brain/commitments/b.md", &note("commitment", "status: dropped\norigin: \"run-1\"\nconfirmed: false\nfeedback: wrong"));
        put(&v, "brain/commitments/c.md", &note("commitment", "status: dropped\norigin: \"run-1\"\nconfirmed: false\nfeedback: let_go"));
        put(&v, "brain/commitments/d.md", &note("commitment", "status: waiting\norigin: \"run-2\"\nconfirmed: false\nnudged_times: 2"));
        // The user's own, closed.
        put(&v, "brain/commitments/e.md", &note("commitment", "status: done"));
        put(&v, "brain/opportunities/grant.md", &note("opportunity", "status: acted"));
        put(&v, "brain/opportunities/fair.md", &note("opportunity", "status: active"));
        put(&v, "brain/goals/beta.md", &note("goal", "status: active\ntitle: \"Launch the secret beta\""));
        put(&v, "brain/goals/old.md", &note("goal", "status: paused"));
        put(&v, "brain/people/anna.md", &note("person", "title: \"Anna Lindqvist\""));
        put(&v, "brain/review/one.md", "---\ntype: review\nstatus: accepted\nproposed: commitment\n---\n# One\n");
        put(&v, "brain/review/two.md", "---\ntype: review\nstatus: dismissed\nproposed: commitment\n---\n# Two\n");
        put(&v, "brain/review/three.md", "---\ntype: review\nproposed: commitment\n---\n# Three\n");
        for day in ["2026-12-01", "2026-11-30", "2026-11-20", "2026-10-01"] {
            put(&v, &format!("brain/briefs/{day}.md"), "# Brief\n");
        }
        put(&v, "brain/reviews/2026-48.md", "# Weekly review\n");
        rate_brief(&v, "2026-12-01", 5).unwrap();
        rate_brief(&v, "2026-11-30", 4).unwrap();

        let n = numbers(&v, today);
        assert_eq!((n.agent_found, n.kept, n.let_go, n.wrong, n.not_judged), (4, 1, 1, 1, 1));
        assert_eq!(n.precision, Some(0.67));
        assert_eq!((n.proposals_accepted, n.proposals_dismissed, n.proposals_waiting), (1, 1, 1));
        assert_eq!((n.commitments_open, n.commitments_closed), (2, 1));
        assert_eq!((n.opportunities_found, n.opportunities_acted), (2, 1));
        assert_eq!((n.goals, n.people, n.follow_ups_sent), (1, 1, 2));
        // Four briefs, three of them in the last fourteen days.
        assert_eq!((n.briefs, n.brief_days_lately, n.weekly_reviews), (4, 3, 1));
        assert_eq!((n.briefs_rated, n.brief_rating, n.rated_today), (2, Some(4.5), Some(5)));

        // What is counted here can be shared: it holds no title, name or path.
        let json = serde_json::to_string(&n).unwrap();
        for private in ["Anna", "secret", "brain/", ".md", "run-1"] {
            assert!(!json.contains(private), "{private} in {json}");
        }
        assert_eq!(numbers(&vault("empty"), today), Numbers::default());
    }
}
