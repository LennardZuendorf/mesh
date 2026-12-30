use meshed_menu_bar::{
    menu::{StatusProjector, TrayAttention},
    status::FeedState,
};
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
        role: None,
        label: None,
        target_id: TargetId(name.into()),
        enabled: true,
        last_verified_sha: (result == ResultV1::Delivered).then(|| "secret-sha".into()),
        latest_result: result,
        reason: reason.map(str::to_owned),
        last_verified_at: time.map(str::to_owned),
        binding: TargetBindingV1 {
            fingerprint: "secret-binding".into(),
        },
    }
}
fn repo(name: &str, state: State, destinations: Vec<DestinationStatusV1>) -> RepositoryStatusV1 {
    RepositoryStatusV1 {
        backup: None,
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
fn current(state: State, repositories: Vec<RepositoryStatusV1>) -> FeedState {
    FeedState::Current(snapshot(state, repositories))
}
#[test]
fn all_failed_stays_unavailable_and_counts_once() {
    let mut disabled = destination("disabled", ResultV1::Failed, None, None);
    disabled.enabled = false;
    let m = StatusProjector::default().project(&current(
        State::Unavailable,
        vec![
            repo(
                "A",
                State::Unavailable,
                vec![
                    destination("one", ResultV1::Failed, None, None),
                    destination("two", ResultV1::Failed, None, None),
                ],
            ),
            repo("B", State::Unavailable, vec![disabled]),
        ],
    ));
    assert_eq!(m.aggregate, "Unavailable");
    assert_eq!(m.attention_count, Some(1));
    assert_eq!(m.tray_attention, TrayAttention::Current);
    assert!(m.repositories[0].default_open);
    assert!(!m.repositories[1].default_open);
    assert!(m.repositories[0].destinations.iter().all(|d| d.stale));
}
#[test]
fn stable_partitions_keep_order_and_pending_work() {
    let m = StatusProjector::default().project(&current(
        State::Running,
        vec![
            repo("run", State::Running, vec![]),
            repo(
                "p1",
                State::Partial,
                vec![
                    destination("ok", ResultV1::Delivered, None, None),
                    destination("fail", ResultV1::Failed, None, None),
                    destination("block", ResultV1::Blocked, None, None),
                ],
            ),
            repo(
                "pending",
                State::Pending,
                vec![destination("origin", ResultV1::Delivered, None, None)],
            ),
            repo("cold", State::Unavailable, vec![]),
            repo("p2", State::Blocked, vec![]),
        ],
    ));
    assert_eq!(
        m.repositories
            .iter()
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>(),
        ["p1", "p2", "cold", "run", "pending"]
    );
    assert_eq!(
        m.repositories[0]
            .destinations
            .iter()
            .map(|d| d.name.as_str())
            .collect::<Vec<_>>(),
        ["fail", "block", "ok"]
    );
    assert_eq!(m.repositories[3].state, "Running");
    assert_eq!(m.repositories[4].state, "Pending");
}
#[test]
fn partial_retains_prior_verification_then_clears_attention() {
    let mut p = StatusProjector::default();
    let t = "2026-12-11T09:55:00Z";
    let m = p.project(&current(
        State::Partial,
        vec![repo(
            "A",
            State::Partial,
            vec![
                destination("origin", ResultV1::Delivered, Some(t), None),
                destination("mirror", ResultV1::Failed, Some(t), Some("Push rejected")),
            ],
        )],
    ));
    let d = &m.repositories[0].destinations[0];
    assert_eq!(d.reason, Some("Push rejected"));
    assert_eq!(d.verified_at_ms, Some(1796982900000));
    let m = p.project(&current(State::Synchronized, vec![]));
    assert_eq!(m.tray_attention, TrayAttention::None);
}
#[test]
fn stale_and_empty_keep_distinct_freshness() {
    let mut p = StatusProjector::default();
    let m = p.project(&FeedState::Unavailable { last: None });
    assert_eq!(m.aggregate, "Unavailable");
    assert_eq!(m.attention_count, None);
    assert!(m.repositories.is_empty());
    let last = snapshot(
        State::Partial,
        vec![repo(
            "A",
            State::Partial,
            vec![destination("x", ResultV1::Failed, None, None)],
        )],
    );
    let m = p.project(&FeedState::Unavailable { last: Some(last) });
    assert_eq!(m.attention_count, None);
    assert_eq!(m.tray_attention, TrayAttention::LastKnown);
    assert!(m.repositories[0].stale);
    assert!(m.repositories[0].destinations[0].stale);
    let m = p.project(&current(State::Paused, vec![]));
    assert_eq!(m.aggregate, "Paused");
    assert_eq!(m.attention_count, Some(0));
}
#[test]
fn verification_requires_all_enabled_targets() {
    let mut disabled = destination(
        "disabled",
        ResultV1::Delivered,
        Some("2000-01-01T00:00:00Z"),
        None,
    );
    disabled.enabled = false;
    let ds = vec![
        destination(
            "a",
            ResultV1::Delivered,
            Some("2026-12-11T10:42:00+02:00"),
            None,
        ),
        destination(
            "b",
            ResultV1::Delivered,
            Some("2026-12-11T09:42:00-01:00"),
            None,
        ),
        disabled,
    ];
    let mut p = StatusProjector::default();
    let m = p.project(&current(
        State::Synchronized,
        vec![repo("A", State::Synchronized, ds.clone())],
    ));
    assert_eq!(
        m.repositories[0].oldest_verified_at_ms,
        m.repositories[0].destinations[0].verified_at_ms
    );
    assert_ne!(
        m.repositories[0].destinations[0].verified_at_ms,
        m.repositories[0].destinations[1].verified_at_ms
    );
    for t in [None, Some("invalid")] {
        let mut changed = ds.clone();
        changed[1].last_verified_at = t.map(str::to_owned);
        let m = p.project(&current(
            State::Synchronized,
            vec![repo("A", State::Synchronized, changed)],
        ));
        assert_eq!(m.repositories[0].oldest_verified_at_ms, None);
    }
}
#[test]
fn paused_disabled_and_unavailable_keep_observation_scope() {
    let mut disabled = destination(
        "disabled",
        ResultV1::Delivered,
        Some("2026-12-11T09:55:00Z"),
        None,
    );
    disabled.enabled = false;
    let m = StatusProjector::default().project(&current(
        State::Paused,
        vec![
            repo(
                "old",
                State::Unavailable,
                vec![
                    destination("x", ResultV1::Failed, None, None),
                    destination("new", ResultV1::NotAttempted, None, None),
                ],
            ),
            repo(
                "paused",
                State::Paused,
                vec![
                    disabled,
                    destination("new", ResultV1::NotAttempted, None, None),
                ],
            ),
            repo(
                "fresh",
                State::Synchronized,
                vec![destination("x", ResultV1::Delivered, None, None)],
            ),
        ],
    ));
    assert!(m.repositories[0].stale);
    assert!(m.repositories[0].destinations[0].stale);
    assert!(!m.repositories[0].destinations[1].stale);
    assert_eq!(m.repositories[1].enabled_count, 1);
    assert!(m.repositories[1].destinations[0].last_result);
    assert!(!m.repositories[1].destinations[1].last_result);
    assert_eq!(m.repositories[1].destinations[1].outcome, "Not attempted");
    assert!(!m.repositories[2].stale);
}
#[test]
fn serializes_only_safe_display_fields() {
    let mut p = StatusProjector::default();
    let long = "long".repeat(100);
    let make = || {
        vec![
            repo(
                "/private/path",
                State::Partial,
                vec![
                    destination(
                        "bad\nname",
                        ResultV1::Failed,
                        None,
                        Some("raw diagnostic secret"),
                    ),
                    destination(&long, ResultV1::Failed, None, Some("delivery failed")),
                ],
            ),
            repo("safe", State::Running, vec![]),
        ]
    };
    let m = p.project(&current(State::Partial, make()));
    let key = m.repositories[0].key.clone();
    let dkey = m.repositories[0].destinations[0].key.clone();
    let wire = serde_json::to_string(&m).unwrap();
    for secret in [
        "/private/path",
        "bad\\nname",
        "raw diagnostic",
        "secret-binding",
        "secret-sha",
    ] {
        assert!(!wire.contains(secret));
    }
    assert!(wire.contains("delivery failed"));
    assert!(wire.contains(&long));
    assert!(wire.contains("attentionCount"));
    assert_eq!(m.repositories[0].name, "Repository");
    assert_eq!(m.repositories[0].destinations[0].name, "Destination");
    assert_ne!(dkey, m.repositories[0].destinations[1].key);
    let mut rs = make();
    rs.reverse();
    let m = p.project(&current(State::Partial, rs));
    assert_eq!(m.repositories[0].key, key);
    assert_eq!(m.repositories[0].destinations[0].key, dkey);
}
#[test]
fn aggregate_labels_cover_all_states() {
    for (state, label) in [
        (State::Synchronized, "Synchronized"),
        (State::Running, "Running"),
        (State::Pending, "Pending"),
        (State::Partial, "Partial"),
        (State::Blocked, "Blocked"),
        (State::Paused, "Paused"),
        (State::Unavailable, "Unavailable"),
    ] {
        let m = StatusProjector::default()
            .project(&current(state.clone(), vec![repo("A", state, vec![])]));
        assert_eq!(m.aggregate, label);
        assert_eq!(m.repositories[0].state, label);
    }
}

#[test]
fn malformed_keys_survive_only_while_rows_remain() {
    let mut projector = StatusProjector::default();
    let make = |names: &[&str]| {
        snapshot(
            State::Running,
            names
                .iter()
                .map(|name| {
                    repo(
                        name,
                        State::Running,
                        vec![destination(
                            "bad/target",
                            ResultV1::NotAttempted,
                            None,
                            None,
                        )],
                    )
                })
                .collect(),
        )
    };
    let first = projector.project(&FeedState::Current(make(&["bad/removed", "bad/survivor"])));
    let removed = first.repositories[0].key.clone();
    let removed_target = first.repositories[0].destinations[0].key.clone();
    let survivor = first.repositories[1].key.clone();
    let survivor_target = first.repositories[1].destinations[0].key.clone();
    let second = projector.project(&FeedState::Unavailable {
        last: Some(make(&["bad/survivor"])),
    });
    assert_eq!(second.repositories[0].key, survivor);
    assert_eq!(second.repositories[0].destinations[0].key, survivor_target);
    let third = projector.project(&FeedState::Current(make(&["bad/removed", "bad/survivor"])));
    assert_ne!(third.repositories[0].key, removed);
    assert_ne!(third.repositories[0].destinations[0].key, removed_target);
    assert_eq!(third.repositories[1].key, survivor);
    assert_eq!(third.repositories[1].destinations[0].key, survivor_target);
}

#[test]
fn invalid_time_and_blank_ids_do_not_imply_observation() {
    let mut p = StatusProjector::default();
    let m = p.project(&current(
        State::Unavailable,
        vec![repo(
            "  ",
            State::Unavailable,
            vec![destination(
                " ",
                ResultV1::NotAttempted,
                Some("invalid"),
                None,
            )],
        )],
    ));
    assert_eq!(m.repositories[0].name, "Repository");
    assert!(!m.repositories[0].stale);
    assert_eq!(m.repositories[0].destinations[0].name, "Destination");
    assert!(!m.repositories[0].destinations[0].stale);
    assert!(!m.repositories[0].destinations[0].last_result);
}

#[test]
fn first_partial_and_in_progress_observations_remain_distinct() {
    let targets = vec![
        destination(
            "origin",
            ResultV1::Delivered,
            Some("2026-12-11T09:55:00Z"),
            None,
        ),
        destination("mirror", ResultV1::Failed, None, Some("delivery failed")),
    ];
    let mut projector = StatusProjector::default();
    let partial = projector.project(&current(
        State::Partial,
        vec![repo("Notes", State::Partial, targets.clone())],
    ));
    let row = &partial.repositories[0];
    assert_eq!(row.state, "Partial");
    assert_eq!(row.destinations[0].name, "mirror");
    assert_eq!(row.destinations[0].verified_at_ms, None);
    assert!(!row.destinations[0].last_result);
    assert!(row.destinations[1].verified_at_ms.is_some());
    assert_eq!(serde_json::to_value(row).unwrap()["phase"], "Idle");
    for (state, phase, label) in [
        (State::Running, RepositoryPhaseV1::Pushing, "Pushing"),
        (State::Pending, RepositoryPhaseV1::Queued, "Queued"),
    ] {
        let mut r = repo("Notes", state.clone(), targets.clone());
        r.phase = phase;
        let model = projector.project(&current(state, vec![r]));
        let row = &model.repositories[0];
        assert_eq!(serde_json::to_value(row).unwrap()["phase"], label);
        assert!(row.destinations.iter().all(|d| d.last_result));
    }
}

#[test]
fn untimed_verification_keeps_evidence_private_and_distinguishes_first_failure() {
    let first = destination("first", ResultV1::Failed, None, None);
    let mut prior = destination("prior", ResultV1::Failed, Some("invalid"), None);
    prior.last_verified_sha = Some("secret-sha".into());
    let targets = vec![
        first,
        prior,
        destination("current", ResultV1::Delivered, None, None),
    ];
    let model = StatusProjector::default().project(&current(
        State::Partial,
        vec![repo("Notes", State::Partial, targets)],
    ));
    let rows = serde_json::to_value(&model.repositories[0].destinations).unwrap();
    assert_eq!(rows[0]["hasVerification"], false);
    assert_eq!(rows[1]["hasVerification"], true);
    assert_eq!(rows[2]["hasVerification"], true);
    assert!(!rows.to_string().contains("secret-sha"));
}

#[test]
fn inspection_required_survives_reason_filter() {
    let dest = destination("a", ResultV1::Blocked, None, Some("inspection required"));
    let status = snapshot(
        State::Blocked,
        vec![repo("notes", State::Blocked, vec![dest])],
    );
    let model = StatusProjector::default().project(&FeedState::Current(status));
    let data = serde_json::to_value(model).unwrap();
    assert_eq!(
        data["repositories"][0]["destinations"][0]["reason"],
        "inspection required"
    );
}

#[test]
fn backup_projection_distinguishes_local_partial_and_stale() {
    use meshed_protocol::backup::{BackupStatus, Role};
    let mut primary = destination("a", ResultV1::Blocked, None, Some("sign in again"));
    primary.label = Some("Personal".into());
    primary.last_verified_sha = Some("b".repeat(64));
    primary.role = Some(Role::Primary);
    let mut copy = destination("b", ResultV1::Delivered, Some("2026-12-11T09:55:00Z"), None);
    copy.label = Some("Archive".into());
    copy.role = Some(Role::Copy);
    let mut row = repo("notes", State::Partial, vec![copy, primary]);
    row.backup = Some(BackupStatus {
        pending_save: None,
        sync: None,
        label: "My Notes".into(),
        commit: Some("a".repeat(40)),
        saved_at: Some(100),
        pending: true,
        held: 3,
        excluded: Some(8),
        problem: Some(meshed_protocol::backup::BackupError::MonitoringUnavailable),
    });
    let status = snapshot(State::Partial, vec![row]);
    let mut projector = StatusProjector::default();
    let model = projector.project(&FeedState::Current(status.clone()));
    let data = serde_json::to_value(model).unwrap();
    let r = &data["repositories"][0];
    assert_eq!(r["name"], "My Notes");
    assert_eq!(r["backup"]["savedAtMs"], 100000);
    assert_eq!(r["backup"]["version"], "a".repeat(40));
    assert_eq!(r["destinations"][0]["lastVerifiedVersion"], "b".repeat(64));
    assert!(r["destinations"][1]["lastVerifiedVersion"].is_null());
    assert_eq!(r["backup"]["held"], 3);
    assert_eq!(r["backup"]["polling"], true);
    assert_eq!(r["backup"]["pending"], true);
    assert_eq!(r["backup"]["excluded"], 8);
    assert_eq!(r["destinations"][0]["name"], "Primary · Personal");
    assert_eq!(r["destinations"][0]["reason"], "sign in again");
    assert_eq!(r["destinations"][1]["name"], "Copy · Archive");
    assert_eq!(r["destinations"][1]["outcome"], "Verified");
    assert!(!data.to_string().contains("secret-"));
    let cached = projector.project(&FeedState::Unavailable { last: Some(status) });
    assert!(cached.repositories[0].stale);
    assert!(cached.repositories[0].destinations.iter().all(|d| d.stale));
}

#[test]
fn sync_review_and_pending_work_keep_specific_labels_and_previous_receipts() {
    use meshed_protocol::backup::{BackupStatus, SyncStatus};
    let mut target = destination(
        "personal",
        ResultV1::Blocked,
        None,
        Some("review destination"),
    );
    target.last_verified_sha = Some("b".repeat(40));
    let mut row = repo("notes", State::Blocked, vec![target]);
    for sync in [
        SyncStatus::Idle,
        SyncStatus::Pending,
        SyncStatus::RemoteHistory,
        SyncStatus::Import,
        SyncStatus::RecreateBranch,
        SyncStatus::Conflict,
        SyncStatus::Deletion,
        SyncStatus::Declined,
    ] {
        row.backup = Some(BackupStatus {
            pending_save: Some(meshed_protocol::backup::PendingSave {
                version: "c".repeat(64),
                saved_at: Some(200),
                held: Some(2),
                excluded: Some(3),
            }),
            sync: Some(sync.clone()),
            label: "Notes".into(),
            commit: Some("a".repeat(40)),
            saved_at: Some(100),
            pending: true,
            held: 1,
            excluded: None,
            problem: None,
        });
        let model = StatusProjector::default().project(&current(State::Blocked, vec![row.clone()]));
        let item = &model.repositories[0];
        let backup = item.backup.as_ref().unwrap();
        let label = if sync == SyncStatus::Idle {
            "Sync pending"
        } else {
            sync.label()
        };
        assert_eq!(backup.sync, Some(label));
        let capture = backup.pending_save.as_ref().unwrap();
        assert_eq!(capture.version, "c".repeat(64));
        assert_eq!(capture.saved_at_ms, Some(200000));
        assert_eq!(capture.held, Some(2));
        assert_eq!(capture.excluded, Some(3));
        assert_eq!(backup.version, Some("a".repeat(40)));
        assert_eq!(item.destinations[0].outcome, "Blocked");
        assert_eq!(
            item.destinations[0].last_verified_version,
            Some("b".repeat(40))
        );
        assert_eq!(model.attention_count, Some(1));
    }
}
