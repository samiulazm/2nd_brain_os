//! The `on-change` trigger: the part that touches the app.
//!
//! Three small pieces around the decisions in `on_change.rs`:
//!
//!   1. [`note_changed`], called by the workspace file watcher for every
//!      Markdown file it has just re-indexed. It does nothing but drop the
//!      path into a set. No I/O, no async, no model call.
//!   2. A loop that wakes every [`TICK_SECS`], moves those paths into the
//!      vault's ledger, and asks the ledger for the one note that is due.
//!   3. For that note: read it, hash it, and start a run only if the content
//!      differs from what the recipe last processed. The run is awaited, so
//!      on-change never overlaps itself, and only a run that ends with
//!      status `ok` records the content as processed.
//!
//! The loop is the only writer of the ledger, so it needs no lock.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use once_cell::sync::Lazy;
use tauri::{AppHandle, Emitter, Manager};

use super::agent_zone::{content_hash, vault_relative};
use super::on_change::{self, Candidate, Ledger, Verdict};
use super::recipe_runner::{self, RecipesState};
use super::recipes::{self, Recipe, TriggerCtx, TriggerKind};

/// How often the loop looks. Short enough that a capture is picked up within
/// seconds; when idle a pass is one lock and a few comparisons.
const TICK_SECS: u64 = 5;

/// False until the loop is running. Until then the watcher's reports are
/// dropped instead of piling up in a set nobody empties.
static ENABLED: AtomicBool = AtomicBool::new(false);

/// Notes the watcher has reported since the last pass, as absolute paths.
static DIRTY: Lazy<Mutex<HashSet<PathBuf>>> = Lazy::new(|| Mutex::new(HashSet::new()));

/// Called from the workspace watcher's flush thread for each Markdown file
/// that was created or modified. Cheap by design: it runs on the thread
/// that keeps the note index fresh.
pub fn note_changed(abs: &Path) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    if let Ok(mut dirty) = DIRTY.lock() {
        dirty.insert(abs.to_path_buf());
    }
}

fn drain_dirty() -> Vec<PathBuf> {
    DIRTY
        .lock()
        .map(|mut dirty| dirty.drain().collect())
        .unwrap_or_default()
}

/// The ledger currently in memory, and the vault and file it belongs to.
struct Loaded {
    vault: PathBuf,
    file: PathBuf,
    ledger: Ledger,
    /// What the file on disk holds, as far as we know. A save that failed
    /// leaves this behind the ledger, so the next pass tries again.
    saved: String,
}

/// Start the loop. Called once, from the same place the scheduler starts, so
/// it runs exactly where recipes run.
pub fn spawn_loop(app: AppHandle) {
    // The ledger lives with the app, never in the vault. If that folder
    // cannot be resolved the feature stays off rather than fall back to
    // writing state into the user's notes.
    let dir = match super::portable::app_data_dir(app.path()) {
        Ok(dir) => dir.join("recipe-ledger"),
        Err(e) => {
            eprintln!("on-change: no app data folder ({e}); the trigger is off");
            return;
        }
    };
    ENABLED.store(true, Ordering::SeqCst);
    tauri::async_runtime::spawn(async move {
        let mut loaded: Option<Loaded> = None;
        loop {
            // A scan the user is watching should not idle five seconds
            // between two notes.
            let pause = if scan_in_a_hurry() {
                Duration::from_millis(400)
            } else {
                Duration::from_secs(TICK_SECS)
            };
            tokio::time::sleep(pause).await;
            tick(&app, &dir, &mut loaded).await;
        }
    });
}

fn matches(recipe: &Recipe, rel: &str) -> bool {
    recipe.compiled_match().is_some_and(|m| m.is_match(rel))
}

async fn tick(app: &AppHandle, dir: &Path, loaded: &mut Option<Loaded>) {
    // The vault and recipe list the scheduler keeps fresh.
    let (vault, all_recipes) = {
        let state = app.state::<RecipesState>();
        let vault = state.workspace.lock().unwrap().clone();
        let recipes = state.recipes.lock().unwrap().clone();
        (vault, recipes)
    };
    let Some(vault) = vault else {
        drain_dirty();
        return;
    };
    let mut on_change_recipes: Vec<Recipe> = Vec::new();
    for recipe in all_recipes {
        // The vault and the recipe list are two separate fields, and when
        // the user switches vaults the list is replaced a moment after the
        // vault. A recipe that does not live in this vault is the previous
        // vault's: never run it on this vault's notes.
        let belongs = recipe.path.as_ref().is_some_and(|p| p.starts_with(&vault));
        // Two files with the same slug are treated as one; the first wins.
        if belongs
            && recipe.trigger == TriggerKind::OnChange
            && !on_change_recipes.iter().any(|r| r.slug == recipe.slug)
        {
            on_change_recipes.push(recipe);
        }
    }
    if on_change_recipes.is_empty() {
        // Nobody is listening. Do not let reports pile up.
        drain_dirty();
        return;
    }

    // First pass for this vault, or the user switched vaults.
    if loaded.as_ref().is_none_or(|l| l.vault != vault) {
        let file = on_change::ledger_path(dir, &recipes::workspace_key(&vault));
        let mut ledger = match on_change::load(&file) {
            Ok(ledger) => ledger,
            Err(e) => {
                // There, but not readable just now. Try again on the next
                // pass; the watcher's reports wait in the set meanwhile.
                eprintln!("on-change: {e}");
                *loaded = None;
                return;
            }
        };
        let saved = ledger.snapshot();
        ledger.prune(|rel| vault.join(rel).is_file());
        *loaded = Some(Loaded {
            vault: vault.clone(),
            file,
            ledger,
            saved,
        });
    }
    let Some(current) = loaded.as_mut() else {
        return;
    };
    let now = chrono::Utc::now().timestamp();
    current.ledger.clamp_to(now);
    handle_scan_requests(app, current, &on_change_recipes, now).await;

    // Intake. A path outside this vault (reported just before a vault
    // switch) is dropped. The time recorded is now, not when the event
    // happened, so changes that piled up during a long run start their
    // settle time fresh.
    // Read once a tick: the folder list may have changed.
    let guard = brain_core::privacy::Guard::new(&vault);
    for abs in drain_dirty() {
        let Ok(rel) = vault_relative(&vault, &abs.to_string_lossy()) else {
            continue;
        };
        if !on_change::is_candidate(&rel) {
            continue;
        }
        // A private note never enters the ledger: no agent runs on it.
        if !guard.allows(&abs) {
            continue;
        }
        for recipe in &on_change_recipes {
            if matches(recipe, &rel) {
                current.ledger.note_changed(&recipe.slug, &rel, now);
            }
        }
    }

    let held = current.ledger.hold_storms(now);
    if held > 0 {
        eprintln!(
            "on-change: {held} notes changed together and were held, not run; \
             each will be picked up when it next changes"
        );
    }

    // Recipes parked for a missing key: look for one again.
    for slug in current.ledger.key_waiting(now) {
        match on_change_recipes.iter().find(|r| r.slug == slug) {
            Some(recipe) if recipe_runner::key_missing(recipe) => {
                current.ledger.key_still_missing(&slug, now)
            }
            Some(_) => current.ledger.key_found(&slug),
            None => {}
        }
    }

    // While any recipe run is active or queued, look at nothing. The slot in
    // `running` is taken before a run waits its turn, so non-empty means
    // "busy" for every kind of run.
    let busy = {
        let state = app.state::<RecipesState>();
        let running = state.running.lock().unwrap();
        !running.is_empty()
    };

    let live: Vec<String> = on_change_recipes.iter().map(|r| r.slug.clone()).collect();
    let next = if busy { None } else { current.ledger.next_due(now, &live) };
    if let Some((slug, rel)) = next {
        let recipe = on_change_recipes.iter().find(|r| r.slug == slug).cloned();
        let abs = vault.join(&rel);
        // Checked again here, not only at intake: the recipe may have been
        // edited since, and the note may have been deleted or moved.
        let scanned = current.ledger.is_scan(&slug, &rel);
        let still_wanted = recipe
            .as_ref()
            .is_some_and(|r| on_change::is_candidate(&rel) && (scanned || matches(r, &rel)))
            && abs.is_file();
        match recipe {
            // Made private since it was queued: drop it, and record nothing
            // about its content.
            Some(_) if still_wanted && !guard.allows(&abs) => current.ledger.forget(&slug, &rel),
            Some(recipe) if still_wanted => match std::fs::read(&abs) {
                // Locked or half-written. Look again after the settle time.
                Err(_) => current.ledger.defer(&slug, &rel, now),
                Ok(bytes) => {
                    let hash = content_hash(&bytes);
                    let verdict = current.ledger.decide(&slug, &rel, &bytes, &hash);
                    if verdict == Verdict::TooLarge {
                        eprintln!(
                            "on-change: {rel} is {} bytes, over the {} limit; not sent to a model",
                            bytes.len(),
                            on_change::MAX_NOTE_BYTES
                        );
                    }
                    if verdict != Verdict::Run {
                        // Blank, too large, or exactly what this recipe
                        // already processed: no model call.
                        current.ledger.mark_seen(&slug, &rel, &hash);
                    } else {
                        current.ledger.run_started(&slug, &rel, now);
                        // Saved before the run, so a crash mid-run still
                        // counts against the ceilings.
                        save(current);
                        if scanned {
                            set_scan_status(app, |s| s.current = Some(rel.clone()));
                        }
                        let ctx = TriggerCtx {
                            workspace: vault.clone(),
                            trigger_path: Some(rel.clone()),
                            ..Default::default()
                        };
                        let outcome = recipe_runner::run_recipe(app, &vault, &recipe, ctx).await;
                        let ended = chrono::Utc::now().timestamp();
                        // An `Err` here means the run never started (no
                        // status). Only status "ok" marks the content as
                        // processed; anything else leaves the note pending.
                        let status = outcome.as_ref().ok().map(|run| run.status.as_str());
                        let no_key = status != Some("ok") && recipe_runner::key_missing(&recipe);
                        current
                            .ledger
                            .run_ended(&slug, &rel, &hash, status, no_key, ended);
                        if scanned {
                            let filed = outcome
                                .as_ref()
                                .ok()
                                .map(|run| filed_by(&vault, &run.run_id))
                                .unwrap_or(0);
                            let failed = status != Some("ok");
                            set_scan_status(app, |s| {
                                s.filed += filed;
                                s.failed += usize::from(failed);
                                s.current = None;
                            });
                            refresh_scan_status(app, current, &on_change_recipes, ended, false);
                        }
                        // Applied to the ledger that was loaded when the run
                        // started and saved before the next pass looks at
                        // the vault again, so a vault switch during the run
                        // cannot put the result in the wrong ledger.
                        save(current);
                        return;
                    }
                }
            },
            _ => current.ledger.forget(&slug, &rel),
        }
    }

    refresh_scan_status(app, current, &on_change_recipes, now, busy);
    save_if_changed(current);
}

/// Write the ledger out. On failure the error is logged and `saved` is left
/// as it was, so [`save_if_changed`] tries again on the next pass.
fn save(current: &mut Loaded) {
    let snapshot = current.ledger.snapshot();
    match on_change::save(&current.file, &current.ledger) {
        Ok(()) => current.saved = snapshot,
        Err(e) => eprintln!("on-change: could not save the ledger: {e}"),
    }
}

fn save_if_changed(current: &mut Loaded) {
    if current.ledger.snapshot() != current.saved {
        save(current);
    }
}

// ---------------------------------------------------------------------------
// The vault scan (see on_change.rs for what a scan is and is not)
// ---------------------------------------------------------------------------
//
// The scan's commands do not touch the ledger. They leave a request, and the
// loop above, which is the ledger's only writer, acts on it on its next pass
// and reports progress in `SCAN_STATUS`.

enum ScanRequest {
    Start { vault: PathBuf, limit: usize },
    Stop,
}

static SCAN_REQUESTS: Lazy<Mutex<Vec<ScanRequest>>> = Lazy::new(|| Mutex::new(Vec::new()));

/// Where a scan stands, for the Home screen.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct ScanStatus {
    /// `idle`, `starting`, `running`, `done` or `stopped`.
    pub state: String,
    /// Notes this scan set out to look at.
    pub total: usize,
    /// Notes dealt with so far.
    pub done: usize,
    /// Runs that did not end well; those notes stay queued and are retried.
    pub failed: usize,
    /// Commitments and opportunities filed by this scan's runs.
    pub filed: usize,
    /// The note being read now.
    pub current: Option<String>,
    /// Why nothing is happening, when the scan has to wait.
    pub waiting: Option<String>,
}

static SCAN_STATUS: Lazy<Mutex<ScanStatus>> = Lazy::new(|| {
    Mutex::new(ScanStatus {
        state: "idle".to_string(),
        ..Default::default()
    })
});

fn scan_status_now() -> ScanStatus {
    SCAN_STATUS.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

fn set_scan_status(app: &AppHandle, update: impl FnOnce(&mut ScanStatus)) {
    let snapshot = {
        let mut status = SCAN_STATUS.lock().unwrap_or_else(|p| p.into_inner());
        let before = status.clone();
        update(&mut status);
        if *status == before {
            return;
        }
        status.clone()
    };
    let _ = app.emit("solomd://scan-progress", &snapshot);
}

/// True while the loop should come back quickly instead of after a full tick.
fn scan_in_a_hurry() -> bool {
    let status = scan_status_now();
    matches!(status.state.as_str(), "starting" | "running") && status.waiting.is_none()
}

/// Every note a scan could look at: Markdown outside `brain/` and
/// dot-folders, with its size and age. Private notes are not among them.
/// Reads no more of a file than its front matter.
fn scan_candidates(vault: &Path) -> Vec<Candidate> {
    let guard = brain_core::privacy::Guard::new(vault);
    walkdir::WalkDir::new(vault)
        .max_depth(16)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let name = e.file_name().to_string_lossy();
            !(name.starts_with('.')
                || name == "node_modules"
                || (e.depth() == 1 && name.eq_ignore_ascii_case("brain")))
        })
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| {
            let rel = vault_relative(vault, &e.path().to_string_lossy()).ok()?;
            if !on_change::is_candidate(&rel) || !guard.allows(e.path()) {
                return None;
            }
            let meta = e.metadata().ok()?;
            // A page that is only links or headings has nothing to find.
            // (Large notes are kept: the plan reports them as too large.)
            if meta.len() < 256 * 1024 {
                if let Ok(text) = std::fs::read_to_string(e.path()) {
                    if !on_change::has_prose(&text) {
                        return None;
                    }
                }
            }
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            Some(Candidate {
                rel,
                mtime,
                bytes: meta.len(),
            })
        })
        .take(50_000)
        .collect()
}

/// The on-change recipes of a vault, one per slug.
fn on_change_recipes_of(vault: &Path) -> Vec<Recipe> {
    let (all, _errors) = recipes::load_recipes(vault);
    let mut out: Vec<Recipe> = Vec::new();
    for recipe in all {
        if recipe.trigger == TriggerKind::OnChange && !out.iter().any(|r| r.slug == recipe.slug) {
            out.push(recipe);
        }
    }
    out
}

/// What a scan would cover and roughly cost, shown before anything is sent.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ScanPlanView {
    /// False when the vault has no recipe that reads changed notes: there is
    /// nothing to scan with until the commitment catcher is installed.
    pub has_recipe: bool,
    pub not_yet: usize,
    /// Runs this scan would start.
    pub runs: usize,
    pub already_done: usize,
    pub too_large: usize,
    pub est_tokens_in: u64,
    pub est_tokens_out: u64,
    /// 0 when the price of the model is not known.
    pub est_cost_usd: f64,
    pub provider: String,
    pub model: String,
    pub key_missing: bool,
}

#[tauri::command]
pub async fn scan_plan(app: AppHandle, workspace: String, limit: usize) -> Result<ScanPlanView, String> {
    let dir = super::portable::app_data_dir(app.path())
        .map_err(|e| e.to_string())?
        .join("recipe-ledger");
    tauri::async_runtime::spawn_blocking(move || {
        let vault = PathBuf::from(&workspace);
        let found = on_change_recipes_of(&vault);
        let mut view = ScanPlanView {
            has_recipe: !found.is_empty(),
            ..Default::default()
        };
        if found.is_empty() {
            return view;
        }
        let ledger = on_change::load(&on_change::ledger_path(&dir, &recipes::workspace_key(&vault)))
            .unwrap_or_default();
        let candidates = scan_candidates(&vault);
        for recipe in &found {
            let plan = ledger.plan_scan(&recipe.slug, candidates.clone(), limit);
            let (provider, model) = recipe_runner::model_for(recipe);
            view.est_cost_usd += super::pricing::estimate_cost_usd(
                &provider,
                &model,
                plan.est_tokens_in,
                plan.est_tokens_out,
            );
            view.not_yet = view.not_yet.max(plan.not_yet);
            view.already_done = view.already_done.max(plan.already_done);
            view.too_large = view.too_large.max(plan.too_large);
            view.runs += plan.chosen.len();
            view.est_tokens_in += plan.est_tokens_in;
            view.est_tokens_out += plan.est_tokens_out;
            view.key_missing |= recipe_runner::key_missing(recipe);
            view.provider = provider;
            view.model = model;
        }
        view
    })
    .await
    .map_err(|e| format!("scan_plan join: {e}"))
}

/// Ask for a scan of the newest `limit` notes not looked at yet. The loop
/// picks it up within a few seconds.
#[tauri::command]
pub fn scan_start(app: AppHandle, workspace: String, limit: usize) -> ScanStatus {
    if let Ok(mut requests) = SCAN_REQUESTS.lock() {
        requests.push(ScanRequest::Start {
            vault: PathBuf::from(workspace),
            limit,
        });
    }
    set_scan_status(&app, |s| {
        *s = ScanStatus {
            state: "starting".to_string(),
            ..Default::default()
        };
    });
    scan_status_now()
}

#[tauri::command]
pub fn scan_stop() -> ScanStatus {
    if let Ok(mut requests) = SCAN_REQUESTS.lock() {
        requests.push(ScanRequest::Stop);
    }
    scan_status_now()
}

#[tauri::command]
pub fn scan_status() -> ScanStatus {
    scan_status_now()
}

/// Act on what the user asked for since the last pass.
async fn handle_scan_requests(app: &AppHandle, current: &mut Loaded, recipes: &[Recipe], now: i64) {
    let requests: Vec<ScanRequest> = SCAN_REQUESTS
        .lock()
        .map(|mut r| r.drain(..).collect())
        .unwrap_or_default();
    for request in requests {
        match request {
            ScanRequest::Start { vault, limit } if vault == current.vault => {
                let root = current.vault.clone();
                let found = tauri::async_runtime::spawn_blocking(move || scan_candidates(&root))
                    .await
                    .unwrap_or_default();
                let mut queued = 0;
                for recipe in recipes {
                    let plan = current.ledger.plan_scan(&recipe.slug, found.clone(), limit);
                    queued += current.ledger.enqueue_scan(&recipe.slug, &plan.chosen, now);
                }
                set_scan_status(app, |s| {
                    *s = ScanStatus {
                        state: if queued > 0 { "running" } else { "done" }.to_string(),
                        total: queued,
                        ..Default::default()
                    };
                });
            }
            // Asked for another vault than the one that is open now.
            ScanRequest::Start { .. } => set_scan_status(app, |s| s.state = "idle".to_string()),
            ScanRequest::Stop => {
                current.ledger.cancel_scan();
                set_scan_status(app, |s| {
                    s.state = "stopped".to_string();
                    s.current = None;
                    s.waiting = None;
                });
            }
        }
    }
    // A scan that was under way when the app was closed carries on.
    let remaining = current.ledger.scan_remaining();
    if remaining > 0 && scan_status_now().state == "idle" {
        set_scan_status(app, |s| {
            *s = ScanStatus {
                state: "running".to_string(),
                total: remaining,
                ..Default::default()
            };
        });
    }
}

/// Bring the status in line with the ledger after a pass.
fn refresh_scan_status(app: &AppHandle, current: &Loaded, recipes: &[Recipe], now: i64, busy: bool) {
    if scan_status_now().state != "running" {
        return;
    }
    let remaining = current.ledger.scan_remaining();
    // Why is nothing running, if nothing is?
    let waiting = if remaining == 0 || busy {
        None
    } else {
        recipes.iter().find_map(|r| {
            let state = current.ledger.recipes.get(&r.slug)?;
            if state.no_key {
                Some("No model key is set. Add one in AI settings and the scan carries on.".to_string())
            } else if state.blocked_until > now {
                Some("The last run did not succeed. The scan tries again shortly.".to_string())
            } else {
                None
            }
        })
    };
    set_scan_status(app, |s| {
        s.done = s.total.saturating_sub(remaining);
        s.waiting = waiting;
        if remaining == 0 {
            s.state = "done".to_string();
            s.current = None;
        }
    });
}

/// How many memory notes a run filed, from its journal.
fn filed_by(vault: &Path, run_id: &str) -> usize {
    let run_dir = vault.join(".solomd").join("agent-runs").join(run_id);
    super::agent_zone::read_journal(&run_dir)
        .map(|entries| {
            entries
                .iter()
                .filter(|e| e.action == "created" && e.tool.starts_with("create_"))
                .count()
        })
        .unwrap_or(0)
}
