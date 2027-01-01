mod common;

use std::process::Command;

#[test]
fn executable_refuses_defaults_and_writer_activation() {
    let executable = env!("CARGO_BIN_EXE_meshed-daemon");
    let missing = Command::new(executable).output().unwrap();
    assert!(!missing.status.success());
    let writer = Command::new(executable)
        .arg("--enable-writer")
        .output()
        .unwrap();
    assert!(!writer.status.success());
}

#[tokio::test]
async fn executable_serves_authenticated_status_with_explicit_existing_state() {
    use meshed_daemon::{
        operations::{Begin, OperationStore},
        registry::Registry,
    };
    use meshed_protocol::{
        ClientFrameV1, ClientId, CommandResultV1, CommandV1, IdempotencyKey, OperationState,
        RepoId, RequestId, RequestV1, SecretBytes, ServerFrameV1, VERSION, read_frame, write_frame,
    };
    use std::{collections::BTreeMap, os::unix::fs::PermissionsExt, time::Duration};
    let root = common::short_tempdir();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let runtime = root.path().join("runtime");
    std::fs::create_dir(&runtime).unwrap();
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
    let registry_path = root.path().join("registry.json");
    let registry = Registry {
        revision: 1,
        repositories: BTreeMap::new(),
        ..Default::default()
    };
    std::fs::write(&registry_path, serde_json::to_vec(&registry).unwrap()).unwrap();
    std::fs::set_permissions(&registry_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let base = [
        "--runtime",
        runtime.to_str().unwrap(),
        "--registry",
        registry_path.to_str().unwrap(),
    ];
    let run_init = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_meshed-daemon"))
            .args(base)
            .arg("--init")
            .args(extra)
            .output()
            .unwrap()
    };
    // A restart is not an implicit first run. A typo must not mint a
    // credential and make a subsequent explicit initialization impossible.
    assert!(
        !Command::new(env!("CARGO_BIN_EXE_meshed-daemon"))
            .args(base)
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(std::fs::read_dir(&runtime).unwrap().count(), 0);
    assert!(run_init(&[]).status.success());
    let other = root.path().join("second-runtime");
    let other_base = [
        "--runtime",
        other.to_str().unwrap(),
        "--registry",
        registry_path.to_str().unwrap(),
    ];
    assert!(
        Command::new(env!("CARGO_BIN_EXE_meshed-daemon"))
            .args(other_base)
            .arg("--init")
            .status()
            .unwrap()
            .success()
    );
    let path = runtime.join("operations.json");
    let mut store = OperationStore::open(&path).unwrap();
    let op = match store
        .begin(
            &ClientId("native".into()),
            &IdempotencyKey("saved".into()),
            &CommandV1::SyncNow {
                repo_id: RepoId("repo".into()),
            },
        )
        .unwrap()
    {
        Begin::New(op) => op,
        _ => panic!(),
    };
    store
        .finish(&op.operation_id, OperationState::Succeeded, None)
        .unwrap();
    drop(store);
    let before = std::fs::read(&path).unwrap();
    assert!(!run_init(&[]).status.success());
    assert!(
        !run_init(&["--writer-state", runtime.to_str().unwrap()])
            .status
            .success()
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let invalid_state = root.path().join("unwritable");
    std::fs::create_dir(&invalid_state).unwrap();
    std::fs::set_permissions(&invalid_state, std::fs::Permissions::from_mode(0o500)).unwrap();
    assert!(
        !Command::new(env!("CARGO_BIN_EXE_meshed-daemon"))
            .args(base)
            .args(["--admin-state", invalid_state.to_str().unwrap()])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !Command::new(env!("CARGO_BIN_EXE_meshed-daemon"))
            .args(base)
            .args([
                "--admin-state",
                runtime.to_str().unwrap(),
                "--writer-state",
                runtime.to_str().unwrap()
            ])
            .output()
            .unwrap()
            .status
            .success()
    );
    struct ChildGuard(std::process::Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut child = ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_meshed-daemon"))
            .args([
                "--runtime",
                runtime.to_str().unwrap(),
                "--registry",
                registry_path.to_str().unwrap(),
                "--admin-state",
                runtime.to_str().unwrap(),
            ])
            .spawn()
            .unwrap(),
    );
    let socket = runtime.join("daemon.sock");
    let ready = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    if ready.is_err() {
        let _ = child.0.kill();
        let _ = child.0.wait();
        panic!("daemon did not bind");
    }
    // A second runtime must not become an independent mutation authority.
    let journal = other.join("status.json");
    let original = std::fs::read(&journal).unwrap();
    let mut competing = ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_meshed-daemon"))
            .args(other_base)
            .arg("--admin-state")
            .arg(&other)
            .spawn()
            .unwrap(),
    );
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            assert!(
                !other.join("daemon.sock").exists(),
                "two admins for one registry"
            );
            if let Some(exit) = competing.0.try_wait().unwrap() {
                assert!(!exit.success());
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(std::fs::read(&journal).unwrap(), original);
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
    write_frame(
        &mut stream,
        &ClientFrameV1::Request(RequestV1 {
            version: VERSION,
            request_id: RequestId("status".into()),
            idempotency_key: None,
            command: CommandV1::Status,
        }),
    )
    .await
    .unwrap();
    assert!(
        matches!(read_frame::<_, ServerFrameV1>(&mut stream).await.unwrap(), ServerFrameV1::Response(r) if matches!(r.result, Ok(CommandResultV1::Status(_))))
    );
    for (command, key, expect_authorized) in [
        (
            CommandV1::Pause {
                repo_id: RepoId("missing".into()),
            },
            "pause",
            true,
        ),
        (
            CommandV1::SyncNow {
                repo_id: RepoId("missing".into()),
            },
            "sync",
            false,
        ),
    ] {
        write_frame(
            &mut stream,
            &ClientFrameV1::Request(RequestV1 {
                version: VERSION,
                request_id: RequestId(key.into()),
                idempotency_key: Some(IdempotencyKey(key.into())),
                command,
            }),
        )
        .await
        .unwrap();
        let response = read_frame::<_, ServerFrameV1>(&mut stream).await.unwrap();
        match response {
            ServerFrameV1::Response(r) => assert_eq!(
                matches!(r.result, Err(meshed_protocol::ApiErrorV1::Unauthorized)),
                !expect_authorized
            ),
            _ => panic!("expected response"),
        }
    }
    unsafe {
        libc::kill(child.0.id() as i32, libc::SIGINT);
    }
    let status = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("daemon did not stop");
    assert!(status.success());
}

#[tokio::test]
async fn writer_timer_runs_after_client_exit_and_runs_again() {
    use meshed_daemon::registry::{Registry, Repository, Target};
    use meshed_protocol::{
        AggregateStateV1, ClientFrameV1, CommandResultV1, CommandV1, RequestId, RequestV1,
        SecretBytes, ServerFrameV1, VERSION, read_frame, write_frame,
    };
    use std::{collections::BTreeMap, os::unix::fs::PermissionsExt, path::Path, time::Duration};
    fn git(path: &Path, args: &[&str]) {
        let output = Command::new("/usr/bin/git")
            .current_dir(path)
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
    }
    let dir = common::short_tempdir();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let runtime = root.join("runtime");
    let state = root.join("state");
    let logs = root.join("logs");
    let work = root.join("work");
    let remote = root.join("remote.git");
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
    git(
        &root,
        &["init", "--bare", "-b", "main", remote.to_str().unwrap()],
    );
    git(
        &work,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&work, &["push", "origin", "main"]);
    let entered = root.join("entered");
    let release = root.join("release");
    let hook = remote.join("hooks/pre-receive");
    std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\ni=0\nwhile [ ! -e '{}' ] && [ $i -lt 100 ]; do sleep 0.1; i=$((i+1)); done\ntest -e '{}'\n", entered.display(), release.display(), release.display())).unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(work.join("tracked"), "changed").unwrap();
    let repository = Repository {
        source: work.to_str().unwrap().into(),
        common_dir: work.join(".git").to_str().unwrap().into(),
        branch: "main".into(),
        groups: vec![],
        commit_message: "sync".into(),
        command_timeout_seconds: 20,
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
        repositories: BTreeMap::from([("repo".into(), repository)]),
        ..Default::default()
    };
    let registry_path = root.join("registry.json");
    std::fs::write(&registry_path, serde_json::to_vec(&registry).unwrap()).unwrap();
    std::fs::set_permissions(&registry_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    common::initialize(&runtime, &registry_path);
    struct Guard(std::process::Child);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut child = Guard(
        Command::new(env!("CARGO_BIN_EXE_meshed-daemon"))
            .args([
                "--runtime",
                runtime.to_str().unwrap(),
                "--registry",
                registry_path.to_str().unwrap(),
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
    let socket = runtime.join("daemon.sock");
    tokio::time::timeout(Duration::from_secs(5), async {
        while !socket.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(8), async {
        while !entered.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("push did not reach hook");
    let credential = std::fs::read(runtime.join("admin.credential")).unwrap();
    let mut client = tokio::net::UnixStream::connect(&socket).await.unwrap();
    write_frame(
        &mut client,
        &ClientFrameV1::Authenticate {
            version: VERSION,
            credential: SecretBytes(credential),
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        read_frame::<_, ServerFrameV1>(&mut client).await.unwrap(),
        ServerFrameV1::Authenticated { .. }
    ));
    // Phases are published through a queue, so the hook can run before they show.
    let snapshot = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            write_frame(
                &mut client,
                &ClientFrameV1::Request(RequestV1 {
                    version: VERSION,
                    request_id: RequestId("status".into()),
                    idempotency_key: None,
                    command: CommandV1::Status,
                }),
            )
            .await
            .unwrap();
            let snapshot = match read_frame::<_, ServerFrameV1>(&mut client).await.unwrap() {
                ServerFrameV1::Response(r) => match r.result.unwrap() {
                    CommandResultV1::Status(s) => s,
                    _ => panic!("expected status"),
                },
                _ => panic!("expected response"),
            };
            if snapshot.repositories[0].state == AggregateStateV1::Running {
                break snapshot;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("running state was not published");
    write_frame(
        &mut client,
        &ClientFrameV1::SubscribeConfirmed {
            after_sequence: snapshot.sequence,
        },
    )
    .await
    .unwrap();
    // The writer keeps reporting progress, so events published after the status
    // reply arrive first, in order; the confirmation then carries the latest state.
    let mut latest = snapshot;
    loop {
        let frame = tokio::time::timeout(
            Duration::from_secs(3),
            read_frame::<_, ServerFrameV1>(&mut client),
        )
        .await
        .unwrap()
        .unwrap();
        match frame {
            ServerFrameV1::Event(event) => {
                assert_eq!(event.sequence, latest.sequence + 1);
                latest = event.status;
            }
            frame => {
                assert_eq!(frame, ServerFrameV1::Subscribed(latest));
                break;
            }
        }
    }
    drop(client);
    std::fs::write(&release, "release").unwrap();
    let path = runtime.join("operations.json");
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let data = std::fs::read_to_string(&path).unwrap_or_default();
            let completed = serde_json::from_str::<serde_json::Value>(&data)
                .ok()
                .and_then(|v| {
                    v.get("records").and_then(|r| r.as_array()).map(|records| {
                        records
                            .iter()
                            .filter(|r| {
                                r.get("client").and_then(|c| c.as_str()) == Some("daemon-scheduler")
                                    && matches!(
                                        r.pointer("/operation/state").and_then(|s| s.as_str()),
                                        Some("succeeded")
                                    )
                            })
                            .count()
                    })
                })
                .unwrap_or(0);
            if completed >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("two scheduler receipts after client exit");
    let local = Command::new("/usr/bin/git")
        .current_dir(&work)
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    let remote_head = Command::new("/usr/bin/git")
        .current_dir(&remote)
        .args(["rev-parse", "refs/heads/main"])
        .output()
        .unwrap();
    assert!(local.status.success() && remote_head.status.success());
    assert_eq!(local.stdout, remote_head.stdout);
    // Losing the registry must invalidate current success, retain historical
    // verification, and recover on the next tick without restarting the service.
    let saved = root.join("saved-registry.json");
    std::fs::rename(&registry_path, &saved).unwrap();
    let wait_status = |expected| {
        let path = runtime.join("status.json");
        async move {
            tokio::time::timeout(Duration::from_secs(8), async {
                loop {
                    let journal: serde_json::Value =
                        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                    let status: meshed_protocol::StatusSnapshotV1 =
                        serde_json::from_value(journal["snapshot"].clone()).unwrap();
                    if status.aggregate == expected {
                        return status;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .expect("scheduled status did not change")
        }
    };
    let blocked = wait_status(AggregateStateV1::Blocked).await;
    assert_eq!(
        blocked.repositories[0].destinations[0]
            .last_verified_sha
            .as_deref(),
        Some(std::str::from_utf8(&local.stdout).unwrap().trim())
    );
    std::fs::rename(saved, &registry_path).unwrap();
    let recovered = wait_status(AggregateStateV1::Synchronized).await;
    assert!(recovered.sequence > blocked.sequence);
    unsafe {
        libc::kill(child.0.id() as i32, libc::SIGINT);
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if child.0.try_wait().unwrap().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn sigterm_holds_runtime_exclusion_until_blocked_sync_drains() {
    use meshed_daemon::registry::{Registry, Repository, Target};
    use std::{collections::BTreeMap, os::unix::fs::PermissionsExt, path::Path, time::Duration};
    fn git(path: &Path, args: &[&str]) {
        let output = Command::new("/usr/bin/git")
            .current_dir(path)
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
    }
    let dir = common::short_tempdir();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let runtime = root.join("runtime");
    let state = root.join("state");
    let logs = root.join("logs");
    let work = root.join("work");
    let remote = root.join("remote.git");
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
    git(
        &root,
        &["init", "--bare", "-b", "main", remote.to_str().unwrap()],
    );
    git(
        &work,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&work, &["push", "origin", "main"]);
    let entered = root.join("entered");
    let release = root.join("release");
    let hook = remote.join("hooks/pre-receive");
    std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\ni=0\nwhile [ ! -e '{}' ] && [ $i -lt 100 ]; do sleep 0.1; i=$((i+1)); done\ntest -e '{}'\n", entered.display(), release.display(), release.display())).unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(work.join("tracked"), "changed").unwrap();
    let repository = Repository {
        source: work.to_str().unwrap().into(),
        common_dir: work.join(".git").to_str().unwrap().into(),
        branch: "main".into(),
        groups: vec![],
        commit_message: "sync".into(),
        command_timeout_seconds: 20,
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
        repositories: BTreeMap::from([("repo".into(), repository)]),
        ..Default::default()
    };
    let registry_path = root.join("registry.json");
    std::fs::write(&registry_path, serde_json::to_vec(&registry).unwrap()).unwrap();
    std::fs::set_permissions(&registry_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    common::initialize(&runtime, &registry_path);
    struct Guard(std::process::Child);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut child = Guard(
        Command::new(env!("CARGO_BIN_EXE_meshed-daemon"))
            .args([
                "--runtime",
                runtime.to_str().unwrap(),
                "--registry",
                registry_path.to_str().unwrap(),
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
    let socket = runtime.join("daemon.sock");
    tokio::time::timeout(Duration::from_secs(5), async {
        while !socket.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(8), async {
        while !entered.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("push did not reach hook");
    unsafe {
        libc::kill(child.0.id() as i32, libc::SIGTERM);
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        child.0.try_wait().unwrap().is_none(),
        "daemon exited while push was blocked"
    );
    let second = Command::new(env!("CARGO_BIN_EXE_meshed-daemon"))
        .args([
            "--runtime",
            runtime.to_str().unwrap(),
            "--registry",
            registry_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !second.status.success(),
        "second daemon acquired runtime during drain"
    );
    std::fs::write(&release, "release").unwrap();
    let status = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("daemon did not drain");
    assert!(status.success());
    let mut restarted = Guard(
        Command::new(env!("CARGO_BIN_EXE_meshed-daemon"))
            .args([
                "--runtime",
                runtime.to_str().unwrap(),
                "--registry",
                registry_path.to_str().unwrap(),
            ])
            .spawn()
            .unwrap(),
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        while !socket.exists() {
            assert!(restarted.0.try_wait().unwrap().is_none(), "restart failed");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("restart did not bind");
    unsafe {
        libc::kill(restarted.0.id() as i32, libc::SIGTERM);
    }
    let status = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(status) = restarted.0.try_wait().unwrap() {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("restart did not stop");
    assert!(status.success());
}

#[test]
fn help_needs_no_runtime_and_never_initializes() {
    let dir = common::short_tempdir();
    for flag in ["--help", "-h"] {
        let output = Command::new(env!("CARGO_BIN_EXE_meshed-daemon"))
            .arg(flag)
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(!output.stdout.is_empty());
        assert!(dir.path().read_dir().unwrap().next().is_none());
    }
}

#[test]
fn login_restart_pauses_when_handoff_is_pending_or_unreadable() {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        process::Stdio,
        thread,
        time::{Duration, Instant},
    };
    let root = common::short_tempdir();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let runtime = root.path().join("runtime");
    fs::create_dir(&runtime).unwrap();
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
    let registry = root.path().join("registry.json");
    let state = root.path().join("state");
    let logs = root.path().join("logs");
    fs::create_dir(&state).unwrap();
    fs::create_dir(&logs).unwrap();
    fs::write(
        &registry,
        br#"{"version":2,"revision":1,"repositories":{}}"#,
    )
    .unwrap();
    fs::set_permissions(&registry, fs::Permissions::from_mode(0o600)).unwrap();
    let base = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_meshed-daemon"));
        command
            .arg("--runtime")
            .arg(&runtime)
            .arg("--registry")
            .arg(&registry);
        command
    };
    assert!(base().arg("--init").status().unwrap().success());
    let original = fs::read(runtime.join("status.json")).unwrap();
    let journal = root
        .path()
        .join(meshed_core::ownership::MANAGED_HANDOFF_JOURNAL);
    for marker in [
        br#"{"pending":{"phase":"before publication"},"prior":null}"#.as_slice(),
        br#"{"pending":{"phase":"after publication"},"prior":null}"#.as_slice(),
        b"malformed",
    ] {
        fs::write(&journal, marker).unwrap();
        fs::set_permissions(&journal, fs::Permissions::from_mode(0o600)).unwrap();
        let mut child = base()
            .arg("--writer-state")
            .arg(&state)
            .arg("--writer-logs")
            .arg(&logs)
            .args(["--interval-seconds", "300", "--no-v1"])
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("daemon failed to defer startup");
            }
            thread::sleep(Duration::from_millis(10));
        }
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("startup deferred"));
        assert!(!runtime.join("daemon.sock").exists());
        assert_eq!(fs::read(runtime.join("status.json")).unwrap(), original);
    }
}
