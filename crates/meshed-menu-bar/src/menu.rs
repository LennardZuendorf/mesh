use std::collections::{HashMap, HashSet};

use crate::status::FeedState;
use meshed_protocol::{
    AggregateStateV1, DeliveryResultV1, DestinationStatusV1, RepositoryPhaseV1, RepositoryStatusV1,
};
use serde::Serialize;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusModel {
    pub scheduled: bool,
    pub connected: bool,
    pub aggregate: &'static str,
    pub attention_count: Option<usize>,
    pub tray_attention: TrayAttention,
    pub repositories: Vec<RepositoryView>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TrayAttention {
    None,
    Current,
    LastKnown,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryView {
    pub key: String,
    pub name: String,
    pub phase: &'static str,
    pub state: &'static str,
    pub stale: bool,
    pub default_open: bool,
    pub enabled_count: usize,
    pub oldest_verified_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_delivered_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup: Option<BackupView>,
    pub destinations: Vec<DestinationView>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingSaveView {
    pub version: String,
    pub saved_at_ms: Option<i64>,
    pub held: Option<usize>,
    pub excluded: Option<u64>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupView {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_save: Option<PendingSaveView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync: Option<&'static str>,
    pub version: Option<String>,
    pub saved_at_ms: Option<i64>,
    pub pending: bool,
    pub held: usize,
    pub excluded: Option<u64>,
    pub problem: bool,
    pub polling: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DestinationView {
    pub key: String,
    pub name: String,
    pub outcome: &'static str,
    pub stale: bool,
    pub enabled: bool,
    pub last_result: bool,
    pub reason: Option<&'static str>,
    pub has_verification: bool,
    pub verified_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivered_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_verified_version: Option<String>,
}
#[derive(Default)]
pub struct StatusProjector {
    repositories: HashMap<String, String>,
    destinations: HashMap<(String, String), String>,
    next_key: u64,
}
pub(crate) fn label(state: &AggregateStateV1) -> &'static str {
    match state {
        AggregateStateV1::Synchronized => "Synchronized",
        AggregateStateV1::Running => "Running",
        AggregateStateV1::Pending => "Pending",
        AggregateStateV1::Partial => "Partial",
        AggregateStateV1::Blocked => "Blocked",
        AggregateStateV1::Paused => "Paused",
        AggregateStateV1::Unavailable => "Unavailable",
    }
}
fn safe(value: &str) -> bool {
    !value.trim().is_empty()
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.'))
        && value != "."
        && value != ".."
}
fn has_verification(d: &DestinationStatusV1) -> bool {
    d.latest_result == DeliveryResultV1::Delivered
        || d.last_verified_sha.is_some()
        || verified(d).is_some()
}
fn observed(d: &DestinationStatusV1) -> bool {
    d.latest_result != DeliveryResultV1::NotAttempted || has_verification(d)
}
fn attention(r: &RepositoryStatusV1) -> bool {
    matches!(
        r.state,
        AggregateStateV1::Partial | AggregateStateV1::Blocked
    ) || (r.state == AggregateStateV1::Unavailable && r.destinations.iter().any(priority))
}
fn priority(d: &DestinationStatusV1) -> bool {
    d.enabled
        && matches!(
            d.latest_result,
            DeliveryResultV1::Failed | DeliveryResultV1::Blocked
        )
}
fn save_time_ms(value: Option<u64>) -> Option<i64> {
    value
        .and_then(|t| i64::try_from(t).ok())
        .and_then(|t| OffsetDateTime::from_unix_timestamp(t).ok())
        .map(|t| t.unix_timestamp() * 1000)
}

fn backup_version(id: Option<&str>) -> Option<String> {
    id.filter(|s| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_owned)
}

fn verified(d: &DestinationStatusV1) -> Option<i64> {
    let t = OffsetDateTime::parse(d.last_verified_at.as_deref()?, &Rfc3339).ok()?;
    i64::try_from(t.unix_timestamp_nanos().div_euclid(1_000_000)).ok()
}
fn reason(d: &DestinationStatusV1) -> Option<&'static str> {
    match d.reason.as_deref()? {
        "fetch failed" => Some("fetch failed"),
        "delivery failed" => Some("delivery failed"),
        "sign in again" => Some("sign in again"),
        "review destination" => Some("review destination"),
        "inspection required" => Some("inspection required"),
        "reconciliation blocked" => Some("reconciliation blocked"),
        "execution blocked" => Some("execution blocked"),
        "Push rejected" => Some("Push rejected"),
        _ => None,
    }
}
fn display_name(name: Option<&str>, id: &str, default: &str) -> String {
    name.filter(|s| s.len() <= 256 && safe(s))
        .or_else(|| safe(id).then_some(id))
        .unwrap_or(default)
        .to_owned()
}

fn destination_name(d: &DestinationStatusV1) -> String {
    use meshed_protocol::backup::Role;
    let name = display_name(d.label.as_deref(), &d.target_id.0, "Destination");
    match d.role {
        Some(Role::Primary) => format!("Primary · {name}"),
        Some(Role::Copy) => format!("Copy · {name}"),
        None => name,
    }
}

impl StatusProjector {
    fn repository_key(&mut self, id: &str) -> String {
        if safe(id) {
            return format!("s:{id}");
        }
        self.repositories
            .entry(id.to_owned())
            .or_insert_with(|| {
                self.next_key += 1;
                format!("o:{}", self.next_key)
            })
            .clone()
    }
    fn destination_key(&mut self, repo: &str, id: &str) -> String {
        if safe(id) {
            return format!("s:{id}");
        }
        self.destinations
            .entry((repo.to_owned(), id.to_owned()))
            .or_insert_with(|| {
                self.next_key += 1;
                format!("o:{}", self.next_key)
            })
            .clone()
    }
    pub fn project(&mut self, state: &FeedState) -> StatusModel {
        let (snapshot, connected) = match state {
            FeedState::Scheduled(model) => return model.clone(),
            FeedState::Current(s) => (Some(s), true),
            FeedState::Unavailable { last } => (last.as_ref(), false),
        };
        if let Some(snapshot) = snapshot {
            let repositories: HashSet<&str> = snapshot
                .repositories
                .iter()
                .map(|r| r.repository_id.0.as_str())
                .collect();
            let destinations: HashSet<(&str, &str)> = snapshot
                .repositories
                .iter()
                .flat_map(|r| {
                    r.destinations
                        .iter()
                        .map(|d| (r.repository_id.0.as_str(), d.target_id.0.as_str()))
                })
                .collect();
            self.repositories
                .retain(|id, _| repositories.contains(id.as_str()));
            self.destinations
                .retain(|(repo, id), _| destinations.contains(&(repo.as_str(), id.as_str())));
        }
        let count = snapshot.map_or(0, |s| {
            s.repositories.iter().filter(|r| attention(r)).count()
        });
        let tray_attention = match (connected, count > 0) {
            (_, false) => TrayAttention::None,
            (true, true) => TrayAttention::Current,
            (false, true) => TrayAttention::LastKnown,
        };
        let mut repositories = Vec::new();
        if let Some(snapshot) = snapshot {
            for partition in 0..3 {
                for r in &snapshot.repositories {
                    let group = if attention(r) {
                        0
                    } else if r.state == AggregateStateV1::Unavailable {
                        1
                    } else {
                        2
                    };
                    if group != partition {
                        continue;
                    }
                    let enabled_count = r.destinations.iter().filter(|d| d.enabled).count();
                    let oldest_verified_at_ms =
                        if r.state == AggregateStateV1::Synchronized && enabled_count > 0 {
                            r.destinations
                                .iter()
                                .filter(|d| d.enabled)
                                .map(verified)
                                .collect::<Option<Vec<_>>>()
                                .and_then(|v| v.into_iter().min())
                        } else {
                            None
                        };
                    let mut destinations = Vec::new();
                    for first in [true, false] {
                        for d in r.destinations.iter().filter(|d| priority(d) == first) {
                            destinations.push(DestinationView {
                                key: self.destination_key(&r.repository_id.0, &d.target_id.0),
                                name: destination_name(d),
                                outcome: match d.latest_result {
                                    DeliveryResultV1::NotAttempted => "Not attempted",
                                    DeliveryResultV1::Delivered if r.backup.is_some() => "Verified",
                                    DeliveryResultV1::Delivered => "Synchronized",
                                    DeliveryResultV1::Failed => "Failed",
                                    DeliveryResultV1::Blocked => "Blocked",
                                },
                                stale: !connected
                                    || (r.state == AggregateStateV1::Unavailable && observed(d)),
                                enabled: d.enabled,
                                last_result: observed(d)
                                    && (!d.enabled
                                        || matches!(
                                            r.state,
                                            AggregateStateV1::Paused
                                                | AggregateStateV1::Pending
                                                | AggregateStateV1::Running
                                        )),
                                reason: reason(d),
                                has_verification: has_verification(d),
                                verified_at_ms: verified(d),
                                delivered_at_ms: None,
                                last_verified_version: r
                                    .backup
                                    .as_ref()
                                    .and_then(|_| backup_version(d.last_verified_sha.as_deref())),
                            });
                        }
                    }
                    repositories.push(RepositoryView {
                        key: self.repository_key(&r.repository_id.0),
                        name: display_name(
                            r.backup.as_ref().map(|b| b.label.as_str()),
                            &r.repository_id.0,
                            "Repository",
                        ),
                        backup: r.backup.as_ref().map(|b| BackupView {
                            // Incoming reviews also set pending. Only supply a
                            // generic label when the daemon has no more specific status.
                            sync: b.sync.as_ref().map(|s| match s {
                                meshed_protocol::backup::SyncStatus::Idle if b.pending => {
                                    "Sync pending"
                                }
                                _ => s.label(),
                            }),
                            version: backup_version(b.commit.as_deref()),
                            saved_at_ms: save_time_ms(b.saved_at),
                            pending_save: b.pending_save.as_ref().and_then(|p| {
                                Some(PendingSaveView {
                                    version: backup_version(Some(&p.version))?,
                                    saved_at_ms: save_time_ms(p.saved_at),
                                    held: p.held,
                                    excluded: p.excluded,
                                })
                            }),
                            pending: b.pending,
                            held: b.held,
                            excluded: b.excluded,
                            problem: b.problem.is_some(),
                            polling: b.problem
                                == Some(
                                    meshed_protocol::backup::BackupError::MonitoringUnavailable,
                                ),
                        }),
                        phase: match r.phase {
                            RepositoryPhaseV1::Idle => "Idle",
                            RepositoryPhaseV1::Queued => "Queued",
                            RepositoryPhaseV1::Fetching => "Fetching",
                            RepositoryPhaseV1::Committing => "Committing",
                            RepositoryPhaseV1::Integrating => "Integrating",
                            RepositoryPhaseV1::Pushing => "Pushing",
                            RepositoryPhaseV1::Verifying => "Verifying",
                        },
                        state: if r.backup.is_some() && r.state == AggregateStateV1::Synchronized {
                            "Verified"
                        } else {
                            label(&r.state)
                        },
                        stale: !connected
                            || (r.state == AggregateStateV1::Unavailable
                                && r.destinations.iter().any(observed)),
                        default_open: attention(r),
                        enabled_count,
                        oldest_verified_at_ms,
                        oldest_delivered_at_ms: None,
                        destinations,
                    });
                }
            }
        }
        StatusModel {
            scheduled: false,
            connected,
            aggregate: if connected {
                let current = snapshot.expect("current feed");
                if current.aggregate == AggregateStateV1::Synchronized
                    && !current.repositories.is_empty()
                    && current.repositories.iter().all(|r| r.backup.is_some())
                {
                    "Verified"
                } else {
                    label(&current.aggregate)
                }
            } else {
                "Unavailable"
            },
            attention_count: connected.then_some(count),
            tray_attention,
            repositories,
        }
    }
}
