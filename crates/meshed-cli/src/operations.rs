use crate::{
    args::{Action, valid_operation},
    daemon::{api_error, client_error, request},
    output::{Failure, Record},
};
use meshed_client::{ClientError, DaemonClient, RequestError};
use meshed_protocol::{
    ApiErrorV1, CommandResultV1, CommandV1, OperationId, OperationSnapshot, OperationState, RepoId,
};
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;
use tokio::time::{Instant, sleep_until};

fn submission_unknown() -> Failure {
    Failure::new(
        6,
        "submission_unknown",
        "Pause outcome unknown. The daemon may already have applied the change.",
        "Check any known operation ID first. Inspect recovery state. Only repeat the identical command and key with the same trusted runtime, identity and intact receipt store. If never admitted, it may run once.",
    )
}

pub fn wait_timeout() -> Failure {
    Failure::new(
        6,
        "wait_timeout",
        "Wait timed out. Daemon work may continue.",
        "Use operation show with this ID on the same runtime.",
    )
}

// The v1 result is unstructured. Never forward the original object or its strings.
#[derive(Default, Deserialize)]
struct Details {
    outcome: Option<String>,
    reason: Option<String>,
    revision: Option<u64>,
    recovered: Option<bool>,
    published: Option<bool>,
}

struct Receipt {
    id: OperationId,
    state: OperationState,
    details: Details,
}

impl Receipt {
    fn decode(op: OperationSnapshot) -> Option<Self> {
        let details: Details = match op.result {
            Some(value) if value.is_object() => serde_json::from_value(value).ok()?,
            Some(_) => return None,
            None => Details::default(),
        };
        // A v1 result describes one of sync, registry publication, or refusal.
        // Recovery always supplies both flags alongside the observed revision.
        use OperationState::*;
        match (
            &op.state,
            details.outcome.as_deref(),
            details.reason.as_deref(),
            details.revision,
            details.recovered,
            details.published,
        ) {
            (Pending | Running, None, None, None, None, None)
            | (Succeeded, Some("published"), None, None, None, None)
            | (Failed, Some("partial" | "skipped"), None, None, None, None)
            | (Blocked, Some("blocked"), None, None, None, None)
            | (Succeeded, None, None, Some(_), None, None)
            | (Succeeded, None, None, Some(_), Some(true), Some(true))
            | (Failed, None, None, Some(_), Some(true), Some(false))
            | (Failed, None, Some("interrupted before execution"), None, None, None) => {}
            (Blocked, None, reason, None, None, None)
                if reason != Some("interrupted before execution") => {}
            _ => return None,
        }
        Some(Self {
            id: op.operation_id,
            state: op.state,
            details,
        })
    }

    fn active(&self) -> bool {
        matches!(
            self.state,
            OperationState::Pending | OperationState::Running
        )
    }

    fn record(self, pause: bool) -> Record {
        use OperationState::*;
        let (state, exit) = match self.state {
            Pending => ("pending", 7),
            Running => ("running", 7),
            Succeeded => ("succeeded", 0),
            Failed => ("failed", 1),
            Blocked => ("blocked", 5),
        };
        let details = &self.details;
        let reason = match details.reason.as_deref() {
            Some("busy") => Some("busy"),
            Some("stale_revision") => Some("stale_revision"),
            Some("unavailable") => Some("unavailable"),
            Some("preview unavailable") => Some("preview_unavailable"),
            Some("interrupted before execution") => Some("interrupted_before_execution"),
            Some("interrupted; inspection required") => Some("inspection_required"),
            Some("interrupted; inspect output" | "inspect output") => Some("inspect_output"),
            Some("admission unavailable") => Some("admission_unavailable"),
            Some("execution blocked") => Some("execution_blocked"),
            _ => None,
        };
        let revision = details.revision.map(|n| n.to_string());
        let data = json!({
            "operation_id":self.id.0, "state":state, "outcome":details.outcome,
            "reason":reason, "revision":revision, "recovered":details.recovered, "published":details.published,
        });
        let mut human = format!("Operation {} {state}", self.id.0);
        if let Some(outcome) = &details.outcome {
            human.push_str(&format!(" ({outcome})"));
        }
        if let Some(reason) = reason {
            human.push_str(&format!(" ({})", reason.replace('_', " ")));
        }
        if let Some(revision) = revision {
            human.push_str(&format!("\nRegistry revision {revision}"));
        }
        if let Some(recovered) = details.recovered {
            human.push_str(&format!("\nRecovered {recovered}"));
        }
        if let Some(published) = details.published {
            human.push_str(&format!("\nPublished {published}"));
        }
        if self.active() {
            human.push_str("\nUse operation wait with this ID to check completion.");
        } else if matches!(reason, Some("preview_unavailable" | "stale_revision")) {
            human.push_str("\nReview a fresh preview before attempting a new change.");
        } else if self.state == Blocked {
            human.push_str("\nInspect daemon state and preserve the receipt store.");
        }
        if pause {
            human.push_str("\nPause affects daemon work only. The version 1 schedule is unaffected. This CLI cannot resume paused work.");
        }
        Record {
            kind: "operation",
            data,
            human,
            exit,
        }
    }
}

pub(crate) fn backup_receipt(op: OperationSnapshot) -> Option<Record> {
    let receipt = Receipt::decode(op)?;
    if receipt.details.outcome.is_some() {
        return None;
    }
    let mut record = receipt.record(false);
    if record.exit == 0 {
        record.data["accepted"] = json!(true);
        record.human.push_str(
            "\nChange accepted. Check backup status for local saves and verified deliveries.",
        );
    }
    Some(record)
}

async fn get(
    client: &DaemonClient,
    id: &OperationId,
    deadline: Instant,
    waiting: bool,
) -> Result<Receipt, Failure> {
    let req = request(
        CommandV1::GetOperation {
            operation_id: id.clone(),
        },
        None,
    );
    let response = client
        .request_until(req, deadline.min(Instant::now() + Duration::from_secs(5)))
        .await
        .map_err(|err| {
            let (RequestError::BeforeSend(err) | RequestError::AfterSend(err)) = err;
            if waiting && matches!(err, ClientError::Timeout) && Instant::now() >= deadline {
                wait_timeout()
            } else {
                client_error(err)
            }
        })?;
    let CommandResultV1::Operation(op) = response.result.map_err(api_error)? else {
        return Err(Failure::protocol());
    };
    if op.operation_id != *id {
        return Err(Failure::protocol());
    }
    Receipt::decode(op).ok_or_else(Failure::protocol)
}

async fn wait_operation(
    client: &DaemonClient,
    id: OperationId,
    deadline: Instant,
) -> Result<Receipt, Failure> {
    let mut delay = Duration::from_millis(250);
    loop {
        if Instant::now() >= deadline {
            return Err(wait_timeout());
        }
        let receipt = get(client, &id, deadline, true).await?;
        if !receipt.active() {
            return Ok(receipt);
        }
        sleep_until(deadline.min(Instant::now() + delay)).await;
        delay = (delay * 2).min(Duration::from_secs(2));
    }
}

pub async fn run(
    client: &DaemonClient,
    action: &Action,
    deadline: Instant,
    known: &mut Option<String>,
) -> Result<Record, Failure> {
    let receipt = match action {
        Action::OperationShow { id } => {
            get(client, &OperationId(id.clone()), deadline, false).await?
        }
        Action::OperationWait { id, .. } => {
            wait_operation(client, OperationId(id.clone()), deadline).await?
        }
        Action::RepoPause {
            repo, key, wait, ..
        } => {
            let req = request(
                CommandV1::Pause {
                    repo_id: RepoId(repo.clone()),
                },
                Some(key),
            );
            let response = client
                .request_until(req, deadline)
                .await
                .map_err(|err| match err {
                    RequestError::BeforeSend(error) => client_error(error),
                    RequestError::AfterSend(_) => submission_unknown(),
                })?;
            let result = response.result.map_err(|e| match e {
                ApiErrorV1::Internal | ApiErrorV1::InvalidCursor => submission_unknown(),
                _ => api_error(e),
            })?;
            let CommandResultV1::Operation(op) = result else {
                return Err(submission_unknown());
            };
            if !valid_operation(&op.operation_id.0) {
                return Err(submission_unknown());
            }
            // The transport checked correlation. Keep this recovery handle even
            // when the unstructured result cannot establish an outcome.
            *known = Some(op.operation_id.0.clone());
            let receipt = Receipt::decode(op).ok_or_else(submission_unknown)?;
            if *wait && receipt.active() {
                wait_operation(client, receipt.id, deadline).await?
            } else {
                receipt
            }
        }
        _ => unreachable!("not an operation action"),
    };
    let pause = matches!(action, Action::RepoPause { .. });
    // Pause produces a registry revision on success. A sync outcome cannot confirm it.
    if pause && receipt.details.outcome.is_some() {
        return Err(submission_unknown());
    }
    Ok(receipt.record(pause))
}
