//! The trust page: what ran, what it read, what was sent to which model,
//! what it cost, and what it wrote.
//!
//! Everything here is read from what the app already keeps beside each run
//! (`.solomd/agent-runs/<id>/meta.json` and the write journal). Nothing is
//! computed by a model, and nothing is sent anywhere to produce it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::agent_run::{self, RunMeta};
use super::agent_zone;

/// Runs shown in full. Older ones are counted in the totals and in `more`.
pub const RUNS_SHOWN: usize = 100;
const WEEK_SECS: i64 = 7 * 86_400;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TrustRun {
    pub run_id: String,
    /// `recipe` (an agent) or `panel` (a chat the user had).
    pub kind: String,
    /// The agent's name; empty for a chat.
    pub agent: String,
    pub trigger: String,
    pub started_at: i64,
    pub seconds: Option<i64>,
    /// `ok`, `error`, `running`, `undone`, …
    pub status: String,
    pub error: Option<String>,
    pub provider: String,
    pub model: String,
    /// True when the model runs on this computer, so nothing left it.
    pub local: bool,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cost_usd: f64,
    /// False for a run from before the app wrote down what it sent.
    pub sent_recorded: bool,
    pub notes_sent: Vec<String>,
    pub secrets_removed: u64,
    pub stopped_by: Option<String>,
    /// Outside tools the run called, one entry per call.
    pub outside_calls: Vec<String>,
    /// Notes the run created or changed.
    pub wrote: Vec<String>,
    pub undone: bool,
    pub can_undo: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Totals {
    pub runs: usize,
    /// Different notes whose text was sent.
    pub notes: usize,
    pub secrets_removed: u64,
    pub cost_usd: f64,
    pub tokens_in: u64,
    pub tokens_out: u64,
}

/// One place text went: a provider and a model.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Destination {
    pub provider: String,
    pub model: String,
    pub local: bool,
    pub runs: usize,
    pub notes: usize,
    pub cost_usd: f64,
}

/// A server the user connected, and how much agents used it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OutsideUse {
    pub server: String,
    pub calls: usize,
    pub runs: usize,
}

/// The server in `mcp__server__tool`.
fn outside_server(id: &str) -> Option<&str> {
    id.strip_prefix(super::mcp_client::PREFIX)?.split_once("__").map(|(server, _)| server)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TrustReport {
    pub runs: Vec<TrustRun>,
    /// Runs older than the ones listed.
    pub more: usize,
    pub week: Totals,
    pub all: Totals,
    pub destinations: Vec<Destination>,
    /// Servers outside the app that agents called, most used first.
    pub outside: Vec<OutsideUse>,
    pub privacy: brain_core::privacy::Summary,
}

fn is_local(provider: &str) -> bool {
    matches!(provider, "ollama" | "local" | "llama-cpp" | "lmstudio" | "vllm")
}

fn run_of(workspace: &Path, meta: &RunMeta) -> TrustRun {
    let run_dir = workspace.join(".solomd").join("agent-runs").join(&meta.run_id);
    let (journal, undone) = agent_zone::written(&run_dir);
    let mut wrote: Vec<String> = Vec::new();
    for entry in &journal {
        if !wrote.contains(&entry.path) {
            wrote.push(entry.path.clone());
        }
    }
    let zone = meta.recipe.as_ref().is_some_and(|r| r.branch.is_empty());
    TrustRun {
        run_id: meta.run_id.clone(),
        kind: meta.kind.clone(),
        agent: meta.recipe.as_ref().map(|r| r.name.clone()).unwrap_or_default(),
        trigger: meta.recipe.as_ref().map(|r| r.trigger.clone()).unwrap_or_default(),
        started_at: meta.started_at,
        seconds: meta.ended_at.map(|end| (end - meta.started_at).max(0)),
        status: meta.status.clone(),
        error: meta.error.clone(),
        provider: meta.provider.clone(),
        model: meta.model.clone(),
        local: is_local(&meta.provider),
        tokens_in: meta.tokens.input,
        tokens_out: meta.tokens.output,
        cost_usd: meta.cost_usd_estimate,
        sent_recorded: meta.sent_recorded,
        notes_sent: meta.notes_sent.clone(),
        secrets_removed: meta.secrets_removed,
        stopped_by: meta.stopped_by.clone(),
        outside_calls: meta.outside_calls.clone(),
        // A recipe that wrote directly, once it has finished well; or a chat
        // that wrote, however it ended.
        can_undo: !undone
            && !journal.is_empty()
            && ((zone && meta.status == "ok") || (meta.kind == "panel" && !matches!(meta.status.as_str(), "running" | "undone"))),
        wrote,
        undone: undone || meta.status == "undone",
    }
}

fn totals<'a>(runs: impl Iterator<Item = &'a RunMeta>) -> Totals {
    let mut t = Totals::default();
    let mut notes: BTreeSet<&str> = BTreeSet::new();
    for r in runs {
        t.runs += 1;
        t.secrets_removed += r.secrets_removed;
        t.cost_usd += r.cost_usd_estimate;
        t.tokens_in += r.tokens.input;
        t.tokens_out += r.tokens.output;
        notes.extend(r.notes_sent.iter().map(String::as_str));
    }
    t.notes = notes.len();
    t
}

/// Put the report together from the run records. `now` is unix seconds.
pub fn report_from(workspace: &Path, metas: &[RunMeta], now: i64) -> TrustReport {
    let mut destinations: Vec<Destination> = Vec::new();
    let mut sent_to: Vec<BTreeSet<&str>> = Vec::new();
    // A run that never reached a model sent nothing anywhere.
    for r in metas.iter().filter(|r| r.tokens.input > 0 || !r.notes_sent.is_empty()) {
        let at = match destinations.iter().position(|d| d.provider == r.provider && d.model == r.model) {
            Some(i) => i,
            None => {
                destinations.push(Destination {
                    provider: r.provider.clone(),
                    model: r.model.clone(),
                    local: is_local(&r.provider),
                    runs: 0,
                    notes: 0,
                    cost_usd: 0.0,
                });
                sent_to.push(BTreeSet::new());
                destinations.len() - 1
            }
        };
        destinations[at].runs += 1;
        destinations[at].cost_usd += r.cost_usd_estimate;
        sent_to[at].extend(r.notes_sent.iter().map(String::as_str));
    }
    for (d, notes) in destinations.iter_mut().zip(&sent_to) {
        d.notes = notes.len();
    }
    destinations.sort_by(|a, b| b.runs.cmp(&a.runs).then_with(|| a.model.cmp(&b.model)));

    let mut outside: Vec<OutsideUse> = Vec::new();
    for r in metas {
        let mut in_this_run: BTreeSet<&str> = BTreeSet::new();
        for server in r.outside_calls.iter().filter_map(|c| outside_server(c)) {
            let at = match outside.iter().position(|o| o.server == server) {
                Some(i) => i,
                None => {
                    outside.push(OutsideUse { server: server.to_string(), calls: 0, runs: 0 });
                    outside.len() - 1
                }
            };
            outside[at].calls += 1;
            if in_this_run.insert(server) {
                outside[at].runs += 1;
            }
        }
    }
    outside.sort_by(|a, b| b.calls.cmp(&a.calls).then_with(|| a.server.cmp(&b.server)));

    TrustReport {
        runs: metas.iter().take(RUNS_SHOWN).map(|m| run_of(workspace, m)).collect(),
        more: metas.len().saturating_sub(RUNS_SHOWN),
        week: totals(metas.iter().filter(|r| now - r.started_at <= WEEK_SECS)),
        all: totals(metas.iter()),
        destinations,
        outside,
        privacy: brain_core::privacy::summary(workspace),
    }
}

pub fn report(workspace: &Path) -> TrustReport {
    // Newest first.
    let metas = agent_run::list_runs(workspace);
    report_from(workspace, &metas, chrono::Utc::now().timestamp())
}

/// The notes one run created or changed, for the chat panel's "undo what
/// this answer wrote". Empty when it wrote nothing or was already undone.
#[tauri::command]
pub async fn agent_run_writes(workspace: String, run_id: String) -> Result<Vec<String>, String> {
    if run_id.is_empty() || !run_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err("not a run id".into());
    }
    let run_dir = PathBuf::from(workspace).join(".solomd").join("agent-runs").join(run_id);
    tauri::async_runtime::spawn_blocking(move || {
        let (journal, undone) = agent_zone::written(&run_dir);
        let mut paths: Vec<String> = Vec::new();
        if !undone {
            for entry in journal {
                if !paths.contains(&entry.path) {
                    paths.push(entry.path);
                }
            }
        }
        paths
    })
    .await
    .map_err(|e| format!("agent_run_writes join: {e}"))
}

/// Everything the trust page shows, in one call.
#[tauri::command]
pub async fn trust_report(workspace: String) -> Result<TrustReport, String> {
    let ws = PathBuf::from(workspace);
    tauri::async_runtime::spawn_blocking(move || report(&ws))
        .await
        .map_err(|e| format!("trust_report join: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::agent_run::{RecipeMeta, TokenCounts};

    const NOW: i64 = 1_800_000_000;

    fn run(id: &str, age_days: i64, model: &str, notes: &[&str], zone: bool) -> RunMeta {
        RunMeta {
            run_id: id.into(),
            kind: "recipe".into(),
            started_at: NOW - age_days * 86_400,
            ended_at: Some(NOW - age_days * 86_400 + 12),
            status: "ok".into(),
            workspace: String::new(),
            provider: if model == "qwen" { "ollama".into() } else { "openai".into() },
            model: model.into(),
            recipe: Some(RecipeMeta {
                name: "Commitment catcher".into(),
                path: ".solomd/agents/commitment-catcher.yml".into(),
                trigger: "on-change".into(),
                branch: if zone { String::new() } else { "agent/x".into() },
            }),
            tokens: TokenCounts { input: 4000, output: 100 },
            cost_usd_estimate: 0.02,
            error: None,
            accepted: None,
            sent_recorded: true,
            notes_sent: notes.iter().map(|n| n.to_string()).collect(),
            secrets_removed: 1,
            stopped_by: None,
            outside_calls: Vec::new(),
        }
    }

    #[test]
    fn outside_tools_that_were_called_are_counted_by_server() {
        let ws = std::env::temp_dir().join(format!("prodigy-trust-outside-{}", std::process::id()));
        let mut a = run("a", 0, "gpt", &[], true);
        a.outside_calls = vec!["mcp__notes2__search".into(), "mcp__notes2__fetch".into(), "mcp__wiki__find".into()];
        let mut b = run("b", 1, "gpt", &[], true);
        b.outside_calls = vec!["mcp__notes2__search".into(), "not-an-outside-tool".into()];
        let report = report_from(&ws, &[a, b, run("c", 2, "gpt", &[], true)], NOW);
        assert_eq!(
            report.outside,
            vec![
                OutsideUse { server: "notes2".into(), calls: 3, runs: 2 },
                OutsideUse { server: "wiki".into(), calls: 1, runs: 1 },
            ]
        );
        assert_eq!(report.runs[0].outside_calls.len(), 3);
        assert!(report.runs[2].outside_calls.is_empty());
    }

    #[test]
    fn the_report_says_what_went_where() {
        let ws = std::env::temp_dir().join(format!("prodigy-trust-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ws);
        std::fs::create_dir_all(ws.join(".solomd/agent-runs/r1")).unwrap();
        std::fs::write(ws.join("diary.md"), "---\nai: never\n---\nmine\n").unwrap();
        // r1 wrote one note directly; r3 was undone.
        std::fs::write(
            ws.join(".solomd/agent-runs/r1/writes.json"),
            r#"[{"path":"brain/commitments/send-deck.md","action":"created","after_hash":"x","tool":"create_commitment"},
                {"path":"brain/commitments/send-deck.md","action":"modified","after_hash":"y","tool":"append_to_note"}]"#,
        )
        .unwrap();
        std::fs::create_dir_all(ws.join(".solomd/agent-runs/r3")).unwrap();
        std::fs::write(
            ws.join(".solomd/agent-runs/r3/writes.undone.json"),
            r#"[{"path":"brain/commitments/old.md","action":"created","after_hash":"x","tool":"create_commitment"}]"#,
        )
        .unwrap();

        let mut old = run("r3", 20, "gpt-x", &["Daily/a.md", "Daily/old.md"], true);
        old.status = "undone".into();
        let mut never_started = run("r4", 2, "gpt-x", &[], true);
        never_started.status = "error".into();
        never_started.error = Some("no key".into());
        never_started.tokens = TokenCounts::default();
        never_started.cost_usd_estimate = 0.0;
        never_started.secrets_removed = 0;
        let metas = vec![
            run("r1", 0, "gpt-x", &["Daily/a.md", "Daily/b.md"], true),
            run("r2", 1, "qwen", &["Daily/a.md"], true),
            never_started,
            old,
        ];
        let r = report_from(&ws, &metas, NOW);

        assert_eq!((r.week.runs, r.week.notes, r.week.secrets_removed), (3, 2, 2));
        assert!((r.week.cost_usd - 0.04).abs() < 1e-9);
        assert_eq!((r.all.runs, r.all.notes, r.all.tokens_in), (4, 3, 12_000));
        assert_eq!(r.more, 0);

        // Where text went: the run that never reached a model is not counted.
        let places: Vec<(&str, bool, usize, usize)> =
            r.destinations.iter().map(|d| (d.model.as_str(), d.local, d.runs, d.notes)).collect();
        assert_eq!(places, vec![("gpt-x", false, 2, 3), ("qwen", true, 1, 1)]);

        let first = &r.runs[0];
        assert_eq!(first.agent, "Commitment catcher");
        assert_eq!(first.wrote, vec!["brain/commitments/send-deck.md"], "a note written twice is named once");
        assert!(first.can_undo && !first.undone);
        assert_eq!(first.seconds, Some(12));
        assert!(!r.runs[1].can_undo, "it wrote nothing");
        let undone = &r.runs[3];
        assert!(undone.undone && !undone.can_undo);
        assert_eq!(undone.wrote, vec!["brain/commitments/old.md"], "what an undone run had written is still named");

        assert_eq!(r.privacy.marked, vec!["diary.md"]);
        let _ = std::fs::remove_dir_all(&ws);
    }
}
