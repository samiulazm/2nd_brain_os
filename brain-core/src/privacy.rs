//! What never leaves the machine.
//!
//! Two ways to keep a note away from every model and every outside AI
//! client:
//!
//!   * `ai: never` in the note's front matter;
//!   * the note sits in a folder listed in `.solomd/privacy.json`
//!     (`{"exclude": ["Health", "Money/tax"]}`).
//!
//! A private note is treated as if it were not there: it is not listed,
//! not searched, not read, not quoted from, and no agent runs on it. The
//! check is made where notes are read (the in-app agent's tools, the MCP
//! server, the memory tools, the watcher), not in a prompt, so it does not
//! depend on a model doing as it is told.
//!
//! The list of folders lives in the vault, next to the notes it protects,
//! so it applies on every device and to the MCP server, which runs without
//! the app.

use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::vault as workspace;

/// The folder list, relative to the vault.
pub const PRIVACY_FILE: &str = ".solomd/privacy.json";

/// What a tool says in place of a private note's content.
pub const PRIVATE_MESSAGE: &str =
    "this note is private (marked `ai: never`, or in a folder kept away from AI); its content is not available";

/// Why a note is private.
pub const WHY_MARKED: &str = "ai-never";
pub const WHY_FOLDER: &str = "excluded-folder";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Privacy {
    /// Folders, relative to the vault, whose notes are private.
    #[serde(default)]
    pub exclude: Vec<String>,
}

/// `Health/` and `\Health` and ` health ` are the same folder.
fn tidy_folder(folder: &str) -> String {
    folder
        .trim()
        .replace('\\', "/")
        .trim_matches('/')
        .to_string()
}

impl Privacy {
    /// The vault's list. A missing or unreadable file means no folder is
    /// excluded; `ai: never` on a note works regardless.
    pub fn load(workspace: &Path) -> Privacy {
        std::fs::read_to_string(workspace.join(PRIVACY_FILE))
            .ok()
            .and_then(|raw| serde_json::from_str::<Privacy>(&raw).ok())
            .map(|p| Privacy::of(p.exclude))
            .unwrap_or_default()
    }

    /// A tidy list: no blanks, no repeats, no folder that would climb out
    /// of the vault.
    pub fn of(folders: Vec<String>) -> Privacy {
        let mut exclude: Vec<String> = Vec::new();
        for f in folders {
            let f = tidy_folder(&f);
            if f.is_empty() || f.split('/').any(|part| part == ".." || part == ".") {
                continue;
            }
            if !exclude.iter().any(|e| e.eq_ignore_ascii_case(&f)) {
                exclude.push(f);
            }
        }
        Privacy { exclude }
    }

    pub fn save(&self, workspace: &Path) -> Result<(), String> {
        let path = workspace.join(PRIVACY_FILE);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let text = serde_json::to_string_pretty(&Privacy::of(self.exclude.clone()))
            .map_err(|e| e.to_string())?;
        std::fs::write(path, text + "\n").map_err(|e| e.to_string())
    }

    /// Is this vault-relative path inside an excluded folder? Letter case
    /// is ignored, so a rename from `health` to `Health` does not open it.
    pub fn excludes(&self, rel: &str) -> bool {
        let rel = tidy_folder(rel).to_lowercase();
        self.exclude.iter().any(|folder| {
            let folder = folder.to_lowercase();
            rel == folder || rel.starts_with(&(folder + "/"))
        })
    }
}

/// Does this note's front matter say `ai: never`?
///
/// Read line by line, not as YAML: a note whose front matter no longer
/// parses is still private if the line is there. `no`, `false` and `off`
/// count as well, since that is what people write.
pub fn marked_private(raw: &str) -> bool {
    let (fm, _) = workspace::split_front_matter(raw);
    let Some(fm) = fm else { return false };
    fm.lines().any(|line| {
        let Some((key, value)) = line.split_once(':') else { return false };
        if !key.trim().eq_ignore_ascii_case("ai") || key.starts_with([' ', '\t']) {
            return false;
        }
        let value = value.split(" #").next().unwrap_or(value);
        let value = value.trim().trim_matches(['"', '\'']).to_lowercase();
        matches!(value.as_str(), "never" | "no" | "false" | "off" | "private")
    })
}

/// The start of a file: enough for any front matter anyone writes by hand.
/// When the block is still open at the end of it, the whole file is read.
fn front_of(path: &Path) -> Option<String> {
    const FIRST: usize = 8 * 1024;
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; FIRST];
    let mut total = 0;
    while total < FIRST {
        match file.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(_) => return None,
        }
    }
    let head = String::from_utf8_lossy(&buf[..total]).into_owned();
    let open = head.trim_start_matches('\u{feff}').starts_with("---");
    if total == FIRST && open && workspace::split_front_matter(&head).0.is_none() {
        return std::fs::read_to_string(path).ok();
    }
    Some(head)
}

/// A vault-relative path with forward slashes, whichever way the two
/// paths were written (a canonical Windows path starts with `\\?\`).
pub fn rel_path(workspace: &Path, path: &Path) -> String {
    let plain = |p: &Path| p.to_string_lossy().replace('\\', "/").trim_start_matches("//?/").to_string();
    let ws = plain(workspace);
    let ws = ws.trim_end_matches('/');
    let p = plain(path);
    if let (Some(head), Some(tail)) = (p.get(..ws.len()), p.get(ws.len()..)) {
        if head.eq_ignore_ascii_case(ws) && tail.starts_with('/') {
            return tail[1..].to_string();
        }
    }
    if let (Ok(cw), Ok(cp)) = (workspace.canonicalize(), path.canonicalize()) {
        if let Ok(rel) = cp.strip_prefix(&cw) {
            return rel.to_string_lossy().replace('\\', "/");
        }
    }
    p
}

/// The check for one vault, with the folder list read once.
#[derive(Debug, Clone)]
pub struct Guard {
    workspace: PathBuf,
    privacy: Privacy,
}

impl Guard {
    pub fn new(workspace: &Path) -> Guard {
        Guard { workspace: workspace.to_path_buf(), privacy: Privacy::load(workspace) }
    }

    /// Why this note may not be shown to a model, or `None` when it may.
    /// A file that cannot be read is not private; reading it fails anyway.
    pub fn blocked(&self, path: &Path) -> Option<&'static str> {
        if self.privacy.excludes(&rel_path(&self.workspace, path)) {
            return Some(WHY_FOLDER);
        }
        front_of(path).filter(|head| marked_private(head)).map(|_| WHY_MARKED)
    }

    /// Is everything under this folder private?
    pub fn folder_blocked(&self, folder: &Path) -> bool {
        self.privacy.excludes(&rel_path(&self.workspace, folder))
    }

    pub fn allows(&self, path: &Path) -> bool {
        self.blocked(path).is_none()
    }

    /// `Ok` when the note may be read, else the message a tool returns.
    pub fn check(&self, path: &Path) -> Result<(), String> {
        match self.blocked(path) {
            None => Ok(()),
            Some(_) => Err(PRIVATE_MESSAGE.to_string()),
        }
    }
}

/// One-off form of [`Guard::check`].
pub fn check(workspace: &Path, path: &Path) -> Result<(), String> {
    Guard::new(workspace).check(path)
}

/// One-off form of [`Guard::allows`].
pub fn allows(workspace: &Path, path: &Path) -> bool {
    Guard::new(workspace).allows(path)
}

/// Every Markdown file under `root` that a model may see. `root` is the
/// vault or a folder inside it.
pub fn walk_in(workspace: &Path, root: &Path) -> Vec<PathBuf> {
    let guard = Guard::new(workspace);
    workspace::walk_markdown_files(root)
        .filter(|path| guard.allows(path))
        .collect()
}

/// Every Markdown file in the vault that a model may see.
pub fn walk(workspace: &Path) -> Vec<PathBuf> {
    walk_in(workspace, workspace)
}

/// What the user sees about privacy in one vault.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Summary {
    pub exclude: Vec<String>,
    /// Notes kept away because of their folder.
    pub in_folders: usize,
    /// Notes kept away by `ai: never`, as vault-relative paths.
    pub marked: Vec<String>,
}

pub fn summary(workspace: &Path) -> Summary {
    let guard = Guard::new(workspace);
    let mut in_folders = 0;
    let mut marked = Vec::new();
    for path in workspace::walk_markdown_files(workspace) {
        match guard.blocked(&path) {
            Some(WHY_FOLDER) => in_folders += 1,
            Some(_) => marked.push(rel_path(workspace, &path)),
            None => {}
        }
    }
    marked.sort();
    Summary { exclude: guard.privacy.exclude.clone(), in_folders, marked }
}

/// Put `ai: never` into a note's front matter, or take it out. Returns the
/// new text; the caller writes it.
pub fn set_marked(raw: &str, private: bool) -> String {
    let newline = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let text = raw.replace("\r\n", "\n");
    let bom = if text.starts_with('\u{feff}') { "\u{feff}" } else { "" };
    let text = text.trim_start_matches('\u{feff}');
    let (fm, body) = workspace::split_front_matter(text);
    let out = match fm {
        Some(fm) => {
            let mut lines: Vec<&str> = fm
                .lines()
                .filter(|line| {
                    let key = line.split(':').next().unwrap_or("");
                    !(key.trim().eq_ignore_ascii_case("ai") && !key.starts_with([' ', '\t']) && line.contains(':'))
                })
                .collect();
            if private {
                lines.push("ai: never");
            }
            if lines.iter().all(|l| l.trim().is_empty()) {
                body.trim_start_matches('\n').to_string()
            } else {
                format!("---\n{}\n---\n{}", lines.join("\n"), body)
            }
        }
        None if private => format!("---\nai: never\n---\n{text}"),
        None => text.to_string(),
    };
    format!("{bom}{}", out.replace('\n', newline))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vault(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "prodigy-privacy-{label}-{}-{}",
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

    #[test]
    fn the_mark_is_read_from_front_matter_only() {
        assert!(marked_private("---\nai: never\n---\nbody"));
        assert!(marked_private("---\ntitle: X\nAI:  \"Never\"  # mine\n---\nbody"));
        assert!(marked_private("---\nai: no\n---\n"));
        assert!(marked_private("---\nai: false\n---\n"));
        assert!(marked_private("\u{feff}---\r\nai: never\r\n---\r\nbody"));
        // Front matter that is not valid YAML is still private.
        assert!(marked_private("---\ntitle: \"unclosed\nai: never\n---\nbody"));

        assert!(!marked_private("ai: never\n\nJust a line in the text."));
        assert!(!marked_private("---\ntitle: X\n---\nai: never\n"));
        assert!(!marked_private("---\nai: yes\n---\n"));
        assert!(!marked_private("---\nmeta:\n  ai: never\n---\n"), "only a top-level key counts");
        assert!(!marked_private("---\nemail: never\n---\n"));
        assert!(!marked_private(""));
    }

    #[test]
    fn folders_are_matched_whole_and_whatever_the_case() {
        let p = Privacy::of(vec![" Health/ ".into(), "\\Money\\tax".into(), "health".into(), "../up".into(), "".into()]);
        assert_eq!(p.exclude, vec!["Health", "Money/tax"]);
        assert!(p.excludes("Health/2026/checkup.md"));
        assert!(p.excludes("health/x.md"));
        assert!(p.excludes("Health"));
        assert!(p.excludes("Money/tax/2025.md"));
        assert!(!p.excludes("Money/budget.md"));
        assert!(!p.excludes("Healthy/recipes.md"), "a folder name is matched whole");
        assert!(!p.excludes("Notes/Health/x.md"), "the list is relative to the vault");
        assert!(!Privacy::default().excludes("anything.md"));
    }

    #[test]
    fn a_private_note_is_not_walked_and_not_read() {
        let v = vault("walk");
        put(&v, "Daily/monday.md", "I'll send Anna the deck.\n");
        put(&v, "Daily/diary.md", "---\nai: never\n---\nSomething only for me.\n");
        put(&v, "Health/checkup.md", "Results.\n");
        put(&v, "Health/deep/more.md", "More.\n");
        Privacy::of(vec!["health".into()]).save(&v).unwrap();
        assert_eq!(Privacy::load(&v).exclude, vec!["health"]);

        let seen: Vec<String> = walk(&v).iter().map(|p| rel_path(&v, p)).collect();
        assert_eq!(seen, vec!["Daily/monday.md"]);
        assert!(walk_in(&v, &v.join("Health")).is_empty());

        let guard = Guard::new(&v);
        assert_eq!(guard.blocked(&v.join("Daily/diary.md")), Some(WHY_MARKED));
        assert_eq!(guard.blocked(&v.join("Health/deep/more.md")), Some(WHY_FOLDER));
        assert_eq!(guard.blocked(&v.join("Daily/monday.md")), None);
        assert!(guard.folder_blocked(&v.join("Health/deep")));
        assert!(!guard.folder_blocked(&v.join("Daily")));
        assert_eq!(check(&v, &v.join("Daily/diary.md")).unwrap_err(), PRIVATE_MESSAGE);
        // The same file through its canonical path (on Windows: \\?\C:\...).
        let canon = v.join("Health/checkup.md").canonicalize().unwrap();
        assert_eq!(guard.blocked(&canon), Some(WHY_FOLDER));
        assert_eq!(Guard::new(&v.canonicalize().unwrap()).blocked(&v.join("Health/checkup.md")), Some(WHY_FOLDER));

        let s = summary(&v);
        assert_eq!((s.in_folders, s.marked), (2, vec!["Daily/diary.md".to_string()]));
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn a_long_front_matter_is_read_to_its_end() {
        let v = vault("long");
        let filler: String = (0..900).map(|i| format!("key{i}: value number {i}\n")).collect();
        assert!(filler.len() > 8 * 1024);
        put(&v, "big.md", &format!("---\n{filler}ai: never\n---\nbody\n"));
        assert_eq!(Guard::new(&v).blocked(&v.join("big.md")), Some(WHY_MARKED));
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn the_mark_can_be_set_and_taken_away() {
        assert_eq!(set_marked("Hello\n", true), "---\nai: never\n---\nHello\n");
        assert_eq!(set_marked("---\ntitle: X\n---\nHello\n", true), "---\ntitle: X\nai: never\n---\nHello\n");
        assert_eq!(set_marked("---\ntitle: X\nai: no\n---\nHello\n", true), "---\ntitle: X\nai: never\n---\nHello\n");
        assert_eq!(set_marked("---\ntitle: X\nai: never\n---\nHello\n", false), "---\ntitle: X\n---\nHello\n");
        assert_eq!(set_marked("---\nai: never\n---\nHello\n", false), "Hello\n");
        assert_eq!(set_marked("Hello\n", false), "Hello\n");
        assert_eq!(set_marked("---\r\ntitle: X\r\n---\r\nHello\r\n", true), "---\r\ntitle: X\r\nai: never\r\n---\r\nHello\r\n");
        for raw in ["Hello\n", "---\ntitle: X\n---\nHello\n", "---\r\ntitle: X\r\n---\r\nHello\r\n"] {
            assert!(marked_private(&set_marked(raw, true)));
            assert_eq!(set_marked(&set_marked(raw, true), false), raw);
        }
    }
}
