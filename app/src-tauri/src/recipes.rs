//! v4.0 Pillar 2 — Agent Recipes (schema + parser + loader + watcher).
//!
//! Recipes are declarative agent jobs persisted as YAML files in the
//! workspace at `<workspace>/.solomd/agents/<slug>.yml`. Each file
//! describes:
//!
//!   * a trigger (`schedule` / `on-save` / `on-commit` / `on-tag-add` /
//!     `manual`)
//!   * a glob `match:` (or `tag:`) that filters which events fire it
//!   * a free-text prompt with `{{date:…}}` / `{{trigger.path}}` / etc.
//!     interpolation
//!   * provider + model + tool allow-list + write cap + allow-write flag
//!
//! This module owns:
//!   - `Recipe` (the parsed struct) + `parse_recipe` (validating loader)
//!   - `load_recipes(workspace)` — disk → `Vec<Recipe>` for the active
//!     workspace
//!   - the file-watcher used by `recipe_runner` so edits in
//!     `.solomd/agents/` re-load without an app restart
//!   - the variable-interpolation routine `Recipe::variables_resolve`
//!
//! Spec lives in `/tmp/solomd-v4-contracts.md` §C4 (and `docs/roadmap.md`
//! Pillar 2). Re-read C4 before changing the schema — the recipe runner
//! and the Settings UI both rely on the exact field names below.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike, Local, NaiveDate, TimeZone, Utc};
use cron::Schedule as CronSchedule;
use globset::{Glob, GlobMatcher};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// C4.1 — write-cap upper bound. Treated as a hard ceiling; recipes that
// declare a value above this clamp at parse time so a runaway prompt
// can't fork-bomb the vault.
// ---------------------------------------------------------------------------
pub const WRITE_CAP_MAX: u32 = 50;
pub const WRITE_CAP_DEFAULT: u32 = 5;

// ---------------------------------------------------------------------------
// Tool allow-list — must stay in sync with C3.1. Duplicated locally
// because P1 hasn't merged the canonical `agent_tool_*` registry yet;
// we'll dedupe at merge time.
// ---------------------------------------------------------------------------
pub const KNOWN_TOOLS: &[&str] = &[
    "list_notes",
    "read_note",
    "search",
    "get_backlinks",
    "list_tags",
    "get_outline",
    "autogit_log",
    "autogit_diff",
    "write_note",
    "append_to_note",
    "read_agent_trace",
    // Prodigy Brain memory tools — implemented in `brain_tools.rs`.
    "list_open_loops",
    "list_opportunities",
    "get_goal_context",
    "build_context_pack",
    "list_review_queue",
    "get_daily_brief",
    "list_people",
    "get_person_brief",
    "create_capture",
    "create_commitment",
    "create_opportunity",
    "set_memory_status",
];
pub const WRITE_TOOLS: &[&str] = &[
    "write_note",
    "append_to_note",
    // Prodigy Brain memory tools — implemented in `brain_tools.rs`.
    "create_capture",
    "create_commitment",
    "create_opportunity",
    "set_memory_status",
];

/// The only write tools an on-change recipe may hold. Both file a new note
/// under `brain/`, and nothing under `brain/` ever triggers on-change, so
/// an on-change run cannot produce a change that triggers on-change.
pub const ON_CHANGE_WRITE_TOOLS: &[&str] = &["create_commitment", "create_opportunity"];

pub fn read_only_tools() -> Vec<String> {
    KNOWN_TOOLS
        .iter()
        .filter(|t| !WRITE_TOOLS.contains(t))
        .map(|s| s.to_string())
        .collect()
}

/// Every known tool, read and write. The default for a recipe that sets
/// `allow-write: true` without listing `tools:`.
pub fn all_tools() -> Vec<String> {
    KNOWN_TOOLS.iter().map(|s| s.to_string()).collect()
}

// ---------------------------------------------------------------------------
// Recipe schema (C4)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TriggerKind {
    Schedule,
    OnSave,
    OnCommit,
    OnTagAdd,
    Manual,
    /// Any change to a matching note, whoever made it. Fed by the file
    /// watcher; see `on_change.rs`.
    OnChange,
}

impl TriggerKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            TriggerKind::Schedule => "schedule",
            TriggerKind::OnSave => "on-save",
            TriggerKind::OnCommit => "on-commit",
            TriggerKind::OnTagAdd => "on-tag-add",
            TriggerKind::Manual => "manual",
            TriggerKind::OnChange => "on-change",
        }
    }
}

/// How a recipe's writes reach the vault.
///
/// `Branch` is the original behaviour: the run works on its own Git branch
/// and the user accepts or rejects the result. `Zone` writes straight into
/// the vault, but only inside the agent zone (`brain/` and `inbox/`), and
/// keeps a journal so the run can be undone. See `agent_zone.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WriteMode {
    #[default]
    Branch,
    Zone,
}

/// Wire-format struct mirrored 1:1 with the YAML file. We deserialize into
/// this with a permissive shape and then validate / normalize into
/// [`Recipe`]. Doing it in two phases lets us emit a useful error message
/// at the schema level (missing `trigger`, bad enum, etc.) before we try
/// to compile the cron / glob.
#[derive(Debug, Clone, Deserialize)]
struct RecipeRaw {
    name: String,
    trigger: String,
    #[serde(default)]
    schedule: Option<String>,
    #[serde(default)]
    #[serde(rename = "match")]
    match_glob: Option<String>,
    #[serde(default)]
    tag: Option<String>,
    prompt: String,
    #[serde(default, rename = "allow-write")]
    allow_write: bool,
    #[serde(default, rename = "write-cap")]
    write_cap: Option<u32>,
    #[serde(default, rename = "max-seconds")]
    max_seconds: Option<u64>,
    #[serde(default, rename = "max-cost-usd")]
    max_cost_usd: Option<f64>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    tools: Option<Vec<String>>,
    #[serde(default, rename = "write-mode")]
    write_mode: Option<String>,
    #[serde(default)]
    output: Option<String>,
}

/// Validated, runtime-ready recipe. Constructed via [`parse_recipe`] from a
/// YAML string OR via [`load_recipes`] from disk.
#[derive(Debug, Clone, Serialize)]
pub struct Recipe {
    /// Display name from `name:`.
    pub name: String,
    /// `kebab-case` slug derived from `name` — used for branch names and
    /// the YAML filename when a recipe is created via the wizard.
    pub slug: String,
    /// Absolute path to the source `.yml` file (None when parsed from a
    /// string in tests).
    pub path: Option<PathBuf>,
    pub trigger: TriggerKind,
    /// Cron expression (for `schedule` triggers). Always parseable —
    /// validation rejects unparseable strings up-front.
    pub schedule: Option<String>,
    pub match_glob: Option<String>,
    pub tag: Option<String>,
    pub prompt: String,
    pub allow_write: bool,
    pub write_cap: u32,
    /// The run is stopped, between steps, once it has taken this long…
    pub max_seconds: u64,
    /// …or has cost about this much (where the model's price is known).
    pub max_cost_usd: f64,
    /// `claude` / `openai` / `anthropic` / `ollama` / `local` (alias of
    /// ollama, P5 contract). Empty = use the user's default AI provider.
    pub provider: String,
    pub model: String,
    pub base_url: Option<String>,
    pub tools: Vec<String>,
    /// `write-mode:` in the YAML. Defaults to `branch`.
    pub write_mode: WriteMode,
    /// `output:` in the YAML: a note under `brain/` or `inbox/` where the
    /// app saves the model's final answer. May contain `{{date:...}}`. With
    /// this a recipe needs no write tool, so it also works on a model that
    /// cannot call tools.
    pub output: Option<String>,
}

impl Recipe {
    /// Slugify a recipe name into a filesystem-safe ASCII handle.
    /// `Weekly review` → `weekly-review`; non-ASCII chars become hex
    /// nibbles so two CJK names don't collide on disk.
    pub fn slugify(name: &str) -> String {
        let mut out = String::with_capacity(name.len());
        let mut last_dash = false;
        for c in name.chars() {
            if c.is_ascii_alphanumeric() {
                out.push(c.to_ascii_lowercase());
                last_dash = false;
            } else if c.is_whitespace() || c == '-' || c == '_' {
                if !last_dash && !out.is_empty() {
                    out.push('-');
                    last_dash = true;
                }
            } else {
                // Non-ASCII (CJK, emoji, etc.) — encode each codepoint as
                // a short hex pair so distinct chars stay distinct without
                // smuggling unsafe bytes into the path.
                for b in (c as u32).to_be_bytes() {
                    if b != 0 {
                        out.push_str(&format!("{:02x}", b));
                    }
                }
                last_dash = false;
            }
        }
        let trimmed = out.trim_matches('-').to_string();
        if trimmed.is_empty() {
            "recipe".to_string()
        } else {
            trimmed
        }
    }

    /// Compile the `match:` glob into a [`GlobMatcher`]. Returns `None`
    /// when the recipe has no glob (e.g. `manual` or `schedule` triggers
    /// without a path filter).
    pub fn compiled_match(&self) -> Option<GlobMatcher> {
        self.match_glob
            .as_ref()
            .and_then(|g| Glob::new(g).ok().map(|g| g.compile_matcher()))
    }

    /// Apply C4.1 token interpolation to a prompt string. Unknown
    /// `{{tokens}}` are passed through verbatim — the user is allowed to
    /// embed literals like `{{example}}` in their prompts.
    #[allow(dead_code)]
    pub fn variables_resolve(prompt: &str, ctx: &TriggerCtx) -> String {
        resolve_variables(prompt, ctx)
    }

    /// Convenience — runs `variables_resolve` against this recipe's own
    /// prompt.
    pub fn resolved_prompt(&self, ctx: &TriggerCtx) -> String {
        resolve_variables(&self.prompt, ctx)
    }

    /// `output:` with its variables filled in.
    pub fn resolved_output(&self, ctx: &TriggerCtx) -> Option<String> {
        self.output.as_deref().map(|o| resolve_variables(o, ctx))
    }

    /// Does the prompt use `{{name}}`? The runner asks before it does the
    /// work of producing a value that only some recipes want.
    pub fn uses_var(&self, name: &str) -> bool {
        let mut rest = self.prompt.as_str();
        while let Some(open) = rest.find("{{") {
            let after = &rest[open + 2..];
            let Some(close) = after.find("}}") else { break };
            if after[..close].trim() == name {
                return true;
            }
            rest = &after[close + 2..];
        }
        false
    }

    /// Compute the next fire time for a schedule recipe given a reference
    /// instant. The cron expression is read in the machine's **local**
    /// time zone: `30 7 * * *` means half past seven where the user is,
    /// which is what someone writing "daily brief at 07:30" expects. The
    /// result is returned as UTC so callers can compare instants.
    /// Returns `None` for non-schedule triggers or when the expression has
    /// no future occurrences.
    pub fn next_fire_after(&self, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        self.next_fire_in(after, &Local)
    }

    /// [`Recipe::next_fire_after`] with the time zone made explicit, so
    /// tests do not depend on the machine they run on.
    pub fn next_fire_in<Tz: TimeZone>(
        &self,
        after: DateTime<Utc>,
        tz: &Tz,
    ) -> Option<DateTime<Utc>> {
        let sched = self.cron_schedule()?;
        sched
            .after(&after.with_timezone(tz))
            .next()
            .map(|d| d.with_timezone(&Utc))
    }

    /// The most recent scheduled instant at or before `now`, reading the
    /// cron expression in `tz`. This is what lets the scheduler notice a
    /// run it missed while the app was closed.
    pub fn prev_fire_in<Tz: TimeZone>(
        &self,
        now: DateTime<Utc>,
        tz: &Tz,
    ) -> Option<DateTime<Utc>> {
        let sched = self.cron_schedule()?;
        // Start one second ahead and walk backwards: the first instant we
        // meet that is not in the future is the answer. At most two steps.
        let start = (now + chrono::Duration::seconds(1)).with_timezone(tz);
        let mut it = sched.after(&start);
        loop {
            let candidate = it.next_back()?.with_timezone(&Utc);
            if candidate <= now {
                return Some(candidate);
            }
        }
    }

    fn cron_schedule(&self) -> Option<CronSchedule> {
        if self.trigger != TriggerKind::Schedule {
            return None;
        }
        normalize_cron(self.schedule.as_deref()?).parse().ok()
    }
}

/// Context passed to the prompt interpolator + the runner. Populated by
/// the trigger that fires a recipe.
#[derive(Debug, Clone, Default)]
pub struct TriggerCtx {
    pub workspace: PathBuf,
    /// File path that triggered the run, if any (relative to workspace).
    pub trigger_path: Option<String>,
    /// Commit SHA (for on-commit trigger).
    pub trigger_sha: Option<String>,
    /// Tag name (for on-tag-add trigger).
    pub trigger_tag: Option<String>,
    /// Override `now` for tests; production callers pass `None` and we use
    /// the current wall clock.
    pub now: Option<DateTime<Utc>>,
    /// Values the runner worked out for this run, by variable name. For
    /// example `brief`: today's brief as assembled by code.
    pub vars: BTreeMap<String, String>,
}

// ---------------------------------------------------------------------------
// Variable interpolation (C4.1)
// ---------------------------------------------------------------------------

/// Pure-Rust mini template engine. We don't pull in `tera` / `handlebars`
/// for two reasons: (a) we need exactly four tokens, (b) keeping the
/// surface tiny means a malicious recipe can't suddenly access an
/// inherited helper. Unknown tokens pass through verbatim per C4.1.
fn resolve_variables(input: &str, ctx: &TriggerCtx) -> String {
    let now: DateTime<Utc> = ctx.now.unwrap_or_else(Utc::now);
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // Look for `{{`. If not found, copy the rest and stop.
        if i + 1 < bytes.len() && bytes[i] == b'{' && bytes[i + 1] == b'{' {
            // Find matching `}}` — bounded by 256 chars to prevent
            // pathological inputs from scanning to EOF on every `{{`.
            let search_end = (i + 256).min(bytes.len().saturating_sub(1));
            let mut close = None;
            let mut j = i + 2;
            while j < search_end {
                if bytes[j] == b'}' && bytes[j + 1] == b'}' {
                    close = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(close_idx) = close {
                let token = &input[i + 2..close_idx];
                if let Some(replacement) = resolve_token(token.trim(), ctx, now) {
                    out.push_str(&replacement);
                } else {
                    // Unknown — copy the literal `{{token}}` so the user's
                    // own placeholders survive untouched.
                    out.push_str(&input[i..close_idx + 2]);
                }
                i = close_idx + 2;
                continue;
            }
        }
        // Default — copy one byte. We're operating on UTF-8, but `{`
        // / `}` are single bytes so this is safe.
        let next = next_char_boundary(input, i);
        out.push_str(&input[i..next]);
        i = next;
    }
    out
}

/// UTF-8 boundary helper — moves past a single codepoint starting at `i`.
fn next_char_boundary(s: &str, i: usize) -> usize {
    let bytes = s.as_bytes();
    let mut j = i + 1;
    while j < bytes.len() && (bytes[j] & 0b1100_0000) == 0b1000_0000 {
        j += 1;
    }
    j
}

fn resolve_token(token: &str, ctx: &TriggerCtx, now: DateTime<Utc>) -> Option<String> {
    if let Some(fmt) = token.strip_prefix("date:") {
        return Some(format_date(now, fmt.trim()));
    }
    match token {
        // The short forms are accepted because the bundled cookbook and
        // most hand-written recipes use them; before this they reached the
        // model as the literal text `{{path}}`.
        "trigger.path" | "path" => Some(ctx.trigger_path.clone().unwrap_or_default()),
        "trigger.sha" | "sha" => Some(ctx.trigger_sha.clone().unwrap_or_default()),
        "trigger.tag" | "tag" => Some(ctx.trigger_tag.clone().unwrap_or_default()),
        "workspace" => Some(ctx.workspace.to_string_lossy().to_string()),
        other => ctx.vars.get(other).cloned(),
    }
}

/// Format `now` per C4.1's compact format language. We accept:
///   - `YYYY` / `YY` / `MM` / `DD`
///   - `WW` (ISO week number, zero-padded to 2 digits)
///   - `HH` / `mm` / `ss`
///   - any literal character (so `YYYY-MM-DD` works as expected)
///
/// We render in the workspace's *local* timezone — users intuitively
/// expect "today's daily note" to mean their local date, even when the
/// recipe runs at midnight UTC. That said, the ISO week is always
/// computed from the local date as well; mixing UTC + local week numbers
/// is more confusing than the rare midnight-edge case.
fn format_date(now: DateTime<Utc>, fmt: &str) -> String {
    let local: DateTime<Local> = now.with_timezone(&Local);
    let local_naive: NaiveDate = local.date_naive();

    // Walk the format string. We use a hand-rolled scanner because
    // chrono's `format()` uses `%Y` / `%m` / `%V` etc., not `YYYY` style,
    // and the spec is the simpler form.
    let mut out = String::with_capacity(fmt.len() + 4);
    let chars: Vec<char> = fmt.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let rem = &chars[i..];
        if starts_with(rem, "YYYY") {
            out.push_str(&format!("{:04}", local.year()));
            i += 4;
        } else if starts_with(rem, "YY") {
            out.push_str(&format!("{:02}", local.year() % 100));
            i += 2;
        } else if starts_with(rem, "MM") {
            out.push_str(&format!("{:02}", local.month()));
            i += 2;
        } else if starts_with(rem, "DD") {
            out.push_str(&format!("{:02}", local.day()));
            i += 2;
        } else if starts_with(rem, "WW") {
            // ISO 8601 week number — chrono provides it via `iso_week()`.
            out.push_str(&format!("{:02}", local_naive.iso_week().week()));
            i += 2;
        } else if starts_with(rem, "HH") {
            out.push_str(&format!("{:02}", local.hour()));
            i += 2;
        } else if starts_with(rem, "mm") {
            out.push_str(&format!("{:02}", local.minute()));
            i += 2;
        } else if starts_with(rem, "ss") {
            out.push_str(&format!("{:02}", local.second()));
            i += 2;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn starts_with(haystack: &[char], needle: &str) -> bool {
    let n: Vec<char> = needle.chars().collect();
    if haystack.len() < n.len() {
        return false;
    }
    haystack[..n.len()] == n[..]
}

// chrono::Timelike isn't imported by default — we use it explicitly here
// via a use *inside* the impl block to keep the public surface tidy.
use chrono::Timelike;

// ---------------------------------------------------------------------------
// Parsing + validation
// ---------------------------------------------------------------------------

/// Normalise a cron expression to the form the `cron` crate expects.
///
/// Standard Vixie cron is 5 fields: `min hour dom mon dow`. The `cron`
/// crate accepts 6 (with leading seconds) or 7 (with trailing year)
/// fields. C4's spec quotes 5-field syntax (`"0 18 * * SUN"`) so we
/// transparently prepend a `0` for seconds when a 5-field expression
/// arrives. Leaves 6/7-field input untouched. We never mutate the
/// original `recipe.schedule` field — the user-facing form keeps their
/// canonical 5-field syntax intact in the YAML on disk.
fn normalize_cron(expr: &str) -> String {
    let trimmed = expr.trim();
    let n = trimmed.split_whitespace().count();
    if n == 5 {
        format!("0 {trimmed}")
    } else {
        trimmed.to_string()
    }
}

/// Parse a YAML string into a validated [`Recipe`]. Returns a human-
/// readable error message ready to surface in a toast.
pub fn parse_recipe(source: &str, path: Option<PathBuf>) -> Result<Recipe, String> {
    let raw: RecipeRaw = serde_yaml::from_str(source)
        .map_err(|e| format!("recipe yaml: {e}"))?;
    validate_recipe(raw, path)
}

fn validate_recipe(raw: RecipeRaw, path: Option<PathBuf>) -> Result<Recipe, String> {
    if raw.name.trim().is_empty() {
        return Err("recipe: name is required".into());
    }
    let trigger = match raw.trigger.as_str() {
        "schedule" => TriggerKind::Schedule,
        "on-save" => TriggerKind::OnSave,
        "on-commit" => TriggerKind::OnCommit,
        "on-tag-add" => TriggerKind::OnTagAdd,
        "manual" => TriggerKind::Manual,
        "on-change" => TriggerKind::OnChange,
        other => {
            return Err(format!(
                "recipe '{}': unknown trigger '{other}' (expected one of: schedule, on-save, on-commit, on-tag-add, on-change, manual)",
                raw.name
            ))
        }
    };

    // schedule trigger requires a parseable cron expression.
    if trigger == TriggerKind::Schedule {
        let s = raw
            .schedule
            .as_deref()
            .ok_or_else(|| format!("recipe '{}': schedule trigger requires `schedule:`", raw.name))?;
        if normalize_cron(s).parse::<CronSchedule>().is_err() {
            return Err(format!(
                "recipe '{}': invalid cron expression `{s}` — expected standard 5-field cron (min hour dom mon dow) or 6/7-field with seconds/year",
                raw.name
            ));
        }
    }

    // on-save / on-commit / on-change require a glob.
    if matches!(
        trigger,
        TriggerKind::OnSave | TriggerKind::OnCommit | TriggerKind::OnChange
    ) {
        let g = raw
            .match_glob
            .as_deref()
            .ok_or_else(|| format!("recipe '{}': {} trigger requires `match:`", raw.name, trigger.as_str()))?;
        Glob::new(g).map_err(|e| format!("recipe '{}': bad glob `{g}`: {e}", raw.name))?;
    }

    // on-tag-add requires both a tag and a glob (so we know which files to scan).
    if trigger == TriggerKind::OnTagAdd {
        if raw.tag.as_deref().map(|s| s.trim()).unwrap_or("").is_empty() {
            return Err(format!("recipe '{}': on-tag-add trigger requires `tag:`", raw.name));
        }
        // `match:` is optional for on-tag-add — falls back to `**/*.md`.
        if let Some(g) = raw.match_glob.as_deref() {
            Glob::new(g).map_err(|e| format!("recipe '{}': bad glob `{g}`: {e}", raw.name))?;
        }
    }

    // Validate tools allow-list against C3.1.
    // A recipe that asks for write access but does not name its tools gets
    // every tool. It used to get the read-only set, so a recipe written as
    // "allow-write: true, save the result to X" could never save anything
    // and gave no error. Naming `tools:` still narrows the list.
    let tools = match raw.tools {
        Some(t) => t,
        None if raw.allow_write => all_tools(),
        None => read_only_tools(),
    };
    for t in &tools {
        // `mcp__<server>__<tool>` names a tool of a server the user
        // connected. Naming it here does not allow it: the run checks that
        // the user ticked it in the app.
        if !KNOWN_TOOLS.contains(&t.as_str()) && !super::mcp_client::valid_id(t) {
            return Err(format!(
                "recipe '{}': unknown tool '{t}' (allowed: {}, or an outside tool as mcp__<server>__<tool>)",
                raw.name,
                KNOWN_TOOLS.join(", ")
            ));
        }
    }

    // write tools require allow-write: true.
    let mut have_write_tool = false;
    for t in &tools {
        if WRITE_TOOLS.contains(&t.as_str()) {
            have_write_tool = true;
        }
    }
    if have_write_tool && !raw.allow_write {
        return Err(format!(
            "recipe '{}': tools list includes a write tool ({}) but `allow-write` is false",
            raw.name,
            WRITE_TOOLS
                .iter()
                .filter(|t| tools.contains(&t.to_string()))
                .copied()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    // Cap write-cap at WRITE_CAP_MAX (50 per C4).
    let mut write_cap = raw.write_cap.unwrap_or(WRITE_CAP_DEFAULT);
    if write_cap > WRITE_CAP_MAX {
        write_cap = WRITE_CAP_MAX;
    }

    // A run always has a time limit and a cost limit; a recipe can only
    // move them within a ceiling.
    let max_seconds = raw
        .max_seconds
        .unwrap_or(super::outbound::MAX_SECONDS_DEFAULT)
        .clamp(10, super::outbound::MAX_SECONDS_CEILING);
    let max_cost_usd = match raw.max_cost_usd {
        Some(c) if c.is_finite() && c > 0.0 => c.min(super::outbound::MAX_COST_USD_CEILING),
        _ => super::outbound::MAX_COST_USD_DEFAULT,
    };

    let slug = Recipe::slugify(&raw.name);
    let write_mode = match raw.write_mode.as_deref().map(str::trim) {
        None | Some("") | Some("branch") => WriteMode::Branch,
        Some("zone") => WriteMode::Zone,
        Some(other) => {
            return Err(format!(
                "recipe '{}': write-mode must be `branch` or `zone`, got `{other}`",
                raw.name
            ))
        }
    };

    // An on-change recipe is triggered by notes changing, so it must not be
    // able to change a note that triggers it. Two rules make a loop
    // impossible by construction, rather than by bookkeeping at run time:
    //   - it writes directly into the agent zone, never on a review branch
    //     (a branch run refuses a vault with uncommitted changes, and a note
    //     that has just changed is exactly that, so it would never start);
    //   - its only write tools are the ones that file under brain/.
    if trigger == TriggerKind::OnChange {
        if write_mode != WriteMode::Zone {
            return Err(format!(
                "recipe '{}': on-change trigger requires `write-mode: zone`",
                raw.name
            ));
        }
        if let Some(bad) = tools.iter().find(|t| {
            WRITE_TOOLS.contains(&t.as_str()) && !ON_CHANGE_WRITE_TOOLS.contains(&t.as_str())
        }) {
            return Err(format!(
                "recipe '{}': an on-change recipe may only write with {} (found `{bad}`). List `tools:` explicitly.",
                raw.name,
                ON_CHANGE_WRITE_TOOLS.join(" / ")
            ));
        }
        // The Ollama path is a plain text chat: no tool is ever called, the
        // run still ends "ok", and on-change would then record every note
        // as processed with nothing filed. Refuse the combination outright.
        let provider = raw.provider.as_deref().unwrap_or("").trim().to_ascii_lowercase();
        if provider == "ollama" || provider == "local" {
            return Err(format!(
                "recipe '{}': on-change needs a provider that can call tools; `provider: {provider}` is text-only. Use a cloud provider, or `openai-compat` for a local server.",
                raw.name
            ));
        }
    }

    // `output:` — the app saves the model's answer itself. It goes through
    // the same fence as any zone write, so the same conditions apply, and
    // the folder is checked here so a typo fails when the recipe is loaded
    // rather than at 07:30.
    let output = match raw.output.as_deref().map(str::trim).filter(|o| !o.is_empty()) {
        None => None,
        Some(out) => {
            if write_mode != WriteMode::Zone || !raw.allow_write {
                return Err(format!(
                    "recipe '{}': `output:` requires `allow-write: true` and `write-mode: zone`",
                    raw.name
                ));
            }
            if trigger == TriggerKind::OnChange {
                return Err(format!(
                    "recipe '{}': `output:` cannot be used with an on-change trigger",
                    raw.name
                ));
            }
            let path = out.replace('\\', "/");
            let mut segments = path.split('/');
            let first = segments.next().unwrap_or("");
            let in_zone = ["brain", "inbox"].iter().any(|d| first.eq_ignore_ascii_case(d))
                && segments.clone().count() > 0;
            if !in_zone
                || !path.to_ascii_lowercase().ends_with(".md")
                || path.split('/').any(|s| s.is_empty() || s == "..")
            {
                return Err(format!(
                    "recipe '{}': `output:` must be a .md note under brain/ or inbox/, got {out:?}",
                    raw.name
                ));
            }
            Some(path)
        }
    };

    Ok(Recipe {
        name: raw.name,
        slug,
        path,
        trigger,
        schedule: raw.schedule,
        match_glob: raw.match_glob,
        tag: raw.tag,
        prompt: raw.prompt,
        allow_write: raw.allow_write,
        write_cap,
        max_seconds,
        max_cost_usd,
        provider: raw.provider.unwrap_or_default(),
        model: raw.model.unwrap_or_default(),
        base_url: raw.base_url,
        tools,
        write_mode,
        output,
    })
}

/// Round-trip a Recipe back to YAML text. Used by the New Recipe wizard
/// when it materialises the file the user just described in a form. We
/// emit fields in the canonical order from C4 so generated files match
/// hand-written ones a user might compare against.
#[allow(dead_code)]
pub fn recipe_to_yaml(recipe: &Recipe) -> String {
    let mut map: BTreeMap<String, serde_yaml::Value> = BTreeMap::new();
    map.insert("name".into(), recipe.name.clone().into());
    map.insert("trigger".into(), recipe.trigger.as_str().to_string().into());
    if let Some(s) = &recipe.schedule {
        map.insert("schedule".into(), s.clone().into());
    }
    if let Some(g) = &recipe.match_glob {
        map.insert("match".into(), g.clone().into());
    }
    if let Some(t) = &recipe.tag {
        map.insert("tag".into(), t.clone().into());
    }
    map.insert("prompt".into(), recipe.prompt.clone().into());
    map.insert("allow-write".into(), recipe.allow_write.into());
    map.insert(
        "write-cap".into(),
        serde_yaml::Value::Number((recipe.write_cap as u64).into()),
    );
    // Written only when the recipe moved them off the defaults.
    if recipe.max_seconds != super::outbound::MAX_SECONDS_DEFAULT {
        map.insert("max-seconds".into(), serde_yaml::Value::Number(recipe.max_seconds.into()));
    }
    if (recipe.max_cost_usd - super::outbound::MAX_COST_USD_DEFAULT).abs() > 1e-9 {
        map.insert("max-cost-usd".into(), serde_yaml::Value::Number(recipe.max_cost_usd.into()));
    }
    if !recipe.provider.is_empty() {
        map.insert("provider".into(), recipe.provider.clone().into());
    }
    if !recipe.model.is_empty() {
        map.insert("model".into(), recipe.model.clone().into());
    }
    if let Some(b) = &recipe.base_url {
        map.insert("base_url".into(), b.clone().into());
    }
    // Always written, even when empty: `tools: []` means no tools, while a
    // missing key means the default set.
    let tools: Vec<serde_yaml::Value> = recipe.tools.iter().map(|t| t.clone().into()).collect();
    map.insert("tools".into(), serde_yaml::Value::Sequence(tools));
    if recipe.write_mode == WriteMode::Zone {
        map.insert("write-mode".into(), "zone".to_string().into());
    }
    if let Some(o) = &recipe.output {
        map.insert("output".into(), o.clone().into());
    }
    serde_yaml::to_string(&map).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------

/// Path to the `.solomd/agents/` directory inside `workspace`. Created on
/// the fly when the user saves their first recipe — we don't auto-create
/// it on app start because the watcher tolerates a missing dir.
pub fn agents_dir(workspace: &Path) -> PathBuf {
    workspace.join(".solomd").join("agents")
}

/// Scan `<workspace>/.solomd/agents/*.yml` (and `.yaml`) and return every
/// recipe that parses successfully. Bad recipes get logged via the
/// returned `errors` Vec rather than aborting the whole load — one
/// broken file shouldn't disable the others.
pub fn load_recipes(workspace: &Path) -> (Vec<Recipe>, Vec<String>) {
    let mut recipes = Vec::new();
    let mut errors = Vec::new();
    let dir = agents_dir(workspace);
    let entries = match fs::read_dir(&dir) {
        Ok(it) => it,
        Err(_) => return (recipes, errors),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase);
        // `.example` files (sample recipes that ship with the app) are
        // intentionally skipped so they don't auto-fire.
        let is_yaml = matches!(ext.as_deref(), Some("yml") | Some("yaml"));
        if !is_yaml {
            continue;
        }
        let raw = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                errors.push(format!("{}: {e}", path.display()));
                continue;
            }
        };
        match parse_recipe(&raw, Some(path.clone())) {
            Ok(r) => recipes.push(r),
            Err(e) => errors.push(format!("{}: {e}", path.display())),
        }
    }
    // Deterministic ordering for the UI list.
    recipes.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    (recipes, errors)
}

// ---------------------------------------------------------------------------
// Schedule state — which scheduled runs this device has already dealt with
// ---------------------------------------------------------------------------
//
// The scheduler used to keep nothing: it slept until the next cron instant
// and fired whichever single recipe was soonest. A run scheduled while the
// app was closed was simply lost, and two recipes due at the same minute
// meant one of them was skipped.
//
// Now each vault has a small JSON file recording, per recipe, the latest
// scheduled instant that has been handled. On every pass the scheduler asks
// "is there a scheduled instant newer than the one I handled?" for every
// schedule recipe. That one question covers the normal case, several
// recipes due together, and catching up after the app was closed — and it
// yields exactly one run however many instants were missed.
//
// The file lives under `.solomd/`, which sync treats as per-device, so two
// machines sharing a vault each keep their own record.

/// How long the scheduler waits before trying a recipe again when its run
/// could not start (for example the vault had uncommitted changes) or is
/// still in flight.
pub const SCHEDULE_RETRY_SECS: i64 = 600;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ScheduleState {
    /// Recipe slug → unix seconds of the latest scheduled instant handled.
    #[serde(default)]
    pub handled: BTreeMap<String, i64>,
    /// Recipe slug → unix seconds before which the recipe must not be
    /// tried again.
    #[serde(default)]
    pub retry_after: BTreeMap<String, i64>,
}

/// One scheduled run that should start now.
#[derive(Debug, Clone, PartialEq)]
pub struct DueRun {
    pub slug: String,
    /// The scheduled instant being honoured (unix seconds). In the past
    /// when the scheduler is catching up.
    pub scheduled_for: i64,
}

impl ScheduleState {
    /// Decide which schedule recipes should start at `now`, and note that
    /// they are starting. Returns the runs plus whether the state changed
    /// (and so needs saving).
    ///
    /// A recipe seen for the first time is recorded but not run: installing
    /// a daily recipe at noon must not fire it for this morning.
    pub fn take_due<Tz: TimeZone>(
        &mut self,
        recipes: &[Recipe],
        now: DateTime<Utc>,
        tz: &Tz,
    ) -> (Vec<DueRun>, bool) {
        let now_s = now.timestamp();
        let mut due = Vec::new();
        let mut changed = false;

        for r in recipes {
            if r.trigger != TriggerKind::Schedule {
                continue;
            }
            let handled = match self.handled.get(&r.slug) {
                Some(h) => *h,
                None => {
                    self.handled.insert(r.slug.clone(), now_s);
                    changed = true;
                    continue;
                }
            };
            let Some(prev) = r.prev_fire_in(now, tz) else {
                continue;
            };
            let prev_s = prev.timestamp();
            if prev_s <= handled {
                continue;
            }
            if self.retry_after.get(&r.slug).copied().unwrap_or(0) > now_s {
                continue;
            }
            self.retry_after
                .insert(r.slug.clone(), now_s + SCHEDULE_RETRY_SECS);
            changed = true;
            due.push(DueRun {
                slug: r.slug.clone(),
                scheduled_for: prev_s,
            });
        }

        // Forget recipes that no longer exist, so the file cannot grow
        // without bound and a recipe that is deleted and later re-installed
        // starts fresh.
        let before = self.handled.len() + self.retry_after.len();
        self.handled
            .retain(|slug, _| recipes.iter().any(|r| &r.slug == slug));
        self.retry_after
            .retain(|slug, _| recipes.iter().any(|r| &r.slug == slug));
        if self.handled.len() + self.retry_after.len() != before {
            changed = true;
        }

        (due, changed)
    }

    /// Record that the run for `scheduled_for` happened.
    pub fn mark_handled(&mut self, slug: &str, scheduled_for: i64) {
        let entry = self.handled.entry(slug.to_string()).or_insert(scheduled_for);
        if scheduled_for > *entry {
            *entry = scheduled_for;
        }
        self.retry_after.remove(slug);
    }
}

/// Where schedule state files are kept. Set once at startup to a folder in
/// the app's own data directory.
static SCHEDULE_STATE_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Keep schedule state outside the vault, in `dir`.
///
/// It must not live in the vault. The state changes on every scheduled run,
/// and a vault under Git does not ignore `.solomd/` by default, so a state
/// file there shows up as an uncommitted change. A recipe that works on a
/// review branch refuses to start while the vault has uncommitted changes:
/// the scheduler's own bookkeeping was blocking the runs it scheduled.
/// Keeping it with the app also makes it per-device whatever the sync
/// settings are.
pub fn set_schedule_state_dir(dir: PathBuf) {
    let _ = SCHEDULE_STATE_DIR.set(dir);
}

/// A short, stable name for a vault path: FNV-1a over the path with
/// separators and letter case normalised, so the same folder always maps to
/// the same file however the path was spelled.
pub fn workspace_key(workspace: &Path) -> String {
    let text = workspace.to_string_lossy().replace('\\', "/").to_lowercase();
    let text = text.trim_start_matches("//?/").trim_end_matches('/');
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

fn legacy_schedule_state_path(workspace: &Path) -> PathBuf {
    workspace.join(".solomd").join("recipe-schedule.json")
}

pub fn schedule_state_path(workspace: &Path) -> PathBuf {
    match SCHEDULE_STATE_DIR.get() {
        Some(dir) => dir.join(format!("{}.json", workspace_key(workspace))),
        // Not configured (unit tests, tools with no app around them): fall
        // back to the vault.
        None => legacy_schedule_state_path(workspace),
    }
}

/// Read the schedule state. A missing or unreadable file is an empty state,
/// which the scheduler treats as "first time seeing every recipe".
pub fn load_schedule_state(workspace: &Path) -> ScheduleState {
    let path = schedule_state_path(workspace);
    let legacy = legacy_schedule_state_path(workspace);
    if path != legacy && legacy.exists() {
        // The state used to be written into the vault. Carry it over if
        // there is no new file yet, then remove it so it stops showing up
        // as a change there.
        if !path.exists() {
            if let Some(dir) = path.parent() {
                let _ = fs::create_dir_all(dir);
            }
            let _ = fs::copy(&legacy, &path);
        }
        let _ = fs::remove_file(&legacy);
    }
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn save_schedule_state(workspace: &Path, state: &ScheduleState) -> Result<(), String> {
    let path = schedule_state_path(workspace);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    }
    let json = serde_json::to_string_pretty(state).map_err(|e| format!("serialise: {e}"))?;
    // Write beside the target and rename, so a crash mid-write cannot leave
    // a half-written file that would reset every recipe to "first sighting".
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &path).map_err(|e| format!("rename {}: {e}", path.display()))
}

static SCHEDULE_FILE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Read, change and save the schedule state as one step. The scheduler loop
/// and the tasks that finish runs both touch the file; the lock keeps one
/// from overwriting the other's change. `f` returns its result plus whether
/// the state changed.
pub fn update_schedule_state<R>(
    workspace: &Path,
    f: impl FnOnce(&mut ScheduleState) -> (R, bool),
) -> R {
    let _guard = SCHEDULE_FILE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut state = load_schedule_state(workspace);
    let (out, changed) = f(&mut state);
    if changed {
        if let Err(e) = save_schedule_state(workspace, &state) {
            eprintln!("recipes: could not save schedule state: {e}");
        }
    }
    out
}

/// Persist a recipe to disk under `agents_dir/<slug>.yml`. Creates the
/// directory if it doesn't exist. Returns the resulting absolute path.
#[allow(dead_code)]
pub fn save_recipe(workspace: &Path, recipe: &Recipe) -> Result<PathBuf, String> {
    let dir = agents_dir(workspace);
    fs::create_dir_all(&dir).map_err(|e| format!("create agents dir: {e}"))?;
    let path = recipe
        .path
        .clone()
        .unwrap_or_else(|| dir.join(format!("{}.yml", recipe.slug)));
    fs::write(&path, recipe_to_yaml(recipe)).map_err(|e| format!("write recipe: {e}"))?;
    Ok(path)
}

/// Delete the recipe file. Idempotent — removing a missing file is OK so
/// the UI doesn't have to special-case the "already deleted in another
/// window" race.
pub fn delete_recipe(workspace: &Path, slug: &str) -> Result<(), String> {
    let dir = agents_dir(workspace);
    for ext in ["yml", "yaml"] {
        let p = dir.join(format!("{slug}.{ext}"));
        if p.exists() {
            fs::remove_file(&p).map_err(|e| format!("delete: {e}"))?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Tag-change detection helper (used by the on-tag-add trigger)
// ---------------------------------------------------------------------------

/// Tags introduced in `after` that weren't present in `before`. Used by
/// the `on-tag-add` trigger to decide whether to fire after a save.
pub fn newly_added_tags(before: &[String], after: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for t in after {
        if !before.iter().any(|b| b == t) {
            out.push(t.clone());
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Run-id minting (C1 §run-id format)
// ---------------------------------------------------------------------------

/// Mint a run id matching the `YYYYMMDD-HHMMSS-<6hex>` format (UTC).
/// Two runs in the same second still get distinct ids thanks to the hex
/// suffix sourced from a process-local counter mixed with the second of
/// the day so successive ids stay readable in `ls`.
pub fn mint_run_id(now: DateTime<Utc>) -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut bytes = [0u8; 3];
    bytes[0] = ((n >> 16) & 0xff) as u8;
    bytes[1] = ((n >> 8) & 0xff) as u8;
    bytes[2] = (n & 0xff) as u8;
    let suffix = hex::encode(bytes);
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}-{}",
        now.year(),
        now.month(),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
        suffix
    )
}

#[allow(dead_code)]
fn _silence_timezone_unused() {
    // `Utc` is implicitly used via `Utc::now()`; touch this so the linter
    // doesn't strip the import in some refactor.
    let _ = Utc.timestamp_opt(0, 0);
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn parse_minimal_schedule() {
        let yaml = r#"
name: Weekly review
trigger: schedule
schedule: "0 18 * * SUN"
prompt: hello
"#;
        let r = parse_recipe(yaml, None).expect("parse");
        assert_eq!(r.trigger, TriggerKind::Schedule);
        assert_eq!(r.schedule.as_deref(), Some("0 18 * * SUN"));
        assert_eq!(r.write_cap, WRITE_CAP_DEFAULT);
        assert!(!r.allow_write);
        // Default tool list = read-only set.
        assert!(r.tools.contains(&"read_note".to_string()));
        assert!(!r.tools.contains(&"write_note".to_string()));
    }

    #[test]
    fn parse_rejects_bad_cron() {
        let yaml = r#"
name: Bad
trigger: schedule
schedule: "every wednesday"
prompt: hi
"#;
        let err = parse_recipe(yaml, None).unwrap_err();
        assert!(err.contains("invalid cron"), "got: {err}");
    }

    #[test]
    fn parse_rejects_unknown_tool() {
        let yaml = r#"
name: Weird
trigger: manual
prompt: hi
tools:
  - read_note
  - launch_nukes
"#;
        let err = parse_recipe(yaml, None).unwrap_err();
        assert!(err.contains("unknown tool"), "got: {err}");
    }

    #[test]
    fn parse_rejects_write_tool_without_allow_write() {
        let yaml = r#"
name: Writes
trigger: manual
prompt: hi
tools:
  - read_note
  - write_note
"#;
        let err = parse_recipe(yaml, None).unwrap_err();
        assert!(err.contains("allow-write"), "got: {err}");
    }

    #[test]
    fn a_run_always_has_a_time_and_a_cost_limit() {
        let base = "name: X\ntrigger: manual\nprompt: hi\n";
        let r = parse_recipe(base, None).expect("parse");
        assert_eq!(r.max_seconds, super::super::outbound::MAX_SECONDS_DEFAULT);
        assert_eq!(r.max_cost_usd, super::super::outbound::MAX_COST_USD_DEFAULT);
        let yaml = recipe_to_yaml(&r);
        assert!(!yaml.contains("max-seconds") && !yaml.contains("max-cost-usd"), "{yaml}");

        let r = parse_recipe(&format!("{base}max-seconds: 45\nmax-cost-usd: 0.05\n"), None).expect("parse");
        assert_eq!((r.max_seconds, r.max_cost_usd), (45, 0.05));
        let again = parse_recipe(&recipe_to_yaml(&r), None).expect("round trip");
        assert_eq!((again.max_seconds, again.max_cost_usd), (45, 0.05));

        // A recipe cannot switch the limits off or lift them past the ceiling.
        let r = parse_recipe(&format!("{base}max-seconds: 0\nmax-cost-usd: -1\n"), None).expect("parse");
        assert_eq!((r.max_seconds, r.max_cost_usd), (10, super::super::outbound::MAX_COST_USD_DEFAULT));
        let r = parse_recipe(&format!("{base}max-seconds: 999999\nmax-cost-usd: 5000\n"), None).expect("parse");
        assert_eq!(
            (r.max_seconds, r.max_cost_usd),
            (super::super::outbound::MAX_SECONDS_CEILING, super::super::outbound::MAX_COST_USD_CEILING)
        );
    }

    #[test]
    fn parse_caps_write_cap_at_50() {
        let yaml = r#"
name: Greedy
trigger: manual
prompt: hi
allow-write: true
write-cap: 9999
tools:
  - write_note
"#;
        let r = parse_recipe(yaml, None).expect("parse");
        assert_eq!(r.write_cap, WRITE_CAP_MAX);
    }

    #[test]
    fn parse_on_change() {
        let good = "name: Catcher\ntrigger: on-change\nmatch: \"{Daily,inbox}/**/*.md\"\nallow-write: true\nwrite-mode: zone\ntools: [read_note, list_open_loops, create_commitment]\nprompt: x\n";
        let r = parse_recipe(good, None).expect("valid on-change recipe");
        assert_eq!(r.trigger, TriggerKind::OnChange);
        assert_eq!(r.trigger.as_str(), "on-change");
        let m = r.compiled_match().expect("glob");
        assert!(m.is_match("inbox/x.md"));
        assert!(m.is_match("Daily/2026/x.md"));
        assert!(!m.is_match("weekly/x.md"));
        // The trigger survives a round trip through YAML.
        assert_eq!(
            parse_recipe(&recipe_to_yaml(&r), None).unwrap().trigger,
            TriggerKind::OnChange
        );

        // It needs a glob, like every path-based trigger.
        let err = parse_recipe(
            "name: C\ntrigger: on-change\nwrite-mode: zone\nprompt: x\n",
            None,
        )
        .unwrap_err();
        assert!(err.contains("requires `match:`"), "{err}");

        // It must write directly into the agent zone.
        for mode in ["", "write-mode: branch\n"] {
            let err = parse_recipe(
                &format!("name: C\ntrigger: on-change\nmatch: \"inbox/**/*.md\"\n{mode}prompt: x\n"),
                None,
            )
            .unwrap_err();
            assert!(err.contains("write-mode: zone"), "{err}");
        }

        // Its write tools are limited to the ones that file under brain/.
        for tool in ["write_note", "append_to_note", "create_capture", "set_memory_status"] {
            let err = parse_recipe(
                &format!("name: C\ntrigger: on-change\nmatch: \"inbox/**/*.md\"\nallow-write: true\nwrite-mode: zone\ntools: [read_note, {tool}]\nprompt: x\n"),
                None,
            )
            .unwrap_err();
            assert!(err.contains(tool), "{tool}: {err}");
        }
        // With no tools listed, a writing recipe would get every tool.
        let err = parse_recipe(
            "name: C\ntrigger: on-change\nmatch: \"inbox/**/*.md\"\nallow-write: true\nwrite-mode: zone\nprompt: x\n",
            None,
        )
        .unwrap_err();
        assert!(err.contains("List `tools:` explicitly"), "{err}");

        // Both filing tools are allowed, and so is a read-only recipe.
        assert!(parse_recipe(
            "name: C\ntrigger: on-change\nmatch: \"inbox/**/*.md\"\nallow-write: true\nwrite-mode: zone\ntools: [read_note, create_commitment, create_opportunity]\nprompt: x\n",
            None
        )
        .is_ok());
        assert!(parse_recipe(
            "name: C\ntrigger: on-change\nmatch: \"inbox/**/*.md\"\nwrite-mode: zone\nprompt: x\n",
            None
        )
        .is_ok());

        // A text-only provider would mark notes processed with nothing filed.
        for provider in ["ollama", "local", "Ollama"] {
            let err = parse_recipe(
                &format!("name: C\ntrigger: on-change\nmatch: \"inbox/**/*.md\"\nwrite-mode: zone\nprovider: {provider}\nprompt: x\n"),
                None,
            )
            .unwrap_err();
            assert!(err.contains("text-only"), "{provider}: {err}");
        }
        assert!(parse_recipe(
            "name: C\ntrigger: on-change\nmatch: \"inbox/**/*.md\"\nwrite-mode: zone\nprovider: openai-compat\nprompt: x\n",
            None
        )
        .is_ok());

        // The other triggers are not affected by the on-change rules.
        assert!(parse_recipe(
            "name: C\ntrigger: on-save\nmatch: \"inbox/**/*.md\"\nallow-write: true\nprompt: x\n",
            None
        )
        .is_ok());

        let err = parse_recipe("name: C\ntrigger: on-chnage\nprompt: x\n", None).unwrap_err();
        assert!(err.contains("on-change"), "the unknown-trigger message lists it: {err}");
    }

    #[test]
    fn the_bundled_commitment_catcher_is_an_on_change_recipe() {
        let r = parse_recipe(include_str!("../cookbook/12-commitment-catcher.yml"), None)
            .expect("bundled catcher parses");
        assert_eq!(r.trigger, TriggerKind::OnChange);
        assert_eq!(r.write_mode, WriteMode::Zone);
        let m = r.compiled_match().expect("glob");
        // A capture from the endpoint lands directly in the inbox folder.
        assert!(m.is_match("inbox/20261130-1412-call-anna.md"));
        assert!(m.is_match("Daily/2026-11-30.md"));
        assert!(!m.is_match("brain/commitments/send-deck.md"));
        // The prompt names the changed note.
        let prompt = r.resolved_prompt(&TriggerCtx {
            workspace: PathBuf::from("/vault"),
            trigger_path: Some("inbox/x.md".into()),
            ..Default::default()
        });
        assert!(prompt.contains("inbox/x.md"), "{prompt}");
        assert!(!prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn output_and_run_variables() {
        let yaml = "name: Daily brief\ntrigger: schedule\nschedule: \"30 7 * * *\"\nallow-write: true\nwrite-mode: zone\ntools: []\noutput: \"brain/briefs/{{date:YYYY-MM-DD}}.md\"\nprompt: |\n  Reword this:\n  {{ brief }}\n  Done {{unknown}}.\n";
        let r = parse_recipe(yaml, None).expect("valid");
        assert!(r.tools.is_empty(), "an explicit empty list means no tools");
        assert!(r.uses_var("brief"));
        assert!(!r.uses_var("date") && !r.uses_var("brie"));

        let mut ctx = TriggerCtx {
            workspace: PathBuf::from("/vault"),
            now: Some(Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap()),
            ..Default::default()
        };
        // Without a value the token is left as it is, like any unknown one.
        assert!(r.resolved_prompt(&ctx).contains("{{ brief }}"));
        ctx.vars.insert("brief".into(), "# Brief\n\n## One thing".into());
        let prompt = r.resolved_prompt(&ctx);
        assert!(prompt.contains("Reword this:\n# Brief\n\n## One thing\n"), "{prompt}");
        assert!(prompt.contains("{{unknown}}"), "{prompt}");
        assert_eq!(r.resolved_output(&ctx).as_deref(), Some("brain/briefs/2026-12-01.md"));

        // Survives the trip back to YAML, including "no tools".
        let again = parse_recipe(&recipe_to_yaml(&r), None).expect("round trip");
        assert!(again.tools.is_empty());
        assert_eq!(again.output, r.output);

        let with = |extra: &str| {
            parse_recipe(
                &format!("name: X\ntrigger: manual\n{extra}prompt: x\n"),
                None,
            )
        };
        // Needs the zone and the write switch.
        for extra in [
            "output: brain/x.md\n",
            "allow-write: true\noutput: brain/x.md\n",
            "write-mode: zone\noutput: brain/x.md\n",
        ] {
            let err = with(extra).unwrap_err();
            assert!(err.contains("requires `allow-write: true` and `write-mode: zone`"), "{extra}: {err}");
        }
        // Only a note inside the zone.
        for bad in ["Daily/x.md", "brain/x.txt", "brain", "brain/../x.md", "/brain/x.md", "notes/brain/x.md", "brain//x.md"] {
            let err = with(&format!("allow-write: true\nwrite-mode: zone\noutput: \"{bad}\"\n")).unwrap_err();
            assert!(err.contains("under brain/ or inbox/"), "{bad}: {err}");
        }
        for good in ["brain/briefs/x.md", "inbox/x.md", "Brain/Reviews/{{date:YYYY-WW}}.md"] {
            assert!(with(&format!("allow-write: true\nwrite-mode: zone\noutput: \"{good}\"\n")).is_ok(), "{good}");
        }
        assert_eq!(with("allow-write: true\nwrite-mode: zone\n").unwrap().output, None);
        // Not for on-change: its only writes are the two filing tools.
        let err = parse_recipe(
            "name: X\ntrigger: on-change\nmatch: \"inbox/**/*.md\"\nallow-write: true\nwrite-mode: zone\ntools: [read_note]\noutput: brain/x.md\nprompt: x\n",
            None,
        )
        .unwrap_err();
        assert!(err.contains("on-change"), "{err}");
    }

    #[test]
    fn the_bundled_daily_brief_needs_no_tools() {
        let r = parse_recipe(include_str!("../cookbook/14-daily-brief.yml"), None).expect("bundled brief parses");
        assert_eq!(r.trigger, TriggerKind::Schedule);
        assert_eq!(r.write_mode, WriteMode::Zone);
        assert!(r.tools.is_empty(), "the model only words the brief: {:?}", r.tools);
        assert!(r.uses_var("brief"));
        assert_eq!(r.output.as_deref(), Some("brain/briefs/{{date:YYYY-MM-DD}}.md"));
        let mut ctx = TriggerCtx { workspace: PathBuf::from("/vault"), ..Default::default() };
        ctx.vars.insert("brief".into(), "# Brief for Monday".into());
        let prompt = r.resolved_prompt(&ctx);
        assert!(prompt.contains("# Brief for Monday") && !prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn the_bundled_weekly_review_needs_no_tools() {
        let r = parse_recipe(include_str!("../cookbook/15-brain-weekly-review.yml"), None).expect("bundled review parses");
        assert_eq!(r.trigger, TriggerKind::Schedule);
        assert_eq!(r.write_mode, WriteMode::Zone);
        assert!(r.tools.is_empty(), "the model only words the review: {:?}", r.tools);
        assert!(r.uses_var("week"));
        assert_eq!(r.output.as_deref(), Some("brain/reviews/{{date:YYYY-WW}}.md"));
        let mut ctx = TriggerCtx { workspace: PathBuf::from("/vault"), ..Default::default() };
        ctx.vars.insert("week".into(), "# Weekly review, the 7 days to Tuesday".into());
        let prompt = r.resolved_prompt(&ctx);
        assert!(prompt.contains("# Weekly review, the 7 days to Tuesday") && !prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn the_bundled_follow_up_drafts_need_no_tools() {
        let r = parse_recipe(include_str!("../cookbook/16-follow-up-drafts.yml"), None).expect("bundled drafts parse");
        assert_eq!(r.trigger, TriggerKind::Schedule);
        assert_eq!(r.write_mode, WriteMode::Zone);
        // Nothing that reads the vault and nothing that could send: the
        // model only words the drafts the app prepared.
        assert!(r.tools.is_empty(), "{:?}", r.tools);
        assert!(r.uses_var("follow_ups"));
        assert_eq!(r.output.as_deref(), Some("brain/drafts/{{date:YYYY-MM-DD}}.md"));
        let mut ctx = TriggerCtx { workspace: PathBuf::from("/vault"), ..Default::default() };
        ctx.vars.insert("follow_ups".into(), "# Follow-up drafts for Tuesday 1 Dec 2026".into());
        let prompt = r.resolved_prompt(&ctx);
        assert!(prompt.contains("# Follow-up drafts for Tuesday 1 Dec 2026") && !prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn a_recipe_may_name_an_outside_tool_by_its_full_name() {
        let with = |tools: &str| parse_recipe(&format!("name: X\ntrigger: manual\ntools: [{tools}]\nprompt: x\n"), None);
        let r = with("read_note, mcp__notes2__search").unwrap();
        assert_eq!(r.tools, vec!["read_note", "mcp__notes2__search"]);
        // An outside tool is not one of the app's write tools: it cannot write in the vault.
        assert!(!r.allow_write);
        for bad in ["mcp__", "mcp__Notes__search", "notes2__search", "mcp__notes2__two words"] {
            assert!(with(&format!("\"{bad}\"")).unwrap_err().contains("unknown tool"), "{bad}");
        }
    }

    #[test]
    fn the_bundled_radar_is_handed_its_facts() {
        let r = parse_recipe(include_str!("../cookbook/13-opportunity-radar.yml"), None).expect("bundled radar parses");
        assert_eq!(r.trigger, TriggerKind::Schedule);
        assert_eq!(r.write_mode, WriteMode::Zone);
        // It reads, it checks what is on record, and it files. Nothing that
        // lists the vault or needs Git, and one write tool.
        assert_eq!(r.tools, vec!["read_note", "list_opportunities", "create_opportunity"]);
        assert!(r.uses_var("recent_notes") && r.uses_var("goals"));
        let mut ctx = TriggerCtx { workspace: PathBuf::from("/vault"), ..Default::default() };
        ctx.vars.insert("recent_notes".into(), "- Daily/monday.md (1 day ago)\n- inbox/fair.md (2 days ago)".into());
        ctx.vars.insert("goals".into(), "- Launch the beta (why: Get fifty users)".into());
        let prompt = r.resolved_prompt(&ctx);
        assert!(prompt.contains("- inbox/fair.md (2 days ago)") && prompt.contains("- Launch the beta (why: Get fifty users)"), "{prompt}");
        assert!(!prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn parse_on_save_requires_match() {
        let yaml = r#"
name: NoMatch
trigger: on-save
prompt: hi
"#;
        let err = parse_recipe(yaml, None).unwrap_err();
        assert!(err.contains("match"), "got: {err}");
    }

    #[test]
    fn parse_on_save_validates_glob() {
        let yaml = r#"
name: BadGlob
trigger: on-save
match: "[unclosed"
prompt: hi
"#;
        let err = parse_recipe(yaml, None).unwrap_err();
        assert!(err.contains("glob"), "got: {err}");
    }

    #[test]
    fn parse_on_tag_add_requires_tag() {
        let yaml = r#"
name: Tagless
trigger: on-tag-add
prompt: hi
"#;
        let err = parse_recipe(yaml, None).unwrap_err();
        assert!(err.contains("tag"), "got: {err}");
    }

    #[test]
    fn yaml_roundtrip_preserves_fields() {
        let yaml = r#"
name: Roundtrip
trigger: schedule
schedule: "0 0 * * *"
prompt: |
  hi
allow-write: true
write-cap: 7
provider: claude
model: claude-sonnet-4-6
tools:
  - read_note
  - write_note
"#;
        let r = parse_recipe(yaml, None).expect("parse");
        let dumped = recipe_to_yaml(&r);
        let r2 = parse_recipe(&dumped, None).expect("re-parse");
        assert_eq!(r.name, r2.name);
        assert_eq!(r.trigger, r2.trigger);
        assert_eq!(r.schedule, r2.schedule);
        assert_eq!(r.write_cap, r2.write_cap);
        assert_eq!(r.allow_write, r2.allow_write);
        assert_eq!(r.tools, r2.tools);
        assert_eq!(r.provider, r2.provider);
        assert_eq!(r.model, r2.model);
    }

    #[test]
    fn variables_resolve_dates() {
        let ws = std::path::PathBuf::from("/tmp/vault");
        // Pin to 2024-01-01 12:34:56 UTC to make the test deterministic
        // regardless of the machine's clock. We deliberately don't pin
        // the local timezone — formatters render in local time, and the
        // test should pass for any TZ. So we only assert the YYYY part
        // (which can flip ±1 day across some TZs but never across years
        // for noon UTC) and verify shape, not exact local digits.
        let now = Utc.with_ymd_and_hms(2024, 1, 1, 12, 34, 56).unwrap();
        let ctx = TriggerCtx { workspace: ws.clone(), now: Some(now), ..Default::default() };
        let s = Recipe::variables_resolve("y={{date:YYYY}} m={{date:MM}} d={{date:DD}}", &ctx);
        assert!(s.starts_with("y=2024 "), "got: {s}");
        assert!(s.contains(" m=01 ") || s.contains(" m=12 "), "got: {s}"); // local TZ might roll back to Dec 31
        // workspace token
        let ws_s = Recipe::variables_resolve("path={{workspace}}", &ctx);
        assert_eq!(ws_s, format!("path={}", ws.to_string_lossy()));
    }

    #[test]
    fn variables_resolve_iso_week() {
        // 2024-01-01 is a Monday — ISO week 1.
        let now = Utc.with_ymd_and_hms(2024, 1, 1, 12, 0, 0).unwrap();
        let ctx = TriggerCtx { now: Some(now), ..Default::default() };
        let s = Recipe::variables_resolve("{{date:YYYY-WW}}", &ctx);
        // Local TZ may push us to 2023-W52 in pacific time → accept either.
        assert!(s == "2024-01" || s == "2023-52", "got: {s}");
    }

    #[test]
    fn variables_resolve_unknown_passes_through() {
        let ctx = TriggerCtx::default();
        let s = Recipe::variables_resolve("hello {{nope}} world", &ctx);
        assert_eq!(s, "hello {{nope}} world");
    }

    #[test]
    fn variables_resolve_trigger_path_and_sha() {
        let ctx = TriggerCtx {
            trigger_path: Some("daily/2024-01-01.md".into()),
            trigger_sha: Some("abc1234".into()),
            ..Default::default()
        };
        let s = Recipe::variables_resolve("p={{trigger.path}} s={{trigger.sha}}", &ctx);
        assert_eq!(s, "p=daily/2024-01-01.md s=abc1234");
    }

    #[test]
    fn glob_match() {
        let yaml = r#"
name: Daily
trigger: on-save
match: "daily/**/*.md"
prompt: hi
"#;
        let r = parse_recipe(yaml, None).expect("parse");
        let m = r.compiled_match().expect("glob");
        assert!(m.is_match("daily/2024/01-01.md"));
        assert!(m.is_match("daily/01-01.md"));
        assert!(!m.is_match("weekly/01-01.md"));
        assert!(!m.is_match("daily/01-01.txt"));
    }

    #[test]
    fn slugify_basic() {
        assert_eq!(Recipe::slugify("Weekly review"), "weekly-review");
        assert_eq!(Recipe::slugify("  Hello   World  "), "hello-world");
        assert_eq!(Recipe::slugify(""), "recipe");
    }

    #[test]
    fn slugify_cjk_distinct() {
        // Two distinct CJK names should hash to distinct slugs.
        let a = Recipe::slugify("周报");
        let b = Recipe::slugify("月报");
        assert_ne!(a, b);
        assert!(!a.is_empty());
    }

    #[test]
    fn newly_added_tags_diff() {
        let before = vec!["a".to_string(), "b".to_string()];
        let after = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        assert_eq!(newly_added_tags(&before, &after), vec!["c".to_string()]);
        assert!(newly_added_tags(&after, &before).is_empty());
    }

    #[test]
    fn next_fire_after_for_cron() {
        let r = parse_recipe(
            r#"
name: Hourly
trigger: schedule
schedule: "0 0 * * * *"
prompt: hi
"#,
            None,
        )
        .expect("parse");
        let from = Utc.with_ymd_and_hms(2024, 1, 1, 12, 30, 0).unwrap();
        let next = r.next_fire_after(from).expect("schedule");
        assert!(next > from);
    }

    #[test]
    fn mint_run_id_format() {
        let now = Utc.with_ymd_and_hms(2024, 1, 2, 3, 4, 5).unwrap();
        let id = mint_run_id(now);
        assert!(id.starts_with("20240102-030405-"), "got: {id}");
        assert_eq!(id.len(), 8 + 1 + 6 + 1 + 6);
    }

    #[test]
    fn load_recipes_from_dir() {
        let tmp = tempdir();
        let agents = tmp.join(".solomd").join("agents");
        std::fs::create_dir_all(&agents).unwrap();
        std::fs::write(
            agents.join("a.yml"),
            "name: A\ntrigger: manual\nprompt: hi\n",
        )
        .unwrap();
        std::fs::write(
            agents.join("b.yml"),
            "name: B\ntrigger: manual\nprompt: hi\n",
        )
        .unwrap();
        // .example file should NOT load.
        std::fs::write(
            agents.join("c.yml.example"),
            "name: C\ntrigger: manual\nprompt: hi\n",
        )
        .unwrap();
        let (recipes, errs) = load_recipes(&tmp);
        assert_eq!(recipes.len(), 2, "errs: {errs:?}");
        assert_eq!(recipes[0].name, "A");
        assert_eq!(recipes[1].name, "B");
    }

    // ----- Prodigy Brain: tool defaults, short variables, local-time
    // schedules and catch-up ------------------------------------------------

    fn sched(name: &str, expr: &str) -> Recipe {
        parse_recipe(
            &format!("name: {name}\ntrigger: schedule\nschedule: \"{expr}\"\nprompt: x\n"),
            None,
        )
        .expect("parse")
    }

    /// UTC+6, a zone with no daylight saving, so expectations are fixed.
    fn plus6() -> chrono::FixedOffset {
        chrono::FixedOffset::east_opt(6 * 3600).unwrap()
    }

    fn utc(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, h, min, 0).unwrap()
    }

    #[test]
    fn allow_write_without_tools_gets_the_write_tools() {
        let r = parse_recipe(
            "name: Brief\ntrigger: manual\nallow-write: true\nprompt: save it\n",
            None,
        )
        .expect("parse");
        assert!(r.tools.contains(&"write_note".to_string()));
        assert!(r.tools.contains(&"append_to_note".to_string()));
        assert!(r.tools.contains(&"read_note".to_string()));
    }

    #[test]
    fn listing_tools_still_narrows_a_writing_recipe() {
        let r = parse_recipe(
            "name: Brief\ntrigger: manual\nallow-write: true\ntools: [read_note, write_note]\nprompt: x\n",
            None,
        )
        .expect("parse");
        assert_eq!(r.tools, vec!["read_note".to_string(), "write_note".to_string()]);
        // And a write tool without allow-write is still refused.
        assert!(parse_recipe(
            "name: Brief\ntrigger: manual\ntools: [write_note]\nprompt: x\n",
            None
        )
        .is_err());
    }

    #[test]
    fn short_path_sha_and_tag_variables_resolve() {
        let ctx = TriggerCtx {
            workspace: PathBuf::from("/vault"),
            trigger_path: Some("Daily/2026-12-01.md".into()),
            trigger_sha: Some("abc123".into()),
            trigger_tag: Some("idea".into()),
            now: None,
            ..Default::default()
        };
        let out = Recipe::variables_resolve(
            "saved {{path}} = {{trigger.path}}; {{sha}}; {{tag}}; keep {{example}}",
            &ctx,
        );
        assert_eq!(
            out,
            "saved Daily/2026-12-01.md = Daily/2026-12-01.md; abc123; idea; keep {{example}}"
        );
    }

    #[test]
    fn schedule_is_read_in_the_given_time_zone() {
        let r = sched("Brief", "30 7 * * *");
        // 07:30 at UTC+6 is 01:30 UTC.
        assert_eq!(
            r.next_fire_in(utc(2026, 12, 1, 0, 0), &plus6()),
            Some(utc(2026, 12, 1, 1, 30))
        );
        // Read as UTC, the same expression stays at 07:30 UTC.
        assert_eq!(
            r.next_fire_in(utc(2026, 12, 1, 0, 0), &Utc),
            Some(utc(2026, 12, 1, 7, 30))
        );
        // Once today's instant has passed, the next one is tomorrow.
        assert_eq!(
            r.next_fire_in(utc(2026, 12, 1, 1, 30), &plus6()),
            Some(utc(2026, 12, 2, 1, 30))
        );
    }

    #[test]
    fn prev_fire_is_the_latest_instant_not_after_now() {
        let r = sched("Brief", "30 7 * * *");
        let tz = plus6();
        assert_eq!(
            r.prev_fire_in(utc(2026, 12, 1, 1, 29), &tz),
            Some(utc(2026, 11, 30, 1, 30))
        );
        assert_eq!(
            r.prev_fire_in(utc(2026, 12, 1, 1, 30), &tz),
            Some(utc(2026, 12, 1, 1, 30))
        );
        assert_eq!(
            r.prev_fire_in(utc(2026, 12, 1, 5, 0), &tz),
            Some(utc(2026, 12, 1, 1, 30))
        );
        // A fraction of a second before the instant, it has not happened.
        let just_before = utc(2026, 12, 1, 1, 30) - chrono::Duration::milliseconds(100);
        assert_eq!(r.prev_fire_in(just_before, &tz), Some(utc(2026, 11, 30, 1, 30)));
        // Weekly: Sunday 17:00 local, asked on a Wednesday.
        let weekly = sched("Review", "0 17 * * SUN");
        assert_eq!(
            weekly.prev_fire_in(utc(2026, 12, 2, 12, 0), &tz),
            Some(utc(2026, 11, 29, 11, 0))
        );
        // Not a schedule recipe: nothing.
        let manual = parse_recipe("name: M\ntrigger: manual\nprompt: x\n", None).unwrap();
        assert_eq!(manual.prev_fire_in(utc(2026, 12, 1, 5, 0), &tz), None);
    }

    #[test]
    fn a_new_recipe_waits_for_its_next_instant_then_fires_once() {
        let tz = plus6();
        let recipes = vec![sched("Brief", "30 7 * * *")];
        let mut s = ScheduleState::default();

        // Installed at 09:00 local on 1 Dec: recorded, not run for 07:30.
        let (due, changed) = s.take_due(&recipes, utc(2026, 12, 1, 3, 0), &tz);
        assert!(due.is_empty());
        assert!(changed);
        // Later the same day: nothing, and nothing to save.
        let (due, changed) = s.take_due(&recipes, utc(2026, 12, 1, 9, 0), &tz);
        assert!(due.is_empty());
        assert!(!changed);

        // Next morning, 20 seconds after 07:30 local: due once.
        let morning = utc(2026, 12, 2, 1, 30);
        let (due, _) = s.take_due(&recipes, morning + chrono::Duration::seconds(20), &tz);
        assert_eq!(
            due,
            vec![DueRun { slug: "brief".into(), scheduled_for: morning.timestamp() }]
        );
        // A minute later, while that run is in flight: not again.
        let (due, _) = s.take_due(&recipes, utc(2026, 12, 2, 1, 31), &tz);
        assert!(due.is_empty());
        // The run never reported back; after the retry window it is tried again.
        let (due, _) = s.take_due(&recipes, utc(2026, 12, 2, 1, 41), &tz);
        assert_eq!(due.len(), 1);
        // This time it ran. Nothing more until tomorrow.
        s.mark_handled("brief", due[0].scheduled_for);
        let (due, _) = s.take_due(&recipes, utc(2026, 12, 2, 12, 0), &tz);
        assert!(due.is_empty());
        let (due, _) = s.take_due(&recipes, utc(2026, 12, 3, 1, 30), &tz);
        assert_eq!(due.len(), 1);
    }

    #[test]
    fn a_missed_run_is_caught_up_exactly_once() {
        let tz = plus6();
        let recipes = vec![sched("Brief", "30 7 * * *")];
        let mut s = ScheduleState::default();
        s.mark_handled("brief", utc(2026, 12, 1, 1, 30).timestamp());

        // The app was closed for four days and opens at 09:00 local on 5 Dec.
        let (due, changed) = s.take_due(&recipes, utc(2026, 12, 5, 3, 0), &tz);
        assert!(changed);
        assert_eq!(
            due,
            vec![DueRun {
                slug: "brief".into(),
                scheduled_for: utc(2026, 12, 5, 1, 30).timestamp(),
            }]
        );
        s.mark_handled("brief", due[0].scheduled_for);
        // One run, not four.
        let (due, _) = s.take_due(&recipes, utc(2026, 12, 5, 3, 1), &tz);
        assert!(due.is_empty());
    }

    #[test]
    fn every_recipe_due_at_the_same_minute_fires() {
        let tz = plus6();
        let recipes = vec![
            sched("Radar", "30 7 * * *"),
            sched("Brief", "30 7 * * *"),
            parse_recipe("name: Manual one\ntrigger: manual\nprompt: x\n", None).unwrap(),
        ];
        let mut s = ScheduleState::default();
        s.take_due(&recipes, utc(2026, 12, 1, 3, 0), &tz);
        let (due, _) = s.take_due(&recipes, utc(2026, 12, 2, 1, 30), &tz);
        let slugs: Vec<&str> = due.iter().map(|d| d.slug.as_str()).collect();
        assert_eq!(slugs, vec!["radar", "brief"]);
    }

    #[test]
    fn deleted_recipes_are_forgotten() {
        let tz = plus6();
        let mut s = ScheduleState::default();
        s.take_due(&[sched("Brief", "30 7 * * *")], utc(2026, 12, 1, 3, 0), &tz);
        assert!(s.handled.contains_key("brief"));
        let (due, changed) = s.take_due(&[], utc(2026, 12, 1, 4, 0), &tz);
        assert!(due.is_empty());
        assert!(changed);
        assert!(s.handled.is_empty());
    }

    #[test]
    fn write_mode_defaults_to_branch_and_accepts_zone() {
        let base = "name: R\ntrigger: manual\nallow-write: true\nprompt: x\n";
        let plain = parse_recipe(base, None).unwrap();
        assert_eq!(plain.write_mode, WriteMode::Branch);
        assert!(!recipe_to_yaml(&plain).contains("write-mode"));

        let zone = parse_recipe(&format!("{base}write-mode: zone\n"), None).unwrap();
        assert_eq!(zone.write_mode, WriteMode::Zone);
        assert!(recipe_to_yaml(&zone).contains("write-mode: zone"));
        assert_eq!(
            parse_recipe(&recipe_to_yaml(&zone), None).unwrap().write_mode,
            WriteMode::Zone
        );

        assert_eq!(
            parse_recipe(&format!("{base}write-mode: branch\n"), None).unwrap().write_mode,
            WriteMode::Branch
        );
        let err = parse_recipe(&format!("{base}write-mode: yolo\n"), None).unwrap_err();
        assert!(err.contains("write-mode must be"), "{err}");
    }

    #[test]
    fn a_vault_always_maps_to_the_same_state_file() {
        let a = workspace_key(Path::new("C:\\Users\\me\\Vault"));
        assert_eq!(a.len(), 16);
        assert_eq!(a, workspace_key(Path::new("c:/users/ME/vault/")));
        assert_eq!(a, workspace_key(Path::new("\\\\?\\C:\\Users\\me\\Vault")));
        assert_ne!(a, workspace_key(Path::new("C:\\Users\\me\\Vault2")));
    }

    #[test]
    fn schedule_state_survives_a_round_trip_to_disk() {
        let tmp = tempdir();
        assert_eq!(load_schedule_state(&tmp), ScheduleState::default());

        let tz = plus6();
        let recipes = vec![sched("Brief", "30 7 * * *")];
        let due = update_schedule_state(&tmp, |s| s.take_due(&recipes, utc(2026, 12, 1, 3, 0), &tz));
        assert!(due.is_empty());
        assert!(schedule_state_path(&tmp).exists());

        let due = update_schedule_state(&tmp, |s| s.take_due(&recipes, utc(2026, 12, 2, 1, 30), &tz));
        assert_eq!(due.len(), 1);
        update_schedule_state(&tmp, |s| {
            s.mark_handled("brief", due[0].scheduled_for);
            ((), true)
        });
        let on_disk = load_schedule_state(&tmp);
        assert_eq!(on_disk.handled.get("brief"), Some(&due[0].scheduled_for));
        assert!(on_disk.retry_after.is_empty());

        // A corrupt file is treated as empty rather than crashing the loop.
        std::fs::write(schedule_state_path(&tmp), "{ not json").unwrap();
        assert_eq!(load_schedule_state(&tmp), ScheduleState::default());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn tempdir() -> std::path::PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!(
            "solomd-recipes-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }
}
