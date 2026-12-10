use super::fixture::*;
use serde_json::json;
use std::{
    fs,
    os::unix::fs::symlink,
    process::Command,
    time::{Duration, Instant},
};

#[test]
fn one_unsafe_repo_does_not_stop_the_next_configured_repository() {
    let mut f = Fixture::new();
    let mut bad = f.config["repos"][0].clone();
    bad["id"] = json!("bad");
    bad["path"] = json!(f.dir.join("missing"));
    f.config["repos"].as_array_mut().unwrap().insert(0, bad);
    f.save();
    fs::write(f.repo.join("tracked.txt"), "good\n").unwrap();
    assert_status(&f.invoke(&[]), 1);
    f.all_equal();
    assert_eq!(f.git(&f.repo, &["show", "HEAD:tracked.txt"]), "good");
}

#[test]
fn rejects_invalid_config_before_any_repository_changes() {
    let mut f = Fixture::new();
    f.config["unexpected"] = json!(true);
    f.save();
    let sha = f.head();
    let out = f.invoke(&["--check"]);
    assert_status(&out, 1);
    let err = text(&out.stderr).to_lowercase();
    assert!(
        err.contains("unexpected") || err.contains("unknown"),
        "{err}"
    );
    assert_eq!(f.head(), sha);
}

#[test]
fn rejects_a_symlink_log_destination() {
    let f = Fixture::new();
    let logs = f.dir.join("logs");
    fs::create_dir(&logs).unwrap();
    let target = f.dir.join("other");
    fs::write(&target, "preserve").unwrap();
    symlink(&target, logs.join("brain.log")).unwrap();
    assert_status(&f.invoke(&[]), 1);
    assert_eq!(fs::read(target).unwrap(), b"preserve");
}

#[cfg(target_os = "macos")]
fn launch_agent(f: &Fixture) -> serde_json::Value {
    let out = f.invoke(&["--render-launch-agent"]);
    assert_status(&out, 0);
    assert!(text(&out.stdout).contains("<integer>900</integer>"));
    let path = f.dir.join("agent.plist");
    fs::write(&path, out.stdout).unwrap();
    assert_status(
        &Command::new("/usr/bin/plutil")
            .arg("-lint")
            .arg(&path)
            .output()
            .unwrap(),
        0,
    );
    let parsed = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(path)
        .output()
        .unwrap();
    assert_status(&parsed, 0);
    serde_json::from_slice(&parsed.stdout).unwrap()
}

#[test]
#[cfg(target_os = "macos")]
fn renders_a_valid_launch_agent_with_absolute_paths_and_900_second_interval() {
    let f = Fixture::new();
    let plist = launch_agent(&f);
    assert_eq!(plist["StartInterval"], 900);
    assert_eq!(
        plist["ProgramArguments"],
        json!([
            fs::canonicalize(env!("CARGO_BIN_EXE_meshed")).unwrap(),
            "--config",
            f.dir.join("repos.json"),
            "--state-dir",
            f.dir.join("state"),
            "--log-dir",
            f.dir.join("logs")
        ])
    );
}

#[test]
#[cfg(target_os = "macos")]
fn launch_agent_pins_the_configured_ssh_agent_socket_for_signing_and_transport() {
    let mut f = Fixture::new();
    let socket = f.dir.join("bitwarden-agent.sock");
    f.config["sshAuthSock"] = json!(socket);
    f.save();
    assert_eq!(
        launch_agent(&f)["EnvironmentVariables"]["SSH_AUTH_SOCK"],
        json!(socket)
    );
}

#[test]
fn git_children_receive_the_configured_socket_and_an_explicit_ssh_identityagent_option() {
    let mut f = Fixture::new();
    let socket = f.dir.join("Bitwarden agent's \"quoted\".sock");
    f.config["sshAuthSock"] = json!(socket);
    f.save();
    let evidence = f.dir.join("ssh-env");
    hook(
        &f.repo.join(".git/hooks/pre-push"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n%s\\n' \"$SSH_AUTH_SOCK\" \"$GIT_SSH_COMMAND\" >> {}\n",
            shell_quote(&evidence)
        ),
    );
    assert_status(&f.invoke(&[]), 0);
    let recorded = fs::read_to_string(evidence).unwrap();
    let mut lines = recorded.lines();
    assert_eq!(lines.next(), socket.to_str());
    let command = lines.next().unwrap();
    assert!(command.contains("IdentityAgent="));
    let parsed = Command::new("/bin/sh")
        .env_clear()
        .env("HOME", f.dir.join("home"))
        .env("PATH", "/usr/bin:/bin")
        .arg("-c")
        .arg(format!("{command} -F /dev/null -G fixture.invalid"))
        .output()
        .unwrap();
    assert_status(&parsed, 0);
    assert!(
        text(&parsed.stdout)
            .lines()
            .any(|line| line.strip_prefix("identityagent ") == socket.to_str())
    );
    f.all_equal();
}

#[test]
fn timeout_terminates_a_hanging_hook_and_blocks_pushes() {
    let mut f = Fixture::new();
    f.config["commandTimeoutSeconds"] = json!(1);
    f.save();
    hook(
        &f.repo.join(".git/hooks/pre-commit"),
        "#!/bin/sh\nsleep 30\n",
    );
    fs::write(f.repo.join("tracked.txt"), "timeout\n").unwrap();
    let sha = f.head();
    let start = Instant::now();
    let out = f.invoke(&[]);
    assert_status(&out, 1);
    assert!(start.elapsed() < Duration::from_secs(8));
    assert!(
        format!("{}{}", text(&out.stdout), text(&out.stderr))
            .to_lowercase()
            .contains("timed out")
    );
    assert_eq!(f.head(), sha);
    f.all_equal();
}

#[test]
fn unavailable_ssh_signing_key_fails_without_unsigned_fallback() {
    let f = Fixture::new();
    for (key, value) in [
        ("commit.gpgsign", "true"),
        ("gpg.format", "ssh"),
        (
            "user.signingkey",
            f.dir.join("missing-key").to_str().unwrap(),
        ),
    ] {
        f.git(&f.repo, &["config", key, value]);
    }
    let sha = f.head();
    fs::write(f.repo.join("tracked.txt"), "signing\n").unwrap();
    assert_status(&f.invoke(&[]), 1);
    assert_eq!(f.head(), sha);
    f.all_equal();
    assert_eq!(f.git(&f.repo, &["config", "commit.gpgsign"]), "true");
}

#[test]
fn refuses_overlapping_staged_and_unstaged_versions_without_discarding_the_index_snapshot() {
    let f = Fixture::new();
    let tracked = f.repo.join("tracked.txt");
    fs::write(&tracked, "staged version\n").unwrap();
    f.git(&f.repo, &["add", "tracked.txt"]);
    fs::write(&tracked, "before\n").unwrap();
    let index = f.repo.join(".git/index");
    let before = fs::read(&index).unwrap();
    let sha = f.head();
    let out = f.invoke(&[]);
    assert_status(&out, 1);
    assert_overlap(&format!("{}{}", text(&out.stdout), text(&out.stderr)));
    assert_eq!(f.head(), sha);
    assert_eq!(fs::read(index).unwrap(), before);
    assert_eq!(f.git(&f.repo, &["show", ":tracked.txt"]), "staged version");
}

#[test]
fn rejects_a_later_nested_repository_group_before_committing_earlier_groups_or_modifying_the_real_index()
 {
    let mut f = Fixture::new();
    let nested = f.repo.join("b");
    fs::create_dir(f.repo.join("a")).unwrap();
    fs::create_dir(&nested).unwrap();
    fs::write(f.repo.join("a/new.md"), "first").unwrap();
    f.git(&nested, &["init", "-b", "main"]);
    f.git(&nested, &["config", "user.name", "Fixture"]);
    f.git(&nested, &["config", "user.email", "fixture@example.test"]);
    fs::write(nested.join("private.md"), "nested").unwrap();
    f.git(&nested, &["add", "."]);
    f.git(&nested, &["commit", "-m", "chore: nested"]);
    f.config["repos"][0]["groups"] = json!([{"path":"a","commitMessage":"chore(a): sync files"},{"path":"b","commitMessage":"chore(b): sync files"}]);
    f.save();
    let index = f.repo.join(".git/index");
    let before = fs::read(&index).unwrap();
    let sha = f.head();
    assert_status(&f.invoke(&[]), 1);
    assert_eq!(f.head(), sha);
    assert_eq!(fs::read(index).unwrap(), before);
    f.all_equal();
}

#[test]
fn candidate_validation_and_dry_run_leave_the_real_object_database_unchanged() {
    let f = Fixture::new();
    fs::write(f.repo.join("brand-new.md"), "new object contents\n").unwrap();
    let objects = f.repo.join(".git/objects");
    let before = files_under(&objects);
    assert_status(&f.invoke(&["--dry-run"]), 0);
    assert_eq!(files_under(&objects), before);
}

#[test]
fn inherited_git_routing_variables_cannot_redirect_writes_into_another_clone() {
    let f = Fixture::new();
    let foreign = f.dir.join("foreign");
    f.git(
        &f.dir,
        &["clone", f.repo.to_str().unwrap(), foreign.to_str().unwrap()],
    );
    f.configure_writer(&foreign);
    for (action, name) in [("set-url", "origin"), ("add", "mirror")] {
        f.git(
            &foreign,
            &[
                "remote",
                action,
                name,
                f.dir.join(format!("{name}.git")).to_str().unwrap(),
            ],
        );
    }
    let sha = f.head();
    let foreign_head = f.git(&foreign, &["rev-parse", "HEAD"]);
    fs::write(f.repo.join("tracked.txt"), "configured repo only\n").unwrap();
    let out = f.invoke_env(
        &[],
        &[
            ("GIT_DIR", &foreign.join(".git")),
            ("GIT_WORK_TREE", &f.repo),
        ],
    );
    assert_status(&out, 0);
    assert_ne!(f.head(), sha);
    assert_eq!(f.git(&foreign, &["rev-parse", "HEAD"]), foreign_head);
    f.all_equal();
}
