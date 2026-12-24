use meshed_menu_bar::{menu::project_menu, status::FeedState};
use meshed_protocol::{
    AggregateStateV1 as State, DeliveryResultV1 as ResultV1, DestinationStatusV1, RepoId,
    RepositoryPhaseV1, RepositoryStatusV1, Revision, StatusSnapshotV1, TargetBindingV1, TargetId,
};

fn destination(
    name: &str,
    result: ResultV1,
    time: Option<&str>,
    reason: Option<&str>,
) -> DestinationStatusV1 {
    DestinationStatusV1 {
        target_id: TargetId(name.into()),
        enabled: true,
        latest_result: result,
        reason: reason.map(str::to_owned),
        last_verified_at: time.map(str::to_owned),
        last_verified_sha: None,
        binding: TargetBindingV1 {
            fingerprint: "private".into(),
        },
    }
}
fn repo(name: &str, state: State, destinations: Vec<DestinationStatusV1>) -> RepositoryStatusV1 {
    RepositoryStatusV1 {
        repository_id: RepoId(name.into()),
        phase: RepositoryPhaseV1::Idle,
        state,
        destinations,
    }
}
fn snapshot(state: State, repositories: Vec<RepositoryStatusV1>) -> StatusSnapshotV1 {
    StatusSnapshotV1 {
        sequence: 1,
        registry_revision: Revision(1),
        aggregate: state,
        paused: false,
        current_operation: None,
        repositories,
    }
}
#[test]
fn partial_keeps_the_failed_result_and_labels_earlier_verification() {
    let t = Some("2026-12-11T09:55:00Z");
    let m = project_menu(&FeedState::Current(snapshot(
        State::Partial,
        vec![repo(
            "Agents",
            State::Partial,
            vec![
                destination("origin", ResultV1::Delivered, t, None),
                destination("mirror", ResultV1::Failed, t, Some("Push rejected")),
            ],
        )],
    )));
    assert!(m.attention);
    assert_eq!(m.repositories[0].heading, "Agents · Partial");
    assert!(m.repositories[0].destinations[0].contains("Synchronized · 2026-12-11 09:55 UTC"));
    assert!(m.repositories[0].destinations[1].contains("Push rejected"));
    assert!(m.repositories[0].destinations[1].contains("last verified 2026-12-11 09:55 UTC"));
}
#[test]
fn stale_rows_are_labelled_and_never_look_current() {
    let m = project_menu(&FeedState::Unavailable {
        last: Some(snapshot(
            State::Synchronized,
            vec![repo("Agent", State::Synchronized, vec![])],
        )),
    });
    assert!(m.summary.contains("Unavailable"));
    assert!(!m.summary.contains("Synchronized"));
    assert!(m.repositories[0].heading.contains("Stale"));
}
#[test]
fn rows_keep_daemon_order_and_safe_labels() {
    let mut disabled = destination("Third", ResultV1::NotAttempted, None, None);
    disabled.enabled = false;
    let m = project_menu(&FeedState::Current(snapshot(
        State::Partial,
        vec![
            repo("Good", State::Synchronized, vec![]),
            repo(
                "MiXeD",
                State::Partial,
                vec![
                    destination(
                        "Origin",
                        ResultV1::Failed,
                        Some("bad"),
                        Some(&format!("failed\n{}", "x".repeat(200))),
                    ),
                    destination(
                        "MIRROR",
                        ResultV1::Delivered,
                        Some("2026-12-11T10:42:00+02:00"),
                        None,
                    ),
                    disabled,
                ],
            ),
        ],
    )));
    assert!(m.repositories[0].heading.starts_with("MiXeD"));
    let d = &m.repositories[0].destinations;
    assert!(d[0].starts_with("Origin"));
    assert!(d[1].starts_with("MIRROR"));
    assert!(d[2].starts_with("Third"));
    assert!(!d[0].contains('\n'));
    assert!(d[0].len() < 160);
    assert!(!d[0].contains("bad"));
    assert!(d[1].contains("2026-12-11 08:42 UTC"));
    assert!(d[2].contains("Not attempted"));
    assert!(d[2].contains("Disabled"));
}
#[test]
fn renders_shared_labels_and_clears_attention_after_recovery() {
    for (state, label) in [
        (State::Synchronized, "Synchronized"),
        (State::Running, "Running"),
        (State::Pending, "Pending"),
        (State::Partial, "Partial"),
        (State::Blocked, "Blocked"),
        (State::Paused, "Paused"),
        (State::Unavailable, "Unavailable"),
    ] {
        let m = project_menu(&FeedState::Current(snapshot(
            state.clone(),
            vec![repo("Repo", state, vec![])],
        )));
        assert!(m.repositories[0].heading.contains(label));
    }
    let m = project_menu(&FeedState::Current(snapshot(
        State::Running,
        vec![
            repo("Run", State::Running, vec![]),
            repo("Blocked", State::Blocked, vec![]),
        ],
    )));
    assert!(m.attention);
    assert!(m.repositories[0].heading.starts_with("Blocked"));
    let m = project_menu(&FeedState::Current(snapshot(
        State::Synchronized,
        vec![repo(
            "Repo",
            State::Synchronized,
            vec![destination(
                "origin",
                ResultV1::NotAttempted,
                Some("2026-12-11T10:42:00Z"),
                None,
            )],
        )],
    )));
    assert!(!m.attention);
    assert!(m.repositories[0].destinations[0].contains("Not attempted"));
}

#[test]
fn unavailable_repository_retains_only_stale_observations_in_mixed_snapshot() {
    let t = Some("2026-12-11T09:55:00Z");
    let m = project_menu(&FeedState::Current(snapshot(
        State::Unavailable,
        vec![
            repo(
                "Old",
                State::Unavailable,
                vec![
                    destination("origin", ResultV1::Delivered, t, None),
                    destination("mirror", ResultV1::Failed, t, Some("delivery failed")),
                ],
            ),
            repo(
                "Fresh",
                State::Synchronized,
                vec![destination("origin", ResultV1::Delivered, t, None)],
            ),
            repo(
                "Cold",
                State::Unavailable,
                vec![destination("origin", ResultV1::NotAttempted, None, None)],
            ),
        ],
    )));
    assert!(m.repositories[0].heading.contains("Stale"));
    for row in &m.repositories[0].destinations {
        assert!(row.contains("Stale"));
        assert!(row.contains("last verified 2026-12-11 09:55 UTC"));
    }
    assert!(!m.repositories[1].heading.contains("Stale"));
    assert!(!m.repositories[1].destinations[0].contains("Stale"));
    assert!(!m.repositories[1].destinations[0].contains("last verified"));
    assert!(!m.repositories[2].heading.contains("Stale"));
    assert!(!m.repositories[2].destinations[0].contains("Stale"));
}

#[test]
fn paused_repository_labels_retained_delivery_as_historical() {
    let t = Some("2026-12-11T09:55:00Z");
    let m = project_menu(&FeedState::Current(snapshot(
        State::Paused,
        vec![
            repo(
                "Paused",
                State::Paused,
                vec![
                    destination("origin", ResultV1::Delivered, t, None),
                    destination("mirror", ResultV1::Failed, t, Some("delivery failed")),
                ],
            ),
            repo(
                "Healthy",
                State::Synchronized,
                vec![destination("origin", ResultV1::Delivered, t, None)],
            ),
        ],
    )));
    assert!(m.repositories[0].heading.contains("Paused"));
    for row in &m.repositories[0].destinations {
        assert!(row.contains("Last result"));
        assert!(row.contains("last verified 2026-12-11 09:55 UTC"));
    }
    assert!(!m.repositories[1].destinations[0].contains("Last result"));
    assert!(!m.repositories[1].destinations[0].contains("Stale"));
    assert!(!m.repositories[1].destinations[0].contains("last verified"));
}
