use meshed_daemon::status::{StatusError, StatusJournal, SubscribeError};
use meshed_protocol::{AggregateStateV1, RepoId, Revision, StatusSnapshotV1};
use std::os::unix::fs::PermissionsExt;

fn snapshot() -> StatusSnapshotV1 {
    StatusSnapshotV1 {
        sequence: 0,
        registry_revision: Revision(1),
        aggregate: AggregateStateV1::Unavailable,
        paused: false,
        current_operation: None,
        repositories: vec![],
    }
}
#[test]
fn snapshot_subscription_replays_intervening_event() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut journal =
        StatusJournal::create(&dir.path().join("events.json"), snapshot(), 4, 4).unwrap();
    let watermark = journal.snapshot().sequence;
    journal
        .publish(snapshot(), RepoId("one".into()), None)
        .unwrap();
    let subscription = journal.subscribe(watermark).unwrap();
    assert_eq!(subscription.replay.len(), 1);
    assert_eq!(subscription.replay[0].sequence, 1);
    assert_eq!(subscription.replay[0].status.sequence, 1);
}
#[test]
fn cursor_and_restart_are_checked() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("events.json");
    let mut journal = StatusJournal::create(&path, snapshot(), 1, 1).unwrap();
    assert!(matches!(
        journal.subscribe(1),
        Err(SubscribeError::InvalidCursor)
    ));
    journal
        .publish(snapshot(), RepoId("one".into()), None)
        .unwrap();
    let mut success = snapshot();
    success.aggregate = AggregateStateV1::Synchronized;
    journal
        .publish(success, RepoId("one".into()), None)
        .unwrap();
    assert!(matches!(
        journal.subscribe(0),
        Err(SubscribeError::ResyncRequired {
            oldest_sequence: 2,
            latest_sequence: 2
        })
    ));
    drop(journal);
    let mut journal = StatusJournal::open(&path, 1, 1).unwrap();
    assert_eq!(journal.snapshot().sequence, 2);
    assert_eq!(journal.snapshot().aggregate, AggregateStateV1::Unavailable);
    assert!(matches!(
        journal.subscribe(1),
        Err(SubscribeError::ResyncRequired {
            oldest_sequence: 3,
            latest_sequence: 2
        })
    ));
    let watermark = journal.snapshot().sequence;
    let event = journal
        .publish(snapshot(), RepoId("one".into()), None)
        .unwrap();
    assert_eq!(event.sequence, 3);
    assert_eq!(journal.subscribe(watermark).unwrap().replay, [event]);
}

#[test]
fn restart_rejects_inconsistent_replay_and_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("events.json");
    let mut journal = StatusJournal::create(&path, snapshot(), 4, 1).unwrap();
    for _ in 0..3 {
        journal
            .publish(snapshot(), RepoId("one".into()), None)
            .unwrap();
    }
    drop(journal);
    let intact: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let rejects = |value: &serde_json::Value| {
        let bytes = serde_json::to_vec(value).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        assert!(matches!(
            StatusJournal::open(&path, 4, 1),
            Err(StatusError::Invalid)
        ));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    };
    for index in [1, 2] {
        let mut truncated = intact.clone();
        truncated["events"].as_array_mut().unwrap().remove(index);
        rejects(&truncated);
    }
    let mut mismatch = intact.clone();
    mismatch["snapshot"]["paused"] = true.into();
    rejects(&mismatch);
    let mut mismatch = intact.clone();
    mismatch["events"][0]["registry_revision"] = 2.into();
    rejects(&mismatch);
    let mut zero = intact;
    zero["events"] = serde_json::json!([zero["events"][0]]);
    zero["snapshot"]["sequence"] = 0.into();
    zero["events"][0]["sequence"] = 0.into();
    zero["events"][0]["status"]["sequence"] = 0.into();
    rejects(&zero);
}

#[test]
fn exhausted_sequence_never_wraps_or_silently_skips_a_gap() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("events.json");
    let mut journal = StatusJournal::create(&path, snapshot(), 4, 1).unwrap();
    journal
        .publish(snapshot(), RepoId("one".into()), None)
        .unwrap();
    drop(journal);
    let mut stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    stored["snapshot"]["sequence"] = u64::MAX.into();
    stored["events"][0]["sequence"] = u64::MAX.into();
    stored["events"][0]["status"]["sequence"] = u64::MAX.into();
    let event = stored["events"][0].clone();
    stored["events"].as_array_mut().unwrap().push(event);
    std::fs::write(&path, serde_json::to_vec(&stored).unwrap()).unwrap();
    assert!(matches!(
        StatusJournal::open(&path, 4, 1),
        Err(StatusError::Invalid)
    ));
    stored["events"].as_array_mut().unwrap().pop();
    std::fs::write(&path, serde_json::to_vec(&stored).unwrap()).unwrap();
    let mut journal = StatusJournal::open(&path, 4, 1).unwrap();
    assert!(matches!(
        journal.publish(snapshot(), RepoId("one".into()), None),
        Err(StatusError::Capacity)
    ));
    assert!(matches!(
        journal.subscribe(u64::MAX - 1),
        Err(SubscribeError::ResyncRequired { .. })
    ));
}

#[test]
fn failed_publication_cannot_enter_replay() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("events.json");
    let mut journal = StatusJournal::create(&path, snapshot(), 4, 1).unwrap();
    let subscriber = journal.subscribe(0).unwrap().receiver;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(
        journal
            .publish(snapshot(), RepoId("one".into()), None)
            .is_err()
    );
    assert_eq!(journal.snapshot().sequence, 0);
    assert!(subscriber.is_closed());
    assert!(matches!(
        journal.subscribe(0),
        Err(SubscribeError::ResyncRequired { .. })
    ));
}
#[tokio::test]
async fn slow_subscriber_is_closed_and_other_subscriber_receives_events() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut journal =
        StatusJournal::create(&dir.path().join("events.json"), snapshot(), 4, 1).unwrap();
    let mut slow = journal.subscribe(0).unwrap().receiver;
    let mut fast = journal.subscribe(0).unwrap().receiver;
    journal
        .publish(snapshot(), RepoId("one".into()), None)
        .unwrap();
    assert_eq!(fast.recv().await.unwrap().sequence, 1);
    journal
        .publish(snapshot(), RepoId("one".into()), None)
        .unwrap();
    assert_eq!(fast.recv().await.unwrap().sequence, 2);
    assert_eq!(slow.recv().await.unwrap().sequence, 1);
    assert!(slow.recv().await.is_none());
}
#[test]
fn lost_corrupt_and_symlinked_journals_fail_closed() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("events.json");
    assert!(StatusJournal::open(&path, 4, 1).is_err());
    std::fs::write(&path, b"broken").unwrap();
    assert!(StatusJournal::open(&path, 4, 1).is_err());
    let link = dir.path().join("link");
    symlink(&path, &link).unwrap();
    assert!(StatusJournal::open(&link, 4, 1).is_err());
}
#[test]
fn classification_preserves_partial_and_stale_evidence() {
    use meshed_daemon::status::{aggregate, classify_repository, retain_verification};
    use meshed_protocol::{
        DeliveryResultV1 as Result, DestinationStatusV1 as Destination, RepositoryPhaseV1,
        RepositoryStatusV1, TargetBindingV1, TargetId,
    };
    let target = |id: &str, result| Destination {
        target_id: TargetId(id.into()),
        label: None,
        role: None,
        enabled: true,
        latest_result: result,
        reason: None,
        last_verified_at: None,
        last_verified_sha: None,
        binding: TargetBindingV1 {
            fingerprint: id.into(),
        },
    };
    let mut repo = RepositoryStatusV1 {
        backup: None,
        repository_id: RepoId("repo".into()),
        phase: RepositoryPhaseV1::Idle,
        state: AggregateStateV1::Unavailable,
        destinations: vec![
            target("one", Result::Delivered),
            target("two", Result::Failed),
        ],
    };
    assert_eq!(
        classify_repository(&repo, false, false, &[true, false]),
        AggregateStateV1::Partial
    );
    assert_eq!(
        classify_repository(&repo, true, false, &[false, false]),
        AggregateStateV1::Unavailable
    );
    repo.destinations.push(target("three", Result::Blocked));
    assert_eq!(
        classify_repository(&repo, false, false, &[true, false, false]),
        AggregateStateV1::Blocked
    );
    assert_eq!(
        aggregate([AggregateStateV1::Pending, AggregateStateV1::Running]),
        AggregateStateV1::Running
    );
    let mut old = target("one", Result::Delivered);
    old.last_verified_at = Some("then".into());
    let mut current = target("one", Result::Failed);
    retain_verification(&old, &mut current, &old.binding);
    assert_eq!(current.last_verified_at.as_deref(), Some("then"));
    current.binding.fingerprint = "changed".into();
    retain_verification(&old, &mut current, &old.binding);
    assert_eq!(current.last_verified_at, None);
}
