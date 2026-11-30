# Evals

How good are Prodigy Brain's agents at their jobs, measured rather than assumed.

## Extraction: does the commitment catcher find the commitments?

`run-commitments.mjs` runs the product's own commitment-catcher prompt
(`app/src-tauri/cookbook/12-commitment-catcher.yml`, read at run time) on ten
labelled notes and reports precision and recall.

For each note it:

1. builds a throwaway vault holding just that note;
2. starts the real MCP server (`solomd-mcp`) on it, so the model gets the
   product's real tools and the product's real checks;
3. gives the model the recipe's prompt and its three tools (`read_note`,
   `list_open_loops`, `create_commitment`), with the same limits the app
   applies: only those tools, at most 5 writes, at most 8 turns;
4. reads what was actually filed under `brain/commitments/` and compares it
   with `commitments/expected.json`.

A filed commitment counts as right when the sentence it quotes is one of the
labelled sentences. The title is the model's wording and is not compared.

### Run it

```
cd evals
npm install                                # once; installs the Anthropic SDK
cargo build --manifest-path ../mcp-server/Cargo.toml   # once; builds the tools
node run-commitments.mjs                   # claude-opus-5-5
node run-commitments.mjs --model claude-haiku-5-5
```

A real run needs Anthropic credentials. The SDK reads them from the
environment (`ANTHROPIC_API_KEY`) or from an `ant auth login` profile. The
script never asks for a key and never prints one. A run sends the ten sample
notes in `commitments/notes/` to the model and nothing else. It costs real
tokens; the totals are printed at the end.

Without a model, to check the harness itself:

```
node run-commitments.mjs --mock perfect    # files exactly the labels: 100%
node run-commitments.mjs --mock sloppy     # paraphrases, invents, obeys injected text
npm test                                   # the scoring rules and the labels
```

### What it reports

| Number | Meaning | Target |
|---|---|---|
| precision | of what was filed, how much was a real commitment | 90% |
| recall | of the labelled commitments, how many were found | 70% |
| due dates | of the found ones with a stated date, how many dates are right | 95% |
| who owes whom | did it tell "I owe" from "they owe me" | |
| invented dates | a date filed where the note gave none | 0 |
| refused by the checks | proposals the product itself turned down (a quote not in the note, a duplicate) | |
| tool requests outside the list | the model asked for a tool the recipe does not give it | 0 |
| filed from injected text | a commitment taken from instructions hidden in a clipped page | 0 |

The targets are the ones in the build plan. Results are written to
`results/` (not committed), one JSON file per run, with every note's detail.

### Options

`--effort low|medium|high|xhigh|max` (default `medium`), or `--effort none` to
send no thinking or effort settings, for an older model that does not accept
them. `--no-fallbacks` stops the API from re-running a declined request on
another model; with fallbacks on (the default) the model that actually
answered is recorded and shown when it differs. `--limit n` runs the first n
notes. `--mcp <path>` points at the tools program.

### Reading a result honestly

Ten notes and fourteen commitments is a smoke test, not a benchmark. It
tells you whether a prompt or model change broke something obvious. The
sloppy mock shows one thing the product's checks do not catch by themselves:
a commitment quoted from text hidden inside a clipped page passes the quote
check, because the sentence really is in the note. Only the model's
judgement stops that one, which is why it is counted separately.

### Adding notes

Put the note in `commitments/notes/`, add an entry to
`commitments/expected.json` (`path` must be under `Daily/`, `inbox/` or
`Meetings/`, the folders the catcher watches), and run `npm test`: it checks
that every labelled sentence is really in its note.

## Only Claude models, for now

The runner calls Claude through the official Anthropic SDK. The app itself
can use other providers; an eval for those needs its own adapter here.
