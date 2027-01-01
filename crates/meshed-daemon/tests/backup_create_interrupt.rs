//! Packaged daemons pin the gh executable. Exercise the same provisioner in a
//! disposable process with explicit, local fake tools instead of touching gh.
mod common;
use common::fake_gh;
use meshed_daemon::{activation::BindingPermits, provider::Provider, provision::Provisioner};
use meshed_protocol::{Revision, RootId, TargetId, backup::*};
use serde_json::{Value, json};
use std::{fs, os::unix::process::ExitStatusExt, path::Path, time::Duration};
use tokio::time::{sleep, timeout};

const ID: &str = "0123456789abcdef0123456789abcdef";

async fn provision(root: &Path) -> Result<(), BackupError> {
    let profile = Profile {
        profile_id: ProfileId("disk".into()),
        revision: Revision(1),
        label: "Disk".into(),
        host: "example.test".into(),
        owner: "alex".into(),
        account: Account::Github {
            user_id: 1,
            owner_id: 1,
            login: "alex".into(),
            context: Some(root.display().to_string()),
        },
        transport: Transport::Ssh {
            agent: root.join("unused.sock").display().to_string(),
        },
        byte_limit: 1024,
    };
    let binding = Binding {
        binding_id: TargetId(ID.into()),
        source_id: RootId("source".into()),
        profile_id: profile.profile_id.clone(),
        profile_revision: profile.revision,
        revision: Revision(1),
        role: Role::Primary,
        location: Location {
            url: format!("git@example.test:alex/mesh-{ID}.git"),
        },
        owner: profile.owner.clone(),
        access: AccessPolicy {
            private: true,
            reviewed: true,
            readers: vec![profile.owner.clone()],
            incomplete: true,
        },
        remote_id: None,
        device_ref: "refs/heads/mesh-device".into(),
    };
    let provider = Provider::with_tools(root, &root.join("hold-reply"), &root.join("ssh"));
    let permit = BindingPermits::default()
        .try_acquire(&binding.binding_id)?
        .unwrap();
    Provisioner::new(root, provider)
        .ensure(&profile, &binding, &permit, 19)
        .await
        .map(|_| ())
}

#[tokio::test]
async fn kill_after_private_create_never_reposts_or_adopts_by_name() {
    const CHILD: &str = "MESH_TEST_PRIVATE_CREATE_CHILD";
    if let Some(dir) = std::env::var_os(CHILD) {
        let result = provision(Path::new(&dir)).await;
        panic!("create returned before interruption: {result:?}");
    }
    let dir = fake_gh::storage();
    let root = dir.path();
    fake_gh::install(root);
    fake_gh::ssh(root);
    fake_gh::respond(root, "GET /user", 200, json!({"login":"alex","id":1}));
    fake_gh::respond(root, &format!("GET /repos/alex/mesh-{ID}"), 404, json!({}));
    fake_gh::respond(root, "POST /user/repos", 201, json!({"id":8}));
    fake_gh::script(
        &root.join("hold-reply"),
        r#"#!/bin/sh
./gh "$@" > response
status=$?
if test "$status" = 0 && test -f post-seen && test ! -f release; then
    touch accepted
    n=0
    until test -f release; do
        n=$((n+1))
        test "$n" -lt 400 || exit 1
        sleep 0.05
    done
    touch released
fi
cat response
exit "$status"
"#,
    );
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .env_clear()
        .env(CHILD, root)
        .env("HOME", root)
        .current_dir(root)
        .args([
            "--exact",
            "kill_after_private_create_never_reposts_or_adopts_by_name",
        ])
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    timeout(Duration::from_secs(10), async {
        while !root.join("accepted").exists() {
            assert!(child.try_wait().unwrap().is_none());
            sleep(Duration::from_millis(10)).await;
        }
        child.start_kill().unwrap();
        assert_eq!(child.wait().await.unwrap().signal(), Some(libc::SIGKILL));
        fs::write(root.join("release"), "").unwrap();
        while !root.join("released").exists() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let intent = || {
        serde_json::from_slice::<Value>(
            &fs::read(root.join(format!("provision-{ID}.json"))).unwrap(),
        )
        .unwrap()
    };
    assert_eq!(intent()["phase"], "creating");
    let requests = fake_gh::requests(root);
    assert_eq!(requests.iter().filter(|r| r["method"] == "POST").count(), 1);
    assert_eq!(
        requests.last().unwrap()["body"],
        json!({
            "name":format!("mesh-{ID}"), "private":true, "auto_init":false
        })
    );
    for _ in 0..2 {
        assert_eq!(provision(root).await, Err(BackupError::Unverified));
        assert_eq!(intent()["phase"], "needs_review");
        assert!(intent()["remote_id"].is_null());
        assert_eq!(fake_gh::requests(root), requests);
        assert!(!root.join("transport").exists());
    }
}
