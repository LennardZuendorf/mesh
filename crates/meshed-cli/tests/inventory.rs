use std::{path::Path, process::Command};
fn run(home: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_mesh"))
        .env_clear()
        .env("HOME", home)
        .current_dir(home)
        .args(args)
        .output()
        .unwrap()
}
#[test]
fn inspection_never_starts_a_writer() {
    let d = tempfile::tempdir().unwrap();
    let canonical = d.path().canonicalize().unwrap();
    for args in [
        vec!["doctor", "--json"],
        vec!["status", "--json"],
        vec!["status", "show", "--json"],
    ] {
        let o = run(d.path(), &args);
        assert!(o.status.success(), "{o:?}");
        let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        assert_eq!(v["data"]["mode"], "unconfigured");
        let output = String::from_utf8_lossy(&o.stdout);
        assert!(!output.contains(d.path().to_str().unwrap()));
        assert!(!output.contains(canonical.to_str().unwrap()));
    }
    assert_eq!(
        run(d.path(), &["status", "--require-healthy"])
            .status
            .code(),
        Some(6)
    );
    for option in ["--repo", "--config", "--state-dir", "--log-dir"] {
        assert_eq!(run(d.path(), &[option, "example"]).status.code(), Some(2));
    }
    assert_eq!(d.path().read_dir().unwrap().count(), 0);
}

#[test]
fn disconnected_runtime_and_invalid_schedule_remain_visible() {
    let d = tempfile::tempdir().unwrap();
    let h = d.path();
    std::fs::create_dir_all(h.join(".local/share/mesh/runtime")).unwrap();
    let inspect = |mode: &str| {
        let out = run(h, &["status", "--json", "--require-healthy"]);
        assert_eq!(out.status.code(), Some(6));
        let data =
            serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["data"].clone();
        assert_eq!(data["mode"], mode);
        assert_eq!(data["healthy"], false);
        assert!(data["daemon"]["reason"].is_string());
        data
    };
    inspect("daemon");
    std::fs::create_dir_all(h.join(".config/repo-sync")).unwrap();
    std::fs::write(h.join(".config/repo-sync/repos.json"), "sensitive-invalid").unwrap();
    let mixed = inspect("mixed");
    assert_eq!(mixed["scheduled"]["aggregate"], "unavailable");
    let check = run(h, &["--check", "--json"]);
    assert_eq!(check.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&check.stdout).contains("sensitive-invalid"));
}

#[test]
fn scheduled_health_requires_recent_readback() {
    use std::fs;
    use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
    let d = tempfile::tempdir().unwrap();
    let home = d.path().canonicalize().unwrap();
    let config = home.join(".config/repo-sync/repos.json");
    let job = home.join("Library/LaunchAgents/com.lennarddib.repo-sync.plist");
    let logs = home.join("Library/Logs/repo-sync");
    for p in [config.parent().unwrap(), job.parent().unwrap(), &logs] {
        fs::create_dir_all(p).unwrap();
    }
    let raw = r#"{"version":1,"repos":[{"id":"notes","path":"/private/example","branch":"main","commitMessage":"chore: save","remotes":[{"name":"origin","url":"git@example.com:secret/path"},{"name":"mirror","url":"https://example.com/hidden"}]}]}"#;
    let cfg = meshed_core::validate_config(serde_json::from_str(raw).unwrap()).unwrap();
    fs::write(&config, raw).unwrap();
    fs::write(
        &job,
        meshed_core::render_launch_agent(
            &home.join(".local/share/repo-sync/meshed"),
            &config,
            &home.join(".local/state/repo-sync"),
            &logs,
            &cfg,
        ),
    )
    .unwrap();
    for p in [config, job] {
        fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
    }
    let now = OffsetDateTime::now_utc();
    for (suffix, age, expected) in [("", 1, 6), (" verified", 25, 6), (" verified", 1, 0)] {
        let mut log = String::new();
        for minutes in [age + 15, age] {
            let date = (now - Duration::minutes(minutes)).format(&Rfc3339).unwrap();
            for event in [
                "origin fetch OK SHA",
                "mirror fetch OK SHA",
                &format!("origin OK SHA{suffix}"),
                &format!("mirror OK SHA{suffix}"),
            ] {
                log.push_str(&format!(
                    "{date} notes: {}\n",
                    event.replace("SHA", &"a".repeat(40))
                ));
            }
        }
        fs::write(logs.join("scheduler.log"), log).unwrap();
        let o = run(&home, &["status", "--require-healthy", "--json"]);
        assert_eq!(o.status.code(), Some(expected), "{o:?}");
        let s = String::from_utf8(o.stdout).unwrap();
        assert!(!s.contains("example.com") && !s.contains("secret/path"));
        let data = serde_json::from_str::<serde_json::Value>(&s).unwrap();
        let row = &data["data"]["scheduled"]["repositories"][0];
        assert_eq!(row["destinations"][0]["credential_source"], "host_ssh");
        assert_eq!(row["destinations"][1]["credential_source"], "host_git");
        assert_eq!(row["verified"], expected == 0);
        if suffix.is_empty() {
            assert_eq!(data["data"]["scheduled"]["aggregate"], "unverified");
            assert_eq!(row["state"], "unverified");
            let human = run(&home, &["status"]);
            let text = String::from_utf8(human.stdout).unwrap();
            assert!(text.contains("Unverified") && !text.contains("Synchronized"));
        }
    }
    let stamp = (now - Duration::minutes(1)).format(&Rfc3339).unwrap();
    let sha = "a".repeat(40);
    let good = fs::read_to_string(logs.join("scheduler.log")).unwrap();
    let failed = format!(
        "{stamp} notes: origin fetch OK {sha}\n{stamp} notes: mirror fetch OK {sha}\n{stamp} notes: origin FAILED: Permission denied (publickey).\n{stamp} notes: mirror FAILED: GH007: private.name\n"
    );
    for skip in [
        "Global sync lock occupied; skipped\n",
        "notes: sync lock occupied; skipped\n",
    ] {
        for prior in ["", failed.as_str()] {
            fs::write(logs.join("scheduler.log"), good.clone() + prior + skip).unwrap();
            let output = run(&home, &["status", "--json", "--require-healthy"]);
            assert_eq!(output.status.code(), Some(6));
            let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            let row = &payload["data"]["scheduled"]["repositories"][0];
            assert_eq!(row["skipped"], true);
            assert_eq!(row["reason"], "lock_occupied");
            for dest in row["destinations"].as_array().unwrap() {
                assert_eq!(dest["result"], "not_attempted");
                assert_eq!(dest["verified_this_run"], false);
                assert!(
                    dest["reason"].is_null()
                        && dest["next_step"].is_null()
                        && dest["provider_code"].is_null()
                );
                assert!(dest["delivered_at_ms"].is_number() && dest["verified_at_ms"].is_number());
            }
        }
    }
    for (failure, reason) in [
        ("GH007: private.name", "email_privacy_blocked"),
        ("Permission denied (publickey).", "authentication_failed"),
        ("push accepted, verification failed", "verification_failed"),
    ] {
        for failed in 0..2 {
            let mut first = format!(
                "{stamp} notes: origin fetch OK {sha}\n{stamp} notes: mirror fetch OK {sha}\n"
            );
            for (i, name) in ["origin", "mirror"].iter().enumerate() {
                let action = if i == failed {
                    format!("FAILED: {failure}")
                } else {
                    format!("OK {sha} verified")
                };
                first.push_str(&format!("{stamp} notes: {name} {action}\n"));
            }
            fs::write(logs.join("scheduler.log"), first).unwrap();
            let output = run(&home, &["status", "--json", "--require-healthy"]);
            assert_eq!(output.status.code(), Some(6));
            let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            let row = &payload["data"]["scheduled"]["repositories"][0];
            assert_eq!(row["state"], "blocked");
            assert_eq!(row["destinations"][failed]["reason"], reason);
            for dest in row["destinations"].as_array().unwrap() {
                assert_eq!(dest["verified_this_run"], false);
                assert!(dest["delivered_at_ms"].is_null() && dest["verified_at_ms"].is_null());
            }
        }
    }
    let mut log = String::new();
    for minutes in [16, 1] {
        let stamp = (now - Duration::minutes(minutes)).format(&Rfc3339).unwrap();
        for event in [
            "origin fetch OK SHA",
            "mirror fetch OK SHA",
            "origin OK SHA verified",
            "mirror FAILED: remote: error: GH007: private@example.org",
        ] {
            log.push_str(&format!(
                "{stamp} notes: {}\n",
                event.replace("SHA", &"a".repeat(40))
            ));
        }
    }
    fs::write(logs.join("scheduler.log"), log).unwrap();
    let result = run(&home, &["status", "--json", "--require-healthy"]);
    assert_eq!(result.status.code(), Some(6));
    let out = String::from_utf8(result.stdout).unwrap();
    assert!(!out.contains("private@example.org"));
    let data = serde_json::from_str::<serde_json::Value>(&out).unwrap();
    let rows = &data["data"]["scheduled"]["repositories"][0]["destinations"];
    assert_eq!(rows[0]["verified_this_run"], true);
    assert_eq!(rows[1]["verified_this_run"], false);
    assert_eq!(rows[1]["provider_code"], "GH007");
    assert_eq!(rows[1]["retryable_without_change"], false);
    if let Some(action) = rows[1]["next_step"].as_str() {
        assert!(action.contains("privacy"));
    } else {
        panic!("missing recovery step");
    }
}

#[test]
fn legacy_runtime_reports_missing_observer_without_assuming_admin() {
    let d = tempfile::tempdir().unwrap();
    let rt = d.path().join(".local/state/meshed");
    std::fs::create_dir_all(&rt).unwrap();
    std::fs::write(rt.join("admin.credential"), [0; 32]).unwrap();
    let o = run(d.path(), &["status", "--json", "--require-healthy"]);
    assert_eq!(o.status.code(), Some(6));
    let parsed: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(parsed["data"]["mode"], "daemon");
    assert_eq!(parsed["data"]["daemon"]["reason"], "observer_missing");
}
