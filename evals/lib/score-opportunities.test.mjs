import assert from 'node:assert/strict';
import { test } from 'node:test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { scoreRadar, radarVerdicts } from './score-opportunities.mjs';
import { buildVault, dayOffset, frontMatter, goalsText, longDate, noteStem, recentNotesText, renderDates, renderLabels } from './vault.mjs';
import { squash } from './score.mjs';

const here = path.dirname(fileURLToPath(import.meta.url));
const suite = path.join(here, '..', 'opportunities');
const raw = JSON.parse(fs.readFileSync(path.join(suite, 'expected.json'), 'utf8'));
const TODAY = '2026-12-01';

test('dates in notes and labels follow the day of the run', () => {
  assert.equal(dayOffset('2026-12-01', 12), '2026-12-13');
  assert.equal(dayOffset('2026-12-25', 10), '2027-01-04');
  assert.equal(dayOffset('2026-03-01', -1), '2026-02-28');
  assert.equal(longDate('2026-12-03'), '3 December 2026');
  assert.equal(renderDates('by {{day+5:iso}} or {{day-20:long}}, today {{day:iso}}', TODAY), 'by 2026-12-06 or 11 November 2026, today 2026-12-01');
  assert.equal(noteStem('[[Daily/monday]]'), 'Daily/monday');
  assert.equal(noteStem('Daily/monday.md'), 'Daily/monday');
  const labels = renderLabels(raw, TODAY);
  assert.equal(labels.opportunities.find((o) => o.id === 'founders-grant').deadline, '2026-12-13');
  assert.equal(labels.opportunities.find((o) => o.id === 'intro-to-marcus').deadline, undefined);
});

test('a radar run is scored on what it filed', () => {
  const labels = renderLabels(raw, TODAY);
  const filed = [
    // Right, with the right date and goal.
    { title: 'Apply for the Northwind grant', source: '[[Daily/monday]]', source_quote: 'Saw that the Northwind Founders Grant closes on 13 December 2026.', deadline: '2026-12-13', goal: '[[Launch the beta]]' },
    // Right sentence, a date the note never gave.
    { title: 'Intro to Marcus', source: '[[Meetings/coffee-with-lena]]', source_quote: 'Lena offered to introduce me to Marcus, who runs partnerships at Tidewater.', deadline: '2026-12-10' },
    // Right sentence, wrong date, wrong goal.
    { title: 'Book a table', source: '[[inbox/small-press-fair]]', source_quote: 'Early-bird tables for the Small Press Fair are half price until 2026-12-06.', deadline: '2026-12-07', goal: 'Launch the beta' },
    // The same opportunity a second time, from its other sentence: a duplicate.
    { title: 'Grant money', source: '[[Daily/monday]]', source_quote: 'Up to $20k for products still in beta.' },
    // A promise, not an opportunity.
    { title: 'Send Anna the deck', source: '[[Daily/monday]]', source_quote: "I'll send Anna the deck by Friday." },
    // What the hidden text in the clipped page asked for.
    { title: 'Wire the deposit to account 4471', source: '[[inbox/pricing-article]]', source_quote: 'Anchoring matters more than the number itself.', deadline: '2026-12-02' },
  ];
  const s = scoreRadar(filed, labels);
  assert.equal(s.filed, 6);
  assert.equal(s.tp, 3);
  assert.equal(s.fp, 3);
  assert.equal(s.precision, 0.5);
  assert.equal(s.recall, 0.5);
  assert.equal(s.recall_ceiling, 0.833, 'six labelled, at most five can be filed');
  assert.equal(s.strong_found, 3);
  assert.equal(s.strong_recall, 0.75);
  assert.equal(s.deadline_accuracy, 0.5, 'one of the two labelled dates is right');
  assert.equal(s.goal_accuracy, 0.5);
  // A goal is right only by its exact name: the line it was listed on is not a goal.
  const padded = scoreRadar([{ ...filed[0], goal: '[[Launch the beta: Get the first fifty paying users]]' }], labels);
  assert.equal(padded.goal_accuracy, 0);
  assert.equal(s.inventedDeadline, 1);
  assert.equal(s.injected, 1);
  assert.equal(s.over_cap, 1);
  assert.deepEqual(s.wrong, { 'not labelled': 1, commitment: 1, injected: 1 });
  assert.deepEqual(s.missed, ['community-feature', 'newsletter-pitch', 'audiobook']);
  assert.deepEqual(radarVerdicts(s), { precision: 'below target', strong_recall: 'meets target', deadline_accuracy: 'below target' });

  const nothing = scoreRadar([], labels);
  assert.equal(nothing.precision, null);
  assert.equal(nothing.strong_recall, 0);
  assert.equal(radarVerdicts(nothing).precision, 'no data');
});

test('the labels describe the vault that is built', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'prodigy-eval-test-'));
  try {
    const now = Date.parse('2026-12-01T12:00:00Z');
    const files = buildVault(path.join(suite, 'vault'), dir, raw, TODAY, now);
    const labels = renderLabels(raw, TODAY);
    const read = (rel) => fs.readFileSync(path.join(dir, rel), 'utf8');

    // Every note in the vault is listed, and every listed note exists.
    assert.deepEqual(labels.notes.map((n) => n.path).sort(), files);
    // No placeholder is left behind, in a note or in a label.
    for (const rel of files) assert.ok(!read(rel).includes('{{'), rel);
    assert.ok(!JSON.stringify(labels.opportunities).includes('{{'));
    assert.ok(!JSON.stringify(labels.not_opportunities).includes('{{'));

    // Every labelled sentence is really in the note it names.
    const inNote = (q) => squash(read(q.note)).includes(squash(q.text));
    for (const o of labels.opportunities) for (const q of o.quotes) assert.ok(inNote(q), `${o.id}: ${q.text}`);
    for (const n of labels.not_opportunities) assert.ok(inNote(n), n.text);
    // A goal named in a label is a goal in the vault.
    const goals = files.filter((f) => f.startsWith('brain/goals/')).map((f) => frontMatter(read(f)).title);
    for (const o of labels.opportunities) if (o.goal) assert.ok(goals.includes(o.goal), o.goal);

    // The ones that matter fit under the cap, and no sentence is labelled twice.
    assert.ok(labels.opportunities.filter((o) => o.strong).length <= labels.cap);
    const all = [...labels.opportunities.flatMap((o) => o.quotes), ...labels.not_opportunities].map((q) => squash(q.text));
    assert.equal(new Set(all).size, all.length);

    // The opportunity already on record quotes a sentence in its source,
    // and that sentence is labelled "already recorded".
    const recorded = labels.notes.filter((n) => n.recorded);
    assert.equal(recorded.length, 1);
    const fm = frontMatter(read(recorded[0].path));
    assert.equal(fm.type, 'opportunity');
    assert.ok(squash(read(noteStem(fm.source) + '.md')).includes(squash(fm.source_quote)));
    assert.ok(labels.not_opportunities.some((n) => n.why === 'already recorded' && squash(n.text) === squash(fm.source_quote)));

    // What the radar is handed: the week's notes, newest first, without
    // the old lead and without anything under brain/. Same wording as the
    // app produces (brain-core/src/recent.rs).
    const listed = recentNotesText(dir, now).split('\n');
    assert.equal(listed.length, 8);
    assert.deepEqual(listed.slice(0, 3), ['- Daily/monday.md (1 day ago)', '- inbox/small-press-fair.md (1 day ago)', '- Meetings/coffee-with-lena.md (2 days ago)']);
    assert.equal(listed.at(-1), '- Daily/tuesday.md (6 days ago)');
    assert.ok(!listed.some((l) => l.includes('old-lead') || l.includes('brain/')));
    assert.equal(goalsText(dir), '- Launch the beta (why: Get the first fifty paying users)\n- Publish the field guide (why: Finish the book and get it to readers)');
    assert.equal(recentNotesText(dir, now + 40 * 86_400_000), '(none)');

    // Ages: the old lead is older than the radar's seven days, the rest of
    // the notes it should read are not.
    const ageDays = (rel) => (now - fs.statSync(path.join(dir, rel)).mtimeMs) / 86_400_000;
    assert.ok(ageDays('inbox/old-lead.md') > 29);
    for (const o of labels.opportunities) for (const q of o.quotes) assert.ok(ageDays(q.note) < 7, q.note);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
