mod common;

use meshed_daemon::operations::{Begin, OperationStore};
use meshed_protocol::{ClientId, CommandV1, IdempotencyKey, OperationState, RepoId};

#[test]
fn receipts_survive_restart_and_conflicting_payload_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let path = dir.path().join("operations.json");
    let client = ClientId("authenticated-client".into());
    let key = IdempotencyKey("request-key".into());
    let command = CommandV1::SyncNow {
        repo_id: RepoId("one".into()),
    };
    let mut store = OperationStore::create(&path).unwrap();
    let first = match store.begin(&client, &key, &command).unwrap() {
        Begin::New(op) => op,
        _ => panic!(),
    };
    store
        .finish(
            &first.operation_id,
            OperationState::Succeeded,
            Some(serde_json::json!({"ok": true})),
        )
        .unwrap();
    drop(store);
    let mut store = OperationStore::open(&path).unwrap();
    let replay = match store.begin(&client, &key, &command).unwrap() {
        Begin::Existing(op) => op,
        _ => panic!(),
    };
    assert_eq!(first.operation_id, replay.operation_id);
    assert_eq!(replay.state, OperationState::Succeeded);
    assert_eq!(store.get(&client, &first.operation_id), Some(replay));
    let different = CommandV1::SyncNow {
        repo_id: RepoId("two".into()),
    };
    assert!(matches!(
        store.begin(&client, &key, &different),
        Err(meshed_protocol::ApiErrorV1::IdempotencyConflict)
    ));
    assert!(
        store
            .get(&ClientId("another".into()), &first.operation_id)
            .is_none()
    );
}

#[test]
fn interrupted_operation_is_blocked_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let path = dir.path().join("operations.json");
    let client = ClientId("client".into());
    let key = IdempotencyKey("key".into());
    let command = CommandV1::SyncNow {
        repo_id: RepoId("one".into()),
    };
    let mut store = OperationStore::create(&path).unwrap();
    let op = match store.begin(&client, &key, &command).unwrap() {
        Begin::New(op) => op,
        _ => panic!(),
    };
    store.mark_running(&op.operation_id).unwrap();
    drop(store);
    let mut store = OperationStore::open(&path).unwrap();
    let replay = match store.begin(&client, &key, &command).unwrap() {
        Begin::Existing(op) => op,
        _ => panic!(),
    };
    assert_eq!(replay.operation_id, op.operation_id);
    assert_eq!(replay.state, OperationState::Blocked);
    assert!(matches!(
        store.begin(&client, &IdempotencyKey("new-key".into()), &command),
        Err(meshed_protocol::ApiErrorV1::Internal)
    ));
    drop(store);
    let mut store = OperationStore::open(&path).unwrap();
    assert!(matches!(
        store.begin(&client, &IdempotencyKey("another-key".into()), &command),
        Err(meshed_protocol::ApiErrorV1::Internal)
    ));
}

#[tokio::test]
async fn actor_returns_snapshot_and_rejects_future_cursor() {
    use meshed_daemon::{
        actor::Actor,
        ipc::{ActorContext, ClientGrants, Handler},
        status::StatusJournal,
    };
    use meshed_protocol::{
        AggregateStateV1, ApiErrorV1, CommandResultV1, RequestId, RequestV1, Revision,
        StatusSnapshotV1, VERSION,
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let snapshot = StatusSnapshotV1 {
        sequence: 0,
        registry_revision: Revision(1),
        aggregate: AggregateStateV1::Pending,
        paused: false,
        current_operation: None,
        repositories: vec![],
    };
    let journal = StatusJournal::create(&dir.path().join("status"), snapshot, 10, 4).unwrap();
    let store = OperationStore::create(&dir.path().join("operations")).unwrap();
    let actor = Actor::new(journal, store);
    let ctx = ActorContext {
        client_id: ClientId("client".into()),
        grants: ClientGrants::NativeAdmin,
    };
    let response = actor
        .request(
            ctx.clone(),
            RequestV1 {
                version: VERSION,
                request_id: RequestId("r".into()),
                idempotency_key: None,
                command: CommandV1::Status,
            },
        )
        .await;
    assert!(matches!(response.result, Ok(CommandResultV1::Status(s)) if s.sequence == 0));
    assert!(matches!(
        actor.subscribe(ctx, Some(1)).await,
        Err(ApiErrorV1::InvalidCursor)
    ));
}

#[tokio::test]
async fn actor_subscription_replays_event_after_snapshot() {
    use meshed_daemon::{
        actor::Actor,
        ipc::{ActorContext, ClientGrants, Handler},
        status::StatusJournal,
    };
    use meshed_protocol::{AggregateStateV1, Revision, ServerFrameV1, StatusSnapshotV1};
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let snapshot = StatusSnapshotV1 {
        sequence: 0,
        registry_revision: Revision(1),
        aggregate: AggregateStateV1::Pending,
        paused: false,
        current_operation: None,
        repositories: vec![],
    };
    let journal =
        StatusJournal::create(&dir.path().join("status"), snapshot.clone(), 10, 4).unwrap();
    let store = OperationStore::create(&dir.path().join("operations")).unwrap();
    let actor = Actor::new(journal, store);
    actor
        .publish(snapshot, RepoId("one".into()), None)
        .await
        .unwrap();
    let ctx = ActorContext {
        client_id: ClientId("client".into()),
        grants: ClientGrants::NativeAdmin,
    };
    let mut stream = actor.subscribe(ctx.clone(), Some(0)).await.unwrap();
    assert!(
        matches!(stream.recv().await, Some(ServerFrameV1::Event(e)) if e.sequence == 1 && e.status.sequence == 1)
    );
    let mut confirmed = actor.subscribe_confirmed(ctx, 0).await.unwrap();
    let deadline = std::time::Duration::from_secs(2);
    assert!(
        matches!(tokio::time::timeout(deadline, confirmed.recv()).await.unwrap(), Some(ServerFrameV1::Event(e)) if e.sequence == 1)
    );
    assert!(matches!(
        tokio::time::timeout(deadline, confirmed.recv()).await.unwrap(),
        Some(ServerFrameV1::Subscribed(snapshot)) if snapshot.sequence == 1
    ));
}

#[tokio::test]
async fn replay_overflow_never_confirms_a_lost_subscription() {
    check_interrupted_replay(ReplayFailure::Overflow).await;
}

#[tokio::test]
async fn poisoned_store_blocks_confirmation_and_new_subscriptions() {
    check_interrupted_replay(ReplayFailure::Persistence).await;
}

enum ReplayFailure {
    Overflow,
    Persistence,
}

async fn check_interrupted_replay(failure: ReplayFailure) {
    use meshed_daemon::{
        actor::Actor,
        ipc::{ActorContext, ClientGrants, Handler},
        status::StatusJournal,
    };
    use meshed_protocol::{
        AggregateStateV1, ApiErrorV1, RequestId, RequestV1, Revision, ServerFrameV1,
        StatusSnapshotV1, VERSION,
    };
    use std::{os::unix::fs::PermissionsExt, time::Duration};
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let snapshot = StatusSnapshotV1 {
        sequence: 0,
        registry_revision: Revision(1),
        aggregate: AggregateStateV1::Pending,
        paused: false,
        current_operation: None,
        repositories: vec![],
    };
    let journal =
        StatusJournal::create(&dir.path().join("status"), snapshot.clone(), 32, 1).unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("operations");
    let store = OperationStore::create(&path).unwrap();
    let actor = Actor::new(journal, store)
        .with_registry_mutations(root.join("registry"), root, Default::default())
        .unwrap();
    let ctx = ActorContext {
        client_id: ClientId("client".into()),
        grants: ClientGrants::NativeAdmin,
    };
    let publish = || actor.publish(snapshot.clone(), RepoId("one".into()), None);
    for _ in 0..16 {
        publish().await.unwrap();
    }
    let mut stream = actor.subscribe_confirmed(ctx.clone(), 0).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        // Fill the actor's output so the acknowledgement cannot be enqueued.
        while stream.len() < stream.max_capacity() {
            tokio::task::yield_now().await;
        }
        let latest = match failure {
            ReplayFailure::Overflow => {
                publish().await.unwrap();
                publish().await.unwrap(); // overflows the one-event journal subscription
                18
            }
            ReplayFailure::Persistence => {
                // Force the receipt write to fail before the registry is touched.
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
                let result = actor
                    .request(
                        ctx.clone(),
                        RequestV1 {
                            version: VERSION,
                            request_id: RequestId("pause".into()),
                            idempotency_key: Some(IdempotencyKey("key".into())),
                            command: CommandV1::Pause {
                                repo_id: RepoId("one".into()),
                            },
                        },
                    )
                    .await
                    .result;
                assert_eq!(result, Err(ApiErrorV1::Internal));
                assert!(matches!(
                    actor.subscribe_confirmed(ctx, 16).await,
                    Err(ApiErrorV1::Internal)
                ));
                16
            }
        };
        loop {
            match stream.recv().await {
                Some(ServerFrameV1::Event(_)) => continue,
                Some(ServerFrameV1::ResyncRequired {
                    latest_sequence, ..
                }) if latest_sequence == latest => break,
                frame => panic!("expected resync, got {frame:?}"),
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn sync_now_replays_receipt_and_keeps_running_after_request() {
    use meshed_daemon::{
        actor::{Actor, SyncFuture, SyncRunner},
        ipc::{ActorContext, ClientGrants, Handler},
        status::StatusJournal,
    };
    use meshed_protocol::{
        AggregateStateV1, CommandResultV1, RepositoryPhaseV1, RepositoryStatusV1, RequestId,
        RequestV1, Revision, StatusSnapshotV1, VERSION,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    struct Runner(Arc<AtomicUsize>, Arc<tokio::sync::Notify>);
    impl SyncRunner for Runner {
        fn run(
            &self,
            _: meshed_protocol::OperationId,
            _: String,
            _: u64,
            _: meshed_daemon::registry::Repository,
        ) -> SyncFuture {
            let calls = self.0.clone();
            let notify = self.1.clone();
            Box::pin(async move {
                calls.fetch_add(1, Ordering::SeqCst);
                notify.notified().await;
                (OperationState::Succeeded, None)
            })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let snapshot = StatusSnapshotV1 {
        sequence: 0,
        registry_revision: Revision(7),
        aggregate: AggregateStateV1::Pending,
        paused: false,
        current_operation: None,
        repositories: vec![RepositoryStatusV1 {
            backup: None,
            repository_id: RepoId("one".into()),
            phase: RepositoryPhaseV1::Idle,
            state: AggregateStateV1::Pending,
            destinations: vec![],
        }],
    };
    let journal = StatusJournal::create(&dir.path().join("status"), snapshot, 10, 4).unwrap();
    let store = OperationStore::create(&dir.path().join("operations")).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(tokio::sync::Notify::new());
    let actor = Actor::new(journal, store)
        .with_authorized_runner(Arc::new(Runner(calls.clone(), release.clone())), 1)
        .unwrap();
    let _sink = actor.status_sink(meshed_daemon::registry::Registry {
        revision: 7,
        repositories: [(
            "one".into(),
            meshed_daemon::registry::Repository {
                source: "/tmp/source".into(),
                common_dir: "/tmp/source/.git".into(),
                branch: "main".into(),
                groups: vec![],
                commit_message: "sync".into(),
                command_timeout_seconds: 30,
                ssh_auth_sock: None,
                paused: false,
                sync_mode: "legacy".into(),
                targets: vec![meshed_daemon::registry::Target {
                    id: "origin".into(),
                    url: "/tmp/remote".into(),
                    enabled: true,
                    target_ref: "refs/heads/main".into(),
                    checkpoint_namespace: "refs/meshed/checkpoints".into(),
                }],
            },
        )]
        .into_iter()
        .collect(),
        ..Default::default()
    });
    let ctx = ActorContext {
        client_id: ClientId("client".into()),
        grants: ClientGrants::NativeAdmin,
    };
    let request = RequestV1 {
        version: VERSION,
        request_id: RequestId("one".into()),
        idempotency_key: Some(IdempotencyKey("key".into())),
        command: CommandV1::SyncNow {
            repo_id: RepoId("one".into()),
        },
    };
    let first = actor.request(ctx.clone(), request.clone()).await;
    let id = match first.result.unwrap() {
        CommandResultV1::Operation(op) => op.operation_id,
        _ => panic!(),
    };
    let second = actor.request(ctx.clone(), request).await;
    assert!(matches!(second.result, Ok(CommandResultV1::Operation(op)) if op.operation_id == id));
    let changed = actor
        .request(
            ctx.clone(),
            RequestV1 {
                version: VERSION,
                request_id: RequestId("changed".into()),
                idempotency_key: Some(IdempotencyKey("key".into())),
                command: CommandV1::SyncNow {
                    repo_id: RepoId("two".into()),
                },
            },
        )
        .await;
    assert!(matches!(
        changed.result,
        Err(meshed_protocol::ApiErrorV1::IdempotencyConflict)
    ));
    let status = actor
        .request(
            ctx.clone(),
            RequestV1 {
                version: VERSION,
                request_id: RequestId("status".into()),
                idempotency_key: None,
                command: CommandV1::Status,
            },
        )
        .await;
    assert!(matches!(status.result, Ok(CommandResultV1::Status(_))));
    tokio::task::yield_now().await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // A scheduled tick arriving during a manual sync waits in the same queue.
    let scheduled = ActorContext {
        client_id: ClientId("daemon-scheduler".into()),
        grants: ClientGrants::NativeAdmin,
    };
    let tick = || {
        actor.submit_sync(
            scheduled.clone(),
            IdempotencyKey("key".into()),
            RepoId("one".into()),
        )
    };
    let queued = tick().await.unwrap();
    assert_eq!(queued.state, OperationState::Pending);
    assert_ne!(queued.operation_id, id);
    assert_eq!(tick().await.unwrap(), queued);
    tokio::task::yield_now().await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let shutdown_actor = actor.clone();
    let shutdown = tokio::spawn(async move { shutdown_actor.shutdown_and_drain().await });
    tokio::task::yield_now().await;
    assert!(!shutdown.is_finished());
    let rejected = actor
        .request(
            ctx.clone(),
            RequestV1 {
                version: VERSION,
                request_id: RequestId("rejected".into()),
                idempotency_key: Some(IdempotencyKey("after-shutdown".into())),
                command: CommandV1::SyncNow {
                    repo_id: RepoId("one".into()),
                },
            },
        )
        .await;
    assert!(matches!(
        rejected.result,
        Err(meshed_protocol::ApiErrorV1::Internal)
    ));
    release.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while calls.load(Ordering::SeqCst) != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("queued sync did not run");
    assert!(!shutdown.is_finished());
    release.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(3), shutdown)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let replay = tick().await.unwrap();
    assert_eq!(replay.operation_id, queued.operation_id);
    assert_eq!(replay.state, OperationState::Succeeded);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    for _ in 0..100 {
        let op = actor
            .request(
                ctx.clone(),
                RequestV1 {
                    version: VERSION,
                    request_id: RequestId("get".into()),
                    idempotency_key: None,
                    command: CommandV1::GetOperation {
                        operation_id: id.clone(),
                    },
                },
            )
            .await;
        if matches!(op.result, Ok(CommandResultV1::Operation(ref o)) if o.state == OperationState::Succeeded)
        {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("operation did not finish");
}

#[tokio::test]
async fn sink_publishes_first_partial_and_retains_prior_verification() {
    use meshed_core::targets::{
        Delivery, DeliveryFailure, TargetOutcome, TargetResult, TargetSyncReport,
    };
    use meshed_daemon::{
        actor::{Actor, initial_snapshot},
        ipc::{ActorContext, ClientGrants, Handler},
        registry::{Registry, Repository, Target},
        status::StatusJournal,
    };
    use meshed_protocol::{AggregateStateV1, CommandResultV1, RequestId, RequestV1, VERSION};
    let target = |id: &str| Target {
        id: id.into(),
        url: format!("/tmp/{id}"),
        enabled: true,
        target_ref: "refs/heads/main".into(),
        checkpoint_namespace: "refs/mesh/checkpoints".into(),
    };
    let repo = Repository {
        source: "/tmp/source".into(),
        common_dir: "/tmp/source/.git".into(),
        branch: "main".into(),
        groups: vec![],
        commit_message: "sync".into(),
        command_timeout_seconds: 30,
        ssh_auth_sock: None,
        paused: false,
        sync_mode: "legacy".into(),
        targets: vec![target("one"), target("two")],
    };
    let registry = Registry {
        revision: 1,
        repositories: [("repo".into(), repo)].into_iter().collect(),
        ..Default::default()
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let journal = StatusJournal::create(
        &dir.path().join("status"),
        initial_snapshot(&registry),
        10,
        4,
    )
    .unwrap();
    let store = OperationStore::create(&dir.path().join("operations")).unwrap();
    let actor = Actor::new(journal, store);
    let sink = actor.status_sink(registry);
    let report = TargetSyncReport {
        outcome: TargetOutcome::Partial,
        head: Some("abc".into()),
        targets: vec![
            TargetResult {
                id: "one".into(),
                fetched: None,
                fetch_failed: false,
                integrated: true,
                delivery: Delivery::Verified { sha: "abc".into() },
            },
            TargetResult {
                id: "two".into(),
                fetched: None,
                fetch_failed: false,
                integrated: true,
                delivery: Delivery::Failed {
                    reason: DeliveryFailure::PushFailed,
                },
            },
        ],
    };
    sink.completed(
        &meshed_protocol::OperationId("test".into()),
        "repo",
        1,
        &Ok(report),
    );
    let ctx = ActorContext {
        client_id: ClientId("client".into()),
        grants: ClientGrants::NativeAdmin,
    };
    for _ in 0..100 {
        let response = actor
            .request(
                ctx.clone(),
                RequestV1 {
                    version: VERSION,
                    request_id: RequestId("status".into()),
                    idempotency_key: None,
                    command: CommandV1::Status,
                },
            )
            .await;
        if let Ok(CommandResultV1::Status(s)) = response.result
            && s.sequence > 0
        {
            assert_eq!(s.aggregate, AggregateStateV1::Partial);
            assert!(s.repositories[0].destinations[0].last_verified_at.is_some());
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("status was not published");
}

#[tokio::test]
async fn registry_reconciliation_invalidates_changed_bindings_and_rejects_stale_callbacks() {
    use meshed_core::targets::{Delivery, TargetOutcome, TargetResult, TargetSyncReport};
    use meshed_daemon::{
        actor::{Actor, initial_snapshot},
        ipc::{ActorContext, ClientGrants, Handler},
        registry::{Registry, Repository, Target},
        status::StatusJournal,
    };
    use meshed_protocol::{AggregateStateV1, CommandResultV1, RequestId, RequestV1, VERSION};
    let target = Target {
        id: "one".into(),
        url: "/tmp/one".into(),
        enabled: true,
        target_ref: "refs/heads/main".into(),
        checkpoint_namespace: "refs/mesh/checkpoints".into(),
    };
    let repo = Repository {
        source: "/tmp/source".into(),
        common_dir: "/tmp/source/.git".into(),
        branch: "main".into(),
        groups: vec![],
        commit_message: "sync".into(),
        command_timeout_seconds: 30,
        ssh_auth_sock: None,
        paused: false,
        sync_mode: "legacy".into(),
        targets: vec![target],
    };
    let mut registry = Registry {
        revision: 1,
        repositories: [("repo".into(), repo)].into_iter().collect(),
        ..Default::default()
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let journal = StatusJournal::create(
        &dir.path().join("status"),
        initial_snapshot(&registry),
        10,
        4,
    )
    .unwrap();
    let actor = Actor::new(
        journal,
        OperationStore::create(&dir.path().join("operations")).unwrap(),
    );
    let sink = actor.status_sink(registry.clone());
    let report = || TargetSyncReport {
        outcome: TargetOutcome::Published,
        head: Some("abc".into()),
        targets: vec![TargetResult {
            id: "one".into(),
            fetched: None,
            fetch_failed: false,
            integrated: true,
            delivery: Delivery::Verified { sha: "abc".into() },
        }],
    };
    sink.completed(
        &meshed_protocol::OperationId("test".into()),
        "repo",
        1,
        &Ok(report()),
    );
    let ctx = ActorContext {
        client_id: ClientId("client".into()),
        grants: ClientGrants::NativeAdmin,
    };
    for _ in 0..100 {
        let response = actor
            .request(
                ctx.clone(),
                RequestV1 {
                    version: VERSION,
                    request_id: RequestId("status".into()),
                    idempotency_key: None,
                    command: CommandV1::Status,
                },
            )
            .await;
        if matches!(response.result, Ok(CommandResultV1::Status(ref s)) if s.sequence > 0) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    registry.revision = 2;
    registry.repositories.get_mut("repo").unwrap().targets[0].url = "/tmp/changed".into();
    actor.reconcile_registry(&registry).await.unwrap();
    sink.completed(
        &meshed_protocol::OperationId("test".into()),
        "repo",
        1,
        &Ok(report()),
    );
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    let response = actor
        .request(
            ctx,
            RequestV1 {
                version: VERSION,
                request_id: RequestId("status".into()),
                idempotency_key: None,
                command: CommandV1::Status,
            },
        )
        .await;
    let status = match response.result.unwrap() {
        CommandResultV1::Status(s) => s,
        _ => panic!(),
    };
    assert_eq!(status.registry_revision.0, 2);
    assert_eq!(status.aggregate, AggregateStateV1::Unavailable);
    assert_eq!(
        status.repositories[0].destinations[0].last_verified_sha,
        None
    );
}

#[tokio::test]
async fn pause_is_durable_and_replayed_without_second_revision() {
    use meshed_daemon::{
        actor::{Actor, initial_snapshot},
        ipc::{ActorContext, ClientGrants, Handler},
        queue::RepositoryQueues,
        registry::{Registry, RegistryStore, Repository, Target},
        status::StatusJournal,
    };
    use meshed_protocol::{CommandResultV1, RequestId, RequestV1, VERSION};
    use std::sync::Arc;
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let common = dir.path().join("common");
    std::fs::create_dir(&common).unwrap();
    let target = Target {
        id: "one".into(),
        url: "/tmp/one".into(),
        enabled: true,
        target_ref: "refs/heads/main".into(),
        checkpoint_namespace: "refs/mesh/checkpoints".into(),
    };
    let repo = Repository {
        source: dir.path().to_str().unwrap().into(),
        common_dir: common.to_str().unwrap().into(),
        branch: "main".into(),
        groups: vec![],
        commit_message: "sync".into(),
        command_timeout_seconds: 30,
        ssh_auth_sock: None,
        paused: false,
        sync_mode: "legacy".into(),
        targets: vec![target],
    };
    let registry = Registry {
        revision: 1,
        repositories: [("repo".into(), repo)].into_iter().collect(),
        ..Default::default()
    };
    let path = dir.path().join("registry.json");
    std::fs::write(&path, serde_json::to_vec(&registry).unwrap()).unwrap();
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let journal = StatusJournal::create(
        &dir.path().join("status"),
        initial_snapshot(&registry),
        10,
        4,
    )
    .unwrap();
    let actor = Actor::new(
        journal,
        OperationStore::create(&dir.path().join("operations")).unwrap(),
    )
    .with_registry_mutations(
        std::fs::canonicalize(&path).unwrap(),
        std::fs::canonicalize(dir.path()).unwrap(),
        Arc::new(RepositoryQueues::default()),
    )
    .unwrap();
    actor.reconcile_registry(&registry).await.unwrap();
    let ctx = ActorContext {
        client_id: ClientId("client".into()),
        grants: ClientGrants::NativeAdmin,
    };
    let request = RequestV1 {
        version: VERSION,
        request_id: RequestId("pause".into()),
        idempotency_key: Some(IdempotencyKey("key".into())),
        command: CommandV1::Pause {
            repo_id: RepoId("repo".into()),
        },
    };
    let first = actor.request(ctx.clone(), request.clone()).await;
    assert!(
        matches!(first.result,Ok(CommandResultV1::Operation(ref op)) if op.state==OperationState::Succeeded)
    );
    let second = actor.request(ctx.clone(), request).await;
    assert_eq!(first.result, second.result);
    let loaded = RegistryStore::new(path.clone()).load().unwrap();
    assert_eq!(loaded.revision, 2);
    assert!(loaded.repositories["repo"].paused);
    // A replacement at the same revision is not the repository the user paused.
    let mut swapped = loaded.clone();
    swapped.repositories.get_mut("repo").unwrap().source = "/tmp/replacement".into();
    std::fs::write(&path, serde_json::to_vec(&swapped).unwrap()).unwrap();
    let rejected = actor
        .request(
            ctx.clone(),
            RequestV1 {
                version: VERSION,
                request_id: RequestId("swapped".into()),
                idempotency_key: Some(IdempotencyKey("swapped".into())),
                command: CommandV1::Resume {
                    repo_id: RepoId("repo".into()),
                },
            },
        )
        .await;
    assert!(
        matches!(rejected.result, Ok(CommandResultV1::Operation(op)) if op.state == OperationState::Blocked && op.result.as_ref().unwrap()["reason"] == "stale_revision")
    );
    assert_eq!(RegistryStore::new(path.clone()).load().unwrap(), swapped);
    std::fs::write(&path, serde_json::to_vec(&loaded).unwrap()).unwrap();
    let state_dir = std::fs::canonicalize(dir.path()).unwrap();
    let lease = meshed_core::acquire_lock(&state_dir.join("runner.lock"))
        .unwrap()
        .unwrap();
    let busy_request = RequestV1 {
        version: VERSION,
        request_id: RequestId("busy".into()),
        idempotency_key: Some(IdempotencyKey("busy".into())),
        command: CommandV1::Resume {
            repo_id: RepoId("repo".into()),
        },
    };
    let busy = actor.request(ctx.clone(), busy_request.clone()).await;
    assert!(
        matches!(busy.result, Ok(CommandResultV1::Operation(ref op)) if op.state == OperationState::Blocked && op.result.as_ref().unwrap()["reason"] == "busy")
    );
    drop(lease);
    let replay = actor.request(ctx.clone(), busy_request).await;
    assert_eq!(busy.result, replay.result);
    let mut changed = loaded.clone();
    changed.revision += 1;
    std::fs::write(&path, serde_json::to_vec(&changed).unwrap()).unwrap();
    let stale = actor
        .request(
            ctx,
            RequestV1 {
                version: VERSION,
                request_id: RequestId("stale".into()),
                idempotency_key: Some(IdempotencyKey("stale".into())),
                command: CommandV1::Resume {
                    repo_id: RepoId("repo".into()),
                },
            },
        )
        .await;
    assert!(
        matches!(stale.result, Ok(CommandResultV1::Operation(ref op)) if op.state == OperationState::Blocked && op.result.as_ref().unwrap()["reason"] == "stale_revision")
    );
}

#[test]
fn scheduler_receipts_are_bounded_without_evicting_native_or_interrupted() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let mut store = OperationStore::create(&dir.path().join("operations")).unwrap();
    let scheduler = ClientId("daemon-scheduler".into());
    let native = ClientId("native-admin:1".into());
    let command = CommandV1::SyncNow {
        repo_id: RepoId("one".into()),
    };
    let saved = match store
        .begin(&native, &IdempotencyKey("native".into()), &command)
        .unwrap()
    {
        Begin::New(op) => op,
        _ => panic!(),
    };
    store
        .finish(&saved.operation_id, OperationState::Succeeded, None)
        .unwrap();
    let blocked = match store
        .begin(&scheduler, &IdempotencyKey("blocked".into()), &command)
        .unwrap()
    {
        Begin::New(op) => op,
        _ => panic!(),
    };
    store
        .finish(&blocked.operation_id, OperationState::Blocked, None)
        .unwrap();
    for i in 0..70 {
        let op = match store
            .begin(&scheduler, &IdempotencyKey(format!("tick-{i}")), &command)
            .unwrap()
        {
            Begin::New(op) => op,
            _ => panic!(),
        };
        store
            .finish(
                &op.operation_id,
                if i % 2 == 0 {
                    OperationState::Succeeded
                } else {
                    OperationState::Blocked
                },
                None,
            )
            .unwrap();
    }
    assert!(store.get(&native, &saved.operation_id).is_some());
    assert!(store.get(&scheduler, &blocked.operation_id).is_none());
    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("operations")).unwrap()).unwrap();
    assert!(json["records"].as_array().unwrap().len() <= 66);
}

#[tokio::test]
async fn target_preview_apply_uses_exact_revision_and_stale_preview_is_blocked() {
    use meshed_daemon::{
        actor::{Actor, initial_snapshot},
        ipc::{ActorContext, ClientGrants, Handler},
        queue::RepositoryQueues,
        registry::{Registry, RegistryStore, Repository, Target},
        status::StatusJournal,
    };
    use meshed_protocol::{CommandResultV1, RequestId, RequestV1, Revision, VERSION};
    use std::{os::unix::fs::PermissionsExt, process::Command, sync::Arc};
    fn git(dir: &std::path::Path, args: &[&str]) {
        let out = Command::new("/usr/bin/git")
            .current_dir(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let tmp = common::short_tempdir();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let work = root.join("work");
    let remote = root.join("remote.git");
    let state = root.join("state");
    for p in [&work, &state] {
        std::fs::create_dir(p).unwrap();
    }
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    git(&work, &["init", "-b", "main"]);
    git(&work, &["config", "user.name", "Fixture"]);
    git(&work, &["config", "user.email", "fixture@example.test"]);
    git(&work, &["config", "commit.gpgsign", "false"]);
    std::fs::write(work.join("file"), "one").unwrap();
    git(&work, &["add", "."]);
    git(&work, &["commit", "-m", "initial"]);
    git(
        &root,
        &["init", "--bare", "-b", "main", remote.to_str().unwrap()],
    );
    git(
        &work,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&work, &["push", "origin", "main"]);
    let target = Target {
        id: "origin".into(),
        url: remote.to_str().unwrap().into(),
        enabled: true,
        target_ref: "refs/heads/main".into(),
        checkpoint_namespace: "refs/meshed/checkpoints".into(),
    };
    let repo = Repository {
        source: work.to_str().unwrap().into(),
        common_dir: work.join(".git").to_str().unwrap().into(),
        branch: "main".into(),
        groups: vec![],
        commit_message: "sync".into(),
        command_timeout_seconds: 30,
        ssh_auth_sock: None,
        paused: false,
        sync_mode: "legacy".into(),
        targets: vec![target.clone()],
    };
    let registry = Registry {
        revision: 1,
        repositories: [("repo".into(), repo)].into_iter().collect(),
        ..Default::default()
    };
    let path = root.join("registry");
    std::fs::write(&path, serde_json::to_vec(&registry).unwrap()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let journal =
        StatusJournal::create(&root.join("status"), initial_snapshot(&registry), 10, 4).unwrap();
    let queues = Arc::new(RepositoryQueues::default());
    let actor = Actor::new(
        journal,
        OperationStore::create(&root.join("operations")).unwrap(),
    )
    .with_registry_mutations(path.clone(), state.clone(), queues.clone())
    .unwrap();
    let sink = actor.status_sink(registry.clone());
    let logs = root.join("logs");
    std::fs::create_dir(&logs).unwrap();
    std::fs::set_permissions(&logs, std::fs::Permissions::from_mode(0o700)).unwrap();
    let executor =
        meshed_daemon::scheduler::SyncExecutor::new(path.clone(), state, logs, queues, sink)
            .unwrap();
    let ctx = ActorContext {
        client_id: ClientId("client".into()),
        grants: ClientGrants::NativeAdmin,
    };
    let preview = actor
        .request(
            ctx.clone(),
            RequestV1 {
                version: VERSION,
                request_id: RequestId("preview".into()),
                idempotency_key: None,
                command: CommandV1::PreviewTargets {
                    repo_id: RepoId("repo".into()),
                    expected_revision: Revision(1),
                    targets: serde_json::to_value(vec![target]).unwrap(),
                },
            },
        )
        .await;
    let preview_id = match preview.result.unwrap() {
        CommandResultV1::Targets(v) => v["preview_id"].as_str().unwrap().to_owned(),
        _ => panic!(),
    };
    let apply = actor
        .request(
            ctx.clone(),
            RequestV1 {
                version: VERSION,
                request_id: RequestId("apply".into()),
                idempotency_key: Some(IdempotencyKey("apply".into())),
                command: CommandV1::ApplyTargets {
                    repo_id: RepoId("repo".into()),
                    preview_id: preview_id.clone(),
                    expected_revision: Revision(1),
                },
            },
        )
        .await;
    assert!(
        matches!(apply.result,Ok(CommandResultV1::Operation(op)) if op.state==OperationState::Succeeded)
    );
    assert_eq!(RegistryStore::new(path.clone()).load().unwrap().revision, 2);
    let expected_repo = RegistryStore::new(path.clone())
        .load()
        .unwrap()
        .repositories["repo"]
        .clone();
    executor
        .run(
            &meshed_protocol::OperationId("test".into()),
            "repo",
            2,
            &expected_repo,
        )
        .await
        .unwrap();
    for _ in 0..100 {
        let response = actor
            .request(
                ctx.clone(),
                RequestV1 {
                    version: VERSION,
                    request_id: RequestId("status".into()),
                    idempotency_key: None,
                    command: CommandV1::Status,
                },
            )
            .await;
        if matches!(response.result, Ok(CommandResultV1::Status(ref s)) if s.registry_revision.0 == 2 && s.repositories[0].state == meshed_protocol::AggregateStateV1::Synchronized)
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let response = actor
        .request(
            ctx.clone(),
            RequestV1 {
                version: VERSION,
                request_id: RequestId("status".into()),
                idempotency_key: None,
                command: CommandV1::Status,
            },
        )
        .await;
    assert!(
        matches!(response.result, Ok(CommandResultV1::Status(s)) if s.registry_revision.0 == 2 && s.repositories[0].state == meshed_protocol::AggregateStateV1::Synchronized)
    );
    let stale = actor
        .request(
            ctx,
            RequestV1 {
                version: VERSION,
                request_id: RequestId("stale".into()),
                idempotency_key: Some(IdempotencyKey("stale".into())),
                command: CommandV1::ApplyTargets {
                    repo_id: RepoId("repo".into()),
                    preview_id,
                    expected_revision: Revision(1),
                },
            },
        )
        .await;
    assert!(
        matches!(stale.result,Ok(CommandResultV1::Operation(op)) if op.state==OperationState::Blocked)
    );
    assert_eq!(RegistryStore::new(path).load().unwrap().revision, 2);
}

#[tokio::test]
async fn enrollment_preview_has_no_remote_writes_and_apply_is_paused() {
    use meshed_daemon::{
        actor::{Actor, initial_snapshot},
        ipc::{ActorContext, ClientGrants, Handler},
        queue::RepositoryQueues,
        registry::{Registry, RegistryStore},
        status::StatusJournal,
    };
    use meshed_protocol::{CommandResultV1, RequestId, RequestV1, Revision, VERSION};
    use std::{os::unix::fs::PermissionsExt, process::Command, sync::Arc};
    fn git(dir: &std::path::Path, args: &[&str]) -> String {
        let out = Command::new("/usr/bin/git")
            .current_dir(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
    let tmp = common::short_tempdir();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let work = root.join("work");
    let remote = root.join("remote.git");
    let state = root.join("state");
    for p in [&work, &state] {
        std::fs::create_dir(p).unwrap();
    }
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    git(&work, &["init", "-b", "main"]);
    git(&work, &["config", "user.name", "Fixture"]);
    git(&work, &["config", "user.email", "fixture@example.test"]);
    git(&work, &["config", "commit.gpgsign", "false"]);
    std::fs::write(work.join("file"), "one").unwrap();
    git(&work, &["add", "."]);
    git(&work, &["commit", "-m", "initial"]);
    git(
        &root,
        &["init", "--bare", "-b", "main", remote.to_str().unwrap()],
    );
    git(
        &work,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&work, &["push", "origin", "main"]);
    git(
        &work,
        &["remote", "add", "mirror", remote.to_str().unwrap()],
    );
    let registry = Registry {
        revision: 1,
        repositories: Default::default(),
        ..Default::default()
    };
    let path = root.join("registry");
    std::fs::write(&path, serde_json::to_vec(&registry).unwrap()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let journal =
        StatusJournal::create(&root.join("status"), initial_snapshot(&registry), 10, 4).unwrap();
    let actor = Actor::new(
        journal,
        OperationStore::create(&root.join("operations")).unwrap(),
    )
    .with_registry_mutations(path.clone(), state, Arc::new(RepositoryQueues::default()))
    .unwrap();
    actor.reconcile_registry(&registry).await.unwrap();
    let ctx = ActorContext {
        client_id: ClientId("client".into()),
        grants: ClientGrants::NativeAdmin,
    };
    let before = git(
        &remote,
        &["for-each-ref", "--format=%(refname) %(objectname)"],
    );
    let config = serde_json::json!({"version":1,"commandTimeoutSeconds":30,"repos":[{"id":"repo","path":work,"branch":"main","commitMessage":"chore: sync","groups":[],"remotes":[{"name":"origin","url":remote},{"name":"mirror","url":remote}]}]});
    let response = actor
        .request(
            ctx.clone(),
            RequestV1 {
                version: VERSION,
                request_id: RequestId("preview".into()),
                idempotency_key: None,
                command: CommandV1::PreviewEnrollment {
                    config: serde_json::json!({"id":"repo","config":config}),
                },
            },
        )
        .await;
    let data = match response.result.unwrap() {
        CommandResultV1::Enrollment(v) => v,
        _ => panic!(),
    };
    assert_eq!(data["write_capability_verified"], false);
    assert_eq!(data["details"]["advertised"].as_array().unwrap().len(), 2);
    assert_eq!(
        git(
            &remote,
            &["for-each-ref", "--format=%(refname) %(objectname)"]
        ),
        before
    );
    let response = actor
        .request(
            ctx,
            RequestV1 {
                version: VERSION,
                request_id: RequestId("apply".into()),
                idempotency_key: Some(IdempotencyKey("enroll".into())),
                command: CommandV1::ApplyEnrollment {
                    preview_id: data["preview_id"].as_str().unwrap().into(),
                    expected_revision: Revision(1),
                },
            },
        )
        .await;
    assert!(
        matches!(response.result,Ok(CommandResultV1::Operation(op)) if op.state==OperationState::Succeeded)
    );
    let loaded = RegistryStore::new(path).load().unwrap();
    assert_eq!(loaded.revision, 2);
    assert!(loaded.repositories["repo"].paused);
    assert_eq!(
        git(
            &remote,
            &["for-each-ref", "--format=%(refname) %(objectname)"]
        ),
        before
    );
}

#[test]
fn untouched_pending_receipt_is_resolved_without_blocking_other_work() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let path = dir.path().join("operations");
    let client = ClientId("client".into());
    let key = IdempotencyKey("first".into());
    let command = CommandV1::Pause {
        repo_id: RepoId("repo".into()),
    };
    let mut store = OperationStore::create(&path).unwrap();
    let op = match store.begin(&client, &key, &command).unwrap() {
        Begin::New(op) => op,
        _ => panic!(),
    };
    drop(store);
    let mut store = OperationStore::open(&path).unwrap();
    assert_eq!(
        store.get(&client, &op.operation_id).unwrap().state,
        OperationState::Failed
    );
    assert!(matches!(
        store.begin(&client, &IdempotencyKey("second".into()), &command),
        Ok(Begin::New(_))
    ));
}

#[test]
fn exact_registry_publication_evidence_recovers_only_matching_candidate() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let path = dir.path().join("operations");
    let client = ClientId("client".into());
    let command = CommandV1::Pause {
        repo_id: RepoId("repo".into()),
    };
    let mut store = OperationStore::create(&path).unwrap();
    let op = match store
        .begin(&client, &IdempotencyKey("edit".into()), &command)
        .unwrap()
    {
        Begin::New(op) => op,
        _ => panic!(),
    };
    let original = serde_json::json!({"version":2,"revision":1,"repositories":{"repo":{"source":"/tmp/source","common_dir":"/tmp/source/.git","branch":"main","groups":[],"commit_message":"sync","command_timeout_seconds":30,"ssh_auth_sock":null,"paused":false,"sync_mode":"legacy","targets":[{"id":"origin","url":"/tmp/remote","enabled":true,"target_ref":"refs/heads/main","checkpoint_namespace":"refs/meshed/checkpoints"}]}}});
    let mut candidate = original.clone();
    candidate["revision"] = 2.into();
    candidate["repositories"]["repo"]["paused"] = true.into();
    store
        .pin_registry_publication(&op.operation_id, &original, &candidate)
        .unwrap();
    drop(store);
    let mut store = OperationStore::open(&path).unwrap();
    let mut wrong = candidate.clone();
    wrong["repositories"]["repo"]["branch"] = "other".into();
    assert!(
        store
            .recover_registry_publication(&op.operation_id, &wrong)
            .is_err()
    );
    assert!(
        store
            .begin(&client, &IdempotencyKey("other".into()), &command)
            .is_err()
    );
    let recovered = store
        .recover_registry_publication(&op.operation_id, &candidate)
        .unwrap();
    assert_eq!(recovered.state, OperationState::Succeeded);
    assert!(
        store
            .begin(&client, &IdempotencyKey("next".into()), &command)
            .is_ok()
    );
}

#[test]
fn legacy_pending_receipt_remains_ambiguous_after_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let path = dir.path().join("operations");
    let client = ClientId("client".into());
    let command = CommandV1::SyncNow {
        repo_id: RepoId("repo".into()),
    };
    let mut store = OperationStore::create(&path).unwrap();
    let op = match store
        .begin(&client, &IdempotencyKey("old".into()), &command)
        .unwrap()
    {
        Begin::New(op) => op,
        _ => panic!(),
    };
    drop(store);
    let mut json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    json["version"] = 1.into();
    std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
    let mut store = OperationStore::open(&path).unwrap();
    assert_eq!(
        store.get(&client, &op.operation_id).unwrap().state,
        OperationState::Blocked
    );
    assert!(
        store
            .begin(&client, &IdempotencyKey("new".into()), &command)
            .is_err()
    );
}

#[tokio::test]
async fn startup_reconciles_exact_published_registry_before_receipt() {
    use meshed_daemon::{
        actor::{Actor, initial_snapshot},
        ipc::{ActorContext, ClientGrants, Handler},
        queue::RepositoryQueues,
        registry::{Registry, Repository, Target},
        status::StatusJournal,
    };
    use meshed_protocol::{CommandResultV1, RequestId, RequestV1, VERSION};
    use std::{os::unix::fs::PermissionsExt, sync::Arc};
    let tmp = common::short_tempdir();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let repo = Repository {
        source: "/tmp/source".into(),
        common_dir: "/tmp/source/.git".into(),
        branch: "main".into(),
        groups: vec![],
        commit_message: "sync".into(),
        command_timeout_seconds: 30,
        ssh_auth_sock: None,
        paused: false,
        sync_mode: "legacy".into(),
        targets: vec![Target {
            id: "origin".into(),
            url: "/tmp/remote".into(),
            enabled: true,
            target_ref: "refs/heads/main".into(),
            checkpoint_namespace: "refs/meshed/checkpoints".into(),
        }],
    };
    let before = Registry {
        revision: 1,
        repositories: [("repo".into(), repo)].into_iter().collect(),
        ..Default::default()
    };
    let mut after = before.clone();
    after.revision = 2;
    after.repositories.get_mut("repo").unwrap().paused = true;
    let path = root.join("registry");
    std::fs::write(&path, serde_json::to_vec(&after).unwrap()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let journal =
        StatusJournal::create(&root.join("status"), initial_snapshot(&before), 10, 4).unwrap();
    drop(journal);
    let client = ClientId("client".into());
    let key = IdempotencyKey("pause".into());
    let command = CommandV1::Pause {
        repo_id: RepoId("repo".into()),
    };
    let op_path = root.join("operations");
    let mut store = OperationStore::create(&op_path).unwrap();
    let op = match store.begin(&client, &key, &command).unwrap() {
        Begin::New(op) => op,
        _ => panic!(),
    };
    store.mark_running(&op.operation_id).unwrap();
    store
        .pin_registry_publication(
            &op.operation_id,
            &serde_json::to_value(&before).unwrap(),
            &serde_json::to_value(&after).unwrap(),
        )
        .unwrap();
    drop(store);
    let journal = StatusJournal::open(&root.join("status"), 10, 4).unwrap();
    let store = OperationStore::open(&op_path).unwrap();
    assert!(store.recovery_required());
    let actor = Actor::new(journal, store)
        .with_registry_mutations(path, root.clone(), Arc::new(RepositoryQueues::default()))
        .unwrap();
    assert!(!actor.recover_registry_publications().await.unwrap());
    let ctx = ActorContext {
        client_id: client,
        grants: ClientGrants::NativeAdmin,
    };
    let response = actor
        .request(
            ctx.clone(),
            RequestV1 {
                version: VERSION,
                request_id: RequestId("status".into()),
                idempotency_key: None,
                command: CommandV1::Status,
            },
        )
        .await;
    assert!(
        matches!(response.result,Ok(CommandResultV1::Status(s)) if s.registry_revision.0==2 && s.paused)
    );
    let response = actor
        .request(
            ctx,
            RequestV1 {
                version: VERSION,
                request_id: RequestId("get".into()),
                idempotency_key: None,
                command: CommandV1::GetOperation {
                    operation_id: op.operation_id,
                },
            },
        )
        .await;
    assert!(
        matches!(response.result,Ok(CommandResultV1::Operation(op)) if op.state==OperationState::Succeeded)
    );
}

#[test]
fn exact_original_recovers_unpublished_edit_but_preserves_unrelated_git_ambiguity() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let path = dir.path().join("ops");
    let client = ClientId("client".into());
    let mut store = OperationStore::create(&path).unwrap();
    let edit = match store
        .begin(
            &client,
            &IdempotencyKey("edit".into()),
            &CommandV1::Pause {
                repo_id: RepoId("repo".into()),
            },
        )
        .unwrap()
    {
        Begin::New(op) => op,
        _ => panic!(),
    };
    store.mark_running(&edit.operation_id).unwrap();
    let before = serde_json::json!({"version":2,"revision":1,"repositories":{"repo":{"source":"/tmp/source","common_dir":"/tmp/source/.git","branch":"main","groups":[],"commit_message":"sync","command_timeout_seconds":30,"ssh_auth_sock":null,"paused":false,"sync_mode":"legacy","targets":[{"id":"origin","url":"/tmp/remote","enabled":true,"target_ref":"refs/heads/main","checkpoint_namespace":"refs/meshed/checkpoints"}]}}});
    let mut after = before.clone();
    after["revision"] = 2.into();
    after["repositories"]["repo"]["paused"] = true.into();
    store
        .pin_registry_publication(&edit.operation_id, &before, &after)
        .unwrap();
    let sync = match store
        .begin(
            &client,
            &IdempotencyKey("sync".into()),
            &CommandV1::SyncNow {
                repo_id: RepoId("repo".into()),
            },
        )
        .unwrap()
    {
        Begin::New(op) => op,
        _ => panic!(),
    };
    store.mark_running(&sync.operation_id).unwrap();
    drop(store);
    let mut store = OperationStore::open(&path).unwrap();
    let recovered = store
        .recover_registry_publication(&edit.operation_id, &before)
        .unwrap();
    assert_eq!(recovered.state, OperationState::Failed);
    assert!(store.recovery_required());
    assert_eq!(
        store.get(&client, &sync.operation_id).unwrap().state,
        OperationState::Blocked
    );
}

#[tokio::test]
async fn read_only_actor_replays_existing_receipts_and_rejects_key_conflicts() {
    use meshed_daemon::{
        actor::Actor,
        ipc::{ActorContext, ClientGrants, Handler},
        status::StatusJournal,
    };
    use meshed_protocol::{
        AggregateStateV1, CommandResultV1, RequestId, RequestV1, Revision, StatusSnapshotV1,
        VERSION,
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let client = ClientId("client".into());
    let key = IdempotencyKey("key".into());
    let command = CommandV1::Pause {
        repo_id: RepoId("repo".into()),
    };
    let mut store = OperationStore::create(&dir.path().join("operations")).unwrap();
    let op = match store.begin(&client, &key, &command).unwrap() {
        Begin::New(op) => op,
        _ => panic!(),
    };
    let terminal = store
        .finish(&op.operation_id, OperationState::Succeeded, None)
        .unwrap();
    let snapshot = StatusSnapshotV1 {
        sequence: 0,
        registry_revision: Revision(1),
        aggregate: AggregateStateV1::Unavailable,
        paused: false,
        current_operation: None,
        repositories: vec![],
    };
    let journal = StatusJournal::create(&dir.path().join("status"), snapshot, 4, 4).unwrap();
    let actor = Actor::new(journal, store);
    let ctx = ActorContext {
        client_id: client,
        grants: ClientGrants::NativeAdmin,
    };
    let request = RequestV1 {
        version: VERSION,
        request_id: RequestId("replay".into()),
        idempotency_key: Some(key.clone()),
        command,
    };
    let replay = actor.request(ctx.clone(), request).await;
    assert!(matches!(replay.result,Ok(CommandResultV1::Operation(op)) if op==terminal));
    let conflict = actor
        .request(
            ctx,
            RequestV1 {
                version: VERSION,
                request_id: RequestId("conflict".into()),
                idempotency_key: Some(key),
                command: CommandV1::Resume {
                    repo_id: RepoId("repo".into()),
                },
            },
        )
        .await;
    assert!(matches!(
        conflict.result,
        Err(meshed_protocol::ApiErrorV1::IdempotencyConflict)
    ));
}

#[tokio::test]
async fn sync_completion_receipt_survives_response_loss_without_recovery_gate() {
    use meshed_core::targets::{Delivery, TargetOutcome, TargetResult, TargetSyncReport};
    use meshed_daemon::{
        actor::{Actor, initial_snapshot},
        registry::{Registry, Repository, Target},
        status::StatusJournal,
    };
    let tmp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        tmp.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let repo = Repository {
        source: "/tmp/source".into(),
        common_dir: "/tmp/source/.git".into(),
        branch: "main".into(),
        groups: vec![],
        commit_message: "sync".into(),
        command_timeout_seconds: 30,
        ssh_auth_sock: None,
        paused: false,
        sync_mode: "legacy".into(),
        targets: vec![Target {
            id: "origin".into(),
            url: "/tmp/remote".into(),
            enabled: true,
            target_ref: "refs/heads/main".into(),
            checkpoint_namespace: "refs/meshed/checkpoints".into(),
        }],
    };
    let registry = Registry {
        revision: 1,
        repositories: [("repo".into(), repo)].into_iter().collect(),
        ..Default::default()
    };
    let path = tmp.path().join("operations");
    let client = ClientId("client".into());
    let key = IdempotencyKey("sync".into());
    let command = CommandV1::SyncNow {
        repo_id: RepoId("repo".into()),
    };
    let mut store = OperationStore::create(&path).unwrap();
    let op = match store.begin(&client, &key, &command).unwrap() {
        Begin::New(op) => op,
        _ => panic!(),
    };
    store.mark_running(&op.operation_id).unwrap();
    let journal = StatusJournal::create(
        &tmp.path().join("status"),
        initial_snapshot(&registry),
        4,
        4,
    )
    .unwrap();
    let actor = Actor::new(journal, store);
    let sink = actor.status_sink(registry);
    let report = TargetSyncReport {
        outcome: TargetOutcome::Published,
        head: Some("abc".into()),
        targets: vec![TargetResult {
            id: "origin".into(),
            fetched: None,
            fetch_failed: false,
            integrated: true,
            delivery: Delivery::Verified { sha: "abc".into() },
        }],
    };
    std::fs::remove_file(tmp.path().join("status")).unwrap();
    sink.completed(&op.operation_id, "repo", 1, &Ok(report));
    assert!(sink.flush().await.is_err());
    drop(sink);
    drop(actor);
    let store = OperationStore::open(&path).unwrap();
    assert!(!store.recovery_required());
    assert_eq!(
        store.get(&client, &op.operation_id).unwrap().state,
        OperationState::Succeeded
    );
}

#[test]
fn interrupted_file_outputs_keep_pins_without_blocking_other_writes() {
    use meshed_core::backup::read::Version;
    use meshed_protocol::{
        ApiErrorV1, RootId, TargetId,
        backup::{BackupCommand, FileCommand, Selection},
    };
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let path = dir.path().join("operations.json");
    let client = ClientId("client".into());
    let source = RootId("source".into());
    let version = Version {
        commit: "a".repeat(40),
        tree: "b".repeat(40),
        time: 123,
    };
    let files = |cmd| CommandV1::Backup(BackupCommand::Files(Box::new(cmd)));
    let extract = files(FileCommand::Extract {
        selection: Selection {
            source: source.clone(),
            version: None,
            target: None,
            path: None,
        },
        directory: "/new".into(),
    });
    let export = files(FileCommand::Export {
        source,
        target: TargetId("copy".into()),
        file: "/record".into(),
    });
    let mut store = OperationStore::create(&path).unwrap();
    let key = IdempotencyKey("extract".into());
    let other = IdempotencyKey("export".into());
    for command in [&CommandV1::Status, &extract] {
        assert!(matches!(
            store.begin_output(&client, &key, command, 7, None),
            Err(ApiErrorV1::InvalidRequest)
        ));
    }
    let Begin::New(first) = store
        .begin_output(&client, &key, &extract, 7, Some(&version))
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(first.state, OperationState::Running);
    let Begin::New(second) = store
        .begin_output(&client, &other, &export, 7, None)
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(second.state, OperationState::Running);
    let read =
        || serde_json::from_slice::<serde_json::Value>(&std::fs::read(&path).unwrap()).unwrap();
    let saved = read();
    assert_eq!(
        saved["records"][0]["output_pin"],
        serde_json::json!({"revision":7,"version":version})
    );
    drop(store);
    for _ in 0..2 {
        let mut store = OperationStore::open(&path).unwrap();
        assert!(!store.recovery_required());
        let current = read();
        for (i, (k, c, v, original)) in [
            (&key, &extract, Some(&version), &first),
            (&other, &export, None, &second),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(
                current["records"][i]["output_pin"],
                saved["records"][i]["output_pin"]
            );
            assert_eq!(
                current["records"][i]["command"],
                serde_json::to_value(c).unwrap()
            );
            let Begin::Existing(replay) = store.begin_output(&client, k, c, 9, v).unwrap() else {
                panic!()
            };
            assert_eq!(replay.operation_id, original.operation_id);
            assert_eq!(replay.state, OperationState::Blocked);
            assert!(
                store
                    .finish(&replay.operation_id, OperationState::Succeeded, None)
                    .is_err()
            );
        }
        assert!(matches!(
            store.begin_output(&client, &key, &export, 7, None),
            Err(ApiErrorV1::IdempotencyConflict)
        ));
    }
    let mut store = OperationStore::open(&path).unwrap();
    let retry = IdempotencyKey("new-key".into());
    let Begin::New(op) = store
        .begin_output(&client, &retry, &export, 9, None)
        .unwrap()
    else {
        panic!()
    };
    let result = serde_json::json!({"files":{"record":"/record"}});
    let done = store
        .finish(&op.operation_id, OperationState::Succeeded, Some(result))
        .unwrap();
    drop(store);
    assert_eq!(
        OperationStore::open(&path)
            .unwrap()
            .replay(&client, &retry, &export)
            .unwrap(),
        Some(done)
    );
}
