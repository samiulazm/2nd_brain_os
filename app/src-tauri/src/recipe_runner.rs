//! v4.0 Pillar 2 — recipe runner + trigger dispatcher.
//!
//! Responsibilities:
//!   1. Loading recipes for the active workspace and watching
//!      `.solomd/agents/` for changes (`State::reload`).
//!   2. Hooking save / commit / cron / manual triggers and dispatching to
//!      `run_recipe`.
//!   3. Driving one recipe: mint a run id, create the AutoGit branch,
//!      check it out, hand off to the canonical `ai_chat` tool-call loop
//!      in `ai_proxy.rs`, then commit any working-tree changes onto the
//!      agent branch and restore HEAD to main.
//!
//! ## Integration with `ai_proxy::ai_chat`
//!
//! The chat machinery lives in `ai_proxy`: `run_chat_anthropic_loop`,
//! `run_chat_openai_loop`, and `run_chat_ollama` each own a multi-turn
//! tool-call loop that emits the same `solomd://ai-*` events the panel
//! listens for and writes the same `trace.jsonl`/`run.md` artifacts the
//! recipes UI consumes. We pass our own `RunHandle` into the loop so
//! every model_call / tool_call / tool_result lands in the recipe's run
//! directory, and we mint a `request-id` namespaced as `recipe-<run-id>`
//! so the panel's listeners ignore our chunks.
//!
//! Recipes enforce a per-run write cap via the registry exposed by
//! `agent_tools::install_recipe_write_cap`; the chat loop's calls into
//! `dispatch_tool` consult that registry on every `write_note` /
//! `append_to_note` invocation and refuse cleanly once the recipe has
//! used its allotment.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use git2::{BranchType, Repository, ResetType, StatusOptions};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};

use super::agent_run::{self, RecipeMeta, RunHandle, RunMeta, RunStatus, TokenCounts};
use super::agent_tools;
use super::agent_zone;
use super::ai_proxy::{
    self, resolve_provider, run_chat_anthropic_loop, run_chat_openai_loop,
    ChatMessage, ChatRequest,
};
use super::recipes::{
    self, Recipe, TriggerCtx, TriggerKind, WriteMode, WRITE_CAP_MAX,
};

// ---------------------------------------------------------------------------
// Run-id validation — Tauri commands that accept a `run_id` join it onto
// a path (`.solomd/agent-runs/<run_id>/...`) and so MUST refuse anything
// that could escape the run directory. The REST API in `rest_api.rs` does
// the same check for the same reason; we keep the rules consistent.
// ---------------------------------------------------------------------------

/// Accept only run ids matching `YYYYMMDD-HHMMSS-<6 hex>` (the canonical
/// shape minted by `recipes::mint_run_id`). Rejects empty input, any path
/// separator, `..`, and anything outside the alphabet `[0-9a-f-]`.
///
/// Public so the integration test in `tests/recipes_e2e_test.rs` can
/// exercise it without a Tauri runtime.
pub fn validate_run_id(run_id: &str) -> Result<&str, String> {
    if run_id.is_empty() {
        return Err("bad run id: empty".to_string());
    }
    // Cheap substring guards first — same as rest_api.rs uses.
    if run_id.contains('/') || run_id.contains('\\') || run_id.contains("..") {
        return Err("bad run id: path traversal".to_string());
    }
    // Canonical shape: 8 digits "-" 6 digits "-" 6 hex (lowercase).
    let bytes = run_id.as_bytes();
    if bytes.len() != 8 + 1 + 6 + 1 + 6 {
        return Err("bad run id: wrong length".to_string());
    }
    if bytes[8] != b'-' || bytes[15] != b'-' {
        return Err("bad run id: missing separators".to_string());
    }
    for (i, b) in bytes.iter().enumerate() {
        let ok = match i {
            0..=7 | 9..=14 => b.is_ascii_digit(),
            16..=21 => b.is_ascii_digit() || (b'a'..=b'f').contains(b),
            _ => *b == b'-',
        };
        if !ok {
            return Err("bad run id: invalid character".to_string());
        }
    }
    Ok(run_id)
}

// ---------------------------------------------------------------------------
// Shared state — one instance per app.
// ---------------------------------------------------------------------------

/// Per-workspace runtime state. Tracks the loaded recipes, the in-flight
/// runs (for the cooldown rule in C4.3), and a baseline of file→tags
/// observed at last save (used by the on-tag-add trigger).
#[derive(Default)]
pub struct RecipesState {
    pub workspace: Mutex<Option<PathBuf>>,
    pub recipes: Mutex<Vec<Recipe>>,
    pub recipe_errors: Mutex<Vec<String>>,
    /// recipe slug → run_id of the currently executing run. Used to drop
    /// overlapping triggers (C4.3 cooldown).
    pub running: Mutex<HashMap<String, String>>,
    /// abs path → tags last observed. Populated lazily by the on-save
    /// hook so the on-tag-add trigger can compute "newly added" without
    /// a second read.
    pub last_tags: Mutex<HashMap<String, Vec<String>>>,
    /// Cron loop's wakeup channel. Set to true by `reload` to nudge the
    /// loop into recomputing the next-fire time. Currently unused — the
    /// loop polls every 60s — but reserved for future signalling so the
    /// field shows up in the public state shape.
    #[allow(dead_code)]
    pub cron_kick: Mutex<bool>,
}

impl RecipesState {
    pub fn new() -> Self {
        Self::default()
    }
}

// ---------------------------------------------------------------------------
// Tauri commands — recipes_list / recipes_save / recipes_delete / etc.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct RecipeSummary {
    pub name: String,
    pub slug: String,
    pub path: String,
    pub trigger: String,
    pub schedule: Option<String>,
    pub match_glob: Option<String>,
    pub tag: Option<String>,
    pub allow_write: bool,
    pub write_cap: u32,
    pub provider: String,
    pub model: String,
    /// Last run status string for display. None when no run yet.
    pub last_run_status: Option<String>,
    pub last_run_id: Option<String>,
    pub last_run_started_at: Option<i64>,
    /// When a schedule recipe will next fire (unix seconds), with the cron
    /// expression read in local time. None for other triggers.
    pub next_run_at: Option<i64>,
}

fn summarise(recipe: &Recipe, last: Option<&RunMeta>) -> RecipeSummary {
    RecipeSummary {
        name: recipe.name.clone(),
        slug: recipe.slug.clone(),
        path: recipe
            .path
            .as_ref()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default(),
        trigger: recipe.trigger.as_str().to_string(),
        schedule: recipe.schedule.clone(),
        match_glob: recipe.match_glob.clone(),
        tag: recipe.tag.clone(),
        allow_write: recipe.allow_write,
        write_cap: recipe.write_cap,
        provider: recipe.provider.clone(),
        model: recipe.model.clone(),
        last_run_status: last.map(|m| m.status.clone()),
        last_run_id: last.map(|m| m.run_id.clone()),
        last_run_started_at: last.map(|m| m.started_at),
        next_run_at: recipe.next_fire_after(Utc::now()).map(|t| t.timestamp()),
    }
}

#[tauri::command]
pub async fn recipes_list(
    app: AppHandle,
    workspace: String,
) -> Result<Vec<RecipeSummary>, String> {
    let state = app.state::<RecipesState>();
    let ws_path = PathBuf::from(&workspace);
    let (recipes, errors) = recipes::load_recipes(&ws_path);
    *state.recipe_errors.lock().unwrap() = errors;
    *state.workspace.lock().unwrap() = Some(ws_path.clone());
    let runs = agent_run::list_runs(&ws_path);
    let last_per_recipe: HashMap<String, &RunMeta> = {
        let mut m: HashMap<String, &RunMeta> = HashMap::new();
        for r in &runs {
            if let Some(rec) = &r.recipe {
                m.entry(rec.name.clone()).or_insert(r);
            }
        }
        m
    };
    let summaries: Vec<RecipeSummary> = recipes
        .iter()
        .map(|r| summarise(r, last_per_recipe.get(&r.name).copied()))
        .collect();
    *state.recipes.lock().unwrap() = recipes;
    Ok(summaries)
}

#[tauri::command]
pub async fn recipes_get(workspace: String, slug: String) -> Result<String, String> {
    let dir = recipes::agents_dir(Path::new(&workspace));
    for ext in ["yml", "yaml"] {
        let p = dir.join(format!("{slug}.{ext}"));
        if p.exists() {
            return std::fs::read_to_string(&p).map_err(|e| format!("read: {e}"))
        }
    }
    Err(format!("recipe not found: {slug}"))
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveRecipeRequest {
    pub workspace: String,
    /// Raw YAML — written verbatim. The parser still validates it.
    pub yaml: String,
    /// Optional override: when not provided, slug is derived from
    /// `name:` inside the YAML.
    #[serde(default)]
    pub slug: Option<String>,
}

#[tauri::command]
pub async fn recipes_save(req: SaveRecipeRequest) -> Result<String, String> {
    let recipe = recipes::parse_recipe(&req.yaml, None)?;
    let dir = recipes::agents_dir(Path::new(&req.workspace));
    std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir: {e}"))?;
    let slug = req.slug.unwrap_or(recipe.slug);
    let path = dir.join(format!("{slug}.yml"));
    std::fs::write(&path, &req.yaml).map_err(|e| format!("write: {e}"))?;
    Ok(path.to_string_lossy().to_string())
}

#[tauri::command]
pub async fn recipes_delete(workspace: String, slug: String) -> Result<(), String> {
    recipes::delete_recipe(Path::new(&workspace), &slug)
}

// ---------------------------------------------------------------------------
// Manual run-now
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn recipes_run_now(
    app: AppHandle,
    workspace: String,
    slug: String,
) -> Result<String, String> {
    let ws = PathBuf::from(&workspace);
    let (recipes, _errs) = recipes::load_recipes(&ws);
    let recipe = recipes
        .into_iter()
        .find(|r| r.slug == slug)
        .ok_or_else(|| format!("recipe not found: {slug}"))?;
    let ctx = TriggerCtx {
        workspace: ws.clone(),
        ..Default::default()
    };
    let result = run_recipe(&app, &ws, &recipe, ctx).await?;
    Ok(result.run_id)
}

// ---------------------------------------------------------------------------
// Pending-run accept / reject
// ---------------------------------------------------------------------------

/// List recipe runs whose status is `ok` and `accepted == None` — these
/// are the pending-review entries pinned to the top of the Recipes panel.
/// Panel chat runs (kind == "panel") never need accept/reject because they
/// don't write to an AutoGit branch — they're filtered out here.
#[tauri::command]
pub async fn recipes_pending_runs(workspace: String) -> Result<Vec<RunMeta>, String> {
    let runs = agent_run::list_runs(Path::new(&workspace));
    Ok(runs
        .into_iter()
        .filter(|r| r.kind == "recipe" && r.status == "ok" && r.accepted.is_none())
        .collect())
}

/// History tab in the Recipes panel — only shows recipe runs (panel chats
/// have their own listing under AI settings).
#[tauri::command]
pub async fn recipes_history(workspace: String) -> Result<Vec<RunMeta>, String> {
    Ok(agent_run::list_runs(Path::new(&workspace))
        .into_iter()
        .filter(|r| r.kind == "recipe")
        .collect())
}

#[tauri::command]
pub async fn recipes_read_trace(workspace: String, run_id: String) -> Result<String, String> {
    validate_run_id(&run_id)?;
    agent_run::read_trace(Path::new(&workspace), &run_id)
}

#[tauri::command]
pub async fn recipes_read_run_md(workspace: String, run_id: String) -> Result<String, String> {
    validate_run_id(&run_id)?;
    agent_run::read_run_md(Path::new(&workspace), &run_id)
}

/// Diff between the agent branch and `main`. Returns the unified diff
/// text — the UI renders it in a `<pre>` block. Implementation re-uses
/// libgit2 directly rather than shelling out to `git diff`.
#[tauri::command]
pub async fn recipes_run_diff(workspace: String, run_id: String) -> Result<String, String> {
    validate_run_id(&run_id)?;
    let ws = PathBuf::from(&workspace);
    let meta = agent_run::read_run_meta(&ws, &run_id)?;
    let recipe = meta
        .recipe
        .as_ref()
        .ok_or_else(|| "run is not a recipe run".to_string())?;
    let branch = recipe.branch.clone();
    tauri::async_runtime::spawn_blocking(move || diff_branch_against_main(&ws, &branch))
        .await
        .map_err(|e| format!("join: {e}"))?
}

fn diff_branch_against_main(workspace: &Path, branch: &str) -> Result<String, String> {
    let repo = Repository::open(workspace).map_err(|e| format!("git open: {e}"))?;
    let main_ref = match repo.find_branch("main", BranchType::Local) {
        Ok(b) => b.into_reference(),
        Err(_) => repo
            .find_branch("master", BranchType::Local)
            .map_err(|e| format!("no main/master branch: {e}"))?
            .into_reference(),
    };
    let main_commit = main_ref
        .peel_to_commit()
        .map_err(|e| format!("peel main: {e}"))?;
    let main_tree = main_commit.tree().map_err(|e| format!("main tree: {e}"))?;

    let agent_ref = repo
        .find_branch(branch, BranchType::Local)
        .map_err(|e| format!("agent branch not found: {e}"))?
        .into_reference();
    let agent_commit = agent_ref
        .peel_to_commit()
        .map_err(|e| format!("peel agent: {e}"))?;
    let agent_tree = agent_commit.tree().map_err(|e| format!("agent tree: {e}"))?;

    let diff = repo
        .diff_tree_to_tree(Some(&main_tree), Some(&agent_tree), None)
        .map_err(|e| format!("diff: {e}"))?;

    let mut buf = String::new();
    diff.print(git2::DiffFormat::Patch, |_d, _h, line| {
        let origin = line.origin();
        if matches!(origin, '+' | '-' | ' ') {
            buf.push(origin);
        }
        if let Ok(s) = std::str::from_utf8(line.content()) {
            buf.push_str(s);
        }
        true
    })
    .map_err(|e| format!("diff print: {e}"))?;
    Ok(buf)
}

#[tauri::command]
pub async fn recipes_accept_run(
    workspace: String,
    run_id: String,
) -> Result<(), String> {
    validate_run_id(&run_id)?;
    let ws = PathBuf::from(&workspace);
    let mut meta = agent_run::read_run_meta(&ws, &run_id)?;
    let branch = meta
        .recipe
        .as_ref()
        .map(|r| r.branch.clone())
        .ok_or_else(|| "run is not a recipe run".to_string())?;
    tauri::async_runtime::spawn_blocking({
        let ws = ws.clone();
        move || merge_branch_into_main(&ws, &branch)
    })
    .await
    .map_err(|e| format!("join: {e}"))??;
    meta.accepted = Some(true);
    meta.status = "accepted".to_string();
    agent_run::write_run_meta(&ws, &run_id, &meta)?;
    Ok(())
}

#[tauri::command]
pub async fn recipes_reject_run(
    workspace: String,
    run_id: String,
) -> Result<(), String> {
    validate_run_id(&run_id)?;
    let ws = PathBuf::from(&workspace);
    let mut meta = agent_run::read_run_meta(&ws, &run_id)?;
    let branch = meta
        .recipe
        .as_ref()
        .map(|r| r.branch.clone())
        .ok_or_else(|| "run is not a recipe run".to_string())?;
    tauri::async_runtime::spawn_blocking({
        let ws = ws.clone();
        move || delete_branch(&ws, &branch)
    })
    .await
    .map_err(|e| format!("join: {e}"))??;
    meta.accepted = Some(false);
    meta.status = "rejected".to_string();
    agent_run::write_run_meta(&ws, &run_id, &meta)?;
    Ok(())
}

/// Undo a run that wrote directly into the agent zone (`write-mode: zone`):
/// delete the notes it created and put back the ones it changed. Anything
/// edited since the run is left alone and listed in the report, so undoing
/// an agent cannot destroy something the user typed. Runs that worked on a
/// review branch are taken back with Reject instead.
#[tauri::command]
pub async fn recipes_undo_run(
    workspace: String,
    run_id: String,
) -> Result<agent_zone::UndoReport, String> {
    validate_run_id(&run_id)?;
    let ws = PathBuf::from(&workspace);
    let run_dir = ws.join(".solomd").join("agent-runs").join(&run_id);
    let report = tauri::async_runtime::spawn_blocking({
        let ws = ws.clone();
        move || agent_zone::undo(&ws, &run_dir)
    })
    .await
    .map_err(|e| format!("join: {e}"))??;
    if let Ok(mut meta) = agent_run::read_run_meta(&ws, &run_id) {
        meta.accepted = Some(false);
        meta.status = "undone".to_string();
        let _ = agent_run::write_run_meta(&ws, &run_id, &meta);
    }
    Ok(report)
}

fn merge_branch_into_main(workspace: &Path, branch: &str) -> Result<(), String> {
    let repo = Repository::open(workspace).map_err(|e| format!("git open: {e}"))?;
    // Locate target ("main" first, "master" as fallback).
    let main_name = if repo.find_branch("main", BranchType::Local).is_ok() {
        "main"
    } else {
        "master"
    };
    // Fetch the target commits.
    let agent_commit = repo
        .find_branch(branch, BranchType::Local)
        .map_err(|e| format!("agent branch missing: {e}"))?
        .get()
        .peel_to_commit()
        .map_err(|e| format!("peel agent: {e}"))?;
    let main_commit = repo
        .find_branch(main_name, BranchType::Local)
        .map_err(|e| format!("main branch missing: {e}"))?
        .get()
        .peel_to_commit()
        .map_err(|e| format!("peel main: {e}"))?;

    let merge_base = repo
        .merge_base(main_commit.id(), agent_commit.id())
        .map_err(|e| format!("merge_base: {e}"))?;

    if merge_base == agent_commit.id() {
        // Already up-to-date — nothing to do.
        return delete_branch(workspace, branch);
    }
    if merge_base == main_commit.id() {
        // Fast-forward main to agent_commit.
        let mut main_ref = repo
            .find_reference(&format!("refs/heads/{main_name}"))
            .map_err(|e| format!("main ref: {e}"))?;
        main_ref
            .set_target(agent_commit.id(), "agent run accepted")
            .map_err(|e| format!("ff main: {e}"))?;
        // Update the working tree to match main if main is currently
        // checked out. We don't switch HEAD branches here — if the user
        // is on the agent branch we leave them there.
        let head = repo.head().ok();
        let on_main = head
            .as_ref()
            .and_then(|h| h.shorthand())
            .map(|s| s == main_name)
            .unwrap_or(false);
        if on_main {
            repo.reset(agent_commit.as_object(), ResetType::Hard, None)
                .map_err(|e| format!("reset hard: {e}"))?;
        }
        return delete_branch(workspace, branch);
    }
    // Diverged — surface a clear error so the user can resolve manually.
    Err(format!(
        "branch {branch} has diverged from {main_name}; resolve manually with `git merge {branch}`"
    ))
}

fn delete_branch(workspace: &Path, branch: &str) -> Result<(), String> {
    let repo = Repository::open(workspace).map_err(|e| format!("git open: {e}"))?;
    let mut b = repo
        .find_branch(branch, BranchType::Local)
        .map_err(|e| format!("branch lookup: {e}"))?;
    // -D semantics: force-delete even if not merged. Same as
    // `git branch -D` per C4.2 (rejected runs hard-delete).
    b.delete().map_err(|e| format!("delete branch: {e}"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Trigger dispatch
// ---------------------------------------------------------------------------

/// Public entry point used by `commands::write_file` (P2 hooked via
/// `notify_save` — see the wrapper in `commands.rs`).
pub async fn dispatch_on_save(
    app: AppHandle,
    workspace: PathBuf,
    file_abs: String,
    new_tags: Vec<String>,
) {
    let state = app.state::<RecipesState>();
    let recipes = state.recipes.lock().unwrap().clone();
    let rel = relativize(&workspace, &file_abs).unwrap_or(file_abs.clone());
    // Compute newly-added tags by diffing against last_tags.
    let added_tags = {
        let mut last = state.last_tags.lock().unwrap();
        let prev = last.get(&file_abs).cloned().unwrap_or_default();
        last.insert(file_abs.clone(), new_tags.clone());
        recipes::newly_added_tags(&prev, &new_tags)
    };
    for recipe in recipes {
        match recipe.trigger {
            TriggerKind::OnSave => {
                if path_matches(&recipe, &rel) {
                    fire(&app, &workspace, &recipe, save_ctx(&workspace, &rel)).await;
                }
            }
            TriggerKind::OnTagAdd => {
                if let Some(target) = &recipe.tag {
                    if added_tags.iter().any(|t| t == target) {
                        // Honour optional `match:` filter on tag triggers too.
                        if recipe.match_glob.is_some() && !path_matches(&recipe, &rel) {
                            continue;
                        }
                        let mut ctx = save_ctx(&workspace, &rel);
                        ctx.trigger_tag = Some(target.clone());
                        fire(&app, &workspace, &recipe, ctx).await;
                    }
                }
            }
            _ => {}
        }
    }
}

/// Public entry — called by `git_history::git_auto_commit` after a
/// successful AutoGit commit. We don't have an exact list of touched
/// files in the Tauri command surface, so the contract here is
/// approximate: we fire any `on-commit` recipe whose glob matches the
/// (single-file) save path that just happened. Multi-file commits
/// trigger once per recipe, which is fine — recipes are idempotent.
pub async fn dispatch_on_commit(
    app: AppHandle,
    workspace: PathBuf,
    file_abs: Option<String>,
    sha: String,
) {
    let state = app.state::<RecipesState>();
    let recipes = state.recipes.lock().unwrap().clone();
    let rel = file_abs
        .as_ref()
        .and_then(|p| relativize(&workspace, p));
    for recipe in recipes {
        if recipe.trigger != TriggerKind::OnCommit {
            continue;
        }
        // If a glob is set, require a match (and a known file path).
        let allowed = match (&recipe.match_glob, &rel) {
            (Some(_), Some(r)) => path_matches(&recipe, r),
            (Some(_), None) => false,
            (None, _) => true,
        };
        if !allowed {
            continue;
        }
        let mut ctx = TriggerCtx {
            workspace: workspace.clone(),
            trigger_path: rel.clone(),
            trigger_sha: Some(sha.clone()),
            ..Default::default()
        };
        ctx.workspace = workspace.clone();
        fire(&app, &workspace, &recipe, ctx).await;
    }
}

fn save_ctx(workspace: &Path, rel: &str) -> TriggerCtx {
    TriggerCtx {
        workspace: workspace.to_path_buf(),
        trigger_path: Some(rel.to_string()),
        ..Default::default()
    }
}

fn path_matches(recipe: &Recipe, rel: &str) -> bool {
    match recipe.compiled_match() {
        Some(m) => m.is_match(rel),
        None => false,
    }
}

fn relativize(workspace: &Path, file_abs: &str) -> Option<String> {
    let abs = Path::new(file_abs);
    abs.strip_prefix(workspace)
        .ok()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
}

async fn fire(app: &AppHandle, workspace: &Path, recipe: &Recipe, ctx: TriggerCtx) {
    let app_clone = app.clone();
    let ws = workspace.to_path_buf();
    let recipe = recipe.clone();
    // Detach so the trigger source returns immediately.
    tauri::async_runtime::spawn(async move {
        let _ = run_recipe(&app_clone, &ws, &recipe, ctx).await;
    });
}

// ---------------------------------------------------------------------------
// Run lifecycle
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct RunResult {
    pub run_id: String,
    pub branch: String,
    pub status: String,
}

/// RAII guard for the per-recipe cooldown slot in `RecipesState::running`.
/// Any panic between insertion and removal would otherwise leak the slot
/// — that recipe would then be permanently blocked by cooldown until the
/// daemon restarted, with no UI feedback. The guard's `Drop` impl runs on
/// every exit path (including panic unwind) and frees the slot.
struct CooldownGuard<'a> {
    state: &'a RecipesState,
    slug: String,
}

impl Drop for CooldownGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut running) = self.state.running.lock() {
            running.remove(&self.slug);
        }
    }
}

/// Detect any uncommitted changes in the workspace (dirty WIP). We
/// exclude IGNORED paths but include both tracked-modified and untracked.
/// Used at recipe start to refuse running while the user has WIP — the
/// AutoGit branch sandbox would otherwise migrate that WIP onto the agent
/// branch and a force-restore at the end would silently destroy it.
///
/// Public so the integration test in `tests/recipes_e2e_test.rs` can
/// exercise the dirty-detection logic without a Tauri runtime.
pub fn workspace_has_dirty_changes(workspace: &Path) -> Result<bool, String> {
    let repo = Repository::open(workspace).map_err(|e| format!("git open: {e}"))?;
    let mut opts = StatusOptions::new();
    opts.include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_ignored(false);
    let statuses = repo
        .statuses(Some(&mut opts))
        .map_err(|e| format!("git statuses: {e}"))?;
    for entry in statuses.iter() {
        let st = entry.status();
        if !st.is_empty() && !st.contains(git2::Status::IGNORED) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// One recipe run at a time, whatever its mode.
///
/// A run on a review branch checks that branch out in the user's working
/// tree and force-switches back at the end. Anything another run writes in
/// between is swept onto that branch and then vanishes from the working
/// tree. The per-recipe cooldown only stops a recipe overlapping with
/// itself, so two different recipes triggered by the same save could do
/// exactly this. Runs now queue here instead.
static RUN_GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Drive a single recipe end-to-end:
///   1. cooldown check
///   2. mint run id + create AutoGit branch
///   3. `RunHandle::create` writes meta.json + run.md header
///   4. resolve prompt + emit `prompt` step
///   5. hand off to `ai_proxy`'s tool-call loop with the recipe's
///      provider / model / tools / write-cap installed, pre-checking out
///      the agent branch so writes land in its working tree
///   6. sweep working-tree changes into a single commit on the agent
///      branch and emit `git_commit` trace step
///   7. restore HEAD to main and finalize meta.json
pub async fn run_recipe(
    app: &AppHandle,
    workspace: &Path,
    recipe: &Recipe,
    mut ctx: TriggerCtx,
) -> Result<RunResult, String> {
    let state = app.state::<RecipesState>();

    // Cooldown — drop overlapping runs of the same recipe (C4.3). We
    // also leave a `note` step in the still-running trace so the user
    // sees we noticed the trigger.
    let dropped = {
        let mut running = state.running.lock().unwrap();
        if let Some(active_id) = running.get(&recipe.slug).cloned() {
            Some(active_id)
        } else {
            // Reserve our slot before creating files so a second trigger
            // can't slip past us.
            running.insert(recipe.slug.clone(), String::new());
            None
        }
    };
    if let Some(active_id) = dropped {
        // Append a note step to the active run's trace if it still
        // exists. Best-effort; if the file's gone we silently drop.
        if let Ok(meta) = agent_run::read_run_meta(workspace, &active_id) {
            let _ = (meta,);
        }
        let trace_path = workspace
            .join(".solomd")
            .join("agent-runs")
            .join(&active_id)
            .join("trace.jsonl");
        if trace_path.exists() {
            let line = serde_json::json!({
                "ts": chrono::Utc::now().timestamp_millis(),
                "run_id": active_id,
                "kind": "note",
                "text": format!("trigger fired for {} but cooldown active; dropped", recipe.slug),
            })
            .to_string();
            let _ = std::fs::OpenOptions::new()
                .append(true)
                .open(&trace_path)
                .and_then(|mut f| {
                    use std::io::Write;
                    writeln!(f, "{line}")
                });
        }
        return Err(format!(
            "recipe '{}' is already running; trigger dropped (cooldown)",
            recipe.slug
        ));
    }

    // From this point on the slot is reserved. The guard's Drop ensures
    // we release it on every exit path — including panic unwind — so a
    // panicking task can never permanently lock the recipe out.
    let _cooldown_guard = CooldownGuard {
        state: &*state,
        slug: recipe.slug.clone(),
    };

    let _run_gate = RUN_GATE.lock().await;
    let zone = recipe.write_mode == WriteMode::Zone;

    // Refuse to start when the user has uncommitted WIP. The AutoGit
    // branch sandbox migrates uncommitted edits onto the agent branch
    // (CheckoutBuilder::safe), the commit_branch_changes sweep would
    // then add_all("*") them into the agent's commit, and restore_head's
    // force checkout would silently destroy any surviving WIP. Refusing
    // up-front closes that data-loss window cleanly.
    //
    // A zone run never switches branches, so uncommitted work in the vault
    // is not at risk and there is nothing to refuse.
    match if zone { Ok(false) } else { workspace_has_dirty_changes(workspace) } {
        Ok(true) => {
            let err = "workspace has uncommitted changes; commit or stash before running recipes".to_string();
            // Surface a stub run-finished event so the UI history shows
            // the refusal — there's no run dir yet, but the listener only
            // re-fetches state so the payload shape is best-effort.
            let stub = serde_json::json!({
                "kind": "recipe",
                "status": "error",
                "error": err,
                "recipe": { "name": recipe.name, "slug": recipe.slug },
            });
            let _ = app.emit("solomd://recipes-run-finished", &stub);
            return Err(err);
        }
        Ok(false) => {}
        Err(e) => {
            // Repo missing / unreadable — surfaces later in
            // create_agent_branch with a clearer message; let it through.
            let _ = e;
        }
    }

    let run_id = recipes::mint_run_id(Utc::now());
    // Replace our placeholder slot now that we have the real run id.
    {
        let mut running = state.running.lock().unwrap();
        running.insert(recipe.slug.clone(), run_id.clone());
    }
    ctx.workspace = workspace.to_path_buf();

    // A zone run has no branch; its record is the journal in the run folder.
    let branch_name = if zone {
        String::new()
    } else {
        format!("agent/{}/{}", recipe.slug, run_id)
    };

    // Create the agent branch off HEAD. If this fails we abort early —
    // no run dir is created. The cooldown slot is freed automatically by
    // `_cooldown_guard` going out of scope on return.
    if !zone {
        create_agent_branch(workspace, &branch_name)?;
    }

    // Build initial meta.
    let now = Utc::now().timestamp();
    let meta = RunMeta {
        run_id: run_id.clone(),
        kind: "recipe".to_string(),
        started_at: now,
        ended_at: None,
        status: RunStatus::Running.as_str().to_string(),
        workspace: workspace.to_string_lossy().to_string(),
        provider: resolve_ai(recipe, default_ai().as_ref()).provider,
        model: resolve_ai(recipe, default_ai().as_ref()).model,
        recipe: Some(RecipeMeta {
            name: recipe.name.clone(),
            path: recipe
                .path
                .as_ref()
                .and_then(|p| p.strip_prefix(workspace).ok().map(|p| p.to_string_lossy().to_string()))
                .unwrap_or_else(|| format!(".solomd/agents/{}.yml", recipe.slug)),
            trigger: recipe.trigger.as_str().to_string(),
            branch: branch_name.clone(),
        }),
        tokens: TokenCounts::default(),
        cost_usd_estimate: 0.0,
        error: None,
        accepted: None,
        sent_recorded: true,
        notes_sent: Vec::new(),
        secrets_removed: 0,
        stopped_by: None,
        outside_calls: Vec::new(),
    };

    // Cooldown slot is freed automatically by `_cooldown_guard` if we
    // bail here.
    let handle = Arc::new(RunHandle::create(workspace, &run_id, meta.clone())?);

    // Emit run_started + prompt steps.
    let _ = handle.emit_run_started(&meta);

    // `{{brief}}`: today's brief, assembled by code from the memory notes.
    // The model is handed finished facts to word, so the recipe needs no
    // tools, and the same text is what gets saved if no model can be reached.
    let brief = if recipe.uses_var("brief") {
        // Today's calendar is part of the brief when one is connected.
        super::calendar::refresh_if_stale().await;
        let ws = workspace.to_path_buf();
        tauri::async_runtime::spawn_blocking(move || super::brain_tools::daily_brief_markdown(&ws))
            .await
            .ok()
    } else {
        None
    };
    if let Some(text) = &brief {
        ctx.vars.insert("brief".to_string(), text.clone());
    }
    // `{{recent_notes}}` and `{{goals}}`: facts the app can state, so a
    // recipe does not spend model turns (and tools) finding them out.
    type Gather = fn(&Path) -> String;
    let gathered: [(&str, Gather); 4] = [
        ("recent_notes", super::brain_tools::recent_notes_markdown),
        ("goals", super::brain_tools::goals_markdown),
        // The week as the app counted it: the weekly review only words it.
        ("week", super::brain_tools::weekly_review_markdown),
        // Plain drafts for what other people owe the user: the follow-up
        // recipe only words them. Empty when nothing has waited long enough.
        ("follow_ups", super::brain_tools::follow_ups_markdown),
    ];
    for (name, gather) in gathered {
        if !recipe.uses_var(name) {
            continue;
        }
        let ws = workspace.to_path_buf();
        if let Ok(text) = tauri::async_runtime::spawn_blocking(move || gather(&ws)).await {
            ctx.vars.insert(name.to_string(), text);
        }
    }
    // What is saved if no model can be reached: the brief or the review as
    // the app assembled it, whichever this recipe is about.
    let assembled = brief
        .clone()
        .or_else(|| ctx.vars.get("week").cloned())
        .or_else(|| ctx.vars.get("follow_ups").cloned());
    // A recipe that words follow-up drafts has nothing to do when there
    // are none: it ends here, with no model call and no note.
    let nothing_to_do =
        recipe.uses_var("follow_ups") && ctx.vars.get("follow_ups").is_some_and(|t| t.trim().is_empty());
    let output = recipe.resolved_output(&ctx).map(|path| RunOutput {
        path,
        fallback: assembled,
    });
    // The prompt carries text gathered from the vault (the brief, the
    // goals), so obvious secrets are taken out of it like out of any tool
    // result.
    let prompt_clean = brain_core::redact::redact(&recipe.resolved_prompt(&ctx));
    handle.record_sent(&[], prompt_clean.removed);
    let prompt_resolved = prompt_clean.text;
    let _ = handle.append_step(serde_json::json!({
        "kind": "prompt",
        "role": "user",
        "content": prompt_resolved,
    }));
    let _ = handle.append_markdown(&format!("## Prompt\n\n{prompt_resolved}\n\n"));

    // Hand off to the canonical chat loop in `ai_proxy`. The loop is
    // responsible for emitting `model_call` / `model_done` / `tool_call`
    // / `tool_result` lines onto the run handle's trace; we don't write
    // those here.
    let final_meta_arc = Arc::new(Mutex::new(meta));
    let exec = if nothing_to_do {
        let _ = handle.append_step(serde_json::json!({
            "kind": "note",
            "text": "nothing has waited long enough for a follow-up: no model was called and nothing was written",
        }));
        Ok(())
    } else {
        run_recipe_chat_loop(
            app,
            workspace,
            recipe,
            &prompt_resolved,
            Arc::clone(&handle),
            Arc::clone(&final_meta_arc),
            &branch_name,
            &run_id,
            output.as_ref(),
        )
        .await
    };

    let mut final_meta = final_meta_arc.lock().unwrap().clone();
    final_meta.ended_at = Some(Utc::now().timestamp());
    match exec {
        Ok(()) => {
            final_meta.status = RunStatus::Ok.as_str().to_string();
            // Nothing waits on a branch for review: the writes are already
            // in the vault, and Undo is how they are taken back.
            if zone {
                final_meta.accepted = Some(true);
            }
        }
        Err(e) => {
            final_meta.status = RunStatus::Error.as_str().to_string();
            final_meta.error = Some(e.clone());
        }
    }
    let _ = handle.emit_run_ended(&final_meta);
    // #248 — this used to swallow the error. When it failed (see the note in
    // `RunHandle::finalize`) the run silently stayed "running" and vanished
    // from Pending review, with nothing anywhere to explain why.
    if let Err(e) = handle.finalize(&final_meta) {
        eprintln!("recipe run {}: finalize failed: {e}", final_meta.run_id);
        let _ = handle.append_step(serde_json::json!({
            "kind": "note",
            "text": format!("finalize failed: {e}"),
        }));
    }

    // Emit a UI event so the Recipes panel can refresh without polling.
    let _ = app.emit("solomd://recipes-run-finished", &final_meta);

    // Cooldown slot is released by `_cooldown_guard`'s Drop on return.

    Ok(RunResult {
        run_id: run_id.clone(),
        branch: branch_name,
        status: final_meta.status,
    })
}

/// Where a run's answer is saved when its recipe sets `output:`.
struct RunOutput {
    /// Vault-relative note path, variables already filled in.
    path: String,
    /// What to save when the model produced nothing: the content the app
    /// assembled itself. `None` when the recipe has no such content.
    fallback: Option<String>,
}

/// Save a run's answer to the note its recipe names. The write goes through
/// the ordinary tool dispatcher, so the zone fence, the write cap and the
/// journal (and with it Undo) apply to it like to any other write.
///
/// If the model step failed or returned nothing and the app assembled the
/// content itself (the daily brief), that is saved instead, with one line
/// saying so. The user gets a brief whether or not a model was reachable.
/// Returns what was saved, or `None` when nothing was.
/// The header of a saved agent note: who wrote it, machine-readably. A note
/// a model wrote says `ai_generated: true` and which model; one the app
/// assembled without a model says so too.
fn output_header(agent: &str, model: Option<&str>, day: &str) -> String {
    let q = |s: &str| serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into());
    match model {
        Some(m) => format!(
            "---\nai_generated: true\ngenerated_by: {}\nagent: {}\ncreated: {day}\n---\n\n",
            q(m),
            q(agent)
        ),
        None => format!(
            "---\nai_generated: false\ngenerated_by: \"Prodigy Brain, assembled from your notes without a model\"\nagent: {}\ncreated: {day}\n---\n\n",
            q(agent)
        ),
    }
}

/// Text a model returned, without a front-matter block of its own (the
/// app's header replaces it).
fn without_front_matter(text: &str) -> &str {
    let t = text.trim_start();
    if let Some(rest) = t.strip_prefix("---\n").or_else(|| t.strip_prefix("---\r\n")) {
        if let Some(end) = rest.find("\n---") {
            return rest[end + 4..].trim_start_matches(['\r', '\n']);
        }
    }
    t
}

fn save_output(
    workspace: &Path,
    out: &RunOutput,
    answer: &Result<String, String>,
    handle: &RunHandle,
    agent: &str,
    model: &str,
) -> Option<String> {
    let day = chrono::Local::now().format("%Y-%m-%d").to_string();
    let (content, what) = match answer {
        Ok(text) if !text.trim().is_empty() => (
            format!(
                "{}{}\n",
                output_header(agent, Some(model), &day),
                without_front_matter(text).trim_end()
            ),
            "saved the answer",
        ),
        other => {
            let Some(fallback) = &out.fallback else {
                return None;
            };
            let why = match other {
                Err(e) if e.contains("no API key") => "no model key is set",
                Err(_) => "the model call did not succeed",
                Ok(_) => "the model returned nothing",
            };
            (
                format!(
                    "{}{}\n\n*Assembled from your notes without a model ({why}).*\n",
                    output_header(agent, None, &day),
                    fallback.trim_end()
                ),
                "no answer from a model; saved what the app assembled from the notes",
            )
        }
    };
    let written = agent_tools::dispatch_tool_inner(
        workspace,
        "write_note",
        serde_json::json!({ "path": out.path, "content": content, "allow_overwrite": true }),
    );
    let text = match &written {
        Ok(_) => format!("{what} to {}", out.path),
        Err(e) => format!("could not save the output to {}: {e}", out.path),
    };
    let _ = handle.append_step(serde_json::json!({ "kind": "note", "text": text }));
    written.ok().map(|_| content)
}


#[cfg(test)]
mod ai_mark_tests {
    use super::{output_header, without_front_matter};

    #[test]
    fn what_a_model_wrote_says_so_and_what_the_app_assembled_says_that() {
        let by_model = output_header("Daily brief", Some("openai/gpt-5.6-sol"), "2026-12-02");
        assert_eq!(
            by_model,
            "---\nai_generated: true\ngenerated_by: \"openai/gpt-5.6-sol\"\nagent: \"Daily brief\"\ncreated: 2026-12-02\n---\n\n"
        );
        let by_app = output_header("Weekly \"review\"", None, "2026-12-02");
        assert!(by_app.starts_with("---\nai_generated: false\n") && by_app.contains("without a model"), "{by_app}");
        assert!(by_app.contains("agent: \"Weekly \\\"review\\\"\""), "a name with quotes stays valid YAML: {by_app}");
        let fm: serde_yaml::Value = serde_yaml::from_str(by_app.trim_start_matches("---\n").split("\n---").next().unwrap()).unwrap();
        assert_eq!(fm["ai_generated"], serde_yaml::Value::Bool(false));

        // A model's own front matter is replaced, not stacked.
        assert_eq!(without_front_matter("---\ntitle: x\n---\n# Brief\n"), "# Brief\n");
        assert_eq!(without_front_matter("\n# Brief\n---\nend"), "# Brief\n---\nend");
    }
}

fn provider_for(recipe: &Recipe) -> String {
    let p = recipe.provider.trim();
    // C6 — `provider: local` is an alias for `ollama`.
    if p == "local" {
        return "ollama".to_string();
    }
    if p.is_empty() {
        // Default: keep blank so the consumer's fallback path picks the
        // user's default. We surface `unknown` in UI sorting; the actual
        // call below resolves a real provider via `chat_request`.
        "".to_string()
    } else {
        p.to_string()
    }
}

// ---------------------------------------------------------------------------
// Which model a recipe runs on
// ---------------------------------------------------------------------------

/// The provider and model the user chose in the app's AI settings. The
/// settings live in the frontend, so it tells us (`recipes_set_default_ai`)
/// at startup and whenever they change; the last value is also kept in the
/// app's data folder so a run that starts before the window has loaded
/// still knows it.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DefaultAi {
    pub provider: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub base_url: Option<String>,
}

static DEFAULT_AI: once_cell::sync::Lazy<Mutex<Option<DefaultAi>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(None));
static DEFAULT_AI_FILE: once_cell::sync::OnceCell<PathBuf> = once_cell::sync::OnceCell::new();

fn default_ai() -> Option<DefaultAi> {
    DEFAULT_AI.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

/// Called once at startup with the app's data folder.
fn load_default_ai(dir: &Path) {
    let file = dir.join("recipe-default-ai.json");
    if let Some(saved) = std::fs::read_to_string(&file)
        .ok()
        .and_then(|raw| serde_json::from_str::<DefaultAi>(&raw).ok())
        .filter(|d| !d.provider.trim().is_empty())
    {
        *DEFAULT_AI.lock().unwrap_or_else(|p| p.into_inner()) = Some(saved);
    }
    let _ = DEFAULT_AI_FILE.set(file);
}

/// The frontend reports the provider and model set in AI settings. A recipe
/// that names no `provider:` runs on these.
#[tauri::command]
pub fn recipes_set_default_ai(provider: String, model: String, base_url: Option<String>) {
    let next = DefaultAi {
        provider: provider.trim().to_string(),
        model: model.trim().to_string(),
        base_url: base_url.map(|b| b.trim().to_string()).filter(|b| !b.is_empty()),
    };
    if next.provider.is_empty() {
        return;
    }
    let mut current = DEFAULT_AI.lock().unwrap_or_else(|p| p.into_inner());
    if current.as_ref() == Some(&next) {
        return;
    }
    if let Some(file) = DEFAULT_AI_FILE.get() {
        if let Ok(json) = serde_json::to_string_pretty(&next) {
            if let Some(dir) = file.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Err(e) = std::fs::write(file, json) {
                eprintln!("recipes: could not save the default model: {e}");
            }
        }
    }
    *current = Some(next);
}

/// What a recipe actually runs on.
#[derive(Debug, Clone, PartialEq)]
struct ResolvedAi {
    provider: String,
    model: String,
    base_url: Option<String>,
}

/// The model a run uses when neither the recipe nor AI settings name one:
/// the same default the settings screen offers for that provider
/// (`app/src/lib/ai-providers.ts`). A provider that is not listed gets
/// OpenAI's, which is what an OpenAI-compatible server is most often
/// set up to answer to.
fn fallback_model(provider: &str) -> &'static str {
    match provider {
        "anthropic" | "claude" => "claude-sonnet-5-5",
        "ollama" => "qwen2.5:7b",
        "gemini" => "gemini-3.1-pro-preview",
        "xai" => "grok-4.5",
        "mistral" => "mistral-large-3",
        "groq" => "llama-3.3-70b-versatile",
        "deepseek" | "opencode-go" | "cheaper-inference" => "deepseek-v4-flash",
        "qwen" => "qwen-plus",
        "glm" => "glm-5.2",
        "kimi" => "kimi-k3",
        "volcengine" => "doubao-seed-2.1-pro",
        "siliconflow" => "deepseek-ai/DeepSeek-V3",
        "minimax" => "MiniMax-M3.1-Flash",
        "atlascloud" => "deepseek-ai/deepseek-v4-flash",
        _ => "gpt-5.6",
    }
}

/// Decide the provider, model and endpoint for a recipe.
///
///   - a recipe that names a `provider:` gets exactly that, with its own
///     `model:` or that provider's built-in fallback;
///   - a recipe that names none runs on what the user chose in AI settings.
///     It used to be assumed to mean Anthropic, so with only an OpenAI key
///     every bundled recipe failed with "no API key";
///   - with nothing chosen yet, Anthropic, so the error names a provider.
fn resolve_ai(recipe: &Recipe, default: Option<&DefaultAi>) -> ResolvedAi {
    let named = provider_for(recipe);
    let from_settings = named.is_empty();
    let default = default.filter(|d| !d.provider.trim().is_empty());
    let provider = if !from_settings {
        named
    } else {
        match default {
            Some(d) => d.provider.trim().to_string(),
            None => "anthropic".to_string(),
        }
    };
    let canonical = resolve_provider(&provider).to_string();
    let model = if !recipe.model.trim().is_empty() {
        recipe.model.trim().to_string()
    } else {
        match default.filter(|d| from_settings && !d.model.trim().is_empty()) {
            Some(d) => d.model.trim().to_string(),
            None => fallback_model(&canonical).to_string(),
        }
    };
    let base_url = recipe
        .base_url
        .clone()
        .or_else(|| default.filter(|_| from_settings).and_then(|d| d.base_url.clone()));
    ResolvedAi { provider, model, base_url }
}

/// The provider and model a recipe will run on, for cost estimates.
pub(crate) fn model_for(recipe: &Recipe) -> (String, String) {
    let ai = resolve_ai(recipe, default_ai().as_ref());
    (resolve_provider(&ai.provider).to_string(), ai.model)
}

/// True when this recipe's provider needs an API key and none is stored.
///
/// The on-change loop asks this after a failed run, so that a missing key
/// parks the recipe (and is looked for again every minute) instead of being
/// retried on a growing delay. It must resolve the provider the same way
/// `run_recipe_chat_loop` does below; if the two ever drift apart the only
/// effect is that the ordinary backoff applies.
pub(crate) fn key_missing(recipe: &Recipe) -> bool {
    let provider = resolve_ai(recipe, default_ai().as_ref()).provider;
    let canonical = resolve_provider(&provider).to_string();
    if canonical == "ollama" || ai_proxy::is_keyless_provider(&canonical) {
        return false;
    }
    ai_proxy::get_api_key(&canonical).is_err()
}

/// Test-friendly skeleton: do everything `run_recipe` does *up to* the
/// LLM call — mint id, create branch, open a `RunHandle`, emit
/// `run_started` + `prompt`. Returns the handle and the meta so the
/// caller (a test, or the full runner) can decide what to do next.
/// Public so the integration test in `tests/recipes_e2e_test.rs` can
/// reach in without needing a Tauri runtime.
#[allow(dead_code)]
pub fn prepare_run(
    workspace: &Path,
    recipe: &Recipe,
    ctx: &TriggerCtx,
) -> Result<(RunHandle, RunMeta, String), String> {
    let run_id = recipes::mint_run_id(Utc::now());
    let branch_name = format!("agent/{}/{}", recipe.slug, run_id);
    create_agent_branch(workspace, &branch_name)?;
    let meta = RunMeta {
        run_id: run_id.clone(),
        kind: "recipe".to_string(),
        started_at: Utc::now().timestamp(),
        ended_at: None,
        status: RunStatus::Running.as_str().to_string(),
        workspace: workspace.to_string_lossy().to_string(),
        provider: resolve_ai(recipe, default_ai().as_ref()).provider,
        model: resolve_ai(recipe, default_ai().as_ref()).model,
        recipe: Some(RecipeMeta {
            name: recipe.name.clone(),
            path: recipe
                .path
                .as_ref()
                .and_then(|p| p.strip_prefix(workspace).ok().map(|p| p.to_string_lossy().to_string()))
                .unwrap_or_else(|| format!(".solomd/agents/{}.yml", recipe.slug)),
            trigger: recipe.trigger.as_str().to_string(),
            branch: branch_name.clone(),
        }),
        tokens: TokenCounts::default(),
        cost_usd_estimate: 0.0,
        error: None,
        accepted: None,
        sent_recorded: true,
        notes_sent: Vec::new(),
        secrets_removed: 0,
        stopped_by: None,
        outside_calls: Vec::new(),
    };
    let handle = RunHandle::create(workspace, &run_id, meta.clone())?;
    handle.emit_run_started(&meta)?;
    let prompt = recipe.resolved_prompt(ctx);
    handle.append_step(serde_json::json!({
        "kind": "prompt",
        "role": "user",
        "content": prompt,
    }))?;
    handle.append_markdown(&format!("## Prompt\n\n{prompt}\n\n"))?;
    Ok((handle, meta, branch_name))
}

/// Test-friendly counterpart to `run_recipe`'s tail: emit a `run_ended`
/// step + finalize meta.json. Public for the same reason as `prepare_run`.
#[allow(dead_code)]
pub fn finalize_run(handle: &RunHandle, mut meta: RunMeta, status: RunStatus, error: Option<String>) -> Result<RunMeta, String> {
    meta.ended_at = Some(Utc::now().timestamp());
    meta.status = status.as_str().to_string();
    meta.error = error;
    handle.emit_run_ended(&meta)?;
    handle.finalize(&meta)?;
    Ok(meta)
}

/// Test-friendly write helper: enforce write-cap, write the file,
/// commit on the agent branch, and emit a `git_commit` trace step. Used
/// by the integration test to exercise the AutoGit branch sandbox
/// without spinning up a real LLM.
#[allow(dead_code)]
pub fn agent_write_note(
    workspace: &Path,
    branch: &str,
    handle: &RunHandle,
    rel_path: &str,
    content: &str,
    write_count: &mut u32,
    cap: u32,
) -> Result<String, String> {
    if *write_count >= cap.min(WRITE_CAP_MAX) {
        let _ = handle.append_step(serde_json::json!({
            "kind": "tool_result",
            "tool_call_id": format!("tc_{write_count}"),
            "result": "",
            "error": "write-cap exceeded",
        }));
        return Err("write-cap exceeded".to_string());
    }
    *write_count += 1;
    let abs = workspace.join(rel_path);
    if let Some(parent) = abs.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir: {e}"))?;
    }
    std::fs::write(&abs, content).map_err(|e| format!("write: {e}"))?;
    let sha = commit_on_branch(workspace, branch, rel_path, &format!("agent: write_note {rel_path}"))?;
    let _ = handle.append_step(serde_json::json!({
        "kind": "git_commit",
        "branch": branch,
        "sha": sha,
        "summary": format!("agent: write_note {rel_path}"),
        "files": [rel_path],
    }));
    Ok(sha)
}

/// Create branch `agent/<slug>/<run-id>` off the current HEAD. Refuses
/// if the workspace isn't a git repo (AutoGit not initialised).
fn create_agent_branch(workspace: &Path, branch: &str) -> Result<(), String> {
    let repo = Repository::open(workspace).map_err(|e| {
        format!(
            "agent runs require AutoGit — git_init_workspace this folder first ({e})"
        )
    })?;
    let head = repo
        .head()
        .map_err(|e| format!("HEAD missing — workspace has no commits yet: {e}"))?;
    let oid = head.target().ok_or_else(|| "HEAD has no target".to_string())?;
    let commit = repo
        .find_commit(oid)
        .map_err(|e| format!("find HEAD commit: {e}"))?;
    repo.branch(branch, &commit, false)
        .map_err(|e| format!("create branch {branch}: {e}"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Recipe chat loop — bridges to `ai_proxy`'s canonical tool-call loop.
// ---------------------------------------------------------------------------
//
// The recipe runner does NOT own a chat implementation. It assembles a
// `ChatRequest` from the recipe's `provider` / `model` / `tools` /
// `allow-write` / `write-cap` / `base_url`, picks the right
// `run_chat_*_loop` based on `api_format`, and hands our `RunHandle` in
// so the trace + run.md keep accumulating into the recipe's run dir.
//
// AutoGit branch sandbox: per the architecture decision, we pre-checkout
// the agent branch BEFORE the chat loop. Tool calls (write_note /
// append_to_note) write directly into the working tree; after the loop
// returns we sweep up any working-tree changes into a single commit on
// the agent branch and then restore HEAD to main. The trade-off is that
// while a recipe is running the user's tabs may briefly see writes via
// the file watcher — the cure (a per-run branch override pushed through
// `dispatch_tool`) is much more invasive and was deferred. See:
//   TODO(v4-recipe-watcher): suppress watcher reloads on recipe writes.

#[allow(clippy::too_many_arguments)]
async fn run_recipe_chat_loop(
    app: &AppHandle,
    workspace: &Path,
    recipe: &Recipe,
    prompt: &str,
    handle: Arc<RunHandle>,
    meta_arc: Arc<Mutex<RunMeta>>,
    branch: &str,
    run_id: &str,
    output: Option<&RunOutput>,
) -> Result<(), String> {
    // ----- 1. Resolve provider / api_format / model / api_key -----
    let provider = {
        let m = meta_arc.lock().unwrap();
        if m.provider.is_empty() {
            // No provider on the recipe and none in the meta — fall back
            // to anthropic so the call surfaces a clear "no key" error
            // rather than silently picking a default the user didn't ask
            // for. Same heuristic the shim used pre-merge.
            "anthropic".to_string()
        } else {
            m.provider.clone()
        }
    };
    let canonical_provider = resolve_provider(&provider).to_string();

    let api_format = if canonical_provider == "ollama" {
        "ollama".to_string()
    } else if canonical_provider == "claude" || canonical_provider == "anthropic" {
        "anthropic".to_string()
    } else {
        "openai".to_string()
    };

    let model = {
        let m = meta_arc.lock().unwrap();
        if m.model.is_empty() {
            fallback_model(&canonical_provider).to_string()
        } else {
            m.model.clone()
        }
    };

    // Reflect the resolved canonical names back into the run meta so the
    // history/trace UI sees the actual values dispatched.
    {
        let mut m = meta_arc.lock().unwrap();
        m.provider = canonical_provider.clone();
        m.model = model.clone();
    }

    let mut key_error: Option<String> = None;
    // Keyless providers (local Ollama, a self-hosted OpenAI-compatible
    // server declared as `provider: llama-cpp` / `lmstudio` / `vllm` /
    // `openai-compat`) must not fail the recipe just because the keychain
    // has nothing for them — there's no account to have a key for.
    let api_key = if api_format == "ollama" {
        String::new()
    } else if ai_proxy::is_keyless_provider(&canonical_provider) {
        ai_proxy::get_api_key(&canonical_provider).unwrap_or_default()
    } else {
        match ai_proxy::get_api_key(&canonical_provider) {
            Ok(k) => k,
            Err(e) => {
                let e = format!("recipe '{}' provider '{}': {e}", recipe.slug, canonical_provider);
                // A recipe with a fallback for its `output:` still has
                // something to deliver without a model, so it goes on to
                // the saving step below instead of stopping here.
                if !output.is_some_and(|o| o.fallback.is_some()) {
                    return Err(e);
                }
                key_error = Some(e);
                String::new()
            }
        }
    };

    // ----- 2. Build ChatRequest -----
    // System prompt mirrors the panel's contract for tool-enabled chats:
    // tell the model the tool registry it has and the write cap. The loop
    // itself materialises the tool schema array via `agent_tools`.
    let tools_list = recipe.tools.join(", ");
    let system_text = format!(
        "You are a Prodigy Brain agent running a recipe ({}).\n\
         Allowed tools: {tools_list}.\n\
         Write-cap: {} (writes beyond this will be refused).\n\
         Use the tools to gather information and (when allow-write is set) save results.\n\n{}\n",
        recipe.name,
        recipe.write_cap,
        // Said by code in every run, whatever the recipe's own prompt says.
        brain_core::redact::UNTRUSTED_RULE
    );

    let messages = vec![
        ChatMessage {
            role: "system".to_string(),
            content: system_text,
            tool_call_id: None,
        },
        ChatMessage {
            role: "user".to_string(),
            content: prompt.to_string(),
            tool_call_id: None,
        },
    ];

    let req = ChatRequest {
        provider: canonical_provider.clone(),
        api_format: Some(api_format.clone()),
        model: model.clone(),
        messages,
        base_url: resolve_ai(recipe, default_ai().as_ref()).base_url,
        tools: Some(recipe.tools.clone()),
        allow_write: Some(recipe.allow_write),
        run_id: Some(run_id.to_string()),
        workspace: Some(workspace.to_string_lossy().to_string()),
        // Bound the tool-loop independently of the write-cap. ai_proxy
        // already clamps to [1, 20]; pick a value that lets the model
        // recover from a few read tools before its writes.
        tool_loop_cap: Some(8),
        // Recipe runner doesn't pre-allocate a request id — let ai_proxy
        // mint one. The Agent Panel (frontend) is the consumer of this
        // field; recipes invoke ai_chat in-process and don't race events.
        request_id: None,
        max_seconds: Some(recipe.max_seconds),
        max_cost_usd: Some(recipe.max_cost_usd),
        // Nobody is there to ask when a recipe runs. Its writes are held
        // by the agent folders, the write limit and the journal instead.
        ask_before_write: None,
    };

    // ----- 3. Pre-checkout agent branch + install write-cap -----
    let zone = recipe.write_mode == WriteMode::Zone;
    let prev_head = if zone {
        // Direct writes: stay on the user's branch, and journal every write
        // so the run can be undone (see agent_zone.rs).
        agent_zone::begin(
            workspace,
            run_id,
            &workspace.join(".solomd").join("agent-runs").join(run_id),
        );
        String::new()
    } else {
        checkout_branch(workspace, branch)?
    };
    let cap = recipe.write_cap.min(WRITE_CAP_MAX);
    agent_tools::install_recipe_write_cap(workspace, cap);

    // ----- 4. Drive the loop -----
    // request_id: we namespace it under `recipe-` so panel listeners
    // ignore our chunk events. Cancellation is wired via Arc<AtomicBool>
    // (always false today; future cancel command will flip it).
    let request_id = format!("recipe-{run_id}");
    let cancel = Arc::new(AtomicBool::new(false));

    let chat_result = match api_format.as_str() {
        _ if key_error.is_some() => Err(key_error.take().unwrap_or_default()),
        "anthropic" => {
            run_chat_anthropic_loop(
                app,
                &request_id,
                &req,
                &api_key,
                cancel.clone(),
                Some(Arc::clone(&handle)),
            )
            .await
        }
        "openai" => {
            run_chat_openai_loop(
                app,
                &request_id,
                &req,
                &api_key,
                cancel.clone(),
                Some(Arc::clone(&handle)),
            )
            .await
        }
        "ollama" => {
            // A local model gets the same tool loop as a cloud one when it
            // can use tools; one that cannot answers in plain text, and the
            // trace says so.
            ai_proxy::run_chat_ollama_with_tools(app, &request_id, &req, cancel.clone(), Some(Arc::clone(&handle))).await
        }
        other => Err(format!("unknown api_format: {other}")),
    };

    // Record what the run used. The loop returns `(text, tokens_in,
    // tokens_out)`; until now a recipe run threw the counts away and its
    // meta.json always said 0 tokens and $0. `RunHandle::finalize` reads
    // these fields and feeds the (opt-in) cost meter.
    if let Ok((_, tokens_in, tokens_out)) = &chat_result {
        let cost = super::pricing::estimate_cost_usd(
            &canonical_provider,
            &model,
            *tokens_in,
            *tokens_out,
        );
        let mut m = meta_arc.lock().unwrap();
        m.tokens = TokenCounts {
            input: *tokens_in,
            output: *tokens_out,
        };
        m.cost_usd_estimate = cost;
    }

    // Final assistant text → append to run.md regardless of error so a
    // partial run is inspectable.
    // What the run sent out, and whether a limit ended it. Both go into
    // the run record, which is what the trust page reads.
    let sent_log = handle.outbound();
    {
        let mut m = meta_arc.lock().unwrap();
        m.notes_sent = sent_log.notes.clone();
        m.secrets_removed = sent_log.secrets_removed;
        m.stopped_by = sent_log.stopped_by.clone();
        m.outside_calls = sent_log.outside.clone();
    }
    // A run a limit stopped is not a finished run: it ends as an error
    // that says why, and the note it was reading stays pending.
    let chat_result_text: Result<String, String> = match (&chat_result, &sent_log.stopped_by) {
        (Ok(_), Some(why)) => Err(format!("stopped: {why}")),
        (Ok((text, _ti, _to)), None) => Ok(text.clone()),
        (Err(e), _) => Err(e.clone()),
    };
    if let Ok(text) = &chat_result_text {
        if !text.is_empty() {
            let _ = handle.append_markdown(&format!("## Assistant\n\n{text}\n\n"));
        }
    }

    // ----- 5. Commit any working-tree changes onto the agent branch -----
    // Even when the chat returned an error we still try to capture the
    // partial state — losing the trail is worse than a half-complete
    // commit. Committing happens BEFORE we pop the cap registry so the
    // commit message can mention how much of the cap was used.
    let writes_consumed = agent_tools::current_recipe_write_cap(workspace)
        .map(|(used, _cap)| used)
        .unwrap_or(0);

    if zone {
        if let Some(out) = output {
            let saved = save_output(
                workspace,
                out,
                &chat_result_text,
                &handle,
                &recipe.name,
                &format!("{canonical_provider}/{model}"),
            );
            // A scheduled run wrote its note while the user was not
            // looking: say so. (A run the user started by hand needs no
            // announcement.) Quiet hours are respected by the presence loop.
            if let (Some(content), TriggerKind::Schedule) = (saved, recipe.trigger) {
                super::presence::announce(super::presence::Announcement {
                    title: format!("{} is ready", recipe.name),
                    body: super::presence::brief_summary(&content),
                });
            }
        }
        // Proposals a check refused, and that were not filed some other way
        // during the run, are kept for the user to look at. Done before the
        // journal closes, so they are part of the run and of its Undo.
        let for_review = super::brain_tools::file_refusals(workspace);
        if !for_review.is_empty() {
            let _ = handle.append_step(serde_json::json!({
                "kind": "note",
                "text": format!(
                    "{} refused item(s) kept for review: {}",
                    for_review.len(),
                    for_review.join(", ")
                ),
                "files": for_review,
            }));
        }
        let written = agent_zone::end(workspace);
        let paths: Vec<&str> = written.iter().map(|w| w.path.as_str()).collect();
        let _ = handle.append_step(serde_json::json!({
            "kind": "note",
            "text": format!("wrote {} file(s) directly: {}", written.len(), paths.join(", ")),
            "files": paths,
        }));
    } else if let Err(e) = commit_branch_changes(workspace, branch, &handle, recipe, writes_consumed) {
        // Log + continue — the chat result is the important signal.
        let _ = handle.append_step(serde_json::json!({
            "kind": "note",
            "text": format!("commit_branch_changes failed: {e}"),
        }));
    }

    // ----- 6. Cleanup: clear write-cap registry, restore HEAD to main -----
    agent_tools::clear_recipe_write_cap(workspace);
    if zone {
        // Nothing was checked out, so there is nothing to switch back to.
    } else if let Err(e) = restore_head(workspace, &prev_head) {
        let _ = handle.append_step(serde_json::json!({
            "kind": "note",
            "text": format!("restore_head failed: {e}"),
        }));
    }

    chat_result_text.map(|_| ())
}

/// Check out the given branch — assume it already exists (the caller
/// just minted it). Returns the previous HEAD's branch name (so we can
/// switch back at the end). When HEAD wasn't a branch (detached), we
/// return the bare ref name.
fn checkout_branch(workspace: &Path, branch: &str) -> Result<String, String> {
    let repo = Repository::open(workspace).map_err(|e| format!("git open: {e}"))?;
    let prev = repo
        .head()
        .ok()
        .and_then(|h| h.shorthand().map(|s| s.to_string()))
        .unwrap_or_else(|| "main".to_string());

    let branch_ref = format!("refs/heads/{branch}");
    let obj = repo
        .revparse_single(&branch_ref)
        .map_err(|e| format!("revparse {branch_ref}: {e}"))?;
    let mut opts = git2::build::CheckoutBuilder::new();
    opts.safe();
    repo.checkout_tree(&obj, Some(&mut opts))
        .map_err(|e| format!("checkout_tree: {e}"))?;
    repo.set_head(&branch_ref)
        .map_err(|e| format!("set_head: {e}"))?;
    Ok(prev)
}

/// Restore HEAD to the named branch. Best-effort — if the branch is
/// gone (user deleted it during the run), fall back to "main" / "master".
///
/// Always prefers a `safe()` checkout first. The previous implementation
/// went straight to `force()`, which silently hard-resets and destroys
/// anything in the working tree — including edits the user typed during
/// the recipe run. We only fall back to `force()` after re-checking that
/// the workspace has no dirty paths (i.e. the only edits in flight were
/// already swept into our commit by `commit_branch_changes`).
fn restore_head(workspace: &Path, branch: &str) -> Result<(), String> {
    let repo = Repository::open(workspace).map_err(|e| format!("git open: {e}"))?;
    let target = if repo.find_branch(branch, BranchType::Local).is_ok() {
        branch.to_string()
    } else if repo.find_branch("main", BranchType::Local).is_ok() {
        "main".to_string()
    } else if repo.find_branch("master", BranchType::Local).is_ok() {
        "master".to_string()
    } else {
        return Err(format!("no branch to restore HEAD to (tried {branch}/main/master)"));
    };
    let target_ref = format!("refs/heads/{target}");
    let obj = repo
        .revparse_single(&target_ref)
        .map_err(|e| format!("revparse {target_ref}: {e}"))?;

    // Try safe() first — preserves any user edits that landed in the
    // working tree mid-run.
    let mut safe_opts = git2::build::CheckoutBuilder::new();
    safe_opts.safe();
    let safe_res = repo.checkout_tree(&obj, Some(&mut safe_opts));
    match safe_res {
        Ok(()) => {
            repo.set_head(&target_ref)
                .map_err(|e| format!("set_head restore: {e}"))?;
            return Ok(());
        }
        Err(e) => {
            // safe() refuses when there are dirty paths that would
            // collide with the target tree. Re-check via the standard
            // statuses path: if every dirty entry is one we already
            // committed on the agent branch (i.e. nothing the user typed
            // mid-run), force() is safe; otherwise propagate the error.
            let mut opts = StatusOptions::new();
            opts.include_untracked(true)
                .recurse_untracked_dirs(true)
                .include_ignored(false);
            let statuses = repo
                .statuses(Some(&mut opts))
                .map_err(|se| format!("git statuses: {se}"))?;
            let any_user_dirty = statuses.iter().any(|entry| {
                let st = entry.status();
                !st.is_empty() && !st.contains(git2::Status::IGNORED)
            });
            if any_user_dirty {
                // Refuse to clobber. Caller logs this; the agent branch
                // still holds the recipe's commits, so nothing is lost.
                return Err(format!(
                    "checkout_tree restore (safe): {e}; refusing force() — user-visible WIP detected"
                ));
            }
            // No user-visible WIP — force() is now safe.
            let mut force_opts = git2::build::CheckoutBuilder::new();
            force_opts.force();
            repo.checkout_tree(&obj, Some(&mut force_opts))
                .map_err(|fe| format!("checkout_tree restore (force): {fe}"))?;
            repo.set_head(&target_ref)
                .map_err(|e| format!("set_head restore: {e}"))?;
            Ok(())
        }
    }
}

/// Sweep up the working tree's changes (relative to the agent branch's
/// tip) into a single commit on the agent branch. Emits a `git_commit`
/// trace step listing the touched files. No-op when nothing changed.
fn commit_branch_changes(
    workspace: &Path,
    branch: &str,
    handle: &RunHandle,
    recipe: &Recipe,
    writes_consumed: u32,
) -> Result<(), String> {
    let repo = Repository::open(workspace).map_err(|e| format!("git open: {e}"))?;
    let mut index = repo.index().map_err(|e| format!("index: {e}"))?;
    // Stage everything (new + modified + deleted) under the workspace
    // root. We don't honour `.gitignore` exclusions explicitly — the
    // existing repo config already covers that.
    index
        .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
        .map_err(|e| format!("index add_all: {e}"))?;
    index.write().map_err(|e| format!("index write: {e}"))?;
    let tree_oid = index
        .write_tree()
        .map_err(|e| format!("write_tree: {e}"))?;

    // Look up the agent branch's current tip so we can:
    //   a) skip the commit when the tree is unchanged, and
    //   b) supply it as the parent.
    let parent_commit = repo
        .find_branch(branch, BranchType::Local)
        .map_err(|e| format!("find branch {branch}: {e}"))?
        .into_reference()
        .peel_to_commit()
        .map_err(|e| format!("peel branch: {e}"))?;

    if parent_commit.tree_id() == tree_oid {
        // Nothing to commit — recipe finished cleanly without writes.
        return Ok(());
    }

    let tree = repo.find_tree(tree_oid).map_err(|e| format!("find_tree: {e}"))?;
    let cfg = repo.config().map_err(|e| format!("config: {e}"))?;
    let name = cfg
        .get_string("user.name")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Prodigy Brain Agent".to_string());
    let email = cfg
        .get_string("user.email")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "agent@solomd.local".to_string());
    let sig = git2::Signature::now(&name, &email).map_err(|e| format!("sig: {e}"))?;

    let summary = if writes_consumed > 0 {
        format!(
            "agent: {} ({} write{})",
            recipe.slug,
            writes_consumed,
            if writes_consumed == 1 { "" } else { "s" }
        )
    } else {
        format!("agent: {}", recipe.slug)
    };

    let oid = repo
        .commit(
            Some(&format!("refs/heads/{branch}")),
            &sig,
            &sig,
            &summary,
            &tree,
            &[&parent_commit],
        )
        .map_err(|e| format!("commit: {e}"))?;

    // Diff parent → new commit to enumerate the touched files for the
    // trace. Best-effort: failures here just mean an empty `files` list.
    let new_commit = repo.find_commit(oid).map_err(|e| format!("find new: {e}"))?;
    let new_tree = new_commit.tree().map_err(|e| format!("new tree: {e}"))?;
    let parent_tree = parent_commit
        .tree()
        .map_err(|e| format!("parent tree: {e}"))?;
    let mut files: Vec<String> = Vec::new();
    if let Ok(diff) = repo.diff_tree_to_tree(Some(&parent_tree), Some(&new_tree), None) {
        diff.foreach(
            &mut |delta, _progress| {
                let p = delta
                    .new_file()
                    .path()
                    .or_else(|| delta.old_file().path())
                    .map(|p| p.to_string_lossy().to_string());
                if let Some(p) = p {
                    if !files.contains(&p) {
                        files.push(p);
                    }
                }
                true
            },
            None,
            None,
            None,
        )
        .ok();
    }

    let _ = handle.append_step(serde_json::json!({
        "kind": "git_commit",
        "branch": branch,
        "sha": oid.to_string(),
        "summary": summary,
        "files": files,
    }));
    Ok(())
}

fn commit_on_branch(
    workspace: &Path,
    branch: &str,
    rel: &str,
    msg: &str,
) -> Result<String, String> {
    let repo = Repository::open(workspace).map_err(|e| format!("open: {e}"))?;
    let mut index = repo.index().map_err(|e| format!("index: {e}"))?;
    index
        .add_path(Path::new(rel))
        .map_err(|e| format!("index add {rel}: {e}"))?;
    index.write().map_err(|e| format!("index write: {e}"))?;
    let tree_oid = index
        .write_tree()
        .map_err(|e| format!("write_tree: {e}"))?;
    let tree = repo.find_tree(tree_oid).map_err(|e| format!("find_tree: {e}"))?;

    // Parent = current tip of the agent branch.
    let parent_commit = repo
        .find_branch(branch, BranchType::Local)
        .map_err(|e| format!("find branch {branch}: {e}"))?
        .into_reference()
        .peel_to_commit()
        .map_err(|e| format!("peel branch: {e}"))?;

    let cfg = repo.config().map_err(|e| format!("config: {e}"))?;
    let name = cfg
        .get_string("user.name")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Prodigy Brain Agent".to_string());
    let email = cfg
        .get_string("user.email")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "agent@solomd.local".to_string());
    let sig = git2::Signature::now(&name, &email).map_err(|e| format!("sig: {e}"))?;

    let oid = repo
        .commit(
            Some(&format!("refs/heads/{branch}")),
            &sig,
            &sig,
            msg,
            &tree,
            &[&parent_commit],
        )
        .map_err(|e| format!("commit: {e}"))?;
    // Reset the index to match HEAD on the *current* working branch
    // (whatever the user's checkout is) so subsequent saves don't get
    // confused by the in-progress staging area.
    let _ = index.read(true);
    Ok(oid.to_string())
}

// ---------------------------------------------------------------------------
// Cron loop — single tokio task that wakes on the next scheduled run.
// ---------------------------------------------------------------------------

/// The scheduler. One task, one pass at least every minute.
///
/// Each pass:
///   1. re-reads the vault's recipes from disk, so a recipe installed,
///      edited or deleted outside the settings screen is picked up without
///      a restart (and the on-save trigger sees the same fresh list);
///   2. asks the schedule state which recipes are due — which covers a run
///      whose time has just come, several recipes due together, and a run
///      missed while the app was closed (see `recipes::ScheduleState`);
///   3. runs whatever is due, one after another, in a single background
///      task. They must not overlap: every run checks out its own Git
///      branch in the same working tree.
///
/// Schedules are read in the machine's local time zone.
pub fn spawn_cron_loop(app: AppHandle) {
    // The on-change trigger has its own loop; start it wherever the
    // scheduler starts, so it runs exactly where recipes run.
    super::on_change_runner::spawn_loop(app.clone());

    // Schedule bookkeeping lives with the app, not in the vault (see
    // `recipes::set_schedule_state_dir`). The same folder resolver as the
    // note index and the on-change ledger, so a portable install keeps all
    // three together.
    if let Ok(dir) = super::portable::app_data_dir(app.path()) {
        recipes::set_schedule_state_dir(dir.join("recipe-schedule"));
        load_default_ai(&dir);
    }
    tauri::async_runtime::spawn(async move {
        // True while a batch of scheduled runs is in progress. No new batch
        // starts until it finishes.
        let batch_running = Arc::new(AtomicBool::new(false));

        loop {
            let workspace = {
                let state = app.state::<RecipesState>();
                let ws = state.workspace.lock().unwrap().clone();
                ws
            };
            let Some(workspace) = workspace else {
                // No vault yet. The frontend loads recipes as soon as one
                // opens, so check again shortly: this is what bounds how
                // long a catch-up run waits after launch.
                tokio::time::sleep(Duration::from_secs(10)).await;
                continue;
            };

            let (recipes, errors) = recipes::load_recipes(&workspace);
            {
                let state = app.state::<RecipesState>();
                // Only publish if the user has not switched vaults while we
                // were reading the files.
                let still_current =
                    state.workspace.lock().unwrap().as_deref() == Some(workspace.as_path());
                if still_current {
                    *state.recipe_errors.lock().unwrap() = errors;
                    *state.recipes.lock().unwrap() = recipes.clone();
                }
            }

            let now = Utc::now();
            if !batch_running.load(std::sync::atomic::Ordering::SeqCst) {
                let due = recipes::update_schedule_state(&workspace, |s| {
                    s.take_due(&recipes, now, &chrono::Local)
                });
                let batch: Vec<(Recipe, i64)> = due
                    .into_iter()
                    .filter_map(|d| {
                        recipes
                            .iter()
                            .find(|r| r.slug == d.slug)
                            .cloned()
                            .map(|r| (r, d.scheduled_for))
                    })
                    .collect();
                if !batch.is_empty() {
                    batch_running.store(true, std::sync::atomic::Ordering::SeqCst);
                    let app = app.clone();
                    let ws = workspace.clone();
                    let flag = Arc::clone(&batch_running);
                    tauri::async_runtime::spawn(async move {
                        for (recipe, scheduled_for) in batch {
                            let ctx = TriggerCtx {
                                workspace: ws.clone(),
                                ..Default::default()
                            };
                            // `Ok` means the run happened, whether or not the
                            // model call inside it succeeded: record it so it
                            // is not repeated. `Err` means it never started
                            // (uncommitted changes in the vault, or the same
                            // recipe already running); the schedule state
                            // leaves it due and retries after
                            // `SCHEDULE_RETRY_SECS`.
                            if run_recipe(&app, &ws, &recipe, ctx).await.is_ok() {
                                recipes::update_schedule_state(&ws, |s| {
                                    s.mark_handled(&recipe.slug, scheduled_for);
                                    ((), true)
                                });
                            }
                        }
                        flag.store(false, std::sync::atomic::Ordering::SeqCst);
                    });
                }
            }

            // Sleep until the next scheduled instant, but never longer than
            // a minute, so retries, catch-up and recipe edits are noticed.
            let next = recipes
                .iter()
                .filter_map(|r| r.next_fire_after(now))
                .min();
            let sleep_ms = match next {
                Some(t) => (t.timestamp_millis() - now.timestamp_millis()).clamp(1_000, 60_000),
                None => 60_000,
            };
            tokio::time::sleep(Duration::from_millis(sleep_ms as u64)).await;
        }
    });
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_for_resolves_local_alias() {
        let r = Recipe {
            name: "x".into(),
            slug: "x".into(),
            path: None,
            trigger: TriggerKind::Manual,
            schedule: None,
            match_glob: None,
            tag: None,
            prompt: "".into(),
            allow_write: false,
            write_cap: 1,
            max_seconds: 300,
            max_cost_usd: 1.0,
            provider: "local".into(),
            model: "qwen2.5:1.5b".into(),
            base_url: None,
            tools: vec![],
            write_mode: WriteMode::Branch,
            output: None,
        };
        assert_eq!(provider_for(&r), "ollama");
    }

    #[test]
    fn a_recipe_with_no_provider_runs_on_the_model_from_ai_settings() {
        let recipe = |provider: &str, model: &str, base_url: Option<&str>| Recipe {
            name: "x".into(),
            slug: "x".into(),
            path: None,
            trigger: TriggerKind::Manual,
            schedule: None,
            match_glob: None,
            tag: None,
            prompt: "".into(),
            allow_write: false,
            write_cap: 1,
            max_seconds: 300,
            max_cost_usd: 1.0,
            provider: provider.into(),
            model: model.into(),
            base_url: base_url.map(str::to_string),
            tools: vec![],
            write_mode: WriteMode::Branch,
            output: None,
        };
        let chosen = DefaultAi {
            provider: "openai".into(),
            model: "gpt-5.6".into(),
            base_url: Some("https://proxy.example/v1".into()),
        };
        let run = |r: &Recipe, d: Option<&DefaultAi>| {
            let a = resolve_ai(r, d);
            (a.provider, a.model, a.base_url)
        };

        // The bundled recipes name no provider: they follow AI settings.
        assert_eq!(
            run(&recipe("", "", None), Some(&chosen)),
            ("openai".into(), "gpt-5.6".into(), Some("https://proxy.example/v1".into()))
        );
        // The recipe's own model wins; the provider still comes from settings.
        assert_eq!(
            run(&recipe("", "gpt-5.4-mini", None), Some(&chosen)).1,
            "gpt-5.4-mini"
        );
        // A recipe that names its provider is left alone: it does not pick
        // up another provider's model or endpoint.
        assert_eq!(
            run(&recipe("anthropic", "", None), Some(&chosen)),
            ("anthropic".into(), "claude-sonnet-5-5".into(), None)
        );
        assert_eq!(
            run(&recipe("local", "", None), Some(&chosen)),
            ("ollama".into(), "qwen2.5:7b".into(), None)
        );
        assert_eq!(
            run(&recipe("openai", "", Some("http://127.0.0.1:8080/v1")), Some(&chosen)),
            ("openai".into(), "gpt-5.6".into(), Some("http://127.0.0.1:8080/v1".into()))
        );
        // Nothing chosen yet (or an empty report): Anthropic, as before, so
        // the missing-key error names a provider.
        assert_eq!(
            run(&recipe("", "", None), None),
            ("anthropic".into(), "claude-sonnet-5-5".into(), None)
        );
        let blank = DefaultAi { provider: "  ".into(), model: "x".into(), base_url: None };
        assert_eq!(run(&recipe("", "", None), Some(&blank)).0, "anthropic");
        // Settings with a provider but no model: that provider's fallback.
        let no_model = DefaultAi { provider: "openai".into(), model: "".into(), base_url: None };
        assert_eq!(
            run(&recipe("", "", None), Some(&no_model)),
            ("openai".into(), "gpt-5.6".into(), None)
        );
    }

    #[test]
    fn fallback_models_match_the_settings_screen() {
        // Each provider's fallback is the default the settings screen
        // offers, so a recipe never sends one provider another's model.
        let ts = include_str!("../../src/lib/ai-providers.ts");
        let mut checked = 0;
        let mut id: Option<String> = None;
        for line in ts.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("id: '") {
                id = rest.split('\'').next().map(str::to_string);
            } else if let Some(rest) = line.strip_prefix("defaultModel: '") {
                let model = rest.split('\'').next().unwrap_or("");
                let Some(provider) = id.take() else { continue };
                // Ollama runs a bigger model for agents than for the editor's
                // quick actions; OpenAI-compatible servers and aggregators
                // that route by name are left to the user.
                if model.is_empty() || matches!(provider.as_str(), "ollama" | "openrouter") {
                    continue;
                }
                assert_eq!(fallback_model(&provider), model, "provider {provider}");
                checked += 1;
            }
        }
        assert!(checked >= 15, "only {checked} providers read from ai-providers.ts");
        assert_eq!(fallback_model("claude"), "claude-sonnet-5-5");
        assert_eq!(fallback_model("ollama"), "qwen2.5:7b");
        assert_eq!(fallback_model("openai-compat"), "gpt-5.6");
    }

    #[test]
    fn provider_for_passes_through_other() {
        let r = Recipe {
            name: "x".into(),
            slug: "x".into(),
            path: None,
            trigger: TriggerKind::Manual,
            schedule: None,
            match_glob: None,
            tag: None,
            prompt: "".into(),
            allow_write: false,
            write_cap: 1,
            max_seconds: 300,
            max_cost_usd: 1.0,
            provider: "anthropic".into(),
            model: "claude".into(),
            base_url: None,
            tools: vec![],
            write_mode: WriteMode::Branch,
            output: None,
        };
        assert_eq!(provider_for(&r), "anthropic");
    }
}
