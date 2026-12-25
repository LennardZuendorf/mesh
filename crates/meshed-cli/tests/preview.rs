mod peer;
#[path = "../src/preview.rs"]
mod preview;

use meshed_protocol::{CommandResultV1, CommandV1, MAX_FRAME_SIZE, RepoId, Revision};
use peer::Peer;
use preview::{destinations, enrollment, human, project};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

const ID: &str = "0123456789abcdef0123456789abcdef";

fn config() -> Value {
    json!({"version":1,"commandTimeoutSeconds":75,"sshAuthSock":"/tmp/agent",
        "repos":[{"id":"notes","path":"/tmp/notes","branch":"main",
            "commitMessage":"chore: save",
            "groups":[{"path":"journal","commitMessage":"chore: save journal"}],
            "remotes":[{"name":"mirror","url":"ssh://git@example.org/notes"},
                {"name":"origin","url":"https://example.net/notes"}]}]})
}

fn targets() -> Value {
    json!([
        {"id":"a","url":"ssh://git@example.org/a","enabled":false,
          "target_ref":"refs/heads/main","checkpoint_namespace":"refs/meshed/a"},
        {"id":"b","url":"git@example.org:b","enabled":true,
          "target_ref":"refs/heads/work","checkpoint_namespace":"refs/meshed/b"}])
}
fn file(dir: &tempfile::TempDir, value: &Value) -> PathBuf {
    let path = dir.path().join("input");
    fs::write(&path, value.to_string()).unwrap();
    path
}

#[test]
fn validates_the_whole_config_but_only_sends_the_selected_entry() {
    let dir = tempfile::tempdir().unwrap();
    let mut document = config();
    let mut other = document["repos"][0].clone();
    other["id"] = json!("elsewhere");
    other["path"] = json!("/tmp/unrelated");
    other["remotes"][0]["url"] = json!("ssh://user:DO_NOT_LEAK@example.org/elsewhere");
    document["repos"].as_array_mut().unwrap().insert(0, other);
    let path = file(&dir, &document);
    let command = enrollment("notes", &path).unwrap();
    assert_eq!(
        command,
        CommandV1::PreviewEnrollment {
            config: json!({"id":"notes","config":config()})
        }
    );
    assert!(enrollment("absent", &path).is_err());
    document["repos"][0]["commitMessage"] = json!("invalid");
    assert!(enrollment("notes", &file(&dir, &document)).is_err());
}

#[test]
fn rejects_both_unsafe_derived_urls_and_malformed_refs() {
    let dir = tempfile::tempdir().unwrap();
    for index in 0..2 {
        for url in [
            "ssh://user:DO_NOT_LEAK@host/repo",
            "https://host/repo?DO_NOT_LEAK",
            "https://DO_NOT_LEAK@host/repo",
            "ssh://host/repo#DO_NOT_LEAK",
            "/tmp/\u{1b}bad",
        ] {
            let mut document = config();
            document["repos"][0]["remotes"][index]["url"] = json!(url);
            let error = enrollment("notes", &file(&dir, &document)).unwrap_err();
            assert!(!error.contains("DO_NOT_LEAK"));
        }
    }
    let mut document = config();
    document["repos"][0]["branch"] = json!("main..work");
    assert!(enrollment("notes", &file(&dir, &document)).is_err());
}

#[test]
fn rejects_empty_or_duplicate_keys_and_large_or_indirect_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input");
    for bad in [
        "".into(),
        config()
            .to_string()
            .replace("\"version\":1", "\"version\":2,\"version\":1"),
        config().to_string().replace(
            "\"name\":\"mirror\"",
            "\"name\":\"first\",\"name\":\"mirror\"",
        ),
        config()
            .to_string()
            .replace("\"branch\"", "\"\":null,\"branch\""),
        format!("{}{}", config(), " ".repeat(1 << 20)),
    ] {
        fs::write(&path, bad).unwrap();
        assert!(enrollment("notes", &path).is_err());
    }
    fs::write(
        &path,
        targets()
            .to_string()
            .replace("\"enabled\":false", "\"enabled\":true,\"enabled\":false"),
    )
    .unwrap();
    assert!(destinations("notes", 7, &path).is_err());
    fs::write(
        &path,
        format!("{}{}", targets(), " ".repeat(MAX_FRAME_SIZE)),
    )
    .unwrap();
    assert!(destinations("notes", 7, &path).is_err());
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(file(&dir, &config()), &link).unwrap();
    assert!(
        !enrollment("notes", &link)
            .unwrap_err()
            .starts_with("Cannot read ")
    );
    assert!(
        enrollment("notes", &dir.path().join("missing"))
            .unwrap_err()
            .starts_with("Cannot read ")
    );
}

#[test]
fn enrollment_checks_raw_and_reserialized_limits_and_source_safety() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input");
    let mut exact = config().to_string().into_bytes();
    exact.resize(1 << 20, b' ');
    fs::write(&path, exact).unwrap();
    enrollment("notes", &path).unwrap();

    // 1e1 is three bytes but serializes as 10.0. The daemon checks the new length.
    let mut document = config();
    document["commandTimeoutSeconds"] = json!(10.0);
    let compact = document.to_string().replace("10.0", "1e1");
    let expanded = compact.replace(
        "/tmp/notes",
        &format!("/tmp/notes{}", "x".repeat((1 << 20) - compact.len())),
    );
    assert_eq!(expanded.len(), 1 << 20);
    fs::write(&path, expanded).unwrap();
    assert!(
        enrollment("notes", &path)
            .unwrap_err()
            .contains("exceeds 1 MiB")
    );
    document["repos"][0]["path"] = json!("/tmp/control\u{1b}");
    assert!(enrollment("notes", &file(&dir, &document)).is_err());
}

#[test]
fn validates_all_targets_before_replacement_including_disabled_entries() {
    let dir = tempfile::tempdir().unwrap();
    let original = targets();
    assert_eq!(
        destinations("notes", 7, &file(&dir, &original)).unwrap(),
        CommandV1::PreviewTargets {
            repo_id: RepoId("notes".into()),
            expected_revision: Revision(7),
            targets: original.clone()
        }
    );
    let mut many: Vec<Value> = (0..32)
        .map(|i| {
            let mut t = original[1].clone();
            t["id"] = json!(format!("item{i}"));
            t
        })
        .collect();
    destinations("notes", 7, &file(&dir, &json!(many))).unwrap();
    many.push(original[0].clone());
    for bad in [
        json!([]),
        json!([original[0]]),
        json!([original[1], original[1]]),
        json!(many),
        json!({"targets":original}),
        json!([null]),
        json!([[
            "one",
            "/tmp/target",
            true,
            "refs/heads/main",
            "refs/meshed/checkpoints"
        ]]),
    ] {
        assert!(destinations("notes", 7, &file(&dir, &bad)).is_err());
    }
    for (field, bad) in [
        ("id", json!("")),
        ("enabled", json!(0)),
        ("url", json!("https://example.com/x?auth")),
        ("url", json!("ssh://user:pass@host/r")),
        ("checkpoint_namespace", json!("bad")),
        ("target_ref", json!("refs/tags/main")),
        ("ref", json!("refs/heads/test")),
        ("unknown", json!(true)),
    ] {
        let mut invalid = original.clone();
        invalid[0][field] = bad;
        assert!(
            destinations("notes", 7, &file(&dir, &invalid)).is_err(),
            "{field}"
        );
    }
}

fn reply(targets: Value) -> Value {
    json!({"preview_id":ID,"revision":u64::MAX,"write_capability_verified":false,
        "details":{"repository_id":"notes","targets":targets,"effects":["replace_targets"],"extra":"DO_NOT_LEAK"}})
}
#[test]
fn replacement_is_ordered_scoped_and_unverified() {
    let dir = tempfile::tempdir().unwrap();
    let command = destinations("notes", u64::MAX, &file(&dir, &targets())).unwrap();
    let value =
        reply(serde_json::from_str(&targets().to_string().replace("target_ref", "ref")).unwrap());
    let data = project(&command, CommandResultV1::Targets(value.clone())).unwrap();
    assert_eq!(data["revision"], u64::MAX.to_string());
    assert_eq!(data["targets"][0]["enabled"], false);
    assert_eq!(data["targets"][1]["ref"], "refs/heads/work");
    assert_eq!(data["targets"][0]["endpoint"], "ssh://example.org/a");
    assert_eq!(data["write_capability_verified"], false);
    let text = human(&data);
    for expected in [
        ID,
        "replace",
        "disabled",
        "enabled",
        "refs/heads/work",
        "unverified",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    assert!(!data.to_string().contains("DO_NOT_LEAK"));
    assert!(!data.to_string().contains("git@"));
    assert!(project(&command, CommandResultV1::Enrollment(value.clone())).is_err());
    for (field, bad) in [
        ("/preview_id", json!("\u{1b}")),
        ("/revision", json!(2)),
        ("/details/repository_id", json!("other")),
        ("/write_capability_verified", json!(true)),
        ("/details/targets/0/url", json!("https://host/changed")),
        ("/details/targets/0/enabled", json!(true)),
        ("/details/effects", json!(["apply"])),
        ("/details/targets", json!([])),
    ] {
        let mut mismatch = value.clone();
        *mismatch.pointer_mut(field).unwrap() = bad;
        assert!(
            project(&command, CommandResultV1::Targets(mismatch)).is_err(),
            "{field}"
        );
    }
}

#[test]
fn enrollment_lists_only_safe_observations_and_the_validated_input_summary() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().canonicalize().unwrap();
    let mut document = config();
    let link = dir.path().join("selected");
    std::os::unix::fs::symlink(&source, &link).unwrap();
    document["repos"][0]["path"] = json!(link);
    let command = enrollment("notes", &file(&dir, &document)).unwrap();
    let value = enrollment_reply(&source);
    let data = project(&command, CommandResultV1::Enrollment(value.clone())).unwrap();
    assert_eq!(data["input_branch"], "main");
    assert_eq!(data["input_groups"], json!(["journal"]));
    assert_eq!(data["paused"], true);
    assert_eq!(data["automatic_rollback_available"], false);
    assert_eq!(data["source"], json!(source));
    let text = human(&data);
    for expected in [
        "paused",
        "rollback",
        "journal",
        "main",
        "observation",
        source.to_str().unwrap(),
        &"a".repeat(40),
    ] {
        assert!(text.contains(expected), "{text}");
    }
    for secret in ["DO_NOT_LEAK", "/tmp/agent", "chore:"] {
        assert!(!data.to_string().contains(secret));
        assert!(!text.contains(secret));
    }
    for (field, bad) in [
        ("/details/source", json!("/tmp/\u{1b}")),
        ("/details/source", json!("/tmp/unrelated")),
        ("/details/advertised/0/sha", json!("fake")),
        ("/details/advertised/1/target_id", json!("origin")),
        ("/details/advertised", json!([])),
        ("/details/rollback", json!("supported")),
    ] {
        let mut mismatch = value.clone();
        *mismatch.pointer_mut(field).unwrap() = bad;
        assert!(
            project(&command, CommandResultV1::Enrollment(mismatch)).is_err(),
            "{field}"
        );
    }
}

fn enrollment_reply(source: &std::path::Path) -> Value {
    let mut value = reply(json!([
        {"id":"origin","url":"https://example.net/notes","enabled":true,"ref":"refs/heads/main","checkpoint_namespace":"refs/meshed/checkpoints"},
        {"id":"mirror","url":"ssh://git@example.org/notes","enabled":true,"ref":"refs/heads/main","checkpoint_namespace":"refs/meshed/checkpoints"}]));
    let details = &mut value["details"];
    details["effects"] = json!(["create_paused_repository"]);
    details["source"] = json!(source);
    details["common_dir"] = json!("/tmp/DO_NOT_LEAK");
    details["rollback"] = json!("automatic rollback is unavailable");
    details["advertised"] = json!([{"target_id":"origin","sha":"a".repeat(40),"extra":"DO_NOT_LEAK"},
        {"target_id":"mirror","sha":"b".repeat(64)}]);
    value
}

#[tokio::test]
async fn enrollment_sends_one_entry_and_accepts_a_slow_read_only_reply() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().canonicalize().unwrap();
    let mut selected = config();
    selected["repos"][0]["path"] = json!(source);
    let mut document = selected.clone();
    let mut other = config()["repos"][0].clone();
    other["id"] = json!("other");
    other["remotes"][0]["url"] = json!("ssh://user:DO_NOT_LEAK@host/repo");
    document["repos"].as_array_mut().unwrap().push(other);
    let path = file(&dir, &document);
    let peer = Peer::new();
    let child = peer.run(&[
        "repo",
        "enroll",
        "preview",
        "notes",
        "--config",
        path.to_str().unwrap(),
    ]);
    let mut request = peer.request().await;
    assert_eq!(
        request.command(),
        json!({"preview_enrollment":{"config":{"id":"notes","config":selected}}})
    );
    assert!(request.frame.idempotency_key.is_none());
    tokio::time::sleep(Duration::from_millis(5200)).await;
    request
        .ok(json!({"enrollment":enrollment_reply(&source)}))
        .await;
    let record = Peer::finish(child, 0).await;
    assert_eq!(record["kind"], "preview");
    assert_eq!(record["data"]["preview_id"], ID);
    assert!(!record.to_string().contains("DO_NOT_LEAK"));
}

#[tokio::test]
async fn preview_timeout_has_no_usable_preview_id() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, &targets());
    let peer = Peer::new();
    let child = peer.run(&[
        "repo",
        "destination",
        "preview",
        "notes",
        "--file",
        path.to_str().unwrap(),
        "--revision",
        "7",
        "--timeout",
        "1",
    ]);
    let request = peer.request().await;
    assert_eq!(
        request.command(),
        json!({"preview_targets":{"repo_id":"notes","expected_revision":7,"targets":targets()}})
    );
    let record = Peer::finish(child, 3).await;
    assert_eq!(record["error"]["code"], "preview_timeout");
    assert!(record["data"].is_null());
    assert!(record["error"]["operation_id"].is_null());
}

#[tokio::test]
async fn invalid_stdin_is_rejected_before_opening_a_connection() {
    use std::{os::unix::fs::PermissionsExt, process::Stdio};
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let credential = root.join("admin.credential");
    fs::write(&credential, [0; 32]).unwrap();
    fs::set_permissions(credential, fs::Permissions::from_mode(0o600)).unwrap();
    let listener = tokio::net::UnixListener::bind(root.join("daemon.sock")).unwrap();
    let mut unsafe_doc = config();
    unsafe_doc["repos"][0]["remotes"][1]["url"] = json!("https://example.net/repo?DO_NOT_LEAK");
    for invalid in [
        unsafe_doc.to_string(),
        format!("{}{}", config(), " ".repeat(1 << 20)),
    ] {
        let input = root.join("input");
        fs::write(&input, invalid).unwrap();
        let process = tokio::process::Command::new(env!("CARGO_BIN_EXE_meshed"))
            .env_clear()
            .env("HOME", &root)
            .args([
                "repo",
                "enroll",
                "preview",
                "notes",
                "--config",
                "-",
                "--json",
                "--runtime",
            ])
            .arg(&root)
            .stdin(fs::File::open(&input).unwrap())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let record = tokio::select! {
            _=listener.accept()=>panic!("invalid preview opened a connection"),
            output=Peer::finish(process,2)=>output,
        };
        assert_eq!(record["error"]["code"], "invalid_input");
        assert!(!record.to_string().contains("DO_NOT_LEAK"));
    }
}
