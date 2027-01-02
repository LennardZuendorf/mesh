//! Ordered remote inspection and publication for explicitly enrolled sources.
//! A binding permit spans the whole cycle. Runner and source leases belong to
//! the coordinator and are checked again after remote waits.
use super::*;
use crate::{
    enrollment::policy,
    provision::{ReadyTarget, transport_target},
    registry::Registry,
};

use meshed_core::backup::scan::{Inventory, ScanPolicy, scan};
use meshed_protocol::backup::SourceMode;
use std::{
    os::unix::fs::MetadataExt,
    sync::atomic::{AtomicBool, Ordering},
};

type Result<T> = std::result::Result<T, BackupError>;

// An unrelated history needs inspection, while a failed Git process
// must retain its transport error and leave the prior observation intact.
fn ancestry_error(error: TransportError) -> BackupError {
    match error {
        TransportError::Invalid => BackupError::BranchRewritten,
        other => reason(other),
    }
}

/// Advance the last accepted input independently of successful delivery.
/// The two advance atomically on verification. Old #41 records decode with
/// no observation and never confer permission to adopt foreign commits.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Observation {
    sequence: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    repair_sequence: Option<u64>,
    location: String,
    remote_id: Option<u64>,
    local: Option<(u64, u64)>,
    branch: String,
    fingerprint: String,
    trusted: Option<String>,
    unreviewed: Option<String>,
    creation_spent: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Journal {
    #[serde(flatten)]
    pub(super) attempt: Attempt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    observation: Option<Observation>,
    #[serde(
        default,
        alias = "fetch_failed",
        skip_serializing_if = "Option::is_none"
    )]
    fetch_error: Option<FetchFailure>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
enum FetchFailure {
    Current {
        fingerprint: String,
        reason: BackupError,
    },
    // Earlier journals already recorded this failure in the attempt.
    Legacy(bool),
}

impl Journal {
    fn branch_blocked(&self) -> bool {
        matches!(
            self.fetch_error,
            Some(FetchFailure::Current {
                reason: BackupError::BranchMissing | BackupError::BranchRewritten,
                ..
            })
        )
    }

    fn new(p: &Profile, b: &Binding) -> Self {
        Self {
            attempt: Attempt {
                source: b.source_id.clone(),
                target: b.binding_id.clone(),
                fingerprint: fingerprint(p, b),
                tip: String::new(),
                phase: Phase::Checking,
                reason: None,
                last: None,
                retry_at: None,
                failures: 0,
                in_flight: None,
            },
            observation: None,
            fetch_error: None,
        }
    }

    // Expose the latest inspection failure in status without overwriting
    // the publication, its retry deadline or its last verified receipt.
    pub(super) fn read(state: &Path, id: &TargetId) -> Result<Option<Self>> {
        let mut record = Self::load(state, id)?;
        if let Some(record) = &mut record
            && let Some(FetchFailure::Current {
                fingerprint,
                reason,
            }) = &record.fetch_error
        {
            record.attempt.phase = Phase::Failed;
            record.attempt.fingerprint.clone_from(fingerprint);
            record.attempt.reason = Some(*reason);
        }
        Ok(record)
    }

    fn load(state: &Path, id: &TargetId) -> Result<Option<Self>> {
        let record = read_record::<Self>(&record_path(state, "attempt", id)?)?;
        if let Some(record) = &record {
            let a = &record.attempt;
            if &a.target != id
                || a.last
                    .as_ref()
                    .is_some_and(|r| r.source != a.source || &r.target != id)
            {
                return Err(BackupError::Unverified);
            }
        }
        Ok(record)
    }
}

struct Input {
    binding: Binding,
    profile: Profile,
    permit: BindingPermit,
    tip: Option<String>,
    journal: Journal,
    reapprove_creation: bool,
}

pub struct Inputs {
    state: PathBuf,
    registry: Registry,
    source: RootId,
    rows: Vec<Input>,
    tips: Vec<String>,
    approved: AtomicBool,
}

impl Inputs {
    pub fn tips(&self) -> &[String] {
        &self.tips
    }
    /// The identity stays fixed across ordinary remote advances. A new
    /// location, ref or authorization is a different recovery input.
    pub fn binding_pins(&self) -> Vec<(String, Option<String>)> {
        self.rows
            .iter()
            .map(|row| {
                let o = row.observation();
                let bytes = serde_json::to_vec(&(
                    &row.binding.binding_id,
                    &o.fingerprint,
                    o.remote_id,
                    o.local,
                    &o.location,
                    &o.branch,
                ))
                .expect("binding");
                (
                    Sha256::digest(bytes)
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect(),
                    row.tip.clone(),
                )
            })
            .collect()
    }
    pub fn observations(&self) -> Vec<(TargetId, Option<String>, bool)> {
        self.rows
            .iter()
            .map(|row| {
                (
                    row.binding.binding_id.clone(),
                    row.tip.clone(),
                    row.reapprove_creation,
                )
            })
            .collect()
    }
    pub fn creation_review(&self) -> bool {
        self.rows.iter().any(|r| r.reapprove_creation)
    }
    pub fn unapproved(&self) -> bool {
        !self.approved.load(Ordering::Acquire)
            && (self.creation_review()
                || self
                    .rows
                    .iter()
                    .any(|r| r.observation().unreviewed.is_some()))
    }

    /// The caller checks the working-tree preview and this ordered digest
    /// under the same source lease before authorizing private inputs.
    pub fn digest(&self) -> String {
        let mut h = Sha256::new();
        h.update(serde_json::to_vec(&(&self.source, self.registry.revision)).expect("source"));
        for row in &self.rows {
            let o = row.observation();
            // The same commit can reappear after a deletion or rewind.
            // Never replay a decision from before that interruption.
            if let Some(sequence) = o.repair_sequence {
                h.update(sequence.to_le_bytes());
            }
            h.update(
                serde_json::to_vec(&(
                    &row.binding.binding_id,
                    &o.fingerprint,
                    o.remote_id,
                    o.local,
                    &row.tip,
                    row.reapprove_creation,
                    &row.journal.attempt.in_flight,
                ))
                .expect("binding"),
            );
        }
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    /// A fresh creation approval stays scoped to this in-memory plan,
    /// while positive remote ancestry must survive interruption.
    pub fn approve(&self) -> Result<()> {
        for row in &self.rows {
            row.check(&self.state)?;
            if row.observation().unreviewed.is_some() {
                let mut next = row.journal.clone();
                let o = next.observation.as_mut().ok_or(BackupError::Unverified)?;
                o.trusted = o.unreviewed.take();
                write_record(
                    &record_path(&self.state, "attempt", &row.binding.binding_id)?,
                    &next,
                )?;
            }
        }
        self.approved.store(true, Ordering::Release);
        Ok(())
    }
}

impl Input {
    fn observation(&self) -> &Observation {
        self.journal
            .observation
            .as_ref()
            .expect("checked observation")
    }
    fn check(&self, state: &Path) -> Result<()> {
        if Journal::load(state, &self.binding.binding_id)?.as_ref() != Some(&self.journal) {
            return Err(BackupError::Stale);
        }
        Ok(())
    }
    fn store(&self, state: &Path) -> Result<()> {
        write_record(
            &record_path(state, "attempt", &self.binding.binding_id)?,
            &self.journal,
        )
    }
}

fn current_inventory(
    history: &History,
    permit: &SourcePermit,
    registry: &Registry,
    source: &RootId,
) -> Result<(Inventory, ScanPolicy)> {
    permit.recheck().map_err(|_| BackupError::Conflict)?;
    let source = registry.sources.get(&source.0).ok_or(BackupError::Stale)?;
    let mut rules = policy(registry, source)?;
    let mut inventory = scan(&permit.root, &rules).map_err(|_| BackupError::UnsafePath)?;
    if history
        .retain_exclusions(&inventory, &mut rules)
        .map_err(|_| BackupError::Unverified)?
    {
        inventory = scan(&permit.root, &rules).map_err(|_| BackupError::UnsafePath)?;
    }
    Ok((inventory, rules))
}

/// Dispatch only a reviewed commit whose worktree, held entries, index and
/// policy still match. Check reachable history even when the tip tree is clean.
async fn check_evidence(
    history: &History,
    permit: &SourcePermit,
    registry: &Registry,
    source: &RootId,
    expected: &str,
    outgoing: Option<&str>,
) -> Result<()> {
    if let Some(commit) = outgoing {
        let (inventory, rules) = current_inventory(history, permit, registry, source)?;
        history
            .validate_input(commit, &inventory, &rules)
            .await
            .map_err(|_| BackupError::Unverified)?;
    }
    let (inventory, rules) = current_inventory(history, permit, registry, source)?;
    if history
        .sync_evidence(&inventory, &rules)
        .await
        .map_err(|_| BackupError::Stale)?
        != expected
    {
        return Err(BackupError::Stale);
    }
    inventory
        .recheck(&permit.root)
        .map_err(|_| BackupError::Stale)
}

impl Delivery {
    fn sync_registry(
        &self,
        runner: &LockGuard,
        permit: &SourcePermit,
        source: &RootId,
    ) -> Result<Registry> {
        if !runner.owns_path(&self.owner.state.join("runner.lock")) {
            return Err(BackupError::Conflict);
        }
        let reg = RegistryStore::new(self.owner.registry.clone())
            .load()
            .map_err(|_| BackupError::Io)?;
        self.owner
            .verify(runner, reg.source_claims())
            .map_err(|_| BackupError::Conflict)?;
        permit.recheck().map_err(|_| BackupError::Conflict)?;
        let record = reg.sources.get(&source.0).ok_or(BackupError::Stale)?;
        let m = permit.root.metadata().map_err(|_| BackupError::Io)?;
        if record.paused
            || record.mode != SourceMode::Sync
            || (record.dev, record.ino) != (m.dev(), m.ino())
        {
            return Err(BackupError::Unauthorized);
        }
        Ok(reg)
    }

    async fn prepare_destination(
        &self,
        p: &Profile,
        b: &Binding,
        permit: &BindingPermit,
        transport: &Transport,
        source_revision: u64,
    ) -> Result<ReadyTarget> {
        let provision = Provisioner::new(&self.owner.state, self.provider.clone());
        match provision.ensure(p, b, permit, source_revision).await {
            Err(BackupError::NotEmpty) => {
                // Read an existing repository only after checking provisioning
                // identity and access. A first populated tip still requires
                // review before any local integration or publication.
                let t = transport_target(&self.provider, p, b, Some(source_revision))?;
                let tip = transport
                    .read_device(&t)
                    .await
                    .map_err(reason)?
                    .ok_or(BackupError::Conflict)?;
                provision
                    .ensure_existing(p, b, permit, &tip, source_revision)
                    .await
            }
            other => other,
        }
    }

    pub async fn fetch_inputs(
        &self,
        runner: &LockGuard,
        permit: &SourcePermit,
        source: &RootId,
        targets: &[TargetId],
    ) -> Result<Inputs> {
        let reg = self.sync_registry(runner, permit, source)?;
        let reviewed = reviewed_source(&reg, source)?;
        let authorized = reviewed
            .sync_targets()
            .map_err(|_| BackupError::Unauthorized)?;
        if targets
            .iter()
            .map(|id| &id.0)
            .ne(authorized.iter().map(|id| &id.0))
        {
            return Err(BackupError::Invalid);
        }
        let path = self.owner.state.join(format!("history-{}", source.0));
        let history = History::new(&path);
        let base = history.tip().await.map_err(|_| BackupError::Unverified)?;
        let device = Transport::new(&path);
        let incoming = Transfer::new(&self.owner.state).await?;
        current_inventory(&history, permit, &reg, source)?;
        let mut pending = Vec::new();
        for id in targets {
            let b = &reg.bindings[&id.0];
            let p = &reg.profiles[&b.profile_id.0];
            let lease = self.permits.try_acquire(id)?.ok_or(BackupError::Conflict)?;
            let prior = Journal::load(&self.owner.state, id)?;
            if prior
                .as_ref()
                .is_some_and(|entry| !entry.attempt.same_destination(b))
            {
                return Err(BackupError::IdentityMismatch);
            }
            let mut row = Input {
                binding: b.clone(),
                profile: p.clone(),
                permit: lease,
                tip: None,
                reapprove_creation: false,
                journal: prior.clone().unwrap_or_else(|| Journal::new(p, b)),
            };
            let result = self
                .inspect_input(&mut row, &history, &incoming, reg.revision)
                .await;
            if self.sync_registry(runner, permit, source)? != reg {
                return Err(BackupError::Stale);
            }
            pending.push((row, prior, result));
        }
        // Keep the entire batch provisional until after the last remote wait.
        // Each valid observation is durable even if a sibling is offline. No
        // failed candidate is allowed to replace a trusted tip or receipt.
        let (inventory, rules) = current_inventory(&history, permit, &reg, source)?;
        let mut validated = std::collections::BTreeMap::new();
        if let Some(tip) = &base {
            let result = history
                .validate_input(tip, &inventory, &rules)
                .await
                .map_err(|_| BackupError::Unverified);
            validated.insert(tip.clone(), result);
            // Do not expose a local-only commit to fetch negotiation. From
            // this point the incoming area is used for local checks only.
            if pending
                .iter()
                .any(|(row, _, r)| r.is_ok() && row.tip.is_some())
            {
                history
                    .copy_commit_to(tip, &incoming.history)
                    .await
                    .map_err(|_| BackupError::Unverified)?;
            }
        }
        let mut tips = Vec::new();
        for (row, _, result) in &mut pending {
            if result.is_err() {
                continue;
            }
            if let Some(tip) = &row.tip {
                if row
                    .journal
                    .observation
                    .as_ref()
                    .is_some_and(|o| o.trusted.is_none())
                    && let Some(attempt) = &row.journal.attempt.in_flight
                {
                    history
                        .copy_commit_to(attempt, &incoming.history)
                        .await
                        .map_err(|_| BackupError::Unverified)?;
                    if let Err(e) = incoming.transport.require_related(attempt, tip).await {
                        *result = Err(ancestry_error(e));
                        continue;
                    }
                }
                if let Some(first) = base.as_ref().or_else(|| tips.first())
                    && let Err(e) = incoming.transport.require_related(first, tip).await
                {
                    *result = Err(ancestry_error(e));
                    continue;
                }
                let check = match validated.get(tip) {
                    Some(result) => *result,
                    None => {
                        let checked = incoming
                            .history
                            .validate_input_with_history(tip, &inventory, &rules, &history)
                            .await
                            .map_err(|_| BackupError::Unverified);
                        validated.insert(tip.clone(), checked);
                        checked
                    }
                };
                *result = check;
                if result.is_ok() {
                    tips.push(tip.clone());
                }
            }
        }
        inventory
            .recheck(&permit.root)
            .map_err(|_| BackupError::Stale)?;
        if history.tip().await.map_err(|_| BackupError::Unverified)? != base {
            return Err(BackupError::Stale);
        }
        let latest = self.sync_registry(runner, permit, source)?;
        if latest != reg
            || !reviewed.matches_review(
                &reviewed_source(&latest, source)?,
                pending
                    .iter()
                    .map(|(row, _, _)| row.binding.binding_id.0.as_str()),
            )
        {
            return Err(BackupError::Stale);
        }
        let mut rows = Vec::new();
        let mut failure = base
            .as_ref()
            .and_then(|tip| validated.get(tip))
            .and_then(|result| result.err());
        for (mut row, prior, mut result) in pending {
            if Journal::load(&self.owner.state, &row.binding.binding_id)? != prior {
                return Err(BackupError::Stale);
            }
            if result.is_ok()
                && let Some(tip) = &row.tip
            {
                // Import only the validated graph. The private pin permits
                // review, never a branch update or publication by itself.
                result = match incoming.history.copy_commit_to(tip, &history).await {
                    Ok(()) => device.pin(tip).await.map_err(reason),
                    Err(_) => Err(BackupError::Unverified),
                };
            }
            if let Err(e) = result {
                row.journal = prior.unwrap_or_else(|| Journal::new(&row.profile, &row.binding));
                // An intervening outage cannot remove the review requirement.
                let damaged =
                    matches!(e, BackupError::BranchMissing | BackupError::BranchRewritten);
                if damaged || !row.journal.branch_blocked() {
                    row.journal.fetch_error = Some(FetchFailure::Current {
                        fingerprint: fingerprint(&row.profile, &row.binding),
                        reason: e,
                    });
                }
                if damaged {
                    failure = Some(e);
                } else {
                    failure.get_or_insert(e);
                }
            }
            row.store(&self.owner.state)?;
            rows.push(row);
        }
        if let Some(error) = failure {
            return Err(error);
        }
        let admitted = meshed_core::sync::admit_inputs(
            targets.iter().map(|id| id.0.as_str()),
            rows.iter()
                .map(|row| (row.binding.binding_id.0.as_str(), row.tip.as_deref())),
            true,
        )
        .ok_or(BackupError::Unverified)?;
        if admitted != tips {
            return Err(BackupError::Stale);
        }
        Ok(Inputs {
            state: self.owner.state.clone(),
            registry: reg,
            source: source.clone(),
            rows,
            tips,
            approved: AtomicBool::new(false),
        })
    }

    async fn inspect_input(
        &self,
        row: &mut Input,
        history: &History,
        incoming: &Transfer,
        source_revision: u64,
    ) -> Result<()> {
        let transport = &incoming.transport;
        let p = &row.profile;
        let b = &row.binding;
        {
            let record = &row.journal;
            let known = record
                .observation
                .as_ref()
                .and_then(|o| o.remote_id)
                .or_else(|| record.attempt.last.as_ref().and_then(|r| r.remote_id));
            if known.is_some()
                && crate::provision::checked_provision_id(&self.owner.state, p, b)? != known
            {
                return Err(BackupError::IdentityMismatch);
            }
        }
        let ready = self
            .prepare_destination(p, b, &row.permit, transport, source_revision)
            .await?;
        let remote_id = ready.remote_id;
        let local = ready.identity;
        let target = ready.into_transport();
        let fingerprint = fingerprint(p, b);
        let journal = &mut row.journal;
        let repaired = journal.branch_blocked();
        let a = &mut journal.attempt;
        if a.last.as_ref().is_some_and(|r| r.remote_id != remote_id) {
            return Err(BackupError::IdentityMismatch);
        }
        // A successful inspection clears only a fetch failure. A failed
        // push still owns its backoff and any unresolved in-flight tip.
        journal.fetch_error = None;
        let upgrade = journal.observation.is_none() && a.last.is_some();
        let o = journal.observation.get_or_insert_with(|| Observation {
            sequence: 0,
            repair_sequence: None,
            location: b.location.url.clone(),
            remote_id,
            local,
            branch: b.device_ref.clone(),
            fingerprint: a
                .last
                .as_ref()
                .map_or_else(|| a.fingerprint.clone(), |r| r.fingerprint.clone()),
            trusted: a.last.as_ref().map(|r| r.commit.clone()),
            unreviewed: None,
            creation_spent: a.in_flight.is_some() && a.last.is_none(),
        });
        if o.location != b.location.url
            || o.remote_id != remote_id
            || o.local != local
            || o.branch != b.device_ref
        {
            return Err(BackupError::IdentityMismatch);
        }
        let changed = o.fingerprint != fingerprint;
        let previous = (o.trusted.clone(), o.unreviewed.clone());
        let current = transport.read_device(&target).await.map_err(reason)?;
        if let Some(tip) = &current {
            // Verify retained evidence before fetching. A tip awaiting review
            // must remain an ancestor even if another destination was offline.
            let anchors = o.trusted.iter().chain(o.unreviewed.iter());
            for old in anchors.clone() {
                history
                    .version(old)
                    .await
                    .map_err(|_| BackupError::Unverified)?;
            }
            transport.fetch(&target, tip).await.map_err(reason)?;
            let (tree, time) = incoming
                .history
                .version(tip)
                .await
                .map_err(|_| BackupError::Unverified)?;
            for old in anchors {
                transport
                    .require_ancestor(old, tip)
                    .await
                    .map_err(ancestry_error)?;
            }
            let mut first = o.trusted.is_none();
            if let Some(pending) = &a.in_flight {
                if first {
                    // A competing creation with a shared base needs review.
                    // Keep the unresolved push until its exact tip is verified.
                    if transport.require_ancestor(pending, tip).await.is_ok() {
                        first = false;
                    }
                    // Sibling ancestry is checked after the last network
                    // operation, before this observation can be accepted.
                }
                if pending == tip && !changed {
                    let recovered = Save {
                        commit: tip.clone(),
                        tree,
                        time,
                        changed: false,
                        held: Default::default(),
                    };
                    a.verified(b, &recovered, remote_id);
                }
            }

            if first
                || repaired
                || changed
                || o.unreviewed.is_some()
                || (upgrade && o.trusted.as_ref() != current.as_ref())
            {
                o.unreviewed = current.clone();
            } else {
                o.trusted = current.clone();
            }
        } else {
            if repaired || o.trusted.is_some() || o.unreviewed.is_some() || a.last.is_some() {
                return Err(BackupError::BranchMissing);
            }
            self.provider
                .check_empty(p, &b.location, &b.device_ref, source_revision)
                .await?;
        }
        if changed {
            a.failures = 0;
            a.retry_at = None;
            a.reason = None;
            a.fingerprint.clone_from(&fingerprint);
        }
        let reapprove_creation = current.is_none() && o.creation_spent;
        if a.phase == Phase::Verified
            && (o.trusted.as_ref() != a.last.as_ref().map(|r| &r.commit) || o.unreviewed.is_some())
        {
            a.phase = Phase::Checking;
        }
        if repaired
            || changed
            || o.sequence == 0
            || previous != (o.trusted.clone(), o.unreviewed.clone())
        {
            o.sequence = o.sequence.checked_add(1).ok_or(BackupError::Capacity)?;
        }
        if repaired {
            o.repair_sequence = Some(o.sequence);
        }
        o.fingerprint = fingerprint;
        row.tip = current;
        row.reapprove_creation = reapprove_creation;
        Ok(())
    }

    pub async fn publish_inputs(
        &self,
        runner: &LockGuard,
        permit: &SourcePermit,
        inputs: Inputs,
        save: &Save,
        evidence: &str,
    ) -> Result<Vec<(TargetId, Result<Receipt>)>> {
        let state = &self.owner.state;
        if inputs.unapproved()
            || inputs.state != *state
            || self.sync_registry(runner, permit, &inputs.source)? != inputs.registry
        {
            return Err(BackupError::Stale);
        }
        let path = state.join(format!("history-{}", inputs.source.0));
        let history = History::new(&path);
        let device = Transport::new(&path);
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
        // Every enabled input must already be incorporated, even when the
        // first target needs no push or a later target is currently offline.
        for tip in inputs.tips() {
            device
                .require_ancestor(tip, &save.commit)
                .await
                .map_err(|_| BackupError::Conflict)?;
        }
        device.pin(&save.commit).await.map_err(reason)?;
        let valid = || {
            if self.sync_registry(runner, permit, &inputs.source)? != inputs.registry {
                return Err(BackupError::Stale);
            }
            Ok(())
        };
        let dispatch = || async {
            valid()?;
            check_evidence(
                &history,
                permit,
                &inputs.registry,
                &inputs.source,
                evidence,
                Some(&save.commit),
            )
            .await?;
            valid()
        };
        // A read-back-only cycle needs no local objects in the network area.
        let outgoing = if inputs
            .rows
            .iter()
            .any(|row| row.tip.as_ref() != Some(&save.commit))
        {
            dispatch().await?;
            Transfer::publication(state, &history, &save.commit).await?
        } else {
            valid()?;
            check_evidence(
                &history,
                permit,
                &inputs.registry,
                &inputs.source,
                evidence,
                None,
            )
            .await?;
            Transfer::new(state).await?
        };
        let mut results = Vec::new();
        for mut row in inputs.rows {
            if let Some(o) = row.journal.observation.as_mut()
                && o.unreviewed.is_some()
            {
                o.trusted = o.unreviewed.take();
            }
            row.check(state)?;
            valid()?;
            if row.tip.as_ref() != Some(&save.commit)
                && !row.reapprove_creation
                && row.journal.attempt.retry_at.is_some_and(|at| at > now())
            {
                results.push((row.binding.binding_id, Err(BackupError::Unavailable)));
                continue;
            }
            let result = self
                .send(
                    &mut row,
                    save,
                    &outgoing.transport,
                    &dispatch,
                    inputs.registry.revision,
                )
                .await;
            valid()?;
            check_evidence(
                &history,
                permit,
                &inputs.registry,
                &inputs.source,
                evidence,
                None,
            )
            .await?;
            valid()?;
            if let Err(e) = &result {
                row.check(state)?;
                row.journal.attempt.fail(*e);
                if matches!(
                    e,
                    BackupError::Conflict
                        | BackupError::NotEmpty
                        | BackupError::IdentityMismatch
                        | BackupError::Stale
                        | BackupError::Unverified
                ) {
                    row.store(state)?;
                    // The watcher retries Conflict through the full fetch and
                    // reconciliation barrier. No remaining target may use this plan.
                    return Err(if matches!(e, BackupError::NotEmpty) {
                        BackupError::Conflict
                    } else {
                        *e
                    });
                }
            }
            row.store(state)?;
            results.push((row.binding.binding_id, result));
        }
        Ok(results)
    }

    async fn send<F: Future<Output = Result<()>>>(
        &self,
        row: &mut Input,
        save: &Save,
        transport: &Transport,
        dispatch: &impl Fn() -> F,
        source_revision: u64,
    ) -> Result<Receipt> {
        let ready = Provisioner::new(&self.owner.state, self.provider.clone())
            .ensure(&row.profile, &row.binding, &row.permit, source_revision)
            .await?;
        if ready.remote_id != row.observation().remote_id
            || ready.identity != row.observation().local
        {
            return Err(BackupError::IdentityMismatch);
        }
        let remote_id = ready.remote_id;
        let target = ready.into_transport();
        let observed = transport.read_device(&target).await.map_err(reason)?;
        if observed != row.tip {
            return Err(BackupError::Conflict);
        }
        if row.tip.as_ref() != Some(&save.commit) {
            let expected = match &row.tip {
                Some(old) => ExpectedRef::At(old),
                None => {
                    self.provider
                        .check_empty(
                            &row.profile,
                            &row.binding.location,
                            &row.binding.device_ref,
                            source_revision,
                        )
                        .await?;
                    ExpectedRef::Create
                }
            };
            dispatch().await?;
            row.check(&self.owner.state)?;
            let o = row
                .journal
                .observation
                .as_mut()
                .ok_or(BackupError::Unverified)?;
            o.creation_spent |= row.tip.is_none();
            o.sequence = o.sequence.checked_add(1).ok_or(BackupError::Capacity)?;
            let a = &mut row.journal.attempt;
            a.phase = Phase::Pushing;
            a.tip.clone_from(&save.commit);
            a.in_flight = Some(save.commit.clone());
            a.retry_at = None;
            row.store(&self.owner.state)?;
            push_and_verify(transport, &target, &save.commit, expected).await?;
        }
        row.check(&self.owner.state)?;
        let o = row
            .journal
            .observation
            .as_mut()
            .ok_or(BackupError::Unverified)?;
        o.trusted = Some(save.commit.clone());
        o.sequence = o.sequence.checked_add(1).ok_or(BackupError::Capacity)?;
        let a = &mut row.journal.attempt;
        a.tip.clone_from(&save.commit);
        a.retry_at = None;
        Ok(a.verified(&row.binding, save, remote_id))
    }
}

fn reviewed_source(registry: &Registry, source: &RootId) -> Result<meshed_core::source::Source> {
    registry
        .normalized_sources()
        .map_err(|_| BackupError::Unauthorized)?
        .remove(&source.0)
        .ok_or(BackupError::Unauthorized)
}
