//! folder-backup/8. Shared by activation, provisioning and independent delivery.
use meshed_protocol::{TargetId, backup::BackupError};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};

#[derive(Default, Clone)]
pub struct BindingPermits(Arc<Mutex<HashSet<TargetId>>>);

pub struct BindingPermit {
    owner: BindingPermits,
    id: TargetId,
}
impl BindingPermits {
    pub fn try_acquire(&self, id: &TargetId) -> Result<Option<BindingPermit>, BackupError> {
        let mut busy = self.0.lock().map_err(|_| BackupError::Unavailable)?;
        Ok(busy.insert(id.clone()).then(|| BindingPermit {
            owner: self.clone(),
            id: id.clone(),
        }))
    }
}
impl BindingPermit {
    pub fn matches(&self, id: &TargetId) -> bool {
        &self.id == id
    }
}
impl Drop for BindingPermit {
    fn drop(&mut self) {
        if let Ok(mut busy) = self.owner.0.lock() {
            busy.remove(&self.id);
        }
    }
}

use crate::{
    enrollment::{Enrollment, Review, Scope, policy, scan_scope},
    ownership::Ownership,
    provider::Provider,
    registry::{Registry, RegistryStore},
};
use meshed_core::{LockGuard, backup::history::History};
use meshed_protocol::{RootId, backup::Confirmation};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub struct Activation {
    pub enrollment: Enrollment,
    pub permits: BindingPermits,
    pub(crate) refresh: Mutex<HashSet<RootId>>,
    pub(crate) ranges: meshed_core::backup::read::RangeCache,
    pub(crate) restores: crate::restore::RestoreCache,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Publication {
    pub confirmation: Confirmation,
    pub before: Registry,
    paused: Option<Registry>,
    pub after: Registry,
    local: Vec<(TargetId, (u64, u64))>,
    affected: Vec<RootId>,
    scopes: BTreeMap<String, Scope>,
    digest: [u8; 32],
}

impl Publication {
    pub fn from_review(r: &Review, c: Confirmation) -> Result<Self, BackupError> {
        let mut after = r.after.clone();
        let mut paused = None;
        for (id, s) in &r.after.sources {
            if !r.before.sources.contains_key(id) {
                let mut first = after.clone();
                first.sources.get_mut(id).unwrap().source.paused = true;
                paused = Some(first);
                after.revision = after.revision.checked_add(1).ok_or(BackupError::Capacity)?;
                if s.paused {
                    return Err(BackupError::Invalid);
                }
            }
        }
        let mut plan = Self {
            scopes: r.scopes.clone(),
            digest: [0; 32],
            confirmation: c,
            before: r.before.clone(),
            paused,
            after,
            local: r.local.clone(),
            affected: r
                .preview
                .sources
                .iter()
                .map(|s| s.source_id.clone())
                .collect(),
        };
        plan.digest = plan.digest()?;
        Ok(plan)
    }

    fn digest(&self) -> Result<[u8; 32], BackupError> {
        let bytes = serde_json::to_vec(&(
            &self.confirmation,
            &self.before,
            &self.paused,
            &self.after,
            &self.local,
            &self.affected,
            &self.scopes,
        ))
        .map_err(|_| BackupError::Invalid)?;
        Ok(Sha256::digest(bytes).into())
    }

    /// The observed registry must match an exact phase of this operation.
    /// Never derive new authority from a partially published registration.
    pub(crate) fn validate(&self) -> Result<(), BackupError> {
        self.before.check().map_err(|_| BackupError::Invalid)?;
        self.after.check().map_err(|_| BackupError::Invalid)?;
        let first = self
            .before
            .revision
            .checked_add(1)
            .ok_or(BackupError::Capacity)?;
        if self.digest != self.digest()?
            || self.confirmation.expected_revision.0 != self.before.revision
            || self.before.repositories != self.after.repositories
        {
            return Err(BackupError::Invalid);
        }
        for (id, scope) in &self.scopes {
            if scope.replacement.is_some()
                && (!self.confirmation.access
                    || !self.before.sources.contains_key(id)
                    || self
                        .after
                        .sources
                        .get(id)
                        .is_none_or(|s| s.mode != meshed_protocol::backup::SourceMode::Sync))
            {
                return Err(BackupError::Invalid);
            }
        }
        let mut added = self
            .after
            .sources
            .keys()
            .filter(|id| !self.before.sources.contains_key(*id));
        match (added.next(), &self.paused) {
            (None, None) if self.after.revision == first => Ok(()),
            (Some(id), Some(paused))
                if added.next().is_none()
                    && first.checked_add(1) == Some(self.after.revision)
                    && !self.after.sources[id].paused
                    && self.scopes.contains_key(id) =>
            {
                let mut expected = self.after.clone();
                expected.revision = first;
                expected.sources.get_mut(id).unwrap().source.paused = true;
                if &expected == paused {
                    Ok(())
                } else {
                    Err(BackupError::Invalid)
                }
            }
            _ => Err(BackupError::Invalid),
        }
    }
    pub fn result(&self) -> serde_json::Value {
        serde_json::json!({"revision":self.after.revision,"sources":self.affected,"accepted":true})
    }
    fn reserve(&self, permits: &BindingPermits) -> Result<Vec<BindingPermit>, BackupError> {
        let ids = self
            .before
            .bindings
            .values()
            .chain(self.after.bindings.values())
            .filter(|b| self.affected.contains(&b.source_id))
            .map(|b| &b.binding_id.0)
            .collect::<std::collections::BTreeSet<_>>();
        ids.into_iter()
            .map(|k| {
                permits
                    .try_acquire(&TargetId(k.clone()))?
                    .ok_or(BackupError::Conflict)
            })
            .collect()
    }
}
pub(crate) struct Transaction {
    permits: Vec<BindingPermit>,
    runner: LockGuard,
    sources: Vec<crate::ownership::SourcePermit>,
}

impl Activation {
    pub fn new(owner: Ownership, provider: Provider) -> Self {
        Self {
            enrollment: Enrollment::new(owner, provider),
            permits: BindingPermits::default(),
            ranges: Default::default(),
            restores: Default::default(),
            refresh: Default::default(),
        }
    }
    pub(crate) async fn admit(
        &self,
        plan: &Publication,
        recovery: bool,
    ) -> Result<Transaction, BackupError> {
        plan.validate()?;
        let owner = &self.enrollment.owner;
        let runner = owner.runner().await?;
        let observed = self.enrollment.registry()?;
        if observed != plan.before
            && !(recovery && (observed == plan.after || Some(&observed) == plan.paused.as_ref()))
        {
            return Err(BackupError::Stale);
        }
        if observed == plan.before {
            for id in &plan.affected {
                if plan.before.sources.contains_key(&id.0)
                    && plan.after.sources.contains_key(&id.0)
                    && plan.before.sync_order.get(&id.0) != plan.after.sync_order.get(&id.0)
                {
                    crate::sync_cycle::check_rebind(owner, id)?;
                }
            }
        }
        let detached = plan.after.sources.len() < plan.before.sources.len();
        if !recovery || (detached && observed == plan.before) {
            owner
                .verify(&runner, plan.before.source_claims())
                .map_err(|_| BackupError::Conflict)?;
        } else {
            // Adding a source reserves it before the paused image. Detaching
            // releases it only after publishing the final registry image.
            let reserved = owner.claims(plan.after.revision, plan.after.source_claims());
            let publication_window = if detached {
                observed == plan.after
            } else {
                observed == plan.before
            };
            match meshed_core::ownership::load_claims(&owner.state) {
                Ok(Some(claims)) if claims == reserved => (),
                Ok(_) if publication_window => {
                    owner
                        .verify(&runner, plan.before.source_claims())
                        .map_err(|_| BackupError::Conflict)?;
                }
                // During marker replacement only, publish_claims can finish a
                // torn write if the existing marker pins our exact payload.
                Err(_) if publication_window => (),
                _ => return Err(BackupError::Conflict),
            }
        }
        let permits = plan.reserve(&self.permits)?;
        // A delivery may have recorded the ID of a newly created repository
        // while the profile preview was open. Recheck under binding permits.
        for (key, binding) in &plan.after.bindings {
            if !plan.before.bindings.contains_key(key)
                && let Some(old) = plan.before.bindings.values().find(|old| {
                    old.source_id == binding.source_id
                        && old.profile_id == binding.profile_id
                        && old.location == binding.location
                })
                && !crate::provision::uncertain_creation(&owner.state, old)?
            {
                return Err(BackupError::Stale);
            }
            if plan
                .before
                .bindings
                .get(key)
                .is_some_and(|b| b.profile_revision != binding.profile_revision)
            {
                let profile = &plan.after.profiles[&binding.profile_id.0];
                crate::provision::checked_provision_id(&owner.state, profile, binding)?;
            }
        }
        let mut sources = vec![];
        for (id, scope) in &plan.scopes {
            let source = plan.after.sources.get(id).ok_or(BackupError::Invalid)?;
            let permit = owner
                .admit_transition(&runner, &source.claim(), &plan.after)
                .map_err(|_| BackupError::Conflict)?;
            let path = owner.state.join(format!("history-{id}"));
            let new = !plan.before.sources.contains_key(id);
            if new
                && observed == plan.before
                && !std::fs::symlink_metadata(&path)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                return Err(BackupError::Collision);
            }
            if (!new || observed == plan.after) && !path.is_dir() {
                return Err(BackupError::Unverified);
            }
            let history = History::new(path);
            if recovery {
                // A durable confirmation authorizes future edits under the same
                // rules. Never expose a different pre-existing history on retry.
                if observed != plan.after
                    && history.tip().await.map_err(|_| BackupError::Unverified)? != scope.tip
                {
                    return Err(BackupError::Stale);
                }
                if observed != plan.after
                    && let Some(incoming) = &scope.incoming
                {
                    incoming.recheck_tips(&self.enrollment, &plan.after).await?;
                }
                sources.push(permit);
            } else {
                let (mut now, permit, inventory) = scan_scope(
                    source,
                    permit,
                    policy(&plan.after, source)?,
                    &history,
                    &plan.after,
                    scope.replacement.is_some(),
                )
                .await?;
                if let Some(mut incoming) = scope.incoming.clone() {
                    incoming
                        .inspect(
                            &self.enrollment,
                            &plan.after,
                            &now,
                            &permit,
                            &inventory,
                            None,
                        )
                        .await?;
                    now.incoming = Some(incoming);
                }
                if &now != scope {
                    return Err(BackupError::Stale);
                }
                if scope.rules.is_some() {
                    history
                        .stage_rules(&inventory)
                        .map_err(|_| BackupError::Io)?;
                }
                sources.push(permit);
            }
        }
        if !recovery {
            for (id, identity) in &plan.local {
                let b = plan.after.bindings.get(&id.0).ok_or(BackupError::Invalid)?;
                if crate::provider::local_repository(std::path::Path::new(&b.location.url))?
                    != *identity
                {
                    return Err(BackupError::IdentityMismatch);
                }
            }
            self.enrollment
                .check_expiry(&plan.confirmation.preview_id)?;
        }
        if !runner.owns_path(&owner.state.join("runner.lock"))
            || self.enrollment.registry()? != observed
        {
            return Err(BackupError::Stale);
        }
        Ok(Transaction {
            permits,
            runner,
            sources,
        })
    }

    /// The persisted before/paused/active images and private Git directory are
    /// the recovery evidence. Never recompute a target from a new preview here.
    pub(crate) async fn publish(
        &self,
        p: &Publication,
        tx: &Transaction,
    ) -> Result<(), BackupError> {
        let owner = &self.enrollment.owner;
        let store = RegistryStore::new(owner.registry.clone());
        let mut current = self.enrollment.registry()?;
        let check = || {
            if !tx.runner.owns_path(&owner.state.join("runner.lock")) {
                return Err(BackupError::Conflict);
            }
            for s in &tx.sources {
                s.recheck().map_err(|_| BackupError::Conflict)?;
            }
            Ok(())
        };
        check()?;
        if current != p.before && current != p.after && Some(&current) != p.paused.as_ref() {
            return Err(BackupError::Stale);
        }
        // A confirmed upgrade is the only transition from a #41 history
        // without an index. Never recreate a lost index on an active source.
        if current == p.before {
            use meshed_protocol::backup::SourceMode;
            for (id, scope) in &p.scopes {
                if p.before
                    .sources
                    .get(id)
                    .is_some_and(|s| s.mode == SourceMode::Backup)
                    && p.after
                        .sources
                        .get(id)
                        .is_some_and(|s| s.mode == SourceMode::Sync)
                {
                    if !p.confirmation.access || (scope.tip.is_some() && !p.confirmation.history) {
                        return Err(BackupError::AccessDenied);
                    }
                    History::new(owner.state.join(format!("history-{id}")))
                        .initialize_backup_index(scope.tip.as_deref(), || {
                            check().map_err(|_| std::io::Error::other("lost upgrade exclusion"))
                        })
                        .await
                        .map_err(|_| BackupError::Unverified)?;
                }
            }
        }
        let detached = p.after.sources.len() < p.before.sources.len();
        if !detached {
            owner
                .publish(&tx.runner, p.after.revision, p.after.source_claims())
                .map_err(|_| BackupError::Conflict)?;
        }
        if let Some(paused) = &p.paused
            && current == p.before
        {
            store
                .commit_backups(&current, paused)
                .map_err(|_| BackupError::Io)?;
            current = self.enrollment.registry()?;
            if &current != paused {
                return Err(BackupError::Stale);
            }
        }
        for (id, identity) in &p.local {
            let b = p.after.bindings.get(&id.0).ok_or(BackupError::Invalid)?;
            crate::provision::pin_local(
                &owner.state,
                b,
                *identity,
                tx.permits
                    .iter()
                    .find(|guard| guard.matches(id))
                    .ok_or(BackupError::Conflict)?,
            )?;
        }
        for id in &p.affected {
            if !p.before.sources.contains_key(&id.0) && p.after.sources.contains_key(&id.0) {
                History::new(owner.state.join(format!("history-{}", id.0)))
                    .init()
                    .await
                    .map_err(|_| BackupError::Io)?;
            }
        }
        check()?;
        if !detached {
            owner
                .verify(&tx.runner, p.after.source_claims())
                .map_err(|_| BackupError::Conflict)?;
        }
        if current != p.after {
            store
                .commit_backups(&current, &p.after)
                .map_err(|_| BackupError::Io)?;
        }
        if self.enrollment.registry()? != p.after {
            return Err(BackupError::Stale);
        }
        // The replacement is journalled in the publication. Install it only
        // after the registry revision it belongs to is durable. A restart
        // retries the same exact path list before admitting another cycle.
        for (id, scope) in &p.scopes {
            if let Some(change) = &scope.replacement {
                check()?;
                History::new(owner.state.join(format!("history-{id}")))
                    .replace_exclusions(p.after.revision, change.previous, &change.paths)
                    .map_err(|_| BackupError::Unverified)?;
                if !p.after.sources.get(id).ok_or(BackupError::Invalid)?.paused {
                    self.refresh
                        .lock()
                        .map_err(|_| BackupError::Unavailable)?
                        .insert(RootId(id.clone()));
                }
            }
            if let Some(digest) = scope.rules {
                check()?;
                let source = p.after.sources.get(id).ok_or(BackupError::Invalid)?;
                let mut rules = policy(&p.after, source)?;
                History::new(owner.state.join(format!("history-{id}")))
                    .activate_rules(digest, &mut rules)
                    .map_err(|_| BackupError::Unverified)?;
            }
        }
        if detached {
            owner
                .publish(&tx.runner, p.after.revision, p.after.source_claims())
                .map_err(|_| BackupError::Conflict)?;
        }
        owner
            .verify(&tx.runner, p.after.source_claims())
            .map_err(|_| BackupError::Conflict)
    }
}
