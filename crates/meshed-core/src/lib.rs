//! Core library for Meshed.
pub mod backup;
pub mod candidate;
pub mod config;
pub mod folder_grant;
pub mod git;
pub mod legacy;
pub mod locks;
pub mod ownership;
pub mod peer;
pub mod preflight;
pub mod source;
pub mod sync;
pub mod targets;
pub mod types;

pub use config::{
    Config, ConfigError, Group, Remote, Repository, read_regular, render_launch_agent,
    validate_config,
};
pub use git::{GitError, GitOutput, GitRunner, OperationContext, ProcessGitRunner, run_git};
pub use legacy::{SyncError, SyncOptions, SyncReport, sync_repository};
pub use locks::{LockError, LockGuard, acquire_lock, ensure_directory, repository_lock_path};
pub use types::{CanonicalRoot, DeviceId, OperationId, TargetId};
