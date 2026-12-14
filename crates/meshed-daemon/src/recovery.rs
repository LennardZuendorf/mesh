//! Read-only restart verification; never infers an interrupted operation's outcome.
use crate::registry::{Registry, RegistryStore};
use meshed_core::{
    Config, Group, OperationContext, OperationId, Repository,
    targets::{TargetValidationSpec, validate_targets},
};
use meshed_protocol::{AggregateStateV1, DeliveryResultV1, StatusSnapshotV1};
use std::path::Path;

pub async fn observe_clean_start(
    registry_path: &Path,
    registry: &Registry,
    state: &Path,
    snapshot: &mut StatusSnapshotV1,
) {
    let Ok(Some(lease)) = meshed_core::acquire_lock(&state.join("runner.lock")) else {
        return;
    };
    for (id, enrolled) in &registry.repositories {
        let Some(status) = snapshot
            .repositories
            .iter_mut()
            .find(|r| r.repository_id.0 == *id)
        else {
            continue;
        };
        let enabled: Vec<_> = enrolled.targets.iter().filter(|t| t.enabled).collect();
        if enabled.is_empty()
            || enabled.iter().any(|target| {
                !status.destinations.iter().any(|d| {
                    d.target_id.0 == target.id
                        && d.latest_result == DeliveryResultV1::Delivered
                        && d.last_verified_sha.is_some()
                })
            })
        {
            continue;
        }
        let repo = Repository {
            id: id.clone(),
            path: enrolled.source.clone().into(),
            branch: enrolled.branch.clone(),
            commit_message: enrolled.commit_message.clone(),
            remotes: vec![],
            groups: enrolled
                .groups
                .iter()
                .map(|g| Group {
                    path: g.path.clone(),
                    commit_message: g.commit_message.clone(),
                })
                .collect(),
        };
        let config = Config {
            repos: vec![repo.clone()],
            command_timeout_seconds: enrolled.command_timeout_seconds,
            ssh_auth_sock: enrolled.ssh_auth_sock.clone(),
        };
        let targets: Vec<_> = enabled
            .iter()
            .map(|t| TargetValidationSpec {
                id: t.id.clone(),
                url: t.url.clone(),
                target_ref: t.target_ref.clone(),
                checkpoint_namespace: t.checkpoint_namespace.clone(),
            })
            .collect();
        let context = OperationContext {
            operation_id: OperationId("startup-observation".into()),
            cancellation: tokio_util::sync::CancellationToken::new(),
        };
        let Ok(report) = validate_targets(&config, &repo, state, &lease, &context, &targets).await
        else {
            continue;
        };
        if !report.clean
            || report.canonical_root != Path::new(&enrolled.source)
            || report.common_dir != Path::new(&enrolled.common_dir)
            || RegistryStore::new(registry_path.to_owned())
                .load()
                .ok()
                .as_ref()
                != Some(registry)
            || report.targets.iter().any(|e| {
                e.advertised_sha != report.head
                    || !status.destinations.iter().any(|d| {
                        d.target_id.0 == e.id
                            && d.last_verified_sha.as_deref() == Some(report.head.as_str())
                    })
            })
        {
            continue;
        }
        status.state = if enrolled.paused {
            AggregateStateV1::Paused
        } else {
            AggregateStateV1::Synchronized
        };
    }
    snapshot.aggregate =
        crate::status::aggregate(snapshot.repositories.iter().map(|r| r.state.clone()));
}
