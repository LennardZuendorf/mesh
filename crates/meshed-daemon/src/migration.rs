//! Read-only legacy import. The caller owns the runner lease through preview and apply.
use crate::registry::{
    EnrollmentPreview, Group, Registry, RegistryError, Repository, Target, TargetValidator,
};
use meshed_core::{Config, LockGuard, OperationContext};
use std::path::Path;

pub struct MigrationPreview {
    pub enrollment: EnrollmentPreview,
    pub advertised: Vec<meshed_core::targets::TargetValidationEvidence>,
    /// A remote advertisement is not proof of write or deletion permission.
    pub write_capability_verified: bool,
}
/// Adapter for registry preview/apply. The legacy runner lease must be held by the caller.
pub struct CoreValidator<'a> {
    pub state_dir: &'a Path,
    pub lease: &'a LockGuard,
    pub context: &'a OperationContext,
}
impl CoreValidator<'_> {
    async fn report(
        &self,
        repository: &Repository,
        targets: &[Target],
    ) -> Result<meshed_core::targets::TargetValidationReport, RegistryError> {
        let core_repo = core_repository(repository);
        let config = core_config(repository, core_repo.clone());
        let evidence = meshed_core::targets::validate_targets(
            &config,
            &core_repo,
            self.state_dir,
            self.lease,
            self.context,
            &target_specs(targets),
        )
        .await
        .map_err(|_| RegistryError::Validation)?;
        if evidence.canonical_root != Path::new(&repository.source)
            || evidence.common_dir != Path::new(&repository.common_dir)
        {
            return Err(RegistryError::Validation);
        }
        Ok(evidence)
    }
}
impl TargetValidator for CoreValidator<'_> {
    async fn validate(
        &self,
        repository: &Repository,
        targets: &[Target],
    ) -> Result<(), RegistryError> {
        self.report(repository, targets).await.map(|_| ())
    }
}
struct RecordingValidator<'a> {
    core: CoreValidator<'a>,
    evidence: std::sync::Mutex<Option<meshed_core::targets::TargetValidationReport>>,
}
impl TargetValidator for RecordingValidator<'_> {
    async fn validate(
        &self,
        repository: &Repository,
        targets: &[Target],
    ) -> Result<(), RegistryError> {
        let report = self.core.report(repository, targets).await?;
        *self
            .evidence
            .lock()
            .map_err(|_| RegistryError::Validation)? = Some(report);
        Ok(())
    }
}
fn core_repository(repo: &Repository) -> meshed_core::Repository {
    meshed_core::Repository {
        id: "registry".into(),
        path: repo.source.clone().into(),
        branch: repo.branch.clone(),
        commit_message: repo.commit_message.clone(),
        remotes: Vec::new(),
        groups: repo
            .groups
            .iter()
            .map(|g| meshed_core::Group {
                path: g.path.clone(),
                commit_message: g.commit_message.clone(),
            })
            .collect(),
    }
}
fn core_config(repo: &Repository, core_repo: meshed_core::Repository) -> Config {
    Config {
        repos: vec![core_repo],
        command_timeout_seconds: repo.command_timeout_seconds,
        ssh_auth_sock: repo.ssh_auth_sock.clone(),
    }
}
fn target_specs(targets: &[Target]) -> Vec<meshed_core::targets::TargetValidationSpec> {
    targets
        .iter()
        .map(|t| meshed_core::targets::TargetValidationSpec {
            id: t.id.clone(),
            url: t.url.clone(),
            target_ref: t.target_ref.clone(),
            checkpoint_namespace: t.checkpoint_namespace.clone(),
        })
        .collect()
}
/// Preview one legacy repository. No remote writes or probe refs are performed.
pub async fn preview_v1(
    bytes: &[u8],
    id: &str,
    registry: &Registry,
    revision: u64,
    state_dir: &Path,
    lease: &LockGuard,
    context: &OperationContext,
) -> Result<MigrationPreview, RegistryError> {
    if bytes.len() > 1024 * 1024 {
        return Err(RegistryError::Capacity);
    }
    let value: meshed_protocol::StrictValue =
        serde_json::from_slice(bytes).map_err(|_| RegistryError::Invalid)?;
    let config =
        meshed_core::config::validate_config(value.0).map_err(|_| RegistryError::Invalid)?;
    let repo = config
        .repos
        .iter()
        .find(|r| r.id == id)
        .ok_or(RegistryError::Invalid)?;
    let specs: Vec<_> = meshed_core::targets::targets_from_v1(repo)
        .map_err(|_| RegistryError::Invalid)?
        .into_iter()
        .map(|t| meshed_core::targets::TargetValidationSpec {
            id: t.id,
            url: t.url,
            target_ref: t.target_ref,
            checkpoint_namespace: "refs/meshed/checkpoints".into(),
        })
        .collect();
    // Check the full list before the legacy identity probe reads Git config.
    meshed_core::targets::require_local_preview(&specs).map_err(|_| RegistryError::Validation)?;
    let identity =
        meshed_core::targets::inspect_repository_identity(&config, repo, state_dir, lease, context)
            .await
            .map_err(|_| RegistryError::Validation)?;
    let source = identity
        .canonical_root
        .to_str()
        .ok_or(RegistryError::Invalid)?
        .to_owned();
    let common_dir = identity
        .common_dir
        .to_str()
        .ok_or(RegistryError::Invalid)?
        .to_owned();
    let targets = specs
        .into_iter()
        .map(|t| Target {
            id: t.id,
            url: t.url,
            enabled: true,
            target_ref: t.target_ref,
            checkpoint_namespace: t.checkpoint_namespace,
        })
        .collect();
    let repository = Repository {
        source,
        common_dir,
        branch: repo.branch.clone(),
        groups: repo
            .groups
            .iter()
            .map(|g| Group {
                path: g.path.clone(),
                commit_message: g.commit_message.clone(),
            })
            .collect(),
        commit_message: repo.commit_message.clone(),
        command_timeout_seconds: config.command_timeout_seconds,
        ssh_auth_sock: config.ssh_auth_sock.clone(),
        paused: true,
        sync_mode: "legacy".into(),
        targets,
    };
    let validator = RecordingValidator {
        core: CoreValidator {
            state_dir,
            lease,
            context,
        },
        evidence: std::sync::Mutex::new(None),
    };
    let enrollment = registry
        .preview_enrollment(id, revision, repository, &validator)
        .await?;
    let report = validator
        .evidence
        .into_inner()
        .map_err(|_| RegistryError::Validation)?
        .ok_or(RegistryError::Validation)?;
    Ok(MigrationPreview {
        enrollment,
        advertised: report.targets,
        write_capability_verified: false,
    })
}
