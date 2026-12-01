//! The `on-change` trigger: decisions and ledger, with no Tauri in sight.
//!
//! `on-save` only ever fired from one frontend call, and the editor's own
//! save does not even make that call. A note that arrives through the
//! capture endpoint, quick capture, the MCP server, a sync client or another
//! app editing the same folder never triggered anything. `on-change` is fed
//! by the workspace file watcher instead, so it sees every change, whoever
//! made it.
//!
//! Seeing every change is also the danger: each run is a model call paid for
//! with the user's own key, and a `git pull` can change hundreds of notes at
//! once. So a watcher event never starts a run. It only marks the note as
//! "changed" in a per-vault ledger. A slow loop (`on_change_runner.rs`) then
//! asks this module which single note, if any, is due, and one question
//! decides whether a run happens at all: **does the file's content differ
//! from the content this recipe last processed successfully?**
//!
//! Everything else here only decides *when to look*:
//!
//!   - settle time: nothing happens while a note keeps changing, so typing
//!     with autosave costs nothing until the user pauses;
//!   - a gap between two runs on the same note, growing while it fails;
//!   - a burst rule: many notes changing together is a pull or an import,
//!     not a person, and those notes are held rather than run;
//!   - hourly and daily ceilings on runs, as a backstop;
//!   - backoff after a failed run, and a gate for a missing API key.
//!
//! A run counts as processed only when it ended with status `ok`. Anything
//! else leaves the note pending, so a change is retried rather than lost.
//!
//! The ledger lives in the app's data folder, one file per vault, never in
//! the vault: per-device state in a Git vault shows up as an uncommitted
//! change and blocks review-branch recipes.
//!
//! This file depends only on std, serde and serde_json so that its tests
//! run in a tiny standalone crate.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// A note must be quiet this long before it is looked at. Every further
/// change restarts the wait, so a run of saves produces nothing until the
/// user pauses.
pub const SETTLE_SECS: i64 = 30;
/// Minimum time between two run starts of one recipe on one note. Caps an
/// actively edited note at six runs an hour. Doubles with each failed run
/// on that note; see [`note_gap`].
pub const NOTE_GAP_SECS: i64 = 600;
/// More notes than this waiting at once for one recipe is a pull, a sync
/// or an import.
pub const BULK_MAX: usize = 20;
/// Window for counting a burst.
pub const BULK_WINDOW_SECS: i64 = 600;
/// While a burst is still inside the window, more than this many further
/// notes waiting at once are taken as its tail and held too. A capture or
/// two made just after a sync still runs.
pub const STORM_TAIL_MAX: usize = 3;
/// A note larger than this is recorded as seen and never sent to a model:
/// one run reads the note several times over, so a very long note is the
/// one case where a single run is expensive.
pub const MAX_NOTE_BYTES: usize = 100_000;
/// Ceiling on run starts per vault per rolling hour.
pub const MAX_RUNS_PER_HOUR: usize = 30;
/// Ceiling on run starts per vault per rolling 24 hours.
pub const MAX_RUNS_PER_DAY: usize = 100;
/// First wait after a failed run; doubles each time up to the maximum.
pub const BACKOFF_BASE_SECS: i64 = 300;
pub const BACKOFF_MAX_SECS: i64 = 21_600;
/// How often a recipe waiting for an API key looks for one again.
pub const KEY_RECHECK_SECS: i64 = 60;
/// Run start times older than this are dropped from the ledger.
pub const RUN_LOG_KEEP_SECS: i64 = 86_400;
pub const LEDGER_VERSION: u32 = 1;

// ---------------------------------------------------------------------------
// Which notes can trigger at all
// ---------------------------------------------------------------------------

/// Can a change to this vault-relative path (forward slashes) ever trigger?
///
/// Never for anything under `brain/`: that is where recipes file what they
/// find, so a trigger there would be a loop. Never for a dot-folder or
/// dot-file (`.solomd`, `.obsidian`, `.trash`). Only Markdown.
pub fn is_candidate(rel: &str) -> bool {
    let mut segments = rel.split('/');
    let Some(first) = segments.next() else {
        return false;
    };
    let rest: Vec<&str> = segments.collect();
    if rest.is_empty() && first.is_empty() {
        return false;
    }
    if !rest.is_empty() && first.eq_ignore_ascii_case("brain") {
        return false;
    }
    if std::iter::once(first)
        .chain(rest.iter().copied())
        .any(|s| s.is_empty() || s.starts_with('.'))
    {
        return false;
    }
    let name = rest.last().copied().unwrap_or(first);
    match name.rsplit_once('.') {
        Some((stem, ext)) => {
            !stem.is_empty()
                && ["md", "markdown", "mdown"]
                    .iter()
                    .any(|e| ext.eq_ignore_ascii_case(e))
        }
        None => false,
    }
}

/// Does the note say anything in words, outside its front matter, headings
/// and links? An index page that is only a list of links (a Mem
/// "collection", a map of content) holds no promise, so reading it with a
/// model is money for nothing. Two words of plain text are enough to count.
pub fn has_prose(text: &str) -> bool {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text).replace("\r\n", "\n");
    let mut body: &str = &text;
    if let Some(rest) = body.strip_prefix("---\n") {
        if let Some(end) = rest.find("\n---") {
            body = &rest[end + 4..];
        }
    }
    let mut words = 0usize;
    let mut in_fence = false;
    for line in body.lines() {
        let t = line.trim();
        if t.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || t.starts_with('#') {
            continue;
        }
        // Take links out: [[wiki links]], [text](target), bare addresses.
        let mut plain = String::new();
        let mut rest = t;
        while !rest.is_empty() {
            if let Some(after) = rest.strip_prefix("[[") {
                rest = after.find("]]").map(|i| &after[i + 2..]).unwrap_or("");
            } else if rest.starts_with('[') && rest.contains("](") {
                let close = rest.find("](").unwrap_or(0);
                let after = &rest[close + 2..];
                rest = after.find(')').map(|i| &after[i + 1..]).unwrap_or("");
            } else {
                let ch = rest.chars().next().unwrap_or(' ');
                plain.push(ch);
                rest = &rest[ch.len_utf8()..];
            }
        }
        words += plain
            .split_whitespace()
            .filter(|w| !w.starts_with("http://") && !w.starts_with("https://"))
            .filter(|w| w.chars().filter(|c| c.is_alphabetic()).count() >= 2)
            .count();
        if words >= 2 {
            return true;
        }
    }
    false
}

/// Empty, or nothing but whitespace (after an optional UTF-8 BOM). A brand
/// new empty note is not worth a model call.
pub fn is_blank(bytes: &[u8]) -> bool {
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    body.iter().all(|b| b.is_ascii_whitespace())
}

// ---------------------------------------------------------------------------
// The ledger
// ---------------------------------------------------------------------------

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero(n: &i64) -> bool {
    *n == 0
}

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

/// Wait between two run starts on one note, after `fails` failed runs in a
/// row: the plain gap, doubled per failure, up to the backoff maximum.
pub fn note_gap(fails: u32) -> i64 {
    NOTE_GAP_SECS
        .saturating_mul(1_i64 << fails.min(20))
        .min(BACKOFF_MAX_SECS)
}

/// What one recipe knows about one note.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NoteState {
    /// Hash of the content this recipe last processed with status `ok` (or
    /// of a blank note recorded as seen).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// Present means pending: when the loop last saw a change to this note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_at: Option<i64>,
    /// Caught by the burst rule. Not due until the note changes again.
    #[serde(default, skip_serializing_if = "is_false")]
    pub held: bool,
    /// When a run for this note was last started, successful or not.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub ran_at: i64,
    /// Runs on this note that failed in a row. Each one doubles the wait
    /// before the next try, so a note that can never succeed (too long for
    /// the model, say) does not eat the vault's budget.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub fails: u32,
    /// Queued by a vault scan: its place in the queue, starting at 1. Zero
    /// means the note is not part of a scan.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub scan: u32,
}

/// What to do with a due note once its content has been read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Blank, or exactly what this recipe already processed: record it and
    /// make no model call.
    Seen,
    /// Larger than [`MAX_NOTE_BYTES`]: record it and make no model call.
    TooLarge,
    /// New content: start a run.
    Run,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RecipeLedger {
    #[serde(default)]
    pub notes: BTreeMap<String, NoteState>,
    /// Consecutive failed runs. In memory only: restarting the app retries
    /// at once.
    #[serde(skip)]
    pub fails: u32,
    /// No run for this recipe before this time. In memory only.
    #[serde(skip)]
    pub blocked_until: i64,
    /// The last run failed for want of an API key. In memory only.
    #[serde(skip)]
    pub no_key: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ledger {
    pub version: u32,
    /// Unix seconds at which on-change runs were started in the last day,
    /// all recipes together.
    #[serde(default)]
    pub runs: Vec<i64>,
    /// Recipe slug -> its notes, keyed by vault-relative path.
    #[serde(default)]
    pub recipes: BTreeMap<String, RecipeLedger>,
}

impl Default for Ledger {
    fn default() -> Self {
        Ledger {
            version: LEDGER_VERSION,
            runs: Vec::new(),
            recipes: BTreeMap::new(),
        }
    }
}

pub fn ledger_path(dir: &Path, workspace_key: &str) -> PathBuf {
    dir.join(format!("{workspace_key}.json"))
}

/// Read a ledger. A missing file, a corrupt one, or one from another format
/// version is an empty ledger. That is safe: entries are only ever created
/// by a change event, so an empty ledger cannot cause a flood of runs. At
/// worst a note that later changes is processed once more.
///
/// A file that exists but cannot be read just now (locked by a backup or a
/// virus scanner) is an error instead: starting empty would overwrite it on
/// the next save and lose the pending notes and the run count.
pub fn load(path: &Path) -> Result<Ledger, String> {
    let raw = match fs::read(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Ledger::default()),
        Err(e) => return Err(format!("read {}: {e}", path.display())),
    };
    Ok(serde_json::from_slice::<Ledger>(&raw)
        .ok()
        .filter(|l| l.version == LEDGER_VERSION)
        .unwrap_or_default())
}

pub fn save(path: &Path, ledger: &Ledger) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    }
    let json = serde_json::to_string(ledger).map_err(|e| format!("serialise ledger: {e}"))?;
    // Beside the target, then rename: a crash mid-write cannot leave half a
    // file behind.
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))
}

impl Ledger {
    /// What would be written to disk. Used to tell whether a save is needed.
    pub fn snapshot(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    fn note_mut(&mut self, slug: &str, rel: &str) -> &mut NoteState {
        self.recipes
            .entry(slug.to_string())
            .or_default()
            .notes
            .entry(rel.to_string())
            .or_default()
    }

    /// The watcher reported a change to this note. It becomes pending, and
    /// the settle time starts over.
    pub fn note_changed(&mut self, slug: &str, rel: &str, now: i64) {
        let note = self.note_mut(slug, rel);
        note.changed_at = Some(now);
        note.held = false;
    }

    /// The burst rule. For each recipe, if more than [`BULK_MAX`] notes are
    /// waiting at once (changed within the last [`BULK_WINDOW_SECS`] and
    /// not yet processed), hold all of them. No file is read. Returns how
    /// many notes were newly held.
    ///
    /// Notes that are already held are not counted again, so the hold does
    /// not spread to whatever the user captures next. But while held notes
    /// are still inside the window the limit drops to [`STORM_TAIL_MAX`]:
    /// a few more notes arriving together are the rest of the same sync.
    ///
    /// This counts notes that are waiting, not notes that arrived. A sync
    /// slow enough for each note to be processed before the next ones pile
    /// up is not held; the hourly and daily ceilings are what bound it.
    pub fn hold_storms(&mut self, now: i64) -> usize {
        let mut newly_held = 0;
        for recipe in self.recipes.values_mut() {
            let in_window = |n: &NoteState| {
                n.changed_at
                    .is_some_and(|c| c <= now && now - c < BULK_WINDOW_SECS)
            };
            let storm_recent = recipe.notes.values().any(|n| n.held && in_window(n));
            let limit = if storm_recent { STORM_TAIL_MAX } else { BULK_MAX };
            let waiting = |n: &NoteState| !n.held && n.scan == 0 && in_window(n);
            if recipe.notes.values().filter(|n| waiting(n)).count() <= limit {
                continue;
            }
            for note in recipe.notes.values_mut().filter(|n| waiting(n)) {
                note.held = true;
                newly_held += 1;
            }
        }
        newly_held
    }

    /// Pull any time stamp that lies in the future back to `now`. After the
    /// system clock has been ahead and was corrected, such stamps would
    /// otherwise count against the ceilings, and keep their notes waiting,
    /// until real time caught up with them.
    pub fn clamp_to(&mut self, now: i64) {
        for t in &mut self.runs {
            *t = (*t).min(now);
        }
        for note in self.recipes.values_mut().flat_map(|r| r.notes.values_mut()) {
            note.ran_at = note.ran_at.min(now);
            note.changed_at = note.changed_at.map(|c| c.min(now));
        }
    }

    fn runs_since(&self, now: i64, window: i64) -> usize {
        self.runs.iter().filter(|t| now - **t < window).count()
    }

    /// The one note to look at now, as `(recipe slug, path)`, or `None`.
    ///
    /// Order: a note that has never been run before one that has (so a note
    /// that keeps failing cannot starve the others), then the oldest change,
    /// then slug and path so the choice is deterministic.
    pub fn next_due(&self, now: i64, live_slugs: &[String]) -> Option<(String, String)> {
        // The ceilings bound what happens unasked. A scan was asked for,
        // with its cost shown, so they do not apply to scanned notes.
        let at_ceiling = self.runs_since(now, 3_600) >= MAX_RUNS_PER_HOUR
            || self.runs_since(now, RUN_LOG_KEEP_SECS) >= MAX_RUNS_PER_DAY;
        let mut best: Option<(bool, i64, i64, &str, &str)> = None;
        for (slug, recipe) in &self.recipes {
            if recipe.blocked_until > now || !live_slugs.iter().any(|s| s == slug) {
                continue;
            }
            for (rel, note) in &recipe.notes {
                let Some(changed) = note.changed_at else {
                    continue;
                };
                if note.held {
                    continue;
                }
                let scanned = note.scan > 0;
                if scanned {
                    // No settle time: the note is not being typed in. Only
                    // a failed run makes it wait.
                    if note.fails > 0 && now < note.ran_at + note_gap(note.fails) {
                        continue;
                    }
                } else if at_ceiling
                    || now < changed + SETTLE_SECS
                    || (note.ran_at != 0 && now < note.ran_at + note_gap(note.fails))
                {
                    continue;
                }
                // What the user did just now goes before the scan queue;
                // inside the queue, the order the scan chose.
                let key = (
                    scanned,
                    if scanned { i64::from(note.scan) } else { note.ran_at },
                    changed,
                    slug.as_str(),
                    rel.as_str(),
                );
                if best.is_none_or(|b| key < b) {
                    best = Some(key);
                }
            }
        }
        best.map(|(_, _, _, slug, rel)| (slug.to_string(), rel.to_string()))
    }

    /// The gate. True when this content has not been processed by this
    /// recipe: there is no recorded hash, or it differs.
    pub fn needs_run(&self, slug: &str, rel: &str, hash: &str) -> bool {
        self.recipes
            .get(slug)
            .and_then(|r| r.notes.get(rel))
            .and_then(|n| n.hash.as_deref())
            != Some(hash)
    }

    /// The whole decision for a due note, given its content: is a model
    /// call needed? Only for content that is not blank, not oversized, and
    /// not what this recipe already processed.
    pub fn decide(&self, slug: &str, rel: &str, bytes: &[u8], hash: &str) -> Verdict {
        if is_blank(bytes) || !self.needs_run(slug, rel, hash) {
            Verdict::Seen
        } else if bytes.len() > MAX_NOTE_BYTES {
            Verdict::TooLarge
        } else {
            Verdict::Run
        }
    }

    /// Record this content as dealt with without a run: it is unchanged
    /// since the last successful run, blank, or too large.
    pub fn mark_seen(&mut self, slug: &str, rel: &str, hash: &str) {
        let note = self.note_mut(slug, rel);
        note.hash = Some(hash.to_string());
        note.changed_at = None;
        note.held = false;
        note.fails = 0;
        note.scan = 0;
    }

    /// The file could not be read just now. Look again after the settle time.
    pub fn defer(&mut self, slug: &str, rel: &str, now: i64) {
        self.note_mut(slug, rel).changed_at = Some(now);
    }

    /// Drop a note: it was deleted, or no longer matches the recipe.
    pub fn forget(&mut self, slug: &str, rel: &str) {
        if let Some(recipe) = self.recipes.get_mut(slug) {
            recipe.notes.remove(rel);
        }
    }

    /// A run for this note is about to start. Counts against the ceilings
    /// whether or not it succeeds.
    pub fn run_started(&mut self, slug: &str, rel: &str, now: i64) {
        let note = self.note_mut(slug, rel);
        note.ran_at = now;
        if note.scan == 0 {
            self.runs.push(now);
        }
        self.runs.retain(|t| now - *t < RUN_LOG_KEEP_SECS);
    }

    /// The run ended with status `ok`: this content is processed.
    ///
    /// If the note was edited while the run was in flight, the watcher has
    /// already queued it again; it will be compared against this hash and
    /// run once more, after the note gap.
    pub fn run_ok(&mut self, slug: &str, rel: &str, hash: &str) {
        let note = self.note_mut(slug, rel);
        note.hash = Some(hash.to_string());
        note.changed_at = None;
        note.held = false;
        note.fails = 0;
        note.scan = 0;
        if let Some(recipe) = self.recipes.get_mut(slug) {
            recipe.fails = 0;
            recipe.blocked_until = 0;
            recipe.no_key = false;
        }
    }

    /// The run did not end with status `ok`, or never started. The note
    /// stays pending and the whole recipe waits: with ten notes pending and
    /// the provider down, that is one failed run per step, not ten.
    ///
    /// A missing API key is different from a failure: retrying on a growing
    /// delay would leave the user waiting hours after they add a key. So
    /// the recipe is parked and the key is looked for every minute instead.
    ///
    /// The failure is also counted against the note itself. The recipe's
    /// own count is reset by any other note's success, so without this one
    /// note that can never succeed would be tried again every ten minutes
    /// for as long as other notes kept working.
    pub fn run_failed(&mut self, slug: &str, rel: &str, now: i64, key_missing: bool) {
        let recipe = self.recipes.entry(slug.to_string()).or_default();
        if key_missing {
            recipe.no_key = true;
            recipe.fails = recipe.fails.max(1);
            recipe.blocked_until = now + KEY_RECHECK_SECS;
            return;
        }
        if let Some(note) = recipe.notes.get_mut(rel) {
            note.fails = note.fails.saturating_add(1);
        }
        recipe.no_key = false;
        recipe.fails = recipe.fails.saturating_add(1);
        let doublings = (recipe.fails - 1).min(20);
        let wait = BACKOFF_BASE_SECS
            .saturating_mul(1_i64 << doublings)
            .min(BACKOFF_MAX_SECS);
        recipe.blocked_until = now + wait;
    }

    /// Record how a started run ended. `status` is the run's final status,
    /// or `None` when it never got as far as having one. Only `ok` counts
    /// as processed; everything else leaves the note pending.
    pub fn run_ended(
        &mut self,
        slug: &str,
        rel: &str,
        hash: &str,
        status: Option<&str>,
        key_missing: bool,
        now: i64,
    ) {
        if status == Some("ok") {
            self.run_ok(slug, rel, hash);
        } else {
            self.run_failed(slug, rel, now, key_missing);
        }
    }

    /// Recipes parked for a missing key whose next look is due.
    pub fn key_waiting(&self, now: i64) -> Vec<String> {
        self.recipes
            .iter()
            .filter(|(_, r)| r.no_key && r.blocked_until <= now)
            .map(|(slug, _)| slug.clone())
            .collect()
    }

    pub fn key_still_missing(&mut self, slug: &str, now: i64) {
        if let Some(recipe) = self.recipes.get_mut(slug) {
            recipe.blocked_until = now + KEY_RECHECK_SECS;
        }
    }

    /// A key has appeared: the recipe's pending notes may run again.
    pub fn key_found(&mut self, slug: &str) {
        if let Some(recipe) = self.recipes.get_mut(slug) {
            recipe.no_key = false;
            recipe.fails = 0;
            recipe.blocked_until = 0;
        }
    }

    /// Remove notes whose file is gone, and recipes left with no notes.
    /// Called when a vault's ledger is loaded.
    pub fn prune(&mut self, exists: impl Fn(&str) -> bool) {
        for recipe in self.recipes.values_mut() {
            recipe.notes.retain(|rel, _| exists(rel));
        }
        self.recipes.retain(|_, r| !r.notes.is_empty());
    }
}

// ---------------------------------------------------------------------------
// The vault scan
// ---------------------------------------------------------------------------
//
// The trigger only looks at a note when the note changes. A folder that was
// full of notes before the app arrived would never be read. A scan is the
// user asking for those notes to be looked at: the newest ones first, as
// many as they chose, after seeing what it will roughly cost.
//
// It is not a second mechanism. A scan marks notes in this same ledger and
// the same loop works through them, so everything else still holds: one run
// at a time, only content that was not processed before, only status `ok`
// counts, failures back off. What a scan changes is only what applies to
// things nobody asked for: there is no settle time, the burst rule does not
// hold them (the user chose the number), and they do not count against the
// hourly and daily ceilings (the user was shown the cost).

/// Input tokens a run costs before the note itself: the prompt, the tool
/// descriptions, and those again on each later turn. From the first real
/// runs (about 3,600 for a two-line note).
pub const SCAN_RUN_OVERHEAD_TOKENS: u64 = 3_500;
/// The note is read once and is then part of every later request of the
/// run, typically two more.
pub const SCAN_NOTE_PASSES: u64 = 3;
/// Output tokens a run writes, on average.
pub const SCAN_RUN_OUTPUT_TOKENS: u64 = 250;
/// A scan never queues more than this, whatever was asked for.
pub const SCAN_MAX_NOTES: usize = 500;

/// A note that could be scanned.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    /// Vault-relative path, forward slashes.
    pub rel: String,
    /// Last change, Unix seconds.
    pub mtime: i64,
    pub bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ScanPlan {
    /// Notes not looked at yet (before the limit is applied).
    pub not_yet: usize,
    /// Notes this scan would send, newest first.
    pub chosen: Vec<String>,
    /// Notes a recipe has already processed.
    pub already_done: usize,
    /// Notes over the size limit, which are never sent.
    pub too_large: usize,
    pub est_tokens_in: u64,
    pub est_tokens_out: u64,
}

/// Tokens a run on a note of this size is expected to take in.
pub fn estimate_tokens_in(bytes: u64) -> u64 {
    // About four bytes to a token for ordinary prose.
    SCAN_RUN_OVERHEAD_TOKENS + SCAN_NOTE_PASSES * bytes.div_ceil(4)
}

impl Ledger {
    /// Work out what a scan for this recipe would cover. Reads nothing: it
    /// only needs each note's path, size and age.
    pub fn plan_scan(&self, slug: &str, mut candidates: Vec<Candidate>, limit: usize) -> ScanPlan {
        let known = self.recipes.get(slug);
        let mut plan = ScanPlan::default();
        candidates.retain(|c| is_candidate(&c.rel) && c.bytes > 0);
        candidates.retain(|c| {
            if known.and_then(|r| r.notes.get(&c.rel)).is_some_and(|n| n.hash.is_some()) {
                plan.already_done += 1;
                return false;
            }
            if c.bytes > MAX_NOTE_BYTES as u64 {
                plan.too_large += 1;
                return false;
            }
            true
        });
        // Newest first: what the user wrote last week matters more than
        // what they wrote three years ago.
        candidates.sort_by(|a, b| b.mtime.cmp(&a.mtime).then_with(|| a.rel.cmp(&b.rel)));
        plan.not_yet = candidates.len();
        for c in candidates.into_iter().take(limit.min(SCAN_MAX_NOTES)) {
            plan.est_tokens_in += estimate_tokens_in(c.bytes);
            plan.est_tokens_out += SCAN_RUN_OUTPUT_TOKENS;
            plan.chosen.push(c.rel);
        }
        plan
    }

    /// Queue these notes, in this order, for a scan. Returns how many were
    /// queued; a note that was already processed is left alone. A note held
    /// by the burst rule is released by this: a scan is how held notes get
    /// their turn.
    pub fn enqueue_scan(&mut self, slug: &str, rels: &[String], now: i64) -> usize {
        let mut queued = 0;
        for rel in rels.iter().take(SCAN_MAX_NOTES) {
            if !is_candidate(rel) {
                continue;
            }
            let note = self.note_mut(slug, rel);
            if note.hash.is_some() && note.changed_at.is_none() {
                continue;
            }
            queued += 1;
            note.scan = queued as u32;
            note.held = false;
            if note.changed_at.is_none() {
                note.changed_at = Some(now);
            }
        }
        queued
    }

    /// Notes still waiting for the scan, across all recipes.
    pub fn scan_remaining(&self) -> usize {
        self.recipes
            .values()
            .flat_map(|r| r.notes.values())
            .filter(|n| n.scan > 0)
            .count()
    }

    /// Is this note queued by a scan?
    pub fn is_scan(&self, slug: &str, rel: &str) -> bool {
        self.recipes
            .get(slug)
            .and_then(|r| r.notes.get(rel))
            .is_some_and(|n| n.scan > 0)
    }

    /// Stop the scan. What was not reached is held, like notes caught by
    /// the burst rule: it is not run by itself later, and a new scan picks
    /// it up. Returns how many notes were dropped from the queue.
    pub fn cancel_scan(&mut self) -> usize {
        let mut dropped = 0;
        for note in self.recipes.values_mut().flat_map(|r| r.notes.values_mut()) {
            if note.scan > 0 {
                note.scan = 0;
                note.held = true;
                dropped += 1;
            }
        }
        dropped
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod prose_tests {
    use super::has_prose;

    #[test]
    fn a_page_of_links_has_nothing_to_read() {
        // A Mem collection index, a map of content, an empty template.
        for empty in [
            "# Work\n\n- [[Q4 planning]]\n- [[Call with Sam]]\n- [Budget](notes/budget.md)\n",
            "---\ntitle: \"Index\"\ntags: [index]\n---\n\n## Projects\n\n* [[Launch the beta]]\n* [[Publish the guide]]\n",
            "# Reading\n\nhttps://example.com/a\nhttps://example.com/b\n",
            "# Daily template\n\n## Tasks\n\n## Notes\n",
            "```\nsome code that says I will do it\n```\n",
            "",
        ] {
            assert!(!has_prose(empty), "{empty:?}");
        }
        // Anything said in words is read, even short, even with links in it,
        // in any script.
        for real in [
            "Pay rent",
            "- [ ] Send [[Anna]] the deck by Friday",
            "---\ntitle: x\n---\nI'll call the bank.\n",
            "# Call\n\nTold [Ben](people/ben.md) I would review it.\n",
            "আমি কাল রহিমকে রিপোর্টটা পাঠাবো।",
            "\u{feff}Call the venue",
        ] {
            assert!(has_prose(real), "{real:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: i64 = 1_796_000_000;
    const R: &str = "commitment-catcher";

    fn live() -> Vec<String> {
        vec![R.to_string()]
    }

    fn due(l: &Ledger, now: i64) -> Option<String> {
        l.next_due(now, &live()).map(|(_, rel)| rel)
    }

    #[test]
    fn only_markdown_outside_brain_and_dot_folders_can_trigger() {
        for yes in [
            "inbox/a.md",
            "Daily/2026/x.markdown",
            "notes/x.MDOWN",
            "brainstorm/x.md",
            "brain.md",
            "Projects/brain/x.md",
            "README.md",
        ] {
            assert!(is_candidate(yes), "{yes} should be a candidate");
        }
        for no in [
            "brain/commitments/a.md",
            "Brain/x.md",
            "BRAIN/briefs/2026-12-01.md",
            ".solomd/agent-runs/r/run.md",
            "notes/.obsidian/x.md",
            ".trash/x.md",
            "inbox/.hidden.md",
            "inbox/a.txt",
            "inbox/a",
            "inbox/.md",
            "inbox//a.md",
            "",
        ] {
            assert!(!is_candidate(no), "{no:?} should not be a candidate");
        }
    }

    #[test]
    fn blank_means_empty_or_whitespace() {
        assert!(is_blank(b""));
        assert!(is_blank(b"  \r\n\t\n"));
        assert!(is_blank(&[0xEF, 0xBB, 0xBF, b' ', b'\n']));
        assert!(!is_blank(b"x"));
        assert!(!is_blank(b"\n# Title\n"));
    }

    #[test]
    fn a_note_is_due_only_after_it_has_been_quiet() {
        let mut l = Ledger::default();
        l.note_changed(R, "inbox/a.md", T);
        assert_eq!(due(&l, T + SETTLE_SECS - 1), None);
        assert_eq!(due(&l, T + SETTLE_SECS).as_deref(), Some("inbox/a.md"));

        // Typing: every save restarts the wait.
        l.note_changed(R, "inbox/a.md", T + 20);
        assert_eq!(due(&l, T + SETTLE_SECS), None);
        assert_eq!(due(&l, T + 20 + SETTLE_SECS).as_deref(), Some("inbox/a.md"));
    }

    #[test]
    fn the_same_content_never_runs_twice() {
        let mut l = Ledger::default();
        l.note_changed(R, "inbox/a.md", T);
        assert!(l.needs_run(R, "inbox/a.md", "h1"));
        l.run_started(R, "inbox/a.md", T + 40);
        l.run_ok(R, "inbox/a.md", "h1");
        assert_eq!(due(&l, T + 10_000), None, "processed, so not pending");

        // Rewritten with identical bytes: pending again, but the gate says no.
        l.note_changed(R, "inbox/a.md", T + 2_000);
        assert_eq!(due(&l, T + 2_000 + SETTLE_SECS).as_deref(), Some("inbox/a.md"));
        assert!(!l.needs_run(R, "inbox/a.md", "h1"));
        assert!(l.needs_run(R, "inbox/a.md", "h2"));

        let ran_at = l.recipes[R].notes["inbox/a.md"].ran_at;
        l.mark_seen(R, "inbox/a.md", "h1");
        assert_eq!(due(&l, T + 10_000), None);
        assert_eq!(l.recipes[R].notes["inbox/a.md"].ran_at, ran_at, "mark_seen is not a run");
    }

    #[test]
    fn a_failed_run_keeps_the_note_pending_and_backs_off() {
        let mut l = Ledger::default();
        l.note_changed(R, "inbox/a.md", T);
        l.note_changed(R, "inbox/b.md", T);
        l.run_started(R, "inbox/a.md", T + 40);
        l.run_failed(R, "inbox/a.md", T + 45, false);
        assert!(l.recipes[R].notes["inbox/a.md"].changed_at.is_some(), "still pending");
        assert_eq!(l.recipes[R].blocked_until, T + 45 + 300);
        // The whole recipe waits, including the note that never ran.
        assert_eq!(due(&l, T + 45 + 299), None);
        assert_eq!(due(&l, T + 45 + 300).as_deref(), Some("inbox/b.md"));

        l.run_failed(R, "inbox/a.md", T + 1_000, false);
        assert_eq!(l.recipes[R].blocked_until, T + 1_000 + 600);
        for _ in 0..30 {
            l.run_failed(R, "inbox/a.md", T + 2_000, false);
        }
        assert_eq!(l.recipes[R].blocked_until, T + 2_000 + BACKOFF_MAX_SECS);

        l.run_ok(R, "inbox/b.md", "h");
        assert_eq!(l.recipes[R].fails, 0);
        assert_eq!(l.recipes[R].blocked_until, 0);
    }

    #[test]
    fn a_missing_key_parks_the_recipe_until_a_key_appears() {
        let mut l = Ledger::default();
        l.note_changed(R, "inbox/a.md", T);
        l.run_started(R, "inbox/a.md", T + 40);
        l.run_failed(R, "inbox/a.md", T + 41, true);
        assert!(l.recipes[R].no_key);
        assert_eq!(l.recipes[R].fails, 1);
        assert_eq!(l.recipes[R].blocked_until, T + 41 + KEY_RECHECK_SECS);
        assert!(l.key_waiting(T + 41 + KEY_RECHECK_SECS - 1).is_empty());
        assert_eq!(l.key_waiting(T + 41 + KEY_RECHECK_SECS), vec![R.to_string()]);

        // Still no key: look again in a minute, without counting a failure.
        l.key_still_missing(R, T + 200);
        assert_eq!(l.recipes[R].fails, 1);
        assert_eq!(l.recipes[R].blocked_until, T + 200 + KEY_RECHECK_SECS);
        assert_eq!(due(&l, T + 200), None);

        // A key appears: the pending note is due as soon as the note gap allows.
        l.key_found(R);
        assert!(!l.recipes[R].no_key);
        assert_eq!(due(&l, T + 300), None, "inside the note gap");
        assert_eq!(due(&l, T + 40 + NOTE_GAP_SECS).as_deref(), Some("inbox/a.md"));
    }

    #[test]
    fn one_note_is_not_run_more_often_than_the_gap_allows() {
        let mut l = Ledger::default();
        l.note_changed(R, "Daily/today.md", T);
        l.run_started(R, "Daily/today.md", T + 40);
        l.run_ok(R, "Daily/today.md", "h1");
        l.note_changed(R, "Daily/today.md", T + 100);
        assert_eq!(due(&l, T + 100 + SETTLE_SECS), None);
        assert_eq!(due(&l, T + 40 + NOTE_GAP_SECS - 1), None);
        assert_eq!(due(&l, T + 40 + NOTE_GAP_SECS).as_deref(), Some("Daily/today.md"));
    }

    #[test]
    fn a_never_run_note_goes_before_one_that_just_failed() {
        let mut l = Ledger::default();
        l.note_changed(R, "inbox/failed.md", T);
        l.run_started(R, "inbox/failed.md", T + 40);
        l.note_changed(R, "inbox/new-b.md", T + 60);
        l.note_changed(R, "inbox/new-a.md", T + 60);
        l.note_changed(R, "inbox/older.md", T + 50);
        let now = T + 40 + NOTE_GAP_SECS + 10;
        let mut order = Vec::new();
        while let Some((slug, rel)) = l.next_due(now, &live()) {
            order.push(rel.clone());
            l.mark_seen(&slug, &rel, "h");
        }
        assert_eq!(
            order,
            vec!["inbox/older.md", "inbox/new-a.md", "inbox/new-b.md", "inbox/failed.md"]
        );
    }

    #[test]
    fn a_burst_is_held_not_run() {
        let mut l = Ledger::default();
        for i in 0..BULK_MAX {
            l.note_changed(R, &format!("inbox/n{i:02}.md"), T);
        }
        assert_eq!(l.hold_storms(T + 5), 0, "exactly the limit is not a burst");
        assert!(due(&l, T + SETTLE_SECS).is_some());

        l.note_changed(R, "inbox/one-more.md", T);
        assert_eq!(l.hold_storms(T + 5), BULK_MAX + 1);
        assert_eq!(l.hold_storms(T + 6), 0, "already held");
        assert_eq!(due(&l, T + 10_000), None);

        // A second, smaller batch arriving while the first is still in the
        // window is held too.
        for i in 0..15 {
            l.note_changed(R, &format!("inbox/late{i:02}.md"), T + 30);
        }
        assert_eq!(l.hold_storms(T + 35), 15);

        // Changes older than the window are neither counted nor held.
        let mut old = Ledger::default();
        for i in 0..40 {
            old.note_changed(R, &format!("inbox/o{i:02}.md"), T);
        }
        assert_eq!(old.hold_storms(T + BULK_WINDOW_SECS), 0);
        assert!(due(&old, T + BULK_WINDOW_SECS).is_some());

        // A held note that changes again later, outside a burst, is pending.
        l.recipes.get_mut(R).unwrap().notes.get_mut("inbox/n00.md").unwrap().hash = Some("old".into());
        l.note_changed(R, "inbox/n00.md", T + 5_000);
        assert_eq!(l.hold_storms(T + 5_001), 0);
        assert_eq!(due(&l, T + 5_000 + SETTLE_SECS).as_deref(), Some("inbox/n00.md"));
        assert_eq!(l.recipes[R].notes["inbox/n00.md"].hash.as_deref(), Some("old"));
    }

    #[test]
    fn a_note_that_keeps_failing_waits_longer_each_time() {
        assert_eq!(note_gap(0), NOTE_GAP_SECS);
        assert_eq!(note_gap(1), NOTE_GAP_SECS * 2);
        assert_eq!(note_gap(3), NOTE_GAP_SECS * 8);
        assert_eq!(note_gap(6), BACKOFF_MAX_SECS);
        assert_eq!(note_gap(u32::MAX), BACKOFF_MAX_SECS);

        let mut l = Ledger::default();
        l.note_changed(R, "Meetings/long.md", T);
        l.run_started(R, "Meetings/long.md", T + 40);
        l.run_failed(R, "Meetings/long.md", T + 45, false);
        assert_eq!(l.recipes[R].notes["Meetings/long.md"].fails, 1);

        // Another note succeeds, which clears the recipe's own backoff.
        l.note_changed(R, "inbox/ok.md", T + 400);
        l.run_started(R, "inbox/ok.md", T + 440);
        l.run_ok(R, "inbox/ok.md", "h");
        assert_eq!(l.recipes[R].blocked_until, 0);

        // The failing note is still not tried again after the plain gap.
        assert_eq!(due(&l, T + 40 + NOTE_GAP_SECS), None);
        assert_eq!(due(&l, T + 40 + 2 * NOTE_GAP_SECS - 1), None);
        assert_eq!(
            due(&l, T + 40 + 2 * NOTE_GAP_SECS).as_deref(),
            Some("Meetings/long.md")
        );

        // A missing key is not held against the note.
        l.run_failed(R, "Meetings/long.md", T + 5_000, true);
        assert_eq!(l.recipes[R].notes["Meetings/long.md"].fails, 1);
        // The count survives a restart.
        let back: Ledger = serde_json::from_str(&l.snapshot()).unwrap();
        assert_eq!(back.recipes[R].notes["Meetings/long.md"].fails, 1);
        // A success clears it.
        l.run_ok(R, "Meetings/long.md", "h2");
        assert_eq!(l.recipes[R].notes["Meetings/long.md"].fails, 0);
    }

    #[test]
    fn after_a_burst_a_single_capture_still_runs() {
        let mut l = Ledger::default();
        for i in 0..25 {
            l.note_changed(R, &format!("inbox/sync{i:02}.md"), T);
        }
        assert_eq!(l.hold_storms(T + 5), 25);

        // Two minutes later the user captures a thought. It is not swept
        // into the hold.
        l.note_changed(R, "inbox/capture.md", T + 120);
        assert_eq!(l.hold_storms(T + 125), 0);
        assert_eq!(
            due(&l, T + 120 + SETTLE_SECS).as_deref(),
            Some("inbox/capture.md")
        );

        // Up to the tail limit may wait at once; one more and they are the
        // rest of the sync.
        l.note_changed(R, "inbox/c2.md", T + 121);
        l.note_changed(R, "inbox/c3.md", T + 122);
        assert_eq!(l.hold_storms(T + 125), 0);
        l.note_changed(R, "inbox/c4.md", T + 123);
        assert_eq!(l.hold_storms(T + 126), STORM_TAIL_MAX + 1);
        assert_eq!(due(&l, T + 500), None);

        // A held note the user then edits is waiting again, by itself.
        l.note_changed(R, "inbox/sync00.md", T + 300);
        assert_eq!(l.hold_storms(T + 305), 0);
        assert_eq!(
            due(&l, T + 300 + SETTLE_SECS).as_deref(),
            Some("inbox/sync00.md")
        );
    }

    #[test]
    fn a_model_call_is_made_only_for_new_content_of_a_sane_size() {
        let mut l = Ledger::default();
        assert_eq!(l.decide(R, "inbox/a.md", b" \r\n", "h0"), Verdict::Seen);
        assert_eq!(l.decide(R, "inbox/a.md", b"text", "h1"), Verdict::Run);
        let limit = vec![b'x'; MAX_NOTE_BYTES];
        assert_eq!(l.decide(R, "inbox/a.md", &limit, "hl"), Verdict::Run);
        let big = vec![b'x'; MAX_NOTE_BYTES + 1];
        assert_eq!(l.decide(R, "inbox/a.md", &big, "hb"), Verdict::TooLarge);

        l.note_changed(R, "inbox/a.md", T);
        l.run_started(R, "inbox/a.md", T + 40);
        l.run_ended(R, "inbox/a.md", "h1", Some("ok"), false, T + 50);
        assert_eq!(l.decide(R, "inbox/a.md", b"text", "h1"), Verdict::Seen);
        assert_eq!(l.decide(R, "inbox/a.md", b"text, edited", "h2"), Verdict::Run);
        // An oversized note that was already recorded is simply seen.
        l.mark_seen(R, "inbox/a.md", "hb");
        assert_eq!(l.decide(R, "inbox/a.md", &big, "hb"), Verdict::Seen);
    }

    #[test]
    fn only_a_run_that_ended_ok_counts_as_processed() {
        for status in [Some("error"), Some("cancelled"), Some("running"), Some("OK"), None] {
            let mut l = Ledger::default();
            l.note_changed(R, "inbox/a.md", T);
            l.run_started(R, "inbox/a.md", T + 40);
            l.run_ended(R, "inbox/a.md", "h1", status, false, T + 45);
            let note = &l.recipes[R].notes["inbox/a.md"];
            assert!(l.needs_run(R, "inbox/a.md", "h1"), "{status:?}");
            assert!(note.changed_at.is_some(), "{status:?} leaves it pending");
            assert_eq!(note.fails, 1, "{status:?}");
            assert_eq!(l.recipes[R].blocked_until, T + 45 + BACKOFF_BASE_SECS);
        }

        // No key: parked, and not counted against the note.
        let mut l = Ledger::default();
        l.note_changed(R, "inbox/a.md", T);
        l.run_started(R, "inbox/a.md", T + 40);
        l.run_ended(R, "inbox/a.md", "h1", Some("error"), true, T + 45);
        assert!(l.recipes[R].no_key);
        assert_eq!(l.recipes[R].notes["inbox/a.md"].fails, 0);
        assert!(l.needs_run(R, "inbox/a.md", "h1"));

        let mut l = Ledger::default();
        l.note_changed(R, "inbox/a.md", T);
        l.run_started(R, "inbox/a.md", T + 40);
        l.run_ended(R, "inbox/a.md", "h1", Some("ok"), false, T + 45);
        assert!(!l.needs_run(R, "inbox/a.md", "h1"));
        assert_eq!(l.recipes[R].notes["inbox/a.md"].changed_at, None);
    }

    #[test]
    fn stamps_from_a_clock_that_was_ahead_are_pulled_back() {
        let ahead = T + 86_400;
        let mut l = Ledger::default();
        l.note_changed(R, "inbox/a.md", ahead);
        l.run_started(R, "inbox/a.md", ahead);
        for i in 1..MAX_RUNS_PER_HOUR as i64 {
            l.runs.push(ahead + i);
        }
        // The clock is put right. Without the clamp nothing would run for a day.
        assert_eq!(due(&l, T + 3_600), None);
        l.clamp_to(T);
        assert!(l.runs.iter().all(|t| *t == T));
        let note = &l.recipes[R].notes["inbox/a.md"];
        assert_eq!((note.changed_at, note.ran_at), (Some(T), T));
        assert_eq!(due(&l, T + 3_599), None, "the hourly ceiling still applies");
        assert_eq!(due(&l, T + 3_600).as_deref(), Some("inbox/a.md"));

        // Stamps in the past are left alone.
        let before = l.snapshot();
        l.clamp_to(T + 500);
        assert_eq!(l.snapshot(), before);
    }

    fn cand(rel: &str, mtime: i64, bytes: u64) -> Candidate {
        Candidate { rel: rel.to_string(), mtime, bytes }
    }

    #[test]
    fn a_scan_is_planned_newest_first_without_reading_a_file() {
        let mut l = Ledger::default();
        // One note the recipe has already processed.
        l.note_changed(R, "Daily/done.md", T);
        l.run_started(R, "Daily/done.md", T + 40);
        l.run_ok(R, "Daily/done.md", "h");
        // One that changed and is still waiting: not processed yet.
        l.note_changed(R, "Daily/pending.md", T);

        let candidates = vec![
            cand("Journal/2023.md", 100, 4_000),
            cand("Daily/done.md", 900, 400),
            cand("Daily/pending.md", 800, 400),
            cand("Projects/plan.md", 700, 800),
            cand("notes/huge.md", 950, MAX_NOTE_BYTES as u64 + 1),
            cand("notes/empty.md", 990, 0),
            cand("brain/commitments/x.md", 999, 300),
            cand(".obsidian/y.md", 999, 300),
            cand("notes/picture.png", 999, 300),
        ];
        let plan = l.plan_scan(R, candidates.clone(), 2);
        assert_eq!(plan.chosen, vec!["Daily/pending.md", "Projects/plan.md"], "newest first, limit 2");
        assert_eq!(plan.not_yet, 3, "pending, plan and the 2023 journal");
        assert_eq!(plan.already_done, 1);
        assert_eq!(plan.too_large, 1);
        assert_eq!(
            plan.est_tokens_in,
            (SCAN_RUN_OVERHEAD_TOKENS + SCAN_NOTE_PASSES * 100) + (SCAN_RUN_OVERHEAD_TOKENS + SCAN_NOTE_PASSES * 200)
        );
        assert_eq!(plan.est_tokens_out, 2 * SCAN_RUN_OUTPUT_TOKENS);

        // Asking for everything is capped, and an empty vault plans nothing.
        let all = l.plan_scan(R, candidates, 10_000);
        assert_eq!(all.chosen.len(), 3);
        assert_eq!(all.chosen[2], "Journal/2023.md");
        let many: Vec<Candidate> = (0..SCAN_MAX_NOTES + 50).map(|i| cand(&format!("n/{i:04}.md"), i as i64, 10)).collect();
        assert_eq!(Ledger::default().plan_scan(R, many, usize::MAX).chosen.len(), SCAN_MAX_NOTES);
        assert_eq!(Ledger::default().plan_scan(R, vec![], 30), ScanPlan::default());
        assert_eq!(estimate_tokens_in(0), SCAN_RUN_OVERHEAD_TOKENS);
        assert_eq!(estimate_tokens_in(5), SCAN_RUN_OVERHEAD_TOKENS + SCAN_NOTE_PASSES * 2);
    }

    #[test]
    fn scanned_notes_run_at_once_in_order_and_outside_the_ceilings() {
        let mut l = Ledger::default();
        // The hourly ceiling is already used up by ordinary runs.
        for i in 0..MAX_RUNS_PER_HOUR as i64 {
            l.run_started(R, &format!("inbox/r{i}.md"), T + i);
        }
        l.note_changed(R, "inbox/ordinary.md", T);
        assert_eq!(due(&l, T + 100), None, "an ordinary note waits for the ceiling");

        let order: Vec<String> = ["Daily/newest.md", "Daily/middle.md", "Journal/oldest.md"].iter().map(|s| s.to_string()).collect();
        assert_eq!(l.enqueue_scan(R, &order, T + 100), 3);
        assert_eq!(l.scan_remaining(), 3);
        assert!(l.is_scan(R, "Daily/middle.md") && !l.is_scan(R, "inbox/ordinary.md"));

        // No settle time, no burst hold, no ceiling: the first is due now.
        assert_eq!(l.hold_storms(T + 100), 0);
        let runs_before = l.runs.len();
        let mut seen = Vec::new();
        let mut now = T + 100;
        while let Some((slug, rel)) = l.next_due(now, &live()) {
            seen.push(rel.clone());
            l.run_started(&slug, &rel, now);
            l.run_ok(&slug, &rel, "h");
            now += 10;
        }
        assert_eq!(seen, order, "in the order asked for");
        assert_eq!(l.runs.len(), runs_before, "scan runs do not use the hourly budget");
        assert_eq!(l.scan_remaining(), 0);
        // A scanned note is processed for the trigger too.
        assert!(!l.needs_run(R, "Daily/newest.md", "h"));
        // The ordinary note is still waiting for the ceiling.
        assert!(l.recipes[R].notes["inbox/ordinary.md"].changed_at.is_some());
    }

    #[test]
    fn an_ordinary_change_goes_before_the_scan_queue() {
        let mut l = Ledger::default();
        let order: Vec<String> = (0..5).map(|i| format!("old/n{i}.md")).collect();
        l.enqueue_scan(R, &order, T);
        // The user captures something while the scan is running.
        l.note_changed(R, "inbox/just-now.md", T + 5);
        assert_eq!(due(&l, T + 5).as_deref(), Some("old/n0.md"), "still settling");
        assert_eq!(due(&l, T + 5 + SETTLE_SECS).as_deref(), Some("inbox/just-now.md"));
    }

    #[test]
    fn a_scan_skips_what_is_done_releases_what_was_held_and_can_be_stopped() {
        let mut l = Ledger::default();
        // Processed earlier.
        l.note_changed(R, "Daily/done.md", T);
        l.run_started(R, "Daily/done.md", T + 40);
        l.run_ok(R, "Daily/done.md", "h");
        // Held by the burst rule.
        for i in 0..BULK_MAX + 1 {
            l.note_changed(R, &format!("sync/n{i:02}.md"), T);
        }
        assert_eq!(l.hold_storms(T + 5), BULK_MAX + 1);
        assert_eq!(due(&l, T + 10_000), None);

        let asked: Vec<String> = vec!["Daily/done.md".into(), "sync/n00.md".into(), "sync/n01.md".into(), "brain/x.md".into()];
        assert_eq!(l.enqueue_scan(R, &asked, T + 20_000), 2, "the processed one and brain/ are left out");
        assert_eq!(due(&l, T + 20_000).as_deref(), Some("sync/n00.md"), "a held note gets its turn");

        // A run that fails keeps the note in the queue, with the usual wait.
        l.run_started(R, "sync/n00.md", T + 20_000);
        l.run_failed(R, "sync/n00.md", T + 20_005, false);
        assert_eq!(l.scan_remaining(), 2);
        assert_eq!(due(&l, T + 20_010), None, "the recipe is backing off");
        assert_eq!(due(&l, T + 20_005 + BACKOFF_BASE_SECS).as_deref(), Some("sync/n01.md"), "the failed note waits longer");

        // Stop: nothing of the queue runs later by itself.
        assert_eq!(l.cancel_scan(), 2);
        assert_eq!(l.scan_remaining(), 0);
        assert_eq!(due(&l, T + 90_000), None);
        // ...and a new scan picks them up again.
        assert_eq!(l.enqueue_scan(R, &asked, T + 90_000), 2);

        // The queue survives a restart, in order.
        let back: Ledger = serde_json::from_str(&l.snapshot()).unwrap();
        assert_eq!(back.scan_remaining(), 2);
        assert_eq!(back.recipes[R].notes["sync/n01.md"].scan, 2);
    }

    #[test]
    fn hourly_and_daily_ceilings_stop_runs() {
        let mut l = Ledger::default();
        l.note_changed(R, "inbox/a.md", T);
        for i in 0..MAX_RUNS_PER_HOUR as i64 {
            l.run_started(R, &format!("inbox/r{i}.md"), T + i);
        }
        let later = T + 1_000;
        assert_eq!(due(&l, later), None, "hourly ceiling reached");
        // Once the oldest start is an hour old there is room for one more.
        assert_eq!(due(&l, T + 3_600).as_deref(), Some("inbox/a.md"));

        let mut d = Ledger::default();
        d.note_changed(R, "inbox/a.md", T);
        for i in 0..MAX_RUNS_PER_DAY as i64 {
            d.run_started(R, &format!("inbox/r{i}.md"), T + i * 700);
        }
        let last = T + (MAX_RUNS_PER_DAY as i64 - 1) * 700;
        assert_eq!(due(&d, last + 3_601), None, "daily ceiling reached");
        assert_eq!(due(&d, T + RUN_LOG_KEEP_SECS).as_deref(), Some("inbox/a.md"));

        // Old start times are dropped when a run starts.
        d.run_started(R, "inbox/z.md", T + RUN_LOG_KEEP_SECS * 3);
        assert_eq!(d.runs, vec![T + RUN_LOG_KEEP_SECS * 3]);
    }

    #[test]
    fn unloaded_recipes_are_skipped_but_remembered() {
        let mut l = Ledger::default();
        l.note_changed("other-recipe", "inbox/a.md", T);
        l.note_changed(R, "inbox/b.md", T);
        assert_eq!(due(&l, T + 100).as_deref(), Some("inbox/b.md"));
        assert_eq!(l.next_due(T + 100, &[]), None);
        assert!(l.recipes.contains_key("other-recipe"));

        l.forget(R, "inbox/b.md");
        assert_eq!(due(&l, T + 100), None);
        l.note_changed(R, "inbox/c.md", T);
        l.defer(R, "inbox/c.md", T + 500);
        assert_eq!(due(&l, T + 500 + SETTLE_SECS - 1), None);
        assert_eq!(due(&l, T + 500 + SETTLE_SECS).as_deref(), Some("inbox/c.md"));
    }

    #[test]
    fn prune_drops_notes_whose_file_is_gone() {
        let mut l = Ledger::default();
        l.note_changed(R, "inbox/kept.md", T);
        l.note_changed(R, "inbox/gone.md", T);
        l.note_changed("empty-after", "inbox/gone.md", T);
        l.prune(|rel| rel == "inbox/kept.md");
        assert_eq!(l.recipes[R].notes.keys().collect::<Vec<_>>(), vec!["inbox/kept.md"]);
        assert!(!l.recipes.contains_key("empty-after"));
    }

    #[test]
    fn the_ledger_round_trips_and_bad_files_load_empty() {
        let dir = std::env::temp_dir().join(format!(
            "prodigy-ledger-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let file = ledger_path(&dir.join("recipe-ledger"), "0123456789abcdef");
        assert_eq!(file, dir.join("recipe-ledger").join("0123456789abcdef.json"));
        assert_eq!(load(&file).unwrap(), Ledger::default(), "missing file");

        let mut l = Ledger::default();
        l.note_changed(R, "inbox/pending.md", T);
        l.note_changed(R, "Daily/done.md", T);
        l.run_started(R, "Daily/done.md", T + 40);
        l.run_ok(R, "Daily/done.md", "9f3c2a7710b4d5e1");
        l.note_changed(R, "inbox/held.md", T);
        l.recipes.get_mut(R).unwrap().notes.get_mut("inbox/held.md").unwrap().held = true;
        l.run_failed(R, "inbox/pending.md", T + 50, true);
        save(&file, &l).unwrap();
        assert!(!file.with_extension("json.tmp").exists(), "no temp file left behind");

        let back = load(&file).unwrap();
        assert_eq!(back.runs, vec![T + 40]);
        assert_eq!(back.recipes[R].notes, l.recipes[R].notes);
        // Backoff and the key gate are not written down.
        assert_eq!(back.recipes[R].fails, 0);
        assert_eq!(back.recipes[R].blocked_until, 0);
        assert!(!back.recipes[R].no_key);
        assert_eq!(back.snapshot(), l.snapshot(), "only persisted fields are in a snapshot");

        let raw = std::fs::read_to_string(&file).unwrap();
        assert!(!raw.contains("held\":false") && !raw.contains("ran_at\":0"), "defaults are omitted: {raw}");

        std::fs::write(&file, "{ not json").unwrap();
        assert_eq!(load(&file).unwrap(), Ledger::default(), "corrupt file");
        std::fs::write(&file, r#"{"version":2,"runs":[1],"recipes":{}}"#).unwrap();
        assert_eq!(load(&file).unwrap(), Ledger::default(), "other format version");
        // A ledger that is there but cannot be read is an error, not an empty
        // ledger that would then be saved over it.
        let unreadable = dir.join("recipe-ledger").join("a-folder.json");
        std::fs::create_dir_all(&unreadable).unwrap();
        assert!(load(&unreadable).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
