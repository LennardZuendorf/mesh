import { test } from 'node:test';
import { strict as assert } from 'node:assert';
import { isNewerRevision, formatVerification } from '../ui/status.mjs';

test('revision rejects late, duplicate and out-of-order status', () => {
  assert.equal(isNewerRevision('9007199254740994', '9007199254740993'), true);
  assert.equal(isNewerRevision('9007199254740994', '9007199254740994'), false);
  assert.equal(isNewerRevision('9007199254740993', '9007199254740994'), false);
  assert.equal(isNewerRevision('10', null), true);
  assert.equal(isNewerRevision('bad', '10'), false);
});
test('verification shows elapsed ages and exact local offsets', () => {
  const winter = Date.parse('2026-01-15T12:00:00Z');
  const summer = Date.parse('2026-07-15T12:00:00Z');
  assert.match(formatVerification(winter, winter + 47 * 60000).exact, /-08:00/);
  assert.equal(formatVerification(winter, winter + 47 * 60000).age, '47m ago');
  assert.match(formatVerification(summer, summer).exact, /-07:00/);
});
test('future and invalid verification stay unambiguous', () => {
  const value = formatVerification(1800000000000, 1700000000000);
  assert.equal(value.age, value.exact);
  assert.equal(formatVerification(null, 0), null);
  assert.equal(formatVerification(NaN, 0), null);
  assert.equal(formatVerification(1e30, 0), null);
});

test('announcements ignore reordering and ages and describe only one changed result', async () => {
  const { statusAnnouncement } = await import('../ui/status.mjs');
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
