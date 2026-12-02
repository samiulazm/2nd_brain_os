//! Prodigy Brain memory layer.
//!
//! The vault stays plain Markdown. A note becomes a *memory object* by
//! declaring a `type` in its front matter:
//!
//! ```yaml
//! ---
//! type: commitment        # commitment | opportunity | goal | person
//! status: open
//! due: 2026-12-05
//! person: "[[Anna]]"
//! goal: "[[Launch beta]]"
//! source: "[[2026-11-30 call notes]]"
//! confidence: 0.8
//! ---
//! ```
//!
//! Objects can live anywhere in the vault; the tools that create them write
//! under `brain/<kind>s/`. Everything here is pure file reading plus small,
//! explicit writes, so the user can always open, edit or delete the notes by
//! hand and the tools keep working.
//!
//! Field reference (all optional unless noted):
//!
//! | kind        | fields                                                              |
//! |-------------|---------------------------------------------------------------------|
//! | commitment  | status (open/waiting/snoozed/done/dropped), due, person, goal,      |
//! |             | source, confidence, snooze_until                                    |
//! | opportunity | status (active/snoozed/acted/expired/dismissed), deadline, value    |
//! |             | (1-10), effort (1-10), goal, why, next_action, source, confidence,  |
//! |             | snooze_until                                                        |
//! | goal        | status (active/paused/done), horizon, why                           |
//! | person      | last_contact                                                        |
//!
//! Dates are ISO `YYYY-MM-DD`, compared as calendar days in the user's
//! local time zone.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use once_cell::sync::Lazy;
use regex_lite::Regex;
use serde::Serialize;
use serde_json::Value;

use crate::vault as workspace;

/// Folder (relative to the workspace) that the write tools create objects in.
pub const BRAIN_DIR: &str = "brain";
/// Folder quick captures land in; matches the desktop app's capture endpoint.
pub const INBOX_DIR: &str = "inbox";

pub const KINDS: &[&str] = &["commitment", "opportunity", "goal", "person"];

// ---------------------------------------------------------------------------
// Dates (no chrono dependency: civil-from-days, Howard Hinnant's algorithm)
// ---------------------------------------------------------------------------

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub(crate) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Days since the Unix epoch for an ISO date. Accepts a longer string as long
/// as it starts with `YYYY-MM-DD` (so `2026-12-05T09:00` works).
pub fn parse_date(s: &str) -> Option<i64> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let m: u32 = s.get(5..7)?.parse().ok()?;
    let d: u32 = s.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some(days_from_civil(y, m, d))
}

pub fn format_date(days: i64) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Today's date where the user is, as days since the epoch. Local time, so
/// "overdue" flips at the user's midnight, not at midnight UTC.
pub fn today_days() -> i64 {
    let today = chrono::Local::now().date_naive();
    let epoch = chrono::NaiveDate::from_ymd_opt(1970, 1, 1).expect("epoch is a valid date");
    today.signed_duration_since(epoch).num_days()
}

// ---------------------------------------------------------------------------
// Front-matter helpers
// ---------------------------------------------------------------------------

/// Strip wikilink brackets and an alias: `[[Anna|A.]]` -> `Anna`.
pub fn strip_link(s: &str) -> String {
    let t = s.trim();
    let t = t.strip_prefix("[[").unwrap_or(t);
    let t = t.strip_suffix("]]").unwrap_or(t);
    let t = t.split('|').next().unwrap_or(t);
    let t = t.split('#').next().unwrap_or(t);
    t.trim().to_string()
}

/// A front-matter value as text. Scalars only; lists and maps return `None`.
pub fn fm_str(fm: &Value, key: &str) -> Option<String> {
    match fm.get(key)? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

pub(crate) fn fm_num(fm: &Value, key: &str) -> Option<f64> {
    match fm.get(key)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// Case-insensitive match of a reference (`[[Launch beta]]`, `launch-beta`,
/// a file stem or a title) against a filter the caller typed.
fn ref_matches(reference: Option<&str>, wanted: &str) -> bool {
    let Some(r) = reference else { return false };
    norm(&strip_link(r)) == norm(&strip_link(wanted))
}

pub(crate) fn norm(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

// ---------------------------------------------------------------------------
// Loading objects
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct MemoryObject {
    pub path: String,
    /// Workspace-relative, forward slashes — stable across machines.
    pub rel_path: String,
    pub kind: String,
    pub title: String,
    pub status: String,
    pub summary: String,
    pub frontmatter: Value,
    pub mtime: u64,
    #[serde(skip)]
    pub stem: String,
    #[serde(skip)]
    pub body: String,
}

fn rel_of(workspace: &Path, path: &Path) -> String {
    let canon_ws = workspace.canonicalize().unwrap_or_else(|_| workspace.to_path_buf());
    let canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    canon
        .strip_prefix(&canon_ws)
        .unwrap_or(&canon)
        .to_string_lossy()
        .replace('\\', "/")
}

fn load_one(workspace: &Path, path: &Path) -> Option<MemoryObject> {
    let raw = std::fs::read_to_string(path).ok()?;
    let (fm_raw, body) = workspace::split_front_matter(&raw);
    let fm: Value = serde_yaml::from_str(&fm_raw?).ok()?;
    let kind = fm_str(&fm, "type")?.to_lowercase();
    if !KINDS.contains(&kind.as_str()) {
        return None;
    }
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let headings = workspace::extract_headings(body);
    let title = workspace::extract_title(&fm, &headings)
        .map(|h| h.text)
        .unwrap_or_else(|| stem.clone());
    let mtime = std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Some(MemoryObject {
        path: path.to_string_lossy().to_string(),
        rel_path: rel_of(workspace, path),
        status: fm_str(&fm, "status").unwrap_or_default().to_lowercase(),
        summary: workspace::extract_summary(body),
        kind,
        title,
        frontmatter: fm,
        mtime,
        stem,
        body: body.to_string(),
    })
}

/// Every memory object in the workspace, optionally narrowed to one kind.
pub fn load_objects(workspace: &Path, kind: Option<&str>) -> Vec<MemoryObject> {
    crate::privacy::walk(workspace).into_iter()
        .filter_map(|p| load_one(workspace, &p))
        .filter(|o| kind.is_none_or(|k| o.kind == k))
        .collect()
}

/// A snoozed object counts as live again once its `snooze_until` has passed.
fn snooze_over(fm: &Value, today: i64) -> bool {
    match fm_str(fm, "snooze_until").as_deref().and_then(parse_date) {
        Some(until) => until <= today,
        None => true,
    }
}

// ---------------------------------------------------------------------------
// Open loops
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct OpenLoop {
    /// `commitment` (a typed note) or `task` (a Markdown checkbox).
    pub kind: String,
    pub title: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub days_until_due: Option<i64>,
    pub overdue: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
}

#[derive(Debug, Default)]
pub struct LoopFilter<'a> {
    pub due_before: Option<&'a str>,
    pub person: Option<&'a str>,
    pub goal: Option<&'a str>,
    pub include_tasks: bool,
}

/// A due date written inline in a checkbox: `due: 2026-12-05`, `due 2026-12-05`
/// or the Obsidian Tasks calendar emoji.
fn task_due(text: &str) -> Option<String> {
    static RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)(?:\bdue[:\s]\s*|\x{1F4C5}\s*)(\d{4}-\d{2}-\d{2})").expect("task due regex")
    });
    RE.captures(text).map(|c| c[1].to_string())
}

fn commitment_is_open(o: &MemoryObject, today: i64) -> bool {
    match o.status.as_str() {
        "" | "open" | "waiting" | "active" => true,
        "snoozed" => snooze_over(&o.frontmatter, today),
        _ => false,
    }
}

pub fn open_loops(workspace: &Path, today: i64, filter: &LoopFilter) -> Vec<OpenLoop> {
    let cutoff = filter.due_before.and_then(parse_date);
    let mut out: Vec<OpenLoop> = Vec::new();

    for o in load_objects(workspace, Some("commitment")) {
        if !commitment_is_open(&o, today) {
            continue;
        }
        let person = fm_str(&o.frontmatter, "person");
        let goal = fm_str(&o.frontmatter, "goal");
        if filter.person.is_some_and(|p| !ref_matches(person.as_deref(), p)) {
            continue;
        }
        if filter.goal.is_some_and(|g| !ref_matches(goal.as_deref(), g)) {
            continue;
        }
        let due = fm_str(&o.frontmatter, "due");
        let due_days = due.as_deref().and_then(parse_date);
        if let Some(c) = cutoff {
            if due_days.is_none_or(|d| d > c) {
                continue;
            }
        }
        out.push(OpenLoop {
            kind: "commitment".into(),
            title: o.title.clone(),
            path: o.rel_path.clone(),
            line: None,
            status: if o.status.is_empty() { "open".into() } else { o.status.clone() },
            days_until_due: due_days.map(|d| d - today),
            overdue: due_days.is_some_and(|d| d < today),
            due,
            person: person.map(|p| strip_link(&p)),
            goal: goal.map(|g| strip_link(&g)),
            source: fm_str(&o.frontmatter, "source").map(|s| strip_link(&s)),
            confidence: fm_num(&o.frontmatter, "confidence"),
        });
    }

    // Checkboxes carry no person/goal, so a person or goal filter excludes them.
    if filter.include_tasks && filter.person.is_none() && filter.goal.is_none() {
        for path in crate::privacy::walk(workspace).into_iter() {
            let Ok(raw) = std::fs::read_to_string(&path) else { continue };
            let rel = rel_of(workspace, &path);
            for task in workspace::extract_tasks(&raw) {
                if task.done {
                    continue;
                }
                let due = task_due(&task.text);
                let due_days = due.as_deref().and_then(parse_date);
                if let Some(c) = cutoff {
                    if due_days.is_none_or(|d| d > c) {
                        continue;
                    }
                }
                out.push(OpenLoop {
                    kind: "task".into(),
                    title: task.text,
                    path: rel.clone(),
                    line: Some(task.line),
                    status: "open".into(),
                    days_until_due: due_days.map(|d| d - today),
                    overdue: due_days.is_some_and(|d| d < today),
                    due,
                    person: None,
                    goal: None,
                    source: None,
                    confidence: None,
                });
            }
        }
    }

    // Soonest first; undated items last; commitments before tasks on a tie.
    out.sort_by(|a, b| {
        let key = |l: &OpenLoop| (l.days_until_due.unwrap_or(i64::MAX), l.kind == "task");
        key(a).cmp(&key(b)).then_with(|| a.title.cmp(&b.title))
    });
    out
}

// ---------------------------------------------------------------------------
// Opportunities
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct Opportunity {
    pub title: String,
    pub path: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deadline: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub days_left: Option<i64>,
    pub expired: bool,
    pub value: f64,
    pub effort: f64,
    pub urgency: f64,
    /// `value - effort / 2 + urgency`. Higher is better; shown so the ranking
    /// can be explained to the user rather than taken on trust.
    pub score: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
}

#[derive(Debug, Default)]
pub struct OpportunityFilter<'a> {
    pub score_min: Option<f64>,
    pub deadline_before: Option<&'a str>,
    pub goal: Option<&'a str>,
    pub include_expired: bool,
}

/// Time pressure bonus: the closer the deadline, the higher the bump.
fn urgency_for(days_left: Option<i64>) -> f64 {
    match days_left {
        Some(d) if d <= 3 => 3.0,
        Some(d) if d <= 7 => 2.0,
        Some(d) if d <= 14 => 1.0,
        _ => 0.0,
    }
}

pub fn opportunities(workspace: &Path, today: i64, filter: &OpportunityFilter) -> Vec<Opportunity> {
    let cutoff = filter.deadline_before.and_then(parse_date);
    let mut out: Vec<Opportunity> = Vec::new();
    for o in load_objects(workspace, Some("opportunity")) {
        let live = match o.status.as_str() {
            "" | "active" | "new" | "open" => true,
            "snoozed" => snooze_over(&o.frontmatter, today),
            _ => false,
        };
        if !live {
            continue;
        }
        let goal = fm_str(&o.frontmatter, "goal");
        if filter.goal.is_some_and(|g| !ref_matches(goal.as_deref(), g)) {
            continue;
        }
        let deadline = fm_str(&o.frontmatter, "deadline");
        let deadline_days = deadline.as_deref().and_then(parse_date);
        let days_left = deadline_days.map(|d| d - today);
        let expired = days_left.is_some_and(|d| d < 0);
        if expired && !filter.include_expired {
            continue;
        }
        if let Some(c) = cutoff {
            if deadline_days.is_none_or(|d| d > c) {
                continue;
            }
        }
        let value = fm_num(&o.frontmatter, "value").unwrap_or(5.0).clamp(0.0, 10.0);
        let effort = fm_num(&o.frontmatter, "effort").unwrap_or(5.0).clamp(0.0, 10.0);
        let urgency = if expired { 0.0 } else { urgency_for(days_left) };
        let score = ((value - effort / 2.0 + urgency) * 10.0).round() / 10.0;
        if filter.score_min.is_some_and(|m| score < m) {
            continue;
        }
        out.push(Opportunity {
            title: o.title.clone(),
            path: o.rel_path.clone(),
            status: if o.status.is_empty() { "active".into() } else { o.status.clone() },
            deadline,
            days_left,
            expired,
            value,
            effort,
            urgency,
            score,
            goal: goal.map(|g| strip_link(&g)),
            why: fm_str(&o.frontmatter, "why").or_else(|| {
                if o.summary.is_empty() { None } else { Some(o.summary.clone()) }
            }),
            next_action: fm_str(&o.frontmatter, "next_action"),
            source: fm_str(&o.frontmatter, "source").map(|s| strip_link(&s)),
            confidence: fm_num(&o.frontmatter, "confidence"),
        });
    }
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.days_left.unwrap_or(i64::MAX).cmp(&b.days_left.unwrap_or(i64::MAX)))
            .then_with(|| a.title.cmp(&b.title))
    });
    out
}

// ---------------------------------------------------------------------------
// Goal context
// ---------------------------------------------------------------------------

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push_str("\n…[truncated]");
    out
}

/// Find a goal by workspace-relative path, file stem or title.
fn find_goal(goals: &[MemoryObject], wanted: &str) -> Option<usize> {
    let w = wanted.trim().replace('\\', "/");
    goals
        .iter()
        .position(|g| g.rel_path.eq_ignore_ascii_case(&w))
        .or_else(|| {
            let n = norm(&strip_link(wanted));
            goals.iter().position(|g| norm(&g.stem) == n || norm(&g.title) == n)
        })
}

/// The goal a model named, as the goal is really called.
///
/// A model that was shown "Launch the beta (why: get fifty users)" may hand
/// the whole line back as the goal, and a link to a goal that does not exist
/// is worse than no link. So a name that is a known goal's title, file name
/// or path becomes that goal's title, and so does a known title followed by
/// more text after a separator. Anything else is kept as written: a goal may
/// be named before it has a note.
pub fn goal_name(workspace: &Path, given: &str) -> String {
    let text = strip_link(given);
    let goals = load_objects(workspace, Some("goal"));
    if let Some(i) = find_goal(&goals, &text) {
        return goals[i].title.clone();
    }
    let lower = text.to_lowercase();
    goals
        .iter()
        .filter(|g| {
            let title = g.title.trim().to_lowercase();
            !title.is_empty()
                && lower
                    .strip_prefix(&title)
                    .map(str::trim_start)
                    .is_some_and(|rest| rest.starts_with([':', '(', '-', '\u{2013}', '\u{2014}', ',', '.', ';']))
        })
        .max_by_key(|g| g.title.len())
        .map(|g| g.title.clone())
        .unwrap_or(text)
}

pub fn goal_context(workspace: &Path, today: i64, wanted: &str) -> Result<Value, String> {
    let goals = load_objects(workspace, Some("goal"));
    let Some(idx) = find_goal(&goals, wanted) else {
        let known: Vec<&str> = goals.iter().map(|g| g.title.as_str()).collect();
        return Err(if known.is_empty() {
            "no goal notes found. Create a note with `type: goal` in its front matter.".to_string()
        } else {
            format!("no goal matches {wanted:?}. Known goals: {}", known.join(", "))
        });
    };
    let goal = &goals[idx];
    let matches_goal = |reference: Option<String>| {
        reference.is_some_and(|r| {
            let n = norm(&strip_link(&r));
            n == norm(&goal.stem) || n == norm(&goal.title)
        })
    };

    let commitments: Vec<OpenLoop> = open_loops(workspace, today, &LoopFilter::default())
        .into_iter()
        .filter(|l| matches_goal(l.goal.clone()))
        .collect();
    let opps: Vec<Opportunity> = opportunities(
        workspace,
        today,
        &OpportunityFilter { include_expired: true, ..Default::default() },
    )
    .into_iter()
    .filter(|o| matches_goal(o.goal.clone()))
    .collect();

    // Notes that link to the goal with a wikilink — the supporting evidence.
    let mut linked: Vec<Value> = Vec::new();
    for path in crate::privacy::walk(workspace).into_iter() {
        if path.to_string_lossy() == goal.path {
            continue;
        }
        let Ok(note) = workspace::read_full(&path) else { continue };
        let hit = note
            .wikilinks
            .iter()
            .find(|w| matches_goal(Some(w.target.rsplit('/').next().unwrap_or(&w.target).to_string())));
        if let Some(w) = hit {
            let (_, body) = workspace::split_front_matter(&note.content);
            linked.push(serde_json::json!({
                "path": rel_of(workspace, &path),
                "line": w.line,
                "summary": workspace::extract_summary(body),
                "mtime": note.mtime,
            }));
        }
    }
    linked.sort_by(|a, b| b["mtime"].as_u64().cmp(&a["mtime"].as_u64()));
    linked.truncate(40);

    Ok(serde_json::json!({
        "goal": {
            "title": goal.title,
            "path": goal.rel_path,
            "status": if goal.status.is_empty() { "active" } else { goal.status.as_str() },
            "why": fm_str(&goal.frontmatter, "why"),
            "horizon": fm_str(&goal.frontmatter, "horizon"),
            "content": truncate_chars(&goal.body, 4000),
        },
        "open_commitments": commitments,
        "opportunities": opps,
        "linked_notes": linked,
    }))
}

// ---------------------------------------------------------------------------
// Context pack
// ---------------------------------------------------------------------------

fn topic_terms(topic: &str) -> Vec<String> {
    let mut terms: Vec<String> = topic
        .split(|c: char| !c.is_alphanumeric())
        .map(|t| t.to_lowercase())
        .filter(|t| t.chars().count() >= 3)
        .collect();
    terms.sort();
    terms.dedup();
    terms
}

fn count_hits(haystack_lower: &str, terms: &[String]) -> usize {
    terms.iter().map(|t| haystack_lower.matches(t.as_str()).count()).sum()
}

/// The first few lines of `body` that mention a term, each with one line of
/// context either side, capped at `max_chars`.
fn excerpt(body: &str, terms: &[String], max_chars: usize) -> String {
    let lines: Vec<&str> = body.lines().collect();
    let mut keep = vec![false; lines.len()];
    for (i, line) in lines.iter().enumerate() {
        let lower = line.to_lowercase();
        if terms.iter().any(|t| lower.contains(t.as_str())) {
            for j in i.saturating_sub(1)..=(i + 1).min(lines.len().saturating_sub(1)) {
                keep[j] = true;
            }
        }
    }
    let mut out = String::new();
    let mut last_kept: Option<usize> = None;
    for (i, line) in lines.iter().enumerate() {
        if !keep[i] || line.trim().is_empty() {
            continue;
        }
        if last_kept.is_some_and(|l| i > l + 1) {
            out.push_str("…\n");
        }
        out.push_str(line.trim_end());
        out.push('\n');
        last_kept = Some(i);
        if out.chars().count() >= max_chars {
            break;
        }
    }
    truncate_chars(out.trim_end(), max_chars)
}

/// Build a compact, source-cited bundle about `topic` for another model.
/// `token_budget` is approximate (4 characters per token).
pub fn context_pack(
    workspace: &Path,
    today: i64,
    topic: &str,
    purpose: Option<&str>,
    token_budget: usize,
) -> Result<Value, String> {
    let terms = topic_terms(topic);
    if terms.is_empty() {
        return Err("topic needs at least one word of 3+ characters".into());
    }
    let budget_chars = token_budget.clamp(200, 50_000) * 4;
    let mut pack = String::new();
    let mut sources: Vec<String> = Vec::new();
    let mentions = |text: &str| count_hits(&text.to_lowercase(), &terms) > 0;

    pack.push_str(&format!("# Context pack: {}\n\n", topic.trim()));
    pack.push_str(&format!("- Date: {}\n", format_date(today)));
    if let Some(p) = purpose.filter(|p| !p.trim().is_empty()) {
        pack.push_str(&format!("- Purpose: {}\n", p.trim()));
    }
    pack.push('\n');

    let objects = load_objects(workspace, None);

    let goals: Vec<&MemoryObject> = objects
        .iter()
        .filter(|o| o.kind == "goal" && mentions(&format!("{} {}", o.title, o.body)))
        .collect();
    if !goals.is_empty() {
        pack.push_str("## Related goals\n\n");
        for g in &goals {
            let why = fm_str(&g.frontmatter, "why").unwrap_or_else(|| g.summary.clone());
            pack.push_str(&format!("- **{}** — {} (source: {})\n", g.title, why, g.rel_path));
            sources.push(g.rel_path.clone());
        }
        pack.push('\n');
    }

    let loops: Vec<OpenLoop> = open_loops(workspace, today, &LoopFilter::default())
        .into_iter()
        .filter(|l| {
            mentions(&format!(
                "{} {} {}",
                l.title,
                l.person.as_deref().unwrap_or(""),
                l.goal.as_deref().unwrap_or("")
            ))
        })
        .collect();
    if !loops.is_empty() {
        pack.push_str("## Open commitments\n\n");
        for l in &loops {
            let due = match (&l.due, l.overdue) {
                (Some(d), true) => format!(" — due {d} (OVERDUE)"),
                (Some(d), false) => format!(" — due {d}"),
                (None, _) => String::new(),
            };
            let who = l.person.as_ref().map(|p| format!(" — with {p}")).unwrap_or_default();
            pack.push_str(&format!("- {}{due}{who} (source: {})\n", l.title, l.path));
            sources.push(l.path.clone());
        }
        pack.push('\n');
    }

    let opps: Vec<Opportunity> = opportunities(workspace, today, &OpportunityFilter::default())
        .into_iter()
        .filter(|o| {
            mentions(&format!(
                "{} {} {}",
                o.title,
                o.why.as_deref().unwrap_or(""),
                o.goal.as_deref().unwrap_or("")
            ))
        })
        .collect();
    if !opps.is_empty() {
        pack.push_str("## Opportunities\n\n");
        for o in &opps {
            let dl = o.deadline.as_ref().map(|d| format!(" — deadline {d}")).unwrap_or_default();
            pack.push_str(&format!(
                "- {} (score {}){dl} (source: {})\n",
                o.title, o.score, o.path
            ));
            sources.push(o.path.clone());
        }
        pack.push('\n');
    }

    // Evidence: the notes that talk about the topic most, title hits weighted.
    let mut ranked: Vec<(usize, u64, PathBuf, String, String)> = Vec::new();
    for path in crate::privacy::walk(workspace).into_iter() {
        let Ok(raw) = std::fs::read_to_string(&path) else { continue };
        let (_, body) = workspace::split_front_matter(&raw);
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
        let score = count_hits(&stem.to_lowercase(), &terms) * 5
            + count_hits(&body.to_lowercase(), &terms).min(20);
        if score == 0 {
            continue;
        }
        let mtime = std::fs::metadata(&path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        ranked.push((score, mtime, path.clone(), stem, body.to_string()));
    }
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    let mut evidence_count = 0usize;
    if !ranked.is_empty() {
        pack.push_str("## Evidence\n\n");
        for (_, _, path, stem, body) in ranked.iter().take(25) {
            let rel = rel_of(workspace, path);
            let block = format!("### {stem}\n\nSource: {rel}\n\n{}\n\n", excerpt(body, &terms, 700));
            if pack.chars().count() + block.chars().count() > budget_chars {
                break;
            }
            pack.push_str(&block);
            sources.push(rel);
            evidence_count += 1;
        }
    }

    let truncated = pack.chars().count() > budget_chars;
    if truncated {
        pack = truncate_chars(&pack, budget_chars);
    }
    sources.dedup();
    let mut seen = std::collections::HashSet::new();
    sources.retain(|s| seen.insert(s.clone()));

    Ok(serde_json::json!({
        "pack": pack,
        "approx_tokens": pack.chars().count() / 4,
        "token_budget": budget_chars / 4,
        "truncated": truncated,
        "counts": {
            "goals": goals.len(),
            "open_commitments": loops.len(),
            "opportunities": opps.len(),
            "evidence_notes": evidence_count,
            "matching_notes_total": ranked.len(),
        },
        "sources": sources,
    }))
}

// ---------------------------------------------------------------------------
// Writes (callers gate these behind --allow-write)
// ---------------------------------------------------------------------------

pub fn slugify(s: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in s.trim().chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
            dash = false;
        } else if !out.is_empty() && !dash {
            out.push('-');
            dash = true;
        }
        if out.chars().count() >= 60 {
            break;
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() { "note".into() } else { out }
}

/// A double-quoted YAML scalar. JSON string syntax is valid YAML, which gets
/// us correct escaping of quotes, colons and newlines for free.
pub(crate) fn yaml_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// First free `dir/<slug>.md`, then `<slug>-2.md`, … so nothing is overwritten.
fn unique_path(dir: &Path, slug: &str) -> PathBuf {
    let first = dir.join(format!("{slug}.md"));
    if !first.exists() {
        return first;
    }
    (2u32..)
        .map(|n| dir.join(format!("{slug}-{n}.md")))
        .find(|p| !p.exists())
        .expect("an unused file name exists")
}

pub(crate) fn write_new(workspace: &Path, dir: &str, slug: &str, content: &str) -> Result<String, String> {
    let ws = workspace
        .canonicalize()
        .map_err(|e| format!("workspace not accessible: {e}"))?;
    let folder = ws.join(dir);
    std::fs::create_dir_all(&folder).map_err(|e| format!("mkdir {}: {e}", folder.display()))?;
    // The folder now exists, so canonicalising catches a symlink that points
    // outside the workspace before anything is written through it.
    let folder = folder.canonicalize().map_err(|e| e.to_string())?;
    if !folder.starts_with(&ws) {
        return Err(format!("{dir} resolves outside the workspace"));
    }
    let path = unique_path(&folder, slug);
    std::fs::write(&path, content).map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(rel_of(&ws, &path))
}

pub struct NewCapture<'a> {
    pub content: &'a str,
    pub title: Option<&'a str>,
    pub source: Option<&'a str>,
    pub tags: &'a [String],
}

/// Drop a raw thought into the inbox for later triage.
pub fn create_capture(workspace: &Path, c: &NewCapture) -> Result<String, String> {
    if c.content.trim().is_empty() {
        return Err("content must not be empty".into());
    }
    let today = format_date(today_days());
    let first_line = c.content.lines().find(|l| !l.trim().is_empty()).unwrap_or("capture");
    let title = c
        .title
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| first_line.trim_start_matches('#').trim().chars().take(60).collect());
    let mut fm = format!("---\ntitle: {}\ninbox: true\ncreated: {today}\n", yaml_str(&title));
    if let Some(s) = c.source.map(str::trim).filter(|s| !s.is_empty()) {
        fm.push_str(&format!("source: {}\n", yaml_str(s)));
    }
    let tags: Vec<String> = c
        .tags
        .iter()
        .map(|t| t.trim().trim_start_matches('#').to_string())
        .filter(|t| !t.is_empty())
        .collect();
    if !tags.is_empty() {
        let list: Vec<String> = tags.iter().map(|t| yaml_str(t)).collect();
        fm.push_str(&format!("tags: [{}]\n", list.join(", ")));
    }
    fm.push_str("---\n\n");
    let body = format!("{fm}{}\n", c.content.trim_end());
    write_new(workspace, INBOX_DIR, &format!("{today}-{}", slugify(&title)), &body)
}

/// What a create call returns.
#[derive(Debug, Clone, Serialize)]
pub struct Created {
    /// Workspace-relative path of the new note.
    pub path: String,
    /// `true` when `source_quote` was found word for word in the source
    /// note. `false` when a quote was given but the source is not a note in
    /// the vault (an email, a call), so it could not be checked. Absent
    /// when no quote was given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_verified: Option<bool>,
    /// The note made for a person this commitment names for the first
    /// time (`brain/people/...`). Absent when they already had one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person_note: Option<String>,
}

/// A name as a wikilink. A file path loses its Markdown extension, because
/// that is how the editor writes and resolves links: `Daily/2026-12-01.md`
/// becomes `[[Daily/2026-12-01]]`.
fn as_link(s: &str) -> String {
    let t = strip_link(s).replace('\\', "/");
    let lower = t.to_lowercase();
    let t = [".md", ".markdown", ".mdown"]
        .iter()
        .find(|ext| lower.ends_with(*ext))
        .map(|ext| t[..t.len() - ext.len()].to_string())
        .unwrap_or(t);
    format!("[[{t}]]")
}

/// Resolve a path the caller supplied to an existing note inside the
/// workspace. Rejects `..`, and anything that ends up outside once symlinks
/// are followed (the comparison is made on canonical paths).
pub fn resolve_existing(workspace: &Path, input: &str) -> Result<PathBuf, String> {
    let ws = workspace
        .canonicalize()
        .map_err(|e| format!("workspace not accessible: {e}"))?;
    let shown = input.trim();
    let raw = Path::new(shown);
    if shown.is_empty() {
        return Err("path must not be empty".into());
    }
    // Checked on the text as well as on the parsed components: on Windows a
    // verbatim path is not normalised, so `..` in it is an ordinary name.
    if shown.split(['/', '\\']).any(|segment| segment == "..")
        || raw
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("path traversal (..) is not allowed".into());
    }
    let candidate = if raw.is_absolute() { raw.to_path_buf() } else { ws.join(raw) };
    let canon = candidate
        .canonicalize()
        .map_err(|_| format!("note not found: {shown}"))?;
    if !canon.starts_with(&ws) {
        return Err(format!("{shown} is outside the workspace"));
    }
    Ok(canon)
}

/// Find a note by the name an agent or a wikilink would use for it: a
/// workspace-relative path (with or without `.md`), or just the file stem.
/// An exact path wins over a stem match.
fn find_note(workspace: &Path, name: &str) -> Option<PathBuf> {
    let wanted = strip_link(name).replace('\\', "/").to_lowercase();
    let wanted = wanted.strip_suffix(".md").unwrap_or(&wanted).to_string();
    let wanted_stem = norm(wanted.rsplit('/').next().unwrap_or(&wanted));
    if wanted_stem.is_empty() {
        return None;
    }
    let mut by_stem: Option<PathBuf> = None;
    for path in crate::privacy::walk(workspace).into_iter() {
        let rel = rel_of(workspace, &path).to_lowercase();
        let rel_no_ext = rel.rsplit_once('.').map(|(a, _)| a).unwrap_or(&rel);
        if rel_no_ext == wanted {
            return Some(path);
        }
        if by_stem.is_none() {
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if norm(stem) == wanted_stem {
                by_stem = Some(path);
            }
        }
    }
    by_stem
}

/// Text reduced to what matters for "is this sentence in that note":
/// lower case, single spaces, straight quotes, no Markdown emphasis marks.
fn squash(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pending_space = false;
    for c in s.chars() {
        let c = match c {
            '\u{2018}' | '\u{2019}' => '\'',
            '\u{201C}' | '\u{201D}' => '"',
            other => other,
        };
        if matches!(c, '*' | '_' | '`' | '~') {
            continue;
        }
        if c.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.extend(c.to_lowercase());
    }
    out
}

/// A quote as it should be stored: one line, no leading `>`.
fn clean_quote(q: &str) -> String {
    q.trim()
        .trim_start_matches('>')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Check that a quoted sentence really is in the note it is said to come
/// from. This is the guard against an agent filing a promise nobody made.
///
/// - `Ok(None)`: no quote was given, nothing to check.
/// - `Ok(Some(true))`: the sentence is in the source note.
/// - `Ok(Some(false))`: the source is not a note in this vault, so the
///   sentence could not be checked. The caller records that.
/// - `Err`: the source note exists and does not contain the sentence.
pub fn check_quote(
    workspace: &Path,
    source: Option<&str>,
    quote: Option<&str>,
) -> Result<Option<bool>, String> {
    let Some(quote) = quote.map(clean_quote).filter(|q| !q.is_empty()) else {
        return Ok(None);
    };
    let Some(source) = source.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err("source_quote needs `source`: name the note the sentence came from".into());
    };
    let needle = squash(&quote);
    if needle.chars().count() < 8 {
        return Err("source_quote is too short to check; quote the whole sentence".into());
    }
    let Some(path) = find_note(workspace, source) else {
        return Ok(Some(false));
    };
    let raw = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    if squash(&raw).contains(&needle) {
        Ok(Some(true))
    } else {
        Err(format!(
            "the quoted sentence was not found in {}. Quote the source note word for word, or leave source_quote out.",
            rel_of(workspace, &path)
        ))
    }
}

/// Refuse a second live object of the same kind with the same title, so an
/// agent that reads the same note twice does not file the same thing twice.
fn reject_duplicate(workspace: &Path, kind: &str, title: &str, today: i64) -> Result<(), String> {
    let wanted = norm(title);
    for o in load_objects(workspace, Some(kind)) {
        if norm(&o.title) != wanted {
            continue;
        }
        let live = match kind {
            "commitment" => commitment_is_open(&o, today) || o.status == "snoozed",
            _ => !matches!(o.status.as_str(), "acted" | "expired" | "dismissed"),
        };
        if live {
            return Err(format!("already recorded: {}", o.rel_path));
        }
    }
    Ok(())
}

/// Refuse an object read from a sentence that was already filed from the
/// same note, whatever became of the first one.
///
/// The title check above only stops a second *live* object. That is right
/// for something the user types twice ("call Ben" this week and again next
/// month), but not for an agent that re-reads a note: a recipe triggered by
/// every change to a daily note sees the same sentence again each time, and
/// would file the promise again as soon as the user marked it done or let
/// it go. A sentence in a note is one promise. If it was filed once, it is
/// recorded, and its status is the user's answer.
///
/// A proposal the user dismissed from the review queue, or an item they
/// took back with Undo (see `record_undone`), counts too: it is kept as a
/// dismissed review note for exactly this reason.
///
/// Needs both a source and a quote; without them there is nothing to match
/// on and the title check is all there is. A note deleted by hand leaves no
/// record, so it does not block.
fn reject_refiled(
    workspace: &Path,
    kind: &str,
    source: Option<&str>,
    quote: Option<&str>,
) -> Result<(), String> {
    let Some(quote) = quote.map(clean_quote).filter(|q| !q.is_empty()) else {
        return Ok(());
    };
    let Some(source) = source.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    // The same note can be named as a path, a stem or a wikilink.
    let wanted_quote = squash(&quote);
    let wanted_source = source_key(workspace, source);
    for o in load_objects(workspace, Some(kind)) {
        let same_quote =
            fm_str(&o.frontmatter, "source_quote").is_some_and(|q| squash(&q) == wanted_quote);
        if same_quote
            && fm_str(&o.frontmatter, "source").is_some_and(|s| source_key(workspace, &s) == wanted_source)
        {
            return Err(format!(
                "already recorded from this sentence: {} (status: {})",
                o.rel_path, o.status
            ));
        }
    }
    for (path, fm) in load_reviews(workspace) {
        let dismissed = fm_str(&fm, "status").is_some_and(|s| s.eq_ignore_ascii_case("dismissed"));
        if dismissed
            && fm_str(&fm, "proposed").as_deref() == Some(kind)
            && fm_str(&fm, "source_quote").is_some_and(|q| squash(&q) == wanted_quote)
            && fm_str(&fm, "source").is_some_and(|s| source_key(workspace, &s) == wanted_source)
        {
            return Err(format!(
                "already recorded from this sentence: {} (status: dismissed)",
                rel_of(workspace, &path)
            ));
        }
    }
    Ok(())
}

/// Keep a record that the user took back an item an agent filed, so the
/// same sentence is not filed again the next time its note changes.
///
/// `raw` is the item's note as it was before Undo removed it. The record
/// is a review note marked `dismissed`, the same thing the user's own
/// "Dismiss" leaves behind. Returns its path, or `None` when there is
/// nothing to keep: not a commitment or opportunity, or no source and
/// quote to recognise the sentence by.
pub fn record_undone(workspace: &Path, raw: &str) -> Result<Option<String>, String> {
    let (fm_raw, _) = workspace::split_front_matter(raw);
    let Some(fm) = fm_raw.and_then(|f| serde_yaml::from_str::<Value>(&f).ok()) else {
        return Ok(None);
    };
    let Some(kind) = fm_str(&fm, "type").map(|k| k.to_lowercase()) else {
        return Ok(None);
    };
    if !matches!(kind.as_str(), "commitment" | "opportunity") {
        return Ok(None);
    }
    let quote = fm_str(&fm, "source_quote").map(|q| clean_quote(&q)).filter(|q| !q.is_empty());
    let source = fm_str(&fm, "source").filter(|s| !s.trim().is_empty());
    let (Some(quote), Some(source)) = (quote, source) else {
        return Ok(None);
    };
    let wanted_quote = squash(&quote);
    let wanted_source = source_key(workspace, &source);
    let already = load_reviews(workspace).into_iter().any(|(_, r)| {
        fm_str(&r, "status").is_some_and(|s| s.eq_ignore_ascii_case("dismissed"))
            && fm_str(&r, "proposed").as_deref() == Some(kind.as_str())
            && fm_str(&r, "source_quote").is_some_and(|q| squash(&q) == wanted_quote)
            && fm_str(&r, "source").is_some_and(|s| source_key(workspace, &s) == wanted_source)
    });
    if already {
        return Ok(None);
    }
    let title = fm_str(&fm, "title").filter(|t| !t.trim().is_empty()).unwrap_or_else(|| quote.clone());
    let today = format_date(today_days());
    let mut head = format!(
        "---\ntype: review\ntitle: {}\nstatus: dismissed\nproposed: {}\nreason: {}\ncreated: {}\nupdated: {}\nsource: {}\nsource_quote: {}\n",
        yaml_str(&title),
        kind,
        yaml_str("undone by the user"),
        today,
        today,
        yaml_str(&as_link(&source)),
        yaml_str(&quote)
    );
    if let Some(origin) = fm_str(&fm, "origin") {
        head.push_str(&format!("origin: {}\n", yaml_str(&origin)));
    }
    head.push_str("---\n\n");
    let body = format!(
        "{head}# {title}\n\n> {quote}\n\nFiled by an agent as a {kind} and taken back with Undo. Kept so the same sentence is not filed again.\n"
    );
    write_new(workspace, REVIEW_DIR, &slugify(&title), &body).map(Some)
}

/// Front-matter lines for a note an agent run filed: which run, and that
/// the user has not confirmed it yet. Briefs label such items "inferred".
pub(crate) fn push_origin(fm: &mut String, origin: Option<&str>) {
    if let Some(run) = origin.map(str::trim).filter(|r| !r.is_empty()) {
        // `ai_generated` is the machine-readable mark that a model, not the
        // user, wrote this note (the EU AI Act's transparency rule asks for
        // one). It stays when the user confirms the item: the words are
        // still the model's.
        fm.push_str(&format!("origin: {}\nconfirmed: false\nai_generated: true\n", yaml_str(run)));
    }
}

pub struct NewCommitment<'a> {
    pub title: &'a str,
    pub due: Option<&'a str>,
    pub person: Option<&'a str>,
    pub goal: Option<&'a str>,
    pub source: Option<&'a str>,
    /// The sentence the commitment was read from, word for word.
    pub source_quote: Option<&'a str>,
    pub notes: Option<&'a str>,
    pub confidence: Option<f64>,
    /// True when someone else owes the user: the note gets status `waiting`.
    pub waiting: bool,
    /// Id of the agent run that filed this, if one did. The note is then
    /// marked `confirmed: false` until the user has looked at it.
    pub origin: Option<&'a str>,
}

pub fn create_commitment(workspace: &Path, c: &NewCommitment) -> Result<Created, String> {
    create_commitment_inner(workspace, c, false)
}

/// `trusted` is set only when the user accepts a review item: the quote is
/// then recorded as unverified instead of refusing the item.
fn create_commitment_inner(workspace: &Path, c: &NewCommitment, trusted: bool) -> Result<Created, String> {
    let title = c.title.trim();
    if title.is_empty() {
        return Err("title must not be empty".into());
    }
    if let Some(d) = c.due {
        if parse_date(d).is_none() {
            return Err(format!("due must be YYYY-MM-DD, got {d:?}"));
        }
    }
    let today = today_days();
    reject_duplicate(workspace, "commitment", title, today)?;
    reject_refiled(workspace, "commitment", c.source, c.source_quote)?;
    let source_verified = match check_quote(workspace, c.source, c.source_quote) {
        Err(_) if trusted => Some(false),
        checked => checked?,
    };
    let quote = c.source_quote.map(clean_quote).filter(|q| !q.is_empty());

    let status = if c.waiting { "waiting" } else { "open" };
    let mut fm = format!(
        "---\ntype: commitment\ntitle: {}\nstatus: {status}\ncreated: {}\n",
        yaml_str(title),
        format_date(today)
    );
    if let Some(d) = c.due {
        fm.push_str(&format!("due: {}\n", &d.trim()[..10]));
    }
    let goal = c.goal.map(|g| goal_name(workspace, g));
    for (key, value) in [("person", c.person), ("goal", goal.as_deref()), ("source", c.source)] {
        if let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) {
            fm.push_str(&format!("{key}: {}\n", yaml_str(&as_link(v))));
        }
    }
    if let Some(q) = &quote {
        fm.push_str(&format!("source_quote: {}\n", yaml_str(q)));
    }
    if let Some(conf) = c.confidence {
        fm.push_str(&format!("confidence: {}\n", conf.clamp(0.0, 1.0)));
    }
    push_origin(&mut fm, c.origin);
    fm.push_str("---\n\n");

    let mut body = format!("{fm}# {title}\n");
    if let Some(q) = &quote {
        body.push_str(&format!("\n> {q}\n"));
    }
    if let Some(n) = c.notes.map(str::trim).filter(|n| !n.is_empty()) {
        body.push_str(&format!("\n{n}\n"));
    }
    let path = write_new(workspace, &format!("{BRAIN_DIR}/commitments"), &slugify(title), &body)?;
    // A person named for the first time gets a note of their own. Failing
    // to make it never fails the commitment.
    let person_note = c
        .person
        .and_then(|p| crate::people::ensure_person(workspace, p, c.origin).ok().flatten());
    Ok(Created { path, source_verified, person_note })
}

pub struct NewOpportunity<'a> {
    pub title: &'a str,
    pub deadline: Option<&'a str>,
    /// Upside if it works out, 1-10.
    pub value: Option<f64>,
    /// Work needed to act on it, 1-10.
    pub effort: Option<f64>,
    pub goal: Option<&'a str>,
    pub why: Option<&'a str>,
    pub next_action: Option<&'a str>,
    pub source: Option<&'a str>,
    /// The sentence the opportunity was read from, word for word.
    pub source_quote: Option<&'a str>,
    pub confidence: Option<f64>,
    /// Id of the agent run that filed this, if one did.
    pub origin: Option<&'a str>,
}

pub fn create_opportunity(workspace: &Path, o: &NewOpportunity) -> Result<Created, String> {
    create_opportunity_inner(workspace, o, false)
}

fn create_opportunity_inner(workspace: &Path, o: &NewOpportunity, trusted: bool) -> Result<Created, String> {
    let title = o.title.trim();
    if title.is_empty() {
        return Err("title must not be empty".into());
    }
    if let Some(d) = o.deadline {
        if parse_date(d).is_none() {
            return Err(format!("deadline must be YYYY-MM-DD, got {d:?}"));
        }
    }
    for (name, v) in [("value", o.value), ("effort", o.effort)] {
        if let Some(n) = v {
            if !(1.0..=10.0).contains(&n) {
                return Err(format!("{name} must be between 1 and 10, got {n}"));
            }
        }
    }
    let today = today_days();
    reject_duplicate(workspace, "opportunity", title, today)?;
    reject_refiled(workspace, "opportunity", o.source, o.source_quote)?;
    let source_verified = match check_quote(workspace, o.source, o.source_quote) {
        Err(_) if trusted => Some(false),
        checked => checked?,
    };
    let quote = o.source_quote.map(clean_quote).filter(|q| !q.is_empty());

    let mut fm = format!(
        "---\ntype: opportunity\ntitle: {}\nstatus: active\ncreated: {}\n",
        yaml_str(title),
        format_date(today)
    );
    if let Some(d) = o.deadline {
        fm.push_str(&format!("deadline: {}\n", &d.trim()[..10]));
    }
    for (key, v) in [("value", o.value), ("effort", o.effort)] {
        if let Some(n) = v {
            fm.push_str(&format!("{key}: {n}\n"));
        }
    }
    let goal = o.goal.map(|g| goal_name(workspace, g));
    for (key, value) in [("goal", goal.as_deref()), ("source", o.source)] {
        if let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) {
            fm.push_str(&format!("{key}: {}\n", yaml_str(&as_link(v))));
        }
    }
    for (key, value) in [("why", o.why), ("next_action", o.next_action)] {
        if let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) {
            fm.push_str(&format!("{key}: {}\n", yaml_str(v)));
        }
    }
    if let Some(q) = &quote {
        fm.push_str(&format!("source_quote: {}\n", yaml_str(q)));
    }
    if let Some(conf) = o.confidence {
        fm.push_str(&format!("confidence: {}\n", conf.clamp(0.0, 1.0)));
    }
    push_origin(&mut fm, o.origin);
    fm.push_str("---\n\n");

    let mut body = format!("{fm}# {title}\n");
    if let Some(q) = &quote {
        body.push_str(&format!("\n> {q}\n"));
    }
    let path = write_new(workspace, &format!("{BRAIN_DIR}/opportunities"), &slugify(title), &body)?;
    Ok(Created { path, source_verified, person_note: None })
}

// ---------------------------------------------------------------------------
// Review queue
// ---------------------------------------------------------------------------
//
// An agent proposes a commitment or an opportunity and a check refuses it:
// the quoted sentence is not in the source note, the date cannot be read, a
// score is out of range. Refusing is right, because nothing unverified
// should enter memory by itself. Forgetting it is not: the promise may be
// real and only badly quoted. So what was refused, and was not filed some
// other way by the end of the run, is kept as a review item under
// `brain/review/`. It is a plain note (`type: review`), not a memory
// object: it never shows up as an open loop or in a ranking.
//
// Only a person resolves a review item. Accepting files it without the
// check that failed; there is deliberately no agent tool for that, since an
// agent that could accept its own refused proposals would have no checks.

/// Where review items live.
pub const REVIEW_DIR: &str = "brain/review";

/// Is a refused create call worth a person's look? Not when the item is
/// simply recorded already, and not when there is no title to show.
pub fn refusal_is_reviewable(err: &str) -> bool {
    !(err.starts_with("already recorded")
        || err.starts_with("title must not be empty")
        || err.starts_with("title: required"))
}

pub struct NewReview<'a> {
    /// What the agent tried to file: `commitment` or `opportunity`.
    pub proposed: &'a str,
    /// Why it was refused, in the words the tool used.
    pub reason: &'a str,
    /// The arguments of the refused call, as the agent gave them.
    pub args: &'a Value,
    /// Id of the agent run that proposed it.
    pub origin: Option<&'a str>,
}

const REVIEW_TEXT_KEYS: &[&str] = &["due", "deadline", "person", "goal", "why", "next_action", "notes"];
const REVIEW_NUM_KEYS: &[&str] = &["value", "effort", "confidence"];

fn arg_text<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn arg_num(args: &Value, key: &str) -> Option<f64> {
    match args.get(key)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.trim().eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// The note a source names, as a comparable key. A path, a stem and a
/// wikilink to the same note give the same key.
fn source_key(workspace: &Path, source: &str) -> String {
    match find_note(workspace, source) {
        Some(path) => rel_of(workspace, &path),
        None => norm(&as_link(source)),
    }
}

/// Every review note, with its parsed front matter. Sorted by path.
fn load_reviews(workspace: &Path) -> Vec<(PathBuf, Value)> {
    let Ok(dir) = std::fs::read_dir(workspace.join(REVIEW_DIR)) else {
        return Vec::new();
    };
    let mut out: Vec<(PathBuf, Value)> = dir
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("md"))
        .filter_map(|path| {
            let raw = std::fs::read_to_string(&path).ok()?;
            let (fm_raw, _) = workspace::split_front_matter(&raw);
            let fm: Value = serde_yaml::from_str(&fm_raw?).ok()?;
            (fm_str(&fm, "type").as_deref() == Some("review")).then_some((path, fm))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Keep a refused proposal for a person to look at.
///
/// Returns the new note's path, or `None` when there is nothing to keep:
/// the item was filed after all (the agent corrected its call and tried
/// again), it is already waiting for review, or the user already answered
/// the same proposal from the same note. A dismissed item stays on disk for
/// exactly that reason: it is the record that stops the question coming
/// back every time the note changes.
pub fn file_review(workspace: &Path, r: &NewReview) -> Result<Option<String>, String> {
    if !matches!(r.proposed, "commitment" | "opportunity") {
        return Err(format!("a {:?} cannot be reviewed", r.proposed));
    }
    let Some(title) = arg_text(r.args, "title") else {
        return Ok(None);
    };
    let source = arg_text(r.args, "source");
    let quote = arg_text(r.args, "source_quote")
        .map(clean_quote)
        .filter(|q| !q.is_empty());

    let wanted = norm(title);
    if load_objects(workspace, Some(r.proposed))
        .iter()
        .any(|o| norm(&o.title) == wanted)
        || reject_refiled(workspace, r.proposed, source, quote.as_deref()).is_err()
    {
        return Ok(None);
    }
    for (_, fm) in load_reviews(workspace) {
        if fm_str(&fm, "proposed").as_deref() != Some(r.proposed) {
            continue;
        }
        let same_source = match (source, fm_str(&fm, "source")) {
            (Some(a), Some(b)) => source_key(workspace, a) == source_key(workspace, &b),
            (None, None) => true,
            _ => false,
        };
        let same_title = fm_str(&fm, "title").is_some_and(|t| norm(&t) == wanted);
        let same_quote = quote.as_ref().is_some_and(|q| {
            fm_str(&fm, "source_quote").is_some_and(|x| squash(&x) == squash(q))
        });
        if same_source && (same_title || same_quote) {
            return Ok(None);
        }
    }

    let mut fm = format!(
        "---\ntype: review\ntitle: {}\nstatus: pending\nproposed: {}\nreason: {}\ncreated: {}\n",
        yaml_str(title),
        r.proposed,
        yaml_str(r.reason.trim()),
        format_date(today_days())
    );
    if let Some(s) = source {
        fm.push_str(&format!("source: {}\n", yaml_str(&as_link(s))));
    }
    if let Some(q) = &quote {
        fm.push_str(&format!("source_quote: {}\n", yaml_str(q)));
    }
    for key in REVIEW_TEXT_KEYS {
        if let Some(v) = arg_text(r.args, key) {
            fm.push_str(&format!("{key}: {}\n", yaml_str(v)));
        }
    }
    for key in REVIEW_NUM_KEYS {
        if let Some(n) = arg_num(r.args, key) {
            fm.push_str(&format!("{key}: {n}\n"));
        }
    }
    if truthy(r.args.get("waiting")) {
        fm.push_str("waiting: true\n");
    }
    push_origin(&mut fm, r.origin);
    fm.push_str("---\n\n");

    let mut body = format!("{fm}# {title}\n");
    if let Some(q) = &quote {
        body.push_str(&format!("\n> {q}\n"));
    }
    body.push_str(&format!(
        "\nProposed as a new {}, but not filed: {}\n",
        r.proposed,
        r.reason.trim()
    ));
    write_new(workspace, REVIEW_DIR, &slugify(title), &body).map(Some)
}

/// The review items, oldest path first. Pending ones only, unless
/// `include_resolved` is set.
pub fn review_queue(workspace: &Path, include_resolved: bool) -> Vec<Value> {
    load_reviews(workspace)
        .into_iter()
        .filter_map(|(path, fm)| {
            let status = fm_str(&fm, "status")
                .unwrap_or_else(|| "pending".into())
                .to_lowercase();
            if !include_resolved && status != "pending" {
                return None;
            }
            let mut item = serde_json::Map::new();
            item.insert("path".into(), rel_of(workspace, &path).into());
            item.insert("status".into(), status.into());
            for key in ["title", "proposed", "reason", "created", "source", "source_quote", "origin", "accepted_as"]
                .iter()
                .chain(REVIEW_TEXT_KEYS)
            {
                if let Some(v) = fm_str(&fm, key) {
                    item.insert((*key).into(), v.into());
                }
            }
            for key in REVIEW_NUM_KEYS {
                if let Some(n) = fm_num(&fm, key) {
                    item.insert((*key).into(), n.into());
                }
            }
            if truthy(fm.get("waiting")) {
                item.insert("waiting".into(), true.into());
            }
            Some(Value::Object(item))
        })
        .collect()
}

/// Rewrite front-matter keys of a note in place, leaving the rest as it is.
pub(crate) fn update_fm(path: &Path, raw: &str, changes: &[(&str, Option<&str>)]) -> Result<(), String> {
    let newline = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let (fm, body) = workspace::split_front_matter(raw);
    let mut fm = fm
        .ok_or_else(|| "note has no front matter".to_string())?
        .replace("\r\n", "\n");
    for (key, value) in changes {
        fm = set_fm_key(&fm, key, *value);
    }
    let rebuilt = format!("---\n{}\n---\n", fm.trim_end()).replace('\n', newline) + body;
    std::fs::write(path, rebuilt).map_err(|e| e.to_string())
}

/// The user's answer to a review item: `accept` or `dismiss`.
///
/// Accepting files the item for real. The check that refused it is not
/// applied again, because the user has now looked at it; a quote that still
/// cannot be found is recorded as unverified, and a date or score that
/// cannot be used is left out. The duplicate checks still apply. Either
/// answer keeps the review note, marked with what was decided.
pub fn resolve_review(workspace: &Path, path: &Path, decision: &str) -> Result<Value, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let (fm_raw, _) = workspace::split_front_matter(&raw);
    let fm: Value = fm_raw
        .and_then(|f| serde_yaml::from_str(&f).ok())
        .ok_or_else(|| "not a review item".to_string())?;
    if fm_str(&fm, "type").as_deref() != Some("review") {
        return Err("not a review item (front matter needs `type: review`)".into());
    }
    let status = fm_str(&fm, "status")
        .unwrap_or_else(|| "pending".into())
        .to_lowercase();
    if status != "pending" {
        return Err(format!("this item was already {status}"));
    }
    let rel = rel_of(workspace, path);
    let today = format_date(today_days());

    match decision.trim().to_lowercase().as_str() {
        "dismiss" => {
            update_fm(path, &raw, &[("status", Some("dismissed")), ("updated", Some(&today))])?;
            Ok(serde_json::json!({ "ok": true, "path": rel, "status": "dismissed" }))
        }
        "accept" => {
            let title = fm_str(&fm, "title").ok_or_else(|| "review item has no title".to_string())?;
            let get = |key: &str| fm_str(&fm, key);
            let date = |key: &str| get(key).filter(|d| parse_date(d).is_some());
            let score = |key: &str| fm_num(&fm, key).filter(|n| (1.0..=10.0).contains(n));
            let (person, goal, source, quote) = (get("person"), get("goal"), get("source"), get("source_quote"));
            let created = match get("proposed").as_deref() {
                Some("commitment") => {
                    let (due, notes) = (date("due"), get("notes"));
                    create_commitment_inner(
                        workspace,
                        &NewCommitment {
                            title: &title,
                            due: due.as_deref(),
                            person: person.as_deref(),
                            goal: goal.as_deref(),
                            source: source.as_deref(),
                            source_quote: quote.as_deref(),
                            notes: notes.as_deref(),
                            confidence: fm_num(&fm, "confidence"),
                            waiting: truthy(fm.get("waiting")),
                            origin: None,
                        },
                        true,
                    )?
                }
                Some("opportunity") => {
                    let (deadline, why, next_action) = (date("deadline"), get("why"), get("next_action"));
                    create_opportunity_inner(
                        workspace,
                        &NewOpportunity {
                            title: &title,
                            deadline: deadline.as_deref(),
                            value: score("value"),
                            effort: score("effort"),
                            goal: goal.as_deref(),
                            why: why.as_deref(),
                            next_action: next_action.as_deref(),
                            source: source.as_deref(),
                            source_quote: quote.as_deref(),
                            confidence: fm_num(&fm, "confidence"),
                            origin: None,
                        },
                        true,
                    )?
                }
                other => return Err(format!("review item proposes {other:?}, which cannot be filed")),
            };
            update_fm(
                path,
                &raw,
                &[
                    ("status", Some("accepted")),
                    ("accepted_as", Some(&yaml_str(&created.path))),
                    ("updated", Some(&today)),
                ],
            )?;
            Ok(serde_json::json!({
                "ok": true,
                "path": rel,
                "status": "accepted",
                "created": created.path,
                "source_verified": created.source_verified,
            }))
        }
        other => Err(format!("decision must be accept or dismiss, got {other:?}")),
    }
}

// ---------------------------------------------------------------------------
// Feedback
// ---------------------------------------------------------------------------
//
// What the user says about an item the brief showed them. It is written
// into the item's own front matter, so it is part of the note, travels with
// the vault and needs no separate store: every number about how well the
// agents are doing can be worked out again by reading the notes.
//
// Like accepting a review item, this is the user's judgement. It is offered
// to the app's screens only, never to an agent as a tool.

/// The answers the user can give.
pub const FEEDBACK: &[&str] = &["done", "useful", "wrong", "later", "let_go"];

/// Record the user's answer about a commitment or an opportunity.
///
///   - `done`: it is finished (an opportunity becomes `acted`).
///   - `useful`: right to show this; the item is the user's now, so it is
///     marked confirmed and is no longer labelled "inferred".
///   - `wrong`: this is not a real commitment or opportunity. It is closed,
///     and the note stays as the record that stops it being filed again.
///   - `later`: not now; it comes back tomorrow.
///   - `let_go`: real, but the user is dropping it.
pub fn give_feedback(workspace: &Path, path: &Path, feedback: &str) -> Result<Value, String> {
    let obj = load_one(workspace, path)
        .ok_or_else(|| "not a memory object (front matter needs `type: commitment|opportunity`)".to_string())?;
    let feedback = feedback.trim().to_lowercase();
    let closed = |commitment: &'static str, opportunity: &'static str| match obj.kind.as_str() {
        "commitment" => Ok(commitment),
        "opportunity" => Ok(opportunity),
        other => Err(format!("feedback {feedback:?} does not apply to a {other}")),
    };
    let today = today_days();
    let today_text = format_date(today);
    let tomorrow = format_date(today + 1);

    // (status, snooze_until, feedback to record, confirmed)
    let (status, snooze, record, confirmed): (Option<&str>, Option<&str>, Option<&str>, bool) =
        match feedback.as_str() {
            "done" => (Some(closed("done", "acted")?), None, None, true),
            "useful" => {
                closed("", "")?;
                (None, None, Some("useful"), true)
            }
            "wrong" => (Some(closed("dropped", "dismissed")?), None, Some("wrong"), false),
            "let_go" => (Some(closed("dropped", "dismissed")?), None, Some("let_go"), true),
            "later" => {
                closed("", "")?;
                (Some("snoozed"), Some(tomorrow.as_str()), None, false)
            }
            other => {
                return Err(format!(
                    "unknown feedback {other:?}. Use one of: {}",
                    FEEDBACK.join(", ")
                ))
            }
        };

    let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    // How often this item has been put off. Three of them on the work for
    // one goal is what makes the weekly review ask about the goal.
    let put_off = (fm_num(&obj.frontmatter, "snoozed_times").unwrap_or(0.0) as i64 + 1).to_string();
    let mut changes: Vec<(&str, Option<&str>)> = Vec::new();
    if let Some(s) = status {
        changes.push(("status", Some(s)));
        // Leaving "snoozed" clears the date it was waiting for.
        changes.push(("snooze_until", snooze));
    }
    if feedback == "later" {
        changes.push(("snoozed_times", Some(&put_off)));
    }
    if let Some(r) = record {
        changes.push(("feedback", Some(r)));
        changes.push(("feedback_at", Some(&today_text)));
    }
    if confirmed {
        changes.push(("confirmed", Some("true")));
    }
    changes.push(("updated", Some(&today_text)));
    update_fm(path, &raw, &changes)?;

    Ok(serde_json::json!({
        "ok": true,
        "path": obj.rel_path,
        "kind": obj.kind,
        "feedback": feedback,
        "status": status.unwrap_or(if obj.status.is_empty() { "open" } else { obj.status.as_str() }),
        "snooze_until": snooze,
    }))
}

/// How the items that agents filed have fared with the user. Counted from
/// the notes themselves (an agent-filed note carries `origin`).
///
/// `precision` is the share judged right among those the user has judged:
/// kept / (kept + wrong). It is `null` until something has been judged.
pub fn feedback_summary(workspace: &Path) -> Value {
    let (mut found, mut kept, mut wrong, mut let_go) = (0u32, 0u32, 0u32, 0u32);
    for o in load_objects(workspace, None) {
        if !matches!(o.kind.as_str(), "commitment" | "opportunity")
            || fm_str(&o.frontmatter, "origin").is_none()
        {
            continue;
        }
        found += 1;
        let confirmed = o
            .frontmatter
            .get("confirmed")
            .is_some_and(|v| v.as_bool() == Some(true) || v.as_str() == Some("true"));
        match fm_str(&o.frontmatter, "feedback").as_deref() {
            Some("wrong") => wrong += 1,
            Some("let_go") => let_go += 1,
            // Real, and the user dropped it: the agent was right to find it.
            _ if confirmed || matches!(o.status.as_str(), "done" | "acted") => kept += 1,
            _ => {}
        }
    }
    let right = kept + let_go;
    let judged = right + wrong;
    serde_json::json!({
        "agent_found": found,
        "kept": kept,
        "let_go": let_go,
        "wrong": wrong,
        "not_judged": found - judged,
        "precision": if judged == 0 { Value::Null } else {
            serde_json::json!((f64::from(right) / f64::from(judged) * 100.0).round() / 100.0)
        },
    })
}

// ---------------------------------------------------------------------------
// First-run setup: goals and what the user wants help with
// ---------------------------------------------------------------------------
//
// A goal is the user's own statement of what they are working towards. It
// is what "one action for your main goal" in the brief is measured against,
// so a vault with no goals gets a thinner brief. Goals are written by the
// user (the setup panel on Home), never by an agent: there is deliberately
// no agent tool for creating one.

/// A vault never needs more than a handful of goals at setup.
pub const SETUP_MAX_GOALS: usize = 3;
/// Where the user's own words about what they want help with are kept.
pub const PROFILE_NOTE: &str = "brain/about-me.md";

pub struct NewGoal<'a> {
    pub title: &'a str,
    /// Why it matters, in the user's words. Optional.
    pub why: Option<&'a str>,
}

/// Write a goal note under `brain/goals/`. Refuses an empty title and a
/// second goal with the same title, whatever its status.
pub fn create_goal(workspace: &Path, g: &NewGoal) -> Result<Created, String> {
    let title = g.title.trim();
    if title.is_empty() {
        return Err("title must not be empty".into());
    }
    if title.chars().count() > 160 {
        return Err("a goal should fit on one line (160 characters at most)".into());
    }
    let wanted = norm(title);
    if let Some(existing) = load_objects(workspace, Some("goal"))
        .into_iter()
        .find(|o| norm(&o.title) == wanted)
    {
        return Err(format!("already recorded: {}", existing.rel_path));
    }
    let why = g.why.map(str::trim).filter(|w| !w.is_empty());
    let mut fm = format!(
        "---\ntype: goal\ntitle: {}\nstatus: active\ncreated: {}\n",
        yaml_str(title),
        format_date(today_days())
    );
    if let Some(w) = why {
        fm.push_str(&format!("why: {}\n", yaml_str(w)));
    }
    fm.push_str("---\n\n");
    let mut body = format!("{fm}# {title}\n");
    if let Some(w) = why {
        body.push_str(&format!("\n{w}\n"));
    }
    let path = write_new(workspace, &format!("{BRAIN_DIR}/goals"), &slugify(title), &body)?;
    Ok(Created { path, source_verified: None, person_note: None })
}

/// Save what the user said they keep losing track of, as a plain note of
/// their own. Saving again replaces the text and nothing else in the note.
pub fn save_profile(workspace: &Path, losing_track_of: &str) -> Result<String, String> {
    let text = losing_track_of.trim();
    if text.is_empty() {
        return Err("nothing to save".into());
    }
    let ws = workspace
        .canonicalize()
        .map_err(|e| format!("workspace not accessible: {e}"))?;
    let path = ws.join(PROFILE_NOTE);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    }
    let content = format!(
        "# About me\n\n## What I keep losing track of\n\n{text}\n"
    );
    std::fs::write(&path, content).map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(PROFILE_NOTE.to_string())
}

/// What the setup panel needs to know about a vault: is there anything of
/// the user's own in it yet?
pub fn setup_state(workspace: &Path) -> Value {
    let objects = load_objects(workspace, None);
    let count = |kind: &str| objects.iter().filter(|o| o.kind == kind).count();
    let goals: Vec<Value> = objects
        .iter()
        .filter(|o| o.kind == "goal")
        .map(|o| serde_json::json!({ "title": o.title, "path": o.rel_path, "status": o.status }))
        .collect();
    serde_json::json!({
        "goals": goals,
        "commitments": count("commitment"),
        "opportunities": count("opportunity"),
        "has_profile": workspace.join(PROFILE_NOTE).is_file(),
    })
}

/// Statuses each kind accepts in `set_status`.
pub fn allowed_statuses(kind: &str) -> &'static [&'static str] {
    match kind {
        "commitment" => &["open", "waiting", "snoozed", "done", "dropped"],
        "opportunity" => &["active", "snoozed", "acted", "expired", "dismissed"],
        "goal" => &["active", "paused", "done", "dropped"],
        _ => &["active", "archived"],
    }
}

/// Replace `key: …` inside a front-matter block, or append it. Line based on
/// purpose: it leaves every other line, comment and ordering exactly as the
/// user wrote it. `None` removes the key.
fn set_fm_key(yaml: &str, key: &str, value: Option<&str>) -> String {
    let prefix = format!("{key}:");
    let mut lines: Vec<String> = Vec::new();
    let mut done = false;
    for line in yaml.lines() {
        if line.starts_with(&prefix) {
            if let (Some(v), false) = (value, done) {
                lines.push(format!("{key}: {v}"));
            }
            done = true;
        } else {
            lines.push(line.to_string());
        }
    }
    if let (Some(v), false) = (value, done) {
        lines.push(format!("{key}: {v}"));
    }
    lines.join("\n")
}

/// Change the status of a memory object in place. `path` must already be a
/// resolved, in-workspace path (the tool layer runs it through `safety`).
pub fn set_status(
    workspace: &Path,
    path: &Path,
    status: &str,
    snooze_until: Option<&str>,
) -> Result<Value, String> {
    let obj = load_one(workspace, path)
        .ok_or_else(|| "not a memory object (front matter needs `type: commitment|opportunity|goal|person`)".to_string())?;
    let status = status.trim().to_lowercase();
    let allowed = allowed_statuses(&obj.kind);
    if !allowed.contains(&status.as_str()) {
        return Err(format!(
            "status {status:?} is not valid for a {}. Use one of: {}",
            obj.kind,
            allowed.join(", ")
        ));
    }
    let until = match (status.as_str(), snooze_until) {
        ("snoozed", Some(d)) if parse_date(d).is_some() => Some(d.trim()[..10].to_string()),
        ("snoozed", Some(d)) => return Err(format!("snooze_until must be YYYY-MM-DD, got {d:?}")),
        ("snoozed", None) => return Err("snoozed needs snooze_until (YYYY-MM-DD)".into()),
        _ => None,
    };

    let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let newline = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let (fm, body) = workspace::split_front_matter(&raw);
    let fm = fm.ok_or_else(|| "note has no front matter".to_string())?;
    let fm = fm.replace("\r\n", "\n");
    let fm = set_fm_key(&fm, "status", Some(&status));
    let fm = set_fm_key(&fm, "snooze_until", until.as_deref());
    let fm = set_fm_key(&fm, "updated", Some(&format_date(today_days())));
    let rebuilt = format!("---\n{}\n---\n", fm.trim_end()).replace('\n', newline) + body;
    std::fs::write(path, rebuilt).map_err(|e| e.to_string())?;

    Ok(serde_json::json!({
        "ok": true,
        "path": obj.rel_path,
        "kind": obj.kind,
        "previous_status": if obj.status.is_empty() { Value::Null } else { Value::String(obj.status) },
        "status": status,
        "snooze_until": until,
    }))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn vault(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "prodigy-memory-{label}-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn put(root: &Path, rel: &str, content: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }

    const TODAY: &str = "2026-12-01";
    fn today() -> i64 {
        parse_date(TODAY).unwrap()
    }

    #[test]
    fn dates_round_trip_and_reject_garbage() {
        for d in ["1970-01-01", "2000-02-29", "2026-12-01", "2031-12-31"] {
            assert_eq!(format_date(parse_date(d).unwrap()), d);
        }
        assert_eq!(parse_date("1970-01-01"), Some(0));
        assert_eq!(parse_date("2026-12-05T09:00").map(format_date).as_deref(), Some("2026-12-05"));
        assert_eq!(parse_date("2026-12-02").unwrap() - parse_date("2026-11-30").unwrap(), 2);
        assert!(parse_date("next friday").is_none());
        assert!(parse_date("2026-13-01").is_none());
    }

    #[test]
    fn strip_link_handles_alias_and_heading() {
        assert_eq!(strip_link("[[Anna|A.]]"), "Anna");
        assert_eq!(strip_link("[[Launch beta#Plan]]"), "Launch beta");
        assert_eq!(strip_link("  plain  "), "plain");
    }

    #[test]
    fn open_loops_filters_sorts_and_flags_overdue() {
        let v = vault("loops");
        put(&v, "brain/commitments/send-deck.md",
            "---\ntype: commitment\nstatus: open\ndue: 2026-11-28\nperson: \"[[Anna]]\"\ngoal: \"[[Launch beta]]\"\n---\n# Send deck to Anna\n");
        put(&v, "brain/commitments/intro.md",
            "---\ntype: commitment\ndue: 2026-12-10\nperson: \"[[Ben]]\"\n---\n# Intro Ben to Cara\n");
        put(&v, "brain/commitments/done.md",
            "---\ntype: commitment\nstatus: done\ndue: 2026-11-01\n---\n# Already done\n");
        put(&v, "brain/commitments/snoozed-future.md",
            "---\ntype: commitment\nstatus: snoozed\nsnooze_until: 2026-12-20\n---\n# Sleeping\n");
        put(&v, "brain/commitments/snoozed-past.md",
            "---\ntype: commitment\nstatus: snoozed\nsnooze_until: 2026-11-30\n---\n# Woke up\n");
        put(&v, "daily/today.md",
            "- [ ] Call the bank due: 2026-12-02\n- [x] Finished thing\n- [ ] Undated chore\n");

        let all = open_loops(&v, today(), &LoopFilter { include_tasks: true, ..Default::default() });
        let titles: Vec<&str> = all.iter().map(|l| l.title.as_str()).collect();
        assert_eq!(
            titles,
            vec![
                "Send deck to Anna",
                "Call the bank due: 2026-12-02",
                "Intro Ben to Cara",
                "Woke up",
                "Undated chore",
            ]
        );
        assert!(all[0].overdue);
        assert_eq!(all[0].days_until_due, Some(-3));
        assert_eq!(all[0].person.as_deref(), Some("Anna"));
        assert!(!all[2].overdue);
        assert_eq!(all[1].kind, "task");
        assert_eq!(all[1].line, Some(1));

        let no_tasks = open_loops(&v, today(), &LoopFilter::default());
        assert!(no_tasks.iter().all(|l| l.kind == "commitment"));

        let anna = open_loops(&v, today(), &LoopFilter { person: Some("anna"), include_tasks: true, ..Default::default() });
        assert_eq!(anna.len(), 1);

        let by_goal = open_loops(&v, today(), &LoopFilter { goal: Some("[[launch-beta]]"), ..Default::default() });
        assert_eq!(by_goal.len(), 1);

        let soon = open_loops(&v, today(), &LoopFilter { due_before: Some("2026-12-03"), include_tasks: true, ..Default::default() });
        assert_eq!(soon.len(), 2, "undated items are excluded by a due_before filter");
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn opportunities_are_scored_and_expired_ones_hidden() {
        let v = vault("opps");
        put(&v, "brain/opportunities/grant.md",
            "---\ntype: opportunity\nstatus: active\ndeadline: 2026-12-03\nvalue: 8\neffort: 4\ngoal: \"[[Launch beta]]\"\nwhy: Funding and network\n---\n# Founder grant\n");
        put(&v, "brain/opportunities/podcast.md",
            "---\ntype: opportunity\nvalue: 6\neffort: 2\n---\n# Podcast invite\n\nA warm intro from Dee.\n");
        put(&v, "brain/opportunities/old.md",
            "---\ntype: opportunity\ndeadline: 2026-11-20\nvalue: 9\neffort: 1\n---\n# Missed it\n");
        put(&v, "brain/opportunities/no.md",
            "---\ntype: opportunity\nstatus: dismissed\nvalue: 10\n---\n# Not for me\n");

        let live = opportunities(&v, today(), &OpportunityFilter::default());
        assert_eq!(live.len(), 2);
        assert_eq!(live[0].title, "Founder grant");
        assert_eq!(live[0].urgency, 3.0);
        assert_eq!(live[0].score, 9.0); // 8 - 4/2 + 3
        assert_eq!(live[0].days_left, Some(2));
        assert_eq!(live[1].score, 5.0); // 6 - 2/2 + 0
        assert_eq!(live[1].why.as_deref(), Some("A warm intro from Dee."));

        let with_expired = opportunities(&v, today(), &OpportunityFilter { include_expired: true, ..Default::default() });
        assert_eq!(with_expired.len(), 3);
        assert!(with_expired.iter().any(|o| o.expired && o.urgency == 0.0));

        let strong = opportunities(&v, today(), &OpportunityFilter { score_min: Some(6.0), ..Default::default() });
        assert_eq!(strong.len(), 1);
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn goal_context_gathers_linked_objects_and_notes() {
        let v = vault("goal");
        put(&v, "brain/goals/launch-beta.md",
            "---\ntype: goal\ntitle: Launch beta\nwhy: Prove people want this\nhorizon: 2027-Q1\n---\n# Launch beta\n\nShip to 100 users.\n");
        put(&v, "brain/commitments/send-deck.md",
            "---\ntype: commitment\ndue: 2026-12-04\ngoal: \"[[Launch beta]]\"\n---\n# Send deck\n");
        put(&v, "brain/opportunities/grant.md",
            "---\ntype: opportunity\ngoal: launch-beta\nvalue: 7\n---\n# Grant\n");
        put(&v, "notes/idea.md", "Thinking about [[launch-beta]] pricing.\n");
        put(&v, "notes/unrelated.md", "Nothing here.\n");

        let ctx = goal_context(&v, today(), "launch beta").unwrap();
        assert_eq!(ctx["goal"]["title"], "Launch beta");
        assert_eq!(ctx["goal"]["why"], "Prove people want this");
        assert_eq!(ctx["open_commitments"].as_array().unwrap().len(), 1);
        assert_eq!(ctx["opportunities"].as_array().unwrap().len(), 1);
        let linked = ctx["linked_notes"].as_array().unwrap();
        assert_eq!(linked.len(), 1);
        assert_eq!(linked[0]["path"], "notes/idea.md");

        assert!(goal_context(&v, today(), "brain/goals/launch-beta.md").is_ok());
        let err = goal_context(&v, today(), "world peace").unwrap_err();
        assert!(err.contains("Launch beta"), "error should list known goals: {err}");
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn a_private_note_is_invisible_to_the_memory_tools() {
        let v = vault("private");
        put(&v, "Daily/open.md", "- [ ] Call the bank\nThe beta needs a pricing page.\n");
        put(&v, "Daily/diary.md", "---\nai: never\n---\n- [ ] Book the clinic\nThe beta worries me more than I admit.\n");
        put(&v, "Health/plan.md", "- [ ] Refill the prescription\nNotes about the beta and my sleep.\n");
        put(&v, "brain/commitments/plain.md", "---\ntype: commitment\nstatus: open\n---\n# Send the deck\n");
        put(&v, "brain/commitments/secret.md", "---\ntype: commitment\nstatus: open\nai: never\n---\n# Pay the lawyer\n");
        crate::privacy::Privacy::of(vec!["Health".into()]).save(&v).unwrap();

        let filter = LoopFilter { include_tasks: true, ..Default::default() };
        let loops = open_loops(&v, today(), &filter);
        let mut titles: Vec<&str> = loops.iter().map(|l| l.title.as_str()).collect();
        titles.sort();
        assert_eq!(titles, vec!["Call the bank", "Send the deck"]);

        let pack = context_pack(&v, today(), "beta", None, 2000).unwrap();
        let text = pack["pack"].as_str().unwrap();
        assert!(text.contains("The beta needs a pricing page."), "{text}");
        assert!(!text.contains("worries me") && !text.contains("my sleep"), "{text}");
        let sources = pack["sources"].to_string();
        assert!(!sources.contains("diary") && !sources.contains("Health"), "{sources}");

        // A private note cannot be found by name, so nothing can be checked against it.
        assert!(find_note(&v, "Daily/open").is_some());
        assert!(find_note(&v, "Daily/diary").is_none());
        assert!(find_note(&v, "plan").is_none());
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn context_pack_cites_sources_and_respects_budget() {
        let v = vault("pack");
        put(&v, "brain/goals/launch-beta.md",
            "---\ntype: goal\nwhy: Prove demand for the beta\n---\n# Launch beta\n");
        put(&v, "brain/commitments/pricing.md",
            "---\ntype: commitment\ndue: 2026-11-20\n---\n# Send beta pricing to Anna\n");
        put(&v, "notes/beta-plan.md", "Intro line.\nThe beta needs onboarding.\nAfter line.\n\nUnrelated tail.\n");
        for i in 0..30 {
            put(&v, &format!("notes/filler-{i}.md"), &format!("Beta thought {i}. {}\n", "padding ".repeat(60)));
        }
        put(&v, "notes/other.md", "Gardening notes.\n");

        let pack = context_pack(&v, today(), "beta", Some("plan next week"), 2000).unwrap();
        let text = pack["pack"].as_str().unwrap();
        assert!(text.contains("# Context pack: beta"));
        assert!(text.contains("Purpose: plan next week"));
        assert!(text.contains("(OVERDUE)"));
        assert!(text.contains("The beta needs onboarding."));
        assert!(!text.contains("Unrelated tail."));
        assert!(!text.contains("Gardening"));
        let sources: Vec<&str> = pack["sources"].as_array().unwrap().iter().map(|s| s.as_str().unwrap()).collect();
        assert!(sources.contains(&"notes/beta-plan.md"), "title hits rank first: {sources:?}");
        assert!(sources.contains(&"brain/goals/launch-beta.md"));

        let small = context_pack(&v, today(), "beta", None, 200).unwrap();
        assert!(small["approx_tokens"].as_u64().unwrap() <= 210);
        assert!(
            small["counts"]["evidence_notes"].as_u64().unwrap()
                < small["counts"]["matching_notes_total"].as_u64().unwrap()
        );
        assert!(context_pack(&v, today(), "a b", None, 500).is_err());
        let _ = std::fs::remove_dir_all(&v);
    }

    fn promise(title: &'static str) -> NewCommitment<'static> {
        NewCommitment {
            title,
            due: None,
            person: None,
            goal: None,
            source: None,
            source_quote: None,
            notes: None,
            confidence: None,
            waiting: false,
            origin: None,
        }
    }

    #[test]
    fn capture_and_commitment_are_written_without_overwriting() {
        let v = vault("write");
        let c = NewCapture { content: "Call Dee about the podcast: \"soon\"", title: None, source: Some("chat"), tags: &["#idea".to_string()] };
        let first = create_capture(&v, &c).unwrap();
        let second = create_capture(&v, &c).unwrap();
        assert!(first.starts_with("inbox/"));
        assert_ne!(first, second, "a second capture must not overwrite the first");
        let raw = std::fs::read_to_string(v.join(&first)).unwrap();
        let (fm, body) = workspace::split_front_matter(&raw);
        let fm: Value = serde_yaml::from_str(&fm.unwrap()).unwrap();
        assert_eq!(fm["inbox"], true);
        assert_eq!(fm["source"], "chat");
        assert_eq!(fm["tags"][0], "idea");
        assert_eq!(fm["title"], "Call Dee about the podcast: \"soon\"");
        assert!(body.contains("Call Dee"));

        let made = create_commitment(&v, &NewCommitment {
            due: Some("2026-12-05"),
            person: Some("Anna"),
            goal: Some("[[Launch beta]]"),
            notes: Some("Promised on the call."),
            confidence: Some(0.9),
            ..promise("Send deck to Anna")
        }).unwrap();
        assert_eq!(made.path, "brain/commitments/send-deck-to-anna.md");
        assert_eq!(made.source_verified, None);
        let loops = open_loops(&v, today(), &LoopFilter::default());
        assert_eq!(loops.len(), 1);
        assert_eq!(loops[0].status, "open");
        assert_eq!(loops[0].due.as_deref(), Some("2026-12-05"));
        assert_eq!(loops[0].person.as_deref(), Some("Anna"));
        assert_eq!(loops[0].goal.as_deref(), Some("Launch beta"));

        let owed = create_commitment(&v, &NewCommitment { waiting: true, ..promise("Ben sends the contract") }).unwrap();
        let raw = std::fs::read_to_string(v.join(&owed.path)).unwrap();
        assert!(raw.contains("status: waiting"));

        assert!(create_commitment(&v, &NewCommitment { due: Some("tomorrow"), ..promise("Bad date") }).is_err());
        assert!(create_capture(&v, &NewCapture { content: "  ", title: None, source: None, tags: &[] }).is_err());
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn a_quoted_source_is_checked_word_for_word() {
        let v = vault("quote");
        put(&v, "Daily/2026-12-01.md",
            "# Monday\n\n- Call with Anna. I'll send **Anna** the deck\n  by Friday.\n");

        // Found, ignoring emphasis marks, the line break and letter case.
        let ok = create_commitment(&v, &NewCommitment {
            source: Some("[[2026-12-01]]"),
            source_quote: Some("i'll send Anna the deck by Friday."),
            ..promise("Send deck")
        }).unwrap();
        assert_eq!(ok.source_verified, Some(true));
        let raw = std::fs::read_to_string(v.join(&ok.path)).unwrap();
        let (fm, body) = workspace::split_front_matter(&raw);
        let fm: Value = serde_yaml::from_str(&fm.unwrap()).unwrap();
        assert_eq!(fm["source_quote"], "i'll send Anna the deck by Friday.");
        assert_eq!(fm["source"], "[[2026-12-01]]");
        assert!(body.contains("\n> i'll send Anna the deck by Friday.\n"));

        // An invented sentence is refused and nothing is written.
        let err = create_commitment(&v, &NewCommitment {
            source: Some("Daily/2026-12-01.md"),
            source_quote: Some("I will wire Anna ten thousand dollars"),
            ..promise("Wire money")
        }).unwrap_err();
        assert!(err.contains("not found in Daily/2026-12-01.md"), "{err}");
        assert!(!v.join("brain/commitments/wire-money.md").exists());

        // The source is not a note in the vault (an email, say): recorded,
        // and flagged as unverified.
        let ext = create_commitment(&v, &NewCommitment {
            source: Some("Email from Ben"),
            source_quote: Some("Please send the contract by Tuesday"),
            ..promise("Send contract")
        }).unwrap();
        assert_eq!(ext.source_verified, Some(false));

        // A quote with no source cannot be checked, so it is refused.
        assert!(create_commitment(&v, &NewCommitment {
            source_quote: Some("Please send the contract by Tuesday"),
            ..promise("No source")
        }).is_err());
        // Too short to mean anything.
        assert!(create_commitment(&v, &NewCommitment {
            source: Some("[[2026-12-01]]"),
            source_quote: Some("deck"),
            ..promise("Short quote")
        }).is_err());
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn links_are_written_the_way_the_editor_writes_them() {
        assert_eq!(as_link("Anna"), "[[Anna]]");
        assert_eq!(as_link("[[Launch beta|the beta]]"), "[[Launch beta]]");
        assert_eq!(as_link("Daily/2026-12-01.md"), "[[Daily/2026-12-01]]");
        assert_eq!(as_link("Daily\\2026-12-01.MD"), "[[Daily/2026-12-01]]");
        assert_eq!(as_link("Email from Ben"), "[[Email from Ben]]");
    }

    #[test]
    fn a_note_filed_by_an_agent_run_says_so() {
        let v = vault("origin");
        let by_agent = create_commitment(&v, &NewCommitment {
            origin: Some("20261201-073000-abcdef"),
            ..promise("Send deck")
        }).unwrap();
        let raw = std::fs::read_to_string(v.join(&by_agent.path)).unwrap();
        let (fm, _) = workspace::split_front_matter(&raw);
        let fm: Value = serde_yaml::from_str(&fm.unwrap()).unwrap();
        assert_eq!(fm["origin"], "20261201-073000-abcdef");
        assert_eq!(fm["confirmed"], false);

        let by_user = create_commitment(&v, &promise("Call Ben")).unwrap();
        let raw = std::fs::read_to_string(v.join(&by_user.path)).unwrap();
        assert!(!raw.contains("origin:") && !raw.contains("confirmed:"), "{raw}");
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn the_same_promise_is_not_filed_twice() {
        let v = vault("dup");
        let first = create_commitment(&v, &promise("Send deck to Anna")).unwrap();
        let err = create_commitment(&v, &promise("send deck to anna!")).unwrap_err();
        assert!(err.contains(&first.path), "{err}");

        // Once it is done, the same promise can be made again.
        set_status(&v, &v.join(&first.path), "done", None).unwrap();
        let again = create_commitment(&v, &promise("Send deck to Anna")).unwrap();
        assert_eq!(again.path, "brain/commitments/send-deck-to-anna-2.md");
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn an_item_taken_back_is_not_filed_again() {
        let v = vault("undone");
        put(&v, "Daily/2026-12-01.md", "# Monday\n\nI'll send Anna the deck by Friday.\n");
        let item = NewCommitment {
            source: Some("Daily/2026-12-01.md"),
            source_quote: Some("I'll send Anna the deck by Friday."),
            origin: Some("run-1"),
            ..promise("Send Anna the deck")
        };
        let first = create_commitment(&v, &item).unwrap();

        // Undo removes the file; before it does, the record is kept.
        let raw = std::fs::read_to_string(v.join(&first.path)).unwrap();
        std::fs::remove_file(v.join(&first.path)).unwrap();
        let kept = record_undone(&v, &raw).unwrap().expect("a record");
        assert!(kept.starts_with("brain/review/"), "{kept}");
        let note = std::fs::read_to_string(v.join(&kept)).unwrap();
        assert!(note.contains("status: dismissed") && note.contains("undone by the user"), "{note}");
        assert!(note.contains("origin: \"run-1\""), "{note}");

        // The note changes, an agent reads it again: refused, and no new
        // review item is asked for.
        let err = create_commitment(&v, &item).unwrap_err();
        assert!(err.contains("already recorded from this sentence") && err.contains("dismissed"), "{err}");
        assert!(!refusal_is_reviewable(&err));
        assert!(review_queue(&v, false).is_empty());

        // Undoing a second copy keeps no second record.
        assert_eq!(record_undone(&v, &raw).unwrap(), None);
        // Something that is not an item, or has no sentence to match, keeps none.
        assert_eq!(record_undone(&v, "---\ntype: brief\n---\n# Brief\n").unwrap(), None);
        assert_eq!(
            record_undone(&v, "---\ntype: commitment\ntitle: \"Call Ben\"\n---\n# Call Ben\n").unwrap(),
            None
        );

        // A proposal the user dismissed from the review queue blocks the same way.
        put(&v, "inbox/clip.md", "Applications for the founder grant close on 15 December.\n");
        let args = serde_json::json!({
            "title": "Apply for the founder grant",
            "source": "inbox/clip.md",
            "source_quote": "Applications for the founder grant close on 15 December.",
            "deadline": "someday"
        });
        let review = file_review(
            &v,
            &NewReview { proposed: "opportunity", reason: "deadline is not a date", args: &args, origin: None },
        )
        .unwrap()
        .unwrap();
        resolve_review(&v, &v.join(&review), "dismiss").unwrap();
        let err = create_opportunity(
            &v,
            &NewOpportunity {
                title: "Founder grant",
                deadline: None,
                value: None,
                effort: None,
                goal: None,
                why: None,
                next_action: None,
                source: Some("[[clip]]"),
                source_quote: Some("applications for the founder grant close on 15 December."),
                confidence: None,
                origin: None,
            },
        )
        .unwrap_err();
        assert!(err.contains(&review) && err.contains("dismissed"), "{err}");
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn a_sentence_is_filed_once_whatever_became_of_it() {
        let v = vault("refile");
        put(&v, "Daily/2026-12-01.md",
            "# Monday\n\nI'll send Anna the deck by Friday.\nI will also call Ben about the contract.\n");
        let from_note = |title: &'static str, source: &'static str, quote: &'static str| NewCommitment {
            source: Some(source),
            source_quote: Some(quote),
            ..promise(title)
        };
        let first = create_commitment(
            &v,
            &from_note("Send Anna the deck", "Daily/2026-12-01.md", "I'll send Anna the deck by Friday."),
        )
        .unwrap();

        // The user sends the deck and marks it done. The note changes and an
        // agent reads it again. Same sentence, same title: still refused.
        set_status(&v, &v.join(&first.path), "done", None).unwrap();
        let err = create_commitment(
            &v,
            &from_note("Send Anna the deck", "Daily/2026-12-01.md", "I'll send Anna the deck by Friday."),
        )
        .unwrap_err();
        assert!(err.contains(&first.path) && err.contains("done"), "{err}");

        // Worded differently, the note named as a link, the quote in other
        // letter case and spacing: it is still the same sentence.
        let err = create_commitment(
            &v,
            &from_note("Deck for Anna", "[[2026-12-01]]", "i'll send  Anna the deck by friday."),
        )
        .unwrap_err();
        assert!(err.contains("already recorded from this sentence"), "{err}");

        // Another sentence in the same note is a different promise.
        let other = create_commitment(
            &v,
            &from_note("Call Ben about the contract", "Daily/2026-12-01.md", "I will also call Ben about the contract."),
        )
        .unwrap();
        assert_eq!(other.source_verified, Some(true));

        // The same words in another note are a new promise too.
        put(&v, "Daily/2026-12-08.md", "I'll send Anna the deck by Friday.\n");
        create_commitment(
            &v,
            &from_note("Send Anna the deck", "Daily/2026-12-08.md", "I'll send Anna the deck by Friday."),
        )
        .unwrap();

        // Opportunities follow the same rule.
        put(&v, "inbox/clip.md", "Applications for the founder grant close on 15 December.\n");
        let opp = |title: &'static str| NewOpportunity {
            title,
            deadline: None,
            value: None,
            effort: None,
            goal: None,
            why: None,
            next_action: None,
            source: Some("inbox/clip.md"),
            source_quote: Some("Applications for the founder grant close on 15 December."),
            confidence: None,
            origin: None,
        };
        let made = create_opportunity(&v, &opp("Founder grant")).unwrap();
        set_status(&v, &v.join(&made.path), "dismissed", None).unwrap();
        let err = create_opportunity(&v, &opp("Grant for founders")).unwrap_err();
        assert!(err.contains(&made.path) && err.contains("dismissed"), "{err}");
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn only_refusals_worth_a_look_are_reviewable() {
        let v = vault("reviewable");
        put(&v, "Daily/2026-12-01.md", "I'll send Anna the deck by Friday.\n");
        create_commitment(&v, &promise("Send deck")).unwrap();

        // Already there: nothing to review.
        let dup = create_commitment(&v, &promise("send deck")).unwrap_err();
        assert!(!refusal_is_reviewable(&dup), "{dup}");
        let empty = create_commitment(&v, &promise("  ")).unwrap_err();
        assert!(!refusal_is_reviewable(&empty), "{empty}");
        assert!(!refusal_is_reviewable("title: required"));

        // A promise that may be real but failed a check.
        let invented = create_commitment(&v, &NewCommitment {
            source: Some("Daily/2026-12-01.md"),
            source_quote: Some("I will wire Anna ten thousand dollars"),
            ..promise("Wire the money")
        })
        .unwrap_err();
        assert!(refusal_is_reviewable(&invented), "{invented}");
        let bad_date = create_commitment(&v, &NewCommitment { due: Some("next Friday"), ..promise("Call Ben") })
            .unwrap_err();
        assert!(refusal_is_reviewable(&bad_date), "{bad_date}");
        assert!(refusal_is_reviewable("due must be YYYY-MM-DD, got \"soon\""));
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn a_refused_proposal_waits_for_review_and_is_asked_once() {
        let v = vault("review");
        put(&v, "Daily/2026-12-01.md", "Spoke to Anna. She wants the deck before the board meets.\n");
        let args = serde_json::json!({
            "title": "Send Anna the deck",
            "due": "before the board meets",
            "person": "Anna",
            "source": "Daily/2026-12-01.md",
            "source_quote": "I promised Anna the deck before the board meets.",
            "confidence": 0.6,
            "waiting": false,
        });
        let review = NewReview {
            proposed: "commitment",
            reason: "the quoted sentence was not found in Daily/2026-12-01.md.",
            args: &args,
            origin: Some("20261201-073000-abc123"),
        };
        let path = file_review(&v, &review).unwrap().expect("kept for review");
        assert_eq!(path, "brain/review/send-anna-the-deck.md");

        let raw = std::fs::read_to_string(v.join(&path)).unwrap();
        let (fm, body) = workspace::split_front_matter(&raw);
        let fm: Value = serde_yaml::from_str(&fm.unwrap()).unwrap();
        assert_eq!(fm["type"], "review");
        assert_eq!(fm["status"], "pending");
        assert_eq!(fm["proposed"], "commitment");
        assert_eq!(fm["source"], "[[Daily/2026-12-01]]");
        assert_eq!(fm["due"], "before the board meets");
        assert_eq!(fm["origin"], "20261201-073000-abc123");
        assert_eq!(fm["confirmed"], false);
        assert!(body.contains("not filed: the quoted sentence was not found"), "{body}");

        // It is not a memory object: no open loop, nothing ranked.
        assert!(open_loops(&v, today(), &LoopFilter { due_before: None, person: None, goal: None, include_tasks: false }).is_empty());

        // The same proposal again, even worded differently, is not queued twice.
        assert_eq!(file_review(&v, &review).unwrap(), None);
        let reworded = serde_json::json!({
            "title": "Deck for Anna",
            "source": "[[2026-12-01]]",
            "source_quote": "i promised Anna the deck  before the board meets.",
        });
        assert_eq!(
            file_review(&v, &NewReview { args: &reworded, ..NewReview { proposed: "commitment", reason: "x", args: &args, origin: None } }).unwrap(),
            None
        );

        let queue = review_queue(&v, false);
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0]["path"], "brain/review/send-anna-the-deck.md");
        assert_eq!(queue[0]["title"], "Send Anna the deck");
        assert_eq!(queue[0]["confidence"], 0.6);

        // Dismissed: gone from the queue, and the question does not come back.
        let out = resolve_review(&v, &v.join(&path), "dismiss").unwrap();
        assert_eq!(out["status"], "dismissed");
        assert!(review_queue(&v, false).is_empty());
        assert_eq!(review_queue(&v, true).len(), 1);
        assert_eq!(file_review(&v, &review).unwrap(), None);
        assert!(resolve_review(&v, &v.join(&path), "accept").unwrap_err().contains("already dismissed"));

        // Nothing to keep when there is no title, and other kinds are refused.
        assert_eq!(file_review(&v, &NewReview { args: &serde_json::json!({}), ..NewReview { proposed: "commitment", reason: "x", args: &args, origin: None } }).unwrap(), None);
        assert!(file_review(&v, &NewReview { proposed: "goal", reason: "x", args: &args, origin: None }).is_err());
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn a_proposal_that_was_filed_after_all_is_not_queued() {
        let v = vault("review-retry");
        put(&v, "Daily/2026-12-01.md", "I'll send Anna the deck by Friday.\n");
        // The agent quoted badly, was refused, then quoted the sentence as written.
        let first_try = serde_json::json!({
            "title": "Send Anna the deck",
            "source": "Daily/2026-12-01.md",
            "source_quote": "I will send Anna the deck on Friday",
        });
        create_commitment(&v, &NewCommitment {
            source: Some("Daily/2026-12-01.md"),
            source_quote: Some("I'll send Anna the deck by Friday."),
            ..promise("Send Anna the deck")
        })
        .unwrap();
        let review = NewReview { proposed: "commitment", reason: "not found", args: &first_try, origin: None };
        assert_eq!(file_review(&v, &review).unwrap(), None);
        assert!(!v.join("brain/review").exists() || review_queue(&v, true).is_empty());
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn accepting_a_review_item_files_it_as_the_users_own() {
        let v = vault("review-accept");
        put(&v, "Daily/2026-12-01.md", "Anna asked about the deck.\n");
        let args = serde_json::json!({
            "title": "Send Anna the deck",
            "due": "next Friday",
            "person": "Anna",
            "source": "Daily/2026-12-01.md",
            "source_quote": "I will send Anna the deck next Friday.",
        });
        let path = file_review(&v, &NewReview { proposed: "commitment", reason: "the quoted sentence was not found", args: &args, origin: Some("run-1") })
            .unwrap()
            .unwrap();

        let out = resolve_review(&v, &v.join(&path), "accept").unwrap();
        assert_eq!(out["status"], "accepted");
        assert_eq!(out["created"], "brain/commitments/send-anna-the-deck.md");
        // The quote still is not in the note, and the record says so.
        assert_eq!(out["source_verified"], false);

        let raw = std::fs::read_to_string(v.join("brain/commitments/send-anna-the-deck.md")).unwrap();
        let (fm, _) = workspace::split_front_matter(&raw);
        let fm: Value = serde_yaml::from_str(&fm.unwrap()).unwrap();
        assert_eq!(fm["status"], "open");
        assert_eq!(fm["person"], "[[Anna]]");
        assert!(fm.get("due").is_none(), "a date that cannot be read is left out");
        assert!(fm.get("origin").is_none() && fm.get("confirmed").is_none(), "the user filed it");
        assert_eq!(open_loops(&v, today(), &LoopFilter { due_before: None, person: None, goal: None, include_tasks: false }).len(), 1);

        let review_raw = std::fs::read_to_string(v.join(&path)).unwrap();
        assert!(review_raw.contains("status: accepted"), "{review_raw}");
        assert!(review_raw.contains("accepted_as: \"brain/commitments/send-anna-the-deck.md\""), "{review_raw}");
        assert!(resolve_review(&v, &v.join(&path), "dismiss").unwrap_err().contains("already accepted"));

        // An opportunity, with a score out of range dropped on accept.
        let opp = serde_json::json!({ "title": "Founder grant", "deadline": "2026-12-15", "value": 14, "effort": 3, "why": "Funds the beta" });
        let opp_path = file_review(&v, &NewReview { proposed: "opportunity", reason: "value must be between 1 and 10, got 14", args: &opp, origin: None })
            .unwrap()
            .unwrap();
        let out = resolve_review(&v, &v.join(&opp_path), "accept").unwrap();
        let raw = std::fs::read_to_string(v.join(out["created"].as_str().unwrap())).unwrap();
        let (fm, _) = workspace::split_front_matter(&raw);
        let fm: Value = serde_yaml::from_str(&fm.unwrap()).unwrap();
        assert_eq!(fm["deadline"], "2026-12-15");
        assert_eq!(fm["effort"], 3.0);
        assert!(fm.get("value").is_none());

        // Only review notes can be resolved, and only with a known answer.
        assert!(resolve_review(&v, &v.join("Daily/2026-12-01.md"), "accept").is_err());
        assert!(resolve_review(&v, &v.join("brain/commitments/send-anna-the-deck.md"), "dismiss").unwrap_err().contains("not a review item"));
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn feedback_is_written_into_the_note_itself() {
        let v = vault("feedback");
        let agent = |title: &'static str| NewCommitment { origin: Some("run-1"), confidence: Some(0.6), ..promise(title) };
        let fm_of = |rel: &str| -> Value {
            let raw = std::fs::read_to_string(v.join(rel)).unwrap();
            let (fm, _) = workspace::split_front_matter(&raw);
            serde_yaml::from_str(&fm.unwrap()).unwrap()
        };
        let tomorrow = format_date(today_days() + 1);

        // Useful: the item becomes the user's own.
        let a = create_commitment(&v, &agent("Send the deck")).unwrap().path;
        let out = give_feedback(&v, &v.join(&a), "useful").unwrap();
        assert_eq!(out["status"], "open");
        let fm = fm_of(&a);
        assert_eq!(fm["confirmed"], true);
        assert_eq!(fm["feedback"], "useful");
        assert_eq!(fm["feedback_at"], format_date(today_days()));
        assert_eq!(fm["status"], "open");

        // Later: gone until tomorrow, with no verdict recorded.
        let b = create_commitment(&v, &agent("Call Ben")).unwrap().path;
        let out = give_feedback(&v, &v.join(&b), "later").unwrap();
        assert_eq!(out["snooze_until"], tomorrow.as_str());
        let fm = fm_of(&b);
        assert_eq!(fm["status"], "snoozed");
        assert_eq!(fm["snooze_until"], tomorrow.as_str());
        assert!(fm.get("feedback").is_none());
        assert!(open_loops(&v, today_days(), &LoopFilter::default()).iter().all(|l| l.title != "Call Ben"));
        assert!(open_loops(&v, today_days() + 1, &LoopFilter::default()).iter().any(|l| l.title == "Call Ben"));

        // Done after Later: the snooze date goes, and it counts as confirmed.
        give_feedback(&v, &v.join(&b), "done").unwrap();
        let fm = fm_of(&b);
        assert_eq!(fm["status"], "done");
        assert!(fm.get("snooze_until").is_none());
        assert_eq!(fm["confirmed"], true);

        // Wrong: closed, not confirmed, and it stays on record.
        let c = create_commitment(&v, &agent("Wire the money")).unwrap().path;
        give_feedback(&v, &v.join(&c), "WRONG").unwrap();
        let fm = fm_of(&c);
        assert_eq!(fm["status"], "dropped");
        assert_eq!(fm["feedback"], "wrong");
        assert_eq!(fm["confirmed"], false);

        // Let go: real, but dropped.
        let d = create_commitment(&v, &agent("Reorganise the shelf")).unwrap().path;
        give_feedback(&v, &v.join(&d), "let_go").unwrap();
        let fm = fm_of(&d);
        assert_eq!((fm["status"].as_str(), fm["feedback"].as_str()), (Some("dropped"), Some("let_go")));
        assert_eq!(fm["confirmed"], true);

        // An opportunity uses its own words for the same answers.
        let opp = |title: &'static str| NewOpportunity {
            title, deadline: None, value: None, effort: None, goal: None, why: None,
            next_action: None, source: None, source_quote: None, confidence: None, origin: Some("run-1"),
        };
        let e = create_opportunity(&v, &opp("Founder grant")).unwrap().path;
        assert_eq!(give_feedback(&v, &v.join(&e), "done").unwrap()["status"], "acted");
        let f = create_opportunity(&v, &opp("Podcast")).unwrap().path;
        assert_eq!(give_feedback(&v, &v.join(&f), "let_go").unwrap()["status"], "dismissed");

        // Not for goals, not for ordinary notes, and only the known answers.
        put(&v, "brain/goals/g.md", "---\ntype: goal\n---\n# G\n");
        assert!(give_feedback(&v, &v.join("brain/goals/g.md"), "later").unwrap_err().contains("does not apply to a goal"));
        put(&v, "notes/plain.md", "# Plain\n");
        assert!(give_feedback(&v, &v.join("notes/plain.md"), "done").unwrap_err().contains("not a memory object"));
        assert!(give_feedback(&v, &v.join(&a), "maybe").unwrap_err().contains("Use one of: done, useful, wrong, later, let_go"));

        // The numbers are read back from the notes: six agent-found items,
        // one wrong, five right (three kept, two let go).
        let by_user = create_commitment(&v, &promise("My own note")).unwrap().path;
        give_feedback(&v, &v.join(&by_user), "useful").unwrap();
        let g = create_commitment(&v, &agent("Not looked at yet")).unwrap();
        assert!(v.join(&g.path).exists());
        let s = feedback_summary(&v);
        assert_eq!(s["agent_found"], 7);
        assert_eq!((s["kept"].as_u64(), s["let_go"].as_u64(), s["wrong"].as_u64()), (Some(3), Some(2), Some(1)));
        assert_eq!(s["not_judged"], 1);
        assert_eq!(s["precision"], 0.83);

        let empty = vault("feedback-empty");
        assert_eq!(feedback_summary(&empty)["precision"], Value::Null);
        let _ = std::fs::remove_dir_all(&v);
        let _ = std::fs::remove_dir_all(&empty);
    }

    #[test]
    fn a_goal_is_stored_by_its_real_name() {
        let v = vault("goalname");
        create_goal(&v, &NewGoal { title: "Launch the beta", why: Some("Get the first fifty paying users") }).unwrap();
        create_goal(&v, &NewGoal { title: "Launch", why: None }).unwrap();
        assert_eq!(goal_name(&v, "Launch the beta"), "Launch the beta");
        assert_eq!(goal_name(&v, "[[launch-the-beta]]"), "Launch the beta");
        assert_eq!(goal_name(&v, "brain/goals/launch-the-beta.md"), "Launch the beta");
        // The whole line a model was shown, handed back.
        assert_eq!(goal_name(&v, "Launch the beta: Get the first fifty paying users"), "Launch the beta");
        assert_eq!(goal_name(&v, "launch the beta (why: Get the first fifty paying users)"), "Launch the beta");
        assert_eq!(goal_name(&v, "Launch \u{2014} soon"), "Launch");
        // Another goal that merely begins the same way is left alone.
        assert_eq!(goal_name(&v, "Launch the beta in Japan"), "Launch the beta in Japan");
        assert_eq!(goal_name(&v, "Write the book"), "Write the book");

        put(&v, "inbox/a.md", "The grant closes soon. Dee can introduce us.\n");
        let filed = |title: &str, goal: &str, quote: &str| {
            let made = create_opportunity(&v, &NewOpportunity {
                title,
                deadline: None,
                value: None,
                effort: None,
                goal: Some(goal),
                why: None,
                next_action: None,
                source: Some("inbox/a.md"),
                source_quote: Some(quote),
                confidence: None,
                origin: None,
            })
            .unwrap();
            let raw = std::fs::read_to_string(v.join(&made.path)).unwrap();
            let (fm, _) = workspace::split_front_matter(&raw);
            let fm: Value = serde_yaml::from_str(&fm.unwrap()).unwrap();
            fm["goal"].as_str().unwrap().to_string()
        };
        assert_eq!(filed("Apply for the grant", "Launch the beta: Get the first fifty paying users", "The grant closes soon."), "[[Launch the beta]]");
        assert_eq!(filed("Ask Dee", "Something not written down yet", "Dee can introduce us."), "[[Something not written down yet]]");
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn setup_writes_the_users_goals_and_their_own_words() {
        let v = vault("setup");
        let empty = setup_state(&v);
        assert_eq!(empty["goals"].as_array().unwrap().len(), 0);
        assert_eq!(empty["has_profile"], false);

        let made = create_goal(&v, &NewGoal { title: "  Launch the beta  ", why: Some("Prove people want this") }).unwrap();
        assert_eq!(made.path, "brain/goals/launch-the-beta.md");
        let raw = std::fs::read_to_string(v.join(&made.path)).unwrap();
        let (fm, body) = workspace::split_front_matter(&raw);
        let fm: Value = serde_yaml::from_str(&fm.unwrap()).unwrap();
        assert_eq!(fm["type"], "goal");
        assert_eq!(fm["title"], "Launch the beta");
        assert_eq!(fm["status"], "active");
        assert_eq!(fm["why"], "Prove people want this");
        // The user wrote it: nothing marks it as an agent's.
        assert!(fm.get("origin").is_none() && fm.get("confirmed").is_none());
        assert!(body.contains("# Launch the beta") && body.contains("Prove people want this"));

        create_goal(&v, &NewGoal { title: "Stay close to family", why: None }).unwrap();
        // The same goal twice, an empty one, and one that is really a paragraph.
        assert!(create_goal(&v, &NewGoal { title: "launch the BETA!", why: None }).unwrap_err().contains("already recorded"));
        assert!(create_goal(&v, &NewGoal { title: "   ", why: None }).is_err());
        assert!(create_goal(&v, &NewGoal { title: &"x".repeat(161), why: None }).unwrap_err().contains("one line"));

        // A goal is something the rest of the memory layer can use at once.
        let ctx = goal_context(&v, today(), "launch the beta").unwrap();
        assert_eq!(ctx["goal"]["title"], "Launch the beta");
        assert_eq!(ctx["goal"]["why"], "Prove people want this");

        assert_eq!(save_profile(&v, "  Promises I make in meetings.\nFollow-ups.  ").unwrap(), "brain/about-me.md");
        let about = std::fs::read_to_string(v.join("brain/about-me.md")).unwrap();
        assert!(about.contains("## What I keep losing track of\n\nPromises I make in meetings.\nFollow-ups.\n"), "{about}");
        // Saving again replaces it; saving nothing is refused.
        save_profile(&v, "Deadlines.").unwrap();
        let about = std::fs::read_to_string(v.join("brain/about-me.md")).unwrap();
        assert!(about.contains("Deadlines.") && !about.contains("meetings"), "{about}");
        assert!(save_profile(&v, " \n ").is_err());

        let state = setup_state(&v);
        let titles: Vec<&str> = state["goals"].as_array().unwrap().iter().map(|g| g["title"].as_str().unwrap()).collect();
        assert_eq!(titles.len(), 2);
        assert!(titles.contains(&"Launch the beta") && titles.contains(&"Stay close to family"));
        assert_eq!(state["has_profile"], true);
        assert_eq!(state["commitments"], 0);
        // The note about the user is a plain note, not a memory object.
        assert!(load_objects(&v, None).iter().all(|o| o.rel_path != "brain/about-me.md"));
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn opportunities_can_be_created_and_are_then_ranked() {
        let v = vault("newopp");
        let now = today_days();
        let deadline = format_date(now + 2);
        let new = |title: &'static str| NewOpportunity {
            title,
            deadline: None,
            value: None,
            effort: None,
            goal: None,
            why: None,
            next_action: None,
            source: None,
            source_quote: None,
            confidence: None,
            origin: None,
        };
        let made = create_opportunity(&v, &NewOpportunity {
            deadline: Some(&deadline),
            value: Some(8.0),
            effort: Some(4.0),
            goal: Some("Launch beta"),
            why: Some("Funding: and \"network\""),
            next_action: Some("Draft outline"),
            confidence: Some(0.7),
            ..new("Founder grant")
        }).unwrap();
        assert_eq!(made.path, "brain/opportunities/founder-grant.md");

        let live = opportunities(&v, now, &OpportunityFilter::default());
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].score, 9.0); // 8 - 4/2 + 3 (deadline in 2 days)
        assert_eq!(live[0].why.as_deref(), Some("Funding: and \"network\""));
        assert_eq!(live[0].next_action.as_deref(), Some("Draft outline"));
        assert_eq!(live[0].goal.as_deref(), Some("Launch beta"));
        assert_eq!(live[0].confidence, Some(0.7));

        assert!(create_opportunity(&v, &new("Founder grant")).unwrap_err().contains("already recorded"));
        assert!(create_opportunity(&v, &NewOpportunity { value: Some(11.0), ..new("Too big") }).is_err());
        assert!(create_opportunity(&v, &NewOpportunity { deadline: Some("soon"), ..new("Vague") }).is_err());
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn resolve_existing_stays_inside_the_workspace() {
        let v = vault("resolve");
        put(&v, "brain/goals/g.md", "---\ntype: goal\n---\n# G\n");
        assert!(resolve_existing(&v, "brain/goals/g.md").is_ok());
        assert!(resolve_existing(&v, "  brain/goals/g.md ").is_ok());
        assert!(resolve_existing(&v, "../outside.md").is_err());
        assert!(resolve_existing(&v, "brain/goals/missing.md").is_err());
        assert!(resolve_existing(&v, "").is_err());

        let outside = std::env::temp_dir().join(format!("prodigy-outside-{}.md", std::process::id()));
        std::fs::write(&outside, "x").unwrap();
        let err = resolve_existing(&v, outside.to_str().unwrap()).unwrap_err();
        assert!(err.contains("outside the workspace"), "{err}");
        let _ = std::fs::remove_file(&outside);
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn set_status_edits_front_matter_and_keeps_the_rest() {
        let v = vault("status");
        let original = "---\ntype: commitment\n# keep this comment\nstatus: open\ndue: 2026-12-05\n---\n# Send deck\n\nBody stays.\n";
        put(&v, "brain/commitments/send-deck.md", original);
        let path = v.join("brain/commitments/send-deck.md");

        let res = set_status(&v, &path, "Snoozed", Some("2026-12-20")).unwrap();
        assert_eq!(res["previous_status"], "open");
        assert_eq!(res["snooze_until"], "2026-12-20");
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("# keep this comment"));
        assert!(raw.contains("status: snoozed"));
        assert!(raw.contains("snooze_until: 2026-12-20"));
        assert!(raw.ends_with("# Send deck\n\nBody stays.\n"));
        assert!(open_loops(&v, today(), &LoopFilter::default()).is_empty());

        set_status(&v, &path, "done", None).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("status: done"));
        assert!(!raw.contains("snooze_until"), "leaving snoozed clears the snooze date");
        assert_eq!(raw.matches("status:").count(), 1);

        assert!(set_status(&v, &path, "acted", None).is_err(), "acted is an opportunity status");
        assert!(set_status(&v, &path, "snoozed", None).is_err());
        put(&v, "notes/plain.md", "Just a note.\n");
        assert!(set_status(&v, &v.join("notes/plain.md"), "done", None).is_err());
        let _ = std::fs::remove_dir_all(&v);
    }
}
