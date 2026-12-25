mod common;

use meshed_daemon::{
    actor::initial_snapshot,
    recovery::observe_clean_start,
    registry::{Registry, Repository, Target},
};
use meshed_protocol::{AggregateStateV1, DeliveryResultV1};
use std::{collections::BTreeMap, os::unix::fs::PermissionsExt, path::Path, process::Command};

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
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}
#[tokio::test]
async fn restart_observes_only_clean_matching_persisted_delivery() {
    let temp = common::short_tempdir();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let work = root.join("work");
    let state = root.join("state");
    let remote = root.join("remote.git");
    for path in [&work, &state] {
        std::fs::create_dir(path).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    git(&work, &["init", "-b", "main"]);
    git(&work, &["config", "user.name", "Fixture"]);
    git(&work, &["config", "user.email", "fixture@example.test"]);
    git(&work, &["config", "commit.gpgsign", "false"]);
    std::fs::write(work.join("file"), "first").unwrap();
    git(&work, &["add", "."]);
    git(&work, &["commit", "-m", "initial"]);
    git(
        &root,
        &["init", "--bare", "-b", "main", remote.to_str().unwrap()],
    );
    git(&work, &["push", remote.to_str().unwrap(), "main"]);
    let head = git(&work, &["rev-parse", "HEAD"]);
    let repo = Repository {
        source: work.to_str().unwrap().into(),
        common_dir: work.join(".git").to_str().unwrap().into(),
        branch: "main".into(),
        groups: vec![],
        commit_message: "sync".into(),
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
        repositories: BTreeMap::from([("repo".into(), repo)]),
        ..Default::default()
    };
    let path = root.join("registry.json");
    std::fs::write(&path, serde_json::to_vec(&registry).unwrap()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut snapshot = initial_snapshot(&registry);
    let dest = &mut snapshot.repositories[0].destinations[0];
    dest.latest_result = DeliveryResultV1::Delivered;
    dest.last_verified_sha = Some(head.clone());
    observe_clean_start(&path, &registry, &state, &mut snapshot).await;
    assert_eq!(
        snapshot.repositories[0].state,
        AggregateStateV1::Synchronized
    );
    std::fs::write(work.join("file"), "dirty").unwrap();
    snapshot.repositories[0].state = AggregateStateV1::Unavailable;
    observe_clean_start(&path, &registry, &state, &mut snapshot).await;
    assert_eq!(
        snapshot.repositories[0].state,
        AggregateStateV1::Unavailable
    );
    git(&work, &["checkout", "--", "file"]);
    git(&remote, &["update-ref", "-d", "refs/heads/main"]);
    observe_clean_start(&path, &registry, &state, &mut snapshot).await;
    assert_eq!(
        snapshot.repositories[0].state,
        AggregateStateV1::Unavailable
    );
    git(&work, &["push", remote.to_str().unwrap(), "main"]);
    snapshot.repositories[0].destinations[0].latest_result = DeliveryResultV1::Failed;
    observe_clean_start(&path, &registry, &state, &mut snapshot).await;
    assert_eq!(
        snapshot.repositories[0].state,
        AggregateStateV1::Unavailable
    );
    assert_eq!(
        snapshot.repositories[0].destinations[0].latest_result,
        DeliveryResultV1::Failed
    );
    assert_eq!(git(&work, &["rev-parse", "HEAD"]), head);
    assert!(git(&work, &["status", "--porcelain=v1"]).is_empty());
}
