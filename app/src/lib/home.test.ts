import assert from 'node:assert/strict';
import { test } from 'node:test';

import {
  FOLLOW_UP_ANSWERS,
  HOME_PEOPLE,
  calendarDays,
  looksLikeFeedAddress,
  mailImportMessage,
  missingAgents,
  agentsOfferKey,
  ALL_AGENT_RECIPES,
  phoneLine,
  peopleOnHome,
  personCounts,
  type BriefEvent,
  type PersonSummary,
  HOME_FIRST,
  HOME_ON_LAUNCH_KEY,
  absolutePath,
  cleanGoals,
  costText,
  markSetupSeen,
  openHomeAtLaunch,
  setupComplete,
  setupOpenSteps,
  setupSeen,
  setupSeenKey,
  defaultScanSize,
  duePhrase,
  scanActive,
  scanSizes,
  tokensText,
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

test('a scan offers sizes that fit what is waiting, and says what it will cost', () => {
  assert.deepEqual(scanSizes(0), []);
  assert.deepEqual(scanSizes(7), [7]);
  assert.deepEqual(scanSizes(10), [10]);
  assert.deepEqual(scanSizes(45), [10, 30, 45]);
  assert.deepEqual(scanSizes(100), [10, 30, 100]);
  assert.deepEqual(scanSizes(3200), [10, 30, 100, 500], 'never more than the cap in one go');
  assert.equal(defaultScanSize(45), 10, 'a first try is small');
  assert.equal(defaultScanSize(4), 4);
  assert.equal(defaultScanSize(0), 0);

  assert.equal(tokensText(950), '950');
  assert.equal(tokensText(46313), '46k');
  assert.equal(tokensText(1_250_000), '1.3M');

  assert.equal(costText(0), '', 'unknown price: say nothing rather than $0');
  assert.equal(costText(NaN), '');
  assert.equal(costText(0.004), 'under $0.01');
  assert.equal(costText(0.2237), '$0.22');
  assert.equal(costText(3.14159), '$3.1');
  assert.equal(costText(42.6), '$43');

  assert.equal(scanActive(null), false);
  assert.equal(scanActive({ state: 'idle', total: 0, done: 0, failed: 0, filed: 0 }), false);
  assert.equal(scanActive({ state: 'starting', total: 0, done: 0, failed: 0, filed: 0 }), true);
  assert.equal(scanActive({ state: 'running', total: 10, done: 3, failed: 0, filed: 4 }), true);
  assert.equal(scanActive({ state: 'done', total: 10, done: 10, failed: 0, filed: 7 }), false);
});

test('setup is three required steps, and a folder remembers it was done', () => {
  const fresh = { goals: 0, modelConnected: false, agentsOn: false, startAtLogin: false };
  assert.equal(setupComplete(null), false);
  assert.equal(setupComplete(fresh), false);
  assert.equal(setupOpenSteps(fresh), 3);
  assert.equal(setupOpenSteps({ ...fresh, goals: 2 }), 2);
  const done = { goals: 1, modelConnected: true, agentsOn: true, startAtLogin: false };
  assert.equal(setupComplete(done), true, 'start at login is an offer, not a step');
  assert.equal(setupComplete({ ...done, startAtLogin: null }), true);
  assert.equal(setupOpenSteps(done), 0);

  assert.deepEqual(cleanGoals(['  Launch   the beta ', '', 'launch the BETA', 'Stay close to family']), ['Launch the beta', 'Stay close to family']);
  assert.deepEqual(cleanGoals(['a', 'b', 'c', 'd']), ['a', 'b', 'c']);
  assert.deepEqual(cleanGoals(['', '   ']), []);

  // The same folder, however it is spelled, is one folder.
  assert.equal(setupSeenKey('D:/Notes/'), setupSeenKey('d:\\notes'));
  assert.notEqual(setupSeenKey('D:/Notes'), setupSeenKey('D:/Other'));
  const store = new Map<string, string>();
  const read = (k: string) => store.get(k) ?? null;
  assert.equal(setupSeen('D:/Notes', read), false);
  markSetupSeen('D:/Notes', (k, v) => store.set(k, v));
  assert.equal(setupSeen('d:\\notes\\', read), true);
  assert.equal(setupSeen('D:/Other', read), false);
  assert.equal(setupSeen('D:/Notes', () => { throw new Error('blocked'); }), false);

  // Home opens by itself for a folder that was never set up, even with nothing to show.
  const nothing = { items: [], waiting_for_review: 0 };
  assert.equal(openHomeAtLaunch(nothing, 'D:/Other', read), true);
  assert.equal(openHomeAtLaunch(nothing, 'D:/Notes', read), false, 'set up, and nothing to say');
  assert.equal(openHomeAtLaunch({ items: [], waiting_for_review: 1 }, 'D:/Notes', read), true);
  // ...unless the user switched the auto-open off.
  store.set('prodigy.home.onLaunch', '0');
  assert.equal(openHomeAtLaunch(nothing, 'D:/Other', read), false);
});

test('the calendar, people and follow-ups are shaped for Home', () => {
  const events: BriefEvent[] = [
    { when: 'Today', time: '09:00 to 09:30', title: 'Standup' },
    { when: 'Tomorrow', time: 'All day', title: 'Conference' },
    { when: 'Today', time: '15:00', title: 'Dentist' },
  ];
  assert.deepEqual(
    calendarDays(events).map((d) => [d.when, d.events.map((e) => e.title)]),
    [['Today', ['Standup', 'Dentist']], ['Tomorrow', ['Conference']]],
  );
  assert.deepEqual(calendarDays([events[1]]).map((d) => d.when), ['Tomorrow']);
  assert.deepEqual(calendarDays(undefined), []);

  const person = (name: string, you_owe: number, they_owe: number, past_date = 0): PersonSummary => ({ name, you_owe, they_owe, past_date });
  const people = [person('Jonas', 1, 1, 1), person('Carla', 0, 0), ...Array.from({ length: 8 }, (_, i) => person(`P${i}`, 1, 0))];
  const shown = peopleOnHome(people);
  assert.equal(shown.length, HOME_PEOPLE);
  assert.equal(shown.some((p) => p.name === 'Carla'), false, 'someone with nothing open is not listed');
  assert.deepEqual(personCounts(people[0]), [
    { key: 'home.peopleYouOwe', n: 1 },
    { key: 'home.peopleTheyOwe', n: 1 },
    { key: 'home.peoplePast', n: 1 },
  ]);
  assert.deepEqual(personCounts(person('Ben', 0, 2)), [{ key: 'home.peopleTheyOwe', n: 2 }]);

  const mail = { added: [], already_there: 0, unreadable: 0, left_out: 0 };
  assert.deepEqual(mailImportMessage({ ...mail, added: ['a.md', 'b.md'], already_there: 3 }), { key: 'home.mailAdded', n: 2, kind: 'success' });
  assert.deepEqual(mailImportMessage({ ...mail, already_there: 3 }), { key: 'home.mailAlready', n: 3, kind: 'info' });
  assert.deepEqual(mailImportMessage({ ...mail, unreadable: 1 }), { key: 'home.mailNothing', n: 1, kind: 'info' });

  const phone = { enabled: true, running: true, local_only: false };
  assert.equal(phoneLine(null), 'home.phoneHintOff');
  assert.equal(phoneLine({ ...phone, enabled: false, url: 'http://x' }), 'home.phoneHintOff');
  assert.equal(phoneLine({ ...phone, url: 'http://192.168.1.2:7780/p/k' }), 'home.phoneHintOn');
  assert.equal(phoneLine(phone), 'home.phoneNoNetwork');
  assert.equal(phoneLine({ ...phone, running: false, error: 'Port 7780 is in use by another program.' }), 'home.phoneHintError');

  // The newer agents are offered to a folder that has the first two, and only the ones it lacks.
  assert.deepEqual(missingAgents([]), [], 'nothing set up yet: setup is the place');
  assert.deepEqual(missingAgents(['commitment-catcher']), []);
  assert.deepEqual(missingAgents(['commitment-catcher', 'daily-brief']), ['opportunity-radar', 'follow-up-drafts', 'brain-weekly-review']);
  assert.deepEqual(missingAgents(['commitment-catcher', 'daily-brief', 'opportunity-radar', 'brain-weekly-review']), ['follow-up-drafts']);
  assert.deepEqual(missingAgents(ALL_AGENT_RECIPES.map((s) => s.replace(/^\d+-/, ''))), []);
  assert.equal(agentsOfferKey('D:/Notes/'), agentsOfferKey('d:\\notes'));

  // No answer sends anything: the user sent it, the other person did it, or not now.
  assert.deepEqual([...FOLLOW_UP_ANSWERS], ['sent', 'done', 'later']);

  for (const good of ['https://calendar.example.com/private/abc/basic.ics', ' webcal://p01-calendars.example.com/published/x ', 'http://127.0.0.1:8123/test.ics']) {
    assert.equal(looksLikeFeedAddress(good), true, good);
  }
  for (const bad of ['', 'calendar', 'http://calendar.example.com/a.ics', 'https://calendar.example.com', 'https://a.example/x y.ics', 'file:///C:/a.ics']) {
    assert.equal(looksLikeFeedAddress(bad), false, bad);
  }
});
