//! folder-backup/2 — keep legacy sync and independent backups separate.
use meshed_daemon::{
    backup::{SourceRecord, storage_key},
    registry::{Registry, RegistryError, RegistryStore},
};
use meshed_protocol::{backup::*, *};
use std::{fs, os::unix::fs::PermissionsExt};

fn legacy() -> Registry {
    Registry::parse(
        br#"{"version":2,"revision":7,"repositories":{"repo":{
        "source":"/projects/legacy","common_dir":"/projects/legacy/.git","branch":"main",
        "groups":[],"commit_message":"save","command_timeout_seconds":60,"paused":false,
        "targets":[{"id":"origin","url":"https://example.test/team/legacy","enabled":true,
        "target_ref":"refs/heads/main","checkpoint_namespace":"refs/meshed/checkpoints"}]}}}"#,
    )
    .unwrap()
}

fn backups() -> Registry {
    let mut reg = legacy().upgrade_v2().unwrap();
    reg.revision += 1;
    let profile = Profile {
        profile_id: ProfileId("archive".into()),
        revision: Revision(1),
        label: "Archive".into(),
        host: "example.test".into(),
        owner: "team".into(),
        account: Account::Generic { name: "git".into() },
        transport: Transport::Ssh {
            agent: "/control/agent.sock".into(),
        },
        byte_limit: 1000,
    };
    reg.profiles.insert("archive".into(), profile.clone());
    for (ino, id) in [(1, "home"), (2, "work")] {
        let source_id = RootId(id.into());
        reg.sources.insert(
            id.into(),
            SourceRecord {
                source: Source {
                    source_id: source_id.clone(),
                    label: "Notes".into(),
                    path: format!("/{id}/Notes"),
                    mode: SourceMode::Backup,
                    exclusions: vec![],
                    paused: true,
                },
                dev: 1,
                ino,
                common_dir: None,
            },
        );
        let key = format!("dest-{id}");
        reg.bindings.insert(
            key.clone(),
            Binding {
                binding_id: TargetId(key),
                source_id,
                profile_id: profile.profile_id.clone(),
                profile_revision: profile.revision,
                revision: Revision(1),
                role: Role::Primary,
                location: Location {
                    url: format!("ssh://git@example.test/team/{id}.git"),
                },
                owner: "team".into(),
                access: AccessPolicy {
                    private: true,
                    reviewed: true,
                    readers: vec![],
                    incomplete: true,
                },
                remote_id: None,
                device_ref: "refs/heads/mesh-device".into(),
            },
        );
    }
    reg
}

#[test]
fn v2_remains_legacy() {
    let original = legacy();
    let upgraded = original.upgrade_v2().unwrap();
    assert_eq!(upgraded.repositories, original.repositories);
    assert_eq!(upgraded.version, 3);
    assert!(upgraded.sources.is_empty());
    let mut v = serde_json::to_value(&original).unwrap();
    assert_eq!(v.as_object().unwrap().len(), 3);
    v["profiles"] = serde_json::json!({});
    assert!(Registry::parse(&serde_json::to_vec(&v).unwrap()).is_err());
    assert!(
        Registry::parse(br#"{"version":2,"revision":1,"repositories":{},"repositories":{}}"#)
            .is_err()
    );
}

#[test]
fn same_name_distinct_storage() {
    let r = backups();
    let a = &r.bindings["dest-home"];
    let b = &r.bindings["dest-work"];
    assert_ne!(a.binding_id, b.binding_id);
    assert_ne!(a.location, b.location);
    assert_eq!(
        Registry::parse(&serde_json::to_vec(&r).unwrap()).unwrap(),
        r
    );
}

#[test]
fn source_remote_default_ports_cannot_hide_shared_storage() {
    let expected = storage_key("https://github.com/alex/notes.git");
    for remote in [
        "https://github.com:443/alex/notes.git",
        "HTTPS://Alex@GitHub.com:443/Alex/Notes.GIT/",
        "http://github.com:80/alex/notes",
        "ssh://git@github.com:22/alex/notes.git",
        "git@github.com:alex/notes.git",
    ] {
        assert_eq!(storage_key(remote), expected, "{remote}");
    }

    let mut r = backups();
    r.repositories.get_mut("repo").unwrap().targets[0].url =
        "https://example.test:443/team/work.git".into();
    assert!(r.check_backups().is_err());
}

#[test]
fn scp_and_url_path_variants_cannot_hide_shared_storage() {
    let expected = storage_key("ssh://git@example.test/team/notes.git");
    for remote in [
        "git@example.test:/team/notes.git",
        "ssh://git@example.test.:22/team/notes.git",
        "https://%65xample.test/team/notes.git",
        "git@example.test://team///notes.git/",
        "git@example.test:./team/./notes.GIT/.",
        "ssh://git@example.test:22//./team/archive/../notes.git",
        "https://example.test/team/%6Eotes%2Egit",
        "https://example.test/%74eam%2Fnotes.git/",
        "ssh://git@example.test/%74eam/notes.git",
    ] {
        assert_eq!(storage_key(remote), expected, "{remote}");
    }
    assert_ne!(storage_key("git@example.test:/other/notes.git"), expected);
    assert_ne!(
        storage_key("git@example.test:/team/notes.git.bak"),
        expected
    );
    assert_ne!(storage_key("/team/notes.git"), storage_key("/team/notes"));
}

#[test]
fn nondefault_ports_remain_distinct_from_default_ports_and_path_components() {
    let expected = storage_key("https://example.test/team/work.git");
    for remote in [
        "https://example.test:22/team/work.git",
        "http://example.test:443/team/work.git",
        "ssh://git@example.test:443/team/work.git",
        "ssh://git@example.test:2222/team/work.git",
    ] {
        assert_ne!(storage_key(remote), expected, "{remote}");
    }
    assert_ne!(
        storage_key("ssh://git@example.test:2222/team/work.git"),
        storage_key("git@example.test:2222/team/work.git")
    );
    assert_ne!(
        storage_key("ssh://git@example.test:8443/team/work.git"),
        storage_key("https://example.test:8443/team/work.git")
    );
}

#[test]
fn invalid_role_or_duplicate_ref() {
    let mut r = backups();
    r.bindings.get_mut("dest-home").unwrap().device_ref = "refs/heads/arbitrary".into();
    assert!(r.check_backups().is_err());
    let mut r = backups();
    r.bindings.get_mut("dest-home").unwrap().role = Role::Copy;
    assert!(r.check_backups().is_err());
    let mut r = backups();
    r.bindings.get_mut("dest-home").unwrap().location.url = "git@example.test:team/work".into();
    assert!(r.check().is_err());
    let mut r = backups();
    r.bindings.get_mut("dest-home").unwrap().location.url =
        "git@example.test:team/legacy.git".into();
    assert!(r.check().is_err());
    let mut r = backups();
    r.sources.get_mut("work").unwrap().ino = 1;
    assert!(r.check().is_err());
}

#[test]
fn private_original_survives_interrupted_publication() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let copy = dir.path().join("registry.json.v2");
    let bytes = serde_json::to_vec_pretty(&legacy()).unwrap();
    let private = |p: &std::path::Path, bytes: &[u8]| {
        fs::write(p, bytes).unwrap();
        fs::set_permissions(p, fs::Permissions::from_mode(0o600)).unwrap();
    };
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    private(&path, &bytes);
    let store = RegistryStore::new(path.clone());
    let mut invalid = backups();
    invalid.bindings.clear();
    assert!(store.commit_backups(&legacy(), &invalid).is_err());
    assert!(!copy.exists());
    let mut stale = legacy();
    stale.repositories.get_mut("repo").unwrap().paused = true;
    assert!(matches!(
        store.commit_backups(&stale, &backups()),
        Err(RegistryError::StaleRevision)
    ));
    private(&copy, b"foreign");
    assert!(store.commit_backups(&legacy(), &backups()).is_err());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read(&copy).unwrap(), b"foreign");
    private(&copy, &bytes);
    store.commit_backups(&legacy(), &backups()).unwrap();
    assert_eq!(store.load().unwrap(), backups());
    assert_eq!(fs::read(&copy).unwrap(), bytes);
    private(&copy, b"damaged");
    assert!(store.load().is_err());
}

#[tokio::test]
async fn bounded_backup_frames() {
    let command = CommandV1::Backup(BackupCommand::ListProfiles);
    let request = RequestV1 {
        version: VERSION,
        request_id: RequestId("test".into()),
        idempotency_key: None,
        command,
    };
    assert_eq!(
        decode_request(&serde_json::to_vec(&request).unwrap()).unwrap(),
        request
    );
    let mut req = serde_json::to_value(&request).unwrap();
    req["command"]["backup"] = serde_json::json!({"confirm":{"preview_id":"test","expected_revision":1,"history":false,"access":false,"token":"invalid"}});
    assert_eq!(
        decode_request(&serde_json::to_vec(&req).unwrap()),
        Err(ApiErrorV1::InvalidRequest)
    );
    let mut bytes = vec![];
    assert!(
        write_frame(&mut bytes, &"x".repeat(MAX_FRAME_SIZE))
            .await
            .is_err()
    );
    assert!(bytes.is_empty());
    let detail = Detail {
        source_id: RootId("notes".into()),
        path: RelativePath::Utf8 { path: "a".into() },
        reason: "ignored".into(),
    };
    let entries = vec![detail; 101];
    let page = DetailPage::new(Revision(1), &entries, None).unwrap();
    assert_eq!(page.entries.len(), 100);
    assert!(DetailPage::new(Revision(2), &entries, page.next).is_err());
    let large = vec![
        Detail {
            source_id: RootId("notes".into()),
            path: RelativePath::Utf8 {
                path: "a".repeat(4096)
            },
            reason: "ignored".into()
        };
        100
    ];
    let page = DetailPage::new(Revision(1), &large, None).unwrap();
    assert!(page.entries.len() < 100);
    assert!(serde_json::to_vec(&page).unwrap().len() <= MAX_PAGE_BYTES);
}

#[test]
fn rejects_unpinned_host_or_unreviewed_access() {
    let mut registry = backups();
    registry.bindings.get_mut("dest-home").unwrap().location.url =
        "git@different.test:team/home".into();
    assert!(registry.check().is_err());
    let mut registry = backups();
    registry
        .bindings
        .get_mut("dest-work")
        .unwrap()
        .access
        .reviewed = false;
    assert!(registry.check().is_err());
    let mut registry = backups();
    registry.profiles.get_mut("archive").unwrap().revision = Revision(2);
    assert!(registry.check().is_err());
}

#[test]
fn migration_preserves_exact_private_bytes_on_subsequent_edits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let copy = dir.path().join("registry.json.v2");
    let bytes = serde_json::to_vec_pretty(&legacy()).unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(&path, &bytes).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let store = RegistryStore::new(path);
    store.commit_backups(&legacy(), &backups()).unwrap();
    assert_eq!(
        fs::metadata(&copy).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let mut updated = backups();
    updated.revision += 1;
    updated.sources.get_mut("home").unwrap().source.paused = false;
    store.commit_backups(&backups(), &updated).unwrap();
    assert_eq!(store.load().unwrap(), updated);
    assert_eq!(fs::read(copy).unwrap(), bytes);
}

#[test]
fn capacity_limits_span_sync_and_backup() {
    let mut registry = backups();
    for i in 0..30 {
        let id = format!("notes-{i}");
        let mut extra = registry.sources["home"].clone();
        extra.source.source_id = RootId(id.clone());
        extra.source.path = format!("/{id}");
        extra.ino = i + 3;
        registry.sources.insert(id, extra);
    }
    assert!(matches!(registry.check(), Err(RegistryError::Capacity)));
    let mut registry = backups();
    for i in 0..32 {
        let id = format!("extra-{i}");
        let mut copy = registry.bindings["dest-home"].clone();
        copy.role = Role::Copy;
        copy.binding_id = TargetId(id.clone());
        copy.location.url = format!("git@example.test:team/{id}.git");
        registry.bindings.insert(id, copy);
    }
    assert!(matches!(registry.check(), Err(RegistryError::Capacity)));
}

#[test]
fn old_sources_remain_unresolved_without_inbound_and_grant_review() {
    let mut registry = backups();
    let id = RootId("home".into());
    registry.sources.get_mut("home").unwrap().source.paused = false;
    let input = serde_json::to_vec(&registry).unwrap();
    let reopened = Registry::parse(&input).unwrap();
    let all = reopened.normalized_sources().unwrap();
    let old = &all["home"];
    assert_eq!(old.bindings[0].target_ref, "refs/heads/mesh-device");
    assert_eq!(old.bindings[0].profile.as_ref().unwrap().generation, None);
    assert_eq!(all["repo"].bindings[0].role, None);
    assert!(reopened.sync_targets(&id).is_err());
    assert_eq!(serde_json::to_vec(&reopened).unwrap(), input);
    registry.sources.get_mut("home").unwrap().source.mode = SourceMode::Sync;
    assert!(registry.sync_targets(&id).is_err());
}

#[test]
fn primary_precedes_ordered_copies_and_stale_grants_stop_the_cycle() {
    let mut registry = backups();
    let id = RootId("home".into());
    let source = &mut registry.sources.get_mut("home").unwrap().source;
    source.paused = false;
    source.mode = SourceMode::Sync;
    let profile = registry.profiles.get_mut("archive").unwrap();
    profile.transport = Transport::Isolated {
        grant: Grant {
            generation: 7,
            git: GitIdentity::Ssh {
                key_id: "a".repeat(64),
                host_key: "b".repeat(64),
            },
            api: None,
            create: false,
        },
    };
    for name in ["b", "a"] {
        let mut b = registry.bindings["dest-home"].clone();
        b.binding_id = TargetId(name.into());
        b.role = Role::Copy;
        b.location.url = format!("ssh://git@example.test/team/{name}.git");
        registry.bindings.insert(name.into(), b);
    }
    let reopened = Registry::parse(&serde_json::to_vec(&registry).unwrap()).unwrap();
    assert_eq!(
        reopened.sync_targets(&id).unwrap(),
        ["dest-home", "a", "b"].map(|name| TargetId(name.into()))
    );
    let source = &reopened.normalized_sources().unwrap()["home"];
    assert_eq!(
        source.bindings[1].profile.as_ref().unwrap().generation,
        Some(7)
    );
    let ids = |names: [&str; 3]| names.map(|s| TargetId(s.into())).to_vec();
    for invalid in [
        ids(["dest-home", "b", "b"]),
        ids(["a", "b", "dest-work"]),
        vec![],
    ] {
        assert!(registry.set_sync_order("home", invalid).is_err());
    }
    registry
        .set_sync_order("home", ids(["b", "dest-home", "a"]))
        .unwrap();
    let mut reordered = Registry::parse(&serde_json::to_vec(&registry).unwrap()).unwrap();
    assert_eq!(
        reordered.sync_targets(&id).unwrap(),
        ids(["dest-home", "b", "a"])
    );
    assert_eq!(reordered.bindings, reopened.bindings);
    reordered.sync_order.get_mut("home").unwrap().pop();
    assert!(Registry::parse(&serde_json::to_vec(&reordered).unwrap()).is_err());
    registry.bindings.get_mut("b").unwrap().profile_revision = Revision(5);
    assert!(registry.sync_targets(&id).is_err());
}

#[test]
fn active_v1_claim_blocks_only_the_same_remote_ref_and_preserves_a_paused_import() {
    use meshed_daemon::ownership::{Ownership, identify};
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().canonicalize().unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    for path in ["runtime", "logs", "state", "notes", "active"] {
        fs::create_dir(dir.join(path)).unwrap();
    }
    fs::set_permissions(dir.join("state"), fs::Permissions::from_mode(0o700)).unwrap();
    let owner = Ownership::new(
        dir.join("state"),
        dir.join("registry"),
        dir.join("runtime"),
        dir.join("logs"),
        Some(dir.join("v1.json")),
    )
    .unwrap();
    let lock = meshed_core::acquire_lock(&owner.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let mut before = legacy();
    let imported = before.repositories.get_mut("repo").unwrap();
    imported.source = dir.join("active").to_string_lossy().to_string();
    imported.paused = true;
    fs::write(&owner.registry, serde_json::to_vec(&before).unwrap()).unwrap();
    fs::set_permissions(&owner.registry, fs::Permissions::from_mode(0o600)).unwrap();
    let mut after = backups();
    after.repositories = before.repositories.clone();
    after.v2_sha256 = before.upgrade_v2().unwrap().v2_sha256;
    let claim = identify("home", &dir.join("notes")).unwrap();
    let record = after.sources.get_mut("home").unwrap();
    record.source.path = claim.root.to_string_lossy().to_string();
    record.dev = claim.dev;
    record.ino = claim.ino;
    RegistryStore::new(owner.registry.clone())
        .commit_backups(&before, &after)
        .unwrap();
    owner
        .publish(&lock, after.revision, after.source_claims())
        .unwrap();
    let configure = |branch: &str| {
        fs::write(dir.join("v1.json"),serde_json::to_vec(&serde_json::json!({
        "version":1,"repos":[{"id":"repo","path":dir.join("active"),"branch":branch,"commitMessage":"chore: sync",
        "remotes":[{"name":"origin","url":"https://example.test/team/home"},{"name":"mirror","url":"https://example.test/team/legacy"}]}]
    })).unwrap()).unwrap()
    };
    configure("main");
    let worker = owner.admit(&lock, &claim).unwrap();
    configure("mesh-device");
    assert!(worker.recheck().is_err());
    drop(worker);
    assert!(owner.admit(&lock, &claim).is_err());
}

#[test]
fn legacy_enterprise_limits_preserve_unrelated_source_on_registry_load() {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().canonicalize().unwrap().join("registry.json");
    meshed_daemon::backup::write_record(&path, &legacy()).unwrap();
    let store = RegistryStore::new(path.clone());
    store.commit_backups(&legacy(), &backups()).unwrap();
    for (transport, url) in [
        (
            Transport::GithubCli,
            "https://team-one.ghe.com/team/work.git",
        ),
        (
            Transport::Ssh {
                agent: "/control/agent.sock".into(),
            },
            "git@team-one.ghe.com:team/work.git",
        ),
    ] {
        let mut reg = backups();
        let mut enterprise = reg.profiles["archive"].clone();
        enterprise.profile_id = ProfileId("enterprise".into());
        enterprise.account = Account::Github {
            user_id: 39,
            owner_id: 21,
            login: "alex".into(),
            context: None,
        };
        enterprise.host = "team-one.ghe.com".into();
        enterprise.transport = transport;
        enterprise.byte_limit = GITHUB_FILE_LIMIT + 1;
        let work = reg.bindings.get_mut("dest-work").unwrap();
        work.profile_id = enterprise.profile_id.clone();
        work.location.url = url.into();
        reg.profiles.insert("enterprise".into(), enterprise.clone());
        reg.sources.get_mut("home").unwrap().source.paused = false;
        fs::write(&path, serde_json::to_vec(&reg).unwrap()).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded, reg);
        assert_eq!(
            loaded.profiles["enterprise"].effective_byte_limit(),
            GITHUB_FILE_LIMIT + 1
        );
        assert!(!loaded.sources["home"].source.paused);

        enterprise.transport = Transport::Isolated {
            grant: Grant {
                generation: 1,
                git: GitIdentity::GithubHttps,
                create: false,
                api: Some(GithubAuthority::Container {
                    account_id: 39,
                    session_id: "a".repeat(64),
                }),
            },
        };
        assert!(meshed_daemon::provider::validate_profile(&enterprise).is_err());
        enterprise.byte_limit = GITHUB_FILE_LIMIT;
        assert!(meshed_daemon::provider::validate_profile(&enterprise).is_err());
        let Transport::Isolated { grant } = &mut enterprise.transport else {
            unreachable!()
        };
        grant.api = Some(GithubAuthority::App {
            app_id: 1,
            installation_id: 39,
            signer_id: "a".repeat(64),
        });
        meshed_daemon::provider::validate_profile(&enterprise).unwrap();
        enterprise.byte_limit += 1;
        assert!(meshed_daemon::provider::validate_profile(&enterprise).is_err());
    }
}
