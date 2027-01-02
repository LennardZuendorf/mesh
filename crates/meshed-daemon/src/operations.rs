//! Durable idempotency receipts. The runtime lock and actor serialize access.
use crate::restore::{PreparedRestore, RestoreRequest};
use meshed_core::backup::read::Version;
use meshed_protocol::{
    ApiErrorV1, ClientId, CommandV1, IdempotencyKey, OperationId, OperationSnapshot,
    OperationState,
    backup::{BackupCommand, FileCommand},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const MAX_BYTES: usize = 8 * 1024 * 1024;
const TERMINAL_RESERVE: usize = 64 * 1024;
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    client: ClientId,
    key: IdempotencyKey,
    command: CommandV1,
    operation: OperationSnapshot,
    #[serde(default = "legacy_uncertain")]
    uncertain: bool,
    #[serde(default)]
    publication: Option<PublicationPin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backup: Option<Box<crate::activation::Publication>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    restore_pin: Option<[u8; 32]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output_pin: Option<OutputPin>,
}
impl Record {
    fn restore_request(&self) -> Option<RestoreRequest<'_>> {
        let CommandV1::Backup(BackupCommand::Files(files)) = &self.command else {
            return None;
        };
        let FileCommand::ApplyRestore(confirmation) = files.as_ref() else {
            return None;
        };
        Some(RestoreRequest {
            id: &self.operation.operation_id,
            client: &self.client,
            key: &self.key,
            confirmation,
        })
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputPin {
    revision: u64,
    version: Option<Version>,
}

impl OutputPin {
    fn matches_command(&self, command: &CommandV1) -> bool {
        let CommandV1::Backup(BackupCommand::Files(files)) = command else {
            return false;
        };
        match files.as_ref() {
            FileCommand::Export { .. } => true,
            FileCommand::Extract { selection, .. } => self
                .version
                .as_ref()
                .is_some_and(|v| selection.version.as_ref().is_none_or(|id| id == &v.commit)),
            _ => false,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicationPin {
    before_revision: u64,
    before_digest: String,
    after_revision: u64,
    after_digest: String,
}
impl PublicationPin {
    fn matches_command(&self, command: &CommandV1) -> bool {
        if self.before_revision.checked_add(1) != Some(self.after_revision) {
            return false;
        }
        match command {
            CommandV1::Pause { .. } | CommandV1::Resume { .. } => true,
            CommandV1::ApplyTargets {
                expected_revision, ..
            }
            | CommandV1::ApplyEnrollment {
                expected_revision, ..
            } => expected_revision.0 == self.before_revision,
            _ => false,
        }
    }
}
fn legacy_uncertain() -> bool {
    true
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Data {
    version: u8,
    records: Vec<Record>,
    // Decisions finish in the source manifest. Only the binding belongs
    // here, never the contents of a proposed file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    decisions: Vec<DecisionKey>,
    #[serde(default)]
    recovery_required: bool,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionKey {
    client: ClientId,
    key: IdempotencyKey,
    payload: String,
}

pub enum Begin {
    New(OperationSnapshot),
    Existing(OperationSnapshot),
}
pub struct OperationStore {
    path: PathBuf,
    data: Data,
    poisoned: bool,
}
impl OperationStore {
    pub fn create(path: &Path) -> Result<Self, ApiErrorV1> {
        validate_parent(path)?;
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .map_err(|_| ApiErrorV1::Internal)?;
        file.sync_all().map_err(|_| ApiErrorV1::Internal)?;
        let mut store = Self {
            path: path.into(),
            data: Data {
                version: 2,
                records: Vec::new(),
                decisions: Vec::new(),
                recovery_required: false,
            },
            poisoned: false,
        };
        store.persist()?;
        Ok(store)
    }
    pub fn open(path: &Path) -> Result<Self, ApiErrorV1> {
        validate_parent(path)?;
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| ApiErrorV1::Internal)?;
        validate_file(&file.metadata().map_err(|_| ApiErrorV1::Internal)?)?;
        let mut bytes = Vec::new();
        Read::by_ref(&mut file)
            .take((MAX_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| ApiErrorV1::Internal)?;
        if bytes.len() > MAX_BYTES {
            return Err(ApiErrorV1::Capacity);
        }
        let strict: meshed_protocol::StrictValue =
            serde_json::from_slice(&bytes).map_err(|_| ApiErrorV1::Internal)?;
        let mut data: Data = serde_json::from_value(strict.0).map_err(|_| ApiErrorV1::Internal)?;
        if data.version != 1 && data.version != 2 {
            return Err(ApiErrorV1::Internal);
        }
        let legacy = data.version == 1;
        let mut ids = std::collections::HashSet::new();
        let mut keys = std::collections::HashSet::new();
        for binding in &data.decisions {
            if validate_key(&binding.client, &binding.key).is_err()
                || binding.payload.len() != 64
                || !binding.payload.bytes().all(|b| b.is_ascii_hexdigit())
                || !keys.insert((binding.client.0.clone(), binding.key.0.clone()))
            {
                return Err(ApiErrorV1::Internal);
            }
        }
        for record in &mut data.records {
            if !ids.insert(record.operation.operation_id.0.clone())
                || !keys.insert((record.client.0.clone(), record.key.0.clone()))
            {
                return Err(ApiErrorV1::Internal);
            }
            if let Some(plan) = &record.backup
                && (record.publication.is_some()
                    || !matches!(
                        record.operation.state,
                        OperationState::Running | OperationState::Blocked
                    )
                    || record.command
                        != CommandV1::Backup(meshed_protocol::backup::BackupCommand::Confirm(
                            plan.confirmation.clone(),
                        ))
                    || plan.validate().is_err())
            {
                return Err(ApiErrorV1::Internal);
            }
            // Only a registry mutation that crossed the publication boundary can
            // carry pins. Never resolve interrupted Git work from registry state.
            if record.publication.as_ref().is_some_and(|pin| {
                record.operation.state == OperationState::Pending
                    || !pin.matches_command(&record.command)
            }) {
                return Err(ApiErrorV1::Internal);
            }
            if let Some(pin) = &record.output_pin {
                if legacy
                    || record.uncertain
                    || record.operation.state == OperationState::Pending
                    || record.restore_pin.is_some()
                    || !pin.matches_command(&record.command)
                {
                    return Err(ApiErrorV1::Internal);
                }
                // Exclusive output may already exist. Never repeat the write
                // or infer success from the path. No enrolled root was edited.
                if record.operation.state == OperationState::Running {
                    record.operation.state = OperationState::Blocked;
                    record.operation.result =
                        Some(serde_json::json!({"reason":"interrupted; inspect output"}));
                }
            } else if record.operation.state == OperationState::Pending
                && !legacy
                && !record.uncertain
            {
                record.operation.state = OperationState::Failed;
                record.operation.result =
                    Some(serde_json::json!({"reason":"interrupted before execution"}));
            } else if matches!(
                record.operation.state,
                OperationState::Pending | OperationState::Running
            ) {
                record.uncertain = true;
                record.operation.state = OperationState::Blocked;
                record.operation.result =
                    Some(serde_json::json!({"reason":"interrupted; inspection required"}));
            }
            // Older stores may lack the summary flag. Never clear a recorded
            // recovery requirement or ignore an individual uncertain receipt.
            data.recovery_required |=
                record.uncertain && record.operation.state == OperationState::Blocked;
        }
        data.version = 2;
        let mut store = Self {
            path: path.into(),
            data,
            poisoned: false,
        };
        store.persist()?;
        Ok(store)
    }
    fn decision(&self, client: &ClientId, key: &IdempotencyKey) -> Option<&str> {
        self.data
            .decisions
            .iter()
            .find(|d| &d.client == client && &d.key == key)
            .map(|d| d.payload.as_str())
    }

    pub(crate) fn reserve_identity(
        &mut self,
        client: &ClientId,
        key: &IdempotencyKey,
        payload: &str,
    ) -> Result<(), ApiErrorV1> {
        if payload.len() != 64 || !payload.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ApiErrorV1::InvalidRequest);
        }
        // Keep the durable decision format compatible with older daemons.
        // Only the daemon adds the domain, before it stores any client digest.
        let payload = crate::sync_cycle::digest(("identity-mutation-v1", payload))
            .map_err(|_| ApiErrorV1::InvalidRequest)?;
        self.reserve_decision(client, key, payload)
    }

    /// Reserve before handing off to the source runner. Exact retries may
    /// resume an interrupted write or replay a completed source receipt.
    pub(crate) fn reserve_decision(
        &mut self,
        client: &ClientId,
        key: &IdempotencyKey,
        payload: String,
    ) -> Result<(), ApiErrorV1> {
        if self.poisoned || self.data.recovery_required {
            return Err(ApiErrorV1::Internal);
        }
        validate_key(client, key)?;
        if let Some(previous) = self.decision(client, key) {
            return if previous == payload {
                Ok(())
            } else {
                Err(ApiErrorV1::IdempotencyConflict)
            };
        }
        if self
            .data
            .records
            .iter()
            .any(|r| &r.client == client && &r.key == key)
        {
            return Err(ApiErrorV1::IdempotencyConflict);
        }
        let mut candidate = self.data.clone();
        candidate.decisions.push(DecisionKey {
            client: client.clone(),
            key: key.clone(),
            payload,
        });
        check_capacity(&candidate)?;
        self.data = candidate;
        self.persist()
    }

    pub fn replay(
        &self,
        client: &ClientId,
        key: &IdempotencyKey,
        command: &CommandV1,
    ) -> Result<Option<OperationSnapshot>, ApiErrorV1> {
        if self.poisoned {
            return Err(ApiErrorV1::Internal);
        }
        if self.decision(client, key).is_some() {
            return Err(ApiErrorV1::IdempotencyConflict);
        }
        match self
            .data
            .records
            .iter()
            .find(|r| &r.client == client && &r.key == key)
        {
            Some(record) if &record.command == command => Ok(Some(record.operation.clone())),
            Some(_) => Err(ApiErrorV1::IdempotencyConflict),
            None => Ok(None),
        }
    }
    pub fn begin(
        &mut self,
        client: &ClientId,
        key: &IdempotencyKey,
        command: &CommandV1,
    ) -> Result<Begin, ApiErrorV1> {
        self.begin_with(client, key, command, |_| Ok(()))
    }

    /// Check the full recovery record before admitting a request. A rejected
    /// plan must leave neither a pending receipt nor a reserved retry key.
    fn begin_with(
        &mut self,
        client: &ClientId,
        key: &IdempotencyKey,
        command: &CommandV1,
        prepare: impl FnOnce(&mut Record) -> Result<(), ApiErrorV1>,
    ) -> Result<Begin, ApiErrorV1> {
        if self.poisoned {
            return Err(ApiErrorV1::Internal);
        }
        validate_key(client, key)?;
        if self.decision(client, key).is_some() {
            return Err(ApiErrorV1::IdempotencyConflict);
        }
        if let Some(record) = self
            .data
            .records
            .iter()
            .find(|r| &r.client == client && &r.key == key)
        {
            return if &record.command == command {
                Ok(Begin::Existing(record.operation.clone()))
            } else {
                Err(ApiErrorV1::IdempotencyConflict)
            };
        }
        if self.data.recovery_required {
            return Err(ApiErrorV1::Internal);
        }
        let mut random = [0u8; 16];
        File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut random))
            .map_err(|_| ApiErrorV1::Internal)?;
        let id = random
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        if self
            .data
            .records
            .iter()
            .any(|r| r.operation.operation_id.0 == id)
        {
            return Err(ApiErrorV1::Internal);
        }
        let operation = OperationSnapshot {
            operation_id: OperationId(id),
            state: OperationState::Pending,
            result: None,
        };
        let mut record = Record {
            client: client.clone(),
            key: key.clone(),
            command: command.clone(),
            operation,
            uncertain: false,
            publication: None,
            backup: None,
            restore_pin: None,
            output_pin: None,
        };
        prepare(&mut record)?;
        let operation = record.operation.clone();
        let mut candidate = self.data.clone();
        candidate.records.push(record);
        check_capacity(&candidate)?;
        self.data = candidate;
        self.persist()?;
        Ok(Begin::New(operation))
    }

    /// Persist the exact source version alongside the original request,
    /// including when the client selected the latest version implicitly.
    pub fn begin_output(
        &mut self,
        client: &ClientId,
        key: &IdempotencyKey,
        command: &CommandV1,
        revision: u64,
        version: Option<&Version>,
    ) -> Result<Begin, ApiErrorV1> {
        let pin = OutputPin {
            revision,
            version: version.cloned(),
        };
        if !pin.matches_command(command) {
            return Err(ApiErrorV1::InvalidRequest);
        }
        self.begin_with(client, key, command, |record| {
            record.operation.state = OperationState::Running;
            record.output_pin = Some(pin);
            Ok(())
        })
    }

    pub(crate) fn begin_backup(
        &mut self,
        client: &ClientId,
        key: &IdempotencyKey,
        command: &CommandV1,
        plan: &crate::activation::Publication,
    ) -> Result<Begin, ApiErrorV1> {
        self.begin_with(client, key, command, |record| {
            if record.command
                != CommandV1::Backup(BackupCommand::Confirm(plan.confirmation.clone()))
            {
                return Err(ApiErrorV1::InvalidRequest);
            }
            record.operation.state = OperationState::Running;
            record.backup = Some(Box::new(plan.clone()));
            Ok(())
        })
    }

    pub(crate) fn interrupted_backups(&self) -> Vec<(OperationId, crate::activation::Publication)> {
        self.data
            .records
            .iter()
            .filter(|r| r.uncertain)
            .filter_map(|r| {
                r.backup
                    .as_deref()
                    .map(|p| (r.operation.operation_id.clone(), p.clone()))
            })
            .collect()
    }

    /// Bind the reviewed selection and file fingerprints to this exact request
    /// before the first capture. The journal alone cannot authorize recovery.
    pub(crate) fn begin_restore(
        &mut self,
        client: &ClientId,
        key: &IdempotencyKey,
        command: &CommandV1,
        tx: &PreparedRestore,
    ) -> Result<Begin, ApiErrorV1> {
        self.begin_with(client, key, command, |record| {
            let request = record.restore_request().ok_or(ApiErrorV1::InvalidRequest)?;
            record.restore_pin = Some(tx.pin(&request).map_err(|_| ApiErrorV1::InvalidRequest)?);
            record.operation.state = OperationState::Running;
            Ok(())
        })
    }

    pub(crate) fn finish_restore(
        &mut self,
        id: &OperationId,
        state: OperationState,
        result: serde_json::Value,
        tx: &PreparedRestore,
    ) -> Result<OperationSnapshot, ApiErrorV1> {
        if state == OperationState::Blocked && tx.exchange_started() {
            let record = self
                .data
                .records
                .iter_mut()
                .find(|r| {
                    &r.operation.operation_id == id
                        && r.operation.state == OperationState::Running
                        && r.restore_pin.is_some()
                })
                .ok_or(ApiErrorV1::InvalidRequest)?;
            record.uncertain = true;
            self.data.recovery_required = true;
        }
        self.finish(id, state, Some(result))
    }

    pub(crate) async fn recover_restores(
        &mut self,
        service: &crate::activation::Activation,
        runner: &meshed_core::LockGuard,
        registry: &crate::registry::Registry,
    ) -> Result<(), ApiErrorV1> {
        if self.poisoned {
            return Err(ApiErrorV1::Internal);
        }
        let mut changed = false;
        for record in &mut self.data.records {
            if record.uncertain
                && record.operation.state == OperationState::Blocked
                && let Some(pin) = record.restore_pin
                && let Some(request) = record.restore_request()
                && let Ok(result) = request.prove_saved(service, runner, registry, pin).await
            {
                record.operation.state = OperationState::Succeeded;
                record.operation.result = Some(result);
                record.uncertain = false;
                changed = true;
            }
        }
        if changed {
            self.data.recovery_required = self
                .data
                .records
                .iter()
                .any(|r| r.uncertain && r.operation.state == OperationState::Blocked);
            self.persist()?;
        }
        Ok(())
    }

    pub(crate) fn complete_backup(
        &mut self,
        id: &OperationId,
        result: serde_json::Value,
    ) -> Result<OperationSnapshot, ApiErrorV1> {
        let r = self
            .data
            .records
            .iter_mut()
            .find(|r| &r.operation.operation_id == id)
            .ok_or(ApiErrorV1::InvalidRequest)?;
        if r.backup.is_none() {
            return Err(ApiErrorV1::InvalidRequest);
        }
        r.backup = None;
        r.uncertain = false;
        r.operation.state = OperationState::Running;
        self.data.recovery_required = self
            .data
            .records
            .iter()
            .any(|r| r.uncertain && r.operation.state == OperationState::Blocked);
        self.finish(id, OperationState::Succeeded, Some(result))
    }

    pub fn mark_running(&mut self, id: &OperationId) -> Result<OperationSnapshot, ApiErrorV1> {
        if self.poisoned {
            return Err(ApiErrorV1::Internal);
        }
        let record = self
            .data
            .records
            .iter_mut()
            .find(|r| &r.operation.operation_id == id)
            .ok_or(ApiErrorV1::InvalidRequest)?;
        if record.operation.state != OperationState::Pending {
            return Err(ApiErrorV1::InvalidRequest);
        }
        record.operation.state = OperationState::Running;
        let operation = record.operation.clone();
        self.persist()?;
        Ok(operation)
    }
    /// Persist exact before/after pins while holding runner and registry exclusion, before publication.
    pub fn pin_registry_publication(
        &mut self,
        id: &OperationId,
        before: &serde_json::Value,
        after: &serde_json::Value,
    ) -> Result<(), ApiErrorV1> {
        if self.poisoned {
            return Err(ApiErrorV1::Internal);
        }
        let before_registry = crate::registry::Registry::parse(
            &serde_json::to_vec(before).map_err(|_| ApiErrorV1::InvalidRequest)?,
        )
        .map_err(|_| ApiErrorV1::InvalidRequest)?;
        let after_registry = crate::registry::Registry::parse(
            &serde_json::to_vec(after).map_err(|_| ApiErrorV1::InvalidRequest)?,
        )
        .map_err(|_| ApiErrorV1::InvalidRequest)?;
        let record = self
            .data
            .records
            .iter_mut()
            .find(|r| &r.operation.operation_id == id)
            .ok_or(ApiErrorV1::InvalidRequest)?;
        if !matches!(
            record.operation.state,
            OperationState::Pending | OperationState::Running
        ) || record.publication.is_some()
        {
            return Err(ApiErrorV1::InvalidRequest);
        }
        let mut expected = before_registry.clone();
        expected.revision = after_registry.revision;
        match &record.command {
            CommandV1::Pause { repo_id } | CommandV1::Resume { repo_id } => {
                let paused = matches!(record.command, CommandV1::Pause { .. });
                expected
                    .repositories
                    .get_mut(&repo_id.0)
                    .ok_or(ApiErrorV1::InvalidRequest)?
                    .paused = paused;
            }
            CommandV1::ApplyTargets { repo_id, .. } => {
                let targets = after_registry
                    .repositories
                    .get(&repo_id.0)
                    .ok_or(ApiErrorV1::InvalidRequest)?
                    .targets
                    .clone();
                expected
                    .repositories
                    .get_mut(&repo_id.0)
                    .ok_or(ApiErrorV1::InvalidRequest)?
                    .targets = targets;
            }
            CommandV1::ApplyEnrollment { .. } => {
                let added: Vec<_> = after_registry
                    .repositories
                    .iter()
                    .filter(|(id, _)| !before_registry.repositories.contains_key(*id))
                    .collect();
                if added.len() != 1 || !added[0].1.paused {
                    return Err(ApiErrorV1::InvalidRequest);
                }
                expected
                    .repositories
                    .insert(added[0].0.clone(), added[0].1.clone());
            }
            _ => return Err(ApiErrorV1::InvalidRequest),
        }
        if expected != after_registry {
            return Err(ApiErrorV1::InvalidRequest);
        }
        let pin = PublicationPin {
            before_revision: before_registry.revision,
            before_digest: registry_digest(&before_registry)?,
            after_revision: after_registry.revision,
            after_digest: registry_digest(&after_registry)?,
        };
        if !pin.matches_command(&record.command) {
            return Err(ApiErrorV1::InvalidRequest);
        }
        record.operation.state = OperationState::Running;
        record.publication = Some(pin);
        self.persist()
    }
    /// Identify only exact pinned before/after matches while the caller holds the original exclusions.
    pub fn recoverable_registry_publications(
        &self,
        observed: &serde_json::Value,
    ) -> Result<Vec<OperationId>, ApiErrorV1> {
        let registry = crate::registry::Registry::parse(
            &serde_json::to_vec(observed).map_err(|_| ApiErrorV1::InvalidRequest)?,
        )
        .map_err(|_| ApiErrorV1::InvalidRequest)?;
        let digest = registry_digest(&registry)?;
        Ok(self
            .data
            .records
            .iter()
            .filter(|r| {
                r.uncertain
                    && r.operation.state == OperationState::Blocked
                    && r.publication.as_ref().is_some_and(|p| {
                        (p.after_revision == registry.revision && p.after_digest == digest)
                            || (p.before_revision == registry.revision && p.before_digest == digest)
                    })
            })
            .map(|r| r.operation.operation_id.clone())
            .collect())
    }
    /// Resolve a pinned publication only after the caller rereads and reconciles registry status under the original exclusions.
    pub fn recover_registry_publication(
        &mut self,
        id: &OperationId,
        observed: &serde_json::Value,
    ) -> Result<OperationSnapshot, ApiErrorV1> {
        if self.poisoned {
            return Err(ApiErrorV1::Internal);
        }
        let observed = crate::registry::Registry::parse(
            &serde_json::to_vec(observed).map_err(|_| ApiErrorV1::InvalidRequest)?,
        )
        .map_err(|_| ApiErrorV1::InvalidRequest)?;
        let record = self
            .data
            .records
            .iter_mut()
            .find(|r| &r.operation.operation_id == id)
            .ok_or(ApiErrorV1::InvalidRequest)?;
        let pin = record
            .publication
            .as_ref()
            .ok_or(ApiErrorV1::InvalidRequest)?;
        if !record.uncertain || record.operation.state != OperationState::Blocked {
            return Err(ApiErrorV1::InvalidRequest);
        }
        let digest = registry_digest(&observed)?;
        let published = pin.after_revision == observed.revision && pin.after_digest == digest;
        let untouched = pin.before_revision == observed.revision && pin.before_digest == digest;
        if !published && !untouched {
            return Err(ApiErrorV1::InvalidRequest);
        }
        record.uncertain = false;
        record.operation.state = if published {
            OperationState::Succeeded
        } else {
            OperationState::Failed
        };
        record.operation.result = Some(
            serde_json::json!({"revision":observed.revision,"recovered":true,"published":published}),
        );
        let operation = record.operation.clone();
        self.data.recovery_required = self
            .data
            .records
            .iter()
            .any(|r| r.uncertain && r.operation.state == OperationState::Blocked);
        self.persist()?;
        Ok(operation)
    }
    /// Finish an admitted operation once; unknown or already-terminal IDs are left unchanged.
    pub fn finish_if_running(
        &mut self,
        id: &OperationId,
        state: OperationState,
        result: Option<serde_json::Value>,
    ) -> Result<bool, ApiErrorV1> {
        if self.poisoned {
            return Err(ApiErrorV1::Internal);
        }
        let Some(record) = self
            .data
            .records
            .iter()
            .find(|r| &r.operation.operation_id == id)
        else {
            return Ok(false);
        };
        if !matches!(record.command, CommandV1::SyncNow { .. })
            || !matches!(
                record.operation.state,
                OperationState::Pending | OperationState::Running
            )
        {
            return Ok(false);
        }
        self.finish(id, state, result)?;
        Ok(true)
    }
    pub fn finish(
        &mut self,
        id: &OperationId,
        state: OperationState,
        result: Option<serde_json::Value>,
    ) -> Result<OperationSnapshot, ApiErrorV1> {
        if self.poisoned {
            return Err(ApiErrorV1::Internal);
        }
        if !matches!(
            state,
            OperationState::Succeeded | OperationState::Failed | OperationState::Blocked
        ) {
            return Err(ApiErrorV1::InvalidRequest);
        }
        if serde_json::to_vec(&result)
            .map_err(|_| ApiErrorV1::InvalidRequest)?
            .len()
            > TERMINAL_RESERVE
        {
            return Err(ApiErrorV1::Capacity);
        }
        let mut candidate = self.data.clone();
        let record = candidate
            .records
            .iter_mut()
            .find(|r| &r.operation.operation_id == id)
            .ok_or(ApiErrorV1::InvalidRequest)?;
        if !matches!(
            record.operation.state,
            OperationState::Pending | OperationState::Running
        ) {
            return Err(ApiErrorV1::InvalidRequest);
        }
        record.operation.state = state;
        record.operation.result = result;
        let operation = record.operation.clone();
        // Scheduler keys are internal and never retried after completion. Preserve all
        // unresolved and externally authenticated receipts for recovery and replay.
        let completed = candidate
            .records
            .iter()
            .filter(|r| {
                r.client.0 == "daemon-scheduler"
                    && !r.uncertain
                    && matches!(
                        r.operation.state,
                        OperationState::Succeeded
                            | OperationState::Failed
                            | OperationState::Blocked
                    )
            })
            .count();
        let mut remove = completed.saturating_sub(64);
        candidate.records.retain(|r| {
            if remove > 0
                && r.client.0 == "daemon-scheduler"
                && !r.uncertain
                && matches!(
                    r.operation.state,
                    OperationState::Succeeded | OperationState::Failed | OperationState::Blocked
                )
            {
                remove -= 1;
                false
            } else {
                true
            }
        });
        check_capacity(&candidate)?;
        self.data = candidate;
        self.persist()?;
        Ok(operation)
    }
    pub fn recovery_required(&self) -> bool {
        self.data.recovery_required
    }
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }
    pub fn get(&self, client: &ClientId, id: &OperationId) -> Option<OperationSnapshot> {
        self.data
            .records
            .iter()
            .find(|r| &r.client == client && &r.operation.operation_id == id)
            .map(|r| r.operation.clone())
    }
    fn persist(&mut self) -> Result<(), ApiErrorV1> {
        let result = self.persist_inner();
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn persist_inner(&self) -> Result<(), ApiErrorV1> {
        validate_parent(&self.path)?;
        let metadata = fs::symlink_metadata(&self.path).map_err(|_| ApiErrorV1::Internal)?;
        validate_file(&metadata)?;
        let bytes = serde_json::to_vec(&self.data).map_err(|_| ApiErrorV1::Internal)?;
        if bytes.len() > MAX_BYTES {
            return Err(ApiErrorV1::Capacity);
        }
        let parent = self.path.parent().ok_or(ApiErrorV1::Internal)?;
        let mut random = [0u8; 16];
        File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut random))
            .map_err(|_| ApiErrorV1::Internal)?;
        let temp = parent.join(format!(
            ".operations-{}",
            random
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        ));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temp)
            .map_err(|_| ApiErrorV1::Internal)?;
        let result = (|| {
            file.write_all(&bytes)
                .and_then(|_| file.sync_all())
                .map_err(|_| ApiErrorV1::Internal)?;
            let current = fs::symlink_metadata(&self.path).map_err(|_| ApiErrorV1::Internal)?;
            if (metadata.dev(), metadata.ino()) != (current.dev(), current.ino()) {
                return Err(ApiErrorV1::Internal);
            }
            fs::rename(&temp, &self.path).map_err(|_| ApiErrorV1::Internal)?;
            File::open(parent)
                .and_then(|f| f.sync_all())
                .map_err(|_| ApiErrorV1::Internal)
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }
}
fn validate_parent(path: &Path) -> Result<(), ApiErrorV1> {
    let meta = fs::symlink_metadata(path.parent().ok_or(ApiErrorV1::Internal)?)
        .map_err(|_| ApiErrorV1::Internal)?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err(ApiErrorV1::Internal);
    }
    Ok(())
}
fn validate_file(meta: &fs::Metadata) -> Result<(), ApiErrorV1> {
    if !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o7777 != 0o600
        || meta.nlink() != 1
    {
        return Err(ApiErrorV1::Internal);
    }
    Ok(())
}

fn validate_key(client: &ClientId, key: &IdempotencyKey) -> Result<(), ApiErrorV1> {
    if client.0.is_empty() || client.0.len() > 256 || key.0.is_empty() || key.0.len() > 256 {
        return Err(ApiErrorV1::InvalidRequest);
    }
    Ok(())
}

fn check_capacity(data: &Data) -> Result<(), ApiErrorV1> {
    let encoded = serde_json::to_vec(data)
        .map_err(|_| ApiErrorV1::Internal)?
        .len();
    let pending = data
        .records
        .iter()
        .filter(|r| {
            matches!(
                r.operation.state,
                OperationState::Pending | OperationState::Running
            )
        })
        .count();
    if pending
        .checked_mul(TERMINAL_RESERVE)
        .and_then(|reserved| encoded.checked_add(reserved))
        .is_none_or(|size| size > MAX_BYTES)
    {
        return Err(ApiErrorV1::Capacity);
    }
    Ok(())
}

fn registry_digest(registry: &crate::registry::Registry) -> Result<String, ApiErrorV1> {
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(registry).map_err(|_| ApiErrorV1::Internal)?;
    Ok(Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}
