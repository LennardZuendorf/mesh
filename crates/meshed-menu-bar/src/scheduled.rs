//! Map read-only scheduled observations to tray presentation.
use crate::{
    menu::{DestinationView, RepositoryView, StatusModel, TrayAttention, label},
    status::{FeedState, FeedUpdate},
};
use meshed_client::scheduled::{self, Problem, Repository};
use meshed_protocol::{AggregateStateV1 as State, DeliveryResultV1};
use std::path::{Path, PathBuf};
use time::OffsetDateTime;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub fn read_status(home: &Path, now: OffsetDateTime) -> StatusModel {
    let Some(evidence) = scheduled::read(home, now) else {
        return unavailable();
    };
    let mut rows: Vec<_> = evidence.repositories.into_iter().map(project).collect();
    rows.sort_by_key(|r| !r.default_open);
    let count = rows.iter().filter(|r| r.default_open).count();
    StatusModel {
        scheduled: true,
        connected: true,
        aggregate: label(&evidence.aggregate),
        attention_count: Some(count),
        tray_attention: if count > 0 {
            TrayAttention::Current
        } else {
            TrayAttention::None
        },
        repositories: rows,
    }
}

pub fn unavailable() -> StatusModel {
    StatusModel {
        scheduled: true,
        connected: false,
        aggregate: "Unavailable",
        attention_count: None,
        tray_attention: TrayAttention::LastKnown,
        repositories: vec![],
    }
}

fn project(repository: Repository) -> RepositoryView {
    let stale = repository.state == State::Unavailable;
    let default_open = matches!(
        repository.state,
        State::Blocked | State::Partial | State::Unavailable
    ) || repository.destinations.iter().any(|d| d.reason.is_some());
    let oldest_verified_at_ms = repository.destinations[0]
        .delivered_at_ms
        .zip(repository.destinations[1].delivered_at_ms)
        .map(|(a, b)| a.min(b));
    let destinations = repository
        .destinations
        .into_iter()
        .map(|d| {
            let name = d.target_id.0;
            DestinationView {
                key: format!("s:{name}"),
                name,
                outcome: match d.result {
                    DeliveryResultV1::Delivered => "Synchronized",
                    DeliveryResultV1::Failed => "Failed",
                    DeliveryResultV1::Blocked => "Blocked",
                    DeliveryResultV1::NotAttempted => "Not attempted",
                },
                stale,
                enabled: true,
                last_result: false,
                reason: d.reason.map(|reason| match reason {
                    Problem::FetchFailed => "fetch failed",
                    Problem::DeliveryFailed => "delivery failed",
                }),
                has_verification: d.delivered_at_ms.is_some(),
                verified_at_ms: d.delivered_at_ms,
                last_verified_version: None,
            }
        })
        .collect();
    let mut name = repository.repository_id.0;
    let key = format!("s:{name}");
    name[..1].make_ascii_uppercase(); // validated v1 IDs start with an ASCII letter or digit
    RepositoryView {
        key,
        name,
        phase: "Idle",
        state: label(&repository.state),
        stale,
        default_open,
        enabled_count: 2,
        backup: None,
        oldest_verified_at_ms,
        destinations,
    }
}

pub async fn run(
    home: PathBuf,
    mut wake: mpsc::Receiver<u64>,
    tx: mpsc::Sender<FeedUpdate>,
    cancel: CancellationToken,
) {
    let mut generation = 0;
    let mut last = None;
    loop {
        let path = home.clone();
        let model =
            tokio::task::spawn_blocking(move || read_status(&path, OffsetDateTime::now_utc()))
                .await
                .unwrap_or_else(|_| unavailable());
        if last.as_ref() != Some(&model) {
            let update = FeedUpdate {
                generation,
                state: FeedState::Scheduled(model.clone()),
            };
            if tx.send(update).await.is_err() {
                return;
            }
            last = Some(model);
        }
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tx.closed() => return,
            signal = wake.recv() => {
                let Some(next) = signal else {return};
                generation = next;
                last = None;
            },
            _ = tokio::time::sleep(std::time::Duration::from_secs(10)) => {}
        }
    }
}
