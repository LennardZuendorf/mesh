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
    pub tip: String,
}

impl super::Provider {
    /// Check only a previously reviewed transfer. The caller supplies the
    /// configured target and current saved profile independently of the review.
    /// No source path, registry mutation, provisioning or push is involved.
    pub async fn preflight_branch(
        &self,
        source: &meshed_protocol::RootId,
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
        let wire = crate::provision::transport_target(self, profile, b)?;
        let transfer = Transfer::new(&self.storage).await?;
        transfer
            .transport
            .fetch(&wire, &reviewed.tip)
            .await
            .map_err(|error| match error {
                TransportError::Changed => BackupError::Stale,
                TransportError::Denied => BackupError::AccessDenied,
                TransportError::Invalid => BackupError::Unverified,
                TransportError::Unavailable => BackupError::Unavailable,
            })
    }
}
