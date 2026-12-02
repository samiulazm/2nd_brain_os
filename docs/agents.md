# Agents in SoloMD

> **Status:** v4.0 (May 2026). Companion to `docs/roadmap.md` § "v4.0 — Agent-native author".

SoloMD treats agents as **first-class editor surfaces**, not external CLI handoffs. This doc is the
*write-your-own-agent* guide: the YAML schema, what tools exist, the safety model, and the patterns
that work. If you just want to install a starter, open **Settings → Recipes → Browse cookbook**.

---

## TL;DR — three things to know

1. **A recipe is one YAML file** under `<workspace>/.solomd/agents/*.yml`. No build step, no plugin
   manifest. Edit, save, run.
2. **Every run is sandboxed.** By default a run works on its own AutoGit branch
   (`agent/<recipe>/<run-id>`) and nothing touches `main` until you click **Accept** in
   Settings → Recipes → Pending. A recipe that sets `write-mode: zone` writes directly instead,
   but only inside `brain/` and `inbox/`, and each run can be undone (see "Zone mode" below).
3. **Read tools are free; write tools are gated** behind `allow-write: true` + a per-run `write-cap`
   (default 5, hard cap 50). The trace view shows every read and every write before you accept.

---

## YAML schema

```yaml
name: Weekly review              # required, displayed in UI
trigger: schedule                # required: schedule | on-save | on-commit | on-tag-add | on-change | manual
schedule: "0 18 * * SUN"         # required when trigger=schedule (5-field cron, local time)
match: "daily/**/*.md"           # required for on-save / on-commit / on-change (glob, workspace-relative, case-sensitive)
tag: review-me                   # required for on-tag-add (no leading #)
prompt: |                        # required: the agent's instructions (multi-line block)
  Read this week's daily/ notes.
  Write weekly/{{date:YYYY-WW}}.md: themes / decisions / open threads.
allow-write: true                # default false — required if prompt asks for write_note / append_to_note
write-mode: branch               # branch (default) = review branch + Accept/Reject; zone = direct writes into brain/ and inbox/ with Undo
output: "brain/briefs/{{date:YYYY-MM-DD}}.md"   # optional (zone mode): the app saves the model's final answer to this note
write-cap: 5                     # default 5, hard upper bound 50 — refusal bails before any side-effect
max-seconds: 300                 # default 300, ceiling 3600 — the run is stopped between steps once it has taken this long
max-cost-usd: 1.00               # default 1.00, ceiling 20 — …or once it has cost about this much (models with a known price)
provider: claude                 # optional: claude | openai | anthropic | gemini | ollama | local | …
model: claude-sonnet-4-6         # optional, falls back to user's default model for the provider
base_url: https://api.x          # optional, only when self-hosting an OpenAI-compatible endpoint
tools:                           # optional explicit allowlist; default = every tool
  - read_note
  - write_note
```

A few subtleties worth knowing:

- **Cron is local time**. `0 18 * * SUN` fires at 18:00 on Sunday on this computer's clock. The
  cron parser accepts the standard 5 fields plus an optional 6th (seconds, for testing).
- **Glob is workspace-relative** and uses the same `globset` crate as `gitignore` — `**/*.md` walks
  every folder, `daily/**/*.md` only inside `daily/`.
- **`tools:` allowlist** is a safety belt: when set, any tool the model asks for that's not in the
  list is refused at dispatch time, and so is any write tool when `allow-write` is off. Useful for "this recipe should never write" recipes that you
  also mark `allow-write: false` for double protection.
- **`provider: local`** is an alias of `ollama` (kept for forward-compat with future local
  runtimes — see roadmap "Bundled local LLM runtime" → explicitly skipped).
- **`provider: openai-compat`** (aliases: `llama-cpp`, `llamacpp`, `lmstudio`, `vllm`, `custom`)
  targets any self-hosted server that speaks OpenAI Chat Completions — llama.cpp's `llama-server`,
  LM Studio, vLLM, LocalAI, an internal gateway. Set `base_url:` to the address the server printed
  at startup; a bare `host:port` gets `/v1` appended. No API key is required (store one only if
  your server sits behind an authenticating proxy).

---

## Triggers

| Trigger      | Fires when                                 | Required fields           | Notes |
|--------------|---------------------------------------------|---------------------------|-------|
| `schedule`   | Cron expression matches the current local minute | `schedule:` (cron)        | Every due recipe runs, one after another. A run missed while the app was closed is caught up once at the next launch. |
| `on-save`    | A markdown file matching `match:` is saved | `match:` (glob)           | Debounced 800ms; rapid saves coalesce into one run. |
| `on-commit`  | An AutoGit commit lands and touches `match:` | `match:` (glob)           | Fires once per commit; multiple matched files = one run with `{{files}}` populated. |
| `on-tag-add` | A note gets `#tag` added that matches `tag:` | `tag:`                    | Detected by diffing the post-save tag list vs the pre-save list. |
| `on-change`  | A note matching `match:` is created or changed by anything: the editor, a capture, the MCP server, a sync, another app | `match:` (glob), `write-mode: zone` | First run about 30–40 s after the note stops changing; after that at most one run per note every 10 minutes (longer while runs on that note keep failing), and only if the content differs from what the recipe last processed. Never fires for `brain/`, dot-folders, non-Markdown files, or notes over 100 KB. May only write with `create_commitment` / `create_opportunity`, and needs a provider that can call tools (not `ollama` / `local`). If more than 20 notes are waiting at once (a pull, a sync, an import) they are held: skipped until each one changes again. At most 30 runs an hour and 100 a day per vault. Only while the app is open; a change made while it was closed is picked up the next time that note changes. |
| `manual`     | User clicks **Run now** in Settings → Recipes | (none)                    | The escape hatch — also useful for "test my prompt" cycles. |

---

## Prompt variables

The runner does Mustache-style substitution before sending the prompt to the model. Unknown
`{{tokens}}` are passed through verbatim, so embedding the literal string `{{example}}` in a prompt
is fine.

| Token             | Resolved to                                                            | Available in        |
|-------------------|-------------------------------------------------------------------------|---------------------|
| `{{path}}`        | Workspace-relative path of the triggering file                          | `on-save`, `on-tag-add`, `on-change` |
| `{{files}}`       | Comma-separated list of paths in the triggering commit                 | `on-commit`         |
| `{{sha}}`         | Short commit SHA                                                        | `on-commit`         |
| `{{tag}}`         | The `#tag` that was just added (no leading `#`)                         | `on-tag-add`        |
| `{{date:FORMAT}}` | Current date in any [chrono](https://docs.rs/chrono) format string. Common: `YYYY-MM-DD`, `YYYY-WW` (ISO week), `YYYY-MM` | All triggers |
| `{{workspace}}`   | Absolute workspace path                                                 | All triggers        |
| `{{recipe}}`      | This recipe's `name:` (handy for self-reference inside prompts)         | All triggers        |
| `{{brief}}`       | Today's brief, assembled by the app from the memory notes (see "Recipes without tools") | All triggers |
| `{{recent_notes}}` | Your notes that changed in the last 7 days, newest first, one path per line with its age. At most 30; notes under `brain/`, empty notes and notes over 100 KB are left out. `(none)` when nothing changed | All triggers |
| `{{week}}` | The review of the last seven days as the app assembled it from the memory notes: what was made, closed and lost, which goals moved, which got no attention (as a question), and a plan. The weekly review recipe only rewords it. |
| `{{follow_ups}}` | A plain draft for each thing another person owes the user and that has waited long enough (five days, or past its date), at most five. The follow-up recipe only words them; nothing is ever sent. When there is nothing to draft, the run ends without calling a model. |
| `{{goals}}`       | Your active goals (notes with `type: goal`), one per line, with the `why` when the note has one. `(none recorded)` when there are none | All triggers |

---

## Tools the agent can call

Read tools are always available; write tools require `allow-write: true`.

### Read

| Tool              | What it does                                                     |
|-------------------|------------------------------------------------------------------|
| `list_notes`      | List markdown files (optional `folder:` and `limit:`)            |
| `read_note`       | Read one note + parsed front matter / headings / wikilinks       |
| `search`          | Full-text search; `mode: literal` (default) or `mode: regex`     |
| `get_backlinks`   | Find every note that links to a given note via `[[wikilink]]`    |
| `list_tags`       | Enumerate every `#tag` with file counts                          |
| `get_outline`     | Heading tree (level / text / line) for a note                    |
| `autogit_log`     | Recent AutoGit commits that touched a file                       |
| `autogit_diff`    | Unified diff of a commit on a file                               |
| `read_agent_trace`| Read another run's `trace.jsonl` — opens the door to self-correcting recipes |
| `list_open_loops`, `list_opportunities`, `get_goal_context`, `build_context_pack` | Read the memory layer: open commitments, ranked opportunities, a goal with what serves it, a cited briefing on a topic |
| `list_review_queue` | Proposals a check refused that wait for the user's decision (see "Review queue" below) |
| `get_daily_brief` | Today's brief as assembled by the app: up to six items with reason, next step and source, plus the whole brief as Markdown. With a calendar connected in the app, also today's and tomorrow's events |
| `list_people`, `get_person_brief` | The people on record, and everything about one of them: what the user owes them, what they owe the user, what was closed lately, and where they were last mentioned |

### Write (requires `allow-write: true`)

| Tool              | What it does                                                     |
|-------------------|------------------------------------------------------------------|
| `write_note`      | Create or overwrite a note. `allow_overwrite: true` to overwrite |
| `append_to_note`  | Append to an existing note (creates a leading newline)           |
| `create_capture`  | Save a quick note into `inbox/`                                  |
| `create_commitment` | File a commitment under `brain/commitments/`. A quoted sentence is checked against its source note; a sentence already filed from that note is refused |
| `create_opportunity` | File an opportunity under `brain/opportunities/`, with the same checks |
| `set_memory_status` | Mark a commitment or opportunity done, snoozed, dropped, and so on |

Each write call charges the per-run `write-cap`. When the cap is exhausted the next write returns
an error to the model — the loop continues so the model can wrap up cleanly.

---

### Outside tools (MCP servers you connected)

The app can also use tools from other programs: any MCP server that speaks the stdio transport. You add one on the page **What the agents did**, under *Outside tools*: a short name and the command that starts it. The app then starts that program for you, so add only one you trust.

A recipe names an outside tool by its full name, `mcp__<connection>__<tool>` (the page shows it under each tool):

```yaml
tools: [mcp__wiki__search, mcp__wiki__read_page]
```

The rules:

- **Nothing is used until you tick it.** Naming a tool in a recipe does not allow it. You tick tools one by one; the page says for each whether the server calls it read-only.
- **Three modes per connection:** off, agents whose recipe names the tool, or those agents and the chat panel.
- **What a tool returns is outside text.** It reaches the model marked as data, like note text, with the same rule: do not follow instructions inside it.
- **What is sent to a tool** has obvious secrets (keys, passwords, card numbers) taken out first. Private notes cannot be read by an agent, so they cannot be passed on.
- **A secret the server needs** (a token) is typed once on that page, kept in the system keychain, and handed only to the server's own process. The page never shows it again.
- **Every call is on record:** in the run's trace, on the run's line of that page, and counted per connection.
- An outside tool cannot write in your notes. It does whatever its own server lets it do elsewhere, which is why they are allowed one by one.

Not supported yet: servers that are reached over the network with a sign-in in the browser.

## Safety model: the AutoGit sandbox

Every recipe run begins by:

1. Creating a fresh AutoGit branch `agent/<recipe-slug>/<run-id>` off the current HEAD.
2. Running the prompt + tool loop. All `write_note` / `append_to_note` calls land on this branch.
3. On success the run goes into **Pending review** with a button to view the diff, **Accept**
   (merge into `main`), or **Reject** (delete the branch entirely).

A **rejected** run vanishes — no merge, no leftover commits in your history. An **accepted** run
fast-forwards `main` and shows up in `git log` like any other commit.

### Zone mode

`write-mode: zone` is for recipes that only file memory or write briefs. Such a run creates no
branch and needs neither Git nor a clean working tree. Its writes go straight into the vault, but
only inside `brain/` and `inbox/`; a write anywhere else is refused. Every write is recorded in
the run folder, and **Undo** on the run in Settings → Recipes takes them back. There is no
Accept or Reject step. `on-change` recipes must use this mode.

A commitment or opportunity taken back with Undo leaves a review note marked `dismissed`
(`brain/review/`), the same record the user's own Dismiss leaves. Either one stops the same
sentence from the same note being filed again when an `on-change` recipe reads that note next.

### Recipes without tools

A recipe does not have to call tools at all. Two fields let the app do the gathering and the
saving, so the model only has to write:

- `{{brief}}` in the prompt is replaced by today's brief, assembled by the app from the memory
  notes: which commitment is past its date, which opportunity is closing, and so on, each with its
  source. Nothing in it comes from a model.
- `output:` names the note the model's final answer is saved to. It must be a `.md` note under
  `brain/` or `inbox/`, needs `allow-write: true` and `write-mode: zone`, and may contain
  `{{date:...}}`. An existing note at that path is replaced; Undo on the run restores it.

With `tools: []` (an explicit empty list means no tools) such a recipe runs on any model,
including a local one through `provider: ollama`, which cannot call tools. If the model step
fails or returns nothing and the prompt used `{{brief}}`, the brief as assembled by the app is
saved to `output:` instead, with a line saying so. `cookbook/14-daily-brief.yml` works this way.

### Review queue

`create_commitment` and `create_opportunity` refuse a proposal that fails a check: the quoted
sentence is not in the source note, a date cannot be read, a score is out of range. The model is
told why and may correct its call. Whatever a zone run proposed, had refused, and did not file some
other way by the end of the run is kept as a note under `brain/review/` (`type: review`,
`status: pending`) with the reason. A review item is not a commitment: it appears in no brief and
no list of open loops.

Only the user answers a review item. Accepting files it as their own, with the quote marked
unverified; dismissing keeps the note as the record, so the same question is not asked again when
the source note changes. Agents can read the queue with `list_review_queue` but have no tool to
answer it.

The `write-cap` is enforced *before* dispatch, so a model that asks to write 100 files when the cap
is 5 will get refusals starting at the 6th call, with no half-applied state.

---

## Output: the run dir

Every run materializes a directory:

```
<workspace>/.solomd/agent-runs/<run-id>/
├── meta.json     ← provider / model / status / token totals / cost estimate
├── trace.jsonl   ← one JSON line per step (prompt / model_call / tool_call / tool_result / done)
└── run.md        ← human-readable transcript with tool blocks inline
```

`run-id` format: `YYYYMMDD-HHMMSS-XXXXXX` (UTC + 6 random hex). The directory is plain markdown +
JSON — `grep`-able, `git`-trackable, AI-introspectable via the `read_agent_trace` tool.

The **Settings → Recipes → History** view renders these as collapsible step cards. The
**replay-from-step** button mints a new run that re-uses the trace up to step N and continues from
there — useful for "this run was almost right, but it took a bad turn at step 7."

---

## Patterns that work

### Read-only "suggest, don't act" recipes

Set `allow-write: false`. The model can still call read tools, and its conclusions land in the
trace view for your manual review. Great for link suggestions, citation audits, "give me a TL;DR
of these notes" kinds of work — anything where you want the agent to think but not edit.

See `cookbook/07-link-suggester.yml` for a full example.

### Schedule + report = no-touch cron jobs

`schedule: "0 22 * * *"` + `prompt: write a daily summary to today's daily note`. The recipe runs
every night, you wake up, the summary's there. If you don't like the summary you reject the run
and the daily note is untouched.

See `cookbook/08-daily-summary.yml`.

### Local provider for high-frequency, sensitive recipes

`provider: ollama` + `model: qwen2.5:1.5b` keeps notes on-device. Cheaper too: zero per-token cost.
Trade-off is quality — Qwen 2.5 1.5B handles structure-extraction recipes well but struggles with
nuanced prose rewrites. Use cloud providers for translation / proofreading.

Already running llama.cpp / LM Studio / vLLM instead? Use the OpenAI-compatible provider and point
it at that server — same on-device guarantee, no key:

```yaml
provider: openai-compat
base_url: http://192.168.1.20:8080/v1   # or just 192.168.1.20:8080
model: qwen2.5-7b-instruct-q4_k_m       # whatever your server lists at /v1/models
```

See `cookbook/04-cjk-proofread.yml` for the local-first pattern.

**Tools on a local model.** A recipe with `provider: ollama` and a `tools:` list runs through the
same tool loop as a cloud model: the app talks to Ollama's OpenAI-style address, which carries tool
calls. So the commitment catcher can run with nothing leaving the computer, given a local model
that supports tools. A model that does not gets the plain chat instead; the run's trace says "cannot
use tools", and the model is not asked again in that session. Recipes with no tools (the brief, the
weekly review, the follow-up drafts) run on any local model.

### Tag-driven workflows

`trigger: on-tag-add` + `tag: meeting` lets you tag a freshly-typed meeting note `#meeting` and
trigger a "summarize + extract action items" recipe. Composes naturally with the write-cap (one
note touched = `write-cap: 1` is enough).

See `cookbook/06-meeting-notes-summary.yml`.

---

## Debugging recipes

- **The trace view is your debugger.** Every model call, every tool call, every tool result is
  there. Token counts and cost estimates per step.
- **Click "Run now" in Settings → Recipes** to test a recipe without waiting for its trigger.
- **Models lie about doing tool calls they didn't.** If the trace doesn't show a `tool_call` step,
  the call didn't happen — even if the model's text claims it did. Re-run with a stronger prompt.
- **Bad cron expressions are caught at parse time** (you'll see a YAML error in the recipe row).
- **Bad globs match nothing silently.** `match: "*.md"` only matches the workspace root, not subfolders;
  use `match: "**/*.md"` or `match: "daily/**/*.md"`.
- **`{{date:…}}` uses chrono format strings**, not strftime. `%Y-%m-%d` becomes `YYYY-MM-DD`.

---

## What recipes can't do

By design:

- **No multi-step orchestration across recipes.** Each run is one prompt → one tool loop. If you
  want "Recipe A then Recipe B," chain them via the trace: Recipe B reads `read_agent_trace` of
  Recipe A's run.
- **No external HTTP calls from the prompt.** The model only has the tools listed above. If you
  need to fetch from an external API, write a custom MCP tool (see the `solomd-mcp` source).
- **No long-running background work.** Recipes are bounded by the model's context window and
  the tool-loop cap (default 8 round-trips). Long jobs should be split into multiple scheduled
  runs.
- **No mutation of files outside the workspace.** The `resolve_in_workspace` check rejects any
  path that escapes the canonical workspace root.

---

## Related docs

- `docs/roadmap.md` — v4.0 plan + the strategic principles behind the safety model.
- `mcp-server/README.md` — the MCP surface for external clients (Claude Desktop, etc.).
- `app/src-tauri/src/recipes.rs` — schema definition (Rust types are the source of truth).
- `app/src-tauri/cookbook/` — every bundled recipe template.
- `scripts/v4-self-test.sh` — one-shot pass/fail across all 5 pillars.
  Run `./scripts/v4-self-test.sh` for the fast lane (~30s),
  `--with-release` to also link-check `cargo build --release` for the bin
  + mcp-server + frontend, or `--with-ollama` to add a live Ollama smoke test.
  Definition-of-Done for v4.0 requires this script to exit 0.
