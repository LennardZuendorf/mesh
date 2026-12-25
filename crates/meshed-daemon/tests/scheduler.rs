mod common;

use meshed_daemon::scheduler::{Scheduler, SchedulerTarget};
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};
use tokio::sync::{Semaphore, mpsc};

struct Target {
    calls: mpsc::UnboundedSender<()>,
    gate: Arc<Semaphore>,
}
impl SchedulerTarget for Target {
    fn tick(&self) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        let calls = self.calls.clone();
        let gate = self.gate.clone();
        Box::pin(async move {
            calls.send(()).unwrap();
            gate.acquire().await.unwrap().forget();
        })
    }
}

#[tokio::test]
async fn ticks_do_not_overlap_and_resume_after_completion() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let gate = Arc::new(Semaphore::new(0));
    let target = Arc::new(Target {
        calls: tx,
        gate: gate.clone(),
    });
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(
        Scheduler::new(Duration::from_millis(10), target)
            .unwrap()
            .run(shutdown_rx),
    );
    tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), rx.recv())
            .await
            .is_err()
    );
    gate.add_permits(1);
    tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    gate.add_permits(1);
    shutdown_tx.send(true).unwrap();
    task.await.unwrap();
}

#[test]
fn zero_interval_is_rejected() {
    let (tx, _rx) = mpsc::unbounded_channel();
    let target = Arc::new(Target {
        calls: tx,
        gate: Arc::new(Semaphore::new(0)),
    });
    assert!(Scheduler::new(Duration::ZERO, target).is_err());
}

#[tokio::test]
async fn occupied_legacy_lease_blocks_before_registry_is_read() {
    use meshed_daemon::scheduler::{SyncExecutor, SyncSink};
    struct Sink(std::sync::atomic::AtomicUsize);
    impl SyncSink for Sink {
        fn completed(
            &self,
            _: &meshed_protocol::OperationId,
            _: &str,
            _: u64,
            result: &Result<meshed_core::targets::TargetSyncReport, String>,
        ) {
            assert!(result.is_err());
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
    let sink = Arc::new(Sink(std::sync::atomic::AtomicUsize::new(0)));
    let root = tempfile::tempdir().unwrap();
    let canonical_root = std::fs::canonicalize(root.path()).unwrap();
    let state = canonical_root.join("state");
    let logs = canonical_root.join("logs");
    std::fs::create_dir(&state).unwrap();
    std::fs::create_dir(&logs).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&logs, std::fs::Permissions::from_mode(0o700)).unwrap();
    let _lease = meshed_core::acquire_lock(&state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let executor = SyncExecutor::new(
        root.path().join("missing-registry.json"),
        state,
        logs,
        Arc::default(),
        sink.clone(),
    )
    .unwrap();
    let expected = meshed_daemon::registry::Repository {
        source: String::new(),
        common_dir: String::new(),
        branch: String::new(),
        groups: vec![],
        commit_message: String::new(),
        command_timeout_seconds: 1,
        ssh_auth_sock: None,
        paused: false,
        sync_mode: "legacy".into(),
        targets: vec![],
    };
    assert_eq!(
        executor
            .run(
                &meshed_protocol::OperationId("test".into()),
                "one",
                1,
                &expected
            )
            .await
            .unwrap_err(),
        "legacy runner lease occupied"
    );
    assert_eq!(sink.0.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn sync_fetches_and_integrates_a_remote_only_advance() {
    use meshed_daemon::{
        registry::{Registry, Repository, Target},
        scheduler::{SyncExecutor, SyncSink},
    };
    use std::{collections::BTreeMap, path::Path, process::Command};
    struct Sink {
        entered: tokio::sync::Notify,
        release: tokio::sync::Semaphore,
        calls: std::sync::atomic::AtomicUsize,
    }
    impl SyncSink for Sink {
        fn flush(
            &self,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>>
        {
            Box::pin(async move {
                if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    self.entered.notify_one();
                    self.release
                        .acquire()
                        .await
                        .map_err(|_| "release closed")?
                        .forget();
                }
                Ok(())
            })
        }
    }
    fn git(p: &Path, args: &[&str]) -> String {
        let output = Command::new("/usr/bin/git")
            .current_dir(p)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }
    let root = common::short_tempdir();
    let root_path = std::fs::canonicalize(root.path()).unwrap();
    std::fs::set_permissions(
        &root_path,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let work = root_path.join("work");
    let remote = root_path.join("remote.git");
    let other = root_path.join("other");
    let state = root_path.join("state");
    let logs = root_path.join("logs");
    for path in [&work, &state, &logs] {
        std::fs::create_dir(path).unwrap();
    }
    use std::os::unix::fs::PermissionsExt;
    for path in [&state, &logs] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    git(&work, &["init", "-b", "main"]);
    git(&work, &["config", "user.name", "Fixture"]);
    git(&work, &["config", "user.email", "fixture@example.test"]);
    git(&work, &["config", "commit.gpgsign", "false"]);
    std::fs::write(work.join("tracked"), "first").unwrap();
    git(&work, &["add", "."]);
    git(&work, &["commit", "-m", "initial"]);
    git(
        &root_path,
        &["init", "--bare", "-b", "main", remote.to_str().unwrap()],
    );
    git(
        &work,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&work, &["push", "origin", "main"]);
    git(
        &root_path,
        &["clone", remote.to_str().unwrap(), other.to_str().unwrap()],
    );
    git(&other, &["config", "user.name", "Fixture"]);
    git(&other, &["config", "user.email", "fixture@example.test"]);
    git(&other, &["config", "commit.gpgsign", "false"]);
    std::fs::write(other.join("tracked"), "remote advance").unwrap();
    git(&other, &["add", "."]);
    git(&other, &["commit", "-m", "remote"]);
    git(&other, &["push", "origin", "main"]);
    let expected = git(&other, &["rev-parse", "HEAD"]);
    let repository = Repository {
        source: work.to_str().unwrap().into(),
        common_dir: work.join(".git").to_str().unwrap().into(),
        branch: "main".into(),
        groups: vec![],
        commit_message: "chore: sync".into(),
        command_timeout_seconds: 10,
        ssh_auth_sock: None,
        paused: false,
        sync_mode: "legacy".into(),
        targets: vec![Target {
            id: "primary".into(),
            url: remote.to_str().unwrap().into(),
            enabled: true,
            target_ref: "refs/heads/main".into(),
            checkpoint_namespace: "refs/meshed/checkpoints".into(),
        }],
    };
    let registry = Registry {
        revision: 1,
        repositories: BTreeMap::from([("test".into(), repository.clone())]),
        ..Default::default()
    };
    let path = root_path.join("registry.json");
    std::fs::write(&path, serde_json::to_vec(&registry).unwrap()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let sink = Arc::new(Sink {
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Semaphore::new(0),
        calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let executor = SyncExecutor::new(
        path.clone(),
        state.clone(),
        logs,
        Arc::default(),
        sink.clone(),
    )
    .unwrap();
    let before = git(&work, &["rev-parse", "HEAD"]);
    let mut changed = registry.clone();
    changed.repositories.get_mut("test").unwrap().targets[0].target_ref = "refs/heads/other".into();
    std::fs::write(&path, serde_json::to_vec(&changed).unwrap()).unwrap();
    assert_eq!(
        executor
            .run(
                &meshed_protocol::OperationId("test".into()),
                "test",
                1,
                &repository
            )
            .await
            .unwrap_err(),
        "registry changed"
    );
    assert_eq!(git(&work, &["rev-parse", "HEAD"]), before);
    assert!(
        !Command::new("/usr/bin/git")
            .current_dir(&remote)
            .args(["show-ref", "--verify", "--quiet", "refs/heads/other"])
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(&path, serde_json::to_vec(&registry).unwrap()).unwrap();
    let operation_id = meshed_protocol::OperationId("test".into());
    let (first, second, ()) = tokio::join!(
        executor.run(&operation_id, "test", 1, &repository),
        executor.run(&operation_id, "test", 1, &repository),
        async {
            tokio::time::timeout(std::time::Duration::from_secs(10), sink.entered.notified())
                .await
                .expect("completion did not reach flush");
            assert!(
                meshed_core::acquire_lock(&state.join("runner.lock"))
                    .unwrap()
                    .is_none(),
                "mutation acquired runner lease before status flush"
            );
            sink.release.add_permits(1);
        }
    );
    let result = first.unwrap();
    assert!(matches!(
        result.outcome,
        meshed_core::targets::TargetOutcome::Published
    ));
    assert!(
        second.is_ok(),
        "concurrent daemon run must wait: {second:?}"
    );
    assert_eq!(git(&work, &["rev-parse", "HEAD"]), expected);
}

#[test]
fn executor_rejects_non_private_state_directory() {
    use meshed_daemon::scheduler::{SyncExecutor, SyncSink};
    use std::os::unix::fs::PermissionsExt;
    struct Sink;
    impl SyncSink for Sink {}
    let root = common::short_tempdir();
    let state = root.path().join("state");
    let logs = root.path().join("logs");
    std::fs::create_dir(&state).unwrap();
    std::fs::create_dir(&logs).unwrap();
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&logs, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        SyncExecutor::new(
            root.path().join("registry.json"),
            state,
            logs,
            Arc::default(),
            Arc::new(Sink)
        )
        .is_err()
    );
}
