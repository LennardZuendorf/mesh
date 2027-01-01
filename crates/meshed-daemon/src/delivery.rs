//! Bidirectional cycles hold runner, source and per-binding permits. The #41
//! compatibility path retains only its binding permit during remote waits.
mod sync;
use crate::{
    activation::{BindingPermit, BindingPermits},
    backup::{read_record, write_record},
    ownership::{Ownership, SourcePermit},
    provider::{Provider, Transfer},
    provision::{Provisioner, record_path},
    registry::RegistryStore,
};
use meshed_core::{
    LockGuard,
    backup::{
        history::{History, Save},
        transport::{ExpectedRef, Transport, TransportError, TransportTarget},
    },
};
use meshed_protocol::{
    RootId, TargetId,
    backup::{BackupError, Binding, Profile},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
pub use sync::Inputs;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Checking,
    Pushing,
    Verified,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub source: RootId,
    pub target: TargetId,
    pub fingerprint: String,
    pub device_ref: String,
    pub commit: String,
    pub tree: String,
    pub verified_at: u64,
    pub remote_id: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attempt {
    pub source: RootId,
    pub target: TargetId,
    pub fingerprint: String,
    pub tip: String,
    pub phase: Phase,
    pub reason: Option<BackupError>,
    pub last: Option<Receipt>,
    pub retry_at: Option<u64>,
    pub failures: u32,
    /// Retained across cancellation, ambiguous push failure or lost read-back.
    pub in_flight: Option<String>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn fingerprint(p: &Profile, b: &Binding) -> String {
    let bytes = serde_json::to_vec(&(p, b))
        .expect("profile and binding contain only JSON-compatible fields");
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn read_attempt(state: &Path, id: &TargetId) -> Result<Option<Attempt>, BackupError> {
    Ok(sync::Journal::read(state, id)?.map(|record| record.attempt))
}

impl Attempt {
    pub(crate) fn same_destination(&self, b: &Binding) -> bool {
        self.source == b.source_id
            && self.target == b.binding_id
            && self.last.as_ref().is_none_or(|r| {
                r.source == b.source_id
                    && r.target == b.binding_id
                    && r.device_ref == b.device_ref
                    && (b.remote_id.is_none() || r.remote_id == b.remote_id)
            })
    }

    pub fn due(&self, p: &Profile, b: &Binding, save: &Save, now: u64) -> bool {
        if !self.same_destination(b) {
            return false;
        }
        if self.fingerprint != fingerprint(p, b) {
            return true;
        }
        match self.phase {
            Phase::Failed => self.retry_at.is_some_and(|next| now >= next),
            Phase::Checking | Phase::Pushing => true,
            Phase::Verified => {
                self.tip != save.commit
                    || self.last.as_ref().is_none_or(|r| {
                        r.fingerprint != self.fingerprint
                            || r.commit != save.commit
                            || r.tree != save.tree
                    })
            }
        }
    }

    fn fail(&mut self, reason: BackupError) {
        self.phase = Phase::Failed;
        self.reason = Some(reason);
        self.failures = self.failures.saturating_add(1);
        // A credential can be restored outside Mesh. Recheck the same pinned
        // account and access policy on the normal backoff, even after restart.
        self.retry_at = matches!(
            reason,
            BackupError::Unavailable
                | BackupError::Io
                | BackupError::SignInRequired
                | BackupError::AccessDenied
        )
        .then(|| {
            let delay = (5u64 << (self.failures - 1).min(8)).min(900);
            now().saturating_add(delay)
        });
    }

    fn verified(&mut self, b: &Binding, save: &Save, remote_id: Option<u64>) -> Receipt {
        let receipt = Receipt {
            source: b.source_id.clone(),
            target: b.binding_id.clone(),
            fingerprint: self.fingerprint.clone(),
            device_ref: b.device_ref.clone(),
            commit: save.commit.clone(),
            tree: save.tree.clone(),
            verified_at: now(),
            remote_id,
        };
        self.phase = Phase::Verified;
        self.reason = None;
        self.in_flight = None;
        self.failures = 0;
        self.retry_at = None;
        self.last = Some(receipt.clone());
        receipt
    }
}

#[derive(Clone)]
pub struct Delivery {
    owner: Ownership,
    provider: Provider,
    permits: BindingPermits,
}

fn reason(e: TransportError) -> BackupError {
    match e {
        TransportError::Denied => BackupError::AccessDenied,
        TransportError::HistoryCapacity => BackupError::Capacity,
        TransportError::Unavailable => BackupError::Unavailable,
        TransportError::Invalid => BackupError::Unverified,
        TransportError::Changed => BackupError::IdentityMismatch,
    }
}

impl Delivery {
    pub fn new(owner: Ownership, provider: Provider, permits: BindingPermits) -> Self {
        Self {
            owner,
            provider,
            permits,
        }
    }

    fn history_path(&self, b: &Binding) -> PathBuf {
        self.owner.state.join(format!("history-{}", b.source_id.0))
    }

    fn active(
        &self,
        runner: &LockGuard,
        id: &TargetId,
    ) -> Result<(Profile, Binding, SourcePermit, u64), BackupError> {
        let reg = RegistryStore::new(self.owner.registry.clone())
            .load()
            .map_err(|_| BackupError::Io)?;
        self.owner
            .verify(runner, reg.source_claims())
            .map_err(|_| BackupError::Conflict)?;
        let b = reg.bindings.get(&id.0).ok_or(BackupError::Stale)?;
        let p = reg
            .profiles
            .get(&b.profile_id.0)
            .ok_or(BackupError::Stale)?;
        let source = reg
            .sources
            .get(&b.source_id.0)
            .filter(|s| !s.paused && s.mode == meshed_protocol::backup::SourceMode::Backup)
            .ok_or(BackupError::Stale)?;
        let permit = self
            .owner
            .admit(runner, &source.claim())
            .map_err(|_| BackupError::Conflict)?;
        Ok((p.clone(), b.clone(), permit, reg.revision))
    }

    async fn start(
        &self,
        id: &TargetId,
        save: &Save,
    ) -> Result<(Profile, Binding, Attempt, BindingPermit, u64), BackupError> {
        let runner = self.owner.runner().await?;
        let (p, b, source, source_revision) = self.active(&runner, id)?;
        let permit = self.permits.try_acquire(id)?.ok_or(BackupError::Conflict)?;
        let history = History::new(self.history_path(&b));
        if history
            .tip()
            .await
            .map_err(|_| BackupError::Unverified)?
            .as_ref()
            != Some(&save.commit)
            || history
                .version(&save.commit)
                .await
                .map_err(|_| BackupError::Unverified)?
                .0
                != save.tree
        {
            return Err(BackupError::Stale);
        }
        source.recheck().map_err(|_| BackupError::Conflict)?;
        if !runner.owns_path(&self.owner.state.join("runner.lock")) {
            return Err(BackupError::Conflict);
        }
        let digest = fingerprint(&p, &b);
        let mut row = read_attempt(&self.owner.state, id)?.unwrap_or_else(|| Attempt {
            source: b.source_id.clone(),
            target: id.clone(),
            fingerprint: digest.clone(),
            tip: save.commit.clone(),
            phase: Phase::Checking,
            reason: None,
            last: None,
            retry_at: None,
            failures: 0,
            in_flight: None,
        });
        if !row.same_destination(&b) {
            return Err(BackupError::IdentityMismatch);
        }
        if row.fingerprint != digest {
            row.failures = 0;
            row.reason = None;
        }
        row.fingerprint = digest;
        row.tip = save.commit.clone();
        row.phase = Phase::Checking;
        row.retry_at = None;
        write_record(&record_path(&self.owner.state, "attempt", id)?, &row)?;
        Ok((p, b, row, permit, source_revision))
    }

    async fn publish(&self, row: &Attempt, source_revision: u64) -> Result<(), BackupError> {
        let runner = self.owner.runner().await?;
        let (p, b, _source, revision) = self.active(&runner, &row.target)?;
        if revision != source_revision || fingerprint(&p, &b) != row.fingerprint {
            return Err(BackupError::Stale);
        }
        write_record(
            &record_path(&self.owner.state, "attempt", &row.target)?,
            row,
        )
    }

    pub async fn attempt(&self, id: &TargetId, save: &Save) -> Result<Receipt, BackupError> {
        let (p, b, mut row, permit, source_revision) = self.start(id, save).await?;
        let result = self
            .transfer(&p, &b, &permit, save, &mut row, source_revision)
            .await;
        if let Err(e) = &result {
            row.fail(*e);
        }
        self.publish(&row, source_revision).await?;
        result
    }

    async fn transfer(
        &self,
        p: &Profile,
        b: &Binding,
        permit: &BindingPermit,
        save: &Save,
        row: &mut Attempt,
        source_revision: u64,
    ) -> Result<Receipt, BackupError> {
        let ready = Provisioner::new(&self.owner.state, self.provider.clone())
            .ensure(p, b, permit, source_revision)
            .await?;
        let remote_id = ready.remote_id;
        if row
            .last
            .as_ref()
            .is_some_and(|last| last.remote_id != remote_id)
        {
            return Err(BackupError::IdentityMismatch);
        }
        let t = ready.into_transport();
        let history = History::new(self.history_path(b));
        let transfer = Transfer::publication(&self.owner.state, &history, &save.commit).await?;
        let transport = &transfer.transport;
        let current = transport.read_device(&t).await.map_err(reason)?;
        let last = row.last.as_ref().map(|r| &r.commit);
        let pending = row.in_flight.as_ref();
        if current.as_ref() != last && !(current.is_some() && current.as_ref() == pending) {
            return Err(BackupError::Conflict);
        }
        if current.as_ref() == Some(&save.commit) {
            return Ok(row.verified(b, save, remote_id));
        }
        if let Some(older) = current.as_ref().filter(|v| Some(*v) == pending) {
            // Recover a previous lost acknowledgment, even when a newer save
            // already exists. This becomes the permitted parent on restart.
            let (tree, time) = History::new(self.history_path(b))
                .version(older)
                .await
                .map_err(|_| BackupError::Unverified)?;
            let previous = Save {
                commit: older.clone(),
                tree,
                time,
                changed: false,
                held: Default::default(),
            };
            row.verified(b, &previous, remote_id);
        }
        if current.is_none() {
            if row.in_flight.is_some() {
                return Err(BackupError::Conflict);
            }
            self.provider
                .check_empty(p, &b.location, &b.device_ref, source_revision)
                .await?;
        }
        row.phase = Phase::Pushing;
        row.in_flight = Some(save.commit.clone());
        self.publish(row, source_revision).await?;
        let expected = current
            .as_deref()
            .map_or(ExpectedRef::Create, ExpectedRef::At);
        push_and_verify(transport, &t, &save.commit, expected).await?;
        Ok(row.verified(b, save, remote_id))
    }
}

/// Read back independently even when the response was lost. A rejected
/// guard cannot be turned into positive evidence by a racing writer.
async fn push_and_verify(
    transport: &Transport,
    target: &TransportTarget,
    commit: &str,
    expected: ExpectedRef<'_>,
) -> Result<(), BackupError> {
    let pushed = transport.push_exact(target, commit, expected).await;
    if matches!(
        pushed,
        Err(TransportError::Changed | TransportError::Invalid)
    ) {
        return Err(BackupError::Conflict);
    }
    let after = transport.read_device(target).await.map_err(reason)?;

    let prior = match expected {
        ExpectedRef::Create => None,
        ExpectedRef::At(oid) => Some(oid),
    };
    use meshed_core::source::{Readback, readback};
    match readback(commit, prior, after.as_deref()) {
        Readback::Verified => Ok(()),
        Readback::Unchanged => Err(pushed.err().map(reason).unwrap_or(BackupError::Unavailable)),
        Readback::Diverged => Err(BackupError::Conflict),
    }
}
