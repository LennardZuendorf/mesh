use crate::status::FeedState;
use meshed_protocol::{
    AggregateStateV1, DeliveryResultV1, DestinationStatusV1, RepositoryStatusV1,
};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuModel {
    pub summary: String,
    pub attention: bool,
    pub repositories: Vec<RepositoryRows>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryRows {
    pub heading: String,
    pub destinations: Vec<String>,
}

fn label(state: &AggregateStateV1) -> &'static str {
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
fn needs_attention(state: &AggregateStateV1) -> bool {
    matches!(state, AggregateStateV1::Partial | AggregateStateV1::Blocked)
}
fn identifier(value: &str, fallback: &str) -> String {
    if value.is_empty()
        || value
            .chars()
            .any(|c| !(c.is_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.')))
    {
        fallback.to_owned()
    } else {
        value.chars().take(120).collect()
    }
}
fn verified(value: &str) -> Option<String> {
    let t = OffsetDateTime::parse(value, &Rfc3339)
        .ok()?
        .to_offset(UtcOffset::UTC);
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02} UTC",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute()
    ))
}
fn observed(d: &DestinationStatusV1) -> bool {
    d.latest_result != DeliveryResultV1::NotAttempted || d.last_verified_at.is_some()
}
fn destination(d: &DestinationStatusV1, stale: bool, paused: bool) -> String {
    let outcome = match d.latest_result {
        DeliveryResultV1::NotAttempted => "Not attempted",
        DeliveryResultV1::Delivered => "Synchronized",
        DeliveryResultV1::Failed => "Failed",
        DeliveryResultV1::Blocked => "Blocked",
    };
    let mut row = format!(
        "{} · {}{}",
        identifier(&d.target_id.0, "Destination"),
        if paused && observed(d) {
            "Last result: "
        } else {
            ""
        },
        outcome
    );
    if stale {
        row.push_str(" · Stale");
    }
    if !d.enabled {
        row.push_str(" · Disabled");
    }
    // The daemon emits these fixed summaries, never raw command diagnostics.
    if let Some(reason) = d.reason.as_deref().filter(|r| {
        matches!(
            *r,
            "fetch failed"
                | "delivery failed"
                | "reconciliation blocked"
                | "execution blocked"
                | "Push rejected"
        )
    }) {
        row.push_str(" · ");
        row.push_str(reason);
    }
    if let Some(time) = d.last_verified_at.as_deref().and_then(verified) {
        if d.latest_result == DeliveryResultV1::Delivered && !stale && !paused {
            row.push_str(" · ");
        } else {
            row.push_str(" · last verified ");
        }
        row.push_str(&time);
    }
    row
}
fn repository(repo: &RepositoryStatusV1, stale: bool) -> RepositoryRows {
    let unavailable = repo.state == AggregateStateV1::Unavailable;
    let group_stale = stale || (unavailable && repo.destinations.iter().any(observed));
    let heading = format!(
        "{} · {}{}",
        identifier(&repo.repository_id.0, "Repository"),
        label(&repo.state),
        if group_stale { " · Stale" } else { "" }
    );
    RepositoryRows {
        heading,
        destinations: repo
            .destinations
            .iter()
            .map(|d| {
                destination(
                    d,
                    stale || (unavailable && observed(d)),
                    repo.state == AggregateStateV1::Paused,
                )
            })
            .collect(),
    }
}
pub fn project_menu(state: &FeedState) -> MenuModel {
    let (snapshot, stale) = match state {
        FeedState::Current(snapshot) => (Some(snapshot), false),
        FeedState::Unavailable { last } => (last.as_ref(), true),
    };
    let attention =
        snapshot.is_some_and(|s| s.repositories.iter().any(|r| needs_attention(&r.state)));
    let summary = if stale {
        "Mesh · Unavailable".to_owned()
    } else if attention {
        "Mesh · Needs attention".to_owned()
    } else {
        format!(
            "Mesh · {}",
            label(&snapshot.expect("current snapshot").aggregate)
        )
    };
    let mut repositories = Vec::new();
    if let Some(s) = snapshot {
        repositories.extend(
            s.repositories
                .iter()
                .filter(|r| needs_attention(&r.state))
                .map(|r| repository(r, stale)),
        );
        repositories.extend(
            s.repositories
                .iter()
                .filter(|r| !needs_attention(&r.state))
                .map(|r| repository(r, stale)),
        );
    }
    MenuModel {
        summary,
        attention,
        repositories,
    }
}
