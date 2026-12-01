import assert from 'node:assert/strict';
import { test } from 'node:test';

import { checkOwnUpdate, dueForDailyCheck, isNewer, releasesPage } from './own-update.ts';

const reply = (status: number, body: unknown) => async () => ({ ok: status >= 200 && status < 300, status, json: async () => body });

test('the automatic check asks at most once a day', () => {
  const now = 1_800_000_000_000;
  const hour = 3600 * 1000;
  assert.equal(dueForDailyCheck(null, now), true);
  assert.equal(dueForDailyCheck('', now), true);
  assert.equal(dueForDailyCheck('not a time', now), true);
  assert.equal(dueForDailyCheck(String(now - 23 * hour), now), false);
  assert.equal(dueForDailyCheck(String(now - 24 * hour), now), true);
  assert.equal(dueForDailyCheck(String(now + hour), now), true, 'a clock set back does not stop the check for good');
});

test('versions are compared as numbers, not as text', () => {
  assert.equal(isNewer('5.10.0', '5.4.6'), true);
  assert.equal(isNewer('v5.4.7', '5.4.6'), true);
  assert.equal(isNewer('6', '5.4.6'), true);
  assert.equal(isNewer('5.4.6', '5.4.6'), false);
  assert.equal(isNewer('5.4', '5.4.6'), false);
  assert.equal(isNewer('5.4.6-beta.1', '5.4.6'), false);
  // Something that is not a version is never "newer".
  assert.equal(isNewer('latest', '5.4.6'), false);
  assert.equal(isNewer('', '5.4.6'), false);
});

test('the update check says one of four plain things', async () => {
  const page = releasesPage();
  assert.match(page, /^https:\/\/github\.com\/[^/]+\/[^/]+\/releases$/);

  assert.deepEqual(await checkOwnUpdate('5.4.6', reply(404, { message: 'Not Found' })), { kind: 'none' });
  assert.deepEqual(await checkOwnUpdate('5.4.6', reply(200, { tag_name: 'v5.4.6' })), { kind: 'current' });
  assert.deepEqual(await checkOwnUpdate('5.4.6', reply(200, { tag_name: 'v5.5.0', html_url: `${page}/tag/v5.5.0` })), {
    kind: 'newer',
    version: '5.5.0',
    url: `${page}/tag/v5.5.0`,
  });
  // A reply that points somewhere else is not followed: the user gets the releases page.
  assert.deepEqual(await checkOwnUpdate('5.4.6', reply(200, { tag_name: 'v9.0.0', html_url: 'https://example.com/get-it-here' })), {
    kind: 'newer',
    version: '9.0.0',
    url: page,
  });
  assert.deepEqual(await checkOwnUpdate('5.4.6', reply(500, {})), { kind: 'failed' });
  // GitHub limits unsigned requests per network: that is not "no answer", and it says so.
  assert.deepEqual(await checkOwnUpdate('5.4.6', reply(403, { message: 'API rate limit exceeded' })), { kind: 'limited' });
  assert.deepEqual(await checkOwnUpdate('5.4.6', reply(429, {})), { kind: 'limited' });
  assert.deepEqual(await checkOwnUpdate('5.4.6', reply(200, { tag_name: 'nightly' })), { kind: 'failed' });
  assert.deepEqual(await checkOwnUpdate('5.4.6', async () => { throw new Error('offline'); }), { kind: 'failed' });

  // The request carries the address and nothing else about the user.
  let asked: { url: string; headers: Record<string, string> } | null = null;
  await checkOwnUpdate('5.4.6', async (url, init) => {
    asked = { url, headers: init?.headers ?? {} };
    return { ok: true, status: 200, json: async () => ({ tag_name: 'v5.4.6' }) };
  });
  assert.ok(asked);
  assert.match(asked!.url, /^https:\/\/api\.github\.com\/repos\/[^/]+\/[^/]+\/releases\/latest$/);
  assert.deepEqual(Object.keys(asked!.headers), ['Accept']);
});
