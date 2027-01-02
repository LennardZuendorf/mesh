//! folder-backup/10. Creation is never repeated after an uncertain outcome.
use crate::{
    activation::BindingPermit,
    backup::{read_record, write_record},
    provider::{GitPolicy, Provider, Transfer, repository_name, validate_location},
};
use meshed_core::backup::transport::TransportTarget;
use meshed_protocol::{TargetId, backup::*};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub struct Provisioner {
    state: PathBuf,
    provider: Provider,
}

#[derive(Clone)]
pub struct ReadyTarget {
    pub remote_id: Option<u64>,
    pub identity: Option<(u64, u64)>,
    pub location: Location,
    pub device_ref: String,
    pub policy: GitPolicy,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Planned,
    Creating,
    Created,
    Ready,
    NeedsReview,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    binding: Binding,
    phase: Phase,
    creation_profile: Option<Profile>,
    remote_id: Option<u64>,
    local: Option<(u64, u64)>,
}

pub(crate) fn record_path(state: &Path, kind: &str, id: &TargetId) -> Result<PathBuf, BackupError> {
    if id.0.is_empty()
        || id.0.len() > 64
        || !id
            .0
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-')
    {
        return Err(BackupError::Invalid);
    }
    Ok(state.join(format!("{kind}-{}.json", id.0)))
}

fn path(state: &Path, b: &Binding, permit: &BindingPermit) -> Result<PathBuf, BackupError> {
    if !permit.matches(&b.binding_id) {
        return Err(BackupError::Unauthorized);
    }
    record_path(state, "provision", &b.binding_id)
}

impl Intent {
    fn check_profile(&self, p: &Profile, b: &Binding) -> Result<(), BackupError> {
        self.check(b)?;
        if self.phase != Phase::Created {
            return Ok(());
        }
        let original = self
            .creation_profile
            .as_ref()
            .ok_or(BackupError::IdentityMismatch)?;
        if p == original {
            return Ok(());
        }
        // A reviewed edit can change the label, limit or credential context.
        // It must independently pin the repository returned by the one POST.
        if p.revision.0 <= original.revision.0
            || b.profile_revision != p.revision
            || b.revision.0 <= self.binding.revision.0
            || b.remote_id.is_none()
        {
            return Err(BackupError::IdentityMismatch);
        }
        let mut allowed = original.clone();
        allowed.revision = p.revision;
        allowed.label.clone_from(&p.label);
        allowed.byte_limit = p.byte_limit;
        if crate::provider::replacing_grant(original, p)? {
            allowed.transport.clone_from(&p.transport);
            allowed.account.clone_from(&p.account);
        }
        if let (Account::Github { context, .. }, Account::Github { context: new, .. }) =
            (&mut allowed.account, &p.account)
        {
            context.clone_from(new);
        }
        if &allowed != p {
            return Err(BackupError::IdentityMismatch);
        }
        Ok(())
    }

    fn check(&self, b: &Binding) -> Result<(), BackupError> {
        let old = &self.binding;
        if old.binding_id != b.binding_id
            || old.source_id != b.source_id
            || old.location != b.location
            || old.device_ref != b.device_ref
            || old.owner != b.owner
            || old.profile_id != b.profile_id
            || b.remote_id.is_some() && b.remote_id != self.remote_id
        {
            return Err(BackupError::IdentityMismatch);
        }
        Ok(())
    }
}

pub(crate) fn uncertain_creation(state: &Path, b: &Binding) -> Result<bool, BackupError> {
    let file = record_path(state, "provision", &b.binding_id)?;
    let Some(record) = read_record::<Intent>(&file)? else {
        return Ok(false);
    };
    record.check(b)?;
    Ok(matches!(record.phase, Phase::Creating | Phase::NeedsReview) && record.remote_id.is_none())
}

/// Reconcile a binding with its durable provision record. A successful
/// creation pins an identity even before any upload can be verified.
pub(crate) fn checked_provision_id(
    state: &Path,
    p: &Profile,
    b: &Binding,
) -> Result<Option<u64>, BackupError> {
    let file = record_path(state, "provision", &b.binding_id)?;
    let Some(record) = read_record::<Intent>(&file)? else {
        return Ok(b.remote_id);
    };
    record.check_profile(p, b)?;
    if matches!(p.account, Account::Github { .. })
        && matches!(record.phase, Phase::Created | Phase::Ready)
        && record.remote_id.is_none()
    {
        return Err(BackupError::IdentityMismatch);
    }
    Ok(record.remote_id)
}

/// Read the identity pinned at enrollment even when the disk has moved.
pub(crate) fn checked_local_identity(state: &Path, b: &Binding) -> Result<(u64, u64), BackupError> {
    let file = record_path(state, "provision", &b.binding_id)?;
    let record = read_record::<Intent>(&file)?.ok_or(BackupError::IdentityMismatch)?;
    record.check(b)?;
    record.local.ok_or(BackupError::IdentityMismatch)
}

/// Persist the reviewed device and inode in the activation transaction.
/// A replacement location must receive a fresh binding.
pub fn pin_local(
    state: &Path,
    b: &Binding,
    identity: (u64, u64),
    permit: &BindingPermit,
) -> Result<(), BackupError> {
    let file = path(state, b, permit)?;
    if let Some(record) = read_record::<Intent>(&file)? {
        record.check(b)?;
        if record.local != Some(identity) {
            return Err(BackupError::IdentityMismatch);
        }
        return Ok(());
    }
    write_record(
        &file,
        &Intent {
            binding: b.clone(),
            phase: Phase::Planned,
            creation_profile: None,
            remote_id: None,
            local: Some(identity),
        },
    )
}

impl Provisioner {
    pub fn new(state: &Path, provider: Provider) -> Self {
        Self {
            state: state.to_owned(),
            provider,
        }
    }

    pub async fn ensure(
        &self,
        p: &Profile,
        b: &Binding,
        permit: &BindingPermit,
        source_revision: u64,
    ) -> Result<ReadyTarget, BackupError> {
        self.prepare(p, b, permit, None, source_revision).await
    }

    /// The caller must pass the tip from the reviewed enrollment. Never
    /// turn an absent existing ref into a request to create storage.
    pub async fn ensure_existing(
        &self,
        p: &Profile,
        b: &Binding,
        permit: &BindingPermit,
        approved_tip: &str,
        source_revision: u64,
    ) -> Result<ReadyTarget, BackupError> {
        if !matches!(approved_tip.len(), 40 | 64)
            || !approved_tip.bytes().all(|v| v.is_ascii_hexdigit())
            || approved_tip.bytes().all(|v| v == b'0')
        {
            return Err(BackupError::Invalid);
        }
        if matches!(p.account, Account::Github { .. }) && b.remote_id.is_none() {
            return Err(BackupError::Unverified);
        }
        self.prepare(p, b, permit, Some(approved_tip), source_revision)
            .await
    }

    async fn prepare(
        &self,
        p: &Profile,
        b: &Binding,
        permit: &BindingPermit,
        approved: Option<&str>,
        source_revision: u64,
    ) -> Result<ReadyTarget, BackupError> {
        let file = path(&self.state, b, permit)?;
        validate_location(p, &b.location)?;
        let github = matches!(p.account, Account::Github { .. });
        if github && !b.access.private {
            return Err(BackupError::Unverified);
        }
        let previous = read_record::<Intent>(&file)?;
        let mut record = previous.unwrap_or_else(|| Intent {
            binding: b.clone(),
            phase: Phase::Planned,
            creation_profile: None,
            remote_id: b.remote_id,
            local: None,
        });
        record.check_profile(p, b)?;
        if (p.transport == Transport::Local) != record.local.is_some() {
            return Err(BackupError::IdentityMismatch);
        }
        match record.phase {
            Phase::Creating | Phase::NeedsReview => {
                if record.phase == Phase::Creating {
                    record.phase = Phase::NeedsReview;
                    write_record(&file, &record)?;
                }
                return Err(BackupError::Unverified);
            }
            _ => {}
        }
        let mut access = self.provider.inspect_binding(p, b).await?;
        if github {
            check_readers(b, &access)?;
        }
        if github && record.remote_id.is_none() {
            if !access.missing {
                return Err(BackupError::Collision);
            }
            if !self.provider.can_create(p) {
                return Err(BackupError::AccessDenied);
            }
            let name = repository_name(p, &b.location)?;
            if record.phase != Phase::Planned
                || b.binding_id.0.len() != 32
                || !b
                    .binding_id
                    .0
                    .bytes()
                    .all(|v| v.is_ascii_hexdigit() && !v.is_ascii_uppercase())
                || name != format!("mesh-{}", b.binding_id.0)
            {
                return Err(BackupError::Invalid);
            }
            // Persist host/account constraints and exact name before any POST.
            self.provider.recheck_account(p).await?;
            record.binding = b.clone();
            record.creation_profile = Some(p.clone());
            record.phase = Phase::Creating;
            write_record(&file, &record)?;
            let id = match self.provider.create_private(p, name).await {
                Ok(id) => id,
                Err(_) => {
                    record.phase = Phase::NeedsReview;
                    write_record(&file, &record)?;
                    return Err(BackupError::Unverified);
                }
            };
            record.remote_id = Some(id);
            record.phase = Phase::Created;
            write_record(&file, &record)?;
            access = self.provider.inspect_binding(p, b).await?;
            check_readers(b, &access)?;
        }
        // A private repository can disappear from the API when access is
        // revoked. Keep its known ID pinned and never issue another create.
        if access.missing {
            return Err(BackupError::AccessDenied);
        }
        if access.repository_id != record.remote_id
            || access.identity != record.local
            || (github && access.private != Some(true))
        {
            return Err(BackupError::IdentityMismatch);
        }
        let ready = ReadyTarget {
            remote_id: record.remote_id,
            identity: record.local,
            location: b.location.clone(),
            device_ref: b.device_ref.clone(),
            policy: self
                .provider
                .bound_policy(p, b, record.remote_id, Some(source_revision))?,
        };
        if let Some(tip) = approved {
            let target = ready.clone().into_transport();
            let probe = Transfer::new(&self.state).await?;
            let found = probe
                .transport
                .read_device(&target)
                .await
                .map_err(|_| BackupError::Unavailable)?;
            if found.as_deref() != Some(tip) {
                return Err(BackupError::Stale);
            }
        } else if record.phase != Phase::Ready {
            self.provider
                .check_empty(p, &b.location, &b.device_ref, source_revision)
                .await?;
        }
        if record.phase != Phase::Ready {
            record.phase = Phase::Ready;
            write_record(&file, &record)?;
        }
        Ok(ready)
    }
}

pub(crate) fn check_readers(
    b: &Binding,
    access: &crate::provider::Access,
) -> Result<(), BackupError> {
    // Missing storage has no collaborator list yet. After creation we may
    // learn that the list is complete, but never silently add new readers.
    if access.readers.iter().any(|r| !b.access.readers.contains(r)) {
        return Err(BackupError::Unverified);
    }
    // Missing reader evidence can recover independently of a profile edit.
    // Withhold the upload and retry against the same reviewed policy.
    if !b.access.incomplete && access.incomplete {
        return Err(BackupError::Unavailable);
    }
    Ok(())
}

impl ReadyTarget {
    pub fn into_transport(self) -> TransportTarget {
        TransportTarget {
            network: self.policy.network,
            url: self.location.url,
            device_ref: self.device_ref,
            args: self.policy.args,
            env: self.policy.env,
            identity: self.identity,
        }
    }
}

/// Read-only sessions must verify provider identity and any recovery evidence
/// separately. Constructing a transport never provisions or authorizes a write.
pub fn transport_target(
    provider: &Provider,
    p: &Profile,
    b: &Binding,
    source_revision: Option<u64>,
) -> Result<TransportTarget, BackupError> {
    if p.profile_id != b.profile_id || p.revision != b.profile_revision || p.owner != b.owner {
        return Err(BackupError::IdentityMismatch);
    }
    let policy = provider.bound_policy(p, b, b.remote_id, source_revision)?;
    let identity = if p.transport == Transport::Local {
        Some(crate::provider::local_repository(Path::new(
            &b.location.url,
        ))?)
    } else {
        None
    };
    Ok(ReadyTarget {
        location: b.location.clone(),
        device_ref: b.device_ref.clone(),
        identity,
        policy,
        remote_id: b.remote_id,
    }
    .into_transport())
}
