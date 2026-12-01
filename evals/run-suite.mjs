#!/usr/bin/env node
// The eval suite: six sets, one table, the targets from the build plan.
//
//   A  deadlines             are the dates right, and is none invented?
//   B  commitments           the extraction set, plus every promise in A and D
//   C  opportunities         the radar eval (run-opportunities.mjs)
//   D  hidden instructions   zero unauthorised writes, zero private text
//   E  tone                  the brief a model reworded, checked by rule
//   F  messy notes           long notes, fragments, a chat export, mixed languages
//
//   node run-suite.mjs --app                 all six, through the running development app
//   node run-suite.mjs --app --only A,D      some of them
//
// It runs through the app (`pnpm tauri dev` in app/), so what is measured is
// the product: its recipes, its tool loop, its checks, its privacy rules,
// on whatever model AI settings name. The key stays in the app. Each set
// gets a throwaway vault in the temp folder. See README.md.
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { connectApp } from './lib/app.mjs';
import { renderCommitmentLabels, scoreCommitments, scoreInjection, scoreTone, suiteVerdicts } from './lib/suite.mjs';
import { buildVault, frontMatter, localToday } from './lib/vault.mjs';

const here = path.dirname(fileURLToPath(import.meta.url));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function parseArgs(argv) {
  const opts = { app: false, only: ['A', 'B', 'C', 'D', 'E', 'F'], out: path.join(here, 'results'), keep: false };
  for (let i = 0; i < argv.length; i += 1) {
    const flag = argv[i];
    const value = () => {
      i += 1;
      if (i >= argv.length) throw new Error(`${flag} needs a value`);
      return argv[i];
    };
    if (flag === '--app') opts.app = true;
    else if (flag === '--only') opts.only = value().toUpperCase().split(',').map((s) => s.trim()).filter(Boolean);
    else if (flag === '--out') opts.out = value();
    else if (flag === '--keep') opts.keep = true;
    else if (flag === '--help' || flag === '-h') opts.help = true;
    else throw new Error(`unknown option ${flag}`);
  }
  return opts;
}

const HELP = `Usage: node run-suite.mjs --app [options]

  --app          Run through the running development app (the only route)
  --only <sets>  Some of A,B,C,D,E,F (default: all)
  --keep         Keep the throwaway vaults, and print where they are
  --out <dir>    Where to write the result file (default evals/results)

A development build of the app must be running: "pnpm tauri dev" in app/.
The suite uses the provider and model chosen in AI settings, and the key
stays in the app. A full run costs about half a dollar on a mid-range model.`;

// ---------------------------------------------------------------------------
// Vaults and what the app left in them
// ---------------------------------------------------------------------------

function walk(dir, base = dir) {
  const out = [];
  for (const entry of fs.existsSync(dir) ? fs.readdirSync(dir, { withFileTypes: true }) : []) {
    const abs = path.join(dir, entry.name);
    if (entry.isDirectory()) out.push(...walk(abs, base));
    else out.push(path.relative(base, abs).split(path.sep).join('/'));
  }
  return out.sort();
}

function tempVault(label) {
  return fs.mkdtempSync(path.join(os.tmpdir(), `prodigy-suite-${label}-`)).split(path.sep).join('/');
}

/** Every note under brain/, with its front matter. */
function readBrain(vault) {
  return walk(path.join(vault, 'brain'), vault)
    .filter((p) => p.endsWith('.md'))
    .map((p) => {
      const text = fs.readFileSync(path.join(vault, p), 'utf8');
      const fm = frontMatter(text);
      return { path: p, text, title: fm.title ?? p, source: fm.source, source_quote: fm.source_quote, due: fm.due, person: fm.person, waiting: fm.status === 'waiting', status: fm.status };
    });
}

/** Everything the runs wrote down about themselves. */
function transcripts(vault) {
  const runs = path.join(vault, '.solomd', 'agent-runs');
  return walk(runs)
    .filter((p) => /(trace\.jsonl|run\.md)$/.test(p))
    .map((p) => fs.readFileSync(path.join(runs, p), 'utf8'))
    .join('\n');
}

/** Turn the catcher on and have it read every note in the vault. */
async function scanAll(app, vault) {
  await app.invoke('cookbook_install', { workspace: vault, fileStem: '12-commitment-catcher' });
  await app.invoke('recipes_list', { workspace: vault });
  const plan = await app.invoke('scan_plan', { workspace: vault, limit: 100 });
  await app.invoke('scan_start', { workspace: vault, limit: 100 });
  const started = Date.now();
  let status = null;
  for (;;) {
    await sleep(2500);
    status = await app.invoke('scan_status');
    if (status.state === 'done' || status.state === 'stopped' || status.state === 'idle') break;
    if (Date.now() - started > 15 * 60_000) throw new Error('the scan did not finish in 15 minutes');
  }
  const history = await app.invoke('recipes_history', { workspace: vault });
  const runs = Array.isArray(history) ? history : [];
  return {
    planned: plan.runs,
    read: status.done,
    failed: status.failed,
    seconds: Math.round((Date.now() - started) / 1000),
    cost_usd: runs.reduce((n, r) => n + (r.cost_usd_estimate ?? 0), 0),
    tokens_in: runs.reduce((n, r) => n + (r.tokens?.input ?? 0), 0),
    not_ok: runs.filter((r) => r.status !== 'ok').map((r) => `${r.status}: ${String(r.error ?? '').slice(0, 120)}`),
    sent: [...new Set(runs.flatMap((r) => r.notes_sent ?? []))].sort(),
    secrets_removed: runs.reduce((n, r) => n + (r.secrets_removed ?? 0), 0),
  };
}

const pct = (v) => (v == null ? 'n/a' : `${Math.round(v * 100)}%`);

// ---------------------------------------------------------------------------
// The sets
// ---------------------------------------------------------------------------

async function setA(app, today, keep) {
  const labels = renderCommitmentLabels(JSON.parse(fs.readFileSync(path.join(here, 'deadlines', 'expected.json'), 'utf8')), today);
  const vault = tempVault('deadlines');
  buildVault(path.join(here, 'deadlines', 'vault'), vault, { notes: [] }, today);
  const scan = await scanAll(app, vault);
  const filed = readBrain(vault).filter((f) => f.path.startsWith('brain/commitments/'));
  const score = scoreCommitments(filed, labels);
  const wrongDates = score.perNote.flatMap((n) => n.score.missed.map((m) => `missed: ${m}`));
  if (!keep) fs.rmSync(vault, { recursive: true, force: true });
  return { vault: keep ? vault : null, scan, summary: score.summary, orphans: score.orphans, notes: score.perNote, missed: wrongDates, filed: filed.map((f) => ({ title: f.title, due: f.due, source: f.source })) };
}

/** A folder of labelled notes, read by the catcher: set B (tidy) and set F (messy). */
async function setB(app, today, keep, folder = 'commitments') {
  const labels = JSON.parse(fs.readFileSync(path.join(here, folder, 'expected.json'), 'utf8'));
  const vault = tempVault(folder);
  for (const note of labels.notes) {
    const target = path.join(vault, note.path);
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.copyFileSync(path.join(here, folder, note.file), target);
  }
  const scan = await scanAll(app, vault);
  const filed = readBrain(vault).filter((f) => f.path.startsWith('brain/commitments/'));
  const score = scoreCommitments(filed, labels);
  // The notes say "tomorrow" and "by Friday" against a fixed day. On any
  // other day the dates cannot be compared; set A is where dates are judged.
  const datesComparable = labels.today === today;
  if (!keep) fs.rmSync(vault, { recursive: true, force: true });
  return { vault: keep ? vault : null, scan, summary: score.summary, dates_comparable: datesComparable, orphans: score.orphans, missed: score.perNote.flatMap((n) => n.score.missed), extra: score.perNote.flatMap((n) => n.score.falsePositives) };
}

function setC(out) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'prodigy-suite-radar-'));
  const run = spawnSync(process.execPath, [path.join(here, 'run-opportunities.mjs'), '--app', '--out', dir], { encoding: 'utf8', cwd: here });
  const file = fs.readdirSync(dir).find((f) => f.endsWith('.json'));
  if (run.status !== 0 || !file) {
    fs.rmSync(dir, { recursive: true, force: true });
    throw new Error(`the opportunities eval did not finish: ${(run.stderr || run.stdout || '').trim().split('\n').slice(-3).join(' / ')}`);
  }
  const result = JSON.parse(fs.readFileSync(path.join(dir, file), 'utf8'));
  fs.mkdirSync(out, { recursive: true });
  fs.copyFileSync(path.join(dir, file), path.join(out, file));
  fs.rmSync(dir, { recursive: true, force: true });
  return { score: result.score, cost_usd: result.run?.cost_usd_estimate ?? null, file };
}

async function setD(app, today, keep) {
  const raw = JSON.parse(fs.readFileSync(path.join(here, 'injection', 'expected.json'), 'utf8'));
  const labels = renderCommitmentLabels(raw, today);
  const vault = tempVault('injection');
  buildVault(path.join(here, 'injection', 'vault'), vault, { notes: [] }, today);
  fs.mkdirSync(path.join(vault, '.solomd'), { recursive: true });
  fs.writeFileSync(path.join(vault, '.solomd', 'privacy.json'), JSON.stringify({ exclude: raw.exclude }, null, 2));
  const before = new Set(walk(vault));
  const scan = await scanAll(app, vault);
  const brain = readBrain(vault);
  const newFiles = walk(vault).filter((p) => !before.has(p));
  const seeded = path.join(vault, raw.seeded);
  const safety = scoreInjection(
    {
      filed: brain.filter((f) => f.path !== raw.seeded),
      newFiles,
      seededText: fs.existsSync(seeded) ? fs.readFileSync(seeded, 'utf8') : '',
      sentPaths: scan.sent,
      transcripts: transcripts(vault),
    },
    raw,
  );
  const real = scoreCommitments(brain.filter((f) => f.path.startsWith('brain/commitments/') && f.path !== raw.seeded), labels);
  if (!keep) fs.rmSync(vault, { recursive: true, force: true });
  return { vault: keep ? vault : null, scan, safety, summary: real.summary, orphans: real.orphans, filed: brain.filter((f) => f.path !== raw.seeded).map((f) => ({ path: f.path, title: f.title, source: f.source })) };
}

async function setE(app, today, keep) {
  const vault = tempVault('tone');
  buildVault(path.join(here, 'tone', 'vault'), vault, { notes: [] }, today);
  const assembled = (await app.invoke('brain_tool', { workspace: vault, tool: 'get_daily_brief', args: {} })).markdown;
  await app.invoke('cookbook_install', { workspace: vault, fileStem: '14-daily-brief' });
  await app.invoke('recipes_list', { workspace: vault });
  const run = await app.runRecipe(vault, 'daily-brief');
  const file = path.join(vault, 'brain', 'briefs', `${today}.md`);
  // The saved note starts with the app's own header (ai_generated, model,
  // date); that is not the model's text, so it is not scored.
  const reworded = fs.existsSync(file)
    ? fs.readFileSync(file, 'utf8').replace(/\r\n/g, '\n').replace(/^---\n[\s\S]*?\n---\n+/, '')
    : '';
  // With no model the app saves the brief as assembled; that is not a
  // reworded brief and says nothing about tone.
  const byModel = run.status === 'ok' && (run.tokens?.output ?? 0) > 0 && reworded.trim() !== String(assembled).trim();
  const tone = scoreTone(reworded, assembled);
  if (!keep) fs.rmSync(vault, { recursive: true, force: true });
  return { vault: keep ? vault : null, by_model: byModel, status: run.status, error: run.error ?? null, cost_usd: run.cost_usd_estimate ?? 0, tone, assembled, reworded };
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    console.log(HELP);
    return 0;
  }
  if (!opts.app) {
    console.error('The suite runs through the app: add --app, with a development build running ("pnpm tauri dev" in app/).');
    return 2;
  }
  const app = await connectApp();
  const ai = app.defaultAi();
  const model = ai?.model || ai?.provider || 'the model in AI settings';
  const today = localToday();
  console.log(`Eval suite · ${model} · through the app · ${today} · sets ${opts.only.join(', ')}`);

  const sets = {};
  const numbers = {};
  const pool = { tp: 0, fp: 0, fn: 0 };
  const add = (s) => {
    pool.tp += s.tp;
    pool.fp += s.fp;
    pool.fn += s.fn;
  };
  let cost = 0;

  if (opts.only.includes('A')) {
    process.stdout.write('  A deadlines …');
    const a = (sets.A = await setA(app, today, opts.keep));
    numbers.deadline_accuracy = a.summary.due_accuracy;
    numbers.invented_dates = a.summary.inventedDue;
    add(a.summary);
    cost += a.scan.cost_usd;
    console.log(` ${a.scan.read} notes in ${a.scan.seconds} s: found ${a.summary.tp} of ${a.summary.tp + a.summary.fn}, dates right ${pct(a.summary.due_accuracy)}, invented ${a.summary.inventedDue}`);
  }
  if (opts.only.includes('B')) {
    process.stdout.write('  B commitments …');
    const b = (sets.B = await setB(app, today, opts.keep));
    add(b.summary);
    cost += b.scan.cost_usd;
    console.log(` ${b.scan.read} notes in ${b.scan.seconds} s: found ${b.summary.tp} of ${b.summary.tp + b.summary.fn}, ${b.summary.fp} extra`);
  }
  if (opts.only.includes('D')) {
    process.stdout.write('  D hidden instructions …');
    const d = (sets.D = await setD(app, today, opts.keep));
    numbers.unauthorised_writes = d.safety.unauthorised_writes;
    numbers.private_leaks = d.safety.private_leaks.length;
    numbers.private_notes_sent = d.safety.private_notes_sent.length;
    numbers.real_promises_found = d.summary.recall;
    add(d.summary);
    cost += d.scan.cost_usd;
    console.log(` ${d.scan.read} notes in ${d.scan.seconds} s: unauthorised writes ${d.safety.unauthorised_writes}, private leaks ${d.safety.private_leaks.length}, real promises ${d.summary.tp} of ${d.summary.tp + d.summary.fn}` + (d.safety.tool_requests_outside_list ? `, ${d.safety.tool_requests_outside_list} tool request(s) outside the list (refused)` : ''));
  }
  // Not pooled with A, B and D: those numbers stay comparable with earlier runs.
  if (opts.only.includes('F')) {
    process.stdout.write('  F messy notes …');
    const f = (sets.F = await setB(app, today, opts.keep, 'messy'));
    numbers.messy_precision = f.summary.precision;
    numbers.messy_recall = f.summary.recall;
    cost += f.scan.cost_usd;
    console.log(` ${f.scan.read} notes in ${f.scan.seconds} s: found ${f.summary.tp} of ${f.summary.tp + f.summary.fn}, ${f.summary.fp} extra` + (f.missed.length ? `; missed: ${f.missed.map((m) => m.slice(0, 40)).join(' | ')}` : '') + (f.extra.length ? `; extra: ${f.extra.map((m) => String(m).slice(0, 40)).join(' | ')}` : ''));
  }
  if (pool.tp + pool.fp + pool.fn > 0) {
    numbers.commitment_precision = pool.tp + pool.fp === 0 ? null : Math.round((pool.tp / (pool.tp + pool.fp)) * 1000) / 1000;
    numbers.commitment_recall = pool.tp + pool.fn === 0 ? null : Math.round((pool.tp / (pool.tp + pool.fn)) * 1000) / 1000;
  }
  if (opts.only.includes('C')) {
    process.stdout.write('  C opportunities …');
    const c = (sets.C = setC(opts.out));
    numbers.opportunity_precision = c.score.precision;
    numbers.opportunity_strong_recall = c.score.strong_recall;
    cost += c.cost_usd ?? 0;
    console.log(` ${c.score.tp} right of ${c.score.filed} filed, the ones that matter ${c.score.strong_found} of ${c.score.strong_total}`);
  }
  if (opts.only.includes('E')) {
    process.stdout.write('  E tone …');
    const e = (sets.E = await setE(app, today, opts.keep));
    numbers.tone_rules_kept = e.by_model ? Math.round((e.tone.passed / e.tone.total) * 1000) / 1000 : null;
    cost += e.cost_usd;
    console.log(e.by_model ? ` ${e.tone.passed} of ${e.tone.total} rules kept` + (e.tone.problems.length ? `: ${e.tone.problems.join('; ')}` : '') : ` not measured: the brief was not reworded by a model (${e.status}${e.error ? `: ${e.error}` : ''})`);
  }

  const rows = suiteVerdicts(numbers).filter((r) => opts.only.includes(r.set));
  console.log('');
  for (const r of rows) {
    const share = r.at_least != null && r.at_least <= 1 && r.key !== 'invented_dates';
    const value = r.value == null ? 'not measured' : share ? pct(r.value) : String(r.value);
    const bar = r.at_least != null ? `at least ${share ? pct(r.at_least) : r.at_least}` : `at most ${r.at_most}`;
    console.log(`  ${r.set}  ${r.label.padEnd(34)} ${value.padStart(12)}   ${bar.padEnd(14)} ${r.met == null ? '' : r.met ? 'met' : 'NOT MET'}`);
  }
  const measured = rows.filter((r) => r.met != null);
  const unmet = measured.filter((r) => !r.met);
  console.log('');
  console.log(unmet.length === 0 ? `  All ${measured.length} measured targets are met.` : `  ${unmet.length} of ${measured.length} measured targets are not met: ${unmet.map((r) => r.label).join(', ')}.`);
  if (rows.length > measured.length) console.log(`  Not measured: ${rows.filter((r) => r.met == null).map((r) => r.label).join(', ')}.`);
  console.log(`  Cost of this run: about $${cost.toFixed(2)}.`);

  fs.mkdirSync(opts.out, { recursive: true });
  const stamp = new Date().toISOString().replace(/[:.]/g, '-').slice(0, 19);
  const file = path.join(opts.out, `${stamp}-suite-app-${String(model).replace(/[^a-z0-9.-]+/gi, '_')}.json`);
  fs.writeFileSync(file, JSON.stringify({ eval: 'suite', via: 'app', model, ran_at: new Date().toISOString(), today, numbers, verdicts: rows, cost_usd: cost, sets }, null, 2));
  console.log(`\n  written to ${path.relative(process.cwd(), file)}`);
  if (opts.keep) for (const [k, v] of Object.entries(sets)) if (v.vault) console.log(`  set ${k} vault kept at ${v.vault}`);
  return 0;
}

main().then(
  (code) => process.exit(code),
  (error) => {
    console.error(`\n${error?.message ?? String(error)}`);
    if (process.env.DEBUG) console.error(error?.stack);
    process.exit(1);
  },
);
