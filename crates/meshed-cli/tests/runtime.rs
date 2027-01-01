use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

fn meshed(fixture: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_meshed"));
    command
        .env("HOME", fixture)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .arg("--config")
        .arg(fixture.join("repos.json"))
        .arg("--state-dir")
        .arg(fixture.join("state"))
        .arg("--log-dir")
        .arg(fixture.join("logs"));
    command
}

fn invoke(fixture: &Path, mode: Option<&str>) -> Output {
    meshed(fixture).args(mode).output().unwrap()
}

#[test]
fn runner_lock_precedes_config_read() {
    let fixture = tempfile::tempdir().unwrap();
    let lock = fixture.path().join("state/runner.lock");
    fs::create_dir(lock.parent().unwrap()).unwrap();
    fs::write(&lock, b"foreign exclusion").unwrap();

    // There is deliberately no configuration file available to read.
    for mode in [None, Some("--dry-run")] {
        let output = invoke(fixture.path(), mode);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert_eq!(output.stdout, b"Global sync lock occupied; skipped\n");
        assert!(output.stderr.is_empty());
        assert_eq!(fs::read(&lock).unwrap(), b"foreign exclusion");
    }
}

#[test]
fn invalid_configuration_releases_owned_runner_lock() {
    let fixture = tempfile::tempdir().unwrap();
    fs::write(fixture.path().join("repos.json"), b"{}").unwrap();

    let output = invoke(fixture.path(), None);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("Expected version 1 and nonempty repos array"),
        "{output:?}"
    );
    assert!(fixture.path().join("state").is_dir());
    assert!(!fixture.path().join("state/runner.lock").exists());
}

fn git(cwd: &Path, args: &[&str]) -> Vec<u8> {
    let output = Command::new("/usr/bin/git")
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    output.stdout
}

fn setup_repository(fixture: &Path) -> PathBuf {
    let repo = fixture.join("work");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Fixture"]);
    git(&repo, &["config", "user.email", "fixture@example.test"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    git(&repo, &["config", "maintenance.auto", "false"]);
    git(&repo, &["config", "gc.auto", "0"]);
    fs::write(repo.join("tracked.txt"), b"before\n").unwrap();
    git(&repo, &["add", "tracked.txt"]);
    git(&repo, &["commit", "-qm", "chore: initial"]);
    let mut remotes = Vec::new();
    for name in ["origin", "mirror"] {
        let remote = fixture.join(format!("{name}.git"));
        fs::create_dir(&remote).unwrap();
        git(&remote, &["init", "--bare", "-q", "-b", "main"]);
        git(&remote, &["config", "maintenance.auto", "false"]);
        git(&remote, &["config", "gc.auto", "0"]);
        git(&repo, &["remote", "add", name, remote.to_str().unwrap()]);
        git(&repo, &["push", "-q", name, "main"]);
        remotes.push(serde_json::json!({"name": name, "url": remote}));
    }
    let config = serde_json::json!({
        "version": 1,
        "commandTimeoutSeconds": 15,
        "repos": [{
            "id": "fixture",
            "path": repo,
            "branch": "main",
            "commitMessage": "chore: save",
            "remotes": remotes,
        }],
    });
    fs::write(
        fixture.join("repos.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .unwrap();
    repo
}

#[test]
fn canonical_lock_blocks_before_snapshot() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = setup_repository(fixture.path());
    git(&repo, &["switch", "-qc", "not-main"]);
    let alias = fixture.path().join("alias");
    symlink(&repo, &alias).unwrap();
    let config_path = fixture.path().join("repos.json");
    let mut config: serde_json::Value =
        serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    config["repos"][0]["path"] = serde_json::json!(alias);
    fs::write(config_path, serde_json::to_vec(&config).unwrap()).unwrap();
    let state = fixture.path().join("state");
    fs::create_dir(&state).unwrap();
    let lock = meshed_core::repository_lock_path(&state, &fs::canonicalize(&repo).unwrap());
    fs::write(&lock, b"foreign repository exclusion").unwrap();

    let output = invoke(fixture.path(), Some("--dry-run"));
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"fixture: sync lock occupied; skipped\n");
    assert!(output.stderr.is_empty());
    assert_eq!(fs::read(lock).unwrap(), b"foreign repository exclusion");
    assert!(!fixture.path().join("logs/fixture.log").exists());
}

#[test]
fn ambiguous_root_is_refused_before_git_planning() {
    let fixture = tempfile::tempdir().unwrap();
    let expected = setup_repository(fixture.path());
    let origin = fixture.path().join("origin.git");
    let mirror = fixture.path().join("mirror.git");
    let route = fixture.path().join("route");
    fs::create_dir_all(route.join("leaf")).unwrap();
    git(&route, &["clone", "-q", origin.to_str().unwrap(), "work"]);
    let other = route.join("work");
    git(&other, &["config", "user.name", "Fixture"]);
    git(&other, &["config", "user.email", "fixture@example.test"]);
    git(
        &other,
        &["remote", "add", "mirror", mirror.to_str().unwrap()],
    );
    let alias = fixture.path().join("alias");
    symlink(route.join("leaf"), &alias).unwrap();
    let ambiguous = alias.join("../work");
    assert_eq!(
        fs::canonicalize(&ambiguous).unwrap(),
        fs::canonicalize(other).unwrap()
    );
    assert_ne!(
        fs::canonicalize(expected).unwrap(),
        fs::canonicalize(&ambiguous).unwrap()
    );
    let config_path = fixture.path().join("repos.json");
    let mut config: serde_json::Value =
        serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    config["repos"][0]["path"] = serde_json::json!(ambiguous);
    fs::write(config_path, serde_json::to_vec(&config).unwrap()).unwrap();

    let output = invoke(fixture.path(), Some("--dry-run"));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("Configured path"));
    assert!(!fixture.path().join("logs/fixture.log").exists());
}

#[test]
fn repo_selects_one_configuration_entry() {
    let fixture = tempfile::tempdir().unwrap();
    setup_repository(fixture.path());
    let config_path = fixture.path().join("repos.json");
    let mut config: serde_json::Value =
        serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    let mut broken = config["repos"][0].clone();
    broken["id"] = serde_json::json!("broken");
    broken["path"] = serde_json::json!(fixture.path().join("missing-repo"));
    config["repos"].as_array_mut().unwrap().insert(0, broken);
    fs::write(config_path, serde_json::to_vec(&config).unwrap()).unwrap();

    let selected = meshed(fixture.path())
        .args(["--dry-run", "--repo", "fixture"])
        .output()
        .unwrap();
    assert_eq!(selected.status.code(), Some(0), "{selected:?}");
    assert!(selected.stderr.is_empty());
    assert!(String::from_utf8_lossy(&selected.stdout).contains("fixture: dry-run:"));

    let unknown = meshed(fixture.path())
        .args(["--dry-run", "--repo", "unknown"])
        .output()
        .unwrap();
    assert_eq!(unknown.status.code(), Some(1), "{unknown:?}");
    assert_eq!(unknown.stderr, b"repo-sync: Unknown repository: unknown\n");
}

fn object_storage(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn walk(root: &Path, dir: &Path, tree: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let relative = path.strip_prefix(root).unwrap().to_owned();
            if entry.file_type().unwrap().is_dir() {
                tree.insert(relative, None);
                walk(root, &path, tree);
            } else {
                tree.insert(relative, Some(fs::read(path).unwrap()));
            }
        }
    }

    let mut tree = BTreeMap::new();
    walk(root, root, &mut tree);
    tree
}

#[test]
fn dry_run_is_immutable() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = setup_repository(fixture.path());
    let origin = fixture.path().join("origin.git");
    let mirror = fixture.path().join("mirror.git");
    git(
        fixture.path(),
        &["clone", "-q", origin.to_str().unwrap(), "writer"],
    );
    let writer = fixture.path().join("writer");
    git(&writer, &["config", "user.name", "Fixture"]);
    git(&writer, &["config", "user.email", "fixture@example.test"]);
    fs::write(writer.join("remote.txt"), b"remote-only\n").unwrap();
    git(&writer, &["add", "remote.txt"]);
    git(&writer, &["commit", "-qm", "chore: remote work"]);
    git(&writer, &["push", "-q", "origin", "main"]);
    fs::write(repo.join("tracked.txt"), b"local pending\n").unwrap();

    let head = git(&repo, &["rev-parse", "HEAD"]);
    let branches = git(&repo, &["for-each-ref"]);
    let index = fs::read(repo.join(".git/index")).unwrap();
    let objects = object_storage(&repo.join(".git/objects"));
    let origin_head = git(&origin, &["rev-parse", "main"]);
    let mirror_head = git(&mirror, &["rev-parse", "main"]);
    assert_ne!(origin_head, head);

    let output = invoke(fixture.path(), Some("--dry-run"));
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("dry-run: 1 changed paths;"));
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&repo, &["for-each-ref"]), branches);
    assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
    assert_eq!(object_storage(&repo.join(".git/objects")), objects);
    assert_eq!(git(&origin, &["rev-parse", "main"]), origin_head);
    assert_eq!(git(&mirror, &["rev-parse", "main"]), mirror_head);
    assert_eq!(
        fs::read(repo.join("tracked.txt")).unwrap(),
        b"local pending\n"
    );
    assert!(!repo.join("remote.txt").exists());
}

struct TestChild(Child);

impl Drop for TestChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn signals_reap_children_with_130_or_143() {
    for (signal, exit_code) in [(libc::SIGINT, 130), (libc::SIGTERM, 143)] {
        let fixture = tempfile::tempdir().unwrap();
        let repo = setup_repository(fixture.path());
        let before = git(&repo, &["rev-parse", "HEAD"]);
        fs::write(repo.join("tracked.txt"), b"pending\n").unwrap();
        let hook = repo.join(".git/hooks/pre-commit");
        fs::write(
            &hook,
            r#"#!/bin/sh
sleep 8 &
descendant=$!
printf '%s\n' "$PPID" "$$" "$descendant" > "$MESHED_TEST_SIGNAL_READY.tmp"
mv "$MESHED_TEST_SIGNAL_READY.tmp" "$MESHED_TEST_SIGNAL_READY"
wait "$descendant"
"#,
        )
        .unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();
        let ready = fixture.path().join("hook-ready");
        let mut child = TestChild(
            meshed(fixture.path())
                .env("MESHED_TEST_SIGNAL_READY", &ready)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let start = Instant::now();
        while !ready.is_file() {
            assert!(
                child.0.try_wait().unwrap().is_none(),
                "Meshed exited before starting the commit hook"
            );
            assert!(start.elapsed() < Duration::from_secs(7));
            thread::sleep(Duration::from_millis(10));
        }
        let pids: Vec<libc::pid_t> = fs::read_to_string(ready)
            .unwrap()
            .lines()
            .map(|line| line.parse().unwrap())
            .collect();
        assert_eq!(pids.len(), 3);
        assert!(pids.iter().all(|&pid| pid > 1));
        // SAFETY: The PID comes from our still-running test child.
        assert_eq!(
            unsafe { libc::kill(child.0.id() as libc::pid_t, signal) },
            0
        );
        let deadline = Instant::now() + Duration::from_secs(4);
        let status = loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "Meshed did not exit on signal");
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(status.code(), Some(exit_code));
        // Signal 0 checks for existence without sending a signal.
        for pid in pids {
            loop {
                // SAFETY: These PIDs belong to the disposable Git/hook tree.
                if unsafe { libc::kill(pid, 0) } == -1
                    && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
                {
                    break;
                }
                assert!(Instant::now() < deadline, "child {pid} survived the signal");
                thread::sleep(Duration::from_millis(10));
            }
        }
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), before);
        for name in ["origin.git", "mirror.git"] {
            assert_eq!(
                git(&fixture.path().join(name), &["rev-parse", "main"]),
                before
            );
        }
        assert_eq!(fs::read(repo.join("tracked.txt")).unwrap(), b"pending\n");
        assert_eq!(
            fs::read_dir(fixture.path().join("state")).unwrap().count(),
            0
        );
    }
}

#[test]
fn legacy_run_records_redacted_delivery_evidence_and_skips() {
    use serde_json::Value;
    let fixture = tempfile::tempdir().unwrap();
    let dir = fixture.path();
    let _repo = setup_repository(dir);
    let journal = dir.join("logs/mesh-runs.jsonl");
    let read = || {
        fs::read_to_string(&journal)
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str::<Value>(s).unwrap())
            .collect::<Vec<_>>()
    };
    assert!(invoke(dir, Some("--dry-run")).status.success());
    assert!(!journal.exists());
    let run = invoke(dir, None);
    assert!(run.status.success(), "{run:?}");
    let rows = read();
    let receipt = &rows[0];
    assert_eq!(receipt["schema"], "mesh.run.v1");
    assert_eq!(receipt["outcome"], "verified");
    assert_eq!(receipt["source"], "fixture");
    assert_eq!(receipt["config_revision"].as_str().unwrap().len(), 64);
    assert_eq!(receipt["destinations"]["origin"]["delivery"], "verified");
    assert_eq!(receipt["destinations"]["mirror"]["delivery"], "verified");
    assert!(receipt["identity_generation"].is_null());
    assert!(!receipt.to_string().contains(dir.to_str().unwrap()));
    assert_eq!(
        fs::metadata(&journal).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let repo_lock = meshed_core::repository_lock_path(
        &dir.join("state"),
        &dir.join("work").canonicalize().unwrap(),
    );
    fs::write(&repo_lock, b"unowned").unwrap();
    assert!(invoke(dir, None).status.success());
    let rows = read();
    assert_eq!(rows[1]["outcome"], "repository_lock_occupied");
    assert_ne!(rows[1]["run_id"], receipt["run_id"]);
    fs::write(dir.join("state/runner.lock"), b"unowned").unwrap();
    assert!(invoke(dir, None).status.success());
    let rows = read();
    assert_eq!(rows[2]["outcome"], "runner_lock_occupied");
    assert!(rows[2]["config_revision"].is_null());
}

#[test]
fn unsafe_diagnostic_files_are_untouched_and_never_block_delivery() {
    let fixture = tempfile::tempdir().unwrap();
    let dir = fixture.path();
    let _repo = setup_repository(dir);
    let journal = dir.join("logs/mesh-runs.jsonl");
    fs::create_dir(dir.join("logs")).unwrap();
    let other = dir.join("unrelated");
    fs::write(&other, b"keep").unwrap();
    fs::set_permissions(&other, fs::Permissions::from_mode(0o600)).unwrap();
    symlink(&other, &journal).unwrap();
    assert!(invoke(dir, None).status.success());
    fs::remove_file(&journal).unwrap();
    fs::hard_link(&other, &journal).unwrap();
    assert!(invoke(dir, None).status.success());
    fs::remove_file(&journal).unwrap();
    fs::rename(&other, &journal).unwrap();
    assert!(invoke(dir, None).status.success());
    assert_eq!(fs::read(journal).unwrap(), b"keep");
}

#[test]
fn scheduled_run_identity_is_bound_to_configuration_and_output() {
    use meshed_client::scheduled::read;
    let fixture = tempfile::tempdir().unwrap();
    let dir = fixture.path().canonicalize().unwrap();
    let _repo = setup_repository(&dir);
    let config = dir.join(".config/repo-sync/repos.json");
    let job = dir.join("Library/LaunchAgents/com.lennarddib.repo-sync.plist");
    let log = dir.join("Library/Logs/repo-sync");
    let state = dir.join(".local/state/repo-sync");
    for d in [config.parent().unwrap(), job.parent().unwrap(), &log] {
        fs::create_dir_all(d).unwrap();
    }
    let raw = fs::read(dir.join("repos.json")).unwrap();
    fs::write(&config, &raw).unwrap();
    let cfg = meshed_core::validate_config(serde_json::from_slice(&raw).unwrap()).unwrap();
    fs::write(
        &job,
        meshed_core::render_launch_agent(
            &dir.join(".local/share/repo-sync/meshed"),
            &config,
            &state,
            &log,
            &cfg,
        ),
    )
    .unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_meshed"));
    command
        .env_clear()
        .env("HOME", &dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("PATH", "/usr/bin:/bin");
    assert!(command.output().unwrap().status.success());
    let latest = || read(&dir, time::OffsetDateTime::now_utc()).unwrap().run;
    assert!(latest().is_none());
    command.stdout(fs::File::create(log.join("scheduler.log")).unwrap());
    assert!(command.status().unwrap().success());
    let run = latest().unwrap();
    assert!(run.id.starts_with("cli-"));
    assert_eq!(run.writer_version, env!("CARGO_PKG_VERSION"));
    let file = log.join("mesh-runs.jsonl");
    let mut value: serde_json::Value =
        serde_json::from_str(fs::read_to_string(&file).unwrap().lines().last().unwrap()).unwrap();
    let replace = |v: &serde_json::Value| fs::write(&file, format!("{v}\n")).unwrap();
    value["config_revision"] = serde_json::json!("unrelated");
    replace(&value);
    assert!(latest().is_none());

    // An optional receipt failure must not look like a scheduler execution error.
    fs::write(&file, b"unrelated").unwrap();
    let errors = log.join("scheduler-error.log");
    command.stderr(fs::File::create(&errors).unwrap());
    assert!(command.status().unwrap().success());
    let evidence = read(&dir, time::OffsetDateTime::now_utc()).unwrap();
    assert_eq!(
        evidence.aggregate,
        meshed_protocol::AggregateStateV1::Synchronized
    );
    assert!(
        evidence.repositories[0]
            .destinations
            .iter()
            .all(|d| d.verified_at_ms.is_some())
    );
    assert!(evidence.run.is_none());
    assert_eq!(fs::read(&file).unwrap(), b"unrelated");
    assert!(fs::read(&errors).unwrap().is_empty());
    let status = Command::new(env!("CARGO_BIN_EXE_mesh"))
        .env_clear()
        .env("HOME", &dir)
        .args(["status", "--json", "--require-healthy"])
        .output()
        .unwrap();
    assert!(status.status.success(), "{status:?}");
    let payload: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(
        payload["data"]["scheduled"]["latest_receipt"],
        serde_json::Value::Null
    );
    assert_eq!(payload["data"]["healthy"], true);
    fs::write(&errors, b"genuine scheduler failure").unwrap();
    let stale = read(&dir, time::OffsetDateTime::now_utc()).unwrap();
    assert_eq!(
        stale.aggregate,
        meshed_protocol::AggregateStateV1::Unavailable
    );
    // Both rolling tails lose the previous verified run.
    fs::write(&file, "{\"outcome\":\"failed\"}\n".repeat(5000)).unwrap();
    fs::write(
        log.join("scheduler.log"),
        "Global sync lock occupied; skipped\n".repeat(2500),
    )
    .unwrap();
    let after = read(&dir, time::OffsetDateTime::now_utc()).unwrap();
    assert!(after.repositories[0].skipped);
    assert!(
        after.repositories[0]
            .destinations
            .iter()
            .all(|d| d.verified_at_ms.is_some() && !d.verified())
    );
    fs::write(&config, [raw.as_slice(), b" "].concat()).unwrap();
    let changed = read(&dir, time::OffsetDateTime::now_utc()).unwrap();
    assert!(
        changed.repositories[0]
            .destinations
            .iter()
            .all(|d| d.verified_at_ms.is_none())
    );
}

#[test]
fn failed_fetch_records_why_other_push_was_skipped() {
    let fixture = tempfile::tempdir().unwrap();
    let dir = fixture.path();
    let _repo = setup_repository(dir);
    fs::rename(dir.join("origin.git"), dir.join("offline.git")).unwrap();
    assert!(!invoke(dir, None).status.success());
    let line = fs::read_to_string(dir.join("logs/mesh-runs.jsonl")).unwrap();
    let row: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(row["destinations"]["origin"]["fetch"], "fetch_failed");
    assert_eq!(
        row["destinations"]["mirror"]["delivery"],
        "skipped_required_fetch"
    );
}
