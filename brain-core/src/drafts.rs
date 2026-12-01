//! Follow-up drafts: a short message for something another person owes
//! the user, written for the user to copy, change and send themselves.
//!
//! Nothing here sends anything, and nothing here is a tool an agent can
//! call. Code decides which waiting items are worth a nudge and writes a
//! plain draft for each; a recipe may hand that to a model to word better.
//! With no model, the plain draft is what the user gets.

use std::path::Path;

use serde::Serialize;

use crate::brief::plain_date;
use crate::memory::{self, fm_num, fm_str, load_objects, parse_date, strip_link, MemoryObject};
use crate::review::{created, plural, stem};

/// Where drafts are saved, one note per day.
pub const DRAFTS_DIR: &str = "brain/drafts";
/// A waiting item is worth a nudge once it is this old, or its date passed.
pub const WAIT_DAYS: i64 = 5;
/// After a nudge (or "not now") the item is left alone this many days.
pub const REST_DAYS: i64 = 7;
/// At most this many drafts at a time.
pub const MAX_DRAFTS: usize = 5;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FollowUp {
    pub title: String,
    /// The commitment note (vault-relative).
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person: Option<String>,
    pub days_waiting: i64,
    /// One plain sentence: why now.
    pub reason: String,
    /// The message. Never sent by the app.
    pub draft: String,
    /// True when `draft` is the wording a recipe run saved, false when it
    /// is the plain one written by code.
    pub worded: bool,
    /// How many times the user said they followed up already.
    pub times_sent: i64,
}

fn day_of(o: &MemoryObject, key: &str) -> Option<i64> {
    fm_str(&o.frontmatter, key).as_deref().and_then(parse_date)
}

/// The plain draft. Polite, short, and with no word about lateness.
fn plain_draft(person: Option<&str>, title: &str) -> String {
    let hello = match person.and_then(|p| p.split_whitespace().next()) {
        Some(first) => format!("Hi {first},"),
        None => "Hi,".to_string(),
    };
    format!(
        "{hello}\n\nA quick check-in on this: {}. Is there anything you need from me to move it along?\n\nThanks",
        title.trim().trim_end_matches('.')
    )
}

/// Waiting items worth a nudge today, the longest-waiting first.
pub fn follow_ups(workspace: &Path, today: i64) -> Vec<FollowUp> {
    let mut found: Vec<(i64, i64, FollowUp)> = Vec::new();
    for o in load_objects(workspace, Some("commitment")) {
        if o.status != "waiting" {
            continue;
        }
        let rested = ["nudged", "nudge_later"]
            .iter()
            .filter_map(|k| day_of(&o, k))
            .any(|d| today - d < REST_DAYS);
        if rested {
            continue;
        }
        let age = (today - created(&o)).max(0);
        let past = day_of(&o, "due").map(|d| today - d).filter(|n| *n > 0);
        if past.is_none() && age < WAIT_DAYS {
            continue;
        }
        let person = fm_str(&o.frontmatter, "person").map(|p| strip_link(&p)).filter(|p| !p.is_empty());
        let times_sent = fm_num(&o.frontmatter, "nudged_times").unwrap_or(0.0) as i64;
        let mut reason = match (past, day_of(&o, "due")) {
            (Some(n), Some(due)) => format!("Expected by {}, {} ago.", plain_date(due), plural(n, "day", "days")),
            _ => format!("Recorded {} ago, nothing since.", plural(age, "day", "days")),
        };
        if let Some(d) = day_of(&o, "nudged") {
            reason.push_str(&format!(" You last followed up on {}.", plain_date(d)));
        }
        found.push((
            past.unwrap_or(0),
            age,
            FollowUp {
                draft: plain_draft(person.as_deref(), &o.title),
                title: o.title.clone(),
                path: o.rel_path.clone(),
                person,
                days_waiting: age,
                reason,
                worded: false,
                times_sent,
            },
        ));
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)).then_with(|| a.2.title.cmp(&b.2.title)));
    found.into_iter().take(MAX_DRAFTS).map(|(_, _, f)| f).collect()
}

/// The drafts as a note: what is saved to `brain/drafts/`, and what a
/// model is given to word better. Empty when there is nothing to draft.
pub fn follow_ups_markdown(items: &[FollowUp], today: i64) -> String {
    if items.is_empty() {
        return String::new();
    }
    let (y, _, _) = memory::civil_from_days(today);
    let mut out = format!("# Follow-up drafts for {} {y}\n\n", plain_date(today));
    out.push_str("Nothing here has been sent. Each draft is yours to copy, change and send.\n\n");
    for f in items {
        out.push_str(&format!("## {}\n\n", f.title));
        out.push_str(&format!("To: {}\n", f.person.as_deref().unwrap_or("(no name on record)")));
        out.push_str(&format!("Why now: {}\n", f.reason));
        out.push_str(&format!("Source: [[{}]]\n\n", stem(&f.path)));
        for line in f.draft.lines() {
            if line.is_empty() {
                out.push_str(">\n");
            } else {
                out.push_str(&format!("> {line}\n"));
            }
        }
        out.push('\n');
    }
    out.trim_end().to_string() + "\n"
}

/// The drafts in a saved note, by the commitment each is about (the name
/// in its `Source:` link, lower case).
fn saved_drafts(note: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut key: Option<String> = None;
    let mut lines: Vec<String> = Vec::new();
    let mut flush = |key: &mut Option<String>, lines: &mut Vec<String>| {
        if let Some(k) = key.take() {
            let text = lines.join("\n").trim().to_string();
            if !text.is_empty() {
                out.push((k, text));
            }
        }
        lines.clear();
    };
    for line in note.replace("\r\n", "\n").lines() {
        if line.starts_with("## ") {
            flush(&mut key, &mut lines);
        } else if let Some(rest) = line.trim().strip_prefix("Source:") {
            if let (Some(a), Some(b)) = (rest.find("[["), rest.find("]]")) {
                if a < b {
                    key = Some(stem(&strip_link(&rest[a..b + 2])).to_lowercase());
                }
            }
        } else if let Some(quoted) = line.strip_prefix('>') {
            lines.push(quoted.strip_prefix(' ').unwrap_or(quoted).to_string());
        }
    }
    flush(&mut key, &mut lines);
    out
}

/// The newest saved drafts note that is not older than the rest period.
fn latest_note(workspace: &Path, today: i64) -> Option<String> {
    let dir = workspace.join(DRAFTS_DIR);
    let mut best: Option<(i64, std::path::PathBuf)> = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        let Some(day) = path.file_stem().and_then(|s| s.to_str()).and_then(parse_date) else { continue };
        if day <= today && today - day < REST_DAYS && best.as_ref().is_none_or(|(d, _)| day > *d) {
            best = Some((day, path));
        }
    }
    std::fs::read_to_string(best?.1).ok()
}

/// Today's follow-ups, each with the wording a recipe run saved for it if
/// there is one. For the app's screens.
pub fn follow_ups_with_saved(workspace: &Path, today: i64) -> Vec<FollowUp> {
    let mut items = follow_ups(workspace, today);
    let Some(note) = latest_note(workspace, today) else {
        return items;
    };
    let saved = saved_drafts(&note);
    for f in &mut items {
        let key = stem(&f.path).to_lowercase();
        if let Some((_, text)) = saved.iter().find(|(k, _)| *k == key) {
            if *text != f.draft {
                f.draft = text.clone();
                f.worded = true;
            }
        }
    }
    items
}

/// What the user did with a draft: `sent` (they followed up themselves) or
/// `later` (not now). Either way the item is left alone for a while. This
/// records what the user said; it sends nothing.
pub fn mark(workspace: &Path, path: &Path, action: &str) -> Result<serde_json::Value, String> {
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let want = canon(path);
    let item = load_objects(workspace, Some("commitment"))
        .into_iter()
        .find(|o| canon(Path::new(&o.path)) == want)
        .ok_or_else(|| "not a commitment note (front matter needs `type: commitment`)".to_string())?;
    let today = memory::format_date(memory::today_days());
    let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let times = (fm_num(&item.frontmatter, "nudged_times").unwrap_or(0.0) as i64 + 1).to_string();
    let changes: Vec<(&str, Option<&str>)> = match action.trim() {
        "sent" => vec![("nudged", Some(&today)), ("nudged_times", Some(&times)), ("updated", Some(&today))],
        "later" => vec![("nudge_later", Some(&today))],
        other => return Err(format!("unknown action {other:?}. Use one of: sent, later")),
    };
    memory::update_fm(path, &raw, &changes)?;
    Ok(serde_json::json!({ "ok": true, "path": item.rel_path, "action": action.trim() }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn today() -> i64 {
        memory::today_days()
    }
    fn day(offset: i64) -> String {
        memory::format_date(today() + offset)
    }
    fn vault(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "prodigy-drafts-{label}-{}-{}",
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
    fn waiting(title: &str, fields: &str) -> String {
        format!("---\ntype: commitment\ntitle: \"{title}\"\nstatus: waiting\n{fields}\n---\n# {title}\n")
    }

    fn drafts_vault() -> PathBuf {
        let v = vault("pick");
        put(&v, "brain/commitments/contract.md", &waiting("Ben sends the contract", &format!("person: \"[[Ben Okafor]]\"\ncreated: {}", day(-9))));
        put(&v, "brain/commitments/quote.md", &waiting("Jonas sends the print quote", &format!("person: \"[[Jonas]]\"\ndue: {}\ncreated: {}", day(-2), day(-3))));
        // Too fresh, already nudged this week, put off this week, not waiting.
        put(&v, "brain/commitments/fresh.md", &waiting("Carla confirms the venue", &format!("person: \"[[Carla]]\"\ncreated: {}", day(-2))));
        put(&v, "brain/commitments/nudged.md", &waiting("Dana sends the invoice", &format!("person: \"[[Dana]]\"\ncreated: {}\nnudged: {}\nnudged_times: 1", day(-20), day(-3))));
        put(&v, "brain/commitments/later.md", &waiting("Eli returns the key", &format!("created: {}\nnudge_later: {}", day(-20), day(-1))));
        put(&v, "brain/commitments/mine.md", &format!("---\ntype: commitment\ntitle: \"Send Anna the deck\"\nstatus: open\ncreated: {}\n---\n# Send Anna the deck\n", day(-30)));
        v
    }

    #[test]
    fn only_what_has_waited_long_enough_gets_a_draft() {
        let v = drafts_vault();
        let items = follow_ups(&v, today());
        assert_eq!(
            items.iter().map(|f| f.title.as_str()).collect::<Vec<_>>(),
            // The one whose date passed comes first, then the longest wait.
            vec!["Jonas sends the print quote", "Ben sends the contract"]
        );
        assert!(items[0].reason.starts_with("Expected by ") && items[0].reason.ends_with(", 2 days ago."), "{}", items[0].reason);
        assert_eq!(items[1].reason, "Recorded 9 days ago, nothing since.");
        assert_eq!(items[1].person.as_deref(), Some("Ben Okafor"));
        assert_eq!(
            items[1].draft,
            "Hi Ben,\n\nA quick check-in on this: Ben sends the contract. Is there anything you need from me to move it along?\n\nThanks"
        );
        for f in &items {
            let low = f.draft.to_lowercase();
            assert!(!["late", "overdue", "still waiting", "you promised", "!"].iter().any(|w| low.contains(w)), "{}", f.draft);
        }

        let md = follow_ups_markdown(&items, today());
        for part in [
            "# Follow-up drafts for ",
            "Nothing here has been sent. Each draft is yours to copy, change and send.",
            "## Jonas sends the print quote\n\nTo: Jonas\nWhy now: Expected by ",
            "Source: [[quote]]\n\n> Hi Jonas,\n>\n> A quick check-in",
            "## Ben sends the contract\n\nTo: Ben Okafor\nWhy now: Recorded 9 days ago, nothing since.\nSource: [[contract]]",
        ] {
            assert!(md.contains(part), "missing {part:?} in\n{md}");
        }
        // Nothing to draft: nothing to save, and nothing to ask a model.
        assert_eq!(follow_ups_markdown(&[], today()), "");
        assert!(follow_ups(&vault("empty"), today()).is_empty());
    }

    #[test]
    fn a_saved_wording_is_shown_and_an_answer_rests_the_item() {
        let v = drafts_vault();
        // A recipe run saved better words for one of the two.
        put(&v, &format!("brain/drafts/{}.md", day(0)), "# Follow-up drafts for today\n\nNothing here has been sent.\n\n## Ben sends the contract\n\nTo: Ben Okafor\nWhy now: Recorded 9 days ago, nothing since.\nSource: [[contract]]\n\n> Hi Ben,\n>\n> Hope the week is going well. Could you send the contract over when you get a moment?\n>\n> Thanks\n\n## Something that is no longer waiting\n\nSource: [[gone]]\n\n> Hi,\n");
        // An old note is not used.
        put(&v, &format!("brain/drafts/{}.md", day(-30)), "## Jonas sends the print quote\n\nSource: [[quote]]\n\n> Stale words.\n");
        let items = follow_ups_with_saved(&v, today());
        let ben = items.iter().find(|f| f.title == "Ben sends the contract").unwrap();
        assert!(ben.worded);
        assert_eq!(ben.draft, "Hi Ben,\n\nHope the week is going well. Could you send the contract over when you get a moment?\n\nThanks");
        let jonas = items.iter().find(|f| f.title == "Jonas sends the print quote").unwrap();
        assert!(!jonas.worded && jonas.draft.starts_with("Hi Jonas,\n\nA quick check-in"), "{}", jonas.draft);

        // "I sent it": counted on the note, and the item rests.
        let out = mark(&v, &v.join("brain/commitments/contract.md"), "sent").unwrap();
        assert_eq!(out["path"], "brain/commitments/contract.md");
        let raw = std::fs::read_to_string(v.join("brain/commitments/contract.md")).unwrap();
        assert!(raw.contains(&format!("nudged: {}", day(0))) && raw.contains("nudged_times: 1") && raw.contains("status: waiting"), "{raw}");
        // "Not now": no count, same rest.
        mark(&v, &v.join("brain/commitments/quote.md"), "later").unwrap();
        let raw = std::fs::read_to_string(v.join("brain/commitments/quote.md")).unwrap();
        assert!(raw.contains(&format!("nudge_later: {}", day(0))) && !raw.contains("nudged_times"), "{raw}");
        assert!(follow_ups(&v, today()).is_empty());

        assert!(mark(&v, &v.join("brain/commitments/contract.md"), "send").unwrap_err().contains("sent, later"));
        put(&v, "Daily/plain.md", "# Plain\n");
        assert!(mark(&v, &v.join("Daily/plain.md"), "sent").unwrap_err().contains("not a commitment"));
    }
}
