//! folder-backup/14–15
#[path = "fixtures/backup.rs"]
mod fixture;
use fixture::Fixture;
use meshed_daemon::{
    ownership::Ownership,
    recovery_export::{checked_output, standalone_in},
};
use serde_json::{Value, json};
use std::{ffi::OsString, fs, os::unix::fs::PermissionsExt, path::Path};

async fn recover(
    path: &Path,
    location: Option<&str>,
    output: Option<&Path>,
    allow_unknown: bool,
) -> Result<Value, meshed_protocol::backup::BackupError> {
    let mut args = vec![path.as_os_str().to_owned()];
    if let Some(output) = output {
        args.extend([
            "--no-local-writer".into(),
            "--extract".into(),
            output.as_os_str().to_owned(),
        ]);
    }
    if let Some(location) = location {
        args.extend(["--location".into(), location.into()]);
    }
    if allow_unknown {
        args.push("--allow-unknown".into());
    }
    standalone_in(args.into_iter(), path.parent().unwrap()).await
}

#[test]
fn nonempty_output() {
    let f = Fixture::new();
    let reg = f.service.registry().unwrap();
    let dir = f.path("existing");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("work"), "preserve").unwrap();
    assert!(checked_output(&f.service.owner, &reg, &dir).is_err());
    assert!(checked_output(&f.service.owner, &reg, &f.path("state/restore")).is_err());
    assert!(checked_output(&f.service.owner, &reg, &f.path("new")).is_ok());
    assert_eq!(fs::read(dir.join("work")).unwrap(), b"preserve");
}

#[test]
fn export_and_extraction_respect_legacy_roots_and_configuration_errors() {
    let f = Fixture::new();
    let reg = f.service.registry().unwrap();
    let owner = Ownership::new(
        f.path("state"),
        f.path("registry.json"),
        f.path("runtime"),
        f.path("logs"),
        Some(f.path("sync.json")),
    )
    .unwrap();
    let config = json!({"version":1,"repos":[{"id":"work","path":f.path("a/Notes"),"branch":"main","commitMessage":"chore: sync","remotes":[{"name":"origin","url":"https://example.test/a"},{"name":"mirror","url":"https://example.test/b"}]}]});
    fs::write(f.path("sync.json"), serde_json::to_vec(&config).unwrap()).unwrap();
    assert_eq!(
        checked_output(&owner, &reg, &f.path("a/Notes/backup")),
        Err(meshed_protocol::backup::BackupError::UnsafePath)
    );
    assert!(checked_output(&owner, &reg, &f.path("outside")).is_ok());
    let mut local = config;
    for (index, name) in ["origin", "mirror"].iter().enumerate() {
        let path = f.path(name);
        fs::create_dir(&path).unwrap();
        local["repos"][0]["remotes"][index]["url"] = json!(path);
    }
    fs::write(f.path("sync.json"), serde_json::to_vec(&local).unwrap()).unwrap();
    for name in ["origin", "mirror"] {
        let output = f.path(name).join("recovered");
        assert_eq!(
            checked_output(&owner, &reg, &output),
            Err(meshed_protocol::backup::BackupError::UnsafePath)
        );
        assert!(!output.exists());
    }
    assert!(checked_output(&owner, &reg, &f.path("outside")).is_ok());
    fs::rename(f.path("mirror"), f.path("offline")).unwrap();
    assert!(checked_output(&owner, &reg, &f.path("outside")).is_ok());
    assert!(checked_output(&owner, &reg, &f.path("mirror")).is_err());
    std::os::unix::fs::symlink(f.path("offline"), f.path("mirror")).unwrap();
    assert!(checked_output(&owner, &reg, &f.path("offline/recovered")).is_err());
    fs::rename(f.path("offline"), f.path("detached")).unwrap();
    assert!(checked_output(&owner, &reg, &f.path("outside")).is_err());
    fs::write(f.path("sync.json"), "{}").unwrap();
    assert!(checked_output(&owner, &reg, &f.path("outside")).is_err());
}

fn recovery_fixture(f: &Fixture) -> Value {
    use meshed_protocol::backup::Role;
    let destination = f.destination("remote", Role::Primary);
    let remote = f.path("storage/remote");
    let profile = f.service.registry().unwrap().profiles["disk"].clone();
    let repo = f.path("a/Notes");
    fixture::git(&repo, &["init", "-b", "main"]);
    fs::write(repo.join("run"), b"hello\0world").unwrap();
    fs::set_permissions(repo.join("run"), fs::Permissions::from_mode(0o700)).unwrap();
    fixture::git(&repo, &["add", "--", "run"]);
    fixture::git(
        &repo,
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.test",
            "commit",
            "-m",
            "fixture",
        ],
    );
    let commit = fixture::git(&repo, &["rev-parse", "HEAD"]);
    let tree = fixture::git(&repo, &["rev-parse", "HEAD^{tree}"]);
    fixture::git(
        &repo,
        &[
            "push",
            remote.to_str().unwrap(),
            "HEAD:refs/heads/mesh-device",
        ],
    );
    json!({"format":1,"label":"Notes","profile":profile,
        "binding":{"binding_id":"archive","source_id":"notes","profile_id":"disk","profile_revision":1,"revision":1,"role":"primary","location":destination.location,"owner":profile.owner,
        "access":{"private":true,"reviewed":true,"readers":[],"incomplete":true},"remote_id":null,"device_ref":"refs/heads/mesh-device"},
        "version":{"commit":commit,"tree":tree,"time":1}})
}

#[tokio::test]
async fn record_mismatch() {
    let f = Fixture::new();
    let valid = recovery_fixture(&f);
    let path = f.path("record");
    for (field, invalid) in [
        ("/binding/profile_revision", json!(2)),
        ("/binding/device_ref", json!("refs/heads/mesh/someone-else")),
        ("/binding/revision", json!(0)),
        ("/version/tree", json!("malformed")),
        ("/binding/access/reviewed", json!(false)),
        ("/binding/remote_id", json!(0)),
        ("/label", json!("bad\nlabel")),
    ] {
        let mut record = valid.clone();
        *record.pointer_mut(field).unwrap() = invalid;
        meshed_daemon::backup::write_record(&path, &record).unwrap();
        assert!(
            recover(&path, None, None, false).await.is_err(),
            "accepted {field}"
        );
    }
}

#[tokio::test]
async fn generic_subgroups_survive_recovery_record_inspection() {
    use meshed_daemon::recovery_export::{RecoveryRecord, export};
    use meshed_protocol::backup::{Account, Transport};
    let f = Fixture::new();
    let mut record: RecoveryRecord = serde_json::from_value(recovery_fixture(&f)).unwrap();
    record.profile.owner = "team".into();
    record.binding.owner = "team".into();
    record.profile.host = "example.test".into();
    record.profile.transport = Transport::Https;
    let url = "https://example.test/team/subgroup/notes.git";
    record.binding.location.url = url.into();
    let path = f.path("record");
    export(&record, &path).unwrap();
    let report = recover(&path, None, None, false).await.unwrap();
    assert_eq!(report["location"]["url"], url);
    assert_eq!(report["owner"], "team");
    record.profile.transport = Transport::Ssh {
        agent: "/fixture/agent".into(),
    };
    record.profile.account = Account::Generic {
        name: "backup".into(),
    };
    record.profile.host = "example.test:2222".into();
    let root = "ssh://backup@example.test:2222/srv/repos/notes.git";
    record.binding.location.url = root.into();
    let path = f.path("ssh-record");
    export(&record, &path).unwrap();
    let report = standalone_in([path.into_os_string()].into_iter(), f.dir.path())
        .await
        .unwrap();
    assert_eq!(report["location"]["url"], root);
    assert_eq!(report["owner"], "team");
}

#[tokio::test]
async fn lost_registry() {
    let f = Fixture::new();
    let record = recovery_fixture(&f);
    let path = f.path("record");
    let r: meshed_daemon::recovery_export::RecoveryRecord =
        serde_json::from_value(record.clone()).unwrap();
    meshed_daemon::recovery_export::export(&r, &path).unwrap();
    assert!(meshed_daemon::recovery_export::export(&r, &path).is_err());
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    fs::rename(f.path("registry.json"), f.path("lost-registry")).unwrap();
    fs::rename(f.path("state"), f.path("lost-state")).unwrap();
    let location = record["binding"]["location"]["url"].as_str().unwrap();
    let output = f.path("restored");
    std::os::unix::fs::symlink(f.path("a/Notes"), f.path("alias")).unwrap();
    assert!(meshed_daemon::recovery_export::export(&r, &f.path("alias/record")).is_err());
    assert!(
        recover(&path, Some(location), Some(&f.path("alias/out")), false)
            .await
            .is_err()
    );
    assert!(
        recover(
            &path,
            Some(location),
            Some(&f.path("storage/remote/out")),
            false
        )
        .await
        .is_err()
    );
    // An unrecorded later version at the same location must not be extracted.
    let repo = f.path("a/Notes");
    fs::write(repo.join("run"), b"later").unwrap();
    fixture::git(
        &repo,
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.test",
            "commit",
            "-am",
            "later",
        ],
    );
    fixture::git(&repo, &["push", location, "HEAD:refs/heads/mesh-device"]);
    let result = standalone_in(
        [
            path.clone().into_os_string(),
            "--no-local-writer".into(),
            "--location".into(),
            location.into(),
            "--extract".into(),
            output.clone().into_os_string(),
        ]
        .into_iter(),
        f.dir.path(),
    )
    .await
    .unwrap();
    assert_eq!(result["version"]["commit"], record["version"]["commit"]);
    assert_eq!(fs::read(output.join("run")).unwrap(), b"hello\0world");
    assert_ne!(
        fs::metadata(output.join("run"))
            .unwrap()
            .permissions()
            .mode()
            & 0o100,
        0
    );
    assert!(!output.join(".git").exists());
    assert!(!f.path("registry.json").exists());
    assert!(!f.path("state").exists());
    assert_eq!(fs::read_dir(f.path("runtime")).unwrap().count(), 0);
    assert!(
        recover(&path, Some(location), Some(&output), false)
            .await
            .is_err()
    );
    let mut bad = record.clone();
    bad["version"]["tree"] = bad["version"]["commit"].clone();
    meshed_daemon::backup::write_record(&path, &bad).unwrap();
    let missing = f.path("should-not-exist");
    assert!(
        recover(&path, Some(location), Some(&missing), true)
            .await
            .is_err()
    );
    assert!(!missing.exists());
}

#[tokio::test]
async fn unknown_provenance_requires_explicit_location_and_confirmation() {
    let f = Fixture::new();
    let mut record = recovery_fixture(&f);
    record["version"] = Value::Null;
    let path = f.path("record");
    meshed_daemon::backup::write_record(&path, &record).unwrap();
    let location = record["binding"]["location"]["url"].as_str().unwrap();
    let output = f.path("restored");
    assert_eq!(
        recover(&path, None, None, false).await.unwrap()["provenance"],
        "unknown"
    );
    assert!(
        recover(&path, Some(location), Some(&output), false)
            .await
            .is_err()
    );
    assert!(
        recover(&path, Some("elsewhere"), Some(&output), true)
            .await
            .is_err()
    );
    let args: Vec<OsString> = vec![
        "--branch".into(),
        "refs/heads/mesh-device".into(),
        "--no-local-writer".into(),
        "--location".into(),
        location.into(),
        "--extract".into(),
        output.clone().into_os_string(),
    ];
    assert!(
        standalone_in(args.clone().into_iter(), f.dir.path())
            .await
            .is_err()
    );
    assert!(!output.exists());
    let restored = standalone_in(
        args.into_iter().chain(["--allow-unknown".into()]),
        f.dir.path(),
    )
    .await
    .unwrap();
    assert_eq!(restored["provenance"], "unknown");
    assert_eq!(fs::read(output.join("run")).unwrap(), b"hello\0world");
}

#[tokio::test]
async fn paused_source_and_storage_are_not_output_directories() {
    let f = Fixture::new();
    let preview = f.service.preview(&f.ctx, f.add("a")).await.unwrap();
    let mut reg = f.service.registry().unwrap();
    let mut source = preview.sources[0].clone();
    source.paused = true;
    let claim =
        meshed_daemon::ownership::identify(&source.source_id.0, &f.path("a/Notes")).unwrap();
    reg.sources.insert(
        source.source_id.0.clone(),
        meshed_daemon::backup::SourceRecord {
            source,
            dev: claim.dev,
            ino: claim.ino,
            common_dir: None,
        },
    );
    let binding = preview.bindings[0].clone();
    reg.bindings.insert(binding.binding_id.0.clone(), binding);
    for path in [
        "a/Notes/backup",
        "storage/a/backup",
        "state/export",
        "runtime/export",
        "logs/export",
    ] {
        assert!(
            checked_output(&f.service.owner, &reg, &f.path(path)).is_err(),
            "{path}"
        );
    }
}

#[tokio::test]
async fn standalone_checks_all_writers_and_requires_an_explicit_device_choice() {
    use meshed_daemon::{
        activation::BindingPermits, provision::pin_local, registry::RegistryStore,
    };
    use meshed_protocol::backup::BackupError;
    use std::os::unix::fs::MetadataExt;
    let f = Fixture::new();
    let preview = f.service.preview(&f.ctx, f.add("b")).await.unwrap();
    let record = recovery_fixture(&f);
    meshed_daemon::backup::write_record(&f.path("record"), &record).unwrap();
    let extract = |dst: &str, extra: Vec<OsString>| {
        let args = [
            f.path("record").into_os_string(),
            "--location".into(),
            record["binding"]["location"]["url"]
                .as_str()
                .unwrap()
                .into(),
            "--extract".into(),
            f.path(dst).into_os_string(),
        ];
        standalone_in(args.into_iter().chain(extra), f.dir.path())
    };
    let state = |path: &Path| {
        vec![
            OsString::from("--writer-state"),
            path.as_os_str().to_owned(),
        ]
    };
    let args = state(&f.path("state"));
    assert!(extract("omitted", vec![]).await.is_err());
    assert!(extract("missing", args.clone()).await.is_err());
    assert!(
        extract(
            "both",
            [args.clone(), vec!["--no-local-writer".into()]].concat()
        )
        .await
        .is_err()
    );
    let owner = &f.service.owner;
    let store = RegistryStore::new(owner.registry.clone());
    let source = preview.sources[0].clone();
    let claim =
        meshed_daemon::ownership::identify(&source.source_id.0, &f.path("b/Notes")).unwrap();
    let binding = preview.bindings[0].clone();
    let before = store.load().unwrap();
    let mut reg = before.clone();
    reg.revision += 1;
    reg.sources.insert(
        source.source_id.0.clone(),
        meshed_daemon::backup::SourceRecord {
            source,
            dev: claim.dev,
            ino: claim.ino,
            common_dir: None,
        },
    );
    reg.bindings.insert(binding.binding_id.0.clone(), binding);
    let runner = meshed_core::acquire_lock(&f.path("state/runner.lock"))
        .unwrap()
        .unwrap();
    store.commit_backups(&before, &reg).unwrap();
    owner
        .publish(&runner, reg.revision, reg.source_claims())
        .unwrap();
    assert!(extract("locked", args.clone()).await.is_err());
    let binding = &preview.bindings[0];
    let permit = BindingPermits::default()
        .try_acquire(&binding.binding_id)
        .unwrap()
        .unwrap();
    let target = fs::metadata(f.path("storage/b")).unwrap();
    pin_local(&owner.state, binding, (target.dev(), target.ino()), &permit).unwrap();
    drop(permit);
    drop(runner);
    for path in [
        "b/Notes/nested",
        "storage/b/export",
        "runtime/export",
        "logs/export",
        "state/export",
    ] {
        assert_eq!(
            extract(path, args.clone()).await,
            Err(BackupError::UnsafePath),
            "{path}"
        );
        assert!(!f.path(path).exists());
    }
    let before = reg.clone();
    reg.revision += 1;
    reg.sources.values_mut().next().unwrap().source.paused = true;
    let runner = meshed_core::acquire_lock(&f.path("state/runner.lock"))
        .unwrap()
        .unwrap();
    store.commit_backups(&before, &reg).unwrap();
    owner
        .publish(&runner, reg.revision, reg.source_claims())
        .unwrap();
    drop(runner);
    assert_eq!(
        extract("b/Notes/paused", args.clone()).await,
        Err(BackupError::UnsafePath)
    );
    std::os::unix::fs::symlink(f.path("state"), f.path("alias")).unwrap();
    assert!(
        extract("alias-output", state(&f.path("alias")))
            .await
            .is_err()
    );
    assert!(
        extract("state/fresh", vec!["--no-local-writer".into()])
            .await
            .is_err()
    );
    let another = Fixture::new();
    let runner = meshed_core::acquire_lock(&another.path("state/runner.lock"))
        .unwrap()
        .unwrap();
    another.service.owner.publish(&runner, 1, vec![]).unwrap();
    drop(runner);
    let both = [state(&another.path("state")), args.clone()].concat();
    assert_eq!(
        extract("b/Notes/second", both.clone()).await,
        Err(BackupError::UnsafePath)
    );
    let registry_bytes = fs::read(&owner.registry).unwrap();
    fs::rename(f.path("storage/b"), f.path("moved.git")).unwrap();
    fs::create_dir(f.path("storage/b")).unwrap();
    assert_eq!(
        extract("moved.git/objects/export", args.clone()).await,
        Err(BackupError::UnsafePath)
    );
    assert!(!f.path("moved.git/objects/export").exists());
    extract("safe", both).await.unwrap();
    assert_eq!(fs::read(f.path("safe/run")).unwrap(), b"hello\0world");
    assert_eq!(fs::read(&owner.registry).unwrap(), registry_bytes);
    fs::rename(f.path("b/Notes"), f.path("renamed")).unwrap();
    assert_eq!(
        extract("renamed/output", args.clone()).await,
        Err(BackupError::UnsafePath)
    );
    fs::create_dir_all(f.path(".config/repo-sync")).unwrap();
    let config = f.path(".config/repo-sync/repos.json");
    fs::write(&config, b"{}").unwrap();
    assert_eq!(
        extract("legacy", args.clone()).await,
        Err(BackupError::UnsafePath)
    );
    fs::remove_file(config).unwrap();
    let pin = f.path(&format!("state/provision-{}.json", binding.binding_id.0));
    fs::rename(&pin, f.path("missing-pin")).unwrap();
    assert_eq!(
        extract("unverified", args.clone()).await,
        Err(BackupError::UnsafePath)
    );
    fs::rename(f.path("missing-pin"), pin).unwrap();
    fs::write(f.path("state/backup-claims.required"), b"{}").unwrap();
    assert!(extract("damaged", args).await.is_err());
    fs::create_dir_all(f.path(".local/state/repo-sync")).unwrap();
    fs::write(
        f.path(".local/state/repo-sync/backup-claims.required"),
        b"{}",
    )
    .unwrap();
    assert!(
        extract("fresh", vec!["--no-local-writer".into()])
            .await
            .is_err()
    );
}

#[tokio::test]
async fn standalone_deadline_during_extraction_releases_every_runner_without_publication() {
    use meshed_protocol::backup::BackupError;
    use std::{future::poll_fn, task::Poll, time::Duration};
    let f = Fixture::new();
    let another = Fixture::new();
    let record = recovery_fixture(&f);
    meshed_daemon::backup::write_record(&f.path("record"), &record).unwrap();
    let mut args = vec![
        f.path("record").into_os_string(),
        "--location".into(),
        record["binding"]["location"]["url"]
            .as_str()
            .unwrap()
            .into(),
        "--extract".into(),
        f.path("output").into_os_string(),
    ];
    let locks = [&f, &another].map(|fixture| {
        let path = fixture.path("state/runner.lock");
        let runner = meshed_core::acquire_lock(&path).unwrap().unwrap();
        fixture.service.owner.publish(&runner, 1, vec![]).unwrap();
        args.extend([
            "--writer-state".into(),
            fixture.path("state").into_os_string(),
        ]);
        path
    });
    let mut work = std::pin::pin!(standalone_in(args.into_iter(), f.dir.path()));
    // Stop polling at the first asynchronous blob read inside the private
    // stage. Advance the clock before the next poll so cancellation wins.
    poll_fn(|cx| {
        if let Poll::Ready(result) = work.as_mut().poll(cx) {
            panic!("extraction finished before reaching the stage: {result:?}");
        }
        if locks.iter().all(|lock| lock.exists()) {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
    assert!(fs::read_dir(f.dir.path()).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .as_encoded_bytes()
            .starts_with(b".mesh-restore-")
    }));
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(301)).await;
    assert_eq!(work.await, Err(BackupError::Unavailable));
    assert!(!f.path("output").exists());
    for lock in locks {
        assert!(meshed_core::acquire_lock(&lock).unwrap().is_some());
    }
}

#[tokio::test]
async fn recordless_recovery_requires_its_own_grant_and_private_signer() {
    use meshed_protocol::backup::BackupError;
    let f = Fixture::new();
    let output = f.path("never-extracted");
    let file = f.path("grant.json");
    fs::write(&file,serde_json::to_vec(&json!({"generation":2,"git":{"ssh":{"key_id":"a".repeat(64),"host_key":"b".repeat(64)}},"create":false})).unwrap()).unwrap();
    let mut args: Vec<OsString> = vec![
        "--branch".into(),
        "refs/heads/main".into(),
        "--account".into(),
        "backup".into(),
        "--location".into(),
        "backup@archive.example:notes.git".into(),
        "--allow-unknown".into(),
        "--extract".into(),
        output.as_os_str().to_owned(),
        "--no-local-writer".into(),
    ];
    assert_eq!(
        standalone_in(args.clone().into_iter(), &f.path("a")).await,
        Err(BackupError::SignInRequired)
    );
    args.extend([
        "--grant-file".into(),
        file.into_os_string(),
        "--profile".into(),
        "archive".into(),
        "--identity-root".into(),
        f.path("state").into_os_string(),
    ]);
    assert_eq!(
        standalone_in(args.clone().into_iter(), &f.path("a")).await,
        Err(BackupError::SignInRequired)
    );
    args.extend(["--ssh-agent".into(), "/fixture/agent".into()]);
    assert_eq!(
        standalone_in(args.into_iter(), &f.path("a")).await,
        Err(BackupError::Invalid)
    );
    assert!(!output.exists());
}
