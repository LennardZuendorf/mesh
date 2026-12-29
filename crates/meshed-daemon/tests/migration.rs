mod common;

use meshed_daemon::registry::Registry;
use std::{fs, path::Path, process::Command};
use tokio_util::sync::CancellationToken;
fn git(path: &Path, args: &[&str]) -> String {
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
    String::from_utf8(output.stdout).unwrap().trim().into()
}
#[tokio::test]
async fn preview_never_creates_or_deletes_probe_refs() {
    let dir = common::short_tempdir();
    let work = dir.path().join("work");
    fs::create_dir(&work).unwrap();
    git(&work, &["init", "-b", "main"]);
    git(&work, &["config", "user.name", "Test"]);
    git(&work, &["config", "user.email", "test@example.test"]);
    git(&work, &["config", "commit.gpgsign", "false"]);
    fs::write(work.join("file"), "data").unwrap();
    git(&work, &["add", "file"]);
    git(&work, &["commit", "-m", "initial"]);
    let mut urls = Vec::new();
    for name in ["origin", "mirror"] {
        let path = dir.path().join(format!("{name}.git"));
        git(
            dir.path(),
            &["init", "--bare", "-b", "main", path.to_str().unwrap()],
        );
        git(&work, &["remote", "add", name, path.to_str().unwrap()]);
        git(&work, &["push", name, "main"]);
        urls.push(path);
    }
    let local_before = git(&work, &["show-ref"]);
    let fetch_before = fs::read(work.join(".git/FETCH_HEAD")).ok();
    let before: Vec<_> = urls.iter().map(|p| git(p, &["show-ref"])).collect();
    let input = serde_json::json!({"version":1,"commandTimeoutSeconds":35,"repos":[{"id":"notes","path":work,"branch":"main","commitMessage":"chore: sync","groups":[{"path":"docs","commitMessage":"chore: docs"}],"remotes":[{"name":"mirror","url":urls[1]},{"name":"origin","url":urls[0]}]}]});
    let state = dir.path().join("state");
    fs::create_dir(&state).unwrap();
    let lease = meshed_core::acquire_lock(&state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let context = meshed_core::OperationContext {
        operation_id: meshed_core::OperationId("preview".into()),
        cancellation: CancellationToken::new(),
    };
    let registry = Registry {
        revision: 0,
        repositories: Default::default(),
        ..Default::default()
    };
    let preview = meshed_daemon::migration::preview_v1(
        &serde_json::to_vec(&input).unwrap(),
        "notes",
        &registry,
        0,
        &state,
        &lease,
        &context,
    )
    .await
    .unwrap();
    assert_eq!(
        preview.enrollment.repository().source,
        fs::canonicalize(&work).unwrap().to_str().unwrap()
    );
    assert_eq!(
        preview.enrollment.repository().common_dir,
        fs::canonicalize(work.join(".git"))
            .unwrap()
            .to_str()
            .unwrap()
    );
    assert_eq!(preview.enrollment.repository().command_timeout_seconds, 35);
    assert!(preview.enrollment.repository().paused);
    assert_eq!(
        preview
            .enrollment
            .repository()
            .targets
            .iter()
            .map(|t| t.id.as_str())
            .collect::<Vec<_>>(),
        ["origin", "mirror"]
    );
    assert_eq!(preview.enrollment.repository().groups[0].path, "docs");
    assert!(!preview.write_capability_verified);
    assert_eq!(git(&work, &["show-ref"]), local_before);
    assert_eq!(fs::read(work.join(".git/FETCH_HEAD")).ok(), fetch_before);
    let registry_path = dir.path().join("registry.json");
    fs::write(&registry_path, serde_json::to_vec(&registry).unwrap()).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&registry_path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let validator = meshed_daemon::migration::CoreValidator {
        state_dir: &state,
        lease: &lease,
        context: &context,
    };
    let stored = meshed_daemon::registry::RegistryStore::new(registry_path)
        .apply_enrollment(preview.enrollment, &validator)
        .await
        .unwrap();
    assert!(stored.repositories["notes"].paused);
    let mut bad = stored.repositories["notes"].clone();
    bad.common_dir = dir.path().to_str().unwrap().into();
    use meshed_daemon::registry::TargetValidator;
    assert!(validator.validate(&bad, &bad.targets).await.is_err());
    assert_eq!(
        before,
        urls.iter()
            .map(|p| git(p, &["show-ref"]))
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn connected_migration_refuses_before_using_personal_git() {
    use meshed_daemon::{
        migration::{CoreValidator, preview_v1},
        registry::{RegistryError, Repository, Target, TargetValidator},
    };
    // Trace only disposable Git commands in a child with transport disabled.
    // Even an attempted query using this personal configuration is a failure.
    if std::env::var_os("MESH_MIGRATION_FIXTURE").is_none() {
        let home = common::short_tempdir();
        let work = home.path().join("work");
        fs::create_dir(&work).unwrap();
        git(&work, &["init", "-b", "main"]);
        git(
            &work,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=t@example.test",
                "commit",
                "--allow-empty",
                "-m",
                "initial",
            ],
        );
        fs::write(
            home.path().join(".gitconfig"),
            "[credential]\n helper = !touch \"$HOME/helper-ran\"\n",
        )
        .unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "connected_migration_refuses_before_using_personal_git",
            ])
            .current_dir(home.path())
            .env_clear()
            .env("HOME", home.path())
            .env("PATH", "/usr/bin:/bin")
            .env("MESH_MIGRATION_FIXTURE", "1")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TRACE", home.path().join("trace"))
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("SSH_AUTH_SOCK", home.path().join("personal-agent"))
            .status()
            .unwrap();
        assert!(child.success());
        assert!(!home.path().join("helper-ran").exists());
        assert!(
            !home.path().join("trace").exists(),
            "unexpected legacy Git invocation"
        );
        return;
    }
    let dir = std::env::current_dir().unwrap();
    let work = dir.join("work");
    let lease = meshed_core::acquire_lock(&dir.join("runner.lock"))
        .unwrap()
        .unwrap();
    let context = meshed_core::OperationContext {
        operation_id: meshed_core::OperationId("preview".into()),
        cancellation: CancellationToken::new(),
    };
    let validator = CoreValidator {
        state_dir: &dir,
        lease: &lease,
        context: &context,
    };
    let repo = Repository {
        source: work.to_str().unwrap().into(),
        common_dir: work.join(".git").to_str().unwrap().into(),
        branch: "main".into(),
        commit_message: "chore: sync".into(),
        groups: vec![],
        command_timeout_seconds: 35,
        ssh_auth_sock: None,
        paused: true,
        sync_mode: "legacy".into(),
        targets: vec![],
    };
    for url in [
        "https://example.invalid/x.git",
        "ssh://git@example.invalid/x.git",
        "git@example.invalid:x.git",
    ] {
        let input = serde_json::json!({"version":1,"repos":[{
            "id":"notes","path":work,"branch":"main","commitMessage":"chore: sync",
            "remotes":[{"name":"origin","url":dir.join("local.git")},{"name":"mirror","url":url}]
        }]});
        meshed_core::config::validate_config(input.clone()).unwrap();
        assert!(matches!(
            preview_v1(
                &serde_json::to_vec(&input).unwrap(),
                "notes",
                &Registry::default(),
                0,
                &dir,
                &lease,
                &context
            )
            .await,
            Err(RegistryError::Validation)
        ));
        let target = Target {
            id: "mirror".into(),
            url: url.into(),
            enabled: true,
            target_ref: "refs/heads/main".into(),
            checkpoint_namespace: "refs/meshed/checkpoints".into(),
        };
        assert!(matches!(
            validator.validate(&repo, &[target]).await,
            Err(RegistryError::Validation)
        ));
    }
}
