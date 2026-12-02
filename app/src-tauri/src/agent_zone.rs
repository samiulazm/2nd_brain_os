//! The agent zone: where a recipe may write directly, and how that is undone.
//!
//! The original recipe runner protects the vault by doing every run on its
//! own Git branch: check out the branch, let the agent write, commit, switch
//! back, and wait for the user to Accept. That is right for an agent that
//! may edit the user's own notes. It is wrong for the memory loop:
//!
//!   - it refuses to start while the vault has uncommitted changes, and a
//!     save-triggered recipe fires at the very moment a note has just been
//!     saved and not yet committed, so it is refused almost every time;
//!   - it needs Git;
//!   - its results sit unseen on a branch until someone opens Settings.
//!
//! A recipe that sets `write-mode: zone` runs differently. It writes straight
//! into the vault, but only inside the folders in [`ZONE_DIRS`], which hold
//! nothing the user wrote by hand: the inbox and the brain notes. No branch,
//! no clean-tree requirement, no Git at all.
//!
//! What replaces branch review is a journal. Every file the run creates or
//! changes is recorded in `writes.json` in the run's folder, with a copy of
//! the previous content for anything it changed. [`undo`] reverses the run
//! from that journal, and leaves alone any file that was edited afterwards,
//! so undoing an agent can never destroy something the user typed.
//!
//! A chat in the agent panel that may write gets a journal of its own
//! ([`begin_panel`]). It is not fenced into the zone, because the user is
//! there and asked for the write, but everything it creates or changes is
//! recorded the same way and can be undone the same way. Its journal is
//! kept apart from a recipe run's: the two can be going in one vault at
//! once without either one's writes being counted as the other's.
//!
//! This module is plain file work with no Tauri or Git in it, so its tests
//! run anywhere.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Folders, relative to the vault root, that a zone run may write to with
/// the general note-writing tools.
pub const ZONE_DIRS: &[&str] = &["brain", "inbox"];

const JOURNAL: &str = "writes.json";
const JOURNAL_UNDONE: &str = "writes.undone.json";

// ---------------------------------------------------------------------------
// Journal
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JournalEntry {
    /// Vault-relative path, forward slashes.
    pub path: String,
    /// `created` or `modified`.
    pub action: String,
    /// Hash of the file right after the agent wrote it. Undo compares the
    /// file against this to tell whether anyone has touched it since.
    pub after_hash: String,
    /// For `modified`: the file inside the run folder that holds the
    /// content from before the write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<String>,
    /// The tool that made the write.
    pub tool: String,
}

/// A create call that a check refused during a run. Kept until the run
/// ends, when whatever was not filed some other way is offered for review.
#[derive(Debug, Clone, PartialEq)]
pub struct Refusal {
    pub tool: String,
    pub args: Value,
    pub error: String,
}

/// A run that is refused this often is not going to produce a useful queue.
const MAX_REFUSALS: usize = 20;

struct ActiveRun {
    run_id: String,
    run_dir: PathBuf,
    entries: Vec<JournalEntry>,
    backups: u32,
    refusals: Vec<Refusal>,
}

/// Chat runs that may write, by run id. Any number at once.
static PANELS: Lazy<Mutex<HashMap<String, ActiveRun>>> = Lazy::new(|| Mutex::new(HashMap::new()));

fn panels() -> std::sync::MutexGuard<'static, HashMap<String, ActiveRun>> {
    PANELS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

thread_local! {
    /// The run on whose behalf the tool on this thread is being called.
    static CURRENT_RUN: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Run `work` as a tool call of the given run. The tool loop wraps every
/// dispatch in this, so a write is charged to the run that asked for it.
pub fn with_run<T>(run_id: Option<&str>, work: impl FnOnce() -> T) -> T {
    let previous = CURRENT_RUN.with(|c| c.replace(run_id.map(str::to_string)));
    let out = work();
    CURRENT_RUN.with(|c| *c.borrow_mut() = previous);
    out
}

/// The chat run this thread is working for, if it has a journal.
fn panel_id() -> Option<String> {
    let id = CURRENT_RUN.with(|c| c.borrow().clone())?;
    panels().contains_key(&id).then_some(id)
}

/// Is the tool on this thread being called by a chat run that journals its
/// writes? Such a call is not part of any recipe run in the same vault.
pub fn in_panel() -> bool {
    panel_id().is_some()
}

/// Start journalling the writes of a chat run.
pub fn begin_panel(run_id: &str, run_dir: &Path) {
    panels().insert(
        run_id.to_string(),
        ActiveRun {
            run_id: run_id.to_string(),
            run_dir: run_dir.to_path_buf(),
            entries: Vec::new(),
            backups: 0,
            refusals: Vec::new(),
        },
    );
}

/// Stop journalling a chat run and save what it wrote into its run folder.
pub fn end_panel(run_id: &str) -> Vec<JournalEntry> {
    let Some(run) = panels().remove(run_id) else {
        return Vec::new();
    };
    save_journal(&run);
    run.entries
}

fn save_journal(run: &ActiveRun) {
    if run.entries.is_empty() {
        return;
    }
    let _ = fs::create_dir_all(&run.run_dir);
    if let Ok(json) = serde_json::to_string_pretty(&run.entries) {
        if let Err(e) = fs::write(run.run_dir.join(JOURNAL), json) {
            eprintln!("agent zone: could not save the journal for {}: {e}", run.run_id);
        }
    }
}

/// Copy a file's present content into the run folder before it is changed.
fn keep_backup(run: &mut ActiveRun, workspace: &Path, target: &Option<String>) -> Result<Option<String>, String> {
    let Some(rel) = target else { return Ok(None) };
    let Ok(previous) = fs::read(workspace.join(rel)) else {
        return Ok(None);
    };
    run.backups += 1;
    let name = format!("undo/{}.bak", run.backups);
    let dest = run.run_dir.join(&name);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("could not prepare undo: {e}"))?;
    }
    // If the old content cannot be saved, do not let the write happen: an
    // unrecoverable change is worse than a refused one.
    fs::write(&dest, previous).map_err(|e| format!("could not prepare undo: {e}"))?;
    Ok(Some(name))
}

/// One zone run at most per vault. The recipe runner serialises runs, so a
/// second `begin` for the same vault would be a bug; it replaces the first.
static ACTIVE: Lazy<Mutex<HashMap<PathBuf, ActiveRun>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

fn active() -> std::sync::MutexGuard<'static, HashMap<PathBuf, ActiveRun>> {
    ACTIVE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Start journalling writes for a run in this vault.
pub fn begin(workspace: &Path, run_id: &str, run_dir: &Path) {
    active().insert(
        workspace.to_path_buf(),
        ActiveRun {
            run_id: run_id.to_string(),
            run_dir: run_dir.to_path_buf(),
            entries: Vec::new(),
            backups: 0,
            refusals: Vec::new(),
        },
    );
}

/// Remember a refused proposal for the run in progress. Does nothing when
/// no zone run is active in this vault.
pub fn note_refusal(workspace: &Path, tool: &str, args: &Value, error: &str) {
    if in_panel() {
        return; // the user is in the chat and sees the refusal there
    }
    if let Some(run) = active().get_mut(workspace) {
        if run.refusals.len() < MAX_REFUSALS {
            run.refusals.push(Refusal {
                tool: tool.to_string(),
                args: args.clone(),
                error: error.to_string(),
            });
        }
    }
}

/// Hand over the refused proposals collected so far, in order.
pub fn take_refusals(workspace: &Path) -> Vec<Refusal> {
    active()
        .get_mut(workspace)
        .map(|run| std::mem::take(&mut run.refusals))
        .unwrap_or_default()
}

/// Stop journalling and save the journal into the run folder. Returns what
/// the run wrote. Safe to call when no run is active.
pub fn end(workspace: &Path) -> Vec<JournalEntry> {
    let Some(run) = active().remove(workspace) else {
        return Vec::new();
    };
    save_journal(&run);
    run.entries
}

/// The id of the zone run in progress for this vault, if any. Memory tools
/// stamp it on the notes they create.
pub fn active_run_id(workspace: &Path) -> Option<String> {
    if in_panel() {
        // What the user asked for in a chat is theirs, not an agent's find.
        return None;
    }
    active().get(workspace).map(|r| r.run_id.clone())
}

// ---------------------------------------------------------------------------
// Paths and hashes
// ---------------------------------------------------------------------------

/// FNV-1a, 64 bit. Used only to tell "same bytes or not"; nothing here is a
/// security boundary, so there is no need for a cryptographic hash.
pub fn content_hash(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

fn slashes(p: &str) -> String {
    p.trim().replace('\\', "/")
}

/// Strip the Windows verbatim prefix so a canonical path and an ordinary one
/// compare equal as text.
fn plain(p: &str) -> String {
    let s = slashes(p);
    match s.strip_prefix("//?/") {
        Some(rest) => rest.to_string(),
        None => s,
    }
}

/// A caller-supplied path as a vault-relative path with forward slashes.
/// Purely textual, because the file may not exist yet. Refuses `..` and
/// absolute paths that are not under the vault.
pub fn vault_relative(workspace: &Path, input: &str) -> Result<String, String> {
    let raw = plain(input);
    if raw.is_empty() {
        return Err("path must not be empty".into());
    }
    if raw.split('/').any(|segment| segment == "..") {
        return Err("path traversal (..) is not allowed".into());
    }
    let is_absolute = raw.starts_with('/') || raw.as_bytes().get(1) == Some(&b':');
    let rel = if is_absolute {
        let root = plain(&workspace.to_string_lossy());
        let root = root.trim_end_matches('/');
        let head = raw.get(..root.len()).unwrap_or("");
        let tail = raw.get(root.len()..).unwrap_or("");
        if root.is_empty() || !head.eq_ignore_ascii_case(root) || !tail.starts_with('/') {
            return Err(format!("{input} is outside the vault"));
        }
        tail.to_string()
    } else {
        raw
    };
    let rel = rel.trim_start_matches("./").trim_matches('/').to_string();
    if rel.is_empty() {
        return Err("path has no file name".into());
    }
    Ok(rel)
}

/// Is this vault-relative path inside one of the zone folders?
pub fn in_zone(rel: &str) -> bool {
    match rel.split_once('/') {
        Some((first, rest)) => {
            !rest.is_empty() && ZONE_DIRS.iter().any(|dir| first.eq_ignore_ascii_case(dir))
        }
        None => false,
    }
}

// ---------------------------------------------------------------------------
// Hooks around a write tool
// ---------------------------------------------------------------------------

/// What [`before_write`] learned that [`after_write`] needs.
#[derive(Debug)]
pub struct Pending {
    /// Vault-relative target, when the tool names it up front. The create
    /// tools choose their own path, which is only known from their result.
    target: Option<String>,
    /// Backup of the previous content, if the target already existed.
    backup: Option<String>,
    /// Set when the write belongs to a chat run: its id.
    panel: Option<String>,
}

/// Call before a write tool runs.
///
/// Outside a zone run this does nothing and returns `Ok(None)`. Inside one:
///   - `write_note` and `append_to_note` are refused unless their path is
///     inside the zone;
///   - if the tool is about to change an existing file, its content is
///     copied into the run folder first, so the change can be undone.
pub fn before_write(workspace: &Path, tool: &str, args: &Value) -> Result<Option<Pending>, String> {
    let path_arg = args.get("path").and_then(|v| v.as_str());

    // A chat run: no fence (the user asked for the write), same journal.
    if let Some(id) = panel_id() {
        let mut map = panels();
        if let Some(run) = map.get_mut(&id) {
            let target = match tool {
                "write_note" | "append_to_note" | "set_memory_status" => {
                    path_arg.and_then(|p| vault_relative(workspace, p).ok())
                }
                _ => None,
            };
            let backup = keep_backup(run, workspace, &target)?;
            return Ok(Some(Pending { target, backup, panel: Some(id) }));
        }
    }

    let mut map = active();
    let Some(run) = map.get_mut(workspace) else {
        return Ok(None);
    };

    let target = match tool {
        "write_note" | "append_to_note" => {
            let rel = vault_relative(workspace, path_arg.ok_or("path: required")?)?;
            if !in_zone(&rel) {
                return Err(format!(
                    "this recipe writes directly, so it may only write inside {}; {rel} is outside. \
                     Use a path under one of those folders.",
                    ZONE_DIRS
                        .iter()
                        .map(|d| format!("{d}/"))
                        .collect::<Vec<_>>()
                        .join(" and ")
                ));
            }
            Some(rel)
        }
        // Changes the status of a note that is already a memory object,
        // wherever the user keeps it. The tool itself checks the path.
        "set_memory_status" => path_arg.and_then(|p| vault_relative(workspace, p).ok()),
        // The create tools pick their own path under inbox/ or brain/.
        _ => None,
    };

    let backup = keep_backup(run, workspace, &target)?;
    Ok(Some(Pending { target, backup, panel: None }))
}

/// Call after a write tool has succeeded, with what it returned.
pub fn after_write(workspace: &Path, pending: Pending, tool: &str, result: &Value) {
    let rel = match pending.target.clone().or_else(|| {
        result
            .get("path")
            .and_then(|v| v.as_str())
            .and_then(|p| vault_relative(workspace, p).ok())
    }) {
        Some(rel) => rel,
        None => return,
    };
    let Ok(bytes) = fs::read(workspace.join(&rel)) else {
        return;
    };
    let entry = JournalEntry {
        path: rel,
        action: if pending.backup.is_some() { "modified" } else { "created" }.to_string(),
        after_hash: content_hash(&bytes),
        backup: pending.backup,
        tool: tool.to_string(),
    };
    match &pending.panel {
        Some(id) => {
            if let Some(run) = panels().get_mut(id) {
                run.entries.push(entry);
            }
        }
        None => {
            if let Some(run) = active().get_mut(workspace) {
                run.entries.push(entry);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Undo
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Skipped {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct UndoReport {
    /// Files the run created, now deleted.
    pub removed: Vec<String>,
    /// Files the run changed, now back to their earlier content.
    pub restored: Vec<String>,
    /// Files left as they are, and why.
    pub skipped: Vec<Skipped>,
    /// Records kept so that items taken back are not filed again
    /// (dismissed review notes, vault-relative).
    pub remembered: Vec<String>,
}

/// Read the journal of a finished run. Empty when the run wrote nothing.
pub fn read_journal(run_dir: &Path) -> Result<Vec<JournalEntry>, String> {
    let path = run_dir.join(JOURNAL);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(&path).map_err(|e| format!("read journal: {e}"))?;
    serde_json::from_str(&raw).map_err(|e| format!("journal is not readable: {e}"))
}

/// What a run wrote, for showing to the user: its journal, or the journal
/// as it stood before the run was undone. The flag says which.
pub fn written(run_dir: &Path) -> (Vec<JournalEntry>, bool) {
    let undone = run_dir.join(JOURNAL_UNDONE);
    if undone.exists() {
        let entries = fs::read_to_string(&undone)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        return (entries, true);
    }
    (read_journal(run_dir).unwrap_or_default(), false)
}

/// Reverse a zone run: delete what it created and restore what it changed.
///
/// A file whose content no longer matches what the agent wrote has been
/// edited since, by the user or by something else. It is left alone and
/// listed under `skipped`. Entries are undone newest first, so a file the
/// run created and then appended to unwinds correctly.
pub fn undo(workspace: &Path, run_dir: &Path) -> Result<UndoReport, String> {
    if run_dir.join(JOURNAL_UNDONE).exists() {
        return Err("this run has already been undone".into());
    }
    let entries = read_journal(run_dir)?;
    if entries.is_empty() {
        return Err("this run wrote nothing directly, so there is nothing to undo".into());
    }

    let mut report = UndoReport::default();
    for entry in entries.iter().rev() {
        let file = workspace.join(&entry.path);
        let skip = |reason: &str| Skipped {
            path: entry.path.clone(),
            reason: reason.to_string(),
        };
        // The journal is read back from disk, so check it again rather than
        // trust it: a tampered journal must not reach outside the vault.
        if vault_relative(workspace, &entry.path).as_deref() != Ok(entry.path.as_str()) {
            report.skipped.push(skip("not a path inside the vault"));
            continue;
        }
        let current = match fs::read(&file) {
            Ok(bytes) => bytes,
            Err(_) => {
                report.skipped.push(skip("the file is no longer there"));
                continue;
            }
        };
        if content_hash(&current) != entry.after_hash {
            report.skipped.push(skip("changed since the agent wrote it"));
            continue;
        }
        match (entry.action.as_str(), &entry.backup) {
            ("created", _) => match fs::remove_file(&file) {
                Ok(()) => {
                    report.removed.push(entry.path.clone());
                    // A commitment or opportunity the user took back must
                    // not be filed again from the same sentence. Failing to
                    // keep that record does not stop the undo.
                    if let Ok(text) = String::from_utf8(current.clone()) {
                        if let Ok(Some(kept)) = brain_core::memory::record_undone(workspace, &text) {
                            report.remembered.push(kept);
                        }
                    }
                }
                Err(e) => report.skipped.push(skip(&format!("could not delete: {e}"))),
            },
            ("modified", Some(backup)) => {
                let restored = fs::read(run_dir.join(backup))
                    .map_err(|e| e.to_string())
                    .and_then(|old| fs::write(&file, old).map_err(|e| e.to_string()));
                match restored {
                    Ok(()) => report.restored.push(entry.path.clone()),
                    Err(e) => report.skipped.push(skip(&format!("could not restore: {e}"))),
                }
            }
            _ => report.skipped.push(skip("the journal entry is incomplete")),
        }
    }

    // Keep the journal, under another name, as a record of what was undone
    // and as the marker that stops a second undo.
    fs::rename(run_dir.join(JOURNAL), run_dir.join(JOURNAL_UNDONE))
        .map_err(|e| format!("could not mark the run as undone: {e}"))?;
    Ok(report)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn vault(label: &str) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "prodigy-zone-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let run_dir = root.join(".solomd").join("agent-runs").join("20261201-000000-abcdef");
        fs::create_dir_all(&run_dir).unwrap();
        (root, run_dir)
    }

    fn put(root: &Path, rel: &str, content: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }

    fn read(root: &Path, rel: &str) -> String {
        fs::read_to_string(root.join(rel)).unwrap()
    }

    /// Stand-in for a write tool: do the hook, write the file, do the hook.
    fn write_through_zone(root: &Path, tool: &str, rel: &str, content: &str) -> Result<(), String> {
        let args = json!({ "path": rel });
        let pending = before_write(root, tool, &args)?;
        put(root, rel, content);
        if let Some(p) = pending {
            after_write(root, p, tool, &json!({ "ok": true }));
        }
        Ok(())
    }

    #[test]
    fn paths_are_made_vault_relative_or_refused() {
        let ws = Path::new("C:/Users/me/Vault");
        assert_eq!(vault_relative(ws, "brain/briefs/a.md").unwrap(), "brain/briefs/a.md");
        assert_eq!(vault_relative(ws, ".\\brain\\briefs\\a.md").unwrap(), "brain/briefs/a.md");
        assert_eq!(vault_relative(ws, "C:\\Users\\me\\Vault\\inbox\\x.md").unwrap(), "inbox/x.md");
        assert_eq!(vault_relative(ws, "c:/users/ME/vault/inbox/x.md").unwrap(), "inbox/x.md");
        // A canonical Windows path, as some tools return it.
        assert_eq!(vault_relative(ws, "\\\\?\\C:\\Users\\me\\Vault\\brain\\a.md").unwrap(), "brain/a.md");
        assert!(vault_relative(ws, "../outside.md").is_err());
        assert!(vault_relative(ws, "brain/../../outside.md").is_err());
        assert!(vault_relative(ws, "C:/Users/me/Other/x.md").is_err());
        assert!(vault_relative(ws, "C:/Users/me/Vault-other/x.md").is_err());
        assert!(vault_relative(ws, "D:/x.md").is_err());
        assert!(vault_relative(ws, "  ").is_err());
        assert!(vault_relative(ws, "C:/Users/me/Vault").is_err());
        // A Unix-style vault works the same way.
        let unix = Path::new("/home/me/vault");
        assert_eq!(vault_relative(unix, "/home/me/vault/brain/a.md").unwrap(), "brain/a.md");
        assert!(vault_relative(unix, "/home/me/other/a.md").is_err());
    }

    #[test]
    fn only_brain_and_inbox_are_in_the_zone() {
        assert!(in_zone("brain/briefs/2026-12-01.md"));
        assert!(in_zone("inbox/idea.md"));
        assert!(in_zone("Brain/commitments/x.md"));
        assert!(!in_zone("Daily/2026-12-01.md"));
        assert!(!in_zone("brain"));
        assert!(!in_zone("brain/"));
        assert!(!in_zone("brainstorm/x.md"));
        assert!(!in_zone("notes/brain/x.md"));
        assert!(!in_zone("README.md"));
    }

    #[test]
    fn nothing_happens_outside_a_zone_run() {
        let (root, run_dir) = vault("idle");
        assert_eq!(before_write(&root, "write_note", &json!({ "path": "Daily/x.md" })).unwrap().is_none(), true);
        assert_eq!(active_run_id(&root), None);
        assert!(end(&root).is_empty());
        assert!(!run_dir.join(JOURNAL).exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_zone_run_cannot_write_outside_the_zone() {
        let (root, run_dir) = vault("guard");
        put(&root, "Daily/2026-12-01.md", "the user's own note\n");
        begin(&root, "20261201-000000-abcdef", &run_dir);
        assert_eq!(active_run_id(&root).as_deref(), Some("20261201-000000-abcdef"));

        for tool in ["write_note", "append_to_note"] {
            let err = before_write(&root, tool, &json!({ "path": "Daily/2026-12-01.md" })).unwrap_err();
            assert!(err.contains("brain/ and inbox/"), "{err}");
            assert!(before_write(&root, tool, &json!({ "path": "../x.md" })).is_err());
            assert!(before_write(&root, tool, &json!({})).is_err());
        }
        let abs_outside = root.join("Daily").join("2026-12-01.md");
        assert!(before_write(&root, "write_note", &json!({ "path": abs_outside.to_string_lossy() })).is_err());
        let abs_inside = root.join("brain").join("briefs").join("b.md");
        assert!(before_write(&root, "write_note", &json!({ "path": abs_inside.to_string_lossy() })).unwrap().is_some());

        // Nothing was written, so nothing is journalled.
        assert!(end(&root).is_empty());
        assert_eq!(read(&root, "Daily/2026-12-01.md"), "the user's own note\n");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_run_is_journalled_and_undone() {
        let (root, run_dir) = vault("undo");
        put(&root, "brain/commitments/old.md", "---\ntype: commitment\nstatus: open\n---\n# Old\n");

        begin(&root, "20261201-000000-abcdef", &run_dir);
        // A brief written with the general tool.
        write_through_zone(&root, "write_note", "brain/briefs/2026-12-01.md", "# Brief\n").unwrap();
        // The same file appended to later in the run.
        write_through_zone(&root, "append_to_note", "brain/briefs/2026-12-01.md", "# Brief\n\nMore.\n").unwrap();
        // A status change on an existing note.
        write_through_zone(&root, "set_memory_status", "brain/commitments/old.md", "---\ntype: commitment\nstatus: done\n---\n# Old\n").unwrap();
        // A create tool: the path is only known from its result.
        let pending = before_write(&root, "create_commitment", &json!({ "title": "Send deck" })).unwrap().unwrap();
        put(&root, "brain/commitments/send-deck.md", "---\ntype: commitment\n---\n# Send deck\n");
        after_write(&root, pending, "create_commitment", &json!({ "ok": true, "path": "brain/commitments/send-deck.md" }));
        let entries = end(&root);

        let summary: Vec<(&str, &str, bool)> = entries
            .iter()
            .map(|e| (e.path.as_str(), e.action.as_str(), e.backup.is_some()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("brain/briefs/2026-12-01.md", "created", false),
                ("brain/briefs/2026-12-01.md", "modified", true),
                ("brain/commitments/old.md", "modified", true),
                ("brain/commitments/send-deck.md", "created", false),
            ]
        );
        assert_eq!(read_journal(&run_dir).unwrap(), entries);
        assert_eq!(active_run_id(&root), None);

        let report = undo(&root, &run_dir).unwrap();
        assert_eq!(report.removed, vec!["brain/commitments/send-deck.md", "brain/briefs/2026-12-01.md"]);
        assert_eq!(report.restored, vec!["brain/commitments/old.md", "brain/briefs/2026-12-01.md"]);
        assert!(report.skipped.is_empty(), "{:?}", report.skipped);
        assert!(!root.join("brain/briefs/2026-12-01.md").exists());
        assert!(!root.join("brain/commitments/send-deck.md").exists());
        assert!(read(&root, "brain/commitments/old.md").contains("status: open"));

        // Undo is one-shot.
        assert!(undo(&root, &run_dir).unwrap_err().contains("already been undone"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn undo_leaves_alone_anything_edited_since() {
        let (root, run_dir) = vault("edited");
        put(&root, "brain/commitments/old.md", "status: open\n");
        begin(&root, "20261201-000000-abcdef", &run_dir);
        write_through_zone(&root, "write_note", "brain/briefs/b.md", "agent wrote this\n").unwrap();
        write_through_zone(&root, "write_note", "brain/briefs/gone.md", "agent wrote this too\n").unwrap();
        write_through_zone(&root, "set_memory_status", "brain/commitments/old.md", "status: done\n").unwrap();
        end(&root);

        // The user edits the brief, deletes another file, and edits the note.
        put(&root, "brain/briefs/b.md", "agent wrote this\nand I added a line\n");
        fs::remove_file(root.join("brain/briefs/gone.md")).unwrap();
        put(&root, "brain/commitments/old.md", "status: done\nmy own note\n");

        let report = undo(&root, &run_dir).unwrap();
        assert!(report.removed.is_empty());
        assert!(report.restored.is_empty());
        let reasons: Vec<(&str, &str)> = report.skipped.iter().map(|s| (s.path.as_str(), s.reason.as_str())).collect();
        assert_eq!(
            reasons,
            vec![
                ("brain/commitments/old.md", "changed since the agent wrote it"),
                ("brain/briefs/gone.md", "the file is no longer there"),
                ("brain/briefs/b.md", "changed since the agent wrote it"),
            ]
        );
        assert_eq!(read(&root, "brain/briefs/b.md"), "agent wrote this\nand I added a line\n");
        assert_eq!(read(&root, "brain/commitments/old.md"), "status: done\nmy own note\n");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_run_that_wrote_nothing_has_nothing_to_undo() {
        let (root, run_dir) = vault("empty");
        begin(&root, "20261201-000000-abcdef", &run_dir);
        assert!(end(&root).is_empty());
        assert!(!run_dir.join(JOURNAL).exists());
        assert!(undo(&root, &run_dir).unwrap_err().contains("nothing to undo"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_tampered_journal_cannot_reach_outside_the_vault() {
        let (root, run_dir) = vault("tamper");
        let outside = root.parent().unwrap().join(format!("prodigy-zone-victim-{}.md", std::process::id()));
        fs::write(&outside, "do not delete me\n").unwrap();
        let entry = JournalEntry {
            path: format!("../{}", outside.file_name().unwrap().to_string_lossy()),
            action: "created".into(),
            after_hash: content_hash(b"do not delete me\n"),
            backup: None,
            tool: "write_note".into(),
        };
        fs::write(run_dir.join(JOURNAL), serde_json::to_string(&vec![entry]).unwrap()).unwrap();

        let report = undo(&root, &run_dir).unwrap();
        assert!(report.removed.is_empty());
        assert_eq!(report.skipped.len(), 1);
        assert!(outside.exists());
        let _ = fs::remove_file(&outside);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_content_hash_tells_same_from_different() {
        assert_eq!(content_hash(b""), "cbf29ce484222325");
        assert_eq!(content_hash(b"a"), "af63dc4c8601ec8c");
        assert_ne!(content_hash(b"status: open\n"), content_hash(b"status: done\n"));
    }
}
