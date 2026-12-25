//! folder-backup/14–15
#[path = "fixtures/backup.rs"]
mod fixture;
use fixture::Fixture;
use meshed_daemon::{
    ownership::Ownership,
    recovery_export::{checked_output, recover, standalone},
};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt};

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
    let report = standalone([path.into_os_string()].into_iter())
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
    let result = standalone(
        [
            path.clone().into_os_string(),
            "--location".into(),
            location.into(),
            "--extract".into(),
            output.clone().into_os_string(),
        ]
        .into_iter(),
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
    let args: Vec<std::ffi::OsString> = vec![
        "--branch".into(),
        "refs/heads/mesh-device".into(),
        "--location".into(),
        location.into(),
        "--extract".into(),
        output.clone().into_os_string(),
    ];
    assert!(standalone(args.clone().into_iter()).await.is_err());
    assert!(!output.exists());
    let restored = standalone(args.into_iter().chain(["--allow-unknown".into()]))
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
