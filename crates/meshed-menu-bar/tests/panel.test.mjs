// `formatVerification` renders local clock time, so the expectations below are
// Los Angeles renders. Pin the zone here — not in the workflow — so this suite
// asserts real local-time and DST formatting on every runner instead of
// inheriting whichever zone the host happens to use.
process.env.TZ = 'America/Los_Angeles';

import { test } from 'node:test';
import { strict as assert } from 'node:assert';

const { isNewerRevision, formatVerification, repositorySummary, statusAnnouncement } =
  await import('../ui/status.mjs');

test('revision rejects late, duplicate and out-of-order status', () => {
  assert.equal(isNewerRevision('9007199254740994', '9007199254740993'), true);
  assert.equal(isNewerRevision('9007199254740994', '9007199254740994'), false);
  assert.equal(isNewerRevision('9007199254740993', '9007199254740994'), false);
  assert.equal(isNewerRevision('10', null), true);
  assert.equal(isNewerRevision('bad', '10'), false);
});
test('verification shows elapsed ages and local times', () => {
  const winter = Date.parse('2026-01-15T12:00:00Z');
  const summer = Date.parse('2026-07-15T12:00:00Z');
  assert.equal(formatVerification(winter, winter + 47 * 60000).exact, '04:00');
  assert.equal(formatVerification(winter, winter + 47 * 60000).age, '47m ago');
  assert.equal(formatVerification(summer, summer).exact, '05:00');
  const date = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' }).format(new Date(winter));
  const otherDay = formatVerification(winter, winter + 86400000).exact;
  assert.equal(otherDay, `${date} 04:00`);
  assert.doesNotMatch(otherDay, /[+-]\d{2}:\d{2}/);
});
test('future and invalid verification stay unambiguous', () => {
  const value = formatVerification(1800000000000, 1700000000000);
  assert.equal(value.age, value.exact);
  assert.equal(formatVerification(null, 0), null);
  assert.equal(formatVerification(NaN, 0), null);
  assert.equal(formatVerification(1e30, 0), null);
});

test('announcements ignore reordering and ages and describe only one changed result', async () => {
  const repo = (key, outcome = 'Synchronized') => ({ key, name: key, state: 'Synchronized', stale: false, destinations: [{ key: 'origin', name: 'origin', outcome, enabled: true, stale: false, lastResult: false, reason: null, verifiedAtMs: 1 }] });
  const before = { connected: true, aggregate: 'Synchronized', attentionCount: 0, repositories: [repo('A'), repo('B')] };
  const reordered = { ...before, repositories: [repo('B'), repo('A')] };
  reordered.repositories[0].destinations[0].verifiedAtMs = 2;
  assert.equal(statusAnnouncement(reordered, before), null);
  const changed = { ...reordered, repositories: [repo('B', 'Failed'), repo('A', 'Blocked')] };
  assert.equal(statusAnnouncement(changed, before), 'B, origin: Failed');
  assert.equal(statusAnnouncement({ ...before, connected: false, aggregate: 'Unavailable', attentionCount: null }, before), 'Unavailable');
  assert.equal(statusAnnouncement(before, before), null);
});


test('repository summaries show counts and only current issues or verification', () => {
  const base = { stale: false, state: 'Partial', enabledCount: 2, destinations: [{ enabled: true, stale: false, outcome: 'Failed' }, { enabled: false, stale: false, outcome: 'Blocked' }], oldestVerifiedAtMs: 1000 };
  assert.equal(repositorySummary(base, 61000), '2 destinations | 1 issue');
  assert.equal(repositorySummary({ ...base, stale: true }, 61000), 'Stale | 2 destinations');
  assert.equal(repositorySummary({ ...base, state: 'Synchronized', destinations: [] }, 61000), '2 destinations | Verified 1m ago');
  assert.equal(repositorySummary({ ...base, enabledCount: 0, destinations: [] }, 61000), 'No enabled destinations');
});
