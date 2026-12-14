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
  const offset = -date.getTimezoneOffset();
  const exact = `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())} ${offset < 0 ? '-' : '+'}${pad(Math.floor(Math.abs(offset) / 60))}:${pad(Math.abs(offset) % 60)}`;
  const elapsed = nowMs - timestampMs;
  let age;
  if (elapsed < 0) age = exact;
  else if (elapsed < 60000) age = 'Just now';
  else if (elapsed < 3600000) age = `${Math.floor(elapsed / 60000)}m ago`;
  else if (elapsed < 86400000) age = `${Math.floor(elapsed / 3600000)}h ago`;
  else age = `${Math.floor(elapsed / 86400000)}d ago`;
  return { age, exact };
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
    if (!old || repo.state !== old.state || repo.stale !== old.stale) {
      return `${bounded(repo.name)}: ${repo.state}${repo.stale ? ', stale' : ''}`;
    }
    const oldDestinations = new Map(old.destinations.map(destination => [destination.key, destination]));
    for (const destination of repo.destinations) {
      const prior = oldDestinations.get(destination.key);
      oldDestinations.delete(destination.key);
      if (!prior || ['outcome', 'stale', 'enabled', 'lastResult', 'reason'].some(field => destination[field] !== prior[field])) {
        return `${bounded(repo.name)}, ${bounded(destination.name)}: ${destination.outcome}${destination.enabled ? '' : ', disabled'}${destination.stale ? ', stale' : ''}${destination.lastResult ? ', last result' : ''}${destination.reason ? `, ${bounded(destination.reason)}` : ''}`;
      }
    }
    if (oldDestinations.size) return `${bounded(repo.name)}: destination removed`;
  }
  if (oldRepos.size) return `${bounded(oldRepos.values().next().value.name)}: repository removed`;
  return null;
}
