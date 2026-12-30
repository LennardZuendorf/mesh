//! Source and runner leases span the full cycle.
mod archive;
mod pages;
mod pending;
pub(crate) use pending::pending_issues;
#[cfg(test)]
mod tests;
use crate::{
    activation::Activation,
    backup::{SourceRecord, random_id, read_record, write_record, write_save},
    delivery::Delivery,
    enrollment::policy,
    ownership::{Ownership, SourcePermit},
    registry::Registry,
};
use meshed_core::{
    LockGuard,
    backup::{
        history::{History, Save},
        scan::{Inventory, ScanPolicy, scan},
    },
    sync::{self, Approval, Outcome, Preview, Resolution, ReviewKind},
};
use meshed_protocol::{ClientId, IdempotencyKey, RelativePath, RootId, backup::*};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io, path::PathBuf};
type Result<T> = std::result::Result<T, BackupError>;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    #[serde(default)]
    result_tree: Option<String>,
    #[serde(default)]
    original_bindings: Vec<BindingPin>,
    #[serde(default)]
    observations: Vec<Observation>,
    nonce: String,
    revision: u64,
    pins: String,
    tips: Vec<String>,
    #[serde(default)]
    queued_tips: Vec<String>,
    recreate: bool,
    preview: Option<Preview>,
    declined: bool,
    #[serde(default)]
    exposure: Vec<meshed_core::backup::history::Exposure>,
    #[serde(default)]
    staged: Vec<Vec<u8>>,
    #[serde(default)]
    pages: BTreeMap<String, usize>,
    #[serde(default)]
    proposed: Vec<Resolution>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    #[serde(default)]
    resume_required: bool,
    #[serde(default)]
    import_required: bool,
    #[serde(default)]
    conflicts: Vec<Review>,
    pending: Option<String>,
    #[serde(default)]
    saved_head: Option<String>,
    #[serde(default)]
    base: Option<String>,
    #[serde(default)]
    evidence: Option<String>,
    #[serde(default)]
    revision: u64,
    #[serde(default)]
    creation: Option<String>,
    #[serde(default)]
    previous: Option<Review>,
    #[serde(default)]
    archived: Vec<Review>,
    review: Option<Review>,
    approvals: Vec<Approval>,
    receipts: BTreeMap<String, String>,
}

fn record(owner: &Ownership, id: &RootId) -> PathBuf {
    owner.state.join(format!("sync-{}.json", id.0))
}
pub(crate) fn digest(data: impl Serialize) -> Result<String> {
    let bytes = serde_json::to_vec(&data).map_err(|_| BackupError::Invalid)?;
    Ok(Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}
fn invalid(_: io::Error) -> BackupError {
    BackupError::Unverified
}

pub(crate) struct Cycle<'a> {
    pub owner: &'a Ownership,
    pub runner: &'a LockGuard,
    pub permit: &'a SourcePermit,
    pub source: &'a SourceRecord,
    pub registry: &'a Registry,
    pub delivery: &'a Delivery,
    pub history: &'a History,
}
impl Cycle<'_> {
    fn check(&self) -> io::Result<()> {
        if !self.runner.owns_path(&self.owner.state.join("runner.lock")) {
            return Err(io::Error::other("lost runner lease"));
        }
        self.permit.recheck()
    }
    fn scan(&self, rules: &mut ScanPolicy) -> Result<Inventory> {
        self.check().map_err(invalid)?;
        let mut inventory = scan(&self.permit.root, rules).map_err(|_| BackupError::UnsafePath)?;
        if self
            .history
            .retain_exclusions(&inventory, rules)
            .map_err(invalid)?
        {
            inventory = scan(&self.permit.root, rules).map_err(invalid)?;
        }
        Ok(inventory)
    }
    pub async fn run(&self) -> Result<(Save, u64)> {
        let id = &self.source.source_id;
        let path = record(self.owner, id);
        let mut state: State = pages::load(&path)?;
        pending::migrate(&self.owner.state, id, &mut state)?;
        let root = &self.permit.root;
        let history = self.history;
        history.init().await.map_err(invalid)?;
        let mut rules = policy(self.registry, self.source)?;
        let inventory = self.scan(&mut rules)?;
        let pending = history.pending(root, &inventory).await.map_err(invalid)?;
        let revision = self.registry.revision;
        let before = history.sync_evidence(&inventory, &rules).await.ok();
        if state.evidence != before || state.pending.as_ref() != Some(&pending.tree) {
            state.invalidate();
        }
        state.revision = revision;
        state.base = history.tip().await.map_err(invalid)?;
        state.evidence = before.clone();
        state.pending = Some(pending.tree.clone());
        pending::remember(
            &self.owner.state,
            id,
            &mut state,
            Some(time::OffsetDateTime::now_utc().unix_timestamp()),
            Some(pending.held.len()),
            Some(pending::Issues::capture(
                &self.owner.state,
                &pending,
                &inventory,
            )?),
        )?;
        pages::save(&path, &state, self.runner)?;

        let targets = self
            .registry
            .sync_targets(id)
            .map_err(|_| BackupError::Invalid)?;
        let inputs = self
            .delivery
            .fetch_inputs(self.runner, self.permit, id, &targets)
            .await?;
        let bound = history
            .with_observations(inputs.binding_pins())
            .map_err(invalid)?;
        let history = &bound;
        // Each populated branch has passed the delivery journal's ancestry
        // check. Keep an unresolved merge on its original ordered parents.
        let original_bindings = state
            .conflicts
            .first()
            .or(state.review.as_ref())
            .filter(|r| r.preview.is_some() && !r.original_bindings.is_empty())
            .map(|r| r.original_bindings.clone())
            .unwrap_or_else(|| inputs.binding_pins());
        let retained = state
            .conflicts
            .first()
            .or(state.review.as_ref())
            .filter(|r| {
                !r.queued_tips.is_empty()
                    || r.preview
                        .as_ref()
                        .is_some_and(|p| p.kind == ReviewKind::Conflict)
            })
            .map(|r| r.tips.clone());
        let tips = retained.as_deref().unwrap_or_else(|| inputs.tips());
        let deferred = tips != inputs.tips();
        let queued_tips = if deferred { inputs.tips() } else { &[] };

        history
            .recover_sync(root, &rules, inputs.tips(), || self.check())
            .await
            .map_err(invalid)?;
        let fresh = self.scan(&mut rules)?;
        let checked = history.pending(root, &fresh).await.map_err(invalid)?;
        let observed = history
            .sync_evidence(&fresh, &rules)
            .await
            .map_err(invalid)?;
        if before.as_ref() != Some(&observed) || pending.tree != checked.tree {
            return Err(BackupError::Conflict);
        }
        let pins = digest((
            revision,
            inputs.digest(),
            &pending.tree,
            &rules.exclusions,
            rules.byte_limit,
        ))?;
        if state.base.is_none()
            && tips.is_empty()
            && !fresh.entries().any(|entry| {
                entry.is_ok_and(|e| e.reason == meshed_core::backup::scan::Reason::Include)
            })
        {
            // Empty and excluded-only sources have no version to publish.
            // Keep a pending report when the user has held files to inspect.
            if pending.held.is_empty() {
                self.check().map_err(invalid)?;
                state.pending = None;
                state.evidence = None;
                pages::save(&path, &state, self.runner)?;
            }
            return Ok((pending, fresh.excluded()));
        }
        if state.creation.as_ref() == Some(&pins) && inputs.creation_review() {
            inputs.approve()?;
        }
        let renewed_authority =
            retained.is_some() && different_authority(&original_bindings, &inputs.binding_pins());
        let reapprove = renewed_authority
            || inputs.unapproved()
            || state.resume_required
            || state.import_required;
        if retained.is_some()
            && reapprove
            && state.review.as_ref().is_some_and(|r| r.preview.is_some())
        {
            state.remember_conflict();
            state.resume_required |= state.review.take().is_some_and(|r| r.declined);
            state.approvals.clear();
        }
        if retained.is_some() && !reapprove && state.review.as_ref().is_none_or(|r| r.pins != pins)
        {
            state.reopen_conflict();
            let review = state.review.as_mut().ok_or(BackupError::Stale)?;
            review.revision = revision;
            review.observations = inputs.observations();
            review.queued_tips = queued_tips.to_vec();
            review.nonce = random_id()?;
            review.pages.clear();
            review.pins.clone_from(&pins);
            state.approvals.clear();
            pages::save(&path, &state, self.runner)?;
            return Err(BackupError::Unverified);
        }
        if state
            .review
            .as_ref()
            .is_some_and(|r| r.pins != pins || r.preview.is_none() != reapprove)
        {
            if retained.is_some() {
                state.resume_required |= state.review.take().is_some_and(|r| r.declined);
                state.approvals.clear();
                state.creation = None;
            } else {
                state.invalidate();
            }
            pages::save(&path, &state, self.runner)?;
        }
        if state.review.as_ref().is_some_and(|r| r.declined) {
            return Err(BackupError::AccessDenied);
        }
        if reapprove || state.resume_required || state.import_required {
            if state.approvals.is_empty() {
                if state.review.is_none() {
                    let mut exposure = Vec::new();
                    for tip in inputs
                        .tips()
                        .iter()
                        .cloned()
                        .chain(history.tip().await.map_err(invalid)?)
                    {
                        if !exposure
                            .iter()
                            .any(|e: &meshed_core::backup::history::Exposure| e.tip == tip)
                        {
                            exposure.push(
                                history
                                    .review_history(&tip, &fresh, &rules)
                                    .await
                                    .map_err(invalid)?,
                            );
                        }
                    }
                    let mut staged = Vec::new();
                    for entry in fresh.entries() {
                        let entry = entry.map_err(invalid)?;
                        if entry.reason == meshed_core::backup::scan::Reason::Include {
                            staged.push(entry.path);
                        }
                    }
                    let import = if state.import_required {
                        let base = inputs.tips().first().ok_or(BackupError::Unverified)?;
                        history
                            .preview_import(base, &pending.tree)
                            .await
                            .map_err(invalid)?
                    } else {
                        None
                    };
                    state.review = Some(Review {
                        nonce: random_id()?,
                        result_tree: import,
                        observations: inputs.observations(),
                        original_bindings: inputs.binding_pins(),
                        exposure,
                        staged,
                        pages: BTreeMap::new(),
                        proposed: Vec::new(),
                        pins,
                        revision,
                        tips: inputs.tips().to_vec(),
                        queued_tips: vec![],
                        recreate: inputs.creation_review(),
                        preview: None,
                        declined: state.resume_required,
                    });
                    pages::save(&path, &state, self.runner)?;
                }
                return Err(BackupError::Unverified);
            }
            self.check().map_err(invalid)?;
            if inputs.unapproved() || renewed_authority {
                // A credential renewal changes the fingerprint, even though
                // delivery has verified the same repository and exact ref.
                // Rebind only after a new review, preserving the old parents.
                let current = inputs.observations();
                let bindings = inputs.binding_pins();
                for conflict in &mut state.conflicts {
                    let renewed = conflict.renewed_bindings(&current, &bindings)?;
                    history
                        .retain_observations(renewed.clone())
                        .await
                        .map_err(invalid)?;
                    conflict.original_bindings = renewed;
                }
                if !state.conflicts.is_empty() {
                    pages::save(&path, &state, self.runner)?;
                }
                if inputs.unapproved() {
                    inputs.approve()?;
                }
            }
            if state.import_required {
                let base = inputs.tips().first().ok_or(BackupError::Unverified)?;
                let checked = history
                    .preview_import(base, &pending.tree)
                    .await
                    .map_err(invalid)?;
                if checked.is_none()
                    || checked.as_ref()
                        != state.review.as_ref().and_then(|r| r.result_tree.as_ref())
                {
                    return Err(BackupError::Stale);
                }
                state.import_required = false;
            }
            state.resume_required = false;
            if inputs.creation_review() {
                state.creation = Some(pins.clone());
            }
            state.review = None;
            state.approvals.clear();
            pages::save(&path, &state, self.runner)?;
            if retained.is_some() {
                // Refetch the reviewed bindings, then renew the older merge.
                return Err(BackupError::Conflict);
            }
        }

        self.check().map_err(invalid)?;
        let original;
        let history = if retained.is_some() {
            original = history
                .retain_observations(original_bindings.clone())
                .await
                .map_err(invalid)?;
            &original
        } else {
            history
        };
        let outcome = if history.tip().await.map_err(invalid)?.is_none() && !tips.is_empty() {
            sync::bootstrap_many(
                history,
                root,
                &rules,
                &pending,
                tips,
                &state.approvals,
                || self.check(),
            )
            .await
        } else {
            let local = history.capture(root, &fresh).await.map_err(invalid)?;
            self.check().map_err(invalid)?;
            write_save(&self.owner.state, id, &local, &fresh)?;
            sync::reconcile_many(
                history,
                root,
                &rules,
                &local,
                tips,
                &state.approvals,
                || self.check(),
            )
            .await
        }
        .map_err(invalid)?;
        let save = match outcome {
            Outcome::Review(preview) => {
                state.base = history.tip().await.map_err(invalid)?;
                state.evidence = Some(
                    history
                        .sync_evidence(&fresh, &rules)
                        .await
                        .map_err(invalid)?,
                );
                if !state
                    .review
                    .as_ref()
                    .is_some_and(|r| r.preview.as_ref().is_some_and(|p| p.id == preview.id))
                {
                    state.remember_conflict();
                    let mut next = state
                        .conflicts
                        .iter()
                        .find(|r| r.preview.as_ref().is_some_and(|p| p.id == preview.id))
                        .cloned()
                        .unwrap_or(Review {
                            nonce: random_id()?,
                            result_tree: None,
                            observations: vec![],
                            original_bindings: original_bindings.clone(),
                            pins: pins.clone(),
                            revision,
                            tips: tips.to_vec(),
                            queued_tips: vec![],
                            recreate: false,
                            preview: Some(preview),
                            exposure: vec![],
                            staged: vec![],
                            pages: BTreeMap::new(),
                            proposed: Vec::new(),
                            declined: false,
                        });
                    next.nonce = random_id()?;
                    next.revision = revision;
                    next.observations = inputs.observations();
                    next.pages.clear();
                    next.pins = pins;
                    next.queued_tips = queued_tips.to_vec();
                    state.review = Some(next);
                    pages::save(&path, &state, self.runner)?;
                }
                return Err(BackupError::Unverified);
            }
            Outcome::Ready(save) => save,
        };
        self.check().map_err(invalid)?;
        let final_scan = self.scan(&mut rules)?;
        save.held.verify(&final_scan).map_err(invalid)?;
        let final_save = history.pending(root, &final_scan).await.map_err(invalid)?;
        if final_save.tree != save.tree
            || final_save.held.len() != save.held.len()
            || history.tip().await.map_err(invalid)?.as_ref() != Some(&save.commit)
        {
            return Err(BackupError::Conflict);
        }
        for (observed, expected) in final_save.held.iter().zip(save.held.iter()) {
            if observed.map_err(invalid)? != expected.map_err(invalid)? {
                return Err(BackupError::Conflict);
            }
        }
        self.check().map_err(invalid)?;
        write_save(&self.owner.state, id, &save, &final_scan)?;
        let evidence = history
            .sync_evidence(&final_scan, &rules)
            .await
            .map_err(invalid)?;
        state.conflicts.clear();
        state.pending = None;
        state.evidence = None;
        state.creation = None;
        state.approvals.clear();
        state.review = None;
        pages::save(&path, &state, self.runner)?;
        if deferred {
            // The queue retries Conflict with a fresh fetch. The pinned merge
            // cannot be sent until the separately observed tips are integrated.
            return Err(BackupError::Conflict);
        }
        let published = self
            .delivery
            .publish_inputs(self.runner, self.permit, inputs, &save, &evidence)
            .await?;
        for (_, receipt) in published {
            receipt?;
        }
        Ok((save, final_scan.excluded()))
    }
}

pub(crate) fn check_rebind(owner: &Ownership, id: &RootId) -> Result<()> {
    let state = pages::load(&record(owner, id))?;
    if !state.conflicts.is_empty()
        || state
            .review
            .as_ref()
            .and_then(|r| r.preview.as_ref())
            .is_some_and(|p| p.kind == ReviewKind::Conflict)
    {
        return Err(BackupError::Conflict);
    }
    Ok(())
}

pub(crate) fn status(
    owner: &Ownership,
    id: &RootId,
    revision: u64,
) -> Result<(SyncStatus, Option<PendingSave>)> {
    pages::status(&record(owner, id), id, revision)
}
type Observation = (meshed_protocol::TargetId, Option<String>, bool);
type BindingPin = (String, Option<String>);
fn different_authority(earlier: &[BindingPin], latest: &[BindingPin]) -> bool {
    earlier.iter().map(|p| &p.0).ne(latest.iter().map(|p| &p.0))
}

impl Review {
    fn incoming_tip<'a>(&'a self, requested: Option<&'a String>) -> Result<Option<&'a String>> {
        if let Some(preview) = &self.preview {
            if requested.is_some_and(|tip| tip != &preview.incoming) {
                return Err(BackupError::Invalid);
            }
            return Ok(Some(&preview.incoming));
        }
        let selected = requested.or(self.tips.first());
        if selected.is_some_and(|tip| !self.exposure.iter().any(|e| &e.tip == tip)) {
            return Err(BackupError::Invalid);
        }
        Ok(selected)
    }

    fn renewed_bindings(
        &self,
        current: &[Observation],
        bindings: &[BindingPin],
    ) -> Result<Vec<BindingPin>> {
        if bindings.len() != self.original_bindings.len()
            || self
                .observations
                .iter()
                .map(|row| &row.0)
                .ne(current.iter().map(|row| &row.0))
            || self
                .original_bindings
                .iter()
                .filter_map(|row| row.1.as_ref())
                .ne(&self.tips)
        {
            return Err(BackupError::Stale);
        }
        Ok(bindings
            .iter()
            .zip(&self.original_bindings)
            .map(|((key, _), (_, old))| (key.clone(), old.clone()))
            .collect())
    }
}

impl State {
    fn remember_conflict(&mut self) {
        if let Some(review) = self.review.as_ref()
            && let Some(p) = &review.preview
            && p.kind == ReviewKind::Conflict
        {
            if let Some(old) = self
                .conflicts
                .iter_mut()
                .find(|r| r.preview.as_ref().is_some_and(|q| q.id == p.id))
            {
                old.clone_from(review);
            } else {
                self.conflicts.push(review.clone());
            }
        }
    }

    fn reopen_conflict(&mut self) {
        self.remember_conflict();
        if let Some(first) = self.conflicts.first() {
            let declined = self.review.as_ref().is_some_and(|r| r.declined);
            let mut original = first.clone();
            original.declined = declined;
            self.review = Some(original);
        }
    }

    fn invalidate(&mut self) {
        self.import_required |= self
            .review
            .as_ref()
            .and_then(|r| r.preview.as_ref())
            .is_some_and(|p| p.kind == ReviewKind::Import);
        self.resume_required |= self.review.as_ref().is_some_and(|r| r.declined);
        for review in self.conflicts.drain(..).chain(self.review.take()) {
            if review.proposed.is_empty()
                || self
                    .previous
                    .as_ref()
                    .is_some_and(|p| p.nonce == review.nonce)
            {
                continue;
            }
            if let Some(previous) = self.previous.replace(review) {
                self.archived.push(previous);
            }
        }
        self.approvals.clear();
        self.creation = None;
    }
    fn phase(&self) -> SyncStatus {
        match self.review.as_ref() {
            Some(review) if review.declined => SyncStatus::Declined,
            Some(review) if review.recreate => SyncStatus::RecreateBranch,
            Some(review) => match review.preview.as_ref().map(|p| &p.kind) {
                Some(ReviewKind::Import) => SyncStatus::Import,
                Some(ReviewKind::Conflict) => SyncStatus::Conflict,
                Some(ReviewKind::Deletion) => SyncStatus::Deletion,
                None => SyncStatus::RemoteHistory,
            },
            None if self.resume_required => SyncStatus::Declined,
            None if self.pending.is_some() => SyncStatus::Pending,
            None => SyncStatus::Idle,
        }
    }
}

fn check_inline(bytes: Option<&[u8]>, limit: u64) -> Result<()> {
    if bytes.is_some_and(|v| v.len() as u64 > limit) {
        return Err(BackupError::Capacity);
    }
    Ok(())
}

fn record_decision(approvals: &mut Vec<Approval>, answer: Approval, decline: bool) {
    if decline {
        approvals.retain(|a| a.id != answer.id);
    } else {
        approvals.push(answer);
    }
}

async fn admit_for_review(
    owner: &Ownership,
    runner: &LockGuard,
    source: &SourceRecord,
) -> Result<SourcePermit> {
    let claim = source.claim();
    for _ in 0..20 {
        match owner.admit(runner, &claim) {
            Ok(permit) => return Ok(permit),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            Err(e) => return Err(invalid(e)),
        }
    }
    Err(BackupError::Unavailable)
}

pub(crate) async fn request(
    service: &Activation,
    client: &ClientId,
    key: Option<IdempotencyKey>,
    command: SyncCommand,
) -> Result<Value> {
    let id = match &command {
        SyncCommand::Pending { source_id, .. }
        | SyncCommand::Inspect { source_id, .. }
        | SyncCommand::Refresh { source_id }
        | SyncCommand::Decide { source_id, .. } => source_id.clone(),
    };
    let owner = &service.enrollment.owner;
    let runner = owner.runner().await?;
    let registry = service.enrollment.registry()?;
    owner
        .verify(&runner, registry.source_claims())
        .map_err(invalid)?;
    let source = registry
        .sources
        .get(&id.0)
        .filter(|s| s.mode == SourceMode::Sync)
        .ok_or(BackupError::Invalid)?;
    let path = record(owner, &id);
    let mut state: State = pages::load(&path)?;
    let history = History::new(owner.state.join(format!("history-{}", id.0)))
        .with_range_cache(service.ranges.clone());
    if matches!(&command, SyncCommand::Pending { .. }) {
        pending::migrate(&owner.state, &id, &mut state)?;
        return pending::inspect(
            owner, &runner, &registry, source, &history, &state, &command,
        )
        .await;
    }
    let admit = || async {
        if source.paused {
            return Err(BackupError::Invalid);
        }
        admit_for_review(owner, &runner, source).await
    };
    let queue = || -> Result<()> {
        service
            .refresh
            .lock()
            .map_err(|_| BackupError::Unavailable)?
            .insert(id.clone());
        Ok(())
    };
    if matches!(&command, SyncCommand::Inspect { archived: true, .. }) {
        let permit = admit().await?;
        let mut rules = policy(&registry, source)?;
        let mut current = scan(&permit.root, &rules).map_err(invalid)?;
        if history
            .retain_exclusions(&current, &mut rules)
            .map_err(invalid)?
        {
            current = scan(&permit.root, &rules).map_err(invalid)?;
        }
        let data = archive::inspect(&state, &history, &current, &rules, &command).await?;
        archive::recheck(&history, &permit.root, &current, &mut rules)?;
        permit.recheck().map_err(invalid)?;
        return Ok(data);
    }
    let payload = digest(&command)?;
    match command {
        SyncCommand::Pending { .. } => Err(BackupError::Invalid),
        SyncCommand::Refresh { .. } => {
            let _permit = admit().await?;
            queue()?;
            Ok(json!({"queued":true}))
        }
        SyncCommand::Inspect {
            path: requested,
            preview_id: expected,
            offset,
            byte_offset,
            tip,
            ..
        } => {
            let permit = admit().await?;
            let Some(review) = &mut state.review else {
                if expected.is_some() {
                    return Err(BackupError::Stale);
                }
                return Ok(json!({"pending_tree":state.pending,"review":null}));
            };
            let mut rules = policy(&registry, source)?;
            let mut current = scan(&permit.root, &rules).map_err(invalid)?;
            if history
                .retain_exclusions(&current, &mut rules)
                .map_err(invalid)?
            {
                current = scan(&permit.root, &rules).map_err(invalid)?;
            }
            if state.evidence.as_ref()
                != Some(
                    &history
                        .sync_evidence(&current, &rules)
                        .await
                        .map_err(invalid)?,
                )
            {
                queue()?;
                return Err(BackupError::Stale);
            }
            let preview_id = digest((client, &review.nonce))?;
            if review.revision != registry.revision
                || expected.as_ref().is_some_and(|s| *s != preview_id)
                || ((offset > 0 || byte_offset > 0) && expected.is_none())
            {
                return Err(BackupError::Stale);
            }
            let mut data = json!({"preview_id":preview_id,"declined":review.declined,"pending_tree":state.pending,"tips":review.tips,"kind":if review.recreate{"recreate_branch"}else{"approve_remote_history"}});
            let targets = registry
                .sync_targets(&id)
                .map_err(|_| BackupError::Invalid)?;
            data["destinations"]=json!(targets.iter().map(|t|{
                let binding=&registry.bindings[&t.0];
                json!({"id":t,"url":binding.location.url,"branch":binding.device_ref,"role":binding.role})
            }).collect::<Vec<_>>());
            if state.resume_required {
                data["resume_required"] = json!(true);
            }
            {
                for (id, tip, recreate) in &review.observations {
                    let row = data["destinations"]
                        .as_array_mut()
                        .and_then(|rows| rows.iter_mut().find(|r| r["id"] == json!(id)))
                        .ok_or(BackupError::Stale)?;
                    row["observed_tip"] = json!(tip);
                    row["creation_approval_required"] = json!(recreate);
                    if *recreate {
                        let attempt = crate::delivery::read_attempt(&owner.state, id)?
                            .ok_or(BackupError::Stale)?;
                        row["previous_uncertain_commit"] = json!(attempt.in_flight);
                        row["intended_local_commit"] = json!(state.base);
                        row["pending_tree"] = json!(state.pending);
                    }
                }
            }
            if !review.queued_tips.is_empty() {
                data["queued_tips"] = json!(review.queued_tips);
                data["action"] = json!(
                    "Confirm the original parents again. Mesh will integrate later commits separately before publishing."
                );
            }
            if state.import_required {
                data["import_required"] = json!(true);
                data["result_tree"] = json!(review.result_tree);
            } else if let Some(tree) = &review.result_tree {
                data["result_tree"] = json!(tree);
                data["proposal"] = json!(digest((&preview_id, tree, &review.proposed))?);
                data["proposed_count"] = json!(review.proposed.len());
            }
            let mut sources = std::collections::BTreeMap::<&[u8], Vec<&str>>::new();
            let paths: Vec<&[u8]> = if let Some(preview) = &review.preview {
                data["kind"] = json!(preview.kind);
                data["base"] = json!(preview.base);
                data["local"] = json!(preview.local);
                data["incoming"] = json!(preview.incoming);
                if preview.kind == ReviewKind::Import {
                    data["action"] =
                        json!("Inspect both versions and edit the local overlap, then refresh.");
                }
                if review.result_tree.is_some() {
                    review.staged.iter().map(|p| p.as_slice()).collect()
                } else {
                    preview.paths.iter().map(|p| p.as_slice()).collect()
                }
            } else {
                data["history"]=json!(review.exposure.iter().map(|e|json!({"tip":e.tip,"first":e.first,"bytes":e.bytes,"largest_blob":e.largest_blob,"paths":e.paths.len()})).collect::<Vec<_>>());
                data["action"] = json!(
                    "Combine these histories with local changes and publish the result to every listed branch. Inspect each path and any overlap before approval."
                );
                if state.import_required {
                    data["action"] = if review.result_tree.is_none() {
                        json!(
                            "An overlap remains. Preserve or move the conflicting items, refresh, then inspect the new import."
                        )
                    } else {
                        json!(
                            "Review the edited folder and the new import result before approving synchronization."
                        )
                    };
                }
                for path in &review.staged {
                    sources.entry(path).or_default().push("pending");
                }
                for entry in &review.exposure {
                    for path in &entry.paths {
                        sources.entry(path).or_default().push(&entry.tip);
                    }
                }
                sources.keys().copied().collect()
            };
            let seen = review.pages.get(&preview_id).copied().unwrap_or_default();
            if offset > seen || offset > paths.len() {
                return Err(BackupError::Invalid);
            }
            let mut page = Vec::new();
            let mut effects = Vec::new();
            let mut size = 0usize;
            for p in paths.iter().skip(offset).take(256) {
                let item = RelativePath::from_bytes(p);
                let effect = sources.get(p).cloned().unwrap_or_default();
                size += serde_json::to_vec(&(&item, &effect))
                    .map_err(|_| BackupError::Capacity)?
                    .len();
                if size > MAX_PAGE_BYTES {
                    break;
                }
                page.push(item);
                effects.push(effect);
            }
            let end = offset + page.len();
            data["paths"] = json!(page);
            if review.preview.is_none() {
                data["path_sources"] = json!(effects);
            }
            data["total"] = json!(paths.len());
            if end < paths.len() {
                data["next_offset"] = json!(end);
            }

            if let Some(relative) = requested {
                let bytes = relative.decode().map_err(|_| BackupError::Invalid)?;
                archive::allowed(&history, &current, &rules, &bytes)?;
                if !paths.contains(&bytes.as_slice()) {
                    return Err(BackupError::Invalid);
                }
                let incoming = review.incoming_tip(tip.as_ref())?;
                let mut selected = Vec::new();
                if let Some(p) = &review.preview {
                    selected.extend([("base", p.base.as_ref()), ("local", Some(&p.local))]);
                } else {
                    selected.push(("local", state.pending.as_ref()));
                }
                selected.extend([
                    ("incoming", incoming),
                    ("result", review.result_tree.as_ref()),
                ]);
                let mut longest = 0;
                for (key, tree) in selected {
                    let mode = match tree {
                        Some(tree) => history.review_mode(tree, &bytes).await.map_err(invalid)?,
                        None => "absent",
                    };
                    let kind = match mode {
                        "040000" => "directory",
                        "120000" => "symlink",
                        "100644" | "100755" => "file",
                        _ => "absent",
                    };
                    data["entries"][key] =
                        json!({"kind":kind,"mode":mode,"executable":mode=="100755"});
                    let part = match tree {
                        Some(tree) if matches!(kind, "file" | "symlink") => history
                            .review_range(tree, &bytes, byte_offset)
                            .await
                            .map_err(invalid)?,
                        _ => None,
                    };
                    if let Some((bytes, size)) = part {
                        data["contents"][key] = json!(bytes);
                        data["lengths"][key] = json!(size);
                        longest = longest.max(size);
                    } else {
                        data["contents"][key] = Value::Null;
                    }
                }
                let next = byte_offset.saturating_add(65536);
                history.check_review_access(&bytes).map_err(invalid)?;
                let current = review.proposed.iter().find(|r| r.path == bytes);
                let earlier = state
                    .previous
                    .as_ref()
                    .and_then(|r| r.proposed.iter().find(|r| r.path == bytes));
                if let Some(proposal) = current.or(earlier) {
                    let (proposed, size) =
                        archive::contents(&history, proposal, byte_offset).await?;
                    if current.is_none() {
                        let previous = state
                            .previous
                            .as_ref()
                            .and_then(|r| r.preview.as_ref())
                            .ok_or(BackupError::Unverified)?;
                        data["stale_proposal"] = json!({"local":previous.local,"incoming":previous.incoming,"preview":previous.id,"contents":proposed,"executable":proposal.executable,"length":size});
                    } else {
                        data["contents"]["proposed"] = json!(proposed);
                        data["proposed_executable"] = json!(proposal.executable);
                        data["lengths"]["proposed"] = json!(size);
                    }
                    longest = longest.max(size);
                }
                if next < longest {
                    data["next_byte_offset"] = json!(next);
                }
            }
            archive::recheck(&history, &permit.root, &current, &mut rules)?;
            permit.recheck().map_err(invalid)?;
            if serde_json::to_vec(&data)
                .map_err(|_| BackupError::Capacity)?
                .len()
                > meshed_protocol::MAX_FRAME_SIZE - 8192
            {
                return Err(BackupError::Capacity);
            }
            review.pages.insert(
                preview_id,
                if end == paths.len() {
                    usize::MAX
                } else {
                    seen.max(end)
                },
            );
            pages::save(&path, &state, &runner)?;
            Ok(data)
        }
        SyncCommand::Decide {
            preview_id,
            decline,
            proposal,
            resolutions,
            ..
        } => {
            let receipt = digest((client, key.ok_or(BackupError::Invalid)?))?;
            let staging = !resolutions.is_empty();
            if (decline && (proposal.is_some() || staging)) || (staging && proposal.is_some()) {
                return Err(BackupError::Invalid);
            }
            // A retry gets the same replacement ID even after a later edit.
            let staged_nonce = digest((&receipt, &payload))?;
            let result = if staging {
                json!({"proposed":true,"preview_id":digest((client, &staged_nonce))?})
            } else {
                json!({"accepted":!decline,"preview_id":preview_id})
            };
            if let Some(previous) = state.receipts.get(&receipt) {
                if previous != &payload {
                    return Err(BackupError::Conflict);
                }
                return Ok(result);
            }
            // A recorded decision needs no live folder. New work still does.
            let permit = admit().await?;
            let review = state.review.as_mut().ok_or(BackupError::Stale)?;
            if review.revision != registry.revision
                || digest((client, &review.nonce))? != preview_id
            {
                return Err(BackupError::Stale);
            }
            if !decline && !staging && review.pages.get(&preview_id) != Some(&usize::MAX) {
                return Err(BackupError::AccessDenied);
            }
            let mut answer = Approval {
                id: review
                    .preview
                    .as_ref()
                    .map_or_else(|| review.pins.clone(), |p| p.id.clone()),
                resolutions: Vec::new(),
            };

            if !decline && state.import_required && review.result_tree.is_none() {
                return Err(BackupError::Conflict);
            }
            if !decline && state.approvals.iter().any(|a| a.id == answer.id) {
                return Err(BackupError::Stale);
            }
            if !decline
                && let Some(p) = &review.preview
                && p.kind == ReviewKind::Import
            {
                return Err(BackupError::Conflict);
            }
            if !decline
                && let Some(p) = &review.preview
                && p.kind == ReviewKind::Conflict
            {
                let limit = policy(&registry, source)?.byte_limit;
                if !staging {
                    for item in &review.proposed {
                        check_inline(item.contents.as_deref(), limit)?;
                    }
                    let tree = review.result_tree.as_ref().ok_or(BackupError::Stale)?;
                    if review.proposed.len() != p.paths.len()
                        || proposal.as_ref()
                            != Some(&digest((&preview_id, tree, &review.proposed))?)
                        || history
                            .proposed_merge(p, &review.proposed)
                            .await
                            .map_err(invalid)?
                            .0
                            != *tree
                    {
                        return Err(BackupError::Stale);
                    }
                    answer.resolutions = review.proposed.clone();
                } else {
                    let mut positions = p
                        .paths
                        .iter()
                        .enumerate()
                        .map(|(index, path)| (path.as_slice(), index))
                        .collect::<std::collections::HashMap<_, _>>();
                    let mut ordered = BTreeMap::new();
                    for old in review.proposed.drain(..) {
                        let index = positions
                            .get(old.path.as_slice())
                            .ok_or(BackupError::Invalid)?;
                        ordered.insert(*index, old);
                    }
                    // Consume each decoded path once per batch before staging any blobs.
                    // Earlier batches remain replaceable through the ordered map.
                    let mut batch = Vec::with_capacity(resolutions.len());
                    for file in resolutions {
                        let path = file.path.decode().map_err(|_| BackupError::Invalid)?;
                        let index = positions
                            .remove(path.as_slice())
                            .ok_or(BackupError::Invalid)?;
                        batch.push((index, path, file.result));
                    }
                    for (index, path, result) in batch {
                        let (contents, blob, executable) = match result {
                            ResolutionValue::Delete => (None, None, false),
                            ResolutionValue::File {
                                file,
                                sha256,
                                executable,
                            } => {
                                let input = std::path::Path::new(&file);
                                if !input.is_absolute()
                                    || input.canonicalize().ok().as_deref() != Some(input)
                                    || owner.protected(input)
                                    || input.starts_with(&source.path)
                                {
                                    return Err(BackupError::UnsafePath);
                                }
                                let proposed =
                                    meshed_core::config::open_regular(input).map_err(invalid)?;
                                let history =
                                    History::new(owner.state.join(format!("history-{}", id.0)));
                                let oid = history
                                    .stage_resolution(proposed, &sha256, limit)
                                    .await
                                    .map_err(invalid)?;
                                (None, Some(oid), executable)
                            }
                            ResolutionValue::Write {
                                contents,
                                executable,
                            } => {
                                check_inline(Some(&contents), limit)?;
                                (Some(contents), None, executable)
                            }
                        };
                        ordered.insert(
                            index,
                            Resolution {
                                path,
                                contents,
                                blob,
                                executable,
                            },
                        );
                    }
                    review.proposed = ordered.into_values().collect();
                }
            } else if staging || proposal.is_some() {
                return Err(BackupError::Invalid);
            }
            if staging {
                review.nonce = staged_nonce;
                let paths = &review.preview.as_ref().ok_or(BackupError::Invalid)?.paths;
                review.pages.clear();
                if review.proposed.len() == paths.len() {
                    let (tree, changes) = history
                        .proposed_merge(
                            review.preview.as_ref().ok_or(BackupError::Invalid)?,
                            &review.proposed,
                        )
                        .await
                        .map_err(invalid)?;
                    review.result_tree = Some(tree);
                    review.staged = changes;
                }
            } else {
                review.declined = decline;
                review.nonce = random_id()?;
                record_decision(&mut state.approvals, answer, decline);
            }
            permit.recheck().map_err(invalid)?;
            state.receipts.insert(receipt, payload);
            pages::save(&path, &state, &runner)?;
            if !staging {
                queue()?;
            }
            Ok(result)
        }
    }
}
