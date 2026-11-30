//! What the user wrote lately, and what they are working towards, gathered
//! by code for an agent that has to read them.
//!
//! "Code gathers and ranks; the model judges and words." Before this, the
//! opportunity radar was told to work out for itself which notes changed in
//! the last week, from file listings and Git history. On a vault without
//! Git every history call failed, and on a large vault the listing alone
//! cost more than the reading. Which notes changed is a fact, so the app
//! now states it: a recipe that puts `{{recent_notes}}` or `{{goals}}` in
//! its prompt is handed the text these functions produce.

use std::path::Path;
use std::time::UNIX_EPOCH;

use serde::Serialize;

use crate::memory;
use crate::vault as workspace;

/// How far back "lately" reaches.
pub const RECENT_DAYS: i64 = 7;
/// The most notes listed for one run. A run reads what it is handed, so
/// this is also a ceiling on what one run can cost.
pub const RECENT_MAX_NOTES: usize = 30;
/// A note larger than this is left out, like the commitment catcher does.
pub const RECENT_MAX_BYTES: u64 = 100_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecentNote {
    /// Workspace-relative, forward slashes.
    pub path: String,
    /// Whole days since the note last changed.
    pub age_days: i64,
    pub bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Recent {
    /// Newest first.
    pub notes: Vec<RecentNote>,
    /// Notes that changed in the window and were not listed (over the limit).
    pub more: usize,
}

/// The user's own notes that changed in the last `days` days, newest first.
///
/// Left out: everything under `brain/` (the agents' memory, not the user's
/// writing), hidden folders, empty notes and notes over
/// [`RECENT_MAX_BYTES`].
pub fn recent_notes(workspace: &Path, now_secs: i64, days: i64, limit: usize) -> Recent {
    let window = days.max(0) * 86_400;
    let mut found: Vec<(i64, RecentNote)> = Vec::new();
    for path in workspace::walk_markdown_files(workspace) {
        let Ok(rel) = path.strip_prefix(workspace) else { continue };
        let rel = rel.to_string_lossy().replace('\\', "/");
        let top = rel.split('/').next().unwrap_or("");
        if top.eq_ignore_ascii_case(memory::BRAIN_DIR) && rel.contains('/') {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if meta.len() == 0 || meta.len() > RECENT_MAX_BYTES {
            continue;
        }
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let age = now_secs - mtime;
        if age > window {
            continue;
        }
        found.push((
            mtime,
            RecentNote { path: rel, age_days: age.max(0) / 86_400, bytes: meta.len() },
        ));
    }
    // Newest first; the path settles ties so the order never depends on
    // how the folder happened to be walked.
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.path.cmp(&b.1.path)));
    let more = found.len().saturating_sub(limit);
    found.truncate(limit);
    Recent { notes: found.into_iter().map(|(_, n)| n).collect(), more }
}

fn age_phrase(days: i64) -> String {
    match days {
        0 => "less than a day ago".to_string(),
        1 => "1 day ago".to_string(),
        n => format!("{n} days ago"),
    }
}

/// The list as it is put into a prompt: one note per line.
pub fn recent_markdown(recent: &Recent) -> String {
    if recent.notes.is_empty() {
        return "(none)".to_string();
    }
    let mut out: Vec<String> = recent
        .notes
        .iter()
        .map(|n| format!("- {} ({})", n.path, age_phrase(n.age_days)))
        .collect();
    if recent.more > 0 {
        out.push(format!("(and {} older ones that are not listed)", recent.more));
    }
    out.join("\n")
}

/// The user's active goals as they are put into a prompt: the name, and
/// why it matters when the goal note says so.
pub fn goals_markdown(workspace: &Path) -> String {
    let mut goals: Vec<(String, Option<String>)> = memory::load_objects(workspace, Some("goal"))
        .into_iter()
        .filter(|g| g.status.is_empty() || g.status == "active")
        .map(|g| {
            let why = g
                .frontmatter
                .get("why")
                .and_then(|v| v.as_str())
                .map(|w| w.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|w| !w.is_empty());
            (g.title, why)
        })
        .collect();
    if goals.is_empty() {
        return "(none recorded)".to_string();
    }
    goals.sort();
    goals
        .into_iter()
        .map(|(title, why)| match why {
            Some(w) => format!("- {title} (why: {w})"),
            None => format!("- {title}"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    fn vault(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "prodigy-recent-{label}-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const NOW: i64 = 1_800_000_000;

    /// Write a note that last changed `age_secs` before `NOW`.
    fn put(root: &Path, rel: &str, content: &str, age_secs: i64) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, content).unwrap();
        let when = UNIX_EPOCH + Duration::from_secs((NOW - age_secs) as u64);
        std::fs::File::options().write(true).open(&p).unwrap().set_modified(when).unwrap();
    }

    #[test]
    fn lists_what_the_user_wrote_lately_newest_first() {
        let v = vault("list");
        let day = 86_400;
        put(&v, "Daily/monday.md", "Met Lena.", day + 60);
        put(&v, "Journal/today.md", "Short one.", 3_600);
        put(&v, "Projects/deep/plan.md", "A plan.", 6 * day);
        put(&v, "inbox/old-lead.md", "Too old.", 8 * day);
        put(&v, "inbox/exactly-a-week.md", "On the edge.", 7 * day);
        // Not the user's writing, or not readable in one go.
        put(&v, "brain/goals/launch.md", "---\ntype: goal\ntitle: Launch\n---\n", 60);
        put(&v, "Brain/commitments/x.md", "---\ntype: commitment\n---\n", 60);
        put(&v, ".solomd/agents/notes.md", "hidden", 60);
        put(&v, "inbox/empty.md", "", 60);
        put(&v, "inbox/huge.md", &"x".repeat(RECENT_MAX_BYTES as usize + 1), 60);
        put(&v, "inbox/picture.png", "not a note", 60);
        // A note that is merely called brain is the user's.
        put(&v, "brain.md", "Thoughts about brains.", 2 * day);

        let recent = recent_notes(&v, NOW, RECENT_DAYS, RECENT_MAX_NOTES);
        let paths: Vec<&str> = recent.notes.iter().map(|n| n.path.as_str()).collect();
        assert_eq!(
            paths,
            vec!["Journal/today.md", "Daily/monday.md", "brain.md", "Projects/deep/plan.md", "inbox/exactly-a-week.md"]
        );
        let ages: Vec<i64> = recent.notes.iter().map(|n| n.age_days).collect();
        assert_eq!(ages, vec![0, 1, 2, 6, 7]);
        assert_eq!(recent.more, 0);
        assert_eq!(
            recent_markdown(&recent),
            "- Journal/today.md (less than a day ago)\n\
             - Daily/monday.md (1 day ago)\n\
             - brain.md (2 days ago)\n\
             - Projects/deep/plan.md (6 days ago)\n\
             - inbox/exactly-a-week.md (7 days ago)"
        );

        // Over the limit: the newest are kept, and the rest are counted.
        let short = recent_notes(&v, NOW, RECENT_DAYS, 2);
        assert_eq!(short.notes.len(), 2);
        assert_eq!(short.notes[1].path, "Daily/monday.md");
        assert_eq!(short.more, 3);
        assert!(recent_markdown(&short).ends_with("\n(and 3 older ones that are not listed)"));

        // Nothing lately is said plainly, so the model is not left guessing.
        let none = recent_notes(&v, NOW + 30 * day, RECENT_DAYS, RECENT_MAX_NOTES);
        assert!(none.notes.is_empty());
        assert_eq!(recent_markdown(&none), "(none)");
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn a_note_dated_in_the_future_still_counts_as_new() {
        // A clock that was wrong, or a file synced from another machine.
        let v = vault("future");
        put(&v, "inbox/ahead.md", "From a machine whose clock runs fast.", -3_600);
        let recent = recent_notes(&v, NOW, RECENT_DAYS, RECENT_MAX_NOTES);
        assert_eq!(recent.notes.len(), 1);
        assert_eq!(recent.notes[0].age_days, 0);
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn goals_are_listed_by_name_with_the_users_reason() {
        let v = vault("goals");
        assert_eq!(goals_markdown(&v), "(none recorded)");
        put(&v, "brain/goals/publish.md", "---\ntype: goal\ntitle: \"Publish the field guide\"\nstatus: active\nwhy: \"Finish the book\\nand get it to readers\"\n---\n", 60);
        put(&v, "brain/goals/launch.md", "---\ntype: goal\ntitle: \"Launch the beta\"\nstatus: active\n---\n", 60);
        put(&v, "brain/goals/old.md", "---\ntype: goal\ntitle: \"Run a marathon\"\nstatus: done\n---\n", 60);
        put(&v, "brain/commitments/c.md", "---\ntype: commitment\ntitle: \"Send the deck\"\nstatus: open\n---\n", 60);
        assert_eq!(
            goals_markdown(&v),
            "- Launch the beta\n- Publish the field guide (why: Finish the book and get it to readers)"
        );
        let _ = std::fs::remove_dir_all(&v);
    }
}
