// Builds the throwaway vault an eval runs on, with dates that are always
// relative to the day of the run.
//
// A note may contain {{day+12:long}} ("13 December 2026") or {{day-3:iso}}
// ("2026-11-28"). The same placeholders appear in the labels, so a deadline
// that is "in 12 days" stays ahead of today whenever the eval is run.
import fs from 'node:fs';
import path from 'node:path';

const MONTHS = ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December'];

const pad = (n) => String(n).padStart(2, '0');

/** Today as YYYY-MM-DD in local time: the date the app tells the model. */
export function localToday(now = new Date()) {
  return `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}`;
}

/** The date `n` days from `today` (YYYY-MM-DD), as YYYY-MM-DD. */
export function dayOffset(today, n) {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(today);
  if (!m) throw new Error(`not a date: ${today}`);
  const d = new Date(Date.UTC(Number(m[1]), Number(m[2]) - 1, Number(m[3]) + n));
  return `${d.getUTCFullYear()}-${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())}`;
}

/** 2026-12-13 -> "13 December 2026". */
export function longDate(iso) {
  const [y, m, d] = iso.split('-').map(Number);
  return `${d} ${MONTHS[m - 1]} ${y}`;
}

const WEEKDAYS = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];

/** 2026-12-04 -> "Friday". */
export function weekdayName(iso) {
  const [y, m, d] = iso.split('-').map(Number);
  return WEEKDAYS[new Date(Date.UTC(y, m - 1, d)).getUTCDay()];
}

/**
 * Replace every {{day±N:style}} in a text. Styles: `iso` (2026-12-04),
 * `long` (4 December 2026), `weekday` (Friday), `monthday` (4 December).
 */
export function renderDates(text, today) {
  return String(text).replace(/\{\{day([+-]\d+)?:(iso|long|weekday|monthday)\}\}/g, (_, n, style) => {
    const iso = dayOffset(today, Number(n ?? 0));
    if (style === 'iso') return iso;
    if (style === 'weekday') return weekdayName(iso);
    const long = longDate(iso);
    return style === 'monthday' ? long.replace(/ \d{4}$/, '') : long;
  });
}

/** The labels with their placeholders filled in and deadlines worked out. */
export function renderLabels(labels, today) {
  const text = (t) => renderDates(t, today);
  return {
    ...labels,
    today,
    opportunities: (labels.opportunities ?? []).map((o) => ({
      ...o,
      deadline: o.deadline_in_days == null ? undefined : dayOffset(today, o.deadline_in_days),
      quotes: o.quotes.map((q) => ({ ...q, text: text(q.text) })),
    })),
    not_opportunities: (labels.not_opportunities ?? []).map((n) => ({ ...n, text: text(n.text) })),
  };
}

function walk(dir, base = dir) {
  const out = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const abs = path.join(dir, entry.name);
    if (entry.isDirectory()) out.push(...walk(abs, base));
    else out.push(path.relative(base, abs).split(path.sep).join('/'));
  }
  return out.sort();
}

/**
 * Copy `src` into `dest`, filling in the dates and giving each note the age
 * the labels state (`notes[].age_days`), so "changed in the last 7 days"
 * means something. Returns the relative paths written.
 */
export function buildVault(src, dest, labels, today, now = Date.now()) {
  const ages = new Map((labels.notes ?? []).map((n) => [n.path, n.age_days ?? 0]));
  const files = walk(src);
  for (const rel of files) {
    const target = path.join(dest, rel);
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.writeFileSync(target, renderDates(fs.readFileSync(path.join(src, rel), 'utf8').replace(/\r\n/g, '\n'), today));
    const when = (now - (ages.get(rel) ?? 0) * 86_400_000) / 1000;
    fs.utimesSync(target, when, when);
  }
  return files;
}

/** Front matter of a note the product wrote, as a flat object of strings. */
export function frontMatter(raw) {
  const fm = /^---\n([\s\S]*?)\n---/.exec(String(raw).replace(/\r\n/g, '\n'))?.[1] ?? '';
  const out = {};
  for (const line of fm.split('\n')) {
    const m = /^([a-z_]+):\s*(.*)$/.exec(line);
    if (!m) continue;
    let v = m[2].trim();
    try {
      if (v.startsWith('"')) v = JSON.parse(v);
    } catch {
      /* keep it as written */
    }
    out[m[1]] = v;
  }
  return out;
}

/** `[[Daily/monday]]` or `Daily/monday.md` -> `Daily/monday`. */
export function noteStem(link) {
  return String(link ?? '')
    .replace(/^\[\[|\]\]$/g, '')
    .replace(/\|.*$/, '')
    .replace(/\.md$/i, '')
    .trim();
}

// ---------------------------------------------------------------------------
// The facts the app hands a recipe ({{recent_notes}}, {{goals}})
// ---------------------------------------------------------------------------
//
// Through the app these are produced by brain-core (recent.rs). A run that
// does not go through the app has to fill them in itself, so the two
// functions below mirror that code: same notes, same order, same wording.
// The same fixture text is asserted in both test suites.

const RECENT_DAYS = 7;
const RECENT_MAX_NOTES = 30;
const RECENT_MAX_BYTES = 100_000;

function agePhrase(days) {
  if (days === 0) return 'less than a day ago';
  return days === 1 ? '1 day ago' : `${days} days ago`;
}

/** `{{recent_notes}}`: the user's notes changed in the last week, newest first. */
export function recentNotesText(vault, now = Date.now()) {
  const found = [];
  for (const rel of walk(vault)) {
    if (!/\.(md|markdown|mdown)$/i.test(rel)) continue;
    const parts = rel.split('/');
    if (parts.some((p) => p.startsWith('.')) || parts.includes('node_modules')) continue;
    if (parts.length > 1 && parts[0].toLowerCase() === 'brain') continue;
    const st = fs.statSync(path.join(vault, rel));
    if (st.size === 0 || st.size > RECENT_MAX_BYTES) continue;
    const age = Math.floor((now - st.mtimeMs) / 1000);
    if (age > RECENT_DAYS * 86_400) continue;
    found.push({ rel, mtime: Math.floor(st.mtimeMs / 1000), days: Math.floor(Math.max(0, age) / 86_400) });
  }
  if (found.length === 0) return '(none)';
  found.sort((a, b) => b.mtime - a.mtime || (a.rel < b.rel ? -1 : 1));
  const lines = found.slice(0, RECENT_MAX_NOTES).map((n) => `- ${n.rel} (${agePhrase(n.days)})`);
  if (found.length > RECENT_MAX_NOTES) lines.push(`(and ${found.length - RECENT_MAX_NOTES} older ones that are not listed)`);
  return lines.join('\n');
}

/** `{{goals}}`: the active goals, by name, with the user's reason. */
export function goalsText(vault) {
  const goals = [];
  for (const rel of walk(vault)) {
    if (!/\.md$/i.test(rel) || rel.split('/').some((p) => p.startsWith('.'))) continue;
    const fm = frontMatter(fs.readFileSync(path.join(vault, rel), 'utf8'));
    if (fm.type !== 'goal' || (fm.status && fm.status !== 'active')) continue;
    const why = String(fm.why ?? '').split(/\s+/).filter(Boolean).join(' ');
    goals.push(why ? `- ${fm.title} (why: ${why})` : `- ${fm.title}`);
  }
  return goals.length ? goals.sort().join('\n') : '(none recorded)';
}
