//! Prodigy Brain memory tools for the in-app agent and the app's own screens.
//!
//! Same names and behaviour as the MCP server's memory tools: both call the
//! `brain-core` crate, so the app and an outside AI client can never disagree
//! about what is open, overdue or worth surfacing.
//!
//! How this plugs in (see also `agent_tools.rs`):
//!   - the names in [`READ`] and [`WRITE`] are repeated in
//!     `agent_tools::READ_TOOLS` / `WRITE_TOOLS` and in
//!     `recipes::KNOWN_TOOLS` / `WRITE_TOOLS`; the test at the bottom fails
//!     if the three lists drift apart;
//!   - `agent_tools::tool_descriptor` and `agent_tools::dispatch_tool_inner`
//!     fall through to [`descriptor`] and [`dispatch`] for any name they do
//!     not know, so the write-cap and read/write gating there apply to these
//!     tools too.
//!
//! None of the write tools can touch a path the caller chooses: captures go
//! to `inbox/`, commitments and opportunities to `brain/`, and a status
//! change only edits a note that is already a memory object. A recipe that
//! is given only these tools cannot write anywhere else in the vault.

use std::path::{Path, PathBuf};

use brain_core::memory;
use serde_json::{json, Value};

// Only the consistency test below reads this list; the agent's own lists
// live in agent_tools.rs and recipes.rs.
#[cfg(test)]
pub const READ: &[&str] = &[
    "list_open_loops",
    "list_opportunities",
    "get_goal_context",
    "build_context_pack",
    "list_review_queue",
    "get_daily_brief",
];

// Only the consistency test below reads this list; the agent's own lists
// live in agent_tools.rs and recipes.rs.
#[cfg(test)]
pub const WRITE: &[&str] = &[
    "create_capture",
    "create_commitment",
    "create_opportunity",
    "set_memory_status",
];

// ---------------------------------------------------------------------------
// Tool descriptions and argument shapes shown to the model
// ---------------------------------------------------------------------------

pub fn descriptor(name: &str) -> Option<(&'static str, Value)> {
    let (desc, schema) = match name {
        "list_open_loops" => (
            "List what the user has promised or left unfinished: every commitment note that is still open, plus open checkboxes when include_tasks is true. Each item has its title, path, due date, days_until_due, an overdue flag, and the person and goal it belongs to. Sorted soonest first.",
            json!({
                "type": "object",
                "properties": {
                    "due_before": { "type": "string", "description": "Only items due on or before this date (YYYY-MM-DD). Undated items are dropped." },
                    "person": { "type": "string", "description": "Only commitments with this person (name or [[wikilink]])." },
                    "goal": { "type": "string", "description": "Only commitments serving this goal (title or [[wikilink]])." },
                    "include_tasks": { "type": "boolean", "description": "Also include open Markdown checkboxes. Default false." }
                }
            }),
        ),
        "list_opportunities" => (
            "List live opportunity notes ranked best first. score = value - effort/2 + urgency, where urgency is +3/+2/+1 when the deadline is within 3/7/14 days. Returns deadline, days_left, goal, why and next_action for each.",
            json!({
                "type": "object",
                "properties": {
                    "score_min": { "type": "number", "description": "Drop opportunities scoring below this." },
                    "deadline_before": { "type": "string", "description": "Only opportunities whose deadline is on or before this date (YYYY-MM-DD)." },
                    "goal": { "type": "string", "description": "Only opportunities serving this goal." },
                    "include_expired": { "type": "boolean", "description": "Include opportunities whose deadline has passed. Default false." }
                }
            }),
        ),
        "get_goal_context" => (
            "Return one goal with everything attached to it: why it matters, its open commitments and opportunities, and the notes that link to it. If nothing matches, the error lists the goals that exist.",
            json!({
                "type": "object",
                "required": ["goal"],
                "properties": {
                    "goal": { "type": "string", "description": "The goal's title, file name, or workspace-relative path." }
                }
            }),
        ),
        "build_context_pack" => (
            "Assemble a compact, source-cited briefing about a topic from the vault: related goals, open commitments, opportunities, then excerpts from the notes that discuss it most.",
            json!({
                "type": "object",
                "required": ["topic"],
                "properties": {
                    "topic": { "type": "string", "description": "What the pack is about, in a few words." },
                    "purpose": { "type": "string", "description": "What the pack will be used for." },
                    "token_budget": { "type": "integer", "description": "Approximate size limit in tokens. Default 2000, max 50000." }
                }
            }),
        ),
        "list_people" => (
            "List the people on record: everyone with a person note or named in an open commitment. Each has how many things the user owes them, how many they owe the user, and how many of the user's are past their date. Those with something past its date come first.",
            json!({ "type": "object", "properties": {} }),
        ),
        "get_person_brief" => (
            "Everything on record about one person, assembled from the memory notes: what the user owes them, what they owe the user, what was closed in the last 30 days, and the notes that mention them most recently. `markdown` holds the whole brief as a note. Use it before the user writes to or meets someone. If nothing is on record, the error lists the people there is something about.",
            json!({
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string", "description": "The person's name, as written in the notes or as a [[wikilink]]." }
                }
            }),
        ),
        "get_daily_brief" => (
            "Today's brief as the app assembled it from the memory notes: up to six items (one thing not to miss, a promise the user made, an opportunity closing soon, someone to follow up with, one action for the main goal, one thing that is safe to let go). Each item has the reason it surfaced, a smallest next step and its source; `markdown` holds the whole brief as a note. The facts are already gathered, ranked and checked, so use this instead of building a brief from the list tools.",
            json!({ "type": "object", "properties": {} }),
        ),
        "list_review_queue" => (
            "List what an agent proposed that a check refused and that is waiting for the user's decision: for example a commitment whose quoted sentence was not found in its source note, or one with a date that could not be read. Each item has its title, what was proposed, the reason it was not filed, and its source. Read-only: only the user can accept or dismiss an item, in the app.",
            json!({
                "type": "object",
                "properties": {
                    "include_resolved": { "type": "boolean", "description": "Also list items the user already accepted or dismissed. Default false." }
                }
            }),
        ),
        "create_capture" => (
            "Save a quick thought, link or snippet as a new note in the inbox folder for later sorting. Never overwrites.",
            json!({
                "type": "object",
                "required": ["content"],
                "properties": {
                    "content": { "type": "string" },
                    "title": { "type": "string", "description": "Defaults to the first line of the content." },
                    "source": { "type": "string", "description": "Where it came from (a URL, an app, a person)." },
                    "tags": { "type": "array", "items": { "type": "string" } }
                }
            }),
        ),
        "create_commitment" => (
            "Record something the user promised, or is waiting on from someone else, as a commitment note under brain/commitments/. Pass source_quote with the sentence it was read from, word for word: if source is a note in the vault and the sentence is not in it, the call is refused. Refuses a second open commitment with the same title.",
            json!({
                "type": "object",
                "required": ["title"],
                "properties": {
                    "title": { "type": "string", "description": "The commitment in one line." },
                    "due": { "type": "string", "description": "YYYY-MM-DD. Only if a date is stated or clearly implied." },
                    "person": { "type": "string", "description": "Who it was promised to, or who owes it." },
                    "goal": { "type": "string", "description": "The goal it serves, if obvious." },
                    "source": { "type": "string", "description": "The note the commitment was found in (path or name)." },
                    "source_quote": { "type": "string", "description": "The exact sentence from the source note." },
                    "waiting": { "type": "boolean", "description": "True when the other person owes the user." },
                    "confidence": { "type": "number", "description": "0-1. 0.9+ when stated outright, lower when inferred." },
                    "notes": { "type": "string", "description": "Extra context for the note body." }
                }
            }),
        ),
        "create_opportunity" => (
            "Record something that could be valuable and may be lost if ignored (a deadline, an offered introduction, a grant, a recurring idea) as an opportunity note under brain/opportunities/. source_quote is checked against the source note. Refuses a second live opportunity with the same title.",
            json!({
                "type": "object",
                "required": ["title"],
                "properties": {
                    "title": { "type": "string", "description": "The opportunity in one line." },
                    "deadline": { "type": "string", "description": "YYYY-MM-DD. Only for a real stated date." },
                    "value": { "type": "number", "description": "Upside if it works out, 1-10." },
                    "effort": { "type": "number", "description": "Work needed to act on it, 1-10." },
                    "goal": { "type": "string", "description": "The goal it serves, if obvious." },
                    "why": { "type": "string", "description": "One sentence: why this matters to the user." },
                    "next_action": { "type": "string", "description": "The smallest concrete next step." },
                    "source": { "type": "string", "description": "The note it was found in (path or name)." },
                    "source_quote": { "type": "string", "description": "The exact sentence from the source note." },
                    "confidence": { "type": "number", "description": "0-1." }
                }
            }),
        ),
        "set_memory_status" => (
            "Change the status of a commitment, opportunity or goal note in place. Commitments: open, waiting, snoozed, done, dropped. Opportunities: active, snoozed, acted, expired, dismissed. Goals: active, paused, done. snoozed needs snooze_until.",
            json!({
                "type": "object",
                "required": ["path", "status"],
                "properties": {
                    "path": { "type": "string", "description": "Workspace-relative path to the note." },
                    "status": { "type": "string" },
                    "snooze_until": { "type": "string", "description": "YYYY-MM-DD. Required when status is snoozed." }
                }
            }),
        ),
        _ => return None,
    };
    Some((desc, schema))
}

// ---------------------------------------------------------------------------
// Argument helpers. Models are loose about types, so a number may arrive as
// a string and a boolean as "true"; accept both rather than fail the call.
// ---------------------------------------------------------------------------

fn text<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn number(args: &Value, key: &str) -> Option<f64> {
    match args.get(key)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn flag(args: &Value, key: &str) -> bool {
    match args.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.trim().eq_ignore_ascii_case("true"),
        _ => false,
    }
}

fn date_arg<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    match text(args, key) {
        Some(d) if memory::parse_date(d).is_none() => {
            Err(format!("{key} must be YYYY-MM-DD, got {d:?}"))
        }
        other => Ok(other),
    }
}

// ---------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------

/// Run a memory tool. `None` means the name is not one of ours.
pub fn dispatch(workspace: &Path, tool: &str, args: &Value) -> Option<Result<Value, String>> {
    Some(match tool {
        "list_open_loops" => list_open_loops(workspace, args),
        "list_opportunities" => list_opportunities(workspace, args),
        "get_goal_context" => get_goal_context(workspace, args),
        "build_context_pack" => build_context_pack(workspace, args),
        "list_review_queue" => list_review_queue(workspace, args),
        "get_daily_brief" => get_daily_brief(workspace),
        "list_people" => list_people(workspace),
        "get_person_brief" => get_person_brief(workspace, args),
        "create_capture" => create_capture(workspace, args),
        "create_commitment" => {
            remember_refusal(workspace, tool, args, create_commitment(workspace, args))
        }
        "create_opportunity" => {
            remember_refusal(workspace, tool, args, create_opportunity(workspace, args))
        }
        "set_memory_status" => set_memory_status(workspace, args),
        _ => return None,
    })
}

fn list_open_loops(workspace: &Path, args: &Value) -> Result<Value, String> {
    let today = memory::today_days();
    let loops = memory::open_loops(
        workspace,
        today,
        &memory::LoopFilter {
            due_before: date_arg(args, "due_before")?,
            person: text(args, "person"),
            goal: text(args, "goal"),
            include_tasks: flag(args, "include_tasks"),
        },
    );
    let overdue = loops.iter().filter(|l| l.overdue).count();
    Ok(json!({
        "today": memory::format_date(today),
        "count": loops.len(),
        "overdue": overdue,
        "open_loops": loops,
    }))
}

fn list_opportunities(workspace: &Path, args: &Value) -> Result<Value, String> {
    let today = memory::today_days();
    let opps = memory::opportunities(
        workspace,
        today,
        &memory::OpportunityFilter {
            score_min: number(args, "score_min"),
            deadline_before: date_arg(args, "deadline_before")?,
            goal: text(args, "goal"),
            include_expired: flag(args, "include_expired"),
        },
    );
    Ok(json!({
        "today": memory::format_date(today),
        "count": opps.len(),
        "opportunities": opps,
    }))
}

fn get_goal_context(workspace: &Path, args: &Value) -> Result<Value, String> {
    let goal = text(args, "goal").ok_or("goal: required")?;
    memory::goal_context(workspace, memory::today_days(), goal)
}

fn build_context_pack(workspace: &Path, args: &Value) -> Result<Value, String> {
    let topic = text(args, "topic").ok_or("topic: required")?;
    let budget = number(args, "token_budget").unwrap_or(2000.0).max(0.0) as usize;
    memory::context_pack(
        workspace,
        memory::today_days(),
        topic,
        text(args, "purpose"),
        budget,
    )
}

/// Today's brief, with today's and tomorrow's calendar when the user has
/// connected one. The calendar is the copy the app holds in memory; this
/// never goes out to fetch it.
fn brief_today(workspace: &Path) -> brain_core::brief::Brief {
    let today = memory::today_days();
    let mut brief = brain_core::brief::daily_brief(workspace, today);
    brain_core::brief::add_calendar(&mut brief, &super::calendar::events_for_brief(today), today);
    brief
}

fn list_people(workspace: &Path) -> Result<Value, String> {
    let people = brain_core::people::people(workspace, memory::today_days());
    Ok(json!({ "count": people.len(), "people": people }))
}

fn get_person_brief(workspace: &Path, args: &Value) -> Result<Value, String> {
    use brain_core::people;
    let name = text(args, "name").ok_or("name: required")?;
    let brief = people::person_brief(workspace, memory::today_days(), name)?;
    let markdown = people::person_brief_markdown(&brief);
    let mut out = serde_json::to_value(&brief).map_err(|e| e.to_string())?;
    out["markdown"] = markdown.into();
    Ok(out)
}

fn get_daily_brief(workspace: &Path) -> Result<Value, String> {
    let brief = brief_today(workspace);
    let markdown = brain_core::brief::brief_markdown(&brief);
    let mut out = serde_json::to_value(&brief).map_err(|e| e.to_string())?;
    out["markdown"] = markdown.into();
    Ok(out)
}

/// Today's brief as a note, for a recipe prompt (`{{brief}}`) and for the
/// copy that is saved when no model is available.
pub fn daily_brief_markdown(workspace: &Path) -> String {
    brain_core::brief::brief_markdown(&brief_today(workspace))
}

/// `{{recent_notes}}` for a recipe prompt: the user's notes that changed in
/// the last week, newest first, one per line.
pub fn recent_notes_markdown(workspace: &Path) -> String {
    use brain_core::recent;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    recent::recent_markdown(&recent::recent_notes(
        workspace,
        now,
        recent::RECENT_DAYS,
        recent::RECENT_MAX_NOTES,
    ))
}

/// `{{goals}}` for a recipe prompt: the user's active goals, one per line.
pub fn goals_markdown(workspace: &Path) -> String {
    brain_core::recent::goals_markdown(workspace)
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// `{{week}}` for a recipe prompt: the review of the last seven days,
/// assembled by code from the memory notes. Also what is saved when no
/// model can be reached.
pub fn weekly_review_markdown(workspace: &Path) -> String {
    use brain_core::review;
    review::review_markdown(&review::weekly_review(workspace, memory::today_days(), now_secs()))
}

/// The week as the app counted it, with the note it would save.
#[tauri::command]
pub async fn brain_weekly_review(workspace: String) -> Result<Value, String> {
    let ws = PathBuf::from(workspace);
    tauri::async_runtime::spawn_blocking(move || {
        use brain_core::review;
        let week = review::weekly_review(&ws, memory::today_days(), now_secs());
        let markdown = review::review_markdown(&week);
        let mut out = serde_json::to_value(&week).map_err(|e| e.to_string())?;
        out["markdown"] = Value::String(markdown);
        Ok(out)
    })
    .await
    .map_err(|e| format!("brain_weekly_review join: {e}"))?
}

/// Goals that look like they are drifting, each with the question to put
/// to the user. For Home.
#[tauri::command]
pub async fn brain_goal_questions(workspace: String) -> Result<Vec<brain_core::review::GoalWeek>, String> {
    let ws = PathBuf::from(workspace);
    tauri::async_runtime::spawn_blocking(move || brain_core::review::goal_questions(&ws, memory::today_days()))
        .await
        .map_err(|e| format!("brain_goal_questions join: {e}"))
}

/// The user's answer about a goal: `keep`, `pause` or `let_go`. A command
/// for the app's screens and never an agent tool: an agent may notice that
/// a goal has gone quiet, but only the user decides what that means.
#[tauri::command]
pub async fn brain_goal_answer(workspace: String, path: String, answer: String) -> Result<Value, String> {
    let ws = PathBuf::from(workspace);
    tauri::async_runtime::spawn_blocking(move || answer_goal(&ws, &path, &answer))
        .await
        .map_err(|e| format!("brain_goal_answer join: {e}"))?
}

fn answer_goal(workspace: &Path, path: &str, answer: &str) -> Result<Value, String> {
    let abs = memory::resolve_existing(workspace, path)?;
    brain_core::review::answer_goal(workspace, &abs, answer)
}

// ---------------------------------------------------------------------------
// Follow-up drafts and people (brain_core::drafts, brain_core::people)
// ---------------------------------------------------------------------------

/// `{{follow_ups}}` for a recipe prompt: a plain draft for each thing
/// another person owes the user and that has waited long enough. Empty
/// when there is nothing to draft, and then the recipe run ends without
/// calling a model.
pub fn follow_ups_markdown(workspace: &Path) -> String {
    use brain_core::drafts;
    let today = memory::today_days();
    drafts::follow_ups_markdown(&drafts::follow_ups(workspace, today), today)
}

/// The follow-up drafts for Home, each with the wording a recipe run
/// saved for it if there is one.
#[tauri::command]
pub async fn brain_follow_ups(workspace: String) -> Result<Vec<brain_core::drafts::FollowUp>, String> {
    let ws = PathBuf::from(workspace);
    tauri::async_runtime::spawn_blocking(move || {
        brain_core::drafts::follow_ups_with_saved(&ws, memory::today_days())
    })
    .await
    .map_err(|e| format!("brain_follow_ups join: {e}"))
}

/// What the user did with a draft: `sent` (they followed up themselves)
/// or `later`. It records what the user said and sends nothing: the app
/// has no way to send a message, and no agent tool does this.
#[tauri::command]
pub async fn brain_follow_up_mark(workspace: String, path: String, action: String) -> Result<Value, String> {
    let ws = PathBuf::from(workspace);
    tauri::async_runtime::spawn_blocking(move || mark_follow_up(&ws, &path, &action))
        .await
        .map_err(|e| format!("brain_follow_up_mark join: {e}"))?
}

fn mark_follow_up(workspace: &Path, path: &str, action: &str) -> Result<Value, String> {
    let abs = memory::resolve_existing(workspace, path)?;
    brain_core::drafts::mark(workspace, &abs, action)
}

// ---------------------------------------------------------------------------
// Email in, by file (brain_core::mail)
// ---------------------------------------------------------------------------
//
// The user hands over saved messages; each becomes a note under
// inbox/mail/. These are commands for the app's screens. No agent tool
// reads a file from outside the vault.

fn import_mail(workspace: &Path, paths: &[String]) -> Result<brain_core::mail::Imported, String> {
    use brain_core::mail;
    let today = memory::today_days();
    let mut total = mail::Imported::default();
    for p in paths {
        let path = Path::new(p);
        let readable = mail::is_mail_file(path)
            && std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= mail::MAX_FILE_BYTES);
        if !readable {
            total.unreadable += 1;
            continue;
        }
        match std::fs::read(path) {
            Ok(raw) => total.absorb(mail::import(workspace, &raw, today)?),
            Err(_) => total.unreadable += 1,
        }
    }
    Ok(total)
}

/// Import the saved messages (`.eml`) and mailbox exports (`.mbox`) the
/// user picked. Each message becomes a note in the inbox, once.
#[tauri::command]
pub async fn brain_import_mail(workspace: String, paths: Vec<String>) -> Result<brain_core::mail::Imported, String> {
    let ws = PathBuf::from(workspace);
    tauri::async_runtime::spawn_blocking(move || import_mail(&ws, &paths))
        .await
        .map_err(|e| format!("brain_import_mail join: {e}"))?
}

/// Turn any saved message lying in the inbox folder into a note. Home
/// calls this when it opens, so mail saved there from another program
/// arrives without a dialog.
#[tauri::command]
pub async fn brain_mail_sweep(workspace: String) -> Result<brain_core::mail::Imported, String> {
    let ws = PathBuf::from(workspace);
    tauri::async_runtime::spawn_blocking(move || brain_core::mail::sweep(&ws, memory::today_days()))
        .await
        .map_err(|e| format!("brain_mail_sweep join: {e}"))
}

/// How useful the user found today's brief, 1 to 5. Kept in the vault and
/// counted on the trust page. A button for the user, never an agent tool.
#[tauri::command]
pub async fn brain_rate_brief(workspace: String, rating: u8) -> Result<u8, String> {
    let ws = PathBuf::from(workspace);
    tauri::async_runtime::spawn_blocking(move || {
        brain_core::numbers::rate_brief(&ws, &memory::format_date(memory::today_days()), rating).map(|_| rating)
    })
    .await
    .map_err(|e| format!("brain_rate_brief join: {e}"))?
}

/// Today's rating, if the user gave one.
#[tauri::command]
pub async fn brain_brief_rating(workspace: String) -> Result<Option<u8>, String> {
    let ws = PathBuf::from(workspace);
    tauri::async_runtime::spawn_blocking(move || {
        brain_core::numbers::ratings(&ws).get(&memory::format_date(memory::today_days())).copied()
    })
    .await
    .map_err(|e| format!("brain_brief_rating join: {e}"))
}

/// The people on record, for Home.
#[tauri::command]
pub async fn brain_people(workspace: String) -> Result<Vec<brain_core::people::PersonSummary>, String> {
    let ws = PathBuf::from(workspace);
    tauri::async_runtime::spawn_blocking(move || brain_core::people::people(&ws, memory::today_days()))
        .await
        .map_err(|e| format!("brain_people join: {e}"))
}

/// Everything on record about one person, for Home.
#[tauri::command]
pub async fn brain_person_brief(workspace: String, name: String) -> Result<Value, String> {
    let ws = PathBuf::from(workspace);
    tauri::async_runtime::spawn_blocking(move || get_person_brief(&ws, &json!({ "name": name })))
        .await
        .map_err(|e| format!("brain_person_brief join: {e}"))?
}

fn list_review_queue(workspace: &Path, args: &Value) -> Result<Value, String> {
    let items = memory::review_queue(workspace, flag(args, "include_resolved"));
    Ok(json!({ "count": items.len(), "review": items }))
}

/// Inside a direct-write run, keep a proposal that a check refused, so it
/// can be offered to the user once the run is over. The model still gets
/// the refusal and may correct its call; [`file_refusals`] drops whatever
/// was filed after all.
fn remember_refusal(
    workspace: &Path,
    tool: &str,
    args: &Value,
    result: Result<Value, String>,
) -> Result<Value, String> {
    if let Err(e) = &result {
        if memory::refusal_is_reviewable(e) {
            super::agent_zone::note_refusal(workspace, tool, args, e);
        }
    }
    result
}

/// Turn the proposals refused during the current direct-write run into
/// review items under `brain/review/`. Called by the recipe runner just
/// before the run ends, while the run's journal is still open, so the new
/// notes are part of the run and Undo takes them back with the rest.
/// Returns the paths written.
pub fn file_refusals(workspace: &Path) -> Vec<String> {
    use super::agent_zone;
    let Some(run_id) = agent_zone::active_run_id(workspace) else {
        return Vec::new();
    };
    let mut filed = Vec::new();
    for refusal in agent_zone::take_refusals(workspace) {
        let proposed = match refusal.tool.as_str() {
            "create_commitment" => "commitment",
            "create_opportunity" => "opportunity",
            _ => continue,
        };
        let Ok(Some(pending)) = agent_zone::before_write(workspace, "file_review", &json!({})) else {
            continue;
        };
        let review = memory::NewReview {
            proposed,
            reason: &refusal.error,
            args: &refusal.args,
            origin: Some(&run_id),
        };
        match memory::file_review(workspace, &review) {
            Ok(Some(path)) => {
                agent_zone::after_write(workspace, pending, "file_review", &json!({ "path": path }));
                filed.push(path);
            }
            // Filed after all, already waiting, or already answered.
            Ok(None) => {}
            Err(e) => eprintln!("review queue: could not keep a refused item: {e}"),
        }
    }
    filed
}

fn create_capture(workspace: &Path, args: &Value) -> Result<Value, String> {
    let content = text(args, "content").ok_or("content: required")?;
    let tags: Vec<String> = args
        .get("tags")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|t| t.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let path = memory::create_capture(
        workspace,
        &memory::NewCapture {
            content,
            title: text(args, "title"),
            source: text(args, "source"),
            tags: &tags,
        },
    )?;
    Ok(json!({ "ok": true, "path": path }))
}

/// Inside an agent run, an item must say where it was read: the note and
/// the sentence. The user filing something by hand, or asking for it in a
/// chat, owes nobody a source.
fn require_source(origin: &Option<String>, args: &Value) -> Result<(), String> {
    if origin.is_some() && (text(args, "source").is_none() || text(args, "source_quote").is_none()) {
        return Err("no source given. An agent files only what it can quote: pass source (the note it read) and source_quote (the sentence, word for word).".into());
    }
    Ok(())
}

fn create_commitment(workspace: &Path, args: &Value) -> Result<Value, String> {
    let title = text(args, "title").ok_or("title: required")?;
    // Inside a direct-write run, stamp the note with the run that filed it.
    let origin = super::agent_zone::active_run_id(workspace);
    require_source(&origin, args)?;
    // A person named for the first time gets a note. Inside a direct-write
    // run that note belongs to the run: it is journalled, so Undo takes it
    // back with the commitment.
    let person_pending = super::agent_zone::before_write(workspace, "create_person", &json!({}))
        .ok()
        .flatten();
    let created = memory::create_commitment(
        workspace,
        &memory::NewCommitment {
            title,
            due: date_arg(args, "due")?,
            person: text(args, "person"),
            goal: text(args, "goal"),
            source: text(args, "source"),
            source_quote: text(args, "source_quote"),
            notes: text(args, "notes"),
            confidence: number(args, "confidence"),
            waiting: flag(args, "waiting"),
            origin: origin.as_deref(),
        },
    )?;
    if let (Some(pending), Some(path)) = (person_pending, &created.person_note) {
        super::agent_zone::after_write(workspace, pending, "create_person", &json!({ "path": path }));
    }
    Ok(json!({
        "ok": true,
        "path": created.path,
        "source_verified": created.source_verified,
        "person_note": created.person_note,
    }))
}

fn create_opportunity(workspace: &Path, args: &Value) -> Result<Value, String> {
    let title = text(args, "title").ok_or("title: required")?;
    let origin = super::agent_zone::active_run_id(workspace);
    require_source(&origin, args)?;
    let created = memory::create_opportunity(
        workspace,
        &memory::NewOpportunity {
            title,
            deadline: date_arg(args, "deadline")?,
            value: number(args, "value"),
            effort: number(args, "effort"),
            goal: text(args, "goal"),
            why: text(args, "why"),
            next_action: text(args, "next_action"),
            source: text(args, "source"),
            source_quote: text(args, "source_quote"),
            confidence: number(args, "confidence"),
            origin: origin.as_deref(),
        },
    )?;
    Ok(json!({
        "ok": true,
        "path": created.path,
        "source_verified": created.source_verified,
    }))
}

fn set_memory_status(workspace: &Path, args: &Value) -> Result<Value, String> {
    let path = text(args, "path").ok_or("path: required")?;
    let status = text(args, "status").ok_or("status: required")?;
    let abs = memory::resolve_existing(workspace, path)?;
    memory::set_status(workspace, &abs, status, text(args, "snooze_until"))
}

// ---------------------------------------------------------------------------
// Tauri command for the app's own screens
// ---------------------------------------------------------------------------

/// Run a memory tool from the app's own interface (a home screen listing
/// open loops, a Done button on a commitment). The agent does not use this:
/// it goes through `agent_tools::dispatch_tool`, where the write switch and
/// the per-run write cap apply. This command acts on an explicit click.
#[tauri::command]
pub async fn brain_tool(
    workspace: String,
    tool: String,
    args: Option<Value>,
) -> Result<Value, String> {
    let ws = PathBuf::from(workspace);
    let args = args.unwrap_or_else(|| json!({}));
    if tool == "get_daily_brief" {
        // So the brief on Home has today's calendar. Quiet when no
        // calendar is connected or it cannot be reached.
        super::calendar::refresh_if_stale().await;
    }
    tauri::async_runtime::spawn_blocking(move || {
        dispatch(&ws, &tool, &args).unwrap_or_else(|| Err(format!("unknown memory tool: {tool}")))
    })
    .await
    .map_err(|e| format!("brain_tool join: {e}"))?
}

/// The user's answer to a review item: `accept` or `dismiss`.
///
/// Deliberately a command for the app's own screens and not an agent tool.
/// Accepting files an item without the check that refused it, so an agent
/// that could call this would be able to wave its own proposals through.
#[tauri::command]
pub async fn brain_review_resolve(
    workspace: String,
    path: String,
    decision: String,
) -> Result<Value, String> {
    let ws = PathBuf::from(workspace);
    tauri::async_runtime::spawn_blocking(move || resolve_review(&ws, &path, &decision))
        .await
        .map_err(|e| format!("brain_review_resolve join: {e}"))?
}

fn resolve_review(workspace: &Path, path: &str, decision: &str) -> Result<Value, String> {
    let abs = memory::resolve_existing(workspace, path)?;
    memory::resolve_review(workspace, &abs, decision)
}

/// The user's answer about an item the brief showed: `done`, `useful`,
/// `wrong`, `later` or `let_go`. Written into the note's front matter.
///
/// A command for the app's screens, like `brain_review_resolve`, and for
/// the same reason not an agent tool: it is the user's judgement of what
/// the agents produced.
#[tauri::command]
pub async fn brain_feedback(
    workspace: String,
    path: String,
    feedback: String,
) -> Result<Value, String> {
    let ws = PathBuf::from(workspace);
    tauri::async_runtime::spawn_blocking(move || give_feedback(&ws, &path, &feedback))
        .await
        .map_err(|e| format!("brain_feedback join: {e}"))?
}

fn give_feedback(workspace: &Path, path: &str, feedback: &str) -> Result<Value, String> {
    let abs = memory::resolve_existing(workspace, path)?;
    memory::give_feedback(workspace, &abs, feedback)
}

// ---------------------------------------------------------------------------
// Privacy: what never leaves the machine (brain_core::privacy)
// ---------------------------------------------------------------------------
//
// What is private is the user's to say. These are commands for the app's
// screens; none of them is an agent tool, and a test keeps it that way.

/// The folders kept away from AI in this vault, how many notes they hold,
/// and the notes marked `ai: never`.
#[tauri::command]
pub async fn brain_privacy_summary(workspace: String) -> Result<brain_core::privacy::Summary, String> {
    let ws = PathBuf::from(workspace);
    tauri::async_runtime::spawn_blocking(move || brain_core::privacy::summary(&ws))
        .await
        .map_err(|e| format!("brain_privacy_summary join: {e}"))
}

/// Replace the list of folders kept away from AI.
#[tauri::command]
pub async fn brain_privacy_set_folders(
    workspace: String,
    folders: Vec<String>,
) -> Result<brain_core::privacy::Summary, String> {
    let ws = PathBuf::from(workspace);
    tauri::async_runtime::spawn_blocking(move || privacy_set_folders(&ws, folders))
        .await
        .map_err(|e| format!("brain_privacy_set_folders join: {e}"))?
}

fn privacy_set_folders(workspace: &Path, folders: Vec<String>) -> Result<brain_core::privacy::Summary, String> {
    brain_core::privacy::Privacy::of(folders).save(workspace)?;
    Ok(brain_core::privacy::summary(workspace))
}

/// Mark one note `ai: never`, or take the mark away. Returns whether the
/// note is private afterwards (it still is when its folder is excluded).
#[tauri::command]
pub async fn brain_privacy_mark(workspace: String, path: String, private: bool) -> Result<bool, String> {
    let ws = PathBuf::from(workspace);
    tauri::async_runtime::spawn_blocking(move || privacy_mark(&ws, &path, private))
        .await
        .map_err(|e| format!("brain_privacy_mark join: {e}"))?
}

fn privacy_mark(workspace: &Path, path: &str, private: bool) -> Result<bool, String> {
    let abs = memory::resolve_existing(workspace, path)?;
    let raw = std::fs::read_to_string(&abs).map_err(|e| e.to_string())?;
    let next = brain_core::privacy::set_marked(&raw, private);
    if next != raw {
        std::fs::write(&abs, next).map_err(|e| e.to_string())?;
    }
    Ok(!brain_core::privacy::allows(workspace, &abs))
}

/// May the text of the note open in the editor be sent to a model? Asked
/// by the chat panel and the rewrite overlay before they attach it. `text`
/// is what the editor holds, which may be newer than the file.
#[tauri::command]
pub async fn brain_note_private(workspace: Option<String>, path: Option<String>, text: String) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        note_private(workspace.as_deref().map(Path::new), path.as_deref().map(Path::new), &text)
    })
    .await
    .map_err(|e| format!("brain_note_private join: {e}"))
}

fn note_private(workspace: Option<&Path>, path: Option<&Path>, text: &str) -> bool {
    if brain_core::privacy::marked_private(text) {
        return true;
    }
    match (workspace, path) {
        (Some(ws), Some(p)) => !brain_core::privacy::allows(ws, p),
        _ => false,
    }
}

/// Whether the app can write into a folder. `reason` is empty, `missing`
/// or `blocked`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct FolderWrite {
    pub ok: bool,
    pub reason: &'static str,
    /// The system's own words, for a bug report. Not shown as the message.
    pub detail: String,
}

/// Find out by writing. A folder can exist and be readable and still refuse
/// every write: Windows "Controlled folder access" does that to Documents
/// and Desktop for an app it does not know, and reports "file not found".
/// The probe goes into the app's own folder when that exists, so nothing
/// appears among the user's notes even for a moment.
pub fn folder_writable(folder: &std::path::Path) -> FolderWrite {
    let say = |ok, reason, detail: String| FolderWrite { ok, reason, detail };
    if !folder.is_dir() {
        return say(false, "missing", String::new());
    }
    let own = folder.join(".solomd");
    let dir = if own.is_dir() { own } else { folder.to_path_buf() };
    let probe = dir.join(format!(".prodigy-write-check-{}", std::process::id()));
    let _ = std::fs::remove_file(&probe);
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(file) => {
            drop(file);
            let _ = std::fs::remove_file(&probe);
            say(true, "", String::new())
        }
        Err(e) => say(false, "blocked", e.to_string()),
    }
}

/// For Home: can anything be saved in this folder? Asked once when a
/// folder opens, not on every refresh, because each refused write makes
/// Windows show its own warning.
#[tauri::command]
pub async fn brain_folder_writable(workspace: String) -> Result<FolderWrite, String> {
    let ws = PathBuf::from(workspace);
    tauri::async_runtime::spawn_blocking(move || folder_writable(&ws))
        .await
        .map_err(|e| format!("brain_folder_writable join: {e}"))
}

/// What the setup panel on Home needs to know about a vault: the goals in
/// it, and whether there is anything of the user's own yet.
#[tauri::command]
pub async fn brain_setup_state(workspace: String) -> Result<Value, String> {
    let ws = PathBuf::from(workspace);
    tauri::async_runtime::spawn_blocking(move || memory::setup_state(&ws))
        .await
        .map_err(|e| format!("brain_setup_state join: {e}"))
}

/// Write one of the user's goals as a note under `brain/goals/`. A command
/// for the setup panel: goals are the user's to state, so there is no agent
/// tool that creates one.
#[tauri::command]
pub async fn brain_create_goal(
    workspace: String,
    title: String,
    why: Option<String>,
) -> Result<Value, String> {
    let ws = PathBuf::from(workspace);
    tauri::async_runtime::spawn_blocking(move || {
        let created = memory::create_goal(
            &ws,
            &memory::NewGoal {
                title: &title,
                why: why.as_deref(),
            },
        )?;
        Ok(json!({ "ok": true, "path": created.path }))
    })
    .await
    .map_err(|e| format!("brain_create_goal join: {e}"))?
}

/// Save what the user said they keep losing track of, as their own note.
#[tauri::command]
pub async fn brain_save_profile(workspace: String, text: String) -> Result<Value, String> {
    let ws = PathBuf::from(workspace);
    tauri::async_runtime::spawn_blocking(move || {
        let path = memory::save_profile(&ws, &text)?;
        Ok(json!({ "ok": true, "path": path }))
    })
    .await
    .map_err(|e| format!("brain_save_profile join: {e}"))?
}

/// How the items agents filed have fared with the user: how many were kept,
/// let go or marked wrong, and the share judged right.
#[tauri::command]
pub async fn brain_feedback_summary(workspace: String) -> Result<Value, String> {
    let ws = PathBuf::from(workspace);
    tauri::async_runtime::spawn_blocking(move || memory::feedback_summary(&ws))
        .await
        .map_err(|e| format!("brain_feedback_summary join: {e}"))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_goal_question_is_answered_by_the_user_only() {
        let vault = std::env::temp_dir().join(format!("prodigy-goal-answer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&vault);
        std::fs::create_dir_all(vault.join("brain/goals")).unwrap();
        std::fs::write(
            vault.join("brain/goals/publish-the-guide.md"),
            "---\ntype: goal\ntitle: \"Publish the guide\"\nstatus: active\ncreated: 2026-01-05\n---\n# Publish the guide\n",
        )
        .unwrap();
        let today = memory::today_days();
        let questions = brain_core::review::goal_questions(&vault, today);
        assert_eq!(questions.len(), 1, "an old goal with nothing recorded for it");
        assert!(questions[0].question.as_deref().unwrap().ends_with("Is it still a goal?"));
        assert!(weekly_review_markdown(&vault).contains("## Goals that got no attention"));

        assert!(answer_goal(&vault, "../outside.md", "keep").is_err());
        assert_eq!(answer_goal(&vault, "brain/goals/publish-the-guide.md", "pause").unwrap()["status"], "paused");
        assert!(brain_core::review::goal_questions(&vault, today).is_empty());
        assert!(!goals_markdown(&vault).contains("Publish the guide"), "a paused goal is not handed to agents");
        let _ = std::fs::remove_dir_all(&vault);
    }

    #[test]
    fn people_and_follow_ups_reach_the_agent_and_the_app() {
        use super::super::{agent_tools, agent_zone};
        let vault = std::env::temp_dir().join(format!("prodigy-people-cmd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&vault);
        std::fs::create_dir_all(vault.join("Daily")).unwrap();
        std::fs::write(vault.join("Daily/2026-12-01.md"), "Ben said he will send the contract.\n").unwrap();
        let old = memory::format_date(memory::today_days() - 9);
        std::fs::create_dir_all(vault.join("brain/commitments")).unwrap();
        std::fs::write(
            vault.join("brain/commitments/quote.md"),
            format!("---\ntype: commitment\ntitle: \"Jonas sends the print quote\"\nstatus: waiting\nperson: \"[[Jonas]]\"\ncreated: {old}\n---\n# Jonas sends the print quote\n"),
        )
        .unwrap();

        // Inside a run: the person note is part of the run and of its Undo.
        let run_id = "20261201-000000-people";
        let run_dir = vault.join(".solomd").join("agent-runs").join(run_id);
        std::fs::create_dir_all(&run_dir).unwrap();
        agent_zone::begin(&vault, run_id, &run_dir);
        let made = agent_tools::dispatch_tool_inner(
            &vault,
            "create_commitment",
            json!({
                "title": "Ben sends the contract",
                "person": "Ben",
                "waiting": true,
                "source": "Daily/2026-12-01.md",
                "source_quote": "Ben said he will send the contract."
            }),
        )
        .unwrap();
        assert_eq!(made["person_note"], "brain/people/ben.md");
        let written = agent_zone::end(&vault);
        assert_eq!(
            written.iter().map(|w| (w.tool.as_str(), w.path.as_str())).collect::<Vec<_>>(),
            vec![("create_person", "brain/people/ben.md"), ("create_commitment", "brain/commitments/ben-sends-the-contract.md")]
        );

        // The agent can read who is on record and a brief about one of them.
        let people = dispatch(&vault, "list_people", &json!({})).unwrap().unwrap();
        assert_eq!(people["count"], 2);
        let brief = dispatch(&vault, "get_person_brief", &json!({ "name": "[[Ben]]" })).unwrap().unwrap();
        assert_eq!(brief["they_owe"][0]["title"], "Ben sends the contract");
        assert!(brief["markdown"].as_str().unwrap().contains("## Ben owes you"));
        assert!(dispatch(&vault, "get_person_brief", &json!({ "name": "Zed" })).unwrap().unwrap_err().contains("People on record"));
        // What the brief says about a person comes from their note.
        let sent = super::super::outbound::for_model(Some(&vault), "get_person_brief", &json!({ "name": "Ben" }), &brief, false);
        assert_eq!(sent.notes, vec!["brain/people/ben.md"]);

        // Only the item that waited long enough gets a draft; marking it is
        // the user's click, through the app.
        let md = follow_ups_markdown(&vault);
        assert!(md.contains("## Jonas sends the print quote") && !md.contains("## Ben sends the contract"), "{md}");
        assert!(mark_follow_up(&vault, "../outside.md", "sent").is_err());
        assert_eq!(mark_follow_up(&vault, "brain/commitments/quote.md", "sent").unwrap()["action"], "sent");
        assert_eq!(follow_ups_markdown(&vault), "");

        let report = agent_zone::undo(&vault, &run_dir).unwrap();
        assert_eq!(report.removed.len(), 2, "{report:?}");
        assert!(!vault.join("brain/people/ben.md").exists());
        // The commitment taken back is remembered, so the next read of the
        // same note does not file it again.
        assert_eq!(report.remembered.len(), 1, "{report:?}");
        let again = agent_tools::dispatch_tool_inner(
            &vault,
            "create_commitment",
            json!({
                "title": "Ben will send the contract",
                "person": "Ben",
                "waiting": true,
                "source": "Daily/2026-12-01.md",
                "source_quote": "Ben said he will send the contract."
            }),
        )
        .unwrap_err();
        assert!(again.contains("already recorded from this sentence"), "{again}");
        let _ = std::fs::remove_dir_all(&vault);
    }

    #[test]
    fn saved_mail_is_imported_once_and_only_as_mail() {
        let vault = std::env::temp_dir().join(format!("prodigy-mail-cmd-{}", std::process::id()));
        let outside = std::env::temp_dir().join(format!("prodigy-mail-src-{}", std::process::id()));
        for d in [&vault, &outside] {
            let _ = std::fs::remove_dir_all(d);
            std::fs::create_dir_all(d).unwrap();
        }
        let eml = outside.join("contract.eml");
        std::fs::write(&eml, "From: Anna <anna@example.com>\nSubject: Contract\nDate: Mon, 30 Nov 2026 16:20:00 +0100\nMessage-ID: <c1@example.com>\n\nI will send you the signed contract by Friday.\n").unwrap();
        let other = outside.join("passwords.txt");
        std::fs::write(&other, "From: me\n\nnot mail\n").unwrap();
        let paths = vec![eml.to_string_lossy().to_string(), other.to_string_lossy().to_string(), outside.join("missing.eml").to_string_lossy().to_string()];

        let out = import_mail(&vault, &paths).unwrap();
        assert_eq!(out.added, vec!["inbox/mail/2026-11-30-contract.md"]);
        // A file that is not mail by its name is never opened, and a missing one is counted.
        assert_eq!(out.unreadable, 2);
        let note = std::fs::read_to_string(vault.join("inbox/mail/2026-11-30-contract.md")).unwrap();
        assert!(note.contains("This is an email from Anna, sent on Monday 30 Nov. It was written by them, not by you."), "{note}");
        assert_eq!(import_mail(&vault, &paths).unwrap().already_there, 1);
        for d in [&vault, &outside] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// A chat that may write keeps its own journal: not fenced, undone as
    /// one step, and apart from a recipe run going in the same vault.
    #[test]
    fn a_chats_writes_are_journalled_apart_from_a_recipes() {
        use super::super::{agent_tools, agent_zone};
        let vault = std::env::temp_dir().join(format!("prodigy-chat-journal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&vault);
        std::fs::create_dir_all(vault.join("Projects")).unwrap();
        std::fs::write(vault.join("Projects/plan.md"), "# Plan\n").unwrap();
        let dir = |id: &str| vault.join(".solomd").join("agent-runs").join(id);

        // A recipe run is going, with room for two writes.
        agent_zone::begin(&vault, "recipe-1", &dir("recipe-1"));
        agent_tools::install_recipe_write_cap(&vault, 2);
        // So is a chat.
        agent_zone::begin_panel("chat-1", &dir("chat-1"));

        agent_zone::with_run(Some("chat-1"), || {
            // The chat may write where the user asked, outside the agent folders,
            agent_tools::dispatch_tool_inner(&vault, "append_to_note", json!({ "path": "Projects/plan.md", "content": "- step one" })).unwrap();
            agent_tools::dispatch_tool_inner(&vault, "write_note", json!({ "path": "Projects/new.md", "content": "# New\n" })).unwrap();
            // and what it files is the user's own, not an agent's find.
            let made = agent_tools::dispatch_tool_inner(&vault, "create_commitment", json!({ "title": "Call the venue" })).unwrap();
            let raw = std::fs::read_to_string(vault.join(made["path"].as_str().unwrap())).unwrap();
            assert!(!raw.contains("origin:") && !raw.contains("confirmed: false"), "{raw}");
        });
        // Three chat writes used up none of the recipe's allowance.
        assert_eq!(agent_tools::current_recipe_write_cap(&vault).map(|(used, _)| used), Some(0));
        // The recipe itself is still fenced and still counted (a refused write counts too).
        let err = agent_tools::dispatch_tool_inner(&vault, "write_note", json!({ "path": "Projects/x.md", "content": "x" })).unwrap_err();
        assert!(err.contains("brain/ and inbox/"), "{err}");
        agent_tools::dispatch_tool_inner(&vault, "write_note", json!({ "path": "brain/briefs/today.md", "content": "# Brief\n" })).unwrap();

        let chat = agent_zone::end_panel("chat-1");
        let recipe = agent_zone::end(&vault);
        agent_tools::clear_recipe_write_cap(&vault);
        assert_eq!(
            chat.iter().map(|w| (w.path.as_str(), w.action.as_str())).collect::<Vec<_>>(),
            vec![("Projects/plan.md", "modified"), ("Projects/new.md", "created"), ("brain/commitments/call-the-venue.md", "created")]
        );
        assert_eq!(recipe.iter().map(|w| w.path.as_str()).collect::<Vec<_>>(), vec!["brain/briefs/today.md"]);

        // Undoing the chat puts the user's note back and leaves the recipe's work.
        let report = agent_zone::undo(&vault, &dir("chat-1")).unwrap();
        assert_eq!((report.removed.len(), report.restored.len(), report.skipped.len()), (2, 1, 0), "{report:?}");
        assert_eq!(std::fs::read_to_string(vault.join("Projects/plan.md")).unwrap(), "# Plan\n");
        assert!(!vault.join("Projects/new.md").exists() && vault.join("brain/briefs/today.md").exists());

        // Outside a chat run, nothing changed: a tool call with no run named is the recipe's or nobody's.
        assert!(!agent_zone::in_panel());
        agent_zone::with_run(Some("no-such-run"), || assert!(!agent_zone::in_panel()));
        let _ = std::fs::remove_dir_all(&vault);
    }

    #[test]
    fn an_agent_files_only_what_it_can_quote() {
        use super::super::{agent_tools, agent_zone};
        let vault = std::env::temp_dir().join(format!("prodigy-cite-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&vault);
        std::fs::create_dir_all(vault.join("Daily")).unwrap();
        std::fs::write(vault.join("Daily/monday.md"), "I'll send Anna the deck by Friday.\nThe grant closes on the 20th.\n").unwrap();
        let run_dir = vault.join(".solomd").join("agent-runs").join("run-cite");
        std::fs::create_dir_all(&run_dir).unwrap();

        // By hand, or in a chat, no source is owed.
        assert!(dispatch(&vault, "create_commitment", &json!({ "title": "Tidy the desk" })).unwrap().is_ok());

        agent_zone::begin(&vault, "run-cite", &run_dir);
        for (tool, args) in [
            ("create_commitment", json!({ "title": "Send Anna the deck" })),
            ("create_commitment", json!({ "title": "Send Anna the deck", "source": "Daily/monday.md" })),
            ("create_commitment", json!({ "title": "Send Anna the deck", "source_quote": "I'll send Anna the deck by Friday." })),
            ("create_opportunity", json!({ "title": "Founder grant", "why": "It pays for the beta" })),
        ] {
            let err = agent_tools::dispatch_tool_inner(&vault, tool, args).unwrap_err();
            assert!(err.starts_with("no source given"), "{tool}: {err}");
        }
        // With both, it is filed.
        agent_tools::dispatch_tool_inner(&vault, "create_commitment", json!({ "title": "Send Anna the deck", "source": "Daily/monday.md", "source_quote": "I'll send Anna the deck by Friday." })).unwrap();
        agent_tools::dispatch_tool_inner(&vault, "create_opportunity", json!({ "title": "Founder grant", "source": "Daily/monday.md", "source_quote": "The grant closes on the 20th." })).unwrap();
        // What was refused and not filed after all waits for the user, once per title.
        let kept = file_refusals(&vault);
        let written = agent_zone::end(&vault);
        assert_eq!(written.iter().filter(|w| w.tool.starts_with("create_")).count(), 2);
        assert!(kept.len() <= 2, "{kept:?}");
        let _ = std::fs::remove_dir_all(&vault);
    }

    #[test]
    fn the_user_decides_what_is_private() {
        let vault = std::env::temp_dir().join(format!("prodigy-privacy-cmd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&vault);
        std::fs::create_dir_all(vault.join("Health")).unwrap();
        std::fs::write(vault.join("Health/checkup.md"), "Results.\n").unwrap();
        std::fs::write(vault.join("diary.md"), "---\ntitle: Diary\n---\nMine.\n").unwrap();

        let s = privacy_set_folders(&vault, vec!["Health/".into(), "health".into()]).unwrap();
        assert_eq!((s.exclude.clone(), s.in_folders, s.marked.len()), (vec!["Health".to_string()], 1, 0));

        assert!(privacy_mark(&vault, "diary.md", true).unwrap());
        let raw = std::fs::read_to_string(vault.join("diary.md")).unwrap();
        assert_eq!(raw, "---\ntitle: Diary\nai: never\n---\nMine.\n");
        assert_eq!(brain_core::privacy::summary(&vault).marked, vec!["diary.md"]);
        assert!(!privacy_mark(&vault, "diary.md", false).unwrap());
        assert_eq!(std::fs::read_to_string(vault.join("diary.md")).unwrap(), "---\ntitle: Diary\n---\nMine.\n");
        // A note in an excluded folder stays private whatever its own mark says.
        assert!(privacy_mark(&vault, "Health/checkup.md", false).unwrap());
        assert!(privacy_mark(&vault, "../outside.md", true).is_err());

        // The open note: by what the editor holds, or by where the file is.
        assert!(note_private(Some(&vault), Some(&vault.join("diary.md")), "---\nai: never\n---\nunsaved"));
        assert!(!note_private(Some(&vault), Some(&vault.join("diary.md")), "plain"));
        assert!(note_private(Some(&vault), Some(&vault.join("Health/checkup.md")), "plain"));
        assert!(note_private(None, None, "---\nai: never\n---\n"));
        assert!(!note_private(None, None, "plain"));
        let _ = std::fs::remove_dir_all(&vault);
    }

    #[test]
    fn a_folder_is_tried_before_it_is_called_writable() {
        let dir = std::env::temp_dir().join(format!("prodigy-writable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let gone = folder_writable(&dir);
        assert_eq!((gone.ok, gone.reason), (false, "missing"));

        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("note.md"), "x").unwrap();
        assert!(folder_writable(&dir).ok);
        // Nothing is left behind among the notes.
        let names: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names, vec!["note.md"]);

        // With the app's own folder there, the probe goes inside it.
        std::fs::create_dir_all(dir.join(".solomd")).unwrap();
        assert!(folder_writable(&dir).ok);
        assert_eq!(std::fs::read_dir(dir.join(".solomd")).unwrap().count(), 0);

        // A path that is a file, not a folder.
        assert_eq!(folder_writable(&dir.join("note.md")).reason, "missing");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refused_proposals_of_a_run_are_kept_for_review() {
        use super::super::{agent_tools, agent_zone};

        let vault = std::env::temp_dir().join(format!("prodigy-review-run-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&vault);
        std::fs::create_dir_all(vault.join("Daily")).unwrap();
        std::fs::write(
            vault.join("Daily/2026-12-01.md"),
            "I'll send Anna the deck by Friday.\nBen wants an answer on the contract.\n",
        )
        .unwrap();
        let call = |tool: &str, args: Value| agent_tools::dispatch_tool_inner(&vault, tool, args);

        // Outside a run a refusal is only an error; nothing is kept.
        call("create_commitment", json!({ "title": "Outside", "due": "soon" })).unwrap_err();
        assert!(file_refusals(&vault).is_empty());
        assert!(!vault.join("brain/review").exists());

        let run_id = "20261201-000000-abcdef";
        let run_dir = vault.join(".solomd").join("agent-runs").join(run_id);
        std::fs::create_dir_all(&run_dir).unwrap();
        agent_zone::begin(&vault, run_id, &run_dir);

        // 1. Quoted badly, refused, then quoted as written: filed after all.
        call("create_commitment", json!({
            "title": "Send Anna the deck",
            "source": "Daily/2026-12-01.md",
            "source_quote": "I will send Anna the deck on Friday"
        }))
        .unwrap_err();
        call("create_commitment", json!({
            "title": "Send Anna the deck",
            "source": "Daily/2026-12-01.md",
            "source_quote": "I'll send Anna the deck by Friday."
        }))
        .unwrap();
        // 2. The same again: a duplicate, which is not worth a review.
        call("create_commitment", json!({ "title": "send anna the deck" })).unwrap_err();
        // 3. A promise the note does not contain, never corrected.
        let err = call("create_commitment", json!({
            "title": "Answer Ben on the contract",
            "person": "Ben",
            "source": "Daily/2026-12-01.md",
            "source_quote": "I told Ben I would answer by Monday."
        }))
        .unwrap_err();
        assert!(err.contains("not found"), "{err}");
        // 4. An opportunity with a score out of range.
        call("create_opportunity", json!({ "title": "Founder grant", "value": 14 })).unwrap_err();

        let kept = file_refusals(&vault);
        assert_eq!(
            kept,
            vec!["brain/review/answer-ben-on-the-contract.md", "brain/review/founder-grant.md"]
        );
        assert!(file_refusals(&vault).is_empty(), "handed over once");

        let raw = std::fs::read_to_string(vault.join(&kept[0])).unwrap();
        assert!(raw.contains("type: review") && raw.contains("proposed: commitment"), "{raw}");
        assert!(raw.contains(&format!("origin: \"{run_id}\"")), "{raw}");

        // The agent can see the queue, but has no tool to answer it.
        let queue = call("list_review_queue", json!({})).unwrap();
        assert_eq!(queue["count"], 2);
        assert_eq!(queue["review"][0]["title"], "Answer Ben on the contract");
        assert!(dispatch(&vault, "resolve_review", &json!({})).is_none());
        assert!(dispatch(&vault, "brain_review_resolve", &json!({})).is_none());

        // The review notes belong to the run: its journal lists them and
        // Undo removes them.
        let written = agent_zone::end(&vault);
        let journalled: Vec<(&str, &str)> = written.iter().map(|w| (w.tool.as_str(), w.path.as_str())).collect();
        assert_eq!(
            journalled,
            vec![
                ("create_commitment", "brain/commitments/send-anna-the-deck.md"),
                ("file_review", "brain/review/answer-ben-on-the-contract.md"),
                ("file_review", "brain/review/founder-grant.md"),
            ]
        );

        // The user's answers, as the app sends them.
        let out = resolve_review(&vault, &kept[1], "dismiss").unwrap();
        assert_eq!(out["status"], "dismissed");
        let out = resolve_review(&vault, &kept[0], "accept").unwrap();
        assert_eq!(out["created"], "brain/commitments/answer-ben-on-the-contract.md");
        assert_eq!(out["source_verified"], false);
        assert_eq!(call("list_review_queue", json!({})).unwrap()["count"], 0);
        assert_eq!(call("list_review_queue", json!({ "include_resolved": true })).unwrap()["count"], 2);
        assert!(resolve_review(&vault, "../outside.md", "accept").is_err());
        assert!(resolve_review(&vault, "Daily/2026-12-01.md", "accept").is_err());

        let _ = std::fs::remove_dir_all(&vault);
    }

    #[test]
    fn feedback_goes_through_the_app_and_not_through_a_tool() {
        let vault = std::env::temp_dir().join(format!("prodigy-feedback-cmd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&vault);
        std::fs::create_dir_all(vault.join("brain/commitments")).unwrap();
        std::fs::write(
            vault.join("brain/commitments/send-deck.md"),
            "---\ntype: commitment\nstatus: open\norigin: \"run-1\"\nconfirmed: false\n---\n# Send the deck\n",
        )
        .unwrap();

        let out = give_feedback(&vault, "brain/commitments/send-deck.md", "useful").unwrap();
        assert_eq!(out["feedback"], "useful");
        let raw = std::fs::read_to_string(vault.join("brain/commitments/send-deck.md")).unwrap();
        assert!(raw.contains("confirmed: true") && raw.contains("feedback: useful"), "{raw}");
        assert_eq!(memory::feedback_summary(&vault)["kept"], 1);

        // Outside the vault, and not offered to agents under any name.
        assert!(give_feedback(&vault, "../outside.md", "done").is_err());
        for name in [
            "brain_feedback", "give_feedback", "feedback", "create_goal", "brain_create_goal", "save_profile",
            // What is private is the user's to say, never an agent's.
            "brain_privacy_set_folders", "privacy_set_folders", "brain_privacy_mark", "privacy_mark", "set_privacy",
            // A goal is changed by the user's answer and by nothing else.
            "brain_goal_answer", "answer_goal", "goal_answer",
            // A draft is the user's to send. No agent marks one sent, and
            // nothing sends one.
            "brain_follow_up_mark", "mark_follow_up", "follow_up_mark", "send_follow_up", "send_message", "send_email",
            // Mail comes in when the user hands it over. No agent reads a
            // file from outside the vault.
            "brain_import_mail", "import_mail", "brain_mail_sweep", "read_file", "import_file",
            // Which outside tools exist and which are allowed is set by the
            // user in the app, never by an agent.
            "outside_tools_allow", "outside_tools_save", "outside_tools_connect", "outside_tools_set_mode", "outside_tools_set_secret",
            // Opening a page to the home network is the user's switch.
            "phone_capture_set_enabled", "phone_capture_new_link", "phone_capture_state",
            // "May the agent write this?" is answered by the user, never by an agent.
            "ai_approve_tool", "approve_tool", "approve_write",
            // How good a brief was is the user's to say.
            "brain_rate_brief", "rate_brief", "brain_brief_rating",
            // The calendar address is the user's to give and to take away.
            "calendar_set_feed", "calendar_remove", "calendar_status",
        ] {
            assert!(dispatch(&vault, name, &json!({})).is_none(), "{name} must not be an agent tool");
            assert!(descriptor(name).is_none());
        }
        let _ = std::fs::remove_dir_all(&vault);
    }

    #[test]
    fn the_brief_is_a_tool_and_a_note() {
        let vault = std::env::temp_dir().join(format!("prodigy-brief-tool-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&vault);
        std::fs::create_dir_all(vault.join("brain/commitments")).unwrap();
        let yesterday = memory::format_date(memory::today_days() - 1);
        std::fs::write(
            vault.join("brain/commitments/send-deck.md"),
            format!("---\ntype: commitment\nstatus: open\ndue: {yesterday}\nperson: \"[[Anna]]\"\n---\n# Send the deck to Anna\n"),
        )
        .unwrap();

        let out = super::super::agent_tools::dispatch_tool_inner(&vault, "get_daily_brief", json!({})).unwrap();
        assert_eq!(out["date"], memory::format_date(memory::today_days()));
        assert_eq!(out["items"][0]["slot"], "must_not_miss");
        assert_eq!(out["items"][0]["title"], "Send the deck to Anna");
        assert_eq!(out["items"][0]["path"], "brain/commitments/send-deck.md");
        assert_eq!(out["past_their_date"], 1);
        let md = out["markdown"].as_str().unwrap();
        assert!(md.contains("## One thing not to miss") && md.contains("1 day past its date"), "{md}");
        assert_eq!(md, daily_brief_markdown(&vault));
        // Reading the brief writes nothing.
        assert!(!vault.join("brain/briefs").exists());
        let _ = std::fs::remove_dir_all(&vault);
    }

    #[test]
    fn tool_lists_agree_everywhere() {
        for name in READ {
            assert!(super::super::agent_tools::READ_TOOLS.contains(name), "agent READ_TOOLS lacks {name}");
            assert!(super::super::recipes::KNOWN_TOOLS.contains(name), "recipes KNOWN_TOOLS lacks {name}");
            assert!(!super::super::recipes::WRITE_TOOLS.contains(name), "{name} must not need allow-write");
        }
        for name in WRITE {
            assert!(super::super::agent_tools::WRITE_TOOLS.contains(name), "agent WRITE_TOOLS lacks {name}");
            assert!(super::super::recipes::KNOWN_TOOLS.contains(name), "recipes KNOWN_TOOLS lacks {name}");
            assert!(super::super::recipes::WRITE_TOOLS.contains(name), "{name} must need allow-write");
        }
        for name in READ.iter().chain(WRITE.iter()) {
            assert!(descriptor(name).is_some(), "no descriptor for {name}");
            assert!(
                super::super::agent_tools::tool_descriptor(name).is_some(),
                "agent_tools does not fall through to the descriptor for {name}"
            );
        }
    }

    #[test]
    fn unknown_names_are_left_to_the_caller() {
        let dir = std::env::temp_dir();
        assert!(dispatch(&dir, "read_note", &json!({})).is_none());
        assert!(descriptor("read_note").is_none());
    }

    #[test]
    fn loose_argument_types_are_accepted() {
        let args = json!({ "value": "8", "effort": 4, "waiting": "true", "title": "  x  ", "empty": "  " });
        assert_eq!(number(&args, "value"), Some(8.0));
        assert_eq!(number(&args, "effort"), Some(4.0));
        assert!(flag(&args, "waiting"));
        assert!(!flag(&args, "missing"));
        assert_eq!(text(&args, "title"), Some("x"));
        assert_eq!(text(&args, "empty"), None);
        assert!(date_arg(&json!({ "due": "tomorrow" }), "due").is_err());
        assert_eq!(date_arg(&json!({ "due": "2026-12-05" }), "due"), Ok(Some("2026-12-05")));
    }

    #[test]
    fn a_commitment_round_trips_through_dispatch() {
        let vault = std::env::temp_dir().join(format!("prodigy-brain-tools-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&vault);
        std::fs::create_dir_all(vault.join("Daily")).unwrap();
        std::fs::write(
            vault.join("Daily/2026-12-01.md"),
            "I'll send Anna the deck by Friday.\n",
        )
        .unwrap();

        let made = dispatch(
            &vault,
            "create_commitment",
            &json!({
                "title": "Send Anna the deck",
                "due": "2026-12-04",
                "person": "Anna",
                "source": "Daily/2026-12-01.md",
                "source_quote": "I'll send Anna the deck by Friday.",
                "confidence": "0.9"
            }),
        )
        .unwrap()
        .unwrap();
        assert_eq!(made["source_verified"], true);
        let path = made["path"].as_str().unwrap().to_string();

        let loops = dispatch(&vault, "list_open_loops", &json!({})).unwrap().unwrap();
        assert_eq!(loops["count"], 1);
        assert_eq!(loops["open_loops"][0]["person"], "Anna");

        let invented = dispatch(
            &vault,
            "create_commitment",
            &json!({ "title": "Wire money", "source": "Daily/2026-12-01.md", "source_quote": "I will wire ten thousand dollars" }),
        )
        .unwrap();
        assert!(invented.is_err());

        dispatch(&vault, "set_memory_status", &json!({ "path": path, "status": "done" }))
            .unwrap()
            .unwrap();
        let loops = dispatch(&vault, "list_open_loops", &json!({})).unwrap().unwrap();
        assert_eq!(loops["count"], 0);
        assert!(dispatch(&vault, "set_memory_status", &json!({ "path": "../x.md", "status": "done" }))
            .unwrap()
            .is_err());
        let _ = std::fs::remove_dir_all(&vault);
    }
    /// The whole agent-zone path through the dispatcher the model's tool
    /// calls go through: fenced in, stamped, journalled, undone.
    #[test]
    fn a_zone_run_is_fenced_stamped_journalled_and_undone() {
        use super::super::{agent_tools, agent_zone};

        let vault = std::env::temp_dir().join(format!("prodigy-zone-dispatch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&vault);
        std::fs::create_dir_all(vault.join("Daily")).unwrap();
        let daily = "I'll send Anna the deck by Friday.\n";
        std::fs::write(vault.join("Daily/2026-12-01.md"), daily).unwrap();
        let run_id = "20261201-000000-abcdef";
        let run_dir = vault.join(".solomd").join("agent-runs").join(run_id);
        std::fs::create_dir_all(&run_dir).unwrap();

        agent_zone::begin(&vault, run_id, &run_dir);

        // The general write tool cannot touch the user's own note.
        let err = agent_tools::dispatch_tool_inner(
            &vault,
            "write_note",
            json!({ "path": "Daily/2026-12-01.md", "content": "overwritten", "allow_overwrite": true }),
        )
        .unwrap_err();
        assert!(err.contains("brain/ and inbox/"), "{err}");
        assert_eq!(std::fs::read_to_string(vault.join("Daily/2026-12-01.md")).unwrap(), daily);

        // Inside the zone it works.
        agent_tools::dispatch_tool_inner(
            &vault,
            "write_note",
            json!({ "path": "brain/briefs/2026-12-01.md", "content": "# Brief\n" }),
        )
        .unwrap();

        // A memory tool stamps the note with the run that filed it.
        let made = agent_tools::dispatch_tool_inner(
            &vault,
            "create_commitment",
            json!({
                "title": "Send Anna the deck",
                "source": "Daily/2026-12-01.md",
                "source_quote": "I'll send Anna the deck by Friday."
            }),
        )
        .unwrap();
        let path = made["path"].as_str().unwrap().to_string();
        let raw = std::fs::read_to_string(vault.join(&path)).unwrap();
        assert!(raw.contains(&format!("origin: \"{run_id}\"")), "{raw}");
        assert!(raw.contains("confirmed: false"), "{raw}");

        agent_tools::dispatch_tool_inner(
            &vault,
            "set_memory_status",
            json!({ "path": path, "status": "done" }),
        )
        .unwrap();

        let written = agent_zone::end(&vault);
        let actions: Vec<(&str, &str)> = written
            .iter()
            .map(|w| (w.tool.as_str(), w.action.as_str()))
            .collect();
        assert_eq!(
            actions,
            vec![
                ("write_note", "created"),
                ("create_commitment", "created"),
                ("set_memory_status", "modified"),
            ]
        );

        let report = agent_zone::undo(&vault, &run_dir).unwrap();
        assert_eq!(report.removed.len(), 2, "{report:?}");
        assert_eq!(report.restored.len(), 1, "{report:?}");
        assert!(report.skipped.is_empty(), "{report:?}");
        assert!(!vault.join("brain/briefs/2026-12-01.md").exists());
        assert!(!vault.join(&path).exists());
        assert_eq!(std::fs::read_to_string(vault.join("Daily/2026-12-01.md")).unwrap(), daily);

        // With no zone run active the general tool is not fenced, and notes
        // are not stamped.
        agent_tools::dispatch_tool_inner(
            &vault,
            "write_note",
            json!({ "path": "notes/free.md", "content": "x" }),
        )
        .unwrap();
        let plain = agent_tools::dispatch_tool_inner(&vault, "create_commitment", json!({ "title": "Unstamped" })).unwrap();
        let raw = std::fs::read_to_string(vault.join(plain["path"].as_str().unwrap())).unwrap();
        assert!(!raw.contains("origin:"), "{raw}");
        let _ = std::fs::remove_dir_all(&vault);
    }
}
