use crate::{
    daemon,
    output::{Failure, Record, write_record},
};
use meshed_protocol::AggregateStateV1;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

pub(crate) fn fingerprint(path: &Path) -> Option<String> {
    if path.canonicalize().ok()? != path {
        return None;
    }
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let m = f.metadata().ok()?;
    if !m.is_file()
        || m.mode() & 0o022 != 0
        || ![0, unsafe { libc::geteuid() }].contains(&m.uid())
        || m.len() > 256 * 1024 * 1024
    {
        return None;
    }
    let mut h = Sha256::new();
    let mut b = [0u8; 16384];
    let mut left = m.len();
    while left > 0 {
        let n = f.read(&mut b).ok()?;
        if n == 0 {
            return None;
        }
        left = left.checked_sub(n as u64)?;
        h.update(&b[..n]);
    }
    Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

pub async fn inspect(kind: &'static str, args: &[OsString]) -> Result<u8, String> {
    let json_mode = args.iter().any(|a| a == "--json");
    let require = args.iter().any(|a| a == "--require-healthy");
    if args.len() != usize::from(json_mode) + usize::from(require) {
        return Ok(Failure::input("Use --json or --require-healthy once each.").report(json_mode));
    }
    let Some(home) = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .and_then(|p| p.canonicalize().ok())
    else {
        return Ok(Failure::input("Set HOME to an existing absolute directory.").report(json_mode));
    };
    let present = |p: &Path| {
        !p.symlink_metadata()
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    };
    let scheduled = present(&home.join(".config/repo-sync/repos.json"))
        || present(&home.join("Library/LaunchAgents/com.lennarddib.repo-sync.plist"));
    let current = home.join(".local/share/mesh/runtime");
    let previous = home.join(".local/state/meshed");
    let initialized = present(&current) || present(&home.join(".local/share/mesh/registry.json"));
    let legacy =
        present(&previous.join("daemon.sock")) || present(&previous.join("admin.credential"));
    let managed = initialized || legacy;
    let runtime = if initialized { current } else { previous };
    let mode = match (scheduled, managed) {
        (true, true) => "mixed",
        (true, false) => "scheduled",
        (false, true) => "daemon",
        _ => "unconfigured",
    };
    let mut human = format!("Mesh {} · {mode}", env!("CARGO_PKG_VERSION"));
    let mut healthy = scheduled || managed;
    let mut job = Value::Null;
    let mut daemon_status = Value::Null;
    let mut steps = Vec::new();
    if scheduled {
        if let Some(obs) = meshed_client::scheduled::read(&home, time::OffsetDateTime::now_utc()) {
            let aggregate = if obs.unverified() {
                json!("unverified")
            } else {
                json!(obs.aggregate)
            };
            let mut rows = vec![];
            for repo in obs.repositories {
                let verified = repo.verified();
                let state = if repo.unverified() {
                    human.push_str(&format!(
                        "\n{}  Unverified (push only)",
                        repo.repository_id.0
                    ));
                    json!("unverified")
                } else {
                    human.push_str(&format!("\n{}  {:?}", repo.repository_id.0, repo.state));
                    json!(repo.state)
                };
                healthy &= verified;
                let dst = repo.destinations.map(|d| {
                    let source = match d.transport {
                        "ssh" if obs.pinned_agent => "configured_agent",
                        "ssh" => "host_ssh",
                        "https" => "host_git",
                        _ => "unknown",
                    };
                    let action=d.diagnostic.map(|reason| {
                        human.push_str(&format!("  {} {reason}", d.target_id.0));
                        match reason {
                            "email_privacy_blocked" => "Review commit authorship and GitHub email privacy (GH007).",
                            "authentication_failed" => "Verify the selected transport identity for this destination.",
                            "verification_failed" => "Compare the remote branch tip with the intended commit before retrying.",
                            "skipped_required_fetch" => "Resolve the other destination's fetch failure before retrying.",
                            _ => "Inspect the failed stage in the local job log.",
                        }
                    });
                    if let Some(action)=action && !steps.contains(&action) {steps.push(action);}
                    let current=d.verified() && !repo.skipped && repo.state!=AggregateStateV1::Unavailable;
                    let retry=match d.diagnostic{
                        Some("email_privacy_blocked"|"authentication_failed"|"signing_failed"|"skipped_required_fetch")=>Some(false),
                        _=>None,
                    };
                    json!({
                        "target_id":d.target_id, "transport":d.transport,
                        "credential_source":source, "result":d.result,
                        "reason":d.diagnostic, "delivered_at_ms":d.delivered_at_ms,
                        "verified_this_run":current, "next_step":action,
                        "provider_code":(d.diagnostic==Some("email_privacy_blocked")).then_some("GH007"),
                        "retryable_without_change":retry,
                        "verified_at_ms":d.verified_at_ms
                    })
                });
                if let Some(reason) = repo.diagnostic {
                    human.push_str(&format!("  {reason}"));
                }
                rows.push(json!({
                    "repository_id":repo.repository_id, "state":state,
                    "skipped":repo.skipped, "reason":repo.diagnostic,
                    "verified":verified, "destinations":dst
                }));
            }
            healthy &= !rows.is_empty();
            job = json!({
                "aggregate":aggregate, "repositories":rows,
                "pinned_agent":obs.pinned_agent,"latest_receipt":obs.run
            });
            if !healthy {
                steps.push("Check scheduled failures and require fresh branch readback on both destinations.")
            }
        } else {
            healthy = false;
            steps.push(
                "Check the scheduled configuration and LaunchAgent against the installed writer.",
            );
            job = json!({"aggregate":"unavailable","reason":"scheduled_evidence_unavailable"});
        }
    }
    if initialized && legacy {
        healthy = false;
        steps.push("Both default runtime locations contain Mesh state. Inspect each explicitly before changing services.");
    }
    if managed
        && !present(&runtime.join("observer.credential"))
        && present(&runtime.join("admin.credential"))
    {
        healthy = false;
        steps.push("This runtime lacks an observer. Inspect a trusted legacy runtime explicitly with mesh status show --runtime DIR.");
        daemon_status = json!({"reason":"observer_missing"});
    } else if managed {
        match daemon::inventory_status(&runtime).await {
            Ok(r) => {
                human.push_str(&format!("\n{}", r.human));
                if r.data["aggregate"] != "synchronized"
                    || r.data["any_paused"] != false
                    || r.data["stale"] != false
                    || r.data["repositories"].as_array().is_none_or(|rows| {
                        rows.is_empty() || rows.iter().any(|row| row["stale"] != false)
                    })
                {
                    healthy = false;
                    steps.push("Inspect paused or pending sources in daemon status.");
                }
                daemon_status = r.data;
            }
            Err(e) => {
                healthy = false;
                steps.push(e.next);
                daemon_status = json!({"reason":e.code});
            }
        }
    }
    if !scheduled && !managed {
        steps.push("Run mesh init to prepare a new folder runtime.")
    }
    let mut binaries = Value::Null;
    let mut viewer = Value::Null;
    if kind == "doctor" {
        viewer = crate::viewer::inspect(&home);
        if viewer["duplicate"] == true {
            healthy = false;
            steps.push("Check duplicate Mesh menu viewers before updating the app.");
        }
        if viewer["copies"].as_array().is_some_and(|copies| {
            copies.iter().any(|app| {
                app["source_version"]
                    .as_str()
                    .is_some_and(|v| v != env!("CARGO_PKG_VERSION"))
            })
        }) {
            healthy = false;
            steps.push("The menu app and CLI were built from different source versions.");
        }
        let exe = std::env::current_exe()
            .ok()
            .and_then(|p| p.canonicalize().ok());
        let hash = |name: &str| {
            exe.as_ref()
                .and_then(|p| fingerprint(&p.with_file_name(name)))
        };
        let writer = scheduled
            .then(|| fingerprint(&home.join(".local/share/repo-sync/meshed")))
            .flatten();
        let packaged = hash("meshed");
        let matches = writer.as_ref().zip(packaged.as_ref()).map(|(a, b)| a == b);
        if scheduled && matches != Some(true) {
            healthy = false;
            steps.push(
                "Compare the installed writer with this package before approving any upgrade.",
            );
        }
        binaries = json!({"cli_sha256":hash("mesh"),"daemon_sha256":hash("meshed-daemon"),"packaged_writer_sha256":packaged,"installed_writer_sha256":writer,"writer_matches_package":matches});
    }
    for step in &steps {
        human.push_str(&format!("\n{step}"))
    }
    // Installation previews need paths for consent. Health reports are
    // shareable and only need the readers and ownership state.
    let mut skills = crate::skills::inventory();
    if let Some(targets) = skills["targets"].as_array_mut() {
        for row in targets {
            if let Some(obj) = row.as_object_mut() {
                obj.remove("paths_to_create");
                if let Some(target) = obj.get_mut("target").and_then(Value::as_object_mut) {
                    target.remove("path");
                }
            }
        }
    }
    let data = json!({
        "mode":mode, "version":env!("CARGO_PKG_VERSION"), "healthy":healthy,
        "skills":skills, "scheduled":job, "daemon":daemon_status, "binaries":binaries, "viewer":viewer, "next_steps":steps
    });
    let record = Record {
        kind,
        data,
        human,
        exit: if require && !healthy { 6 } else { 0 },
    };
    write_record(&mut io::stdout().lock(), record, json_mode).map_err(|e| e.to_string())
}
