import assert from 'node:assert/strict';
import { test } from 'node:test';

import {
  HOME_FIRST,
  HOME_ON_LAUNCH_KEY,
  absolutePath,
  duePhrase,
  feedbackChoices,
  hasVerdicts,
  hiddenCount,
  homeOnLaunch,
  noteStem,
  visibleItems,
  worthOpening,
} from './home.ts';
import { en } from '../i18n/en.ts';

test('home shows three items until asked for the rest', () => {
  const items = ['a', 'b', 'c', 'd', 'e'];
  assert.equal(HOME_FIRST, 3);
  assert.deepEqual(visibleItems(items, false), ['a', 'b', 'c']);
  assert.deepEqual(visibleItems(items, true), items);
  assert.equal(hiddenCount(5, false), 2);
  assert.equal(hiddenCount(5, true), 0);
  assert.equal(hiddenCount(2, false), 0);
});

test('due dates are phrased without blame', () => {
  assert.deepEqual(duePhrase(-3), { key: 'home.duePastMany', n: 3 });
  assert.deepEqual(duePhrase(-1), { key: 'home.duePastOne', n: 1 });
  assert.deepEqual(duePhrase(0), { key: 'home.dueToday', n: 0 });
  assert.deepEqual(duePhrase(1), { key: 'home.dueTomorrow', n: 1 });
  assert.deepEqual(duePhrase(9), { key: 'home.dueIn', n: 9 });
  assert.deepEqual(duePhrase(undefined), { key: 'home.dueNone', n: 0 });
  assert.deepEqual(duePhrase(null), { key: 'home.dueNone', n: 0 });

  // Every key exists, and none of the English texts uses a banned word.
  const home = en.home as Record<string, string>;
  for (const days of [-3, -1, 0, 1, 9, null]) {
    const key = duePhrase(days).key.replace('home.', '');
    assert.equal(typeof home[key], 'string', `missing translation for ${key}`);
  }
  for (const [key, text] of Object.entries(home)) {
    assert.doesNotMatch(text, /overdue|you failed|behind|forgot|ignored|!/i, `home.${key}: ${text}`);
  }
});

test('feedback buttons fit the item, and the summary waits for a verdict', () => {
  assert.deepEqual(feedbackChoices({ inferred: true }), ['done', 'useful', 'wrong', 'later', 'let_go']);
  assert.deepEqual(feedbackChoices({ inferred: false }), ['done', 'later', 'let_go']);
  // Every button has its label and its confirmation message.
  const home = en.home as Record<string, string>;
  for (const choice of feedbackChoices({ inferred: true })) {
    assert.equal(typeof home['fb_' + choice], 'string', 'missing label for ' + choice);
    assert.equal(typeof home['fbDone_' + choice], 'string', 'missing message for ' + choice);
  }

  const none = { agent_found: 4, kept: 0, let_go: 0, wrong: 0, not_judged: 4, precision: null };
  assert.equal(hasVerdicts(null), false);
  assert.equal(hasVerdicts(none), false);
  assert.equal(hasVerdicts({ ...none, wrong: 1, not_judged: 3, precision: 0 }), true);
});

test('a memory note path is turned into the path the index uses', () => {
  assert.equal(noteStem('brain/commitments/send-deck.md'), 'send-deck');
  assert.equal(noteStem('brain\\briefs\\2026-12-01.MD'), '2026-12-01');

  const indexed = ['D:\\vault\\brain\\commitments\\send-deck.md', 'D:\\vault\\Daily\\2026-12-01.md'];
  // The folder as the app stores it (forward slashes) against index paths (backslashes).
  assert.equal(
    absolutePath('D:/vault', 'brain/commitments/send-deck.md', indexed),
    'D:\\vault\\brain\\commitments\\send-deck.md',
  );
  assert.equal(absolutePath('d:/vault/', 'Daily/2026-12-01.md', indexed), 'D:\\vault\\Daily\\2026-12-01.md');
  // Not indexed yet: joined with the folder's own separator.
  assert.equal(absolutePath('D:/vault', 'brain/review/x.md', indexed), 'D:/vault/brain/review/x.md');
  assert.equal(absolutePath('D:\\vault', 'brain/review/x.md', []), 'D:\\vault\\brain\\review\\x.md');
  assert.equal(absolutePath('/home/me/vault', 'brain/x.md', []), '/home/me/vault/brain/x.md');
});

test('home opens at launch unless switched off, and only with something to say', () => {
  assert.equal(homeOnLaunch(() => null), true);
  assert.equal(homeOnLaunch((k) => (k === HOME_ON_LAUNCH_KEY ? '0' : null)), false);
  assert.equal(homeOnLaunch(() => '1'), true);
  assert.equal(homeOnLaunch(() => { throw new Error('storage blocked'); }), true);

  assert.equal(worthOpening(null), false);
  assert.equal(worthOpening({ items: [], waiting_for_review: 0 }), false);
  assert.equal(worthOpening({ items: [], waiting_for_review: 2 }), true);
  assert.equal(
    worthOpening({
      items: [{ slot: 'promise', heading: 'A promise you made', title: 'x', path: 'brain/commitments/x.md', reason: '', next_step: '', inferred: false }],
      waiting_for_review: 0,
    }),
    true,
  );
});
