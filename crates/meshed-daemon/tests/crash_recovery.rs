mod common;

use meshed_daemon::{
    operations::{Begin, OperationStore},
    registry::Registry,
};
use meshed_protocol::{
    ApiErrorV1, ClientFrameV1, ClientId, CommandResultV1, CommandV1, IdempotencyKey,
    OperationState, RepoId, RequestId, RequestV1, SecretBytes, ServerFrameV1, VERSION, read_frame,
    write_frame,
};
use std::{
    collections::BTreeMap,
    os::unix::fs::PermissionsExt,
    process::{Child, Command, Stdio},
    time::Duration,
};

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn interrupted_receipt_blocks_replay_and_new_mutations_through_daemon() {
    let tmp = common::short_tempdir();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let runtime = root.join("runtime");
    let state = root.join("state");
    let logs = root.join("logs");
    for path in [&runtime, &state, &logs] {
        std::fs::create_dir(path).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let registry_path = root.join("registry.json");
    let registry = Registry {
        version: 2,
        revision: 1,
        repositories: BTreeMap::new(),
    };
    std::fs::write(&registry_path, serde_json::to_vec(&registry).unwrap()).unwrap();
    std::fs::set_permissions(&registry_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let args = [
        "--runtime",
        runtime.to_str().unwrap(),
        "--registry",
        registry_path.to_str().unwrap(),
    ];
    let command = || {
        let mut c = Command::new(env!("CARGO_BIN_EXE_meshed-daemon"));
        c.args(args)
            .env("HOME", &root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        c
    };
    let init = command().arg("--init").output().unwrap();
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    let receipt_path = runtime.join("operations.json");
    let client = ClientId(format!("native-admin:{}", unsafe { libc::geteuid() }));
    let key = IdempotencyKey("interrupted".into());
    let sync = CommandV1::SyncNow {
        repo_id: RepoId("repo".into()),
    };
    let mut store = OperationStore::open(&receipt_path).unwrap();
    let op = match store.begin(&client, &key, &sync).unwrap() {
        Begin::New(op) => op,
        _ => panic!("expected new operation"),
    };
    store.mark_running(&op.operation_id).unwrap();
    drop(store);
    let registry_before = std::fs::read(&registry_path).unwrap();
    let foreign = root.join("foreign");
    std::fs::write(&foreign, b"foreign evidence").unwrap();
    let socket = runtime.join("daemon.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let before_collision = std::fs::read(&receipt_path).unwrap();
    let rejected = command().output().unwrap();
    assert!(!rejected.status.success());
    assert!(socket.exists());
    assert_eq!(std::fs::read(&receipt_path).unwrap(), before_collision);
    drop(listener);
    let preserved_socket = runtime.join("inspected-foreign.sock");
    std::fs::rename(&socket, &preserved_socket).unwrap();
    let lease = meshed_core::acquire_lock(&state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let lease_before = std::fs::read(state.join("runner.lock")).unwrap();
    let mut daemon = ChildGuard(
        command()
            .args([
                "--writer-state",
                state.to_str().unwrap(),
                "--writer-logs",
                logs.to_str().unwrap(),
                "--interval-seconds",
                "1",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        while !socket.exists() {
            assert!(
                daemon.0.try_wait().unwrap().is_none(),
                "daemon exited before binding"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let credential = std::fs::read(runtime.join("admin.credential")).unwrap();
    let mut stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
    write_frame(
        &mut stream,
        &ClientFrameV1::Authenticate {
            version: VERSION,
            credential: SecretBytes(credential),
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        read_frame::<_, ServerFrameV1>(&mut stream).await.unwrap(),
        ServerFrameV1::Authenticated { .. }
    ));
    async fn request(
        stream: &mut tokio::net::UnixStream,
        id: &str,
        key: Option<&str>,
        command: CommandV1,
    ) -> Result<CommandResultV1, ApiErrorV1> {
        write_frame(
            stream,
            &ClientFrameV1::Request(RequestV1 {
                version: VERSION,
                request_id: RequestId(id.into()),
                idempotency_key: key.map(|k| IdempotencyKey(k.into())),
                command,
            }),
        )
        .await
        .unwrap();
        match tokio::time::timeout(
            Duration::from_secs(5),
            read_frame::<_, ServerFrameV1>(stream),
        )
        .await
        .unwrap()
        .unwrap()
        {
            ServerFrameV1::Response(r) => r.result,
            _ => panic!("expected response"),
        }
    }
    assert!(matches!(
        request(&mut stream, "status", None, CommandV1::Status).await,
        Ok(CommandResultV1::Status(_))
    ));
    let result = request(
        &mut stream,
        "get",
        None,
        CommandV1::GetOperation {
            operation_id: op.operation_id.clone(),
        },
    )
    .await
    .unwrap();
    assert!(
        matches!(result, CommandResultV1::Operation(ref found) if found.operation_id == op.operation_id && found.state == OperationState::Blocked)
    );
    let result = request(&mut stream, "replay", Some("interrupted"), sync.clone())
        .await
        .unwrap();
    assert!(
        matches!(result, CommandResultV1::Operation(ref found) if found.operation_id == op.operation_id && found.state == OperationState::Blocked)
    );
    assert!(matches!(
        request(&mut stream, "new", Some("new"), sync).await,
        Err(ApiErrorV1::Internal)
    ));
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(
        meshed_core::acquire_lock(&state.join("runner.lock"))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        std::fs::read(state.join("runner.lock")).unwrap(),
        lease_before
    );
    assert_eq!(std::fs::read(&registry_path).unwrap(), registry_before);
    assert_eq!(std::fs::read(&foreign).unwrap(), b"foreign evidence");
    assert!(preserved_socket.exists());
    let receipt: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&receipt_path).unwrap()).unwrap();
    assert_eq!(receipt["records"].as_array().unwrap().len(), 1);
    assert_eq!(receipt["records"][0]["uncertain"], true);
    unsafe {
        libc::kill(daemon.0.id() as i32, libc::SIGTERM);
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(status) = daemon.0.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    drop(lease);
}

#[tokio::test]
async fn killed_partial_delivery_retains_uncertain_receipt_and_exclusions() {
    use meshed_daemon::{
        actor::initial_snapshot,
        registry::{Repository, Target},
        status::StatusJournal,
    };
    use std::{os::unix::fs::MetadataExt, path::Path};
    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("/usr/bin/git")
            .current_dir(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().into()
    }
    let tmp = common::short_tempdir();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let runtime = root.join("runtime");
    let state = root.join("state");
    let logs = root.join("logs");
    let work = root.join("work");
    let first = root.join("first.git");
    let second = root.join("second.git");
    for path in [&runtime, &state, &logs, &work] {
        std::fs::create_dir(path).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    git(&work, &["init", "-b", "main"]);
    git(&work, &["config", "user.name", "Fixture"]);
    git(&work, &["config", "user.email", "fixture@example.test"]);
    git(&work, &["config", "commit.gpgsign", "false"]);
    std::fs::write(work.join("tracked"), "initial").unwrap();
    git(&work, &["add", "."]);
    git(&work, &["commit", "-m", "initial"]);
    for remote in [&first, &second] {
        git(
            &root,
            &["init", "--bare", "-b", "main", remote.to_str().unwrap()],
        );
        git(&work, &["push", remote.to_str().unwrap(), "main"]);
    }
    let old = git(&second, &["rev-parse", "refs/heads/main"]);
    let entered = root.join("hook-entered");
    let release = root.join("hook-release");
    let exited = root.join("hook-exited");
    let hook = second.join("hooks/pre-receive");
    std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\ni=0\nwhile [ ! -e '{}' ] && [ $i -lt 100 ]; do sleep 0.1; i=$((i+1)); done\ntouch '{}'\nexit 1\n", entered.display(), release.display(), exited.display())).unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(work.join("tracked"), "changed").unwrap();
    let target = |id: &str, path: &Path| Target {
        id: id.into(),
        url: path.to_str().unwrap().into(),
        enabled: true,
        target_ref: "refs/heads/main".into(),
        checkpoint_namespace: "refs/meshed/checkpoints".into(),
    };
    let repo = Repository {
        source: work.to_str().unwrap().into(),
        common_dir: work.join(".git").to_str().unwrap().into(),
        branch: "main".into(),
        groups: vec![],
        commit_message: "sync".into(),
        command_timeout_seconds: 20,
        ssh_auth_sock: None,
        paused: false,
        sync_mode: "legacy".into(),
        targets: vec![target("first", &first), target("second", &second)],
    };
    let registry = Registry {
        version: 2,
        revision: 1,
        repositories: BTreeMap::from([("repo".into(), repo)]),
    };
    let registry_path = root.join("registry.json");
    std::fs::write(&registry_path, serde_json::to_vec(&registry).unwrap()).unwrap();
    std::fs::set_permissions(&registry_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    StatusJournal::create(
        &runtime.join("status.json"),
        initial_snapshot(&registry),
        16,
        4,
    )
    .unwrap();
    OperationStore::create(&runtime.join("operations.json")).unwrap();
    let daemon_command = || {
        let mut c = Command::new(env!("CARGO_BIN_EXE_meshed-daemon"));
        c.args([
            "--runtime",
            runtime.to_str().unwrap(),
            "--registry",
            registry_path.to_str().unwrap(),
        ])
        .env("HOME", &root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        c
    };
    let mut child = ChildGuard(
        daemon_command()
            .args([
                "--writer-state",
                state.to_str().unwrap(),
                "--writer-logs",
                logs.to_str().unwrap(),
                "--interval-seconds",
                "1",
            ])
            .spawn()
            .unwrap(),
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        while !entered.exists() {
            assert!(
                child.0.try_wait().unwrap().is_none(),
                "daemon exited before hook"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("hook was not reached");
    let delivered = git(&first, &["rev-parse", "refs/heads/main"]);
    assert_ne!(delivered, old);
    assert_eq!(git(&second, &["rev-parse", "refs/heads/main"]), old);
    let socket = runtime.join("daemon.sock");
    let socket_meta = std::fs::symlink_metadata(&socket).unwrap();
    let runner_path = state.join("runner.lock");
    let runner_before = std::fs::read(&runner_path).unwrap();
    let lock: serde_json::Value = serde_json::from_slice(&runner_before).unwrap();
    assert_eq!(lock["pid"].as_u64(), Some(u64::from(child.0.id())));
    child.0.kill().unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while child.0.try_wait().unwrap().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    std::fs::write(&release, "release").unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !exited.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("bounded hook did not exit");
    assert_eq!(std::fs::read(&runner_path).unwrap(), runner_before);
    assert_eq!(
        std::fs::symlink_metadata(&socket).unwrap().ino(),
        socket_meta.ino()
    );
    assert!(!daemon_command().status().unwrap().success());
    assert_eq!(std::fs::read(&runner_path).unwrap(), runner_before);
    // This socket belongs to the killed fixture process, and its inode was checked above.
    let saved_socket = runtime.join("inspected-owned.sock");
    std::fs::rename(&socket, &saved_socket).unwrap();
    let mut restarted = ChildGuard(daemon_command().spawn().unwrap());
    tokio::time::timeout(Duration::from_secs(5), async {
        while !socket.exists() {
            assert!(restarted.0.try_wait().unwrap().is_none(), "restart failed");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let receipt: serde_json::Value =
        serde_json::from_slice(&std::fs::read(runtime.join("operations.json")).unwrap()).unwrap();
    let records = receipt["records"].as_array().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["operation"]["state"], "blocked");
    assert_eq!(records[0]["uncertain"], true);
    assert_eq!(git(&first, &["rev-parse", "refs/heads/main"]), delivered);
    assert_eq!(git(&second, &["rev-parse", "refs/heads/main"]), old);
    assert_eq!(std::fs::read(&runner_path).unwrap(), runner_before);
    assert!(saved_socket.exists());
    unsafe {
        libc::kill(restarted.0.id() as i32, libc::SIGTERM);
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(status) = restarted.0.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}
