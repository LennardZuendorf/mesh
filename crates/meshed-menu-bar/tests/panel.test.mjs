// `formatVerification` renders local clock time, so the expectations below are
// Los Angeles renders. Pin the zone here — not in the workflow — so this suite
// asserts real local-time and DST formatting on every runner instead of
// inheriting whichever zone the host happens to use.
process.env.TZ = 'America/Los_Angeles';

import { test } from 'node:test';
import { strict as assert } from 'node:assert';

const { isNewerRevision, formatVerification, repositorySummary, repositoryDetails, statusAnnouncement, statusHeading } =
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
  assert.equal(statusAnnouncement({ ...before, connected: false, aggregate: 'Unavailable', attentionCount: null }, before), 'Unavailable. Showing last known results');
  assert.equal(statusAnnouncement(before, before), null);
});


test('repository summaries show counts and only current issues or verification', () => {
  const base = { stale: false, state: 'Partial', enabledCount: 2, destinations: [{ enabled: true, stale: false, outcome: 'Failed' }, { enabled: false, stale: false, outcome: 'Blocked' }], oldestVerifiedAtMs: 1000 };
  assert.equal(repositorySummary(base, 61000), '2 destinations | 1 issue');
  assert.equal(repositorySummary({ ...base, stale: true }, 61000), 'Stale | 2 destinations');
  assert.equal(repositorySummary({ ...base, state: 'Synchronized', destinations: [] }, 61000), '2 destinations | Verified 1m ago');
  assert.equal(repositorySummary({ ...base, enabledCount: 0, destinations: [] }, 61000), 'No enabled destinations');
});

test('local phase and partial delivery separate current and historical results', async () => {
  const { detailText } = await import('../ui/status.mjs');
  const failed = { enabled: true, outcome: 'Failed', reason: 'delivery failed', verifiedAtMs: null };
  const repo = { state: 'Running', phase: 'Pushing', enabledCount: 1, destinations: [{ ...failed, lastResult: true }] };
  assert.equal(repositorySummary(repo, 61000), 'Pushing | 1 destination');
  assert.equal(repositorySummary({ ...repo, stale: true }, 61000), 'Stale | Pushing | 1 destination');
  assert.equal(detailText(failed, 61000), 'delivery failed | No verified delivery');
  assert.match(detailText({ ...failed, verifiedAtMs: 1000 }, 61000), /^delivery failed \| Last verified 1m ago/);
  assert.match(detailText({ enabled: true, outcome: 'Synchronized', stale: true, verifiedAtMs: 1000 }, 61000), /^Stale \| Last verified 1m ago/);
});

test('dark and increased contrast palettes keep text, focus and control boundaries legible', async () => {
  const { readFile } = await import('node:fs/promises');
  const css = await readFile(new URL('../ui/src/components/panel.css', import.meta.url), 'utf8');
  function luminance(hex) {
    const [r, g, b] = hex.match(/../g).map(pair => parseInt(pair, 16) / 255)
      .map(c => c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  }
  const themes = [...css.matchAll(/:root\s*\{([^}]+)\}/g)];
  assert.equal(themes.length, 2);
  for (const [, declarations] of themes) {
    const palette = Object.fromEntries([...declarations.matchAll(/--([\w-]+):\s*#([\da-f]{6})/gi)]
      .map(([, name, hex]) => [name, luminance(hex)]));
    function check(a, b, minimum = 4.5) {
      const pair = [palette[a], palette[b]];
      const contrast = (Math.max(...pair) + 0.05) / (Math.min(...pair) + 0.05);
      assert.ok(contrast >= minimum, a + ' against ' + b + ': ' + contrast);
    }
    for (const surface of ['card', 'background', 'hover']) {
      for (const text of ['text', 'muted', 'warn']) check(text, surface);
      check('control-border', surface, 3);
    }
  }
});

test('changing local phase is announced even when the aggregate stays running', () => {
  const running = phase => ({ connected: true, aggregate: 'Running', attentionCount: 0,
    repositories: [{ key: 'r', name: 'Notes', state: 'Running', phase, destinations: [] }] });
  assert.equal(statusAnnouncement(running('Pushing'), running('Fetching')), 'Notes: Running, Pushing');
});

test('unknown verification time does not erase current or previous delivery', async () => {
  const { detailText } = await import('../ui/status.mjs');
  for (const outcome of ['Synchronized', 'Failed']) {
    const d = { enabled: true, outcome, hasVerification: true, verifiedAtMs: null };
    assert.equal(detailText(d, 61000), 'Verification time unavailable');
  }
});

test('backup save, pending changes, and held files stay separate from verification', async () => {
  const { detailText } = await import('../ui/status.mjs');
  const primary = { name: 'Primary · Personal', enabled: true, outcome: 'Blocked', reason: 'sign in again' };
  const copy = { name: 'Copy · Archive', enabled: true, outcome: 'Verified', verifiedAtMs: 1000 };
  const backup = { savedAtMs: 1000, pending: true, held: 3, excluded: 8, problem: false };
  const repo = { name: 'Notes', key: 'id', state: 'Partial', enabledCount: 2, backup, destinations: [primary, copy] };
  const summary = repositorySummary(repo, 61000);
  assert.match(repositorySummary({...repo, phase: 'Committing'}, 61000), /Saving locally/);
  assert.match(repositorySummary({...repo, phase: 'Pushing'}, 61000), /Sending backup/);
  for (const word of ['Saved locally 1m ago', 'Local changes pending', '3 held', '8 excluded', 'Remote access off']) assert.ok(summary.includes(word), summary);
  assert.match(detailText(copy, 61000), /^Verified 1m ago/);
  assert.match(detailText({...copy, stale: true}, 61000), /^Stale \| Last verified 1m ago/);
  assert.match(detailText(primary, 61000), /sign in again/);
  assert.match(repositorySummary({...repo, stale: true}, 61000), /^Stale/);
  assert.match(repositorySummary({...repo, backup: {...backup, savedAtMs: null, excluded: null, problem: true}}, 61000), /Local save blocked/);
  assert.match(repositorySummary({...repo, backup: {...backup, problem: true, polling: true}}, 61000), /Watcher unavailable, checking periodically/);
  const old = { connected: true, repositories: [repo] };
  const changed = { connected: true, repositories: [{...repo, backup: {...backup, held: 4}}] };
  assert.match(statusAnnouncement(changed, old), /4 held/);
});

test('scheduled reports identify the source even when the log is unavailable', () => {
  const normal = { connected: true, aggregate: 'Synchronized', attentionCount: 0, repositories: [] };
  const scheduled = { ...normal, scheduled: true };
  assert.equal(statusHeading(normal).source, 'Connected');
  assert.deepEqual(statusHeading(scheduled), {
    source: 'Scheduled · Last report', summary: 'Synchronized', tone: 'success', empty: 'No repositories',
  });
  assert.equal(statusAnnouncement(scheduled, normal), 'Scheduled. Last report · Synchronized');
  const partial = { ...scheduled, aggregate: 'Partial', attentionCount: 1 };
  assert.equal(statusAnnouncement(partial, scheduled), 'Scheduled. Last report · Partial. 1 repository needs attention');
  const offline = { ...scheduled, connected: false, aggregate: 'Unavailable' };
  assert.equal(statusAnnouncement(offline, partial), 'Scheduled. Unavailable');
  assert.equal(statusHeading(offline).source, 'Scheduled');
  assert.equal(statusHeading(offline).tone, 'neutral');
  assert.match(statusHeading(offline).empty, /reports unavailable/i);
  assert.match(statusHeading({ ...offline, scheduled: false }).empty, /daemon/i);
});

test('live, degraded and last-known status keep freshness and tone distinct', () => {
  const live = { connected: true, aggregate: 'Verified', attentionCount: 0, repositories: [{ stale: false }] };
  assert.equal(statusHeading(live).tone, 'success');
  assert.equal(statusHeading({ ...live, aggregate: 'Running' }).tone, 'neutral');
  assert.equal(statusHeading({ ...live, aggregate: 'Partial' }).tone, 'warning');
  assert.equal(statusHeading({ ...live, aggregate: 'Blocked' }).tone, 'warning');
  assert.deepEqual(statusHeading({ ...live, connected: false, repositories: [{ stale: true }] }), {
    source: 'Last known', summary: 'Unavailable', tone: 'neutral', empty: 'Waiting for the daemon. Retrying automatically.',
  });
});

test('scheduled status separates successful deliveries from later failures and stale reports', async () => {
  const { detailText } = await import('../ui/status.mjs');
  const now = Date.parse('2026-01-15T12:06:00Z');
  const delivery = { enabled: true, outcome: 'Synchronized', deliveredAtMs: now - 360000 };
  const repo = { state: 'Synchronized', phase: 'Idle', enabledCount: 2, destinations: [delivery], oldestDeliveredAtMs: delivery.deliveredAtMs };
  assert.deepEqual(repositoryDetails(repo, now, true), { summary: '2 destinations', timing: 'Reported 6m ago' });
  assert.deepEqual(repositoryDetails({ ...repo, oldestDeliveredAtMs: null }, now, true), {
    summary: '2 destinations', timing: undefined,
  });
  assert.equal(repositorySummary(repo, now, true), '2 destinations · Reported 6m ago');
  assert.equal(repositorySummary({ ...repo, stale: true }, now, true), 'Stale | 2 destinations · Reported 6m ago');
  const unverified = { ...delivery, outcome: 'Unverified' };
  const report = { ...repo, state: 'Unverified', destinations: [unverified, unverified] };
  assert.equal(repositorySummary(report, now, true), '2 destinations | 2 issues · Reported 6m ago');
  assert.equal(statusHeading({ scheduled: true, connected: true, aggregate: 'Unverified' }).tone, 'warning');
  const failure = { ...delivery, outcome: 'Failed', reason: 'fetch failed' };
  assert.equal(repositorySummary({ ...repo, state: 'Partial', destinations: [delivery, failure] }, now, true), '2 destinations | 1 issue');
  assert.equal(detailText(failure, now, true), 'fetch failed | Last delivery 6m ago | 04:00');
  assert.equal(detailText({ ...delivery, stale: true }, now, true), 'Stale | Last delivery 6m ago | 04:00');
  assert.equal(detailText({ ...failure, deliveredAtMs: null }, now, true), 'fetch failed | No delivery reported');
});

test('scheduled announcements keep the report context when only one destination changes', () => {
  const model = outcome => ({ scheduled: true, connected: true, aggregate: 'Partial', attentionCount: 1,
    repositories: [{ key: 'agents', name: 'Agents', state: 'Partial', destinations: [{ key: 'mirror', name: 'mirror', enabled: true, outcome }] }] });
  assert.equal(statusAnnouncement(model('Failed'), model('Blocked')), 'Last report · Agents, mirror: Failed');
  assert.equal(statusAnnouncement(model('Blocked'), model('Blocked')), null);
});

test('local and last verified versions remain distinct even at the same age', async () => {
  const { detailText } = await import('../ui/status.mjs');
  const local = 'a'.repeat(40);
  const old = 'b'.repeat(40);
  const target = { key: 'id', name: 'Archive', enabled: true, outcome: 'Blocked', lastVerifiedVersion: old, verifiedAtMs: 1000 };
  const repo = { name: 'Notes', key: 'notes', stale: true, enabledCount: 1, backup: { savedAtMs: 1000, version: local }, destinations: [target] };
  assert.ok(repositorySummary(repo, 61000).includes(`Local version ${local}`));
  assert.ok(detailText(target, 61000).includes(`Last verified version ${old}`));
  const before = { repositories: [repo] };
  const change = { ...repo, destinations: [{ ...target, lastVerifiedVersion: local }] };
  assert.ok(statusAnnouncement({ repositories: [change] }, before).includes(local));
  const save = { ...repo, backup: { ...repo.backup, version: old } };
  assert.ok(statusAnnouncement({ repositories: [save] }, before).includes(old));
});

test('pending saves are recoverable before the first local commit and stay distinct afterward', () => {
  const pendingSave = { version: 'a'.repeat(64), held: 2, excluded: 3, savedAtMs: 1000 };
  const backup = { sync: 'Sync pending', pending: true, pendingSave };
  const repo = { name: 'Notes', key: 'id', backup, destinations: [], enabledCount: 0 };
  const summary = repositorySummary(repo, 61000);
  assert.match(summary, /Saved locally 1m ago/);
  assert.ok(summary.includes('Pending version ' + pendingSave.version));
  assert.ok(summary.includes('3 excluded'));
  assert.match(summary, /2 held/);
  assert.doesNotMatch(summary, /No local save/);
  const old = { ...repo, backup: { ...backup, version: 'b'.repeat(40), held: 8 } };
  const next = { ...old, backup: { ...old.backup, pendingSave: { ...pendingSave, version: 'c'.repeat(64) } } };
  const model = item => ({ connected: true, aggregate: 'Pending', attentionCount: 1, repositories: [item] });
  const line = statusAnnouncement(model(next), model(old));
  assert.ok(line.includes('Pending version ' + 'c'.repeat(64)));
  assert.ok(line.includes('Local version ' + old.backup.version));
  assert.doesNotMatch(line, /8 held/);
});

test('incoming reviews stay distinct from local edits and are announced when attention is unchanged', () => {
  const snapshot = sync => ({ connected: true, aggregate: 'Blocked', attentionCount: 1,
    repositories: [{ key: 'id', name: 'Notes', state: 'Blocked', phase: 'Idle',
      enabledCount: 1, destinations: [], backup: { pending: true, sync } }] });
  const conflict = snapshot('Resolve conflicting edits');
  const deletion = snapshot('Review incoming deletions');
  const row = deletion.repositories[0];
  const summary = repositorySummary(row);
  assert.match(summary, /Review incoming deletions/);
  assert.doesNotMatch(summary, /Local changes pending/);
  assert.match(summary, /Remote file access off/);
  assert.match(statusAnnouncement(deletion, conflict), /Notes.*Review incoming deletions/);
  assert.match(statusAnnouncement(deletion, { ...conflict, aggregate: 'Running', attentionCount: 0 }), /Notes.*Review incoming deletions/);
  assert.equal(statusAnnouncement(deletion, deletion), null);
  assert.match(repositorySummary({ ...row, phase: 'Pushing' }), /Sending changes/);
});
