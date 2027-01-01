use meshed_menu_bar::{menu::TrayAttention, scheduled::read_status};
use std::{fs, os::unix::fs::symlink, path::Path};
use tempfile::{TempDir, tempdir_in};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

fn fixture() -> (TempDir, OffsetDateTime) {
    let dir = tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
    let cfg = dir.path().join(".config/repo-sync");
    fs::create_dir_all(&cfg).unwrap();
    fs::create_dir_all(dir.path().join("Library/Logs/repo-sync")).unwrap();
    fs::write(cfg.join("repos.json"), r#"{"version":1,"repos":[{"id":"brain","path":"/private/example","branch":"main","commitMessage":"chore: save","remotes":[{"name":"origin","url":"/sensitive/url"},{"name":"mirror","url":"/other"}]}]}"#).unwrap();
    fs::File::options()
        .write(true)
        .open(cfg.join("repos.json"))
        .unwrap()
        .set_modified((OffsetDateTime::now_utc() - Duration::hours(2)).into())
        .unwrap();
    let home = dir.path();
    let cfg = cfg.join("repos.json");
    let job = home.join("Library/LaunchAgents/com.lennarddib.repo-sync.plist");
    fs::create_dir_all(job.parent().unwrap()).unwrap();
    let value =
        meshed_config::validate_config(serde_json::from_slice(&fs::read(&cfg).unwrap()).unwrap())
            .unwrap();
    let contents = meshed_config::render_launch_agent(
        &home.join(".local/share/repo-sync/meshed"),
        &cfg,
        &home.join(".local/state/repo-sync"),
        &home.join("Library/Logs/repo-sync"),
        &value,
    );
    fs::write(&job, contents).unwrap();
    fs::File::options()
        .write(true)
        .open(job)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    (dir, OffsetDateTime::now_utc() + Duration::seconds(1))
}
fn log(home: &Path) -> std::path::PathBuf {
    home.join("Library/Logs/repo-sync/scheduler.log")
}
fn history(t: OffsetDateTime, results: &str) -> String {
    let previous = cycle(
        t - Duration::minutes(15),
        "origin FAILED: rejected\nmirror FAILED: rejected",
    );
    previous + &cycle(t, results)
}

fn cycle(t: OffsetDateTime, results: &str) -> String {
    let date = t.format(&Rfc3339).unwrap();
    format!(
        "origin fetch OK SHA\nmirror fetch OK SHA\norigin merge already incorporated SHA\n{results}"
    )
    .lines()
    .map(|l| format!("{date} brain: {}\n", l.replace("SHA", &"a".repeat(40))))
    .collect()
}
const OK: &str = "origin OK SHA verified\nmirror OK SHA verified";
const PUSH_ONLY: &str = "origin OK SHA\nmirror OK SHA";
#[test]
fn same_run_delivery_and_partial_preserve_history_without_log_details() {
    let (dir, t) = fixture();
    let h = dir.path();
    let ok = history(t, OK);
    fs::write(log(h), &ok).unwrap();
    let s = read_status(h, t);
    assert!(s.scheduled && s.connected);
    assert_eq!(s.aggregate, "Synchronized");
    assert_eq!(s.repositories[0].name, "Brain");
    assert_eq!(s.repositories[0].destinations.len(), 2);
    let next = t + Duration::minutes(15);
    fs::write(
        log(h),
        ok + &cycle(next, "origin OK SHA\nmirror FAILED: sensitive text")
            + "private error details\n",
    )
    .unwrap();
    let s = read_status(h, next);
    assert_eq!(s.aggregate, "Partial");
    assert_eq!(s.tray_attention, TrayAttention::Current);
    let mirror = s.repositories[0]
        .destinations
        .iter()
        .find(|d| d.name == "mirror")
        .unwrap();
    assert_eq!(mirror.outcome, "Failed");
    assert_eq!(mirror.verified_at_ms, mirror.delivered_at_ms);
    assert!(mirror.has_verification);
    assert_eq!(
        mirror.delivered_at_ms,
        Some((t.unix_timestamp_nanos() / 1_000_000) as i64)
    );
    let payload = serde_json::to_string(&s).unwrap();
    for secret in ["private", "sensitive", "aaaaaaa"] {
        assert!(!payload.contains(secret));
    }
}
#[test]
fn fetch_failure_and_incomplete_cycles_do_not_reuse_previous_success() {
    let (dir, t) = fixture();
    let h = dir.path();
    let ok = history(t, OK);
    for last in [
        "origin fetch OK SHA",
        "origin OK SHA",
        "origin OK SHA\nmirror OK bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "origin OK SHA\nmirror OK malformed",
    ] {
        fs::write(log(h), ok.clone() + &cycle(t, last)).unwrap();
        assert_ne!(read_status(h, t).aggregate, "Synchronized", "{last}");
    }
    fs::write(log(h), ok.clone() + cycle(t, OK).trim_end()).unwrap();
    assert_ne!(read_status(h, t).aggregate, "Synchronized");
    let failed = cycle(t, "mirror fetch FAILED: Git error\nFAILED: Fetch failed");
    fs::write(log(h), ok + &failed).unwrap();
    let s = read_status(h, t);
    assert_eq!(s.aggregate, "Blocked");
    assert!(
        s.repositories[0]
            .destinations
            .iter()
            .any(|d| d.reason == Some("fetch failed"))
    );
}
#[test]
fn expired_future_missing_and_symlinked_reports_are_never_current() {
    let (dir, t) = fixture();
    let h = dir.path();
    assert_eq!(read_status(h, t).aggregate, "Unavailable");
    fs::write(log(h), history(t, OK)).unwrap();
    for now in [t + Duration::minutes(21), t - Duration::minutes(1)] {
        let s = read_status(h, now);
        assert_eq!(s.aggregate, "Unavailable");
        assert!(s.repositories[0].stale);
    }
    let old = h.join("old");
    fs::rename(log(h), &old).unwrap();
    symlink(old, log(h)).unwrap();
    assert_eq!(read_status(h, t).aggregate, "Unavailable");
    fs::write(h.join(".config/repo-sync/repos.json"), "{}").unwrap();
    assert!(!read_status(h, t).connected);
}

#[test]
fn damaged_or_superseded_evidence_cannot_extend_success() {
    let (dir, t) = fixture();
    let h = dir.path();
    let later = (t + Duration::minutes(30)).format(&Rfc3339).unwrap();
    let extra = format!(
        "{later} brain: mirror merge already incorporated {}\n",
        "b".repeat(40)
    );
    fs::write(log(h), history(t, OK) + &extra).unwrap();
    assert_ne!(
        read_status(h, t + Duration::minutes(31)).aggregate,
        "Synchronized"
    );
    for suffix in [
        "malformed report\n",
        "2026-01-01T10:00:00Z different: FAILED: error\n",
        "",
    ] {
        let path = log(h);
        fs::write(&path, history(t, OK) + suffix).unwrap();
        if suffix.is_empty() {
            let error = path.with_file_name("scheduler-error.log");
            fs::write(&error, "brain: FAILED: private details\n").unwrap();
            fs::File::options()
                .write(true)
                .open(error)
                .unwrap()
                .set_modified((t + Duration::seconds(1)).into())
                .unwrap();
        }
        let model = read_status(h, t + Duration::seconds(2));
        assert_eq!(model.aggregate, "Unavailable");
        assert!(model.repositories[0].stale);
    }
    fs::write(log(h), history(t + Duration::minutes(15), OK)).unwrap();
    assert_eq!(
        read_status(h, t + Duration::minutes(15)).aggregate,
        "Synchronized"
    );
}
#[tokio::test]
async fn wake_rereads_replaced_log_and_preserves_generation() {
    use meshed_menu_bar::{scheduled::run, status::FeedState};
    use tokio::sync::mpsc;
    let (dir, t) = fixture();
    let h = dir.path();
    let (wake, rx) = mpsc::channel(1);
    let (tx, mut results) = mpsc::channel(1);
    let token = tokio_util::sync::CancellationToken::new();
    let task = tokio::spawn(run(h.into(), rx, tx, token.clone()));
    let initial = results.recv().await.unwrap();
    assert!(matches!(initial.state,FeedState::Scheduled(m) if m.aggregate=="Unavailable"));
    fs::write(log(h), history(t - Duration::seconds(1), OK)).unwrap();
    wake.send(3).await.unwrap();
    let fresh = tokio::time::timeout(std::time::Duration::from_secs(3), results.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fresh.generation, 3);
    assert!(matches!(fresh.state,FeedState::Scheduled(m) if m.aggregate=="Synchronized"));
    token.cancel();
    task.await.unwrap();
}

#[test]
fn failure_before_fetch_after_config_change_is_blocked() {
    let (dir, t) = fixture();
    let old = cycle(t - Duration::days(1), OK);
    let stamp = t.format(&Rfc3339).unwrap();
    fs::write(
        log(dir.path()),
        format!("{old}{stamp} brain: FAILED: preflight\n"),
    )
    .unwrap();
    let s = read_status(dir.path(), t);
    assert_eq!(s.aggregate, "Blocked");
    assert!(
        s.repositories[0]
            .destinations
            .iter()
            .all(|d| d.delivered_at_ms.is_none())
    );
}

#[test]
fn failed_first_push_waits_for_second_result() {
    let (dir, t) = fixture();
    for (result, expected) in [
        ("origin FAILED: rejected", "Pending"),
        ("origin FAILED: rejected\nmirror OK SHA", "Partial"),
        (
            "origin FAILED: rejected\nmirror FAILED: rejected",
            "Blocked",
        ),
    ] {
        fs::write(log(dir.path()), history(t, result)).unwrap();
        let s = read_status(dir.path(), t);
        assert_eq!(s.aggregate, expected);
    }
}

#[test]
fn invalid_cycle_cannot_replace_delivery_history() {
    let (dir, t) = fixture();
    let now = t + Duration::minutes(15);
    let bad = cycle(t + Duration::days(1), OK);
    let failure = cycle(now, "origin OK SHA\nmirror FAILED: rejected");
    fs::write(log(dir.path()), history(t, OK) + &bad + &failure).unwrap();
    let s = read_status(dir.path(), now);
    assert_eq!(s.aggregate, "Partial");
    assert_eq!(
        s.repositories[0].destinations[1].delivered_at_ms,
        Some((t.unix_timestamp_nanos() / 1_000_000) as i64)
    );
}

#[test]
fn standalone_failure_does_not_inherit_the_previous_push_error() {
    let (dir, t) = fixture();
    let partial = history(t, "origin OK SHA\nmirror FAILED: rejected");
    let later = t + Duration::minutes(15);
    let stamp = later.format(&Rfc3339).unwrap();
    fs::write(
        log(dir.path()),
        format!("{partial}{stamp} brain: FAILED: preflight\n"),
    )
    .unwrap();
    let s = read_status(dir.path(), later);
    assert_eq!(s.aggregate, "Blocked");
    assert!(
        s.repositories[0]
            .destinations
            .iter()
            .all(|d| d.reason.is_none())
    );
}

#[test]
fn incomplete_line_never_establishes_a_delivery() {
    let (dir, t) = fixture();
    fs::write(log(dir.path()), history(t, OK).trim_end()).unwrap();
    let s = read_status(dir.path(), t);
    assert_eq!(s.aggregate, "Unavailable");
    assert_eq!(s.repositories[0].destinations[1].delivered_at_ms, None);
}

#[test]
fn same_id_manual_runs_do_not_change_scheduled_reports() {
    let (dir, t) = fixture();
    let h = dir.path();
    let config = fs::read_to_string(h.join(".config/repo-sync/repos.json")).unwrap();
    fs::write(
        h.join("trial.json"),
        config
            .replace("/sensitive/url", "/trial")
            .replace("/other", "/trial-copy"),
    )
    .unwrap();
    let manual = log(h).with_file_name("brain.log");
    fs::write(&manual, history(t, OK)).unwrap();
    assert_eq!(read_status(h, t).aggregate, "Unavailable");
    fs::write(log(h), history(t, OK)).unwrap();
    let next = t + Duration::minutes(1);
    fs::write(
        manual,
        format!(
            "{} brain: FAILED: dry run preflight\n",
            next.format(&Rfc3339).unwrap()
        ),
    )
    .unwrap();
    let s = read_status(h, next);
    assert_eq!(s.aggregate, "Synchronized");
    assert_eq!(
        s.repositories[0].oldest_delivered_at_ms,
        Some((t.unix_timestamp_nanos() / 1_000_000) as i64)
    );
}

#[test]
fn log_tail_preserves_a_complete_first_line_at_boundary() {
    let (dir, t) = fixture();
    let mut report = history(t, OK);
    let insert = report.find("origin merge ").unwrap() + "origin merge ".len();
    report.insert_str(insert, &"x".repeat(64 * 1024 - report.len()));
    fs::write(log(dir.path()), format!("prior line\n{report}")).unwrap();
    assert_eq!(read_status(dir.path(), t).aggregate, "Synchronized");
}

#[test]
fn scheduled_output_names_cannot_be_used_as_repository_reports() {
    let (dir, t) = fixture();
    let h = dir.path();
    let path = h.join(".config/repo-sync/repos.json");
    let config = fs::read_to_string(&path).unwrap();
    for reserved in ["scheduler", "scheduler-error"] {
        fs::write(&path, config.replace("brain", reserved)).unwrap();
        fs::write(log(h), history(t, OK).replace("brain", reserved)).unwrap();
        assert_eq!(read_status(h, t).aggregate, "Unavailable");
    }
}
#[test]
fn a_lock_skip_is_attributed_to_the_skipped_repository() {
    let (dir, t) = fixture();
    let h = dir.path();
    let path = h.join(".config/repo-sync/repos.json");
    let mut config: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut second = config["repos"][0].clone();
    second["id"] = "agents".into();
    second["path"] = "/private/other".into();
    config["repos"].as_array_mut().unwrap().push(second);
    fs::write(&path, config.to_string()).unwrap();
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified((t - Duration::hours(2)).into())
        .unwrap();
    fs::write(
        log(h),
        history(t, OK)
            + &history(t, OK).replace("brain", "agents")
            + "brain: sync lock occupied; skipped\n",
    )
    .unwrap();
    let rows = read_status(h, t).repositories;
    assert!(
        rows.iter()
            .any(|r| r.name == "Agents" && r.state == "Synchronized")
    );
    assert!(rows.iter().any(|r| r.name == "Brain" && r.stale));
}
#[test]
fn a_configuration_edit_during_a_cycle_waits_for_a_fresh_cycle() {
    let (dir, t) = fixture();
    let h = dir.path();
    let cfg = h.join(".config/repo-sync/repos.json");
    fs::File::options()
        .write(true)
        .open(cfg)
        .unwrap()
        .set_modified((t - Duration::seconds(1)).into())
        .unwrap();
    let t = t + Duration::minutes(40);
    let first = cycle(t, OK);
    fs::write(log(h), &first).unwrap();
    let report = read_status(h, t);
    assert_eq!(report.aggregate, "Unavailable");
    assert!(
        report.repositories[0]
            .destinations
            .iter()
            .all(|d| d.delivered_at_ms.is_none())
    );
    let next = t + Duration::minutes(15);
    fs::write(log(h), first + &cycle(next, OK)).unwrap();
    assert_eq!(read_status(h, next).aggregate, "Synchronized");
}

#[test]
fn custom_job_and_truncated_other_row_never_supply_success() {
    let (dir, t) = fixture();
    let h = dir.path();
    let job = h.join("Library/LaunchAgents/com.lennarddib.repo-sync.plist");
    fs::write(log(h), history(t, OK)).unwrap();
    let original = fs::read_to_string(&job).unwrap();
    fs::write(&job, original.replace("repos.json", "trial.json")).unwrap();
    fs::File::options()
        .write(true)
        .open(&job)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    assert!(!read_status(h, t).connected);
    fs::write(&job, original).unwrap();
    fs::File::options()
        .write(true)
        .open(job)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    fs::write(
        log(h),
        history(t, OK) + "brain: sync lock occupied; skipped\n",
    )
    .unwrap();
    let skipped = read_status(h, t);
    assert!(skipped.repositories[0].stale);
    assert!(
        skipped.repositories[0]
            .destinations
            .iter()
            .all(|d| d.delivered_at_ms.is_some())
    );
    fs::write(
        log(h),
        history(t, OK) + &history(t, OK).replace("brain", "agents") + "2026-01-01T10:00:00Z brain:",
    )
    .unwrap();
    assert_eq!(read_status(h, t).aggregate, "Unavailable");
}

#[test]
fn offline_evidence_matches_the_menu_and_contains_no_raw_logs_or_paths() {
    use meshed_client::scheduled::{Problem, read};
    use meshed_protocol::{AggregateStateV1, DeliveryResultV1};
    let (dir, now) = fixture();
    let home = dir.path();
    let previous = now - Duration::minutes(15);
    let output =
        history(previous, OK) + &cycle(now, "origin OK SHA\nmirror FAILED: sensitive text");
    fs::write(log(home), &output).unwrap();
    let evidence = read(home, now).unwrap();
    assert_eq!(evidence.aggregate, AggregateStateV1::Partial);
    let row = &evidence.repositories[0];
    assert_eq!(row.repository_id.0, "brain");
    assert_eq!(row.state, AggregateStateV1::Partial);
    assert_eq!(row.destinations[0].result, DeliveryResultV1::Delivered);
    let mirror = &row.destinations[1];
    assert_eq!(mirror.target_id.0, "mirror");
    assert_eq!(mirror.result, DeliveryResultV1::Failed);
    assert_eq!(mirror.reason, Some(Problem::DeliveryFailed));
    let menu = read_status(home, now);
    assert_eq!(menu.aggregate, "Partial");
    assert_eq!(
        menu.repositories[0].destinations[1].delivered_at_ms,
        mirror.delivered_at_ms
    );
    assert_eq!(
        mirror.delivered_at_ms,
        Some((previous.unix_timestamp_nanos() / 1_000_000) as i64)
    );
    let facts = format!("{evidence:?}");
    for secret in ["private", "sensitive", "aaaaaaa"] {
        assert!(!facts.contains(secret));
    }
    assert_eq!(fs::read_to_string(log(home)).unwrap(), output);
    fs::write(home.join(".config/repo-sync/repos.json"), "{}").unwrap();
    assert!(read(home, now).is_none());
}

#[test]
fn scheduled_diagnostics_separate_acceptance_verification_and_skips() {
    use meshed_client::scheduled::read;
    let (dir, t) = fixture();
    let h = dir.path();
    let report = |text: &str| {
        fs::write(log(h), text).unwrap();
        read(h, t).unwrap().repositories.remove(0)
    };
    let old = history(t, PUSH_ONLY);
    let row = report(&old);
    assert!(row.destinations[0].delivered_at_ms.is_some());
    assert_eq!(row.destinations[0].verified_at_ms, None);
    let good = history(t, OK);
    let menu = read_status(h, t);
    assert_eq!(menu.aggregate, "Unverified");
    assert_eq!(menu.repositories[0].state, "Unverified");
    assert_eq!(menu.attention_count, Some(1));
    assert_eq!(menu.tray_attention, TrayAttention::Current);
    let row = report(&good);
    assert_eq!(row.diagnostic, None);
    assert_eq!(read_status(h, t).aggregate, "Synchronized");
    let verified = row.destinations[0].verified_at_ms.unwrap();
    let menu = read_status(h, t);
    assert_eq!(menu.attention_count, Some(0));
    assert_eq!(menu.tray_attention, TrayAttention::None);
    assert_eq!(menu.repositories[0].oldest_verified_at_ms, Some(verified));
    assert!(menu.repositories[0].destinations[0].has_verification);
    assert_eq!(
        menu.repositories[0].destinations[0].verified_at_ms,
        Some(verified)
    );
    let later = report(&(good.clone() + &cycle(t, PUSH_ONLY)));
    for destination in later.destinations {
        assert_eq!(destination.transport, "local_or_other");
        assert_eq!(destination.verified_at_ms, None);
    }
    for skip in [
        "Global sync lock occupied; skipped\n",
        "brain: sync lock occupied; skipped\n",
    ] {
        let failed = cycle(
            t,
            "origin FAILED: Permission denied (publickey).\nmirror FAILED: GH007: private.name",
        );
        for previous in ["", failed.as_str()] {
            let row = report(&(good.clone() + previous + skip));
            assert!(row.skipped);
            assert_eq!(row.diagnostic, Some("lock_occupied"));
            let menu = read_status(h, t);
            assert_eq!(menu.aggregate, "Unavailable");
            for (dest, view) in row
                .destinations
                .iter()
                .zip(&menu.repositories[0].destinations)
            {
                assert_eq!(dest.result, meshed_protocol::DeliveryResultV1::NotAttempted);
                assert!(dest.reason.is_none() && dest.diagnostic.is_none());
                assert_eq!(view.outcome, "Not attempted");
                assert_eq!(view.reason, Some("sync skipped, lock occupied"));
                assert_eq!(view.delivered_at_ms, Some(verified));
                assert_eq!(view.verified_at_ms, Some(verified));
            }
        }
    }
    let partial = good.clone()
        + &cycle(
            t,
            "origin OK SHA verified\nmirror FAILED: push accepted, verification failed",
        );
    let row = report(&partial);
    assert_eq!(row.destinations[1].diagnostic, Some("verification_failed"));
    assert_eq!(row.destinations[1].verified_at_ms, Some(verified));
    assert_eq!(read_status(h, t).aggregate, "Partial");
    let row = report(&history(
        t,
        "origin FAILED: Permission denied (publickey).\nmirror FAILED: Git push failed (1): remote: error: GH007: private.name",
    ));
    assert_eq!(
        row.destinations[0].diagnostic,
        Some("authentication_failed")
    );
    assert_eq!(
        row.destinations[1].diagnostic,
        Some("email_privacy_blocked")
    );
    assert!(!format!("{row:?}").contains("private.name"));
    let row = report(&cycle(t, OK));
    assert_eq!(row.diagnostic, Some("waiting_for_second_cycle"));
}

#[test]
fn viewer_identifies_authentication_privacy_signing_and_readback_without_raw_errors() {
    let (dir, t) = fixture();
    let h = dir.path();
    for (event, expected) in [
        (
            "origin FAILED: Permission denied (publickey). secret",
            "authentication failed",
        ),
        ("origin FAILED: GH007: secret", "email privacy blocked push"),
        (
            "origin FAILED: push accepted, verification failed",
            "push accepted, branch verification failed",
        ),
        (
            "FAILED: Git commit failed (128): error: gpg failed to sign the data secret",
            "commit signing failed",
        ),
    ] {
        fs::write(log(h), history(t, event)).unwrap();
        let model = read_status(h, t);
        assert_eq!(model.repositories[0].destinations[0].reason, Some(expected));
        assert!(!serde_json::to_string(&model).unwrap().contains("secret"));
    }
}

#[test]
fn old_push_is_unverified_and_required_fetch_skips_only_the_other_destination() {
    let (dir, now) = fixture();
    let home = dir.path();
    let old = history(now, PUSH_ONLY);
    fs::write(log(home), &old).unwrap();
    let menu = read_status(home, now);
    assert_eq!(menu.repositories[0].destinations[0].outcome, "Unverified");
    assert_eq!(menu.repositories[0].oldest_verified_at_ms, None);
    assert!(!menu.repositories[0].destinations[0].has_verification);
    assert_eq!(menu.repositories[0].destinations[0].verified_at_ms, None);
    let stamp = now.format(&Rfc3339).unwrap();
    for (prior, failed) in [("", 0), ("", 1), (old.as_str(), 0), (old.as_str(), 1)] {
        let mut output = prior.to_owned();
        for (i, name) in ["origin", "mirror"].iter().enumerate() {
            let action = if i == failed {
                "FAILED: Permission denied (publickey).".to_owned()
            } else {
                format!("OK {}", "a".repeat(40))
            };
            output.push_str(&format!("{stamp} brain: {name} fetch {action}\n"));
        }
        output.push_str(&format!("{stamp} brain: FAILED: Fetch failed\n"));
        fs::write(log(home), output).unwrap();
        let data = meshed_client::scheduled::read(home, now).unwrap();
        let row = &data.repositories[0].destinations;
        assert_eq!(data.aggregate, meshed_protocol::AggregateStateV1::Blocked);
        if prior.is_empty() {
            assert!(
                row.iter()
                    .all(|d| d.delivered_at_ms.is_none() && d.verified_at_ms.is_none())
            );
        }
        assert_eq!(row[failed].diagnostic, Some("authentication_failed"));
        assert_eq!(row[1 - failed].diagnostic, Some("skipped_required_fetch"));
        let menu = read_status(home, now);
        assert_eq!(
            menu.repositories[0].destinations[1 - failed].reason,
            Some("push skipped, required fetch failed")
        );
    }
}

#[test]
fn multiline_failure_details_apply_only_to_their_own_event() {
    let (dir, t) = fixture();
    let h = dir.path();
    for (event, code, label) in [
        (
            "origin FAILED: Git push failed (1): remote: progress\nremote: error: GH007: private.name",
            "email_privacy_blocked",
            "email privacy blocked push",
        ),
        (
            "origin FAILED: Git push failed (128): details\ngit@host: Permission denied (publickey). private.name",
            "authentication_failed",
            "authentication failed",
        ),
        (
            "FAILED: Git commit failed (128): details\nerror: gpg failed to sign the data private.name",
            "signing_failed",
            "commit signing failed",
        ),
    ] {
        let (first, continuation) = event.split_once('\n').unwrap();
        let mut output = history(t, first) + continuation + "\n";
        if event.starts_with("origin") {
            output.push_str(&format!(
                "{} brain: mirror FAILED: rejected\n",
                t.format(&Rfc3339).unwrap()
            ));
        }
        fs::write(log(h), output).unwrap();
        let data = meshed_client::scheduled::read(h, t).unwrap();
        let repo = &data.repositories[0];
        assert_eq!(
            repo.diagnostic.or(repo.destinations[0].diagnostic),
            Some(code)
        );
        if event.starts_with("origin") {
            assert_eq!(repo.destinations[1].diagnostic, Some("delivery_failed"));
        }
        let menu = read_status(h, t);
        assert_eq!(menu.repositories[0].destinations[0].reason, Some(label));
        assert!(
            !serde_json::to_string(&menu)
                .unwrap()
                .contains("private.name")
        );
    }
}

#[test]
fn first_cycle_push_failures_explain_each_destination_without_positive_evidence() {
    let (dir, t) = fixture();
    let h = dir.path();
    for (failure, code, label) in [
        (
            "GH007: private.name",
            "email_privacy_blocked",
            "email privacy blocked push",
        ),
        (
            "Permission denied (publickey).",
            "authentication_failed",
            "authentication failed",
        ),
        (
            "push accepted, verification failed",
            "verification_failed",
            "push accepted, branch verification failed",
        ),
    ] {
        for failed in 0..2 {
            let results = ["origin", "mirror"]
                .iter()
                .enumerate()
                .map(|(i, name)| {
                    if i == failed {
                        format!("{name} FAILED: {failure}")
                    } else {
                        format!("{name} OK SHA verified")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            let first = cycle(t, &results);
            fs::write(log(h), &first).unwrap();
            let evidence = meshed_client::scheduled::read(h, t).unwrap();
            let row = &evidence.repositories[0];
            assert_eq!(row.destinations[failed].diagnostic, Some(code));
            assert!(row.destinations.iter().all(|d| d.delivered_at_ms.is_none()
                && d.verified_at_ms.is_none()
                && d.result != meshed_protocol::DeliveryResultV1::Delivered));
            let menu = read_status(h, t);
            assert_eq!(menu.aggregate, "Blocked");
            assert_eq!(
                menu.repositories[0].destinations[failed].reason,
                Some(label)
            );
            assert_eq!(menu.tray_attention, TrayAttention::Current);
            fs::write(log(h), first + &cycle(t, OK)).unwrap();
            assert_eq!(read_status(h, t).aggregate, "Synchronized");
        }
    }
}

#[test]
fn journal_preserves_verified_history_after_large_failure_without_granting_success() {
    use meshed_client::scheduled::{config_revision, read};
    use serde_json::json;
    let (dir, now) = fixture();
    let h = dir.path();
    let previous = now - Duration::minutes(30);
    let at = (previous.unix_timestamp_nanos() / 1_000_000) as i64;
    let revision = config_revision(&fs::read(h.join(".config/repo-sync/repos.json")).unwrap());
    let receipt = |revision: &str, scheduled: bool, at: i64| {
        let destination = json!({"fetch":"fetched","push_accepted":true,"delivery":"verified","verified_at_ms":at});
        json!({"schema":"mesh.run.v1","source":"brain","run_id":"cli-5-1234","writer_version":"0.3.2",
            "scheduled_output":scheduled,"config_revision":revision,"observed_at_ms":at,
            "outcome":"verified","destinations":{"origin":destination,"mirror":destination}}).to_string() + "\n"
    };
    let journal = log(h).with_file_name("mesh-runs.jsonl");
    let stamp = now.format(&Rfc3339).unwrap();
    let failure = format!(
        "{stamp} brain: origin fetch FAILED: Git failure\n{}{stamp} brain: mirror fetch FAILED: Git failure\n{stamp} brain: FAILED: Fetch failed\n",
        "remote: progress\n".repeat(5000)
    );
    let output = history(previous, OK) + &failure;
    fs::write(log(h), &output).unwrap();
    fs::write(
        &journal,
        receipt("different", true, at)
            + &receipt(&revision, false, at)
            + &receipt(&revision, true, at + 3600000),
    )
    .unwrap();
    let without_history = read(h, now).unwrap();
    assert!(
        without_history.repositories[0]
            .destinations
            .iter()
            .all(|d| d.verified_at_ms.is_none())
    );

    fs::write(&journal, receipt(&revision, true, at)).unwrap();
    let recovered = read(h, now).unwrap();
    assert!(!recovered.repositories[0].verified());
    let menu = read_status(h, now);
    assert_eq!(menu.aggregate, "Blocked");
    assert_eq!(menu.repositories[0].oldest_verified_at_ms, Some(at));
    for d in &recovered.repositories[0].destinations {
        assert_eq!(d.verified_at_ms, Some(at));
        assert_eq!(d.delivered_at_ms, Some(at));
        assert!(!d.verified());
    }

    // Even a receipt at the exact time of a push-only event cannot verify it.
    fs::write(
        &journal,
        receipt(
            &revision,
            true,
            (now.unix_timestamp_nanos() / 1_000_000) as i64,
        ),
    )
    .unwrap();
    fs::write(log(h), output + &history(now, PUSH_ONLY)).unwrap();
    assert_eq!(read_status(h, now).aggregate, "Unverified");
    assert!(
        read(h, now).unwrap().repositories[0]
            .destinations
            .iter()
            .all(|d| d.verified_at_ms.is_none())
    );
}

#[test]
fn stale_reports_retain_specific_destination_failures() {
    let (dir, t) = fixture();
    for (failure, reason) in [
        (
            "Permission denied (publickey). secret",
            "authentication failed",
        ),
        ("GH007: secret", "email privacy blocked push"),
        (
            "push accepted, verification failed",
            "push accepted, branch verification failed",
        ),
    ] {
        let events = format!("origin OK SHA verified\nmirror FAILED: {failure}");
        fs::write(log(dir.path()), history(t, &events)).unwrap();
        let stale = read_status(dir.path(), t + Duration::minutes(21));
        assert_eq!(stale.aggregate, "Unavailable");
        let row = &stale.repositories[0];
        let mirror = &row.destinations[1];
        assert!(row.stale && mirror.stale);
        assert_eq!(mirror.outcome, "Failed");
        assert_eq!(mirror.reason, Some(reason));
        assert!(!serde_json::to_string(&stale).unwrap().contains("secret"));
    }
}
