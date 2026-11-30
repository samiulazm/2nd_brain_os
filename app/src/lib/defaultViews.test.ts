import assert from 'node:assert/strict';
import { test } from 'node:test';

import { DEFAULT_VIEWS, DEFAULTS_MARKER, missingDefaults } from './defaultViews.ts';
import { matchesGroup, parseViewFile, serializeViewFile } from './viewFile.ts';
import { inferColumns } from './bases.ts';
import type { IndexEntry } from '../stores/workspaceIndex.ts';

function note(stem: string, frontmatter: Record<string, unknown> | null): IndexEntry {
  return {
    path: `D:/vault/brain/${stem}.md`,
    name: `${stem}.md`,
    stem,
    mtime: 1_796_000_000,
    size: 100,
    frontmatter,
    wikilinks: [],
    tags: [],
    headings: [],
    summary: '',
  } as IndexEntry;
}

const notes: IndexEntry[] = [
  note('send-deck', { type: 'commitment', status: 'open', due: '2026-12-04', person: '[[Anna]]' }),
  note('no-status', { type: 'commitment', due: '2026-12-09' }),
  note('contract', { type: 'commitment', status: 'waiting', person: '[[Ben]]' }),
  note('sent', { type: 'commitment', status: 'done' }),
  note('let-go', { type: 'commitment', status: 'dropped' }),
  note('later', { type: 'commitment', status: 'snoozed' }),
  note('grant', { type: 'opportunity', status: 'active', deadline: '2026-12-15', value: 8 }),
  note('podcast', { type: 'opportunity' }),
  note('missed', { type: 'opportunity', status: 'expired' }),
  note('no-thanks', { type: 'opportunity', status: 'dismissed' }),
  note('launch-beta', { type: 'goal', status: 'active' }),
  note('anna', { type: 'person' }),
  note('review-item', { type: 'review', status: 'pending', proposed: 'commitment' }),
  note('plain', null),
  note('meeting', { tags: ['meeting'] }),
];
const columns = inferColumns(notes);
const matching = (slug: string) => {
  const view = DEFAULT_VIEWS.find((v) => v.slug === slug);
  assert.ok(view, `no default view ${slug}`);
  return notes.filter((n) => matchesGroup(n, view.filters, columns)).map((n) => n.stem);
};

test('four views, each with its own slug and place', () => {
  assert.equal(DEFAULT_VIEWS.length, 4);
  assert.equal(new Set(DEFAULT_VIEWS.map((v) => v.slug)).size, 4);
  assert.deepEqual(DEFAULT_VIEWS.map((v) => v.order), [0, 1, 2, 3]);
  assert.ok(DEFAULTS_MARKER.startsWith('.') && !/\.ya?ml$/.test(DEFAULTS_MARKER), 'the marker is not read as a view');
});

test('each default view survives the trip to its file and back', () => {
  for (const view of DEFAULT_VIEWS) {
    const back = parseViewFile(view.slug, serializeViewFile(view));
    assert.deepEqual(back.filters, view.filters, view.slug);
    assert.deepEqual(back.sort, view.sort, view.slug);
    assert.deepEqual(back.columns, view.columns, view.slug);
    assert.equal(back.name, view.name);
    assert.equal(back.icon, view.icon);
  }
});

test('the views pick out the right memory notes', () => {
  // Open: mine to do, including a commitment that never had a status.
  assert.deepEqual(matching('open-commitments'), ['send-deck', 'no-status']);
  assert.deepEqual(matching('waiting-on'), ['contract']);
  // Live opportunities, including one without a status.
  assert.deepEqual(matching('opportunities'), ['grant', 'podcast']);
  assert.deepEqual(matching('goals'), ['launch-beta']);
  // Review items, people and ordinary notes are in none of them.
  for (const view of DEFAULT_VIEWS) {
    const got = matching(view.slug);
    for (const stem of ['review-item', 'anna', 'plain', 'meeting']) {
      assert.ok(!got.includes(stem), `${view.slug} must not list ${stem}`);
    }
  }
});

test('only the views that are missing are installed', () => {
  assert.deepEqual(missingDefaults([]).map((v) => v.slug), ['open-commitments', 'waiting-on', 'opportunities', 'goals']);
  assert.deepEqual(missingDefaults(['waiting-on', 'my-own-view', 'goals']).map((v) => v.slug), ['open-commitments', 'opportunities']);
  assert.deepEqual(missingDefaults(DEFAULT_VIEWS.map((v) => v.slug)), []);
});
