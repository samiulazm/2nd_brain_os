# What leaves your computer

Prodigy Brain keeps your notes as plain files in a folder on your computer. It has no account and no server of its own, and it collects no usage data. Some features do send things over the network. This page lists every one of them: what is sent, where, and when. Everything not on this list stays on your computer.

The page **What the agents did** (at the bottom of Home) shows the same thing for your own folder, run by run: which notes were sent to which model, what each run cost, and what it wrote.

## At a glance

| Feature | Sent to | What is sent | When | On by default |
|---|---|---|---|---|
| Agents (catcher, brief, radar, review, drafts) | The model provider you chose, with your key | Text from the notes the agent reads, and the facts the app gathered for the brief or review | When a note changes, and on each agent's schedule | No. Off until you press "Turn it on" |
| Chat panel | The model provider you chose | What you type, and text from the notes the agent reads | When you send a message | Reading only. Writing is off, and when on, asks before each write |
| Local model (Ollama) | Your own computer | Same as above | Same as above | No |
| Calendar | The calendar address you gave | A request for the calendar file. Nothing about your notes | At most every 30 minutes, while connected | No |
| Outside tools (MCP servers) | The program you connected, and whatever it talks to | The arguments of a tool call, with secrets removed | When an agent uses a tool you ticked | No. Nothing until you tick a tool |
| Check for updates | GitHub | A request for the newest release. Nothing about you | When you click, or once a day if you turn on "Check for updates automatically" | No. The automatic check is off until you turn it on |
| Phone capture | Nothing goes out. Your phone sends to this computer | What you type on the phone, over your home network, not encrypted | While switched on | No |
| Sync (WebDAV, Git, cloud drives) | The server you set up | Your notes | When you sync | No |
| Grammar check (LanguageTool) | Your own server, or languagetool.org | The text being checked | While on | No |

Nothing else contacts the network. The original project's telemetry, update feed, theme list and sponsor list are switched off in the code, and the welcome tour and settings no longer mention usage data.

## The model provider: the one that matters

Your notes reach a model provider only through the agents and the chat panel, and only after you choose a provider and enter a key. The app then applies these rules in code, not as instructions to the model:

- **A note marked `ai: never`**, or inside a folder you excluded, is never read by an agent and never sent. This holds in the app and in the MCP server.
- **Keys, passwords and card numbers** that look like secrets are taken out of everything sent, and the run counts how many.
- **Note text is sent marked as data**, with an instruction not to follow anything written inside it.
- **Each run records the notes it sent.** The page "What the agents did" lists them.
- **Each run stops at a time limit (5 minutes) and a cost limit (USD 1)** unless a recipe sets others.

What the provider does with the text is set by your agreement with that provider, not by this app. If nothing may leave your computer, use a local model through Ollama: then nothing goes out at all. A local model needs to support tool use for the catcher and the radar; the brief, the weekly review and the follow-up drafts work with any local model.

## What it costs on your key

Measured on 1 December 2026 with OpenAI models, through the app. Your costs depend on your provider, model and notes.

| What | `gpt-5.6-sol` | `gpt-5.4-mini` |
|---|---|---|
| Reading one changed note for promises | about USD 0.02 | about a quarter of that |
| Rewording the morning brief | under USD 0.02 | less |
| The opportunity radar, once a day | about USD 0.05 | less |
| The weekly review | about USD 0.02 | less |
| Wording follow-up drafts | about USD 0.01; nothing at all on a day with nothing to draft | less |
| Reading ten existing notes on first setup | about USD 0.50; Home shows an estimate before it starts | less |
| The whole evaluation suite (six test sets) | about USD 0.75 | about USD 0.18 |

The brief, the review and the drafts are assembled by the app's own code from your notes. The model only rewords them, so they send no note text: only the assembled facts. If no model can be reached, the app saves what it assembled instead.

## What other programs can read

The app runs two small servers on your computer, both reachable only from this computer (address 127.0.0.1) and both protected by a token:

- **The capture endpoint**, which the browser clipper uses to save pages to your inbox.
- **The MCP server**, which AI apps such as Claude or Cursor can use to read your notes, when you add it to them. It never returns a private note.

Phone capture is the one exception that listens on your home network, and only while you have it switched on. Its link carries a random key; without it every address answers "not found".
