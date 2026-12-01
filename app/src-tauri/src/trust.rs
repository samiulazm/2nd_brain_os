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

/// How the runs went, as counts.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RunNumbers {
    pub runs: usize,
    pub failed: usize,
    /// Ended by their time or cost limit.
    pub stopped: usize,
    pub undone: usize,
    /// Minutes from the first run of any agent to the first brief that was
    /// written. `None` until there is a brief.
    pub minutes_to_first_brief: Option<i64>,
}

fn run_numbers(metas: &[RunMeta]) -> RunNumbers {
    let mut n = RunNumbers { runs: metas.len(), ..Default::default() };
    for r in metas {
        if r.status == "undone" {
            n.undone += 1;
        } else if r.stopped_by.is_some() {
            n.stopped += 1;
        } else if r.status == "error" {
            n.failed += 1;
        }
    }
    let first_run = metas.iter().map(|r| r.started_at).min();
    let first_brief = metas
        .iter()
        .filter(|r| r.status == "ok" && r.recipe.as_ref().is_some_and(|x| x.path.replace('\\', "/").ends_with("daily-brief.yml")))
        .filter_map(|r| r.ended_at)
        .min();
    if let (Some(start), Some(brief)) = (first_run, first_brief) {
        n.minutes_to_first_brief = Some(((brief - start).max(0) + 59) / 60);
    }
    n
}

/// The numbers as plain text: exactly what "copy my numbers" puts on the
/// clipboard. Counts only. No title, name, path or word from a note.
pub fn share_text(report: &TrustReport, day: &str) -> String {
    let n = &report.numbers;
    let r = &report.run_numbers;
    let pct = |x: Option<f64>| x.map(|p| format!("{}%", (p * 100.0).round())).unwrap_or_else(|| "not judged yet".into());
    let mut out = vec![
        format!("Prodigy Brain, my numbers on {day}"),
        format!(
            "Found by agents: {}. Kept {}, let go {}, wrong {}, not judged {}. Right when judged: {}.",
            n.agent_found, n.kept, n.let_go, n.wrong, n.not_judged, pct(n.precision)
        ),
        format!(
            "Held back for my decision: {}. Accepted {}, dismissed {}, waiting {}.",
            n.proposals_accepted + n.proposals_dismissed + n.proposals_waiting,
            n.proposals_accepted,
            n.proposals_dismissed,
            n.proposals_waiting
        ),
        format!(
            "Commitments: {} open, {} closed. Opportunities: {} found, {} acted on.",
            n.commitments_open, n.commitments_closed, n.opportunities_found, n.opportunities_acted
        ),
        format!(
            "Briefs: {} saved, on {} of the last {} days. My rating: {}.",
            n.briefs,
            n.brief_days_lately,
            brain_core::numbers::RECENT_DAYS,
            match n.brief_rating {
                Some(avg) => format!("{avg} of 5 over {} briefs", n.briefs_rated),
                None => "none given yet".into(),
            }
        ),
        format!("Weekly reviews: {}. Follow-ups I sent: {}. Goals: {}. People: {}.", n.weekly_reviews, n.follow_ups_sent, n.goals, n.people),
        format!("Agent runs: {}. Stopped by a limit {}, failed {}, undone {}.", r.runs, r.stopped, r.failed, r.undone),
        match r.minutes_to_first_brief {
            Some(m) => format!("From the first run to the first brief: {m} minutes."),
            None => "No brief written by an agent yet.".into(),
        },
        format!(
            "Notes sent to a model: {}. Secrets taken out first: {}. Cost on my key: ${:.2}.",
            report.all.notes, report.all.secrets_removed, report.all.cost_usd
        ),
    ];
    if !report.destinations.is_empty() {
        let models: Vec<String> = report.destinations.iter().map(|d| format!("{} {}", d.provider, d.model)).collect();
        out.push(format!("Models used: {}.", models.join(", ")));
    }
    out.join("\n") + "\n"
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
    /// How it is going, counted from the memory notes.
    pub numbers: brain_core::numbers::Numbers,
    pub run_numbers: RunNumbers,
    /// The numbers as the text "copy my numbers" would copy.
    pub share_text: String,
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

    let today = brain_core::memory::today_days();
    let mut report = TrustReport {
        runs: metas.iter().take(RUNS_SHOWN).map(|m| run_of(workspace, m)).collect(),
        more: metas.len().saturating_sub(RUNS_SHOWN),
        week: totals(metas.iter().filter(|r| now - r.started_at <= WEEK_SECS)),
        all: totals(metas.iter()),
        destinations,
        outside,
        numbers: brain_core::numbers::numbers(workspace, today),
        run_numbers: run_numbers(metas),
        share_text: String::new(),
        privacy: brain_core::privacy::summary(workspace),
    };
    report.share_text = share_text(&report, &brain_core::memory::format_date(today));
    report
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
    fn the_numbers_can_be_shared_because_they_name_nothing() {
        let ws = std::env::temp_dir().join(format!("prodigy-trust-numbers-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ws);
        std::fs::create_dir_all(ws.join("brain/commitments")).unwrap();
        std::fs::write(
            ws.join("brain/commitments/secret-deal.md"),
            "---\ntype: commitment\ntitle: \"Call Anna about the secret deal\"\nstatus: open\norigin: \"run-1\"\nconfirmed: true\nperson: \"[[Anna]]\"\n---\n# Call Anna about the secret deal\n",
        )
        .unwrap();
        brain_core::numbers::rate_brief(&ws, "2026-12-01", 4).unwrap();

        let mut first = run("a", 3, "gpt", &["Daily/private-thoughts.md"], true);
        first.recipe.as_mut().unwrap().path = ".solomd\\agents\\commitment-catcher.yml".into();
        let mut brief = run("b", 3, "gpt", &[], true);
        brief.recipe.as_mut().unwrap().path = ".solomd/agents/daily-brief.yml".into();
        brief.started_at += 300;
        brief.ended_at = Some(first.started_at + 400);
        let mut stopped = run("c", 2, "gpt", &[], true);
        stopped.status = "error".into();
        stopped.stopped_by = Some("it reached its time limit (300 s)".into());
        let mut failed = run("d", 1, "gpt", &[], true);
        failed.status = "error".into();
        let mut undone = run("e", 1, "gpt", &[], true);
        undone.status = "undone".into();

        let report = report_from(&ws, &[undone, failed, stopped, brief, first], NOW);
        assert_eq!(
            report.run_numbers,
            RunNumbers { runs: 5, failed: 1, stopped: 1, undone: 1, minutes_to_first_brief: Some(7) }
        );
        assert_eq!((report.numbers.agent_found, report.numbers.kept, report.numbers.briefs_rated), (1, 1, 1));
        let text = &report.share_text;
        for part in [
            "Found by agents: 1. Kept 1, let go 0, wrong 0, not judged 0. Right when judged: 100%.",
            "Agent runs: 5. Stopped by a limit 1, failed 1, undone 1.",
            "From the first run to the first brief: 7 minutes.",
            "My rating: 4 of 5 over 1 briefs.",
            "Notes sent to a model: 1.",
            "Models used: openai gpt.",
        ] {
            assert!(text.contains(part), "missing {part:?} in\n{text}");
        }
        for private in ["Anna", "secret", "private-thoughts", "Daily/", ".md", "run-1"] {
            assert!(!text.contains(private), "{private} in\n{text}");
        }
        let _ = std::fs::remove_dir_all(&ws);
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
