use meshed_core::{Config, OperationContext, OperationId, Remote, Repository};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use tokio_util::sync::CancellationToken;
fn git(p: &Path, a: &[&str]) -> String {
    let o = Command::new("/usr/bin/git")
        .current_dir(p)
        .args(a)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout).unwrap().trim().into()
}
struct Fixture {
    _dir: tempfile::TempDir,
    repo: PathBuf,
    state: PathBuf,
    log: PathBuf,
    config: Config,
}
fn fixture() -> Fixture {
    let d = if cfg!(target_os = "macos") {
        tempfile::tempdir_in("/private/tmp")
    } else {
        tempfile::tempdir()
    }
    .unwrap();
    let p = d.path().join("work");
    fs::create_dir(&p).unwrap();
    git(&p, &["init", "-b", "main"]);
    git(&p, &["config", "user.name", "Fixture"]);
    git(&p, &["config", "user.email", "fixture@example.test"]);
    git(&p, &["config", "core.hooksPath", ".git/hooks"]);
    git(&p, &["config", "gc.auto", "0"]);
    git(&p, &["config", "commit.gpgsign", "false"]);
    git(&p, &["config", "tag.gpgsign", "false"]);
    fs::write(p.join("tracked"), "old").unwrap();
    git(&p, &["add", "."]);
    git(&p, &["commit", "-m", "initial"]);
    let mut remotes = vec![];
    for name in ["origin", "mirror"] {
        let r = d.path().join(format!("{name}.git"));
        git(
            d.path(),
            &["init", "--bare", "-b", "main", r.to_str().unwrap()],
        );
        git(&p, &["remote", "add", name, r.to_str().unwrap()]);
        git(&p, &["push", name, "main"]);
        remotes.push(Remote {
            name: name.into(),
            url: r.to_str().unwrap().into(),
        });
    }
    let state = d.path().join("state");
    let log = d.path().join("log");
    fs::create_dir(&state).unwrap();
    fs::create_dir(&log).unwrap();
    let repo = Repository {
        id: "test".into(),
        path: p.clone(),
        branch: "main".into(),
        commit_message: "chore: sync".into(),
        groups: vec![],
        remotes,
    };
    Fixture {
        _dir: d,
        repo: p,
        state,
        log,
        config: Config {
            repos: vec![repo],
            command_timeout_seconds: 10,
            ssh_auth_sock: None,
        },
    }
}
fn admitted(f: &Fixture) -> meshed_core::targets::RepositoryIdentity {
    meshed_core::targets::RepositoryIdentity {
        canonical_root: fs::canonicalize(&f.repo).unwrap(),
        common_dir: fs::canonicalize(f.repo.join(".git")).unwrap(),
    }
}
#[tokio::test]
async fn one_target_verifies_its_distinct_remote_ref() {
    use meshed_core::targets::{Delivery, TargetSpec, TargetSyncConfig, reconcile_targets};
    let f = fixture();
    let target = &f.config.repos[0].remotes[0];
    git(&f.repo, &["push", "origin", "main:refs/heads/backup"]);
    fs::write(f.repo.join("tracked"), "updated").unwrap();
    let context = OperationContext {
        operation_id: OperationId("target-test".into()),
        cancellation: CancellationToken::new(),
    };
    let lease = meshed_core::acquire_lock(&f.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let report = reconcile_targets(TargetSyncConfig {
        admitted: &admitted(&f),
        lease: &lease,
        config: &f.config,
        repository: &f.config.repos[0],
        state_dir: &f.state,
        log_dir: &f.log,
        dry_run: false,
        context: &context,
        emit: &mut |_| {},
        phase: &mut |_| {},
        targets: vec![TargetSpec {
            id: "primary".into(),
            url: target.url.clone(),
            target_ref: "refs/heads/backup".into(),
        }],
    })
    .await
    .unwrap();
    assert!(matches!(
        report.targets[0].delivery,
        Delivery::Verified { .. }
    ));
    assert_eq!(
        git(&f.repo, &["rev-parse", "HEAD"]),
        git(Path::new(&target.url), &["rev-parse", "refs/heads/backup"])
    );
}

#[tokio::test]
async fn any_fetch_failure_blocks_integration() {
    use meshed_core::targets::{TargetSpec, TargetSyncConfig, reconcile_targets};
    let f = fixture();
    fs::write(f.repo.join("tracked"), "updated").unwrap();
    let before = git(&f.repo, &["rev-parse", "HEAD"]);
    let remotes = &f.config.repos[0].remotes;
    git(
        &f.repo,
        &["remote", "set-url", "mirror", "/nonexistent/remote.git"],
    );
    let mut repo = f.config.repos[0].clone();
    repo.remotes[1].url = "/nonexistent/remote.git".into();
    let targets = repo
        .remotes
        .iter()
        .map(|r| TargetSpec {
            id: r.name.clone(),
            url: r.url.clone(),
            target_ref: "refs/heads/main".into(),
        })
        .collect();
    let context = OperationContext {
        operation_id: OperationId("failure".into()),
        cancellation: CancellationToken::new(),
    };
    let lease = meshed_core::acquire_lock(&f.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let result = reconcile_targets(TargetSyncConfig {
        admitted: &admitted(&f),
        lease: &lease,
        config: &f.config,
        repository: &repo,
        state_dir: &f.state,
        log_dir: &f.log,
        dry_run: false,
        context: &context,
        emit: &mut |_| {},
        phase: &mut |_| {},
        targets,
    })
    .await;
    let report = result.unwrap();
    assert_eq!(
        report.outcome,
        meshed_core::targets::TargetOutcome::Blocked {
            reason: meshed_core::targets::BlockReason::FetchFailed
        }
    );
    assert!(report.targets[0].fetched.is_some());
    assert!(report.targets[1].fetch_failed);
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), before);
    assert_eq!(
        git(
            Path::new(&remotes[0].url),
            &["rev-parse", "refs/heads/main"]
        ),
        before
    );
}

#[tokio::test]
async fn failed_push_does_not_prevent_later_target_delivery() {
    use meshed_core::targets::{Delivery, TargetSpec, TargetSyncConfig, reconcile_targets};
    use std::os::unix::fs::PermissionsExt;
    let f = fixture();
    let remotes = &f.config.repos[0].remotes;
    let hook = Path::new(&remotes[0].url).join("hooks/pre-receive");
    fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(f.repo.join("tracked"), "updated").unwrap();
    let targets = remotes
        .iter()
        .map(|r| TargetSpec {
            id: r.name.clone(),
            url: r.url.clone(),
            target_ref: "refs/heads/main".into(),
        })
        .collect();
    let context = OperationContext {
        operation_id: OperationId("partial".into()),
        cancellation: CancellationToken::new(),
    };
    let lease = meshed_core::acquire_lock(&f.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let report = reconcile_targets(TargetSyncConfig {
        admitted: &admitted(&f),
        lease: &lease,
        config: &f.config,
        repository: &f.config.repos[0],
        state_dir: &f.state,
        log_dir: &f.log,
        dry_run: false,
        context: &context,
        emit: &mut |_| {},
        phase: &mut |_| {},
        targets,
    })
    .await
    .unwrap();
    assert_eq!(report.outcome, meshed_core::targets::TargetOutcome::Partial);
    assert_eq!(
        report.targets[0].delivery,
        Delivery::Failed {
            reason: meshed_core::targets::DeliveryFailure::PushFailed
        }
    );
    assert!(matches!(
        report.targets[1].delivery,
        Delivery::Verified { .. }
    ));
    assert_eq!(
        git(&f.repo, &["rev-parse", "HEAD"]),
        git(
            Path::new(&remotes[1].url),
            &["rev-parse", "refs/heads/main"]
        )
    );
}

#[tokio::test]
async fn runner_lease_must_match_legacy_lock_path() {
    use meshed_core::targets::{TargetSpec, TargetSyncConfig, reconcile_targets};
    let f = fixture();
    let target = &f.config.repos[0].remotes[0];
    let lease = meshed_core::acquire_lock(&f.state.join("other.lock"))
        .unwrap()
        .unwrap();
    let context = OperationContext {
        operation_id: OperationId("lease".into()),
        cancellation: CancellationToken::new(),
    };
    let result = reconcile_targets(TargetSyncConfig {
        admitted: &admitted(&f),
        lease: &lease,
        config: &f.config,
        repository: &f.config.repos[0],
        state_dir: &f.state,
        log_dir: &f.log,
        dry_run: false,
        context: &context,
        emit: &mut |_| {},
        phase: &mut |_| {},
        targets: vec![TargetSpec {
            id: "primary".into(),
            url: target.url.clone(),
            target_ref: "refs/heads/main".into(),
        }],
    })
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn target_url_does_not_require_a_named_git_remote() {
    use meshed_core::targets::{Delivery, TargetSpec, TargetSyncConfig, reconcile_targets};
    let f = fixture();
    let target = &f.config.repos[0].remotes[0];
    let mut repo = f.config.repos[0].clone();
    repo.remotes.clear();
    fs::write(f.repo.join("tracked"), "updated").unwrap();
    let lease = meshed_core::acquire_lock(&f.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let context = OperationContext {
        operation_id: OperationId("direct".into()),
        cancellation: CancellationToken::new(),
    };
    let report = reconcile_targets(TargetSyncConfig {
        admitted: &admitted(&f),
        lease: &lease,
        config: &f.config,
        repository: &repo,
        state_dir: &f.state,
        log_dir: &f.log,
        dry_run: false,
        context: &context,
        emit: &mut |_| {},
        phase: &mut |_| {},
        targets: vec![TargetSpec {
            id: "primary".into(),
            url: target.url.clone(),
            target_ref: "refs/heads/main".into(),
        }],
    })
    .await
    .unwrap();
    assert!(matches!(
        report.targets[0].delivery,
        Delivery::Verified { .. }
    ));
}

#[tokio::test]
async fn url_rewrite_blocks_before_local_commit() {
    use meshed_core::targets::{TargetSpec, TargetSyncConfig, reconcile_targets};
    let f = fixture();
    let target = &f.config.repos[0].remotes[0];
    let original = git(&f.repo, &["rev-parse", "HEAD"]);
    git(
        &f.repo,
        &["config", "url./tmp/elsewhere.insteadOf", &target.url],
    );
    fs::write(f.repo.join("tracked"), "updated").unwrap();
    let lease = meshed_core::acquire_lock(&f.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let context = OperationContext {
        operation_id: OperationId("rewrite".into()),
        cancellation: CancellationToken::new(),
    };
    let result = reconcile_targets(TargetSyncConfig {
        admitted: &admitted(&f),
        lease: &lease,
        config: &f.config,
        repository: &f.config.repos[0],
        state_dir: &f.state,
        log_dir: &f.log,
        dry_run: false,
        context: &context,
        emit: &mut |_| {},
        phase: &mut |_| {},
        targets: vec![TargetSpec {
            id: "primary".into(),
            url: target.url.clone(),
            target_ref: "refs/heads/main".into(),
        }],
    })
    .await;
    assert!(result.is_err());
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), original);
}

#[test]
fn v1_targets_keep_origin_then_mirror() {
    let mut repo = fixture().config.repos.remove(0);
    repo.remotes.reverse();
    let targets = meshed_core::targets::targets_from_v1(&repo).unwrap();
    assert_eq!(
        targets.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
        ["origin", "mirror"]
    );
    assert!(targets.iter().all(|t| t.target_ref == "refs/heads/main"));
}

#[tokio::test]
async fn three_targets_integrate_in_configured_order() {
    use meshed_core::targets::{TargetOutcome, TargetSpec, TargetSyncConfig, reconcile_targets};
    let f = fixture();
    let third = f._dir.path().join("third.git");
    git(
        f._dir.path(),
        &[
            "clone",
            "--bare",
            &f.config.repos[0].remotes[0].url,
            third.to_str().unwrap(),
        ],
    );
    let urls = [
        f.config.repos[0].remotes[1].url.clone(),
        f.config.repos[0].remotes[0].url.clone(),
        third.to_str().unwrap().to_string(),
    ];
    let mut tips = Vec::new();
    for (index, url) in urls.iter().enumerate() {
        let writer = f._dir.path().join(format!("writer-{index}"));
        git(f._dir.path(), &["clone", url, writer.to_str().unwrap()]);
        git(&writer, &["config", "user.name", "Fixture"]);
        git(&writer, &["config", "user.email", "fixture@example.test"]);
        git(&writer, &["config", "commit.gpgsign", "false"]);
        fs::write(writer.join(format!("file-{index}")), "data").unwrap();
        git(&writer, &["add", "."]);
        git(&writer, &["commit", "-m", "remote change"]);
        tips.push(git(&writer, &["rev-parse", "HEAD"]));
        git(&writer, &["push", "origin", "main"]);
    }
    let targets = urls
        .into_iter()
        .enumerate()
        .map(|(i, url)| TargetSpec {
            id: format!("target{i}"),
            url,
            target_ref: "refs/heads/main".into(),
        })
        .collect();
    let lease = meshed_core::acquire_lock(&f.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let context = OperationContext {
        operation_id: OperationId("ordered".into()),
        cancellation: CancellationToken::new(),
    };
    let report = reconcile_targets(TargetSyncConfig {
        admitted: &admitted(&f),
        lease: &lease,
        config: &f.config,
        repository: &f.config.repos[0],
        state_dir: &f.state,
        log_dir: &f.log,
        dry_run: false,
        context: &context,
        emit: &mut |_| {},
        phase: &mut |_| {},
        targets,
    })
    .await
    .unwrap();
    assert_eq!(report.outcome, TargetOutcome::Published);
    assert_eq!(
        report
            .targets
            .iter()
            .map(|t| t.fetched.as_ref().unwrap())
            .collect::<Vec<_>>(),
        tips.iter().collect::<Vec<_>>()
    );
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD^2"]), tips[2]);
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD^1^2"]), tips[1]);
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD^1^1"]), tips[0]);
}

#[tokio::test]
async fn unsafe_target_identity_is_rejected_before_fetch() {
    use meshed_core::targets::{TargetSpec, TargetSyncConfig, reconcile_targets};
    let f = fixture();
    let lease = meshed_core::acquire_lock(&f.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let context = OperationContext {
        operation_id: OperationId("identity".into()),
        cancellation: CancellationToken::new(),
    };
    let target = &f.config.repos[0].remotes[0];
    let result = reconcile_targets(TargetSyncConfig {
        admitted: &admitted(&f),
        lease: &lease,
        config: &f.config,
        repository: &f.config.repos[0],
        state_dir: &f.state,
        log_dir: &f.log,
        dry_run: false,
        context: &context,
        emit: &mut |_| {},
        phase: &mut |_| {},
        targets: vec![TargetSpec {
            id: "bad\nlabel".into(),
            url: target.url.clone(),
            target_ref: "refs/heads/main".into(),
        }],
    })
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn target_sync_preserves_group_and_default_commit_subjects() {
    use meshed_core::targets::{
        TargetOutcome, TargetSyncConfig, reconcile_targets, targets_from_v1,
    };
    let mut f = fixture();
    fs::create_dir(f.repo.join("group")).unwrap();
    fs::write(f.repo.join("group/file"), "group").unwrap();
    fs::write(f.repo.join("tracked"), "changed").unwrap();
    f.config.repos[0].groups.push(meshed_core::Group {
        path: "group".into(),
        commit_message: "chore: grouped".into(),
    });
    let targets = targets_from_v1(&f.config.repos[0]).unwrap();
    let lease = meshed_core::acquire_lock(&f.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let context = OperationContext {
        operation_id: OperationId("groups".into()),
        cancellation: CancellationToken::new(),
    };
    let report = reconcile_targets(TargetSyncConfig {
        admitted: &admitted(&f),
        lease: &lease,
        config: &f.config,
        repository: &f.config.repos[0],
        state_dir: &f.state,
        log_dir: &f.log,
        dry_run: false,
        context: &context,
        emit: &mut |_| {},
        phase: &mut |_| {},
        targets,
    })
    .await
    .unwrap();
    assert_eq!(report.outcome, TargetOutcome::Published);
    assert_eq!(
        git(&f.repo, &["log", "-2", "--format=%s"]),
        "chore: sync\nchore: grouped"
    );
}

#[tokio::test]
async fn preview_verifies_advertisement_without_fetch_or_ref_mutation() {
    use meshed_core::targets::{TargetValidationSpec, validate_targets};
    let f = fixture();
    let target = &f.config.repos[0].remotes[0];
    let lease = meshed_core::acquire_lock(&f.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let context = OperationContext {
        operation_id: OperationId("preview".into()),
        cancellation: CancellationToken::new(),
    };
    let refs_before = git(&f.repo, &["show-ref"]);
    let head_before = fs::read(f.repo.join(".git/FETCH_HEAD")).ok();
    let report = validate_targets(
        &f.config,
        &f.config.repos[0],
        &f.state,
        &lease,
        &context,
        &[TargetValidationSpec {
            id: "primary".into(),
            url: target.url.clone(),
            target_ref: "refs/heads/main".into(),
            checkpoint_namespace: "refs/meshed/checkpoints".into(),
        }],
    )
    .await
    .unwrap();
    assert_eq!(report.canonical_root, fs::canonicalize(&f.repo).unwrap());
    assert_eq!(
        report.common_dir,
        fs::canonicalize(f.repo.join(".git")).unwrap()
    );
    assert_eq!(
        report.targets[0].advertised_sha,
        git(&f.repo, &["rev-parse", "HEAD"])
    );
    assert_eq!(git(&f.repo, &["show-ref"]), refs_before);
    assert_eq!(fs::read(f.repo.join(".git/FETCH_HEAD")).ok(), head_before);
}

#[tokio::test]
async fn preview_rejects_unknown_remote_tip_without_fetch() {
    use meshed_core::targets::{TargetValidationSpec, validate_targets};
    let f = fixture();
    let target = &f.config.repos[0].remotes[0];
    let writer = f._dir.path().join("preview-writer");
    git(
        f._dir.path(),
        &["clone", &target.url, writer.to_str().unwrap()],
    );
    git(&writer, &["config", "user.name", "Fixture"]);
    git(&writer, &["config", "user.email", "fixture@example.test"]);
    git(&writer, &["config", "commit.gpgsign", "false"]);
    fs::write(writer.join("new-file"), "new").unwrap();
    git(&writer, &["add", "."]);
    git(&writer, &["commit", "-m", "remote change"]);
    let unknown = git(&writer, &["rev-parse", "HEAD"]);
    git(&writer, &["push", "origin", "main"]);
    let lease = meshed_core::acquire_lock(&f.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let context = OperationContext {
        operation_id: OperationId("unknown".into()),
        cancellation: CancellationToken::new(),
    };
    let result = validate_targets(
        &f.config,
        &f.config.repos[0],
        &f.state,
        &lease,
        &context,
        &[TargetValidationSpec {
            id: "primary".into(),
            url: target.url.clone(),
            target_ref: "refs/heads/main".into(),
            checkpoint_namespace: "refs/meshed/checkpoints".into(),
        }],
    )
    .await;
    assert!(result.is_err());
    let status = Command::new("/usr/bin/git")
        .current_dir(&f.repo)
        .args(["cat-file", "-e", &unknown])
        .status()
        .unwrap();
    assert!(!status.success());
}

#[tokio::test]
async fn preview_rejects_occupied_namespace_boundary() {
    use meshed_core::targets::{TargetValidationSpec, validate_targets};
    let f = fixture();
    let target = &f.config.repos[0].remotes[0];
    git(&f.repo, &["push", "origin", "HEAD:refs/meshed/checkpoints"]);
    let lease = meshed_core::acquire_lock(&f.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let context = OperationContext {
        operation_id: OperationId("namespace".into()),
        cancellation: CancellationToken::new(),
    };
    let result = validate_targets(
        &f.config,
        &f.config.repos[0],
        &f.state,
        &lease,
        &context,
        &[TargetValidationSpec {
            id: "primary".into(),
            url: target.url.clone(),
            target_ref: "refs/heads/main".into(),
            checkpoint_namespace: "refs/meshed/checkpoints".into(),
        }],
    )
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn target_sync_emits_typed_phases_in_execution_order() {
    use meshed_core::targets::{TargetPhase, TargetSyncConfig, reconcile_targets, targets_from_v1};
    let f = fixture();
    fs::write(f.repo.join("tracked"), "updated").unwrap();
    let targets = targets_from_v1(&f.config.repos[0]).unwrap();
    let lease = meshed_core::acquire_lock(&f.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let context = OperationContext {
        operation_id: OperationId("phases".into()),
        cancellation: CancellationToken::new(),
    };
    let mut phases = Vec::new();
    reconcile_targets(TargetSyncConfig {
        admitted: &admitted(&f),
        lease: &lease,
        config: &f.config,
        repository: &f.config.repos[0],
        state_dir: &f.state,
        log_dir: &f.log,
        dry_run: false,
        context: &context,
        emit: &mut |_| {},
        phase: &mut |p| phases.push(p),
        targets,
    })
    .await
    .unwrap();
    assert_eq!(
        phases,
        vec![
            TargetPhase::Fetching,
            TargetPhase::Committing,
            TargetPhase::Integrating,
            TargetPhase::Pushing,
            TargetPhase::Verifying,
            TargetPhase::Pushing,
            TargetPhase::Verifying
        ]
    );
}

#[tokio::test]
async fn identity_inspection_and_admission_reject_changed_common_dir() {
    use meshed_core::targets::{
        TargetSpec, TargetSyncConfig, inspect_repository_identity, reconcile_targets,
    };
    let f = fixture();
    let lease = meshed_core::acquire_lock(&f.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let context = OperationContext {
        operation_id: OperationId("identity".into()),
        cancellation: CancellationToken::new(),
    };
    let mut identity =
        inspect_repository_identity(&f.config, &f.config.repos[0], &f.state, &lease, &context)
            .await
            .unwrap();
    assert_eq!(identity.canonical_root, fs::canonicalize(&f.repo).unwrap());
    assert_eq!(
        identity.common_dir,
        fs::canonicalize(f.repo.join(".git")).unwrap()
    );
    identity.common_dir = f._dir.path().to_path_buf();
    fs::write(f.repo.join("tracked"), "updated").unwrap();
    let before = git(&f.repo, &["rev-parse", "HEAD"]);
    let target = &f.config.repos[0].remotes[0];
    let result = reconcile_targets(TargetSyncConfig {
        admitted: &identity,
        lease: &lease,
        config: &f.config,
        repository: &f.config.repos[0],
        state_dir: &f.state,
        log_dir: &f.log,
        dry_run: false,
        context: &context,
        emit: &mut |_| {},
        phase: &mut |_| {},
        targets: vec![TargetSpec {
            id: "primary".into(),
            url: target.url.clone(),
            target_ref: "refs/heads/main".into(),
        }],
    })
    .await;
    assert!(result.is_err());
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), before);
    assert!(!f.log.join("test.log").exists());
}

#[tokio::test]
async fn sync_keeps_fetch_head_and_ignores_suffix_ref_matches() {
    use meshed_core::targets::{TargetOutcome, TargetSpec, TargetSyncConfig, reconcile_targets};
    let f = fixture();
    let target = &f.config.repos[0].remotes[0];
    git(
        &f.repo,
        &["push", "origin", "HEAD:refs/heads/other/refs/heads/main"],
    );
    let marker = b"preserve manual fetch head\n";
    fs::write(f.repo.join(".git/FETCH_HEAD"), marker).unwrap();
    let lease = meshed_core::acquire_lock(&f.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let context = OperationContext {
        operation_id: OperationId("capture".into()),
        cancellation: CancellationToken::new(),
    };
    let report = reconcile_targets(TargetSyncConfig {
        admitted: &admitted(&f),
        lease: &lease,
        config: &f.config,
        repository: &f.config.repos[0],
        state_dir: &f.state,
        log_dir: &f.log,
        dry_run: false,
        context: &context,
        emit: &mut |_| {},
        phase: &mut |_| {},
        targets: vec![TargetSpec {
            id: "primary".into(),
            url: target.url.clone(),
            target_ref: "refs/heads/main".into(),
        }],
    })
    .await
    .unwrap();
    assert_eq!(report.outcome, TargetOutcome::Published);
    assert_eq!(fs::read(f.repo.join(".git/FETCH_HEAD")).unwrap(), marker);
}

#[tokio::test]
async fn sync_does_not_push_follow_tags_or_prune_local_tags() {
    use meshed_core::targets::{TargetOutcome, TargetSpec, TargetSyncConfig, reconcile_targets};
    let f = fixture();
    let target = &f.config.repos[0].remotes[0];
    git(&f.repo, &["tag", "-a", "private-tag", "-m", "private"]);
    git(&f.repo, &["config", "push.followTags", "true"]);
    git(&f.repo, &["config", "fetch.pruneTags", "true"]);
    git(&f.repo, &["config", "fetch.prune", "true"]);
    let lease = meshed_core::acquire_lock(&f.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let context = OperationContext {
        operation_id: OperationId("tags".into()),
        cancellation: CancellationToken::new(),
    };
    let report = reconcile_targets(TargetSyncConfig {
        admitted: &admitted(&f),
        lease: &lease,
        config: &f.config,
        repository: &f.config.repos[0],
        state_dir: &f.state,
        log_dir: &f.log,
        dry_run: false,
        context: &context,
        emit: &mut |_| {},
        phase: &mut |_| {},
        targets: vec![TargetSpec {
            id: "primary".into(),
            url: target.url.clone(),
            target_ref: "refs/heads/main".into(),
        }],
    })
    .await
    .unwrap();
    assert_eq!(report.outcome, TargetOutcome::Published);
    assert_eq!(
        git(&f.repo, &["tag", "--list", "private-tag"]),
        "private-tag"
    );
    assert_eq!(
        git(Path::new(&target.url), &["tag", "--list", "private-tag"]),
        ""
    );
}

#[tokio::test]
async fn preview_rejects_promisor_repositories_before_object_lookup() {
    use meshed_core::targets::{TargetValidationSpec, validate_targets};
    let f = fixture();
    git(&f.repo, &["config", "remote.origin.promisor", "true"]);
    let target = &f.config.repos[0].remotes[0];
    let lease = meshed_core::acquire_lock(&f.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let context = OperationContext {
        operation_id: OperationId("promisor".into()),
        cancellation: CancellationToken::new(),
    };
    let result = validate_targets(
        &f.config,
        &f.config.repos[0],
        &f.state,
        &lease,
        &context,
        &[TargetValidationSpec {
            id: "primary".into(),
            url: target.url.clone(),
            target_ref: "refs/heads/main".into(),
            checkpoint_namespace: "refs/meshed/checkpoints".into(),
        }],
    )
    .await;
    assert!(result.is_err());
}

#[test]
fn shared_target_validation_rejects_bad_urls_refs_and_ids() {
    use meshed_core::targets::{validate_checkpoint_namespace, validate_target_fields};
    assert!(
        validate_target_fields("primary", "https://example.test/repo", "refs/heads/main").is_ok()
    );
    assert!(
        validate_target_fields("UPPER", "https://example.test/repo", "refs/heads/main").is_err()
    );
    assert!(
        validate_target_fields(
            "primary",
            "https://example.test/repo?token=secret",
            "refs/heads/main"
        )
        .is_err()
    );
    assert!(
        validate_target_fields(
            "primary",
            "https://example.test/repo",
            "refs/heads/bad..name"
        )
        .is_err()
    );
    assert!(validate_checkpoint_namespace("refs/meshed/checkpoints").is_ok());
    assert!(validate_checkpoint_namespace("refs/meshed/.bad").is_err());
}

#[tokio::test]
async fn sync_does_not_create_absent_fetch_head() {
    use meshed_core::targets::{TargetOutcome, TargetSpec, TargetSyncConfig, reconcile_targets};
    let f = fixture();
    let fetch_head = f.repo.join(".git/FETCH_HEAD");
    if fetch_head.exists() {
        fs::remove_file(&fetch_head).unwrap();
    }
    let target = &f.config.repos[0].remotes[0];
    let lease = meshed_core::acquire_lock(&f.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let context = OperationContext {
        operation_id: OperationId("absent-fetch-head".into()),
        cancellation: CancellationToken::new(),
    };
    let report = reconcile_targets(TargetSyncConfig {
        admitted: &admitted(&f),
        lease: &lease,
        config: &f.config,
        repository: &f.config.repos[0],
        state_dir: &f.state,
        log_dir: &f.log,
        dry_run: false,
        context: &context,
        emit: &mut |_| {},
        phase: &mut |_| {},
        targets: vec![TargetSpec {
            id: "primary".into(),
            url: target.url.clone(),
            target_ref: "refs/heads/main".into(),
        }],
    })
    .await
    .unwrap();
    assert_eq!(report.outcome, TargetOutcome::Published);
    assert!(!fetch_head.exists());
}

#[tokio::test]
async fn unsafe_repository_id_is_rejected_before_log_creation() {
    use meshed_core::targets::{TargetSpec, TargetSyncConfig, reconcile_targets};
    let f = fixture();
    let mut repo = f.config.repos[0].clone();
    repo.id = "../escape".into();
    let target = &f.config.repos[0].remotes[0];
    let lease = meshed_core::acquire_lock(&f.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let context = OperationContext {
        operation_id: OperationId("unsafe-repo".into()),
        cancellation: CancellationToken::new(),
    };
    let result = reconcile_targets(TargetSyncConfig {
        admitted: &admitted(&f),
        lease: &lease,
        config: &f.config,
        repository: &repo,
        state_dir: &f.state,
        log_dir: &f.log,
        dry_run: false,
        context: &context,
        emit: &mut |_| {},
        phase: &mut |_| {},
        targets: vec![TargetSpec {
            id: "primary".into(),
            url: target.url.clone(),
            target_ref: "refs/heads/main".into(),
        }],
    })
    .await;
    assert!(result.is_err());
    assert!(!f._dir.path().join("escape.log").exists());
}

#[tokio::test]
async fn scheduled_push_requires_readback_and_continues_after_missing_ref() {
    use meshed_core::{SyncOptions, SyncReport, sync_repository};
    use std::os::unix::fs::PermissionsExt;
    let f = fixture();
    // Simulate a remote accepting the push but declining to advertise the branch afterward.
    let hook = f._dir.path().join("origin.git/hooks/post-receive");
    fs::write(
        &hook,
        "#!/bin/sh\n/usr/bin/git config uploadpack.hideRefs refs/heads/main\n",
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(f.repo.join("tracked"), "new").unwrap();
    let mut events = Vec::new();
    let context = OperationContext {
        operation_id: OperationId("scheduled-test".into()),
        cancellation: CancellationToken::new(),
    };
    let report = sync_repository(
        &f.config,
        SyncOptions {
            repository: &f.config.repos[0],
            state_dir: &f.state,
            log_dir: &f.log,
            dry_run: false,
            context: &context,
            emit: &mut |s| events.push(s.to_owned()),
        },
    )
    .await
    .unwrap();
    let head = git(&f.repo, &["rev-parse", "HEAD"]);
    assert_eq!(
        git(&f._dir.path().join("origin.git"), &["rev-parse", "HEAD"]),
        head
    );
    assert!(matches!(report, SyncReport::Failed), "{events:?}");
    assert!(
        events
            .iter()
            .any(|e| e.contains("origin FAILED: push accepted, verification failed"))
    );
    assert!(!events.iter().any(|e| e.contains("origin OK")));
    assert!(
        events
            .iter()
            .any(|e| e.ends_with(&format!("mirror OK {head} verified")))
    );
}
