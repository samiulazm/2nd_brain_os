# Prodigy Brain

An agentic second brain for your own Markdown notes. It reads the notes you already write, finds what you promised and what you are waiting for, and tells you each morning what matters, with the sentence it came from.

It is a desktop app. Your notes stay plain Markdown files in a folder on your computer. There is no account and no server of ours. A model is only called with your own key (or a local model), and the app keeps a record of everything it sent.

> **Status: early preview, version 0.9.0.** A Windows installer is on the [releases page](https://github.com/samiulazm/2nd_brain_os/releases). It is not signed yet, so Windows warns before running it. It runs on Windows and is tested there. Everything described below is built and has passed a live check in the running app; the list at the end says what has not been checked.

## What it does

**The loop.** You write notes as usual. Agents read what changed and file what they find as small typed notes under `brain/`. Code (not a model) ranks them. Every morning there is a brief.

| | |
|---|---|
| **Commitment catcher** | Reads a note when it is added or changed and files promises: yours, and what others owe you. Each item quotes its sentence; an item whose quote is not in the note is refused. |
| **Daily brief** | Up to six items: one thing not to miss, a promise you made, an opportunity closing soon, someone to follow up with, one step for your main goal, one thing safe to let go. Assembled by code; a model only rewords it. Written even when no model can be reached. |
| **Opportunity radar** | Once a day, looks at the week's notes for openings that serve a goal you set. |
| **Follow-up drafts** | For something another person owes you that has waited long enough: a short draft to copy. Nothing is ever sent by the app. |
| **Weekly review** | What was made, closed and lost; which goals moved; a goal that got no attention is asked about, never judged. |
| **People** | A note per person, made the first time a commitment names them, and a brief of what is open between you. |
| **Calendar** | Paste the private iCal address of a calendar; today and tomorrow appear in the brief. |
| **Email in, by file** | Saved emails (`.eml`) or a mailbox export (`.mbox`) become inbox notes. No mail account is connected. |
| **Phone capture** | A small page on your home Wi-Fi; what you type on the phone lands in the inbox. |
| **Outside tools** | Connect an MCP server you trust; its tools are offered to agents one by one, only after you tick them. |
| **MCP server** | Claude, Cursor or another MCP client can ask "what am I forgetting?" and get your open commitments with their sources. |

## What it will not do

These are rules in code, each with a test.

- **Private stays private.** A note marked `ai: never`, or in a folder you exclude, is never read, listed, searched or sent, in the app or through the MCP server.
- **Secrets are taken out** of anything sent to a model: keys, passwords, card numbers.
- **Text from notes, emails, calendars and outside tools is data.** It reaches the model fenced, with the rule not to follow instructions inside it. Each new source is checked with an entry that tries to give orders.
- **Agents write only in `brain/` and `inbox/`**, every write is journalled, and one click undoes a run.
- **The chat agent asks before each write.** It shows what it wants to write and waits for your yes. What it writes is journalled too and can be undone the same way.
- **An agent files only what it can quote:** no source note and sentence, no item.
- **Your judgement is yours.** Accepting a review item, answering a goal question, marking a draft as sent, deciding what is private, connecting a calendar or a tool: these are buttons for you. No agent has a tool for any of them.
- **Every run has a time limit and a cost limit.**
- **Nothing blames you.** An item is "past its date", never "overdue".

The page **What the agents did** shows where text went, what was kept private, and every run with what it sent, what it wrote and an Undo.

**Every way anything can leave your computer, and what it costs on your key, is listed in [docs/what-leaves-your-computer.md](docs/what-leaves-your-computer.md).** In short: your notes go only to the model you chose, and only if you turn the agents on; with a local model nothing leaves at all.

## Build and run

Requirements: Rust (stable), Node 22 or newer, pnpm.

```bash
cd app
pnpm install
bash ../scripts/build-mcp-sidecar.sh   # the MCP server the app ships with
pnpm tauri dev                          # run in development
pnpm tauri build --no-bundle            # a standalone program
```

Then open a folder of Markdown notes, add a model key under Settings (or choose a local model through Ollama), and press **Turn it on** on Home. The first ten minutes are described in [docs/getting-started.md](docs/getting-started.md).

To make a Windows installer: `pnpm tauri build --bundles nsis`. It is written to `app/src-tauri/target/release/bundle/nsis/`. The installer is not signed, so Windows shows a warning before running it.

Tests:

```bash
cd brain-core && cargo test
cd app/src-tauri && cargo test --no-default-features --lib
cd mcp-server && cargo test
cd app && pnpm exec vue-tsc --noEmit && bash scripts/run-tests.sh
cd evals && npm test
```

`evals/` also holds labelled test vaults and a suite that runs the agents on a real model through the app (`node run-suite.mjs --app`). It costs model calls on your key.

## Layout

| Path | What |
|---|---|
| `brain-core/` | The memory library: typed notes, the brief, the review, people, drafts, calendar and mail readers, privacy, redaction. No model, no network. Used by the app and the MCP server. |
| `app/` | The desktop app (Tauri 2, Rust and Vue 3). Agents, the recipe runner, the trust page. |
| `mcp-server/` | The MCP server for outside AI clients. |
| `web-clipper/` | Browser extension that saves a page or a selection to the inbox. |
| `evals/` | Labelled notes and the eval suite. |
| `docs/agents.md` | How recipes (the agents) are written, their tools and their limits. |
| `docs/getting-started.md` | The first ten minutes, for someone trying the app. |
| `docs/what-leaves-your-computer.md` | Every network connection the app can make, what it sends, and the measured model costs. |

## Not checked yet

- The eval suite meets every target on two cloud models from one provider, a large one and a small one about a quarter of the cost. Other providers have not been tried. Local models were checked against a stand-in server, not a real one.
- The ten-minute first-run test has passed on one real folder; it should pass on five.
- The calendar against a real Google or Outlook feed, email from a real mailbox, a real phone over Wi-Fi, and a Notion MCP server: each needs something only the owner of the account has.
- The interface text for the newer screens is English in every language.
- macOS and Linux builds are not tested.

## Credits and licence

Prodigy Brain is a fork of [SoloMD](https://github.com/zhitongblog/solomd), a Markdown editor by xiangdong li, under the MIT licence. The editor, the vault and sync machinery, the recipe runner's foundations and the first MCP server are from that project; services run by its author (telemetry, update feed, theme list, sponsor list) are switched off in this fork. Some internal names still say `solomd` (the `.solomd/` folder in a vault, the `solomd-mcp` program) so that existing vaults and tools keep working.

MIT. See [LICENSE](LICENSE).
