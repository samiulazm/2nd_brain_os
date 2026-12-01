import assert from 'node:assert/strict';
import { test } from 'node:test';

import { durationText, folderToAdd, runOutcome, sentKey, type TrustRun } from './trust.ts';
import { en } from '../i18n/en.ts';

function run(over: Partial<TrustRun> = {}): TrustRun {
  return {
    run_id: 'r1',
    kind: 'recipe',
    agent: 'Commitment catcher',
    trigger: 'on-change',
    started_at: 1_800_000_000,
    seconds: 12,
    status: 'ok',
    error: null,
    provider: 'openai',
    model: 'gpt-x',
    local: false,
    tokens_in: 4000,
    tokens_out: 100,
    cost_usd: 0.02,
    sent_recorded: true,
    notes_sent: ['Daily/monday.md'],
    secrets_removed: 0,
    stopped_by: null,
    wrote: [],
    undone: false,
    can_undo: false,
    ...over,
  };
}

test('a run says how it ended, and why when it did not finish', () => {
  assert.deepEqual(runOutcome(run()), { key: 'home.trustDone', why: '' });
  assert.deepEqual(runOutcome(run({ status: 'running' })), { key: 'home.trustRunning', why: '' });
  assert.deepEqual(runOutcome(run({ status: 'undone', undone: true })), { key: 'home.trustUndone', why: '' });
  assert.deepEqual(
    runOutcome(run({ status: 'error', error: 'stopped: it reached its time limit (300 s)', stopped_by: 'it reached its time limit (300 s)' })),
    { key: 'home.trustStopped', why: 'it reached its time limit (300 s)' },
  );
  assert.deepEqual(runOutcome(run({ status: 'error', error: 'no API key for openai' })), {
    key: 'home.trustFailed',
    why: 'no API key for openai',
  });
});

test('what a run sent is said plainly, including when it is not known', () => {
  assert.equal(sentKey(run()), 'home.trustSentNotes');
  assert.equal(sentKey(run({ notes_sent: [] })), 'home.trustSentNone');
  assert.equal(sentKey(run({ notes_sent: [], sent_recorded: false })), 'home.trustSentUnknown');
  assert.equal(sentKey(run({ local: true })), 'home.trustSentLocal');
  // A run that never got an answer sent nothing, whatever else is true.
  assert.equal(sentKey(run({ tokens_in: 0, notes_sent: [], sent_recorded: false, local: true })), 'home.trustSentNever');
});

test('a folder is tidied before it joins the list', () => {
  assert.equal(folderToAdd('  Health/ ', []), 'Health');
  assert.equal(folderToAdd('\\Money\\tax\\', []), 'Money/tax');
  assert.equal(folderToAdd('health', ['Health']), null);
  assert.equal(folderToAdd('', []), null);
  assert.equal(folderToAdd(' / ', []), null);
  assert.equal(folderToAdd('../outside', []), null);
  assert.equal(folderToAdd('a//b', []), null);
});

test('a duration reads as a person would say it', () => {
  assert.equal(durationText(null), '');
  assert.equal(durationText(0), '0 s');
  assert.equal(durationText(59), '59 s');
  assert.equal(durationText(60), '1 min');
  assert.equal(durationText(125), '2 min 5 s');
});

test('every sentence the page can choose has words, and none of them blames', () => {
  const home = en.home as Record<string, string>;
  const keys = [
    'trustDone', 'trustRunning', 'trustUndone', 'trustStopped', 'trustFailed',
    'trustSentNever', 'trustSentLocal', 'trustSentUnknown', 'trustSentNone', 'trustSentNotes',
  ];
  for (const key of keys) assert.ok(home[key], `missing home.${key}`);
  const all = Object.entries(home)
    .filter(([k]) => k.startsWith('trust'))
    .map(([, v]) => v.toLowerCase())
    .join('\n');
  for (const banned of ['you failed', 'you forgot', 'overdue', 'your fault']) {
    assert.ok(!all.includes(banned), `the trust page must not say "${banned}"`);
  }
});

import { percent, targetsMet, type Numbers, type RunNumbers } from './trust';

test('a target is met, missed, or not yet known', () => {
  const none: Numbers = {
    agent_found: 0, kept: 0, let_go: 0, wrong: 0, not_judged: 0,
    proposals_accepted: 0, proposals_dismissed: 0, proposals_waiting: 0,
    commitments_open: 0, commitments_closed: 0, opportunities_found: 0, opportunities_acted: 0,
    follow_ups_sent: 0, goals: 0, people: 0, briefs: 0, brief_days_lately: 0, briefs_rated: 0, weekly_reviews: 0,
  };
  const runs: RunNumbers = { runs: 0, failed: 0, stopped: 0, undone: 0, minutes_to_first_brief: null };
  // Nothing judged yet: nothing is called a miss.
  assert.deepEqual(targetsMet(none, runs), { right: null, proposals: null, rating: null, first: null });
  assert.deepEqual(
    targetsMet({ ...none, precision: 0.9, proposals_accepted: 1, proposals_dismissed: 3, brief_rating: 4 }, { ...runs, minutes_to_first_brief: 9 }),
    // 90% is the bar and counts; one accepted of four is 25%, which is not above it; 4 is not above 4.
    { right: true, proposals: false, rating: false, first: true },
  );
  assert.deepEqual(
    targetsMet({ ...none, precision: 0.89, proposals_accepted: 2, proposals_dismissed: 3, brief_rating: 4.3 }, { ...runs, minutes_to_first_brief: 10 }),
    { right: false, proposals: true, rating: true, first: false },
  );
  assert.equal(percent(0.67), '67%');
  assert.equal(percent(1), '100%');
});
