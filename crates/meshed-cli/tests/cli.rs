use std::{fs, process::Command};
use tempfile::tempdir;
fn run(args: &[&str], home: &std::path::Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_meshed"))
        .env("HOME", home)
        .args(args)
        .output()
        .unwrap()
}
fn fixture() -> (tempfile::TempDir, String) {
    let d = tempdir().unwrap();
    let p = d.path().join("config.json");
    fs::write(&p,r#"{"version":1,"repos":[{"id":"brain","path":"/tmp/work","branch":"main","commitMessage":"chore: save","remotes":[{"name":"origin","url":"/tmp/a"},{"name":"mirror","url":"/tmp/b"}]}]}"#).unwrap();
    let s = p.to_str().unwrap().to_owned();
    (d, s)
}
#[test]
fn check_requires_explicit_fixture_config() {
    let (d, p) = fixture();
    let o = run(&["--config", &p, "--check"], d.path());
    assert!(o.status.success());
    assert_eq!(o.stdout, b"Configuration OK: brain\n");
}
#[test]
fn version_prints_the_package_version_and_touches_nothing() {
    let d = tempdir().unwrap();
    let o = run(&["--version"], d.path());
    assert!(o.status.success());
    assert_eq!(
        o.stdout,
        format!("meshed {}\n", env!("CARGO_PKG_VERSION")).as_bytes()
    );
    assert!(o.stderr.is_empty());
    assert_eq!(fs::read_dir(d.path()).unwrap().count(), 0);
}
#[test]
fn help_and_invalid_modes_match_contract() {
    let (d, _) = fixture();
    let help = run(&["--help"], d.path());
    assert!(help.status.success());
    assert_eq!(help.stdout, b"repo-sync [--config PATH] [--repo ID] [--check | --dry-run | --render-launch-agent]\nDefault: fetch both remotes, commit eligible changes, merge both histories, and push. Read README before activating.\n");
    assert!(help.stderr.is_empty());
    for (args, error) in [
        (vec!["--config"], "repo-sync: Missing value for --config\n"),
        (vec!["--wat"], "repo-sync: Unknown argument: --wat\n"),
        (
            vec!["--check", "--dry-run"],
            "repo-sync: Choose one of --check, --dry-run, --render-launch-agent\n",
        ),
    ] {
        let output = run(&args, d.path());
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert_eq!(output.stderr, error.as_bytes());
    }
}
#[test]
fn render_launch_agent_matches_contract() {
    let (d, p) = fixture();
    let socket = d.path().join("socket & agent");
    let mut config: serde_json::Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
    config["sshAuthSock"] = socket.to_str().unwrap().into();
    fs::write(&p, serde_json::to_vec(&config).unwrap()).unwrap();
    let state = d.path().join("state");
    let log = d.path().join("logs & output");
    let o = run(
        &[
            "--config",
            &p,
            "--state-dir",
            state.to_str().unwrap(),
            "--log-dir",
            log.to_str().unwrap(),
            "--render-launch-agent",
        ],
        d.path(),
    );
    assert!(o.status.success());
    let plist = d.path().join("agent.plist");
    fs::write(&plist, &o.stdout).unwrap();
    #[cfg(target_os = "macos")]
    {
        let parsed = Command::new("/usr/bin/plutil")
            .args(["-convert", "json", "-o", "-"])
            .arg(&plist)
            .output()
            .unwrap();
        assert!(
            parsed.status.success(),
            "{}",
            String::from_utf8_lossy(&parsed.stderr)
        );
        let v: serde_json::Value = serde_json::from_slice(&parsed.stdout).unwrap();
        assert_eq!(v["Label"], "com.lennarddib.repo-sync");
        assert_eq!(v["StartInterval"], 900);
        assert_eq!(v["RunAtLoad"], true);
        assert_eq!(v["ProcessType"], "Background");
        assert_eq!(
            v["EnvironmentVariables"]["SSH_AUTH_SOCK"],
            socket.to_str().unwrap()
        );
        assert_eq!(
            v["StandardOutPath"],
            log.join("scheduler.log").to_str().unwrap()
        );
        assert_eq!(
            v["StandardErrorPath"],
            log.join("scheduler-error.log").to_str().unwrap()
        );
        let executable = fs::canonicalize(env!("CARGO_BIN_EXE_meshed")).unwrap();
        assert_eq!(
            v["ProgramArguments"],
            serde_json::json!([
                executable.to_str().unwrap(),
                "--config",
                p,
                "--state-dir",
                state.to_str().unwrap(),
                "--log-dir",
                log.to_str().unwrap()
            ])
        );
    }
    #[cfg(not(target_os = "macos"))]
    assert!(
        String::from_utf8(o.stdout)
            .unwrap()
            .contains("<integer>900</integer>")
    );
}
#[test]
fn check_rejects_symlink_and_fifo_without_blocking() {
    use std::ffi::CString;
    use std::os::unix::fs::symlink;
    let (d, p) = fixture();
    let link = d.path().join("link");
    symlink(&p, &link).unwrap();
    let fifo = d.path().join("fifo");
    let name = CString::new(fifo.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    for path in [&link, &fifo] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_meshed"))
            .env("HOME", d.path())
            .args(["--config", path.to_str().unwrap(), "--check"])
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("config read did not finish within deadline");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert!(!status.success());
    }
}
#[test]
fn check_and_render_ignore_repo_and_escape_paths() {
    let (d, p) = fixture();
    let log = d.path().join("a&<\"'log");
    let log = log.to_str().unwrap();
    let o = run(&["--config", &p, "--repo", "missing", "--check"], d.path());
    assert!(o.status.success());
    assert_eq!(o.stdout, b"Configuration OK: brain\n");
    let o = run(
        &[
            "--config",
            &p,
            "--repo",
            "missing",
            "--log-dir",
            log,
            "--render-launch-agent",
        ],
        d.path(),
    );
    assert!(o.status.success());
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(text.contains("a&amp;&lt;&quot;&apos;log"));
    assert!(text.contains("<key>RunAtLoad</key><true/>"));
    assert!(text.contains("<key>Label</key><string>com.lennarddib.repo-sync</string>"));
    assert!(text.contains("scheduler-error.log"));
}

#[test]
fn legacy_paths_keep_unix_bytes_and_text_options_require_utf8() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let (dir, config) = fixture();
    let raw = OsStr::from_bytes(b"private-\xff");
    let mesh = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_mesh"));
        cmd.env_clear()
            .env("HOME", dir.path())
            .current_dir(dir.path());
        cmd
    };

    let checked = mesh()
        .args(["--check", "--config", &config, "--state-dir"])
        .arg(raw)
        .arg("--log-dir")
        .arg(raw)
        .output()
        .unwrap();
    assert_eq!(checked.stdout, b"Configuration OK: brain\n");
    assert!(checked.status.success());

    // A replacement-character fallback would incorrectly accept this decoy.
    let path = dir.path().join(raw);
    fs::copy(&config, dir.path().join(raw.to_string_lossy().as_ref())).unwrap();
    let checked = mesh()
        .args(["--check", "--config"])
        .arg(raw)
        .output()
        .unwrap();
    assert_eq!(checked.status.code(), Some(1), "{checked:?}");
    assert!(checked.stdout.is_empty());

    // Some filesystems reject non-UTF-8 names before the CLI can read them.
    if fs::copy(&config, &path).is_ok() {
        let checked = mesh()
            .args(["--check", "--config"])
            .arg(raw)
            .output()
            .unwrap();
        assert_eq!(checked.stdout, b"Configuration OK: brain\n");
        assert!(checked.status.success());
    }
    for (args, message) in [
        (vec!["--check", "--repo"], "Expected a UTF-8 repository ID"),
        (vec!["--check"], "Expected a UTF-8 option name"),
        (
            vec!["--render-launch-agent", "--config", &config, "--state-dir"],
            "Launch agent paths must be UTF-8",
        ),
    ] {
        let failed = mesh().args(args).arg(raw).output().unwrap();
        assert_eq!(failed.status.code(), Some(1));
        assert!(failed.stdout.is_empty());
        assert_eq!(failed.stderr, format!("mesh: {message}\n").as_bytes());
    }
}
