use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::{Command, Output},
};

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    fs::copy(env!("CARGO_BIN_EXE_mesh"), dir.path().join("mesh")).unwrap();
    let daemon = dir.path().join("meshed-daemon");
    fs::write(
        &daemon,
        concat!(
            r#"#!/bin/sh
set -eu
if [ "$1" = --version ] && [ -f "$0.incompatible" ]; then echo "meshed-daemon 0.0.1"; exit; fi
if [ "$1" = --version ]; then echo "meshed-daemon "#,
            env!("CARGO_PKG_VERSION"),
            r#""; exit; fi
[ "$1" = --runtime ] && [ "$3" = --registry ] && [ "$5" = --init ] && [ "$#" = 5 ] || exit 1
umask 077
mkdir "$2"
touch "$2/admin.credential" "$2/observer.credential" "$2/daemon.lock" "$2/auth.json" "$2/status.json" "$2/operations.json"
"#
        ),
    )
    .unwrap();
    fs::set_permissions(daemon, fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn cli(home: &Path, args: &[&str]) -> Output {
    Command::new(home.join("mesh"))
        .env_clear()
        .env("HOME", home)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn init_is_private_once_and_preview_in_a_new_shell_never_starts_a_writer() {
    let dir = fixture();
    let home = dir.path().canonicalize().unwrap();
    let base = home.join(".local/share/mesh");
    let preview = ["service", "preview", "--json"];
    assert!(!cli(&home, &preview).status.success());
    assert!(!base.exists());
    let first = cli(&home, &["init", "--json"]);
    assert!(first.status.success(), "{first:?}");
    for path in ["", "runtime", "state", "logs"] {
        assert_eq!(
            fs::metadata(base.join(path)).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    let file = base.join("registry.json");
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let status = cli(&home, &preview);
    assert!(status.status.success(), "{status:?}");
    let record: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(
        record["data"]["runtime"],
        base.join("runtime").to_str().unwrap()
    );
    assert!(!base.join("runtime/daemon.sock").exists());
    fs::write(&file, b"retained").unwrap();
    assert!(!cli(&home, &["init"]).status.success());
    assert_eq!(fs::read(file).unwrap(), b"retained");
}

#[test]
fn symlinked_storage_and_unknown_flags_are_refused_before_initialization() {
    let dir = fixture();
    let home = dir.path().canonicalize().unwrap();
    assert!(!cli(&home, &["init", "--force"]).status.success());
    symlink(&home, home.join(".local")).unwrap();
    assert!(!cli(&home, &["init"]).status.success());
    assert!(!home.join("share").exists());
}

#[test]
fn preview_never_assumes_no_legacy_owner_if_a_config_exists() {
    let dir = fixture();
    let home = dir.path().canonicalize().unwrap();
    assert!(cli(&home, &["init"]).status.success());
    let cfg = home.join(".config/repo-sync");
    fs::create_dir_all(&cfg).unwrap();
    fs::write(cfg.join("repos.json"), b"{}").unwrap();
    let report = cli(&home, &["service", "preview", "--json"]);
    assert!(!report.status.success());
    assert!(!String::from_utf8_lossy(&report.stdout).contains("--no-v1"));
}

#[test]
#[cfg(target_os = "macos")]
fn service_install_requires_approval_and_a_current_preview_and_preserves_a_job() {
    let dir = fixture();
    let home = dir.path().canonicalize().unwrap();
    assert!(cli(&home, &["init"]).status.success());
    let preview = || {
        let r = cli(&home, &["service", "preview", "--json"]);
        assert!(r.status.success(), "{r:?}");
        let record: serde_json::Value = serde_json::from_slice(&r.stdout).unwrap();
        record["data"]["preview_id"].as_str().unwrap().to_owned()
    };
    let install = |id: &str| {
        cli(
            &home,
            &["service", "install", "--preview", id, "--approve", "--json"],
        )
    };
    let id = preview();
    assert!(
        !cli(&home, &["service", "install", "--preview", &id])
            .status
            .success()
    );
    let path = home.join("Library/LaunchAgents/mesh.backup.local.plist");
    assert!(!path.exists());
    let reg = home.join(".local/share/mesh/registry.json");
    let mut bytes = fs::read(&reg).unwrap();
    bytes.push(b' ');
    fs::write(&reg, bytes).unwrap();
    assert!(!install(&id).status.success());
    assert!(!path.exists());
    let id = preview();
    let installed = install(&id);
    assert!(installed.status.success(), "{installed:?}");
    assert!(
        Command::new("/usr/bin/plutil")
            .arg("-lint")
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    let saved = fs::read(&path).unwrap();
    assert!(!install(&id).status.success());
    assert_eq!(fs::read(path).unwrap(), saved);
    assert!(!home.join(".local/share/mesh/runtime/daemon.sock").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn uninstall_and_rollback_preserve_history_and_reject_unreviewed_jobs() {
    let dir = fixture();
    let home = dir.path().canonicalize().unwrap();
    assert!(cli(&home, &["init"]).status.success());
    let path = home.join("Library/LaunchAgents/mesh.backup.local.plist");
    let history = home.join(".local/share/mesh/state/history");
    fs::write(&history, b"retained").unwrap();
    let apply = |action: &str| {
        let out = cli(&home, &["service", "preview", "--json"]);
        assert!(out.status.success(), "{out:?}");
        let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(action, value["data"]["action"]);
        let id = value["data"]["preview_id"].as_str().unwrap();
        assert!(
            cli(&home, &["service", action, "--preview", id, "--approve"])
                .status
                .success()
        );
    };
    apply("install");
    let bytes = fs::read(&path).unwrap();
    apply("uninstall");
    assert!(!path.exists());
    apply("rollback");
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read(history).unwrap(), b"retained");
    fs::write(&path, b"foreign").unwrap();
    assert!(!cli(&home, &["service", "preview"]).status.success());
    assert_eq!(fs::read(path).unwrap(), b"foreign");
}

#[test]
fn failed_daemon_initialization_leaves_a_clean_retry() {
    let dir = fixture();
    let home = dir.path().canonicalize().unwrap();
    let daemon = home.join("meshed-daemon");
    let original = fs::read_to_string(&daemon).unwrap();
    fs::write(&daemon, original.replace("umask 077", "exit 1")).unwrap();
    let failed = cli(&home, &["init", "--json"]);
    assert!(!failed.status.success());
    assert!(!home.join(".local/share/mesh").exists());
    fs::write(&daemon, original).unwrap();
    let retry = cli(&home, &["init"]);
    assert!(retry.status.success(), "{retry:?}");
}

#[cfg(target_os = "macos")]
fn review(home: &Path, action: &str) -> serde_json::Value {
    let output = cli(home, &["service", "preview", "--json"]);
    assert!(output.status.success(), "{output:?}");
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(action, value["data"]["action"]);
    value["data"].clone()
}

#[cfg(target_os = "macos")]
fn approved(home: &Path, action: &str) {
    let plan = review(home, action);
    let id = plan["preview_id"].as_str().unwrap();
    let output = cli(home, &["service", action, "--preview", id, "--approve"]);
    assert!(output.status.success(), "{output:?}");
}

#[cfg(target_os = "macos")]
#[test]
fn interrupted_install_can_retry_before_publication_and_uninstall_afterward() {
    use std::os::unix::fs::MetadataExt;

    let dir = fixture();
    let home = dir.path().canonicalize().unwrap();
    assert!(cli(&home, &["init"]).status.success());
    let plan = review(&home, "install");
    let id = plan["preview_id"].as_str().unwrap();
    let agents = home.join("Library/LaunchAgents");
    let job = agents.join("mesh.backup.local.plist");
    let scratch = agents.join(format!(".mesh-{id}.tmp"));
    let other = agents.join("unrelated.plist");

    // Reconstruct an interrupted install with its receipt and staged bytes.
    approved(&home, "install");
    fs::rename(&job, &scratch).unwrap();
    let bytes = fs::read(&scratch).unwrap();
    fs::write(&other, b"preserve").unwrap();
    let retry = cli(&home, &["service", "install", "--preview", id, "--approve"]);
    assert!(retry.status.success(), "{retry:?}");
    assert_eq!(fs::read(&job).unwrap(), bytes);
    assert_eq!(fs::metadata(&job).unwrap().nlink(), 1);

    // No cleanup of previous staging files is required to archive the job.
    approved(&home, "uninstall");
    assert!(!job.exists());
    assert_eq!(fs::read(scratch).unwrap(), bytes);
    assert_eq!(fs::read(other).unwrap(), b"preserve");
}

#[cfg(target_os = "macos")]
#[test]
fn interrupted_uninstall_finishes_owned_reservation_cleanup_without_restoring_job() {
    interrupted_uninstall_retires_startup_state(true);
}

#[cfg(target_os = "macos")]
#[test]
fn interrupted_uninstall_retires_attempt_after_daemon_consumed_reservation() {
    interrupted_uninstall_retires_startup_state(false);
}

#[cfg(target_os = "macos")]
fn interrupted_uninstall_retires_startup_state(has_reservation: bool) {
    use meshed_core::ownership::{MANAGED_START_FILE, ManagedStart};
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;

    let dir = fixture();
    let home = dir.path().canonicalize().unwrap();
    let base = home.join(".local/share/mesh");
    let job = home.join("Library/LaunchAgents/mesh.backup.local.plist");
    let reservation_path = base.join(MANAGED_START_FILE);
    let intent = base.join("login-uninstall.json");
    let history = base.join("state/pending");
    assert!(cli(&home, &["init"]).status.success());
    approved(&home, "install");
    fs::write(&history, b"retain").unwrap();
    let owned_job = fs::read(&job).unwrap();
    let job_sha256: String = Sha256::digest(&owned_job)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let reservation = ManagedStart {
        daemon: home.join("meshed-daemon"),
        job: job.clone(),
        runtime_identity: [1, 2],
        daemon_identity: [3, 4],
        registry_sha256: "a".repeat(64),
    };
    if has_reservation {
        fs::write(&reservation_path, serde_json::to_vec(&reservation).unwrap()).unwrap();
        fs::set_permissions(&reservation_path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let daemon_digest: String = Sha256::digest(reservation.daemon.as_os_str().as_encoded_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let attempt_path = base.join(format!("start-{daemon_digest}.json"));
    let attempt_bytes = serde_json::to_vec(&serde_json::json!({
        "daemon":reservation.daemon,
        "approved_at":"2027-01-01T00:00:00Z",
    }))
    .unwrap();
    let attempt_sha256: String = Sha256::digest(&attempt_bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    fs::write(&attempt_path, attempt_bytes).unwrap();
    fs::set_permissions(&attempt_path, fs::Permissions::from_mode(0o600)).unwrap();
    let plan = review(&home, "uninstall");
    let id = plan["preview_id"].as_str().unwrap();
    let archive = Path::new(plan["archive"].as_str().unwrap());
    // Interrupt immediately after the exclusive move and before clearing the reservation.
    fs::write(
        &intent,
        serde_json::to_vec(&serde_json::json!({
            "job_sha256":job_sha256,
            "reservation":has_reservation.then_some(&reservation),
            "daemon":reservation.daemon,
            "attempt_sha256":attempt_sha256,
        }))
        .unwrap(),
    )
    .unwrap();
    fs::set_permissions(&intent, fs::Permissions::from_mode(0o600)).unwrap();
    fs::rename(&job, archive).unwrap();
    let pending = review(&home, "uninstall");
    assert_eq!(pending["resuming"], true);
    assert_eq!(pending["preview_id"], id);
    assert!(
        !cli(
            &home,
            &["service", "rollback", "--preview", id, "--approve"]
        )
        .status
        .success()
    );
    let recovered = cli(
        &home,
        &["service", "uninstall", "--preview", id, "--approve"],
    );
    assert!(recovered.status.success(), "{recovered:?}");
    assert!(!job.exists());
    assert!(!reservation_path.exists());
    assert!(!intent.exists());
    assert_eq!(fs::read(archive).unwrap(), owned_job);
    assert_eq!(fs::read(history).unwrap(), b"retain");
    assert!(!attempt_path.exists());
    approved(&home, "rollback");
    assert_eq!(fs::read(&job).unwrap(), owned_job);
    assert!(!attempt_path.exists());
}

#[cfg(target_os = "macos")]
#[test]
fn moved_package_can_archive_a_verified_old_job_and_install_the_new_path() {
    let dir = fixture();
    let home = dir.path().canonicalize().unwrap();
    assert!(cli(&home, &["init"]).status.success());
    approved(&home, "install");
    let job = home.join("Library/LaunchAgents/mesh.backup.local.plist");
    let original = fs::read_to_string(&job).unwrap();
    let old = home.join("meshed-daemon");
    let version = home.join("new");
    fs::create_dir(&version).unwrap();
    for bin in ["mesh", "meshed-daemon"] {
        fs::rename(home.join(bin), version.join(bin)).unwrap();
    }
    symlink(version.join("mesh"), home.join("mesh")).unwrap();
    let plan = review(&home, "uninstall");
    assert_eq!(plan["managed_daemon"], old.to_str().unwrap());
    assert!(plan["argv"].is_null());
    let changed = original.replace("/meshed-daemon", "/foreign/meshed-daemon");
    fs::write(&job, &changed).unwrap();
    assert!(!cli(&home, &["service", "preview"]).status.success());
    fs::write(&job, &original).unwrap();
    approved(&home, "uninstall");
    approved(&home, "install");
    assert!(
        fs::read_to_string(&job)
            .unwrap()
            .contains("/new/meshed-daemon")
    );
    approved(&home, "uninstall");
    approved(&home, "rollback");
    approved(&home, "uninstall");
    fs::remove_file(home.join("mesh")).unwrap();
    for bin in ["mesh", "meshed-daemon"] {
        fs::rename(version.join(bin), home.join(bin)).unwrap();
    }
    approved(&home, "rollback");
    assert_eq!(fs::read_to_string(job).unwrap(), original);
}

#[cfg(target_os = "macos")]
#[test]
fn legacy_owner_does_not_prevent_archiving_but_blocks_restoration() {
    let dir = fixture();
    let home = dir.path().canonicalize().unwrap();
    assert!(cli(&home, &["init"]).status.success());
    approved(&home, "install");
    let v1 = home.join("Library/LaunchAgents/com.lennarddib.repo-sync.plist");
    fs::write(&v1, b"legacy").unwrap();
    let output = cli(&home, &["service", "preview"]);
    assert!(output.status.success(), "{output:?}");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("--no-v1"));
    approved(&home, "uninstall");
    assert!(!cli(&home, &["service", "preview"]).status.success());
    assert_eq!(fs::read(&v1).unwrap(), b"legacy");
}

#[test]
fn previous_daemon_owner_blocks_foreground_and_login_preview() {
    let dir = fixture();
    let home = dir.path().canonicalize().unwrap();
    assert!(cli(&home, &["init"]).status.success());
    let previous = home.join(".local/state/meshed");
    fs::create_dir_all(&previous).unwrap();
    for marker in ["daemon.sock", "admin.credential"] {
        let path = previous.join(marker);
        fs::write(&path, b"preserve").unwrap();
        let out = cli(&home, &["service", "preview", "--json"]);
        assert_eq!(out.status.code(), Some(3), "{out:?}");
        let record: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(record["error"]["code"], "ambiguous_runtime");
        assert!(record["data"].is_null());
        assert_eq!(fs::read(&path).unwrap(), b"preserve");
        fs::remove_file(path).unwrap();
    }
}

#[cfg(target_os = "macos")]
#[test]
fn previous_daemon_appearing_after_review_blocks_install_and_rollback_but_not_removal() {
    let dir = fixture();
    let home = dir.path().canonicalize().unwrap();
    assert!(cli(&home, &["init"]).status.success());
    let previous = home.join(".local/state/meshed");
    let job = home.join("Library/LaunchAgents/mesh.backup.local.plist");
    let marker = previous.join("daemon.sock");
    fs::create_dir_all(&previous).unwrap();
    let refuse = |action: &str| {
        let plan = review(&home, action);
        let id = plan["preview_id"].as_str().unwrap();
        fs::write(&marker, b"preserve").unwrap();
        let out = cli(
            &home,
            &["service", action, "--preview", id, "--approve", "--json"],
        );
        assert_eq!(out.status.code(), Some(3), "{out:?}");
        assert!(!job.exists());
        assert_eq!(fs::read(&marker).unwrap(), b"preserve");
        fs::remove_file(&marker).unwrap();
    };
    refuse("install");
    approved(&home, "install");
    fs::write(&marker, b"preserve").unwrap();
    approved(&home, "uninstall");
    assert_eq!(fs::read(&marker).unwrap(), b"preserve");
    fs::remove_file(&marker).unwrap();
    refuse("rollback");
    approved(&home, "rollback");
}

#[test]
fn preview_rejects_an_incompatible_daemon_after_initialization() {
    let dir = fixture();
    let home = dir.path().canonicalize().unwrap();
    assert!(cli(&home, &["init"]).status.success());
    fs::write(home.join("meshed-daemon.incompatible"), b"").unwrap();
    let out = cli(&home, &["service", "preview", "--json"]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let record: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(record["error"]["code"], "daemon_unavailable");
}

#[cfg(target_os = "macos")]
#[test]
fn install_and_rollback_recheck_version_even_when_executable_bytes_are_unchanged() {
    let dir = fixture();
    let home = dir.path().canonicalize().unwrap();
    assert!(cli(&home, &["init"]).status.success());
    let marker = home.join("meshed-daemon.incompatible");
    for action in ["install", "rollback"] {
        let plan = review(&home, action);
        let id = plan["preview_id"].as_str().unwrap();
        fs::write(&marker, b"").unwrap();
        for args in [
            &["service", action, "--preview", id, "--approve", "--json"][..],
            &["service", "preview", "--json"][..],
        ] {
            let out = cli(&home, args);
            assert_eq!(out.status.code(), Some(3), "{out:?}");
            let record: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(record["error"]["code"], "daemon_unavailable");
        }
        assert!(
            !home
                .join("Library/LaunchAgents/mesh.backup.local.plist")
                .exists()
        );
        fs::remove_file(&marker).unwrap();
        approved(&home, action);
        approved(&home, "uninstall");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn uninstall_still_works_after_the_daemon_is_removed() {
    let dir = fixture();
    let home = dir.path().canonicalize().unwrap();
    assert!(cli(&home, &["init"]).status.success());
    approved(&home, "install");
    fs::remove_file(home.join("meshed-daemon")).unwrap();
    approved(&home, "uninstall");
    assert!(
        !home
            .join("Library/LaunchAgents/mesh.backup.local.plist")
            .exists()
    );
    assert!(!cli(&home, &["service", "preview"]).status.success());
}

#[cfg(target_os = "macos")]
#[test]
fn uninstall_preserves_damaged_registry_and_still_requires_exact_job_ownership() {
    let dir = fixture();
    let home = dir.path().canonicalize().unwrap();
    assert!(cli(&home, &["init"]).status.success());
    approved(&home, "install");
    let registry = home.join(".local/share/mesh/registry.json");
    let job = home.join("Library/LaunchAgents/mesh.backup.local.plist");
    let owned = fs::read(&job).unwrap();
    fs::write(&registry, b"{truncated").unwrap();
    let plan = review(&home, "uninstall");
    assert!(plan["sources"].is_null());
    let id = plan["preview_id"].as_str().unwrap();
    let uninstall = || {
        cli(
            &home,
            &["service", "uninstall", "--preview", id, "--approve"],
        )
    };
    fs::write(&job, b"foreign").unwrap();
    assert!(!uninstall().status.success());
    assert_eq!(fs::read(&job).unwrap(), b"foreign");
    assert_eq!(fs::read(&registry).unwrap(), b"{truncated");
    fs::write(&job, &owned).unwrap();
    let oversized = 16 * 1024 * 1024 + 1;
    fs::OpenOptions::new()
        .write(true)
        .open(&registry)
        .unwrap()
        .set_len(oversized)
        .unwrap();
    assert_eq!(review(&home, "uninstall")["preview_id"], id);
    assert!(uninstall().status.success());
    assert!(!job.exists());
    assert_eq!(fs::read(plan["archive"].as_str().unwrap()).unwrap(), owned);
    assert_eq!(fs::metadata(&registry).unwrap().len(), oversized);
    assert!(fs::read(&registry).unwrap().starts_with(b"{truncated"));
    assert!(!cli(&home, &["service", "preview"]).status.success());
}

#[test]
fn install_preview_is_passive_and_approval_binds_the_runtime() {
    let dir = fixture();
    let home = dir.path().canonicalize().unwrap();
    let preview = || {
        let o = cli(&home, &["install", "--preview", "--json"]);
        assert!(o.status.success(), "{o:?}");
        serde_json::from_slice::<serde_json::Value>(&o.stdout).unwrap()["data"].clone()
    };
    let p = preview();
    assert_eq!(p["stage"], "initialize");
    assert!(!home.join(".local").exists());
    let apply = [
        "install",
        "--approve",
        "--preview",
        p["preview_id"].as_str().unwrap(),
        "--revision",
        "0",
        "--key",
        "test-init",
        "--json",
    ];
    assert!(
        !cli(&home, &["install", "--approve", "--json"])
            .status
            .success()
    );
    assert!(cli(&home, &apply).status.success());
    assert_eq!(preview()["stage"], "setup");
    assert!(!home.join("Library/LaunchAgents").exists());
    assert!(!home.join(".local/share/mesh/runtime/daemon.sock").exists());
    let mut stale = apply;
    stale[7] = "different-key";
    assert!(!cli(&home, &stale).status.success());
}
#[test]
fn install_refuses_a_competing_login_writer_and_does_not_prompt_off_tty() {
    let dir = fixture();
    let home = dir.path().canonicalize().unwrap();
    let job = home.join("Library/LaunchAgents/mesh.backup.local.plist");
    fs::create_dir_all(job.parent().unwrap()).unwrap();
    fs::write(&job, b"unchanged").unwrap();
    let out = cli(&home, &["install", "--json"]);
    let p: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(p["data"]["stage"], "review_owner");
    assert_eq!(fs::read(job).unwrap(), b"unchanged");
    assert!(!home.join(".local").exists());
}

#[test]
fn first_preview_requires_a_compatible_executable_daemon_before_offering_initialization() {
    let dir = fixture();
    let home = dir.path().canonicalize().unwrap();
    let marker = home.join("meshed-daemon.incompatible");
    fs::write(&marker, b"").unwrap();
    for executable in [true, false] {
        if !executable {
            fs::remove_file(&marker).unwrap();
            fs::set_permissions(
                home.join("meshed-daemon"),
                fs::Permissions::from_mode(0o600),
            )
            .unwrap();
        }
        let output = cli(&home, &["install", "--preview", "--json"]);
        let record: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(record["data"]["stage"], "repair", "{record}");
        assert!(!home.join(".local/share/mesh").exists());
    }
}
