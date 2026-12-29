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
