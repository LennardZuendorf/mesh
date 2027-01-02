//! Offline observations from the standard v1 launch job.
//! The client returns only IDs, bounded outcomes and historical delivery
//! times. No log text, configuration, URLs or commit contents leave here.
use meshed_protocol::{AggregateStateV1 as State, DeliveryResultV1, RepoId, TargetId};
use sha2::{Digest, Sha256};
use std::{
    fs::OpenOptions,
    io::{Read, Seek, SeekFrom},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence {
    pub pinned_agent: bool,
    pub run: Option<Run>,
    pub aggregate: State,
    pub repositories: Vec<Repository>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repository {
    pub repository_id: RepoId,
    pub skipped: bool,
    pub diagnostic: Option<&'static str>,
    pub state: State,
    pub destinations: [Destination; 2],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Destination {
    pub transport: &'static str,
    pub target_id: TargetId,
    pub result: DeliveryResultV1,
    pub reason: Option<Problem>,
    pub delivered_at_ms: Option<i64>,
    /// Last exact branch readback. Older push-only records never populate this.
    pub verified_at_ms: Option<i64>,
    pub diagnostic: Option<&'static str>,
}

impl Destination {
    pub fn verified(&self) -> bool {
        self.result == DeliveryResultV1::Delivered
            && self.verified_at_ms.is_some()
            && self.verified_at_ms == self.delivered_at_ms
    }
}

impl Repository {
    pub fn verified(&self) -> bool {
        self.state == State::Synchronized
            && !self.skipped
            && self.destinations.iter().all(Destination::verified)
    }

    pub fn unverified(&self) -> bool {
        self.state == State::Synchronized && !self.verified()
    }
}

impl Evidence {
    pub fn unverified(&self) -> bool {
        self.aggregate == State::Synchronized
            && self.repositories.iter().any(Repository::unverified)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    FetchFailed,
    DeliveryFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Run {
    pub id: String,
    pub writer_version: String,
    pub observed_at_ms: i64,
}

/// Metadata only. The journal cannot establish delivery or override a stale report.
fn latest_run(
    text: &str,
    revision: &str,
    config: &meshed_config::Config,
    since: OffsetDateTime,
    now: OffsetDateTime,
) -> Option<Run> {
    let complete = text.strip_suffix('\n')?;
    for line in complete.lines().rev() {
        let value: serde_json::Value = serde_json::from_str(line).ok()?;
        if value["schema"] != "mesh.run.v1" {
            return None;
        }
        if !value["scheduled_output"].as_bool()? {
            continue;
        }
        let source = value["source"].as_str()?;
        if !config.repos.iter().any(|r| r.id == source)
            || value["config_revision"].as_str()? != revision
        {
            return None;
        }
        let id = value["run_id"].as_str()?;
        let (pid, stamp) = id.strip_prefix("cli-")?.split_once('-')?;
        let version = value["writer_version"].as_str()?;
        if id.len() > 48
            || [pid, stamp]
                .iter()
                .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()))
            || version.len() > 32
            || version.split('.').count() != 3
            || version
                .split('.')
                .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()))
        {
            return None;
        }
        let observed_at_ms = value["observed_at_ms"].as_i64()?;
        let at = OffsetDateTime::from_unix_timestamp_nanos(i128::from(observed_at_ms) * 1_000_000)
            .ok()?;
        if at > now || now - at > MAX_AGE || at + Duration::milliseconds(1) < since {
            return None;
        }
        return Some(Run {
            id: id.to_owned(),
            writer_version: version.to_owned(),
            observed_at_ms,
        });
    }
    None
}

// A single Git diagnostic can displace an entire cycle from scheduler.log.
// Restore only missing history from the independently bounded receipt tail.
// Neither the current result nor a push-only timestamp can be upgraded here.
fn restore_history(
    repositories: &mut [Repository],
    journal: &str,
    revision: &str,
    changed: OffsetDateTime,
    now: OffsetDateTime,
) {
    let Some((complete, _)) = journal.rsplit_once('\n') else {
        return;
    };
    let mut rows: std::collections::HashMap<_, _> = repositories
        .iter_mut()
        .map(|r| (r.repository_id.0.as_str(), &mut r.destinations))
        .collect();
    let now_ms = (now.unix_timestamp_nanos() / 1_000_000) as i64;
    let changed_ms = (changed.unix_timestamp_nanos() / 1_000_000) as i64;
    for line in complete.lines().rev() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value["schema"] != "mesh.run.v1"
            || value["scheduled_output"] != true
            || value["config_revision"] != revision
            || !matches!(value["outcome"].as_str(), Some("verified" | "partial"))
        {
            continue;
        }
        let Some(row) = value["source"].as_str().and_then(|id| rows.get_mut(id)) else {
            continue;
        };
        let Some(observed) = value["observed_at_ms"].as_i64().filter(|ms| *ms <= now_ms) else {
            continue;
        };
        for dest in row.iter_mut() {
            if dest.result == DeliveryResultV1::Delivered || dest.delivered_at_ms.is_some() {
                continue;
            }
            let target = &value["destinations"][dest.target_id.0.as_str()];
            if target["delivery"] == "verified"
                && target["push_accepted"] == true
                && target["fetch"] == "fetched"
                && let Some(at) = target["verified_at_ms"].as_i64()
                && (changed_ms..=observed).contains(&at)
            {
                dest.verified_at_ms = Some(at);
                dest.delivered_at_ms = Some(at);
            }
        }
    }
}

/// One replaceable timestamp per scheduled source and target. Independent
/// of event retention and never consulted for sync decisions.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LastVerification {
    pub mesh_verified_v1: String,
    pub config_revision: String,
    pub at_ms: i64,
}

pub fn verification_key(source: &str, target: &str) -> String {
    config_revision(format!("{source}\0{target}").as_bytes())
}

pub fn verification_path(dir: &Path, key: &str) -> std::path::PathBuf {
    dir.join(format!("mesh-verified-{key}.json"))
}

fn saved_history(
    rows: &mut [Repository],
    dir: &Path,
    revision: &str,
    changed: OffsetDateTime,
    now: OffsetDateTime,
) {
    let earliest = (changed.unix_timestamp_nanos() / 1_000_000) as i64;
    let latest = (now.unix_timestamp_nanos() / 1_000_000) as i64;
    for row in rows {
        for dest in &mut row.destinations {
            if dest.result == DeliveryResultV1::Delivered || dest.delivered_at_ms.is_some() {
                continue;
            }
            let key = verification_key(&row.repository_id.0, &dest.target_id.0);
            let path = verification_path(dir, &key);
            if path.symlink_metadata().is_ok_and(|m| {
                m.is_file() && m.nlink() == 1 && m.len() <= 512 && m.mode() & 0o777 == 0o600
            }) && let Some((raw, _, _)) = read_file(&path, false)
                && let Ok(saved) = serde_json::from_str::<LastVerification>(&raw)
                && saved.mesh_verified_v1 == key
                && saved.config_revision == revision
                && (earliest..=latest).contains(&saved.at_ms)
            {
                dest.verified_at_ms = Some(saved.at_ms);
                dest.delivered_at_ms = Some(saved.at_ms);
            }
        }
    }
}

pub fn config_revision(raw: &[u8]) -> String {
    Sha256::digest(raw)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

// One missed 15-minute run plus five minutes for a slow cycle.
const MAX_AGE: Duration = Duration::minutes(20);
const LOG_BYTES: u64 = 64 * 1024;

fn read_file(path: &Path, tail: bool) -> Option<(String, OffsetDateTime, bool)> {
    let dir = path.parent()?;
    if dir.canonicalize().ok()? != dir {
        return None;
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 {
        return None;
    }
    let start = if tail {
        // Include the preceding byte to distinguish a complete first line.
        meta.len().saturating_sub(LOG_BYTES + 1)
    } else if meta.len() <= 1024 * 1024 {
        0
    } else {
        return None;
    };
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = vec![0; (meta.len() - start) as usize];
    file.read_exact(&mut bytes).ok()?;
    let begin = if start == 0 {
        0
    } else {
        bytes
            .iter()
            .position(|b| *b == b'\n')
            .map_or(bytes.len(), |i| i + 1)
    };
    Some((
        String::from_utf8(bytes.split_off(begin)).ok()?,
        meta.modified().ok()?.into(),
        start > 0,
    ))
}

#[cfg(test)]
#[path = "../tests/scheduled/group.rs"]
mod group_tests;

fn group_reports<'a>(
    ids: impl Iterator<Item = &'a str>,
    text: &'a str,
) -> std::collections::HashMap<&'a str, String> {
    let mut by_repo: std::collections::HashMap<_, _> = ids.map(|id| (id, String::new())).collect();
    // A skip only changes rows with new events since the previous skip.
    // Drain a work list so a long lock hold costs O(rows + log bytes).
    let mut pending: Vec<_> = by_repo.keys().copied().collect();
    const SKIP: &str = "Global sync lock occupied; skipped\n";
    let mut current = None;
    for line in text.split_inclusive('\n') {
        if !line.ends_with('\n') {
            // A partial prefix may not identify a repository yet. Wait for
            // the next read before treating any row as current.
            for output in by_repo.values_mut() {
                output.push('?');
            }
            break;
        }
        if line == SKIP {
            for id in pending.drain(..) {
                by_repo.get_mut(id).unwrap().push_str(line);
            }
            current = None;
            continue;
        }
        let target = if let Some(id) = line.strip_suffix(": sync lock occupied; skipped\n") {
            current = None;
            Some(id)
        } else {
            if let Some((id, _)) = line
                .split_once(' ')
                .and_then(|(_, rest)| rest.split_once(": "))
                && by_repo.contains_key(id)
            {
                current = Some(id);
            }
            current
        };
        if let Some(id) = target
            && let Some(output) = by_repo.get_mut(id)
        {
            if output
                .strip_suffix(SKIP)
                .is_some_and(|prior| prior.is_empty() || prior.ends_with('\n'))
            {
                pending.push(id);
            }
            output.push_str(line);
        }
    }
    by_repo
}

/// Missing or untrusted configuration means no evidence. A valid job with
/// missing, old or incomplete reports still has rows marked unavailable.
pub fn read(home: &Path, now: OffsetDateTime) -> Option<Evidence> {
    let (json, changed, _) = read_file(&home.join(".config/repo-sync/repos.json"), false)?;
    let config = meshed_config::validate_config(serde_json::from_str(&json).ok()?).ok()?;
    // Only the standard v1 launch job is supported. A custom job can write
    // this same log for completely different repositories with identical IDs.
    let (job, installed, _) = read_file(
        &home.join("Library/LaunchAgents/com.lennarddib.repo-sync.plist"),
        false,
    )?;
    let expected = meshed_config::render_launch_agent(
        &home.join(".local/share/repo-sync/meshed"),
        &home.join(".config/repo-sync/repos.json"),
        &home.join(".local/state/repo-sync"),
        &home.join("Library/Logs/repo-sync"),
        &config,
    );
    if job != expected {
        return None;
    }
    let changed = changed.max(installed);
    // These IDs would share the LaunchAgent's own filenames.
    if config
        .repos
        .iter()
        .any(|r| matches!(r.id.as_str(), "scheduler" | "scheduler-error"))
    {
        return None;
    }
    // Failures before opening a repository log go only to launchd stderr.
    // It has no reliable run ID, so conservatively invalidate all older rows.
    let errors = home.join("Library/Logs/repo-sync/scheduler-error.log");
    let last_error = match errors.symlink_metadata() {
        Ok(meta) if meta.is_file() && meta.uid() == unsafe { libc::geteuid() } => (meta.len() > 0)
            .then(|| meta.modified().ok().map(OffsetDateTime::from))
            .flatten(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        _ => return None,
    };
    // Per-ID logs also contain manual runs, including trials using other
    // configurations. Only launchd's dedicated stdout belongs to this job.
    let (text, modified, truncated) =
        read_file(&home.join("Library/Logs/repo-sync/scheduler.log"), true)
            .unwrap_or_else(|| (String::new(), now, false));
    let by_repo = group_reports(config.repos.iter().map(|repo| repo.id.as_str()), &text);
    let mut repositories: Vec<_> = config
        .repos
        .iter()
        .map(|repo| project(repo, &by_repo[repo.id.as_str()], changed, last_error, now))
        .collect();
    // Scheduled reports keep their historical precedence. A known blockage
    // remains visible even if another repository has a missing report.
    let aggregate = [
        State::Blocked,
        State::Partial,
        State::Unavailable,
        State::Pending,
        State::Synchronized,
    ]
    .into_iter()
    .find(|state| repositories.iter().any(|r| r.state == *state))
    .unwrap_or(State::Unavailable);
    let revision = config_revision(json.as_bytes());
    saved_history(
        &mut repositories,
        &home.join("Library/Logs/repo-sync"),
        &revision,
        changed,
        now,
    );
    let run = read_file(&home.join("Library/Logs/repo-sync/mesh-runs.jsonl"), true).and_then(
        |(journal, _, _)| {
            if truncated {
                restore_history(&mut repositories, &journal, &revision, changed, now);
            }
            latest_run(&journal, &revision, &config, changed.max(modified), now)
        },
    );
    Some(Evidence {
        aggregate,
        repositories,
        run,
        pinned_agent: config.ssh_auth_sock.is_some(),
    })
}

fn oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Default)]
struct Report<'a> {
    at: Option<OffsetDateTime>,
    fetched: [bool; 2],
    pushed: [Option<&'a str>; 2],
    errors: [Option<Problem>; 2],
    diagnostic: Option<&'static str>,
    diagnostics: [Option<&'static str>; 2],
    blocked: bool,
}
pub fn failure_code(action: &str, fallback: &'static str) -> &'static str {
    if action == "FAILED: push accepted, verification failed" {
        "verification_failed"
    } else if action.contains("failed to sign")
        || action.contains("signing failed")
        || action.contains("Couldn't load public key")
        || action.contains("Couldn't load private key")
    {
        "signing_failed"
    } else if action.contains("GH007:") {
        "email_privacy_blocked"
    } else if action.contains("Permission denied (publickey")
        || action.contains("Authentication failed")
        || action.contains("could not read Username")
        || action.contains("agent refused operation")
    {
        "authentication_failed"
    } else {
        fallback
    }
}

impl<'a> Report<'a> {
    fn record(
        &mut self,
        event: &'a str,
        details: &str,
        time: OffsetDateTime,
        deliveries: &mut [Option<i64>; 2],
        verifications: &mut [Option<i64>; 2],
    ) {
        let classify = |action: &str, fallback| {
            if details.is_empty() {
                failure_code(action, fallback)
            } else {
                failure_code(&format!("{action}{details}"), fallback)
            }
        };
        if event.starts_with("origin fetch ") {
            *self = Self::default();
        }
        self.at = Some(time);
        if event.starts_with("FAILED:") {
            // Only the writer's fetch-barrier summary belongs to the individual
            // fetch failures above. Preflight can fail before the first fetch.
            if !event.starts_with("FAILED: Fetch failed") {
                self.errors = [None; 2];
                self.diagnostics = [None; 2];
                self.diagnostic = (classify(event, "execution_failed") == "signing_failed")
                    .then_some("signing_failed");
            }
            self.blocked = true;
            self.pushed = [None; 2];
            return;
        }
        if event.starts_with("committed ")
            || event.starts_with("origin merge ")
            || event.starts_with("mirror merge ")
        {
            if self.fetched != [true, true] || self.pushed != [None, None] {
                self.blocked = true;
            }
            return;
        }
        let (idx, action) = if let Some(action) = event.strip_prefix("origin ") {
            (0, action)
        } else if let Some(action) = event.strip_prefix("mirror ") {
            (1, action)
        } else {
            self.blocked = true;
            return;
        };
        if action.strip_prefix("fetch OK ").is_some_and(oid) {
            if self.fetched[idx] || (idx == 1 && !self.fetched[0]) {
                self.blocked = true;
            }
            self.fetched[idx] = true;
        } else if action.starts_with("fetch FAILED:") {
            self.errors[idx] = Some(Problem::FetchFailed);
            self.diagnostics[idx] = Some(classify(action, "fetch_failed"));
            self.blocked = true;
        } else if self.fetched != [true, true]
            || self.blocked
            || self.pushed[idx].is_some()
            || self.errors[idx].is_some()
            || (idx == 1 && self.pushed[0].is_none() && self.errors[0].is_none())
        {
            self.blocked = true;
        } else if action.starts_with("FAILED:") {
            self.errors[idx] = Some(Problem::DeliveryFailed);
            self.diagnostics[idx] = Some(classify(action, "delivery_failed"));
        } else if let Some(value) = action.strip_prefix("OK ") {
            let verified = value.strip_suffix(" verified");
            let sha = verified.unwrap_or(value);
            if !oid(sha) {
                self.blocked = true;
                return;
            }
            self.pushed[idx] = Some(sha);
            deliveries[idx] = Some((time.unix_timestamp_nanos() / 1_000_000) as i64);
            // Even within the same millisecond, a later push-only event is not readback.
            verifications[idx] = verified.and(deliveries[idx]);
        } else {
            self.blocked = true;
        }
    }
}

fn project(
    repo: &meshed_config::Repository,
    text: &str,
    changed: OffsetDateTime,
    last_error: Option<OffsetDateTime>,
    now: OffsetDateTime,
) -> Repository {
    let id = repo.id.as_str();
    let prefix = format!("{id}: ");
    let mut report = Report::default();
    let mut deliveries = [None; 2];
    let mut verifications = [None; 2];
    let mut skipped = false;
    let mut invalid = false;
    let mut saw_fetch = false;
    let mut first_cycle = false;
    // Never consume an unterminated record, even for historical delivery times.
    let complete = text.rsplit_once('\n').map_or("", |(body, _)| body);
    let mut lines = complete.lines().peekable();
    while let Some(line) = lines.next() {
        if line == "Global sync lock occupied; skipped"
            || line.strip_prefix(&prefix) == Some("sync lock occupied; skipped")
        {
            // The skipped attempt owns no results. Keep only the separate
            // historical delivery and readback timestamps.
            report = Report::default();
            skipped = true;
            invalid = true;
            continue;
        }
        let Some((stamp, event)) = line
            .split_once(' ')
            .and_then(|(stamp, rest)| Some((stamp, rest.strip_prefix(&prefix)?)))
        else {
            // Multiline Git diagnostics can follow a recorded failure.
            if !report.blocked && report.errors == [None, None] {
                invalid = true;
            }
            continue;
        };
        if event.starts_with("dry-run:") {
            continue;
        }
        let Ok(at) = OffsetDateTime::parse(stamp, &Rfc3339) else {
            invalid = true;
            continue;
        };
        if at < changed {
            // An earlier configuration cannot establish a delivery for this one.
            invalid |= report.at.is_some();
            continue;
        }
        if event.starts_with("origin fetch ") && at <= now {
            // A writer may have loaded an old config before an arbitrarily
            // long run. Require a second cycle for this ID after the edit.
            skipped = false;
            first_cycle = !saw_fetch;
            invalid = false;
            saw_fetch = true;
            if first_cycle {
                report = Report::default();
            }
        } else if event.starts_with("FAILED:") {
            skipped = false;
            invalid = false;
        }
        if report.at.is_some_and(|last| last > at) || at > now {
            invalid = true;
        }
        if !invalid {
            // The input is capped at LOG_BYTES. Classify complete Git diagnostics
            // together, stopping at the next writer record or lock notification.
            let mut details = String::new();
            if event.starts_with("FAILED:") || event.contains(" FAILED:") {
                while let Some(next) = lines.next_if(|line| {
                    !line.ends_with("sync lock occupied; skipped")
                        && !line
                            .split_once(' ')
                            .is_some_and(|(_, rest)| rest.starts_with(&prefix))
                }) {
                    details.push('\n');
                    details.push_str(next);
                }
            }
            if first_cycle {
                // Parse the full ordered cycle so that failures on either push
                // remain attributable. Discard its delivery timestamps.
                report.record(event, &details, at, &mut [None; 2], &mut [None; 2]);
            } else {
                report.record(event, &details, at, &mut deliveries, &mut verifications);
            }
        }
    }
    if first_cycle {
        report.pushed = [None; 2];
        if report.errors.iter().any(Option::is_some) {
            report.blocked = true;
        } else if !report.blocked {
            report.at = None;
        }
    }
    let stale = invalid
        || !text.ends_with('\n')
        || report
            .at
            .is_none_or(|t| now - t > MAX_AGE || last_error.is_some_and(|err| err >= t))
        || (report.pushed.iter().all(Option::is_some)
            && deliveries.iter().flatten().any(|&ms| {
                (now.unix_timestamp_nanos() / 1_000_000) - i128::from(ms)
                    > MAX_AGE.whole_milliseconds()
            }));
    let state = if stale {
        State::Unavailable
    } else if report.blocked {
        State::Blocked
    } else if report.pushed[1].is_none() && report.errors[1].is_none() {
        State::Pending
    } else if report.pushed.iter().all(Option::is_some) {
        if report.pushed[0] == report.pushed[1] {
            State::Synchronized
        } else {
            State::Blocked
        }
    } else if report.pushed.iter().any(Option::is_some) {
        State::Partial
    } else {
        State::Blocked
    };
    let destinations = std::array::from_fn(|i| {
        let reason = report.errors[i];
        let result = if reason.is_some() {
            DeliveryResultV1::Failed
        } else if report.pushed[i].is_some() {
            DeliveryResultV1::Delivered
        } else if state == State::Blocked {
            DeliveryResultV1::Blocked
        } else {
            DeliveryResultV1::NotAttempted
        };
        let name = ["origin", "mirror"][i];
        let transport = match repo
            .remotes
            .iter()
            .find(|r| r.name == name)
            .map(|r| r.url.as_str())
        {
            Some(url) if url.starts_with("https://") => "https",
            Some(url) if !url.starts_with('/') => "ssh",
            _ => "local_or_other",
        };
        Destination {
            transport,
            target_id: TargetId(name.into()),
            result,
            reason,
            delivered_at_ms: deliveries[i],
            verified_at_ms: verifications[i],
            diagnostic: report.diagnostics[i].or_else(|| {
                (report.errors[1 - i] == Some(Problem::FetchFailed))
                    .then_some("skipped_required_fetch")
            }),
        }
    });
    Repository {
        repository_id: RepoId(id.into()),
        skipped,
        diagnostic: if skipped {
            Some("lock_occupied")
        } else if stale && saw_fetch && report.at.is_none() {
            Some("waiting_for_second_cycle")
        } else if stale {
            Some("stale_report")
        } else {
            report.diagnostic
        },
        state,
        destinations,
    }
}
