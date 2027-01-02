use crate::{
    args,
    output::{Failure, Record},
};
use meshed_protocol::{
    AggregateStateV1 as State, DeliveryResultV1 as Delivery, DestinationStatusV1,
    RepositoryStatusV1, StatusSnapshotV1,
};
use serde_json::{Value, json};
use std::collections::HashSet;
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

fn priority(d: &DestinationStatusV1) -> bool {
    d.enabled && matches!(d.latest_result, Delivery::Failed | Delivery::Blocked)
}

fn verified(d: &DestinationStatusV1) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(d.last_verified_at.as_deref()?, &Rfc3339)
        .ok()?
        .checked_to_offset(UtcOffset::UTC)
}

pub(crate) fn age(t: OffsetDateTime, now: OffsetDateTime) -> String {
    let elapsed = now - t;
    if elapsed.is_negative() {
        return String::new();
    }
    match elapsed.whole_seconds() {
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", elapsed.whole_minutes()),
        3600..86400 => format!("{}h ago", elapsed.whole_hours()),
        _ => format!("{}d ago", elapsed.whole_days()),
    }
}

fn verification(t: OffsetDateTime, now: OffsetDateTime) -> String {
    let exact = t.format(&Rfc3339).unwrap_or_default();
    let relative = age(t, now);
    if relative.is_empty() {
        exact
    } else {
        format!("{relative} ({exact})")
    }
}

fn reason(d: &DestinationStatusV1) -> Option<&'static str> {
    match d.reason.as_deref() {
        Some("fetch failed") => Some("fetch failed"),
        Some("delivery failed") => Some("delivery failed"),
        Some("sign in again") => Some("sign in again"),
        Some("review destination") => Some("review destination"),
        Some("inspection required") => Some("inspection required"),
        Some("reconciliation blocked") => Some("reconciliation blocked"),
        Some("execution blocked") => Some("execution blocked"),
        Some("Push rejected") => Some("Push rejected"),
        _ if matches!(d.latest_result, Delivery::Blocked | Delivery::Failed) => {
            Some("reason unavailable")
        }
        _ => None,
    }
}

fn safe_label<'a>(label: Option<&'a str>, id: &'a str) -> &'a str {
    label
        .filter(|s| {
            s.len() <= 256
                && !s.trim().is_empty()
                && !matches!(*s, "." | "..")
                && s.chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.'))
        })
        .unwrap_or(id)
}

fn version(value: Option<&str>) -> Option<&str> {
    value.filter(|v| matches!(v.len(), 40 | 64) && v.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(crate) fn destination_label(d: &Value) -> String {
    let name = d["label"]
        .as_str()
        .or_else(|| d["id"].as_str())
        .unwrap_or("Destination");
    match d["role"].as_str() {
        Some("primary") => format!("Primary | {name}"),
        Some("copy") => format!("Copy | {name}"),
        _ => name.to_owned(),
    }
}

pub(crate) fn backup_summary(backup: &Value, now: OffsetDateTime) -> String {
    let pending = &backup["pending_save"];
    let capture = if pending.is_object() { pending } else { backup };
    let saved = capture["saved_at"]
        .as_i64()
        .and_then(|seconds| OffsetDateTime::from_unix_timestamp(seconds).ok());
    let mut parts = vec![];
    if let Some(t) = saved {
        let age = age(t, now);
        let when = if age.is_empty() {
            t.format(&Rfc3339).unwrap_or_default()
        } else {
            age
        };
        parts.push(format!("Saved locally {when}"));
    } else if capture["version"].is_string() {
        parts.push("Save time unavailable".into());
    } else {
        parts.push("No local save".into());
    }
    if let Some(id) = pending["version"].as_str() {
        parts.push(format!("Pending version {id}"));
    }
    if let Some(label) = backup["sync_label"].as_str() {
        parts.push(label.to_owned());
    }
    if backup["problem"] == "monitoring_unavailable" {
        parts.push("Watcher unavailable, checking periodically".into());
    } else if backup["problem"] == "branch_missing" {
        parts.push("Branch missing, inspect the destination before resuming sync".into());
    } else if backup["problem"] == "branch_rewritten" {
        parts.push("Branch history changed, inspect the destination before resuming sync".into());
    } else if !backup["problem"].is_null() {
        parts.push(
            if backup["sync"].is_string() {
                "Sync blocked"
            } else {
                "Local save blocked"
            }
            .into(),
        );
    } else if backup["pending"] == true {
        match backup["sync"].as_str() {
            None => parts.push("Local changes pending".into()),
            Some("idle") => parts.push("Sync pending".into()),
            Some(_) => {} // The sync label already describes the pending work.
        }
    }
    if let Some(count) = capture["held"].as_u64()
        && count > 0
    {
        parts.push(format!("{count} held"));
    }
    parts.push(capture["excluded"].as_u64().map_or_else(
        || "Exclusions unknown".into(),
        |count| format!("{count} excluded"),
    ));
    parts.push(if backup["sync"].is_string() {
        "Remote file access off".into()
    } else {
        "Remote access off".into()
    });
    if let Some(id) = backup["version"].as_str() {
        parts.push(format!("Local version {id}"));
    }
    parts.join(" | ")
}

// Project fields explicitly. Only validated backup versions may leave the wire
// record. Never expose binding fingerprints, legacy Git IDs or raw errors.
fn destination(
    d: &DestinationStatusV1,
    state: &State,
    backup: bool,
    connected: bool,
    now: OffsetDateTime,
) -> (Value, String, bool) {
    let id = &d.target_id.0;
    let time = verified(d);
    let has_verification =
        d.latest_result == Delivery::Delivered || d.last_verified_sha.is_some() || time.is_some();
    let observed = d.latest_result != Delivery::NotAttempted || has_verification;
    let stale = !connected || (*state == State::Unavailable && observed);
    let last = observed
        && (!d.enabled || matches!(*state, State::Paused | State::Pending | State::Running));
    let outcome = match d.latest_result {
        Delivery::Delivered if backup => "Verified",
        Delivery::Delivered => "Synchronized",
        Delivery::Blocked => "Blocked",
        Delivery::Failed => "Failed",
        Delivery::NotAttempted => "Not attempted",
    };
    let mut parts = vec![];
    if !d.enabled {
        parts.push("Disabled".into());
    }
    if stale {
        parts.push("Stale".into())
    }
    if last {
        parts.push("Last result".into())
    }
    parts.push(outcome.into());
    if let Some(msg) = reason(d) {
        parts.push(msg.into());
    }
    match time {
        Some(t) => parts.push(format!("Last verified {}", verification(t, now))),
        None if has_verification => parts.push("Verification time unavailable".into()),
        None if d.enabled => parts.push("No verified delivery".into()),
        _ => (),
    }
    let mut data = json!({
        "id": id, "enabled": d.enabled, "latest_result": d.latest_result,
        "reason": reason(d), "last_verified_at": time.and_then(|t|t.format(&Rfc3339).ok()),
        "has_verification": has_verification, "last_result": last, "stale": stale
    });
    if backup {
        data["label"] = json!(safe_label(d.label.as_deref(), id));
        data["role"] = json!(d.role);
        let verified_version = version(d.last_verified_sha.as_deref());
        data["last_verified_version"] = json!(verified_version);
        if let Some(id) = verified_version {
            parts.push(format!("Last verified version {id}"));
        }
    }
    let label = destination_label(&data);
    (data, format!("  {label}  {}", parts.join(" | ")), stale)
}

fn rows(
    repos: &[RepositoryStatusV1],
    connected: bool,
    selected: Option<&str>,
    lines: &mut Vec<String>,
) -> Result<Vec<Value>, Failure> {
    let mut ids = HashSet::new();
    let mut ordered = Vec::new();
    for r in repos {
        if !args::valid_repo(&r.repository_id.0) || !ids.insert(&r.repository_id.0) {
            return Err(Failure::protocol());
        }
        if selected.is_none_or(|id| id == r.repository_id.0) {
            ordered.push(r);
        }
    }
    if selected.is_some() && ordered.is_empty() {
        return Err(Failure::new(
            5,
            "repository_not_found",
            "No registered repository has that ID.",
            "Use mesh repo list --runtime \"$RUNTIME\".",
        ));
    }
    ordered.sort_by_key(|r| match r.state {
        State::Partial | State::Blocked => 0,
        State::Unavailable if r.destinations.iter().any(priority) => 0,
        State::Unavailable => 1,
        _ => 2,
    });
    let now = OffsetDateTime::now_utc();
    let mut result = Vec::new();
    for r in ordered {
        let mut targets: Vec<_> = r.destinations.iter().collect();
        targets.sort_by_key(|d| !priority(d));
        let mut names = HashSet::new();
        let mut destinations = Vec::new();
        let mut details = Vec::new();
        let mut stale = !connected;
        for d in targets {
            let id = &d.target_id.0;
            if id.is_empty()
                || id.len() > 64
                || !id.bytes().all(|c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-')
                })
                || !names.insert(id)
            {
                return Err(Failure::protocol());
            }
            let (data, line, old) = destination(d, &r.state, r.backup.is_some(), connected, now);
            destinations.push(data);
            details.push(line);
            stale |= old;
        }
        let mut row = json!({
            "id": r.repository_id, "state": r.state, "phase": r.phase,
            "stale": stale, "local_changes": null, "destinations": destinations
        });
        let freshness = if stale { "Stale · " } else { "" };
        let mut line = if let Some(b) = &r.backup {
            let name = safe_label(Some(&b.label), &r.repository_id.0);
            let timestamp = |value: Option<u64>| {
                value
                    .and_then(|t| i64::try_from(t).ok())
                    .filter(|t| OffsetDateTime::from_unix_timestamp(*t).is_ok())
            };
            let saved = timestamp(b.saved_at);
            row["backup"] = json!({"label":name,"version":version(b.commit.as_deref()),"saved_at":saved,
                "pending":b.pending,"held":b.held,"excluded":b.excluded,"problem":b.problem,"remote_access":false});
            if let Some(p) = &b.pending_save
                && let Some(id) = version(Some(&p.version))
            {
                row["backup"]["pending_save"] = json!({
                    "version": id, "saved_at": timestamp(p.saved_at), "held": p.held, "excluded": p.excluded
                });
            }
            if let Some(sync) = &b.sync {
                row["backup"]["sync"] = json!(sync);
                row["backup"]["sync_label"] = json!(sync.label());
                if !matches!(
                    sync,
                    meshed_protocol::backup::SyncStatus::Idle
                        | meshed_protocol::backup::SyncStatus::Pending
                ) {
                    details.push(format!(
                        "  Inspect changes · mesh sync review {} --runtime \"$RUNTIME\"",
                        r.repository_id.0
                    ));
                }
            }
            let state = if r.state == State::Synchronized {
                "Verified".to_owned()
            } else {
                format!("{:?}", r.state)
            };
            let display = if name == r.repository_id.0 {
                name.to_string()
            } else {
                format!("{name} ({})", r.repository_id.0)
            };
            let capture = row["backup"].get("pending_save").unwrap_or(&row["backup"]);
            if capture["held"].as_u64().unwrap_or(0) > 0
                || capture["excluded"].as_u64().unwrap_or(0) > 0
            {
                let command = if b.sync.is_some() { "sync" } else { "backup" };
                details.push(format!(
                    "  View files · mesh {command} issues {} --runtime \"$RUNTIME\"",
                    r.repository_id.0
                ));
            }
            use meshed_protocol::RepositoryPhaseV1 as Phase;
            let activity = match r.phase {
                _ if !connected => "",
                Phase::Committing => "Saving locally | ",
                Phase::Pushing if b.sync.is_some() => "Sending changes | ",
                Phase::Pushing => "Sending backup | ",
                Phase::Verifying => "Checking destination | ",
                Phase::Queued => "Save queued | ",
                _ => "",
            };
            format!(
                "{display}  {freshness}{state} | {activity}{}",
                backup_summary(&row["backup"], now)
            )
        } else {
            format!(
                "{}  {freshness}{:?} | {:?} | Local changes unknown",
                r.repository_id.0, r.state, r.phase
            )
        };
        if !stale
            && r.state == State::Synchronized
            && let Some(times) = r
                .destinations
                .iter()
                .filter(|d| d.enabled)
                .map(verified)
                .collect::<Option<Vec<_>>>()
            && let Some(t) = times.into_iter().min()
        {
            line.push_str(&format!(" | Verified {}", verification(t, now)));
        }
        lines.push(line);
        lines.extend(details);
        result.push(row);
    }
    if repos.is_empty() && connected {
        lines.push("No registered repositories".into());
    }
    Ok(result)
}

pub fn list(repos: Vec<RepositoryStatusV1>) -> Result<Record, Failure> {
    let mut lines = vec![];
    let repositories = rows(&repos, true, None, &mut lines)?;
    Ok(Record {
        kind: "repositories",
        data: json!({"repositories":repositories}),
        human: lines.join("\n"),
        exit: 0,
    })
}

pub(crate) fn backup_snapshot(
    mut status: StatusSnapshotV1,
    selected: Option<&str>,
) -> Result<Record, Failure> {
    status
        .repositories
        .retain(|row| row.backup.is_some() && selected.is_none_or(|id| id == row.repository_id.0));
    status.aggregate =
        meshed_protocol::aggregate_states(status.repositories.iter().map(|row| row.state.clone()));
    status.paused = status
        .repositories
        .iter()
        .any(|row| row.state == State::Paused);
    // The daemon's current operation tracks repository sync only.
    status.current_operation = None;
    snapshot(Some(&status), true, selected)
}

pub fn snapshot(
    last: Option<&StatusSnapshotV1>,
    connected: bool,
    selected: Option<&str>,
) -> Result<Record, Failure> {
    let current = last.filter(|_| connected);
    let mut lines = vec![];
    if let Some(s) = current {
        if s.current_operation
            .as_ref()
            .is_some_and(|id| !args::valid_operation(&id.0))
        {
            return Err(Failure::protocol());
        }
        let backup_only =
            !s.repositories.is_empty() && s.repositories.iter().all(|r| r.backup.is_some());
        let aggregate = if backup_only && s.aggregate == State::Synchronized {
            "Verified".to_owned()
        } else {
            format!("{:?}", s.aggregate)
        };
        let mut line = format!(
            "{aggregate} | Sequence {} | Registry revision {}",
            s.sequence, s.registry_revision.0
        );
        if s.paused {
            line.push_str(if backup_only {
                " | Some backups paused"
            } else {
                " | Some repositories paused"
            });
        }
        if let Some(op) = &s.current_operation {
            line.push_str(&format!(" | Operation {}", op.0));
        }
        lines.push(line);
    } else {
        lines.push("Disconnected | Stale | Waiting for fresh status".into());
    }
    let repositories = rows(
        last.map_or(&[][..], |s| &s.repositories),
        connected,
        selected,
        &mut lines,
    )?;
    let mut data = json!({
        "sequence": last.map(|s|s.sequence.to_string()),
        "registry_revision": last.map(|s|s.registry_revision.0.to_string()),
        "connected": connected, "stale": !connected,
        "aggregate": current.map(|s|&s.aggregate),
        "any_paused": current.map(|s|s.paused),
        "current_operation": current.and_then(|s|s.current_operation.as_ref()),
        "repositories": repositories
    });
    if let Some(id) = selected {
        data["selected_repository_id"] = json!(id)
    }
    Ok(Record {
        kind: "status",
        data,
        human: lines.join("\n"),
        exit: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ages_match_status_labels_and_never_report_future_times_as_fresh() {
        let now = OffsetDateTime::UNIX_EPOCH;
        for (seconds, label) in [
            (-1, ""),
            (0, "just now"),
            (59, "just now"),
            (60, "1m ago"),
            (3600, "1h ago"),
            (86400, "1d ago"),
        ] {
            assert_eq!(age(now - time::Duration::seconds(seconds), now), label);
        }
    }

    #[test]
    fn disabled_and_stale_delivery_keep_their_history_without_claiming_current_success() {
        let row: RepositoryStatusV1 = serde_json::from_value(json!({
            "repository_id": "notes", "phase": "idle", "state": "unavailable",
            "destinations": [{
                "target_id": "old", "enabled": false, "latest_result": "delivered",
                "last_verified_at": "invalid", "last_verified_sha": "private",
                "binding": {"fingerprint":"private"}
            }]
        }))
        .unwrap();
        let record = list(vec![row]).unwrap();
        let row = &record.data["repositories"][0];
        let dest = &row["destinations"][0];
        assert_eq!(row["stale"], true);
        assert!(dest["last_verified_at"].is_null());
        for key in ["has_verification", "stale", "last_result"] {
            assert_eq!(dest[key], true);
        }
        assert_eq!(
            record.human,
            "notes  Stale · Unavailable | Idle | Local changes unknown\n  old  Disabled | Stale | Last result | Synchronized | Verification time unavailable"
        );
        let empty = snapshot(None, false, None).unwrap();
        assert_eq!(empty.data["connected"], false);
        assert_eq!(empty.data["stale"], true);
        assert!(empty.data["sequence"].is_null());
        assert!(empty.data["aggregate"].is_null());
        assert!(!empty.human.contains("No registered"));
    }

    #[test]
    fn incoming_review_and_push_are_distinct_from_local_edits() {
        let mut data = json!({
            "sequence":43,"registry_revision":42,"aggregate":"blocked","paused":false,
            "repositories":[{"repository_id":"notes","phase":"idle","state":"blocked",
                "backup":{"label":"Notes","sync":"deletion","held":0,"excluded":0,"pending":true},
                "destinations":[]}]
        });
        let render = |data: &serde_json::Value| {
            let snapshot: StatusSnapshotV1 = serde_json::from_value(data.clone()).unwrap();
            super::snapshot(Some(&snapshot), true, None).unwrap().human
        };
        let review = render(&data);
        assert!(review.contains("Review incoming deletions"), "{review}");
        assert!(review.contains(r#"mesh sync review notes --runtime "$RUNTIME""#));
        assert!(!review.contains("Local changes pending"), "{review}");
        assert!(review.contains("Remote file access off"), "{review}");
        let entry = &mut data["repositories"][0];
        entry["backup"]["sync"] = json!("idle");
        entry["phase"] = json!("pushing");
        entry["state"] = json!("running");
        data["aggregate"] = json!("running");
        let push = render(&data);
        assert!(push.contains("Sending changes"), "{push}");
        assert!(push.contains("Sync pending"), "{push}");
        data["repositories"][0]["backup"]["sync"] = json!("pending");
        let stale = render(&data);
        assert!(stale.contains("Sync pending") && !stale.contains("Local changes saved"));
    }

    #[test]
    fn offline_capture_is_recoverable_before_the_first_commit() {
        let mut data = json!({
            "sequence":43,"registry_revision":42,"aggregate":"pending","paused":false,
            "repositories":[{"repository_id":"notes","phase":"idle","state":"pending",
                "backup":{"label":"Notes","sync":"pending","held":0,"excluded":0,"pending":true,
                    "pending_save":{"version":"c".repeat(64),"saved_at":200,"held":2,"excluded":3}},
                "destinations":[]}]
        });
        let render = |data: &serde_json::Value| {
            let snapshot: StatusSnapshotV1 = serde_json::from_value(data.clone()).unwrap();
            super::snapshot(Some(&snapshot), true, None).unwrap()
        };
        let first = render(&data);
        assert!(
            first
                .human
                .contains(&format!("Pending version {}", "c".repeat(64))),
            "{}",
            first.human
        );
        assert!(first.human.contains("2 held") && !first.human.contains("No local save"));
        let row = &first.data["repositories"][0]["backup"];
        assert!(row["version"].is_null());
        assert_eq!(row["pending_save"]["saved_at"], 200);
        assert!(first.human.contains("3 excluded"));
        assert!(
            first
                .human
                .contains(r#"mesh sync issues notes --runtime "$RUNTIME""#)
        );
        data["repositories"][0]["backup"]["commit"] = json!("d".repeat(40));
        let next = render(&data);
        assert!(
            next.human
                .contains(&format!("Local version {}", "d".repeat(40)))
        );
        assert!(next.human.contains("Pending version"));
    }

    #[test]
    fn backup_summary_reports_branch_inspection() {
        for (error, action) in [
            ("branch_rewritten", "history changed"),
            ("branch_missing", "missing"),
        ] {
            let status = json!({"problem":error});
            let line = super::backup_summary(&status, time::OffsetDateTime::UNIX_EPOCH);
            assert!(line.contains(action) && line.contains("inspect the destination"));
        }
    }

    #[test]
    fn backup_summary_distinguishes_polling_from_a_failed_save() {
        let status = json!({"problem":"monitoring_unavailable"});
        let line = super::backup_summary(&status, time::OffsetDateTime::UNIX_EPOCH);
        assert!(line.contains("Watcher unavailable, checking periodically"));
        assert!(!line.contains("Local save blocked"));
    }

    #[test]
    fn backup_summary_preserves_partial_success_and_safe_labels() {
        let snapshot:StatusSnapshotV1=serde_json::from_value(json!({
        "sequence":43,"registry_revision":42,"aggregate":"partial","paused":false,
        "repositories":[{"repository_id":"notes","phase":"pushing","state":"partial",
        "backup":{"label":"My Notes","saved_at":100,"commit":"a".repeat(40),"held":3,"excluded":8,"pending":true},
        "destinations":[
            {"target_id":"a","label":"Personal","role":"primary","enabled":true,"last_verified_sha":"b".repeat(40),"latest_result":"blocked","reason":"sign in again","binding":{"fingerprint":"secret"}},
            {"target_id":"b","label":"Archive","role":"copy","enabled":true,"last_verified_sha":"a".repeat(40),"latest_result":"delivered","last_verified_at":"2019-10-12T10:00:00Z","binding":{"fingerprint":"secret"}}
        ]}]
    })).unwrap();
        let record = super::snapshot(Some(&snapshot), true, None).unwrap();
        let r = &record.data["repositories"][0];
        assert_eq!(r["backup"]["label"], "My Notes");
        assert_eq!(r["backup"]["saved_at"], 100);
        assert_eq!(r["backup"]["held"], 3);
        assert_eq!(r["backup"]["excluded"], 8);
        assert_eq!(r["backup"]["remote_access"], false);
        assert_eq!(r["destinations"][0]["role"], "primary");
        assert_eq!(r["destinations"][0]["reason"], "sign in again");
        assert_eq!(r["destinations"][1]["label"], "Archive");
        for term in [
            "My Notes",
            "Partial",
            "Sending backup",
            "Saved locally",
            "Local changes pending",
            "3 held",
            "8 excluded",
            "mesh backup issues notes",
            "Remote access off",
            "Primary",
            "Personal",
            "sign in again",
            "Copy",
            "Archive",
            "Verified",
        ] {
            assert!(
                record.human.contains(term),
                "{term} missing from {}",
                record.human
            );
        }
        assert!(
            record
                .human
                .contains(&format!("Local version {}", "a".repeat(40)))
        );
        assert!(
            record
                .human
                .contains(&format!("Last verified version {}", "b".repeat(40)))
        );
        assert!(
            record
                .human
                .contains(&format!("Last verified version {}", "a".repeat(40)))
        );
        assert!(!record.data.to_string().contains("secret"));
        let cached = super::snapshot(Some(&snapshot), false, None).unwrap();
        assert_eq!(cached.data["repositories"][0]["stale"], true);
        assert!(cached.human.contains("Stale"));
    }
}
