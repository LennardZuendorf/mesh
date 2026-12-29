use meshed_daemon::registry::{Registry, RegistryError, TargetValidator};
use serde_json::json;

fn fixture() -> serde_json::Value {
    json!({"version":2,"revision":1,"repositories":{"repo":{"source":"/tmp/source","common_dir":"/tmp/common","branch":"main","groups":[{"path":"docs","commit_message":"docs"}],"commit_message":"sync","command_timeout_seconds":30,"ssh_auth_sock":"/tmp/agent.sock","paused":true,"targets":[{"id":"one","url":"/tmp/remote","enabled":true,"target_ref":"refs/heads/main","checkpoint_namespace":"refs/meshed/checkpoints"}]}}})
}
struct Valid;
impl TargetValidator for Valid {
    async fn validate(
        &self,
        _: &meshed_daemon::registry::Repository,
        _: &[meshed_daemon::registry::Target],
    ) -> Result<(), RegistryError> {
        Ok(())
    }
}
#[test]
fn strict_schema_and_roundtrip() {
    let input = fixture();
    let registry = Registry::parse(&serde_json::to_vec(&input).unwrap()).unwrap();
    let reloaded = Registry::parse(&serde_json::to_vec(&registry).unwrap()).unwrap();
    assert_eq!(registry, reloaded);
    let mut invalid = input;
    invalid["repositories"]["repo"]["unknown"] = json!(1);
    assert!(Registry::parse(&serde_json::to_vec(&invalid).unwrap()).is_err());
}
#[tokio::test]
async fn apply_targets_rejects_stale_revision() {
    let mut registry = Registry::parse(&serde_json::to_vec(&fixture()).unwrap()).unwrap();
    let targets = registry.repositories["repo"].targets.clone();
    let preview = registry
        .preview_targets("repo", 1, targets, &Valid)
        .await
        .unwrap();
    registry.revision = 2;
    assert!(matches!(
        registry.apply_targets(preview, &Valid).await,
        Err(RegistryError::StaleRevision)
    ));
}
#[test]
fn invalid_modes_and_oversized_target_sets_fail() {
    let mut value = fixture();
    value["repositories"]["repo"]["sync_mode"] = json!("daily_history");
    assert!(Registry::parse(&serde_json::to_vec(&value).unwrap()).is_err());
    let mut value = fixture();
    value["repositories"]["repo"]["targets"] = json!((0..33).map(|i| json!({"id":format!("t{i}"),"url":"/tmp/r","enabled":true,"target_ref":"refs/heads/main","checkpoint_namespace":"refs/meshed/checkpoints"})).collect::<Vec<_>>());
    assert!(matches!(
        Registry::parse(&serde_json::to_vec(&value).unwrap()),
        Err(RegistryError::Capacity)
    ));
}
#[tokio::test]
async fn durable_apply_rechecks_disk_revision_and_retains_remote_data() {
    use meshed_daemon::registry::RegistryStore;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    write_private(&path, &serde_json::to_vec(&fixture()).unwrap());
    let remote = dir.path().join("remote");
    std::fs::write(&remote, b"retained").unwrap();
    let store = RegistryStore::new(path.clone());
    let loaded = Registry::parse(&std::fs::read(&path).unwrap()).unwrap();
    let mut targets = loaded.repositories["repo"].targets.clone();
    targets[0].url = remote.to_str().unwrap().into();
    let preview = loaded
        .preview_targets("repo", 1, targets, &Valid)
        .await
        .unwrap();
    store.apply_targets(preview.clone(), &Valid).await.unwrap();
    assert!(matches!(
        store.apply_targets(preview, &Valid).await,
        Err(RegistryError::StaleRevision)
    ));
    assert_eq!(std::fs::read(remote).unwrap(), b"retained");
    assert_eq!(
        Registry::parse(&std::fs::read(path).unwrap())
            .unwrap()
            .revision,
        2
    );
}
#[tokio::test]
async fn validation_failure_cannot_apply_or_mutate_registry() {
    struct Reject;
    impl TargetValidator for Reject {
        async fn validate(
            &self,
            _: &meshed_daemon::registry::Repository,
            _: &[meshed_daemon::registry::Target],
        ) -> Result<(), RegistryError> {
            Err(RegistryError::Validation)
        }
    }
    let mut registry = Registry::parse(&serde_json::to_vec(&fixture()).unwrap()).unwrap();
    let targets = registry.repositories["repo"].targets.clone();
    assert!(matches!(
        registry
            .preview_targets("repo", 1, targets.clone(), &Reject)
            .await,
        Err(RegistryError::Validation)
    ));
    let preview = registry
        .preview_targets("repo", 1, targets, &Valid)
        .await
        .unwrap();
    let before = registry.clone();
    assert!(matches!(
        registry.apply_targets(preview, &Reject).await,
        Err(RegistryError::Validation)
    ));
    assert_eq!(registry, before);
}
#[test]
fn duplicate_keys_and_credentials_are_rejected() {
    assert!(
        Registry::parse(br#"{"version":2,"version":2,"revision":1,"repositories":{}}"#).is_err()
    );
    let mut value = fixture();
    value["repositories"]["repo"]["targets"][0]["url"] =
        json!("https://user:secret@example.com/repo");
    assert!(Registry::parse(&serde_json::to_vec(&value).unwrap()).is_err());
}
#[test]
fn status_admission_is_bounded() {
    let mut value = fixture();
    let template = value["repositories"]["repo"].clone();
    let mut repos = serde_json::Map::new();
    for i in 0..32 {
        let mut repo = template.clone();
        repo["common_dir"] = json!(format!("/tmp/common{i}"));
        repo["source"] = json!(format!("/tmp/source{i}"));
        repo["targets"] = json!((0..32).map(|j| json!({"id":format!("target{j}"),"url":"/tmp/r","enabled":true,"target_ref":"refs/heads/main","checkpoint_namespace":"refs/meshed/checkpoints"})).collect::<Vec<_>>());
        repos.insert(format!("repo{i}"), repo);
    }
    value["repositories"] = repos.into();
    assert!(matches!(
        Registry::parse(&serde_json::to_vec(&value).unwrap()),
        Err(RegistryError::Capacity)
    ));
}
#[tokio::test]
async fn store_revalidates_repository_and_target_before_writing() {
    struct Reject;
    impl TargetValidator for Reject {
        async fn validate(
            &self,
            _: &meshed_daemon::registry::Repository,
            _: &[meshed_daemon::registry::Target],
        ) -> Result<(), RegistryError> {
            Err(RegistryError::Validation)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let bytes = serde_json::to_vec(&fixture()).unwrap();
    write_private(&path, &bytes);
    let registry = Registry::parse(&bytes).unwrap();
    let preview = registry
        .preview_targets(
            "repo",
            1,
            registry.repositories["repo"].targets.clone(),
            &Valid,
        )
        .await
        .unwrap();
    let store = meshed_daemon::registry::RegistryStore::new(path.clone());
    assert!(matches!(
        store.apply_targets(preview, &Reject).await,
        Err(RegistryError::Validation)
    ));
    assert_eq!(std::fs::read(path).unwrap(), bytes);
}
#[tokio::test]
async fn store_rejects_fifo_without_blocking() {
    use std::os::unix::ffi::OsStrExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let registry = Registry::parse(&serde_json::to_vec(&fixture()).unwrap()).unwrap();
    let preview = registry
        .preview_targets(
            "repo",
            1,
            registry.repositories["repo"].targets.clone(),
            &Valid,
        )
        .await
        .unwrap();
    let fifo = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    assert!(
        meshed_daemon::registry::RegistryStore::new(path)
            .apply_targets(preview, &Valid)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn shared_target_validation_rejects_noncanonical_configuration() {
    for (field, invalid) in [
        ("id", "Upper.name"),
        ("target_ref", "refs/tags/main"),
        ("url", "https://example.com/repo?secret=x"),
        ("checkpoint_namespace", "refs/../bad"),
    ] {
        let mut value = fixture();
        value["repositories"]["repo"]["targets"][0][field] = json!(invalid);
        assert!(
            Registry::parse(&serde_json::to_vec(&value).unwrap()).is_err(),
            "{field}"
        );
    }
}
#[tokio::test]
async fn store_enrollment_and_pause_are_revision_checked() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    write_private(&path, &serde_json::to_vec(&fixture()).unwrap());
    let store = meshed_daemon::registry::RegistryStore::new(path);
    let registry = store.load().unwrap();
    let mut repo = registry.repositories["repo"].clone();
    repo.source = "/tmp/second".into();
    repo.common_dir = "/tmp/second-git".into();
    repo.paused = false;
    let preview = registry
        .preview_enrollment("second", 1, repo, &Valid)
        .await
        .unwrap();
    let next = store.apply_enrollment(preview, &Valid).await.unwrap();
    assert!(next.repositories["second"].paused);
    assert!(matches!(
        store.set_paused("second", 1, false).await,
        Err(RegistryError::StaleRevision)
    ));
    assert!(
        !store
            .set_paused("second", 2, false)
            .await
            .unwrap()
            .repositories["second"]
            .paused
    );
}
#[tokio::test]
async fn publication_preserves_unrelated_files_and_rejects_overlapping_roots() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    write_private(&path, &serde_json::to_vec(&fixture()).unwrap());
    let foreign = dir.path().join(".registry.json.foreign.tmp");
    std::fs::write(&foreign, "foreign").unwrap();
    let store = meshed_daemon::registry::RegistryStore::new(path);
    let registry = store.load().unwrap();
    let mut nested = registry.repositories["repo"].clone();
    nested.source = "/tmp/source/nested".into();
    nested.common_dir = "/tmp/other-common".into();
    assert!(
        registry
            .preview_enrollment("nested", 1, nested, &Valid)
            .await
            .is_err()
    );
    store.set_paused("repo", 1, false).await.unwrap();
    assert_eq!(std::fs::read(foreign).unwrap(), b"foreign");
}
#[tokio::test]
async fn preview_rejects_replaced_repository_at_same_revision() {
    let mut registry = Registry::parse(&serde_json::to_vec(&fixture()).unwrap()).unwrap();
    let preview = registry
        .preview_targets(
            "repo",
            1,
            registry.repositories["repo"].targets.clone(),
            &Valid,
        )
        .await
        .unwrap();
    registry.repositories.get_mut("repo").unwrap().branch = "other".into();
    assert!(matches!(
        registry.apply_targets(preview, &Valid).await,
        Err(RegistryError::StaleRevision)
    ));
}
#[tokio::test]
async fn in_place_edit_during_validation_is_preserved() {
    struct Edit(std::path::PathBuf);
    impl TargetValidator for Edit {
        async fn validate(
            &self,
            _: &meshed_daemon::registry::Repository,
            _: &[meshed_daemon::registry::Target],
        ) -> Result<(), RegistryError> {
            let mut value = fixture();
            value["repositories"]["repo"]["branch"] = json!("external");
            std::fs::write(&self.0, serde_json::to_vec(&value).unwrap()).unwrap();
            Ok(())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    write_private(&path, &serde_json::to_vec(&fixture()).unwrap());
    let store = meshed_daemon::registry::RegistryStore::new(path.clone());
    let registry = store.load().unwrap();
    let preview = registry
        .preview_targets(
            "repo",
            1,
            registry.repositories["repo"].targets.clone(),
            &Valid,
        )
        .await
        .unwrap();
    assert!(
        store
            .apply_targets(preview, &Edit(path.clone()))
            .await
            .is_err()
    );
    assert_eq!(
        store.load().unwrap().repositories["repo"].branch,
        "external"
    );
}
#[test]
fn rejects_public_and_hardlinked_registry() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    write_private(&path, &serde_json::to_vec(&fixture()).unwrap());
    let store = meshed_daemon::registry::RegistryStore::new(path.clone());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(store.load().is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::hard_link(&path, dir.path().join("linked")).unwrap();
    assert!(store.load().is_err());
}
fn write_private(path: &std::path::Path, bytes: &[u8]) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(
        path.parent().unwrap(),
        std::fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    std::fs::write(path, bytes).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

#[tokio::test]
async fn writer_claim_survives_registry_replacement_and_excludes_shared_state() {
    use meshed_daemon::registry::RegistryStore;
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let path = root.join("registry.json");
    write_private(&path, &serde_json::to_vec(&fixture()).unwrap());
    let store = RegistryStore::new(path.clone());
    let first = meshed_daemon::ipc::Runtime::create(&root.join("first")).unwrap();
    let second = meshed_daemon::ipc::Runtime::create(&root.join("second")).unwrap();
    let state = root.join("other-state");
    std::fs::create_dir(&state).unwrap();
    std::fs::set_permissions(&state, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let owner = first.claim_writer(&path, &root).unwrap();
    store.set_paused("repo", 1, false).await.unwrap();
    // Displacing a transaction lock must not displace daemon ownership.
    std::fs::rename(root.join(".registry.json.lock"), root.join("saved-lock")).unwrap();
    assert!(second.claim_writer(&path, &state).is_err());
    assert!(
        second
            .claim_writer(&state.join("other.json"), &root)
            .is_err()
    );
    drop(owner);
    let _next = second.claim_writer(&path, &state).unwrap();
    assert_eq!(store.load().unwrap().revision, 2);
}

#[test]
fn historical_daemon_preserves_disabled_targets_and_order_without_guessing_an_identity() {
    let mut input = fixture();
    let mut disabled = input["repositories"]["repo"]["targets"][0].clone();
    disabled["id"] = json!("origin");
    disabled["enabled"] = json!(false);
    disabled["url"] = json!("/tmp/second");
    input["repositories"]["repo"]["targets"]
        .as_array_mut()
        .unwrap()
        .push(disabled);
    let registry = Registry::parse(&serde_json::to_vec(&input).unwrap()).unwrap();
    let all = registry.normalized_sources().unwrap();
    let repo = &all["repo"];
    assert_eq!(repo.bindings.len(), 2);
    for (binding, target) in repo
        .bindings
        .iter()
        .zip(&registry.repositories["repo"].targets)
    {
        assert_eq!(binding.id.0, target.id);
        assert_eq!(binding.target_ref, target.target_ref);
        assert_eq!(binding.url, target.url);
        assert_eq!(binding.enabled, target.enabled);
        assert_eq!(
            binding.checkpoint_namespace.as_ref(),
            Some(&target.checkpoint_namespace)
        );
        assert!(binding.role.is_none() && binding.profile.is_none());
    }
    assert!(repo.sync_targets().is_err());
}

#[test]
fn v1_normalizes_without_accessing_the_worktree_or_guessing_primary() {
    let config=meshed_core::validate_config(json!({"version":1,"repos":[{"id":"notes","path":"/tmp/notes", "branch":"main","commitMessage":"chore: sync","remotes":[{"name":"mirror","url":"/tmp/second"},{"name":"origin","url":"/tmp/first"}]}]})).unwrap();
    let source = meshed_core::source::Source::from_v1(&config.repos[0]).unwrap();
    assert_eq!(source.bindings[0].url, "/tmp/first");
    assert_eq!(source.bindings[1].url, "/tmp/second");
    for b in &source.bindings {
        assert!(b.role.is_none() && b.profile.is_none());
        assert_eq!(
            b.checkpoint_namespace.as_deref(),
            Some("refs/meshed/checkpoints")
        );
        assert_eq!(b.target_ref, "refs/heads/main");
    }
    assert!(source.sync_targets().is_err());
}
