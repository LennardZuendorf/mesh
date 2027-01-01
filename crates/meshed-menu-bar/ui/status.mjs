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

export function statusHeading({ scheduled, connected, aggregate, repositories }) {
  const summary = connected ? aggregate : 'Unavailable';
  const tone = ['Synchronized', 'Verified'].includes(summary) ? 'success'
    : ['Partial', 'Blocked', 'Unverified'].includes(summary) ? 'warning'
    : 'neutral';
  if (scheduled) {
    return {
      source: summary === 'Unavailable' ? 'Scheduled' : 'Scheduled · Last report',
      summary,
      tone,
      empty: connected ? 'No repositories' : 'Sync reports unavailable. Retrying automatically.',
    };
  }
  return {
    source: connected ? 'Connected' : repositories.length ? 'Last known' : '',
    summary,
    tone,
    empty: connected ? 'No repositories' : 'Waiting for the daemon. Retrying automatically.',
  };
}

export function detailText(destination, now, scheduled = false) {
  const parts = [];
  if (!destination.enabled) parts.push('Disabled');
  if (destination.lastResult) parts.push('Last result');
  if (destination.stale) parts.push('Stale');
  if (destination.reason) parts.push(destination.reason);
  const verified = formatVerification(scheduled ? destination.deliveredAtMs : destination.verifiedAtMs, now);
  if (verified) {
    const current = ['Synchronized', 'Verified'].includes(destination.outcome) && !destination.stale && !destination.lastResult;
    const label = scheduled ? 'Last delivery' : current ? 'Verified' : 'Last verified';
    parts.push(`${label} ${verified.age}${verified.age === verified.exact ? '' : ` | ${verified.exact}`}`);
  } else if (destination.hasVerification) {
    parts.push(scheduled ? 'Delivery time unavailable' : 'Verification time unavailable');
  } else if (destination.enabled) {
    parts.push(scheduled ? 'No delivery reported' : 'No verified delivery');
  }
  if (destination.lastVerifiedVersion) parts.push(`Last verified version ${destination.lastVerifiedVersion}`);
  return parts.join(' | ');
}

export function repositoryDetails(repo, nowMs = Date.now(), scheduled = false) {
  const parts = [];
  if (repo.stale) parts.push('Stale');
  if (repo.backup) {
    const backup = repo.backup;
    const activity = {
      Committing: 'Saving locally', Pushing: backup.sync ? 'Sending changes' : 'Sending backup',
      Verifying: 'Checking destination', Queued: 'Save queued',
    }[repo.phase];
    if (activity && !repo.stale) parts.push(activity);
    const capture = backup.pendingSave ?? backup;
    const saved = formatVerification(capture.savedAtMs, nowMs);
    parts.push(saved ? `Saved locally ${saved.age}` : capture.version ? 'Save time unavailable' : 'No local save');
    if (backup.pendingSave) parts.push(`Pending version ${capture.version}`);
    if (backup.version) parts.push(`Local version ${backup.version}`);
    if (backup.sync) parts.push(backup.sync);
    if (backup.polling) parts.push('Watcher unavailable, checking periodically');
    else if (backup.problem) parts.push(backup.sync ? 'Sync blocked' : 'Local save blocked');
    else if (backup.pending && !backup.sync) parts.push('Local changes pending');
    if (capture.held) parts.push(`${capture.held} held`);
    parts.push(capture.excluded == null ? 'Exclusions unknown' : `${capture.excluded} excluded`);
    parts.push(backup.sync ? 'Remote file access off' : 'Remote access off');
  } else if (repo.phase && !scheduled) parts.push(repo.phase);
  parts.push(repo.enabledCount === 0 ? 'No enabled destinations' : `${repo.enabledCount} ${repo.enabledCount === 1 ? 'destination' : 'destinations'}`);
  if (!repo.stale) {
    const issues = repo.destinations.filter(d => d.enabled && !d.stale && !d.lastResult && (d.outcome === 'Failed' || d.outcome === 'Blocked' || d.outcome === 'Unverified')).length;
    if (issues) parts.push(`${issues} ${issues === 1 ? 'issue' : 'issues'}`);
  }
  let timing;
  if (['Synchronized', 'Verified', 'Unverified'].includes(repo.state) && (!repo.stale || scheduled)) {
    const verified = formatVerification(scheduled ? repo.oldestDeliveredAtMs : repo.oldestVerifiedAtMs, nowMs);
    if (verified) {
      const age = verified.age === 'Just now' ? 'just now' : verified.age;
      timing = `${scheduled ? 'Reported' : 'Verified'} ${age}`;
    }
  }
  return { summary: parts.join(' | '), timing };
}

export function repositorySummary(repo, nowMs = Date.now(), scheduled = false) {
  const { summary, timing } = repositoryDetails(repo, nowMs, scheduled);
  return timing ? `${summary}${scheduled ? ' · ' : ' | '}${timing}` : summary;
}

export function attentionText(model) {
  const count = model.attentionCount;
  if (!count) return '';
  const noun = model.repositories.some(r => r.backup)
    ? (count === 1 ? 'source needs' : 'sources need')
    : (count === 1 ? 'repository needs' : 'repositories need');
  return `${count} ${noun} attention`;
}

export function statusAnnouncement(next, previous) {
  const summaryChanged = !previous || next.scheduled !== previous.scheduled || next.connected !== previous.connected ||
    next.aggregate !== previous.aggregate || next.attentionCount !== previous.attentionCount;
  const bounded = value => String(value).slice(0, 100);
  const oldRepos = new Map(previous?.repositories.map(repo => [repo.key, repo]));
  const changed = next.connected && next.repositories.find(repo =>
    !repo.stale && repo.backup?.sync && repo.backup.sync !== oldRepos.get(repo.key)?.backup?.sync);
  const sync = changed && `${bounded(changed.name)}: ${changed.backup.sync}`;
  if (summaryChanged) {
    const { source, summary } = statusHeading(next);
    if (source === 'Last known') return 'Unavailable. Showing last known results';
    const parts = [next.scheduled ? 'Scheduled' : source || 'Unavailable'];
    if (summary !== parts[0]) {
      parts.push(next.scheduled && summary !== 'Unavailable' ? `Last report · ${summary}` : summary);
    }
    if (next.attentionCount > 0) parts.push(attentionText(next));
    if (sync) parts.push(sync);
    return parts.join('. ');
  }
  if (sync) return sync;
  const report = repo => (next.scheduled ? 'Last report · ' : '') + bounded(repo.name);
  for (const repo of next.repositories) {
    const old = oldRepos.get(repo.key);
    oldRepos.delete(repo.key);
    if (!old || repo.state !== old.state || repo.phase !== old.phase || repo.stale !== old.stale) {
      const phase = !next.scheduled && repo.phase && repo.phase !== 'Idle' ? ', ' + repo.phase : '';
      return `${report(repo)}: ${repo.state}${phase}${repo.stale ? ', stale' : ''}`;
    }
    if (repo.backup && (['held', 'problem', 'pending', 'savedAtMs', 'version'].some(key => repo.backup[key] !== old.backup?.[key]) ||
        ['held', 'savedAtMs', 'version'].some(key => repo.backup.pendingSave?.[key] !== old.backup?.pendingSave?.[key]))) {
      return `${bounded(repo.name)}: ${repositorySummary(repo)}`;
    }
    const oldDestinations = new Map(old.destinations.map(destination => [destination.key, destination]));
    for (const destination of repo.destinations) {
      const prior = oldDestinations.get(destination.key);
      oldDestinations.delete(destination.key);
      if (!prior || ['outcome', 'stale', 'enabled', 'lastResult', 'reason', 'hasVerification', 'lastVerifiedVersion'].some(field => destination[field] !== prior[field])) {
        const version = destination.lastVerifiedVersion ? `, last verified version ${destination.lastVerifiedVersion}` : '';
        return `${report(repo)}, ${bounded(destination.name)}: ${destination.outcome}${version}${destination.enabled ? '' : ', disabled'}${destination.stale ? ', stale' : ''}${destination.lastResult ? ', last result' : ''}${destination.reason ? `, ${bounded(destination.reason)}` : ''}`;
      }
    }
    if (oldDestinations.size) return `${report(repo)}: destination removed`;
  }
  if (oldRepos.size) return `${report(oldRepos.values().next().value)}: repository removed`;
  return null;
}
