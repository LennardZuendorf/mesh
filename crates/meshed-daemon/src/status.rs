//! Durable status watermark and bounded replay. The caller serializes access with actor turns.
pub use meshed_protocol::aggregate_states as aggregate;
use meshed_protocol::{
    AggregateStateV1 as State, DeliveryResultV1, DestinationStatusV1, MAX_FRAME_SIZE, OperationId,
    RepoId, RepositoryPhaseV1, RepositoryStatusV1, StatusEventV1, StatusSnapshotV1,
    TargetBindingV1,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use tokio::sync::mpsc;

const MAX_JOURNAL: usize = 8 * MAX_FRAME_SIZE;
#[derive(Debug)]
pub enum StatusError {
    Io(io::Error),
    Invalid,
    Capacity,
    Poisoned,
}
impl From<io::Error> for StatusError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum SubscribeError {
    InvalidCursor,
    ResyncRequired {
        oldest_sequence: u64,
        latest_sequence: u64,
    },
}
pub struct Subscription {
    pub replay: Vec<StatusEventV1>,
    pub receiver: mpsc::Receiver<StatusEventV1>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    snapshot: StatusSnapshotV1,
    events: VecDeque<StatusEventV1>,
}
pub struct StatusJournal {
    path: PathBuf,
    stored: Stored,
    replay_limit: usize,
    subscriber_limit: usize,
    subscribers: Vec<mpsc::Sender<StatusEventV1>>,
    poisoned: bool,
}

impl StatusJournal {
    pub fn create(
        path: &Path,
        mut initial: StatusSnapshotV1,
        replay_limit: usize,
        subscriber_limit: usize,
    ) -> Result<Self, StatusError> {
        if initial.sequence != 0 || subscriber_limit == 0 {
            return Err(StatusError::Invalid);
        }
        validate_parent(path)?;
        initial.aggregate = State::Unavailable;
        let mut this = Self {
            path: path.into(),
            stored: Stored {
                snapshot: initial,
                events: VecDeque::new(),
            },
            replay_limit,
            subscriber_limit,
            subscribers: Vec::new(),
            poisoned: false,
        };
        // Exclusive reservation prevents treating an existing or lost journal as a new installation.
        let f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        f.sync_all()?;
        this.persist()?;
        Ok(this)
    }
    pub fn open(
        path: &Path,
        replay_limit: usize,
        subscriber_limit: usize,
    ) -> Result<Self, StatusError> {
        if subscriber_limit == 0 {
            return Err(StatusError::Invalid);
        }
        validate_parent(path)?;
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file()
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.mode() & 0o077 != 0
            || meta.len() > MAX_JOURNAL as u64
        {
            return Err(StatusError::Invalid);
        }
        let mut bytes = Vec::new();
        Read::by_ref(&mut file)
            .take((MAX_JOURNAL + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_JOURNAL {
            return Err(StatusError::Capacity);
        }
        let mut stored: Stored =
            serde_json::from_slice(&bytes).map_err(|_| StatusError::Invalid)?;
        // The retained suffix ends at the exact snapshot persisted in the same write.
        if stored
            .events
            .back()
            .is_some_and(|last| last.status != stored.snapshot)
        {
            return Err(StatusError::Invalid);
        }
        let mut expected = stored.snapshot.sequence;
        for event in stored.events.iter().rev() {
            if event.sequence != expected
                || event.sequence != event.status.sequence
                || event.registry_revision != event.status.registry_revision
            {
                return Err(StatusError::Invalid);
            }
            expected = expected.checked_sub(1).ok_or(StatusError::Invalid)?;
        }
        // Evidence is historical after a restart. Old events must not replay as current.
        stored.events.clear();
        stored.snapshot.aggregate = State::Unavailable;
        for repo in &mut stored.snapshot.repositories {
            repo.state = State::Unavailable;
        }
        Ok(Self {
            path: path.into(),
            stored,
            replay_limit,
            subscriber_limit,
            subscribers: Vec::new(),
            poisoned: false,
        })
    }
    pub fn snapshot(&self) -> StatusSnapshotV1 {
        self.stored.snapshot.clone()
    }
    pub fn publish(
        &mut self,
        mut snapshot: StatusSnapshotV1,
        repository_id: RepoId,
        operation_id: Option<OperationId>,
    ) -> Result<StatusEventV1, StatusError> {
        if self.poisoned {
            return Err(StatusError::Poisoned);
        }
        let sequence = self
            .stored
            .snapshot
            .sequence
            .checked_add(1)
            .ok_or(StatusError::Capacity)?;
        snapshot.sequence = sequence;
        let event = StatusEventV1 {
            sequence,
            registry_revision: snapshot.registry_revision,
            repository_id,
            operation_id,
            status: snapshot.clone(),
        };
        if serde_json::to_vec(&meshed_protocol::ServerFrameV1::Event(event.clone()))
            .map_err(|_| StatusError::Invalid)?
            .len()
            > MAX_FRAME_SIZE
            || serde_json::to_vec(&snapshot)
                .map_err(|_| StatusError::Invalid)?
                .len()
                > MAX_FRAME_SIZE
        {
            return Err(StatusError::Capacity);
        }
        let previous = std::mem::replace(&mut self.stored.snapshot, snapshot);
        self.stored.events.push_back(event.clone());
        while self.stored.events.len() > self.replay_limit
            || serde_json::to_vec(&self.stored)
                .map_err(|_| StatusError::Invalid)?
                .len()
                > MAX_JOURNAL
        {
            self.stored.events.pop_front();
        }
        if let Err(e) = self.persist() {
            self.stored.snapshot = previous;
            self.stored.events.clear();
            self.poisoned = true;
            self.subscribers.clear();
            return Err(e);
        }
        self.subscribers
            .retain(|subscriber| subscriber.try_send(event.clone()).is_ok());
        Ok(event)
    }
    pub fn subscribe(&mut self, after: u64) -> Result<Subscription, SubscribeError> {
        let latest = self.stored.snapshot.sequence;
        if after > latest {
            return Err(SubscribeError::InvalidCursor);
        }
        let earliest_cursor = self
            .stored
            .events
            .front()
            .map_or(latest, |e| e.sequence - 1);
        if self.poisoned || after < earliest_cursor {
            return Err(SubscribeError::ResyncRequired {
                oldest_sequence: earliest_cursor.saturating_add(1),
                latest_sequence: latest,
            });
        }
        let replay = self
            .stored
            .events
            .iter()
            .filter(|e| e.sequence > after)
            .cloned()
            .collect();
        let (sender, receiver) = mpsc::channel(self.subscriber_limit);
        self.subscribers.retain(|s| !s.is_closed());
        self.subscribers.push(sender);
        Ok(Subscription { replay, receiver })
    }
    fn persist(&mut self) -> Result<(), StatusError> {
        validate_parent(&self.path)?;
        let meta = fs::symlink_metadata(&self.path)?;
        if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
            return Err(StatusError::Invalid);
        }
        let bytes = serde_json::to_vec(&self.stored).map_err(|_| StatusError::Invalid)?;
        if bytes.len() > MAX_JOURNAL {
            return Err(StatusError::Capacity);
        }
        let parent = self.path.parent().ok_or(StatusError::Invalid)?;
        let temp = parent.join(format!(
            ".status-{}-{}",
            std::process::id(),
            self.stored.snapshot.sequence
        ));
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        let result = (|| -> Result<(), StatusError> {
            f.write_all(&bytes)?;
            f.sync_all()?;
            fs::rename(&temp, &self.path)?;
            File::open(parent)?.sync_all()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }
}

/// The latest result is distinct from historical verification. Freshness is supplied
/// only after the caller verifies the exact target and current final SHA.
pub fn classify_repository(
    repo: &RepositoryStatusV1,
    stale: bool,
    paused: bool,
    fresh: &[bool],
) -> State {
    let enabled: Vec<_> = repo
        .destinations
        .iter()
        .enumerate()
        .filter(|(_, d)| d.enabled)
        .collect();
    let success = enabled.iter().any(|(i, d)| {
        d.latest_result == DeliveryResultV1::Delivered && fresh.get(*i) == Some(&true)
    });
    let failure = enabled
        .iter()
        .any(|(_, d)| d.latest_result == DeliveryResultV1::Failed);
    if stale && !(success && failure) {
        return State::Unavailable;
    }
    if enabled
        .iter()
        .any(|(_, d)| d.latest_result == DeliveryResultV1::Blocked)
    {
        return State::Blocked;
    }
    if repo.phase != RepositoryPhaseV1::Idle {
        return State::Running;
    }
    if paused {
        return State::Paused;
    }
    if success && failure {
        return State::Partial;
    }
    if failure {
        return State::Unavailable;
    }
    if enabled
        .iter()
        .any(|(_, d)| d.latest_result == DeliveryResultV1::NotAttempted)
        || enabled.is_empty()
    {
        return State::Pending;
    }
    if enabled.iter().all(|(i, d)| {
        d.latest_result == DeliveryResultV1::Delivered && fresh.get(*i) == Some(&true)
    }) {
        State::Synchronized
    } else {
        State::Unavailable
    }
}

/// Copy historical verification only for the identical complete target binding.
pub fn retain_verification(
    previous: &DestinationStatusV1,
    current: &mut DestinationStatusV1,
    binding: &TargetBindingV1,
) {
    if &previous.binding == binding && &current.binding == binding {
        current
            .last_verified_at
            .clone_from(&previous.last_verified_at);
        current
            .last_verified_sha
            .clone_from(&previous.last_verified_sha);
    } else {
        current.last_verified_at = None;
        current.last_verified_sha = None;
    }
}

fn validate_parent(path: &Path) -> Result<(), StatusError> {
    let parent = path.parent().ok_or(StatusError::Invalid)?;
    let meta = fs::symlink_metadata(parent)?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err(StatusError::Invalid);
    }
    Ok(())
}

/// Bind evidence to all execution inputs, while allowing pause/resume to preserve it.
pub fn target_binding(
    repository: &crate::registry::Repository,
    target: &crate::registry::Target,
) -> TargetBindingV1 {
    use sha2::{Digest, Sha256};
    let mut inputs = repository.clone();
    inputs.paused = false;
    inputs.targets = vec![target.clone()];
    let bytes = serde_json::to_vec(&inputs).expect("repository serializes");
    TargetBindingV1 {
        fingerprint: Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    }
}

/// Preserve current observations only when the complete execution binding matches.
/// Startup deliberately discards current observations even when historical evidence matches.
pub fn reconcile_observations(
    previous: &StatusSnapshotV1,
    next: &mut StatusSnapshotV1,
    registry: &crate::registry::Registry,
    startup_stale: bool,
) {
    for repo in &mut next.repositories {
        let paused = if let Some(config) = registry.repositories.get(&repo.repository_id.0) {
            for destination in &mut repo.destinations {
                if let Some(target) = config
                    .targets
                    .iter()
                    .find(|t| t.id == destination.target_id.0)
                {
                    destination.binding = target_binding(config, target);
                }
            }
            config.paused
        } else if let Some(source) = registry.sources.get(&repo.repository_id.0) {
            source.paused
        } else {
            continue;
        };
        let old = previous.repositories.iter().find(|r| {
            r.repository_id == repo.repository_id && r.backup.is_some() == repo.backup.is_some()
        });
        let same_binding = old.is_some_and(|r| {
            r.destinations.len() == repo.destinations.len()
                && r.destinations
                    .iter()
                    .zip(&repo.destinations)
                    .all(|(a, b)| a.target_id == b.target_id && a.binding == b.binding)
        });
        let mut matched = false;
        for destination in &mut repo.destinations {
            if let Some(prior) = old.and_then(|r| {
                r.destinations.iter().find(|d| {
                    d.target_id == destination.target_id && d.binding == destination.binding
                })
            }) {
                matched = true;
                let binding = destination.binding.clone();
                retain_verification(prior, destination, &binding);
                if same_binding || startup_stale {
                    destination.latest_result = prior.latest_result.clone();
                    destination.reason.clone_from(&prior.reason);
                }
            }
        }
        if matched
            && let Some(local) = &mut repo.backup
            && let Some(prior) = old.and_then(|r| r.backup.as_ref())
        {
            let label = local.label.clone();
            local.clone_from(prior);
            local.label = label;
            if startup_stale || !same_binding {
                local.pending = !paused;
                repo.state = State::Unavailable;
            }
        }
        if !startup_stale && same_binding {
            let prior = old.expect("checked above");
            if repo.backup.is_none() || !paused {
                repo.phase = prior.phase.clone();
            }
            repo.state =
                if paused && repo.phase == RepositoryPhaseV1::Idle && prior.state != State::Blocked
                {
                    State::Paused
                } else if !paused && prior.state == State::Paused {
                    // A paused snapshot cannot distinguish current evidence from restart history.
                    State::Unavailable
                } else {
                    prior.state.clone()
                };
        } else if paused {
            repo.state = State::Paused;
        }
    }
    next.aggregate = aggregate(next.repositories.iter().map(|r| r.state.clone()));
}

/// Project a terminal writer observation without carrying forward a prior success.
pub fn project_completion(
    repo: &mut RepositoryStatusV1,
    config: &crate::registry::Repository,
    report: Option<(
        &meshed_core::targets::TargetOutcome,
        &[meshed_core::targets::TargetResult],
    )>,
    verified_at: Option<String>,
) {
    use meshed_core::targets::{Delivery, TargetOutcome};
    repo.phase = RepositoryPhaseV1::Idle;
    let mut fresh = vec![false; repo.destinations.len()];
    for (i, dest) in repo.destinations.iter_mut().enumerate() {
        let Some(target) = config.targets.iter().find(|t| t.id == dest.target_id.0) else {
            continue;
        };
        let binding = target_binding(config, target);
        if dest.binding != binding {
            dest.binding = binding;
            dest.last_verified_at = None;
            dest.last_verified_sha = None;
        }
        if !dest.enabled {
            continue;
        }
        let result =
            report.and_then(|(_, results)| results.iter().find(|r| r.id == dest.target_id.0));
        let (latest, reason) = match result {
            Some(r) if r.fetch_failed => (DeliveryResultV1::Failed, Some("fetch failed")),
            Some(r) => match &r.delivery {
                Delivery::Verified { sha } => {
                    dest.last_verified_sha = Some(sha.clone());
                    dest.last_verified_at.clone_from(&verified_at);
                    fresh[i] = true;
                    (DeliveryResultV1::Delivered, None)
                }
                Delivery::Failed { .. } => (DeliveryResultV1::Failed, Some("delivery failed")),
                Delivery::NotAttempted
                    if report.is_some_and(|(o, _)| matches!(o, TargetOutcome::Blocked { .. })) =>
                {
                    (DeliveryResultV1::Blocked, Some("reconciliation blocked"))
                }
                Delivery::NotAttempted => (DeliveryResultV1::NotAttempted, None),
            },
            None => (DeliveryResultV1::Blocked, Some("execution blocked")),
        };
        dest.latest_result = latest;
        dest.reason = reason.map(str::to_owned);
    }
    repo.state = if report.is_none()
        || report.is_some_and(|(o, _)| matches!(o, TargetOutcome::Blocked { .. }))
    {
        State::Blocked
    } else {
        classify_repository(repo, false, config.paused, &fresh)
    };
}

/// Only exact read-back evidence for the current binding, commit and tree can
/// establish success. Older receipts stay visible when a later attempt fails.
pub fn project_backup(
    reg: &crate::registry::Registry,
    source: &meshed_protocol::backup::Source,
    save: Option<&meshed_core::backup::history::Save>,
    attempts: &[crate::delivery::Attempt],
) -> meshed_protocol::RepositoryStatusV1 {
    project_backup_counts(
        reg,
        source,
        save,
        attempts,
        &[],
        save.map_or(0, |s| s.held.len()),
        |_| true,
    )
}

pub(crate) fn project_backup_counts(
    reg: &crate::registry::Registry,
    source: &meshed_protocol::backup::Source,
    save: Option<&meshed_core::backup::history::Save>,
    attempts: &[crate::delivery::Attempt],
    unreadable: &[meshed_protocol::TargetId],
    held: usize,
    is_running: impl Fn(&meshed_protocol::TargetId) -> bool,
) -> meshed_protocol::RepositoryStatusV1 {
    use crate::delivery::{Phase, fingerprint};
    use meshed_protocol::{
        DeliveryResultV1 as Result, RepoId, RepositoryPhaseV1, TargetBindingV1, backup::*,
    };
    let mut verified = 0;
    let mut phase = RepositoryPhaseV1::Idle;
    let mut blocked = false;
    let mut destinations = Vec::new();
    for b in reg
        .bindings
        .values()
        .filter(|b| b.source_id == source.source_id)
    {
        let profile = &reg.profiles[&b.profile_id.0];
        let fingerprint = fingerprint(profile, b);
        // The delivery receipt pins the remote. Retaining status across a
        // registry change also requires the same source and capture policy.
        use sha2::{Digest, Sha256};
        let identity = reg
            .sources
            .get(&source.source_id.0)
            .map(|r| (r.dev, r.ino, &r.common_dir));
        let status_inputs = (
            &fingerprint,
            &source.path,
            &source.mode,
            &source.exclusions,
            identity,
        );
        let status_pin =
            Sha256::digest(serde_json::to_vec(&status_inputs).expect("binding serializes"));
        let attempt = attempts.iter().find(|a| a.target == b.binding_id);
        let mismatch = attempt.is_some_and(|a| !a.same_destination(b));
        let attempt = attempt.filter(|a| !mismatch && a.fingerprint == fingerprint);
        // A crash can leave an in-flight record. Only a live worker counts
        // as activity. A push takes precedence over checking another copy.
        if !source.paused
            && is_running(&b.binding_id)
            && let Some(a) = attempt
        {
            match a.phase {
                Phase::Pushing => phase = RepositoryPhaseV1::Pushing,
                Phase::Checking if phase == RepositoryPhaseV1::Idle => {
                    phase = RepositoryPhaseV1::Verifying
                }
                _ => {}
            }
        }
        let last = attempt
            .and_then(|a| a.last.as_ref())
            .filter(|r| r.fingerprint == fingerprint);
        // A newer save supersedes a receipt, but it does not fix a failed
        // destination. Keep the last failure visible during its next check.
        let (latest_result, reason) = match attempt {
            _ if mismatch || unreadable.contains(&b.binding_id) => {
                blocked = true;
                (Result::Blocked, Some("review destination".into()))
            }
            Some(a) if a.phase == Phase::Failed || a.reason.is_some() => {
                blocked = true;
                let reason = match a.reason {
                    Some(BackupError::BranchMissing | BackupError::BranchRewritten) => {
                        "inspection required"
                    }
                    Some(
                        BackupError::SignInRequired
                        | BackupError::AccessDenied
                        | BackupError::Unauthorized,
                    ) => "sign in again",
                    Some(
                        BackupError::IdentityMismatch
                        | BackupError::Collision
                        | BackupError::Conflict
                        | BackupError::NotEmpty
                        | BackupError::Unverified,
                    ) => "review destination",
                    _ => "delivery failed",
                };
                (Result::Blocked, Some(reason.to_string()))
            }
            Some(a)
                if a.phase == Phase::Verified
                    && last.zip(save).is_some_and(|(r, s)| {
                        a.tip == s.commit && r.commit == s.commit && r.tree == s.tree
                    }) =>
            {
                verified += 1;
                (Result::Delivered, None)
            }
            _ => (Result::NotAttempted, None),
        };
        let last_verified_at = last.and_then(|r| {
            time::OffsetDateTime::from_unix_timestamp(r.verified_at.try_into().ok()?)
                .ok()?
                .format(&time::format_description::well_known::Rfc3339)
                .ok()
        });
        destinations.push(DestinationStatusV1 {
            target_id: b.binding_id.clone(),
            role: Some(b.role),
            label: Some(profile.label.clone()),
            enabled: true,
            latest_result,
            reason,
            last_verified_sha: last.map(|r| r.commit.clone()),
            last_verified_at,
            binding: TargetBindingV1 {
                fingerprint: status_pin.iter().map(|b| format!("{b:02x}")).collect(),
            },
        });
    }
    destinations.sort_by_key(|d| d.role != Some(Role::Primary));
    let state = if source.paused {
        State::Paused
    } else if verified > 0 && verified == destinations.len() && held == 0 {
        State::Synchronized
    } else if verified > 0 {
        State::Partial
    } else if blocked || held > 0 {
        State::Blocked
    } else {
        State::Pending
    };
    meshed_protocol::RepositoryStatusV1 {
        repository_id: RepoId(source.source_id.0.clone()),
        phase,
        state,
        destinations,
        backup: Some(BackupStatus {
            sync: (source.mode == SourceMode::Sync).then_some(SyncStatus::Idle),
            pending_save: None,
            label: source.label.clone(),
            commit: save.map(|s| s.commit.clone()),
            saved_at: save.map(|s| s.time),
            pending: save.is_none(),
            held,
            excluded: None,
            problem: None,
        }),
    }
}

#[cfg(test)]
mod projection_tests {
    use super::*;
    use crate::registry::{Registry, Repository, Target};
    use meshed_core::targets::{BlockReason, Delivery, TargetOutcome, TargetResult};
    use meshed_protocol::{RepoId, Revision, TargetId};
    use std::collections::BTreeMap;
    fn config() -> Repository {
        Repository {
            source: "/src".into(),
            common_dir: "/src/.git".into(),
            branch: "main".into(),
            groups: vec![],
            commit_message: "sync".into(),
            command_timeout_seconds: 30,
            ssh_auth_sock: None,
            paused: false,
            sync_mode: "legacy".into(),
            targets: vec![Target {
                id: "one".into(),
                url: "/remote".into(),
                enabled: true,
                target_ref: "refs/heads/main".into(),
                checkpoint_namespace: "refs/checkpoints".into(),
            }],
        }
    }
    fn snapshot(c: &Repository) -> StatusSnapshotV1 {
        StatusSnapshotV1 {
            sequence: 0,
            registry_revision: Revision(1),
            aggregate: State::Unavailable,
            paused: c.paused,
            current_operation: None,
            repositories: vec![RepositoryStatusV1 {
                backup: None,
                repository_id: RepoId("repo".into()),
                phase: RepositoryPhaseV1::Idle,
                state: State::Unavailable,
                destinations: c
                    .targets
                    .iter()
                    .map(|t| DestinationStatusV1 {
                        role: None,
                        label: None,
                        target_id: TargetId(t.id.clone()),
                        enabled: t.enabled,
                        latest_result: DeliveryResultV1::NotAttempted,
                        reason: None,
                        last_verified_at: None,
                        last_verified_sha: None,
                        binding: target_binding(c, t),
                    })
                    .collect(),
            }],
        }
    }
    fn registry(c: Repository) -> Registry {
        Registry {
            revision: 1,
            repositories: BTreeMap::from([("repo".into(), c)]),
            ..Default::default()
        }
    }
    #[test]
    fn reconciliation_preserves_current_outcome_and_invalidates_changed_inputs() {
        let c = config();
        let mut old = snapshot(&c);
        old.repositories[0].state = State::Partial;
        old.repositories[0].destinations[0].latest_result = DeliveryResultV1::Failed;
        old.repositories[0].destinations[0].last_verified_at = Some("earlier".into());
        let mut next = snapshot(&c);
        reconcile_observations(&old, &mut next, &registry(c.clone()), false);
        assert_eq!(next.repositories[0].state, State::Partial);
        assert_eq!(
            next.repositories[0].destinations[0].latest_result,
            DeliveryResultV1::Failed
        );
        let mut paused = c.clone();
        paused.paused = true;
        let mut next = snapshot(&paused);
        reconcile_observations(&old, &mut next, &registry(paused), false);
        assert_eq!(next.repositories[0].state, State::Paused);
        let mut changes = vec![];
        let mut changed = c.clone();
        changed.source = "/new".into();
        changes.push(changed);
        let mut changed = c.clone();
        changed.common_dir = "/new/.git".into();
        changes.push(changed);
        let mut changed = c.clone();
        changed.branch = "other".into();
        changes.push(changed);
        let mut changed = c.clone();
        changed.command_timeout_seconds += 1;
        changes.push(changed);
        for changed in changes {
            let mut next = snapshot(&changed);
            reconcile_observations(&old, &mut next, &registry(changed), false);
            assert_eq!(next.repositories[0].state, State::Unavailable);
            assert_eq!(next.repositories[0].destinations[0].last_verified_at, None);
        }
        let mut startup = snapshot(&c);
        reconcile_observations(&old, &mut startup, &registry(c), true);
        assert_eq!(startup.repositories[0].state, State::Unavailable);
        assert_eq!(
            startup.repositories[0].destinations[0].latest_result,
            DeliveryResultV1::Failed
        );
    }
    #[test]
    fn restarting_paused_then_resuming_never_promotes_historical_partial() {
        let mut c = config();
        c.targets.push(Target {
            id: "two".into(),
            ..c.targets[0].clone()
        });
        let mut old = snapshot(&c);
        old.repositories[0].state = State::Partial;
        old.repositories[0].destinations[0].latest_result = DeliveryResultV1::Delivered;
        old.repositories[0].destinations[0].last_verified_at = Some("earlier".into());
        old.repositories[0].destinations[1].latest_result = DeliveryResultV1::Failed;
        old.repositories[0].destinations[1].reason = Some("delivery failed".into());
        c.paused = true;
        let mut paused = snapshot(&c);
        reconcile_observations(&old, &mut paused, &registry(c.clone()), true);
        assert_eq!(paused.repositories[0].state, State::Paused);
        c.paused = false;
        let mut resumed = snapshot(&c);
        reconcile_observations(&paused, &mut resumed, &registry(c), false);
        assert_eq!(resumed.repositories[0].state, State::Unavailable);
        assert_eq!(
            resumed.repositories[0].destinations[0].latest_result,
            DeliveryResultV1::Delivered
        );
        assert_eq!(
            resumed.repositories[0].destinations[0]
                .last_verified_at
                .as_deref(),
            Some("earlier")
        );
        assert_eq!(
            resumed.repositories[0].destinations[1].latest_result,
            DeliveryResultV1::Failed
        );
    }
    #[test]
    fn sibling_edits_and_reordering_preserve_only_matching_history() {
        let mut c = config();
        c.targets.push(Target {
            id: "two".into(),
            ..c.targets[0].clone()
        });
        let mut old = snapshot(&c);
        old.repositories[0].state = State::Partial;
        for dest in &mut old.repositories[0].destinations {
            dest.latest_result = DeliveryResultV1::Delivered;
            dest.last_verified_at = Some("earlier".into());
            dest.last_verified_sha = Some("sha".into());
        }
        let mut changed = c.clone();
        changed.targets[1].url = "/new-remote".into();
        let mut next = snapshot(&changed);
        reconcile_observations(&old, &mut next, &registry(changed), false);
        assert_eq!(next.repositories[0].state, State::Unavailable);
        assert_eq!(
            next.repositories[0].destinations[0]
                .last_verified_at
                .as_deref(),
            Some("earlier")
        );
        assert_eq!(
            next.repositories[0].destinations[0]
                .last_verified_sha
                .as_deref(),
            Some("sha")
        );
        assert_eq!(
            next.repositories[0].destinations[0].latest_result,
            DeliveryResultV1::NotAttempted
        );
        assert_eq!(next.repositories[0].destinations[1].last_verified_at, None);
        c.targets.reverse();
        let mut reordered = snapshot(&c);
        reconcile_observations(&old, &mut reordered, &registry(c), false);
        assert_eq!(reordered.repositories[0].state, State::Unavailable);
        assert!(
            reordered.repositories[0]
                .destinations
                .iter()
                .all(|d| d.last_verified_at.as_deref() == Some("earlier"))
        );
    }
    #[test]
    fn completion_replaces_success_on_failure_or_barrier() {
        let c = config();
        let mut repo = snapshot(&c).repositories.remove(0);
        repo.destinations[0].latest_result = DeliveryResultV1::Delivered;
        repo.destinations[0].last_verified_at = Some("earlier".into());
        let result = TargetResult {
            id: "one".into(),
            fetched: None,
            fetch_failed: true,
            integrated: false,
            delivery: Delivery::NotAttempted,
        };
        project_completion(
            &mut repo,
            &c,
            Some((
                &TargetOutcome::Blocked {
                    reason: BlockReason::FetchFailed,
                },
                &[result],
            )),
            None,
        );
        assert_eq!(repo.state, State::Blocked);
        assert_eq!(repo.destinations[0].latest_result, DeliveryResultV1::Failed);
        assert_eq!(repo.destinations[0].reason.as_deref(), Some("fetch failed"));
        assert_eq!(
            repo.destinations[0].last_verified_at.as_deref(),
            Some("earlier")
        );
        project_completion(&mut repo, &c, None, None);
        assert_eq!(
            repo.destinations[0].latest_result,
            DeliveryResultV1::Blocked
        );
        let barrier = TargetResult {
            id: "one".into(),
            fetched: None,
            fetch_failed: false,
            integrated: false,
            delivery: Delivery::NotAttempted,
        };
        project_completion(
            &mut repo,
            &c,
            Some((
                &TargetOutcome::Blocked {
                    reason: BlockReason::ReconciliationFailed,
                },
                &[barrier],
            )),
            None,
        );
        assert_eq!(
            repo.destinations[0].latest_result,
            DeliveryResultV1::Blocked
        );
    }
}
