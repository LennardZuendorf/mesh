//! Read only the v1 writer's configuration and launchd reports.
//! A successful push is historical evidence, not a probe of a live remote.
use crate::{
    menu::{DestinationView, RepositoryView, StatusModel, TrayAttention},
    status::{FeedState, FeedUpdate},
};
use std::{
    fs::OpenOptions,
    io::{Read, Seek, SeekFrom},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

// One missed 15-minute run plus five minutes for a slow cycle.
const MAX_AGE: Duration = Duration::minutes(20);
const LOG_BYTES: u64 = 64 * 1024;

fn read_file(path: &Path, tail: bool) -> Option<(String, OffsetDateTime)> {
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
        bytes.iter().position(|b| *b == b'\n')? + 1
    };
    Some((
        String::from_utf8(bytes.split_off(begin)).ok()?,
        meta.modified().ok()?.into(),
    ))
}

fn reports(home: &Path, now: OffsetDateTime) -> Option<Vec<RepositoryView>> {
    let (json, changed) = read_file(&home.join(".config/repo-sync/repos.json"), false)?;
    let config = meshed_core::validate_config(serde_json::from_str(&json).ok()?).ok()?;
    // Only the standard v1 launch job is supported. A custom job can write
    // this same log for completely different repositories with identical IDs.
    let (job, installed) = read_file(
        &home.join("Library/LaunchAgents/com.lennarddib.repo-sync.plist"),
        false,
    )?;
    let expected = meshed_core::render_launch_agent(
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
    let text = read_file(&home.join("Library/Logs/repo-sync/scheduler.log"), true)
        .map(|pair| pair.0)
        .unwrap_or_default();
    let mut by_repo: std::collections::HashMap<&str, String> = config
        .repos
        .iter()
        .map(|repo| (repo.id.as_str(), String::new()))
        .collect();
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
        if line == "Global sync lock occupied; skipped\n" {
            continue;
        }
        if let Some(id) = line.strip_suffix(": sync lock occupied; skipped\n") {
            if let Some(output) = by_repo.get_mut(id) {
                output.push_str(line);
            }
            current = None;
            continue;
        }
        if let Some((id, _)) = line
            .split_once(' ')
            .and_then(|(_, rest)| rest.split_once(": "))
            && by_repo.contains_key(id)
        {
            current = Some(id);
        }
        if let Some(output) = current.and_then(|id| by_repo.get_mut(id)) {
            output.push_str(line);
        }
    }
    Some(
        config
            .repos
            .iter()
            .map(|repo| {
                project(
                    &repo.id,
                    &by_repo[repo.id.as_str()],
                    changed,
                    last_error,
                    now,
                )
            })
            .collect(),
    )
}

pub fn read_status(home: &Path, now: OffsetDateTime) -> StatusModel {
    let mut model = unavailable();
    let Some(mut rows) = reports(home, now) else {
        return model;
    };
    rows.sort_by_key(|r| !r.default_open);
    let count = rows.iter().filter(|r| r.default_open).count();
    let aggregate = [
        "Blocked",
        "Partial",
        "Unavailable",
        "Pending",
        "Synchronized",
    ]
    .into_iter()
    .find(|state| rows.iter().any(|r| r.state == *state))
    .unwrap_or("Unavailable");
    model.connected = true;
    model.aggregate = aggregate;
    model.attention_count = Some(count);
    model.tray_attention = if count > 0 {
        TrayAttention::Current
    } else {
        TrayAttention::None
    };
    model.repositories = rows;
    model
}

pub fn unavailable() -> StatusModel {
    StatusModel {
        scheduled: true,
        connected: false,
        aggregate: "Unavailable",
        attention_count: None,
        tray_attention: TrayAttention::LastKnown,
        repositories: vec![],
    }
}

fn oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Default)]
struct Report<'a> {
    at: Option<OffsetDateTime>,
    fetched: [bool; 2],
    pushed: [Option<&'a str>; 2],
    errors: [Option<&'static str>; 2],
    blocked: bool,
}
impl<'a> Report<'a> {
    fn record(&mut self, event: &'a str, time: OffsetDateTime, deliveries: &mut [Option<i64>; 2]) {
        if event.starts_with("origin fetch ") {
            *self = Self::default();
        }
        self.at = Some(time);
        if event.starts_with("FAILED:") {
            // Only the writer's fetch-barrier summary belongs to the individual
            // fetch failures above. Preflight can fail before the first fetch.
            if !event.starts_with("FAILED: Fetch failed") {
                self.errors = [None; 2];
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
            self.errors[idx] = Some("fetch failed");
            self.blocked = true;
        } else if self.fetched != [true, true]
            || self.blocked
            || self.pushed[idx].is_some()
            || self.errors[idx].is_some()
            || (idx == 1 && self.pushed[0].is_none() && self.errors[0].is_none())
        {
            self.blocked = true;
        } else if action.starts_with("FAILED:") {
            self.errors[idx] = Some("delivery failed");
        } else if let Some(sha) = action.strip_prefix("OK ").filter(|s| oid(s)) {
            self.pushed[idx] = Some(sha);
            deliveries[idx] = Some((time.unix_timestamp_nanos() / 1_000_000) as i64);
        } else {
            self.blocked = true;
        }
    }
}

fn project(
    id: &str,
    text: &str,
    changed: OffsetDateTime,
    last_error: Option<OffsetDateTime>,
    now: OffsetDateTime,
) -> RepositoryView {
    let prefix = format!("{id}: ");
    let mut report = Report::default();
    let mut deliveries = [None; 2];
    let mut invalid = false;
    let mut saw_fetch = false;
    // Never consume an unterminated record, even for historical delivery times.
    let complete = text.rsplit_once('\n').map_or("", |(body, _)| body);
    for line in complete.lines() {
        if line.strip_prefix(&prefix) == Some("sync lock occupied; skipped") {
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
            invalid = !saw_fetch;
            saw_fetch = true;
        } else if event.starts_with("FAILED:") {
            invalid = false;
        }
        if report.at.is_some_and(|last| last > at) || at > now {
            invalid = true;
        }
        if !invalid {
            report.record(event, at, &mut deliveries);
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
        "Unavailable"
    } else if report.blocked {
        "Blocked"
    } else if report.pushed[1].is_none() && report.errors[1].is_none() {
        "Pending"
    } else if report.pushed.iter().all(Option::is_some) {
        if report.pushed[0] == report.pushed[1] {
            "Synchronized"
        } else {
            "Blocked"
        }
    } else if report.pushed.iter().any(Option::is_some) {
        "Partial"
    } else {
        "Blocked"
    };
    let destinations = ["origin", "mirror"]
        .into_iter()
        .enumerate()
        .map(|(i, name)| {
            let reason = report.errors[i];
            let outcome = if reason.is_some() {
                "Failed"
            } else if report.pushed[i].is_some() {
                "Synchronized"
            } else if state == "Blocked" {
                "Blocked"
            } else {
                "Not attempted"
            };
            DestinationView {
                key: format!("s:{name}"),
                name: name.into(),
                outcome,
                stale,
                enabled: true,
                last_result: false,
                reason,
                has_verification: deliveries[i].is_some(),
                verified_at_ms: deliveries[i],
                last_verified_version: None,
            }
        })
        .collect();
    let mut name = id.to_owned();
    name[..1].make_ascii_uppercase(); // validated v1 IDs start with an ASCII letter or digit
    RepositoryView {
        key: format!("s:{id}"),
        name,
        phase: "Idle",
        state,
        stale,
        default_open: matches!(state, "Blocked" | "Partial" | "Unavailable")
            || report.errors.iter().any(Option::is_some),
        enabled_count: 2,
        backup: None,
        oldest_verified_at_ms: deliveries[0].zip(deliveries[1]).map(|(a, b)| a.min(b)),
        destinations,
    }
}

pub async fn run(
    home: PathBuf,
    mut wake: mpsc::Receiver<u64>,
    tx: mpsc::Sender<FeedUpdate>,
    cancel: CancellationToken,
) {
    let mut generation = 0;
    let mut last = None;
    loop {
        let path = home.clone();
        let model =
            tokio::task::spawn_blocking(move || read_status(&path, OffsetDateTime::now_utc()))
                .await
                .unwrap_or_else(|_| unavailable());
        if last.as_ref() != Some(&model) {
            let update = FeedUpdate {
                generation,
                state: FeedState::Scheduled(model.clone()),
            };
            if tx.send(update).await.is_err() {
                return;
            }
            last = Some(model);
        }
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tx.closed() => return,
            signal = wake.recv() => {
                let Some(next) = signal else {return};
                generation = next;
                last = None;
            },
            _ = tokio::time::sleep(std::time::Duration::from_secs(10)) => {}
        }
    }
}
