# Getting started with Prodigy Brain

This is for someone trying the app for the first time. It takes about ten minutes.

## Before you start

You need two things.

1. **A folder of notes.** Plain Markdown files (`.md`). An Obsidian vault works as it is. A few notes are enough; notes that mention things you said you would do are best.
2. **A model.** Either a key from a model provider (OpenAI, Anthropic and others), or [Ollama](https://ollama.com) running on your computer with a model that supports tools.

On Windows, keep the notes folder outside `Documents` if "Controlled folder access" is on in Windows Security. Otherwise Windows stops the app from saving there, and the app will tell you so.

## The first ten minutes

1. **Open your folder.** File, Open folder.
2. **Home opens with a short setup.** It asks for one to three goals in your own words, then for the model. Type the key yourself; it is kept in the system keychain.
3. **Press "Turn it on".** This adds five small files to the folder, one per agent. Each file is a recipe you can read and change.
4. **Let it read what is already there.** Home offers to read your existing notes, newest first, and says what it will cost before it starts. Start with ten.
5. **Look at what it found.** Each item quotes the sentence it came from. Say what is true with the buttons under each item: Done, Useful, Wrong, Later, Let go.

From then on, a note you add or change is read within a minute or two, and a brief is written each morning while the app is running. Closing the window keeps it running in the tray.

## Moving from Mem

Mem stops on 15 January 2027 (notes are read-only from 18 December 2026). Its export is a folder of Markdown files, which is what Prodigy Brain reads.

1. In Mem: Settings, Exports, My Computer. You get a ZIP file.
2. Unzip it into a new folder, outside `Documents` if Windows blocks writing there.
3. Open that folder in Prodigy Brain and follow the steps above.

The export has a `notes/` folder (one file per note), a `collections/` folder of index pages that only list links, an `attachments/` folder and an `export-report.md`. The first read skips pages that are only links, so the collection pages cost nothing. Read the export report: Mem says some attachments or transcripts can be missing from a finished export.

## What each part is for

| On Home | What it is |
|---|---|
| Today's brief | Up to six things that matter today, each with why and a smallest next step. |
| A question about a goal | Shown when a goal got no attention for two weeks. You answer; nothing else changes a goal. |
| Follow-up drafts | A short message for something another person owes you. Copy it and send it yourself. |
| People | Who you have something open with. Click a name for what you owe them and what they owe you. |
| Capture | Type a thought. Add saved emails. Turn on capture from your phone. |
| What am I forgetting? | Every open promise, soonest first. |
| Calendar | Paste the private iCal address of a calendar to see today and tomorrow in the brief. |

The page **What the agents did** (bottom of Home) shows where your text went, what is kept private, every run with what it sent and wrote, and an Undo for each. It also shows how it is going in numbers, which you can copy if you want to share them.

## Keeping things private

- Put `ai: never` in the front matter of a note, and no agent or model will ever see it.
- On the page "What the agents did", name a folder to keep a whole folder out.
- Keys, passwords and card numbers are taken out of anything sent to a model.

## If something looks wrong

| What you see | What to do |
|---|---|
| "Turn it on" does nothing, or a notice about a locked folder | Windows is blocking the folder. Allow Prodigy Brain in Windows Security, or use a folder outside Documents. |
| No brief in the morning | The app has to be running. Turn on "Start at login" in setup. |
| An item that is not true | Press Wrong. It is counted, and it teaches you how far to trust the agent. |
| The chat agent wants to write something | It shows what, and waits. Allow, or do not. You can switch the question off in Settings, AI. |
| The agent wrote something you did not want | Open "What the agents did" and press Undo on that run. A note you edited since is left alone. A promise or opportunity you undo is not filed again from the same sentence; the app keeps a small dismissed note in brain/review/ to remember it. |
| A run stopped early | Every run has a time and a cost limit. The run's line says which one ended it. |

## Telling us how it went

On "What the agents did", open **Show my numbers as text**. It shows counts only: no titles, names or paths. Copy it and send it with a sentence about what was useful and what was not. That is the most helpful thing a first user can do.
