export function isNewerRevision(next, previous) {
  if (typeof next !== 'string' || !/^\d+$/.test(next)) return false;
  if (previous == null) return true;
  if (typeof previous !== 'string' || !/^\d+$/.test(previous)) return false;
  return BigInt(next) > BigInt(previous);
}

export function formatVerification(timestampMs, nowMs = Date.now()) {
  if (typeof timestampMs !== 'number' || !Number.isFinite(timestampMs) || !Number.isFinite(nowMs)) return null;
  const date = new Date(timestampMs);
  if (!Number.isFinite(date.getTime())) return null;
  const pad = n => String(n).padStart(2, '0');
  const now = new Date(nowMs);
  if (!Number.isFinite(now.getTime())) return null;
  const sameDay = date.getFullYear() === now.getFullYear() && date.getMonth() === now.getMonth() && date.getDate() === now.getDate();
  const time = `${pad(date.getHours())}:${pad(date.getMinutes())}`;
  const exact = sameDay ? time : `${new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' }).format(date)} ${time}`;
  const elapsed = nowMs - timestampMs;
  let age;
  if (elapsed < 0) age = exact;
  else if (elapsed < 60000) age = 'Just now';
  else if (elapsed < 3600000) age = `${Math.floor(elapsed / 60000)}m ago`;
  else if (elapsed < 86400000) age = `${Math.floor(elapsed / 3600000)}h ago`;
  else age = `${Math.floor(elapsed / 86400000)}d ago`;
  return { age, exact };
}

export function detailText(destination, now) {
  const parts = [];
  if (!destination.enabled) parts.push('Disabled');
  if (destination.lastResult) parts.push('Last result');
  if (destination.stale) parts.push('Stale');
  if (destination.reason) parts.push(destination.reason);
  const verified = formatVerification(destination.verifiedAtMs, now);
  if (verified) {
    const label = destination.outcome === 'Synchronized' && !destination.stale && !destination.lastResult ? 'Verified' : 'Last verified';
    parts.push(`${label} ${verified.age}${verified.age === verified.exact ? '' : ` | ${verified.exact}`}`);
  } else if (destination.hasVerification) {
    parts.push('Verification time unavailable');
  } else if (destination.enabled) {
    parts.push('No verified delivery');
  }
  return parts.join(' | ');
}

export function repositorySummary(repo, nowMs = Date.now()) {
  const parts = [];
  if (repo.stale) parts.push('Stale');
  if (repo.phase) parts.push(repo.phase);
  parts.push(repo.enabledCount === 0 ? 'No enabled destinations' : `${repo.enabledCount} ${repo.enabledCount === 1 ? 'destination' : 'destinations'}`);
  if (!repo.stale) {
    const issues = repo.destinations.filter(d => d.enabled && !d.stale && !d.lastResult && (d.outcome === 'Failed' || d.outcome === 'Blocked')).length;
    if (issues) parts.push(`${issues} ${issues === 1 ? 'issue' : 'issues'}`);
    if (repo.state === 'Synchronized') {
      const verified = formatVerification(repo.oldestVerifiedAtMs, nowMs);
      if (verified) parts.push(`Verified ${verified.age}`);
    }
  }
  return parts.join(' | ');
}

export function statusAnnouncement(next, previous) {
  const summaryChanged = !previous || next.connected !== previous.connected ||
    next.aggregate !== previous.aggregate || next.attentionCount !== previous.attentionCount;
  if (summaryChanged) {
    const parts = [next.connected ? 'Connected' : 'Unavailable'];
    if (next.aggregate !== parts[0]) parts.push(next.aggregate);
    if (next.attentionCount > 0) parts.push(`${next.attentionCount} ${next.attentionCount === 1 ? 'repository needs' : 'repositories need'} attention`);
    return parts.join('. ');
  }
  const bounded = value => String(value).slice(0, 100);
  const oldRepos = new Map(previous.repositories.map(repo => [repo.key, repo]));
  for (const repo of next.repositories) {
    const old = oldRepos.get(repo.key);
    oldRepos.delete(repo.key);
    if (!old || repo.state !== old.state || repo.phase !== old.phase || repo.stale !== old.stale) {
      const phase = repo.phase && repo.phase !== 'Idle' ? ', ' + repo.phase : '';
      return `${bounded(repo.name)}: ${repo.state}${phase}${repo.stale ? ', stale' : ''}`;
    }
    const oldDestinations = new Map(old.destinations.map(destination => [destination.key, destination]));
    for (const destination of repo.destinations) {
      const prior = oldDestinations.get(destination.key);
      oldDestinations.delete(destination.key);
      if (!prior || ['outcome', 'stale', 'enabled', 'lastResult', 'reason', 'hasVerification'].some(field => destination[field] !== prior[field])) {
        return `${bounded(repo.name)}, ${bounded(destination.name)}: ${destination.outcome}${destination.enabled ? '' : ', disabled'}${destination.stale ? ', stale' : ''}${destination.lastResult ? ', last result' : ''}${destination.reason ? `, ${bounded(destination.reason)}` : ''}`;
      }
    }
    if (oldDestinations.size) return `${bounded(repo.name)}: destination removed`;
  }
  if (oldRepos.size) return `${bounded(oldRepos.values().next().value.name)}: repository removed`;
  return null;
}
