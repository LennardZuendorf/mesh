use meshed_core::backup::{history::History, transport::Transport};
use meshed_protocol::backup::BackupError;
use std::path::Path;

/// A network process may run only in a fresh private bare repository.
/// A fetch batch and a publication never share an object database.
pub(crate) struct Transfer {
    _scratch: tempfile::TempDir,
    pub(super) path: std::path::PathBuf,
    pub(crate) history: History,
    pub(crate) transport: Transport,
}

impl Transfer {
    pub(crate) async fn new(state: &Path) -> Result<Self, BackupError> {
        use std::os::unix::fs::PermissionsExt;
        let scratch = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(state)
            .map_err(|_| BackupError::Io)?;
        let path = scratch.path().join("transfer.git");
        let history = History::new(&path);
        history.init().await.map_err(|_| BackupError::Io)?;
        Ok(Self {
            _scratch: scratch,
            history,
            transport: Transport::new(&path),
            path,
        })
    }

    pub(crate) async fn publication(
        state: &Path,
        device: &History,
        commit: &str,
    ) -> Result<Self, BackupError> {
        let transfer = Self::new(state).await?;
        device
            .copy_commit_to(commit, &transfer.history)
            .await
            .map_err(|_| BackupError::Unverified)?;
        Ok(transfer)
    }
}

/// Trusted review inputs for one existing repository target. Never serialized
/// as an enrollment or accepted as a change to the running scheduler.
#[derive(Clone)]
pub struct ReviewedBranch {
    pub binding: meshed_protocol::backup::Binding,
    pub generation: u64,
    pub source_revision: u64,
    pub tip: String,
}

impl super::Provider {
    /// Check only a previously reviewed transfer. The caller supplies the
    /// configured target and current saved profile independently of the review.
    /// No source path, registry mutation, provisioning or push is involved.
    pub async fn preflight_branch(
        &self,
        source: &meshed_protocol::RootId,
        source_revision: u64,
        target: &crate::registry::Target,
        profile: &meshed_protocol::backup::Profile,
        reviewed: &ReviewedBranch,
    ) -> Result<(), BackupError> {
        use meshed_core::backup::transport::TransportError;
        use meshed_protocol::backup::{Account, Transport};
        let b = &reviewed.binding;
        let Transport::Isolated { grant } = &profile.transport else {
            return Err(BackupError::SignInRequired);
        };
        meshed_core::targets::validate_target_fields(&target.id, &target.url, &target.target_ref)
            .map_err(|_| BackupError::Invalid)?;
        if !target.enabled
            || b.source_id != *source
            || source_revision == 0
            || reviewed.source_revision != source_revision
            || b.binding_id.0 != target.id
            || b.device_ref != target.target_ref
            || b.location.url != target.url
            || grant.generation != reviewed.generation
            || !b.access.reviewed
            || !matches!(reviewed.tip.len(), 40 | 64)
            || !reviewed.tip.bytes().all(|c| c.is_ascii_hexdigit())
            || !reviewed.tip.bytes().any(|c| c != b'0')
        {
            return Err(BackupError::IdentityMismatch);
        }
        let github = matches!(profile.account, Account::Github { .. });
        if github && (!b.access.private || b.remote_id.is_none_or(|id| id == 0))
            || !github && b.remote_id.is_some()
        {
            return Err(BackupError::Unverified);
        }
        super::private_dir(&self.storage)?;
        let access = self.inspect_binding(profile, b).await?;
        if github {
            crate::provision::check_readers(b, &access)?;
            if access.private != Some(true) || access.repository_id != b.remote_id {
                return Err(BackupError::IdentityMismatch);
            }
        }
        let wire = crate::provision::transport_target(self, profile, b, Some(source_revision))?;
        let transfer = Transfer::new(&self.storage).await?;
        transfer
            .transport
            .fetch(&wire, &reviewed.tip)
            .await
            .map_err(|error| match error {
                TransportError::Changed => BackupError::Stale,
                TransportError::Denied => BackupError::AccessDenied,
                TransportError::Invalid => BackupError::Unverified,
                TransportError::HistoryCapacity => BackupError::Capacity,
                TransportError::Unavailable => BackupError::Unavailable,
            })
    }
}

use crate::isolation::{self, Job, Operation};
use meshed_core::backup::transport::{
    Exchange, ExchangeResult, NetworkPort, Received, TransportError,
};
use meshed_protocol::backup::{Account, Binding, GithubAuthority, Location, Profile};

/// Unbundled installations retain their existing policy. A damaged bundle
/// cannot silently turn a managed job back into host Git.
pub(super) fn packaged(provider: &super::Provider, p: &Profile) -> Result<bool, BackupError> {
    let meshed_protocol::backup::Transport::Isolated { grant } = &p.transport else {
        return Ok(false);
    };
    if !matches!(p.account, Account::Github { .. })
        || matches!(grant.api, Some(GithubAuthority::Container { .. }))
    {
        return Ok(false);
    }
    package_policy(
        isolation::bundled_tool("git"),
        provider.requires_package(p)?,
    )
}

pub(super) fn package_policy(
    tool: Result<std::path::PathBuf, isolation::Error>,
    required: bool,
) -> Result<bool, BackupError> {
    match tool {
        Ok(_) => Ok(true),
        Err(isolation::Error::MissingPackage) if required => Err(BackupError::Unsupported),
        Err(isolation::Error::MissingPackage) => Ok(false),
        Err(_) => Err(BackupError::Unavailable),
    }
}

pub(super) struct Network(
    pub super::Provider,
    pub Profile,
    pub Binding,
    pub Option<u64>,
);

fn transport_error(e: isolation::Error) -> TransportError {
    match e {
        isolation::Error::HistoryCapacity => TransportError::HistoryCapacity,
        isolation::Error::Changed => TransportError::Changed,
        isolation::Error::Denied => TransportError::Denied,
        isolation::Error::Invalid => TransportError::Invalid,
        _ => TransportError::Unavailable,
    }
}
async fn job(
    provider: &super::Provider,
    p: &Profile,
    b: isolation::Binding,
    operation: Operation,
) -> Result<isolation::Reply, TransportError> {
    let meshed_protocol::backup::Transport::Isolated { grant } = &p.transport else {
        return Err(TransportError::Denied);
    };
    if b.repository_id == 0 || b.generation != grant.generation {
        return Err(TransportError::Denied);
    }
    provider
        .check_ssh_ref(
            p,
            &Location { url: b.url.clone() },
            Some(b.repository_id),
            &b.target_ref,
        )
        .map_err(|_| TransportError::Denied)?;
    let credential = super::standard_git::worker_credential(
        provider,
        p,
        grant,
        &Location { url: b.url.clone() },
        b.repository_id,
    )
    .await
    .map_err(|_| TransportError::Denied)?;
    isolation::run(Job {
        binding: b,
        operation,
        credential,
    })
    .await
    .map_err(transport_error)
}

impl NetworkPort for Network {
    fn exchange<'a>(
        &'a self,
        url: &'a str,
        reference: &'a str,
        op: Exchange,
    ) -> ExchangeResult<'a> {
        Box::pin(async move {
            let Self(provider, p, b, source_revision) = self;
            if b.location.url != url || b.device_ref != reference {
                return Err(TransportError::Changed);
            }
            let meshed_protocol::backup::Transport::Isolated { grant } = &p.transport else {
                return Err(TransportError::Denied);
            };
            let access = provider
                .inspect_binding(p, b)
                .await
                .map_err(|_| TransportError::Denied)?;
            if access.private != Some(true) || access.repository_id != b.remote_id {
                return Err(TransportError::Denied);
            }
            crate::provision::check_readers(b, &access).map_err(|_| TransportError::Denied)?;
            let binding = isolation::Binding {
                source_revision: *source_revision,
                repository_id: b.remote_id.ok_or(TransportError::Denied)?,
                generation: grant.generation,
                url: url.into(),
                target_ref: reference.into(),
            };
            let operation = match op {
                Exchange::Read => Operation::Probe,
                Exchange::Fetch(expected_tip) => Operation::Fetch { expected_tip },
                Exchange::Publish { old, tip, pack } => Operation::Push {
                    previous_tip: old,
                    tip,
                    pack,
                },
            };
            let reply = job(provider, p, binding, operation).await?;
            Ok(Received {
                tip: reply.tip,
                pack: reply.pack,
            })
        })
    }
}

pub(super) async fn empty(
    provider: &super::Provider,
    p: &Profile,
    location: &Location,
    target_ref: &str,
    source_revision: u64,
) -> Result<(), BackupError> {
    let meshed_protocol::backup::Transport::Isolated { grant } = &p.transport else {
        return Err(BackupError::AccessDenied);
    };
    let access = provider.inspect(p, Some(location)).await?;
    if access.private != Some(true) {
        return Err(BackupError::AccessDenied);
    }
    let binding = isolation::Binding {
        source_revision: Some(source_revision),
        repository_id: access.repository_id.ok_or(BackupError::Unverified)?,
        generation: grant.generation,
        url: location.url.clone(),
        target_ref: target_ref.into(),
    };
    job(provider, p, binding, Operation::CheckEmpty)
        .await
        .map(|_| ())
        .map_err(|e| match e {
            TransportError::Changed => BackupError::NotEmpty,
            TransportError::Denied => BackupError::AccessDenied,
            _ => BackupError::Unavailable,
        })
}
