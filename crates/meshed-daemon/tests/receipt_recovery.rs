use meshed_daemon::operations::{Begin, OperationStore};
use meshed_protocol::{ClientId, CommandV1, IdempotencyKey, OperationState, RepoId};
use std::os::unix::fs::PermissionsExt;

#[test]
fn uncertain_receipt_blocks_new_work_without_a_recovery_flag() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("operations");
    let client = ClientId("native".into());
    let key = IdempotencyKey("interrupted".into());
    let command = CommandV1::SyncNow {
        repo_id: RepoId("one".into()),
    };
    let mut store = OperationStore::create(&path).unwrap();
    let Begin::New(op) = store.begin(&client, &key, &command).unwrap() else {
        panic!("expected a new operation");
    };
    store.mark_running(&op.operation_id).unwrap();
    drop(store);
    let store = OperationStore::open(&path).unwrap();
    let blocked = store.get(&client, &op.operation_id).unwrap();
    assert_eq!(blocked.state, OperationState::Blocked);
    drop(store);

    let mut data: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    data.as_object_mut().unwrap().remove("recovery_required");
    std::fs::write(&path, serde_json::to_vec(&data).unwrap()).unwrap();
    for _ in 0..2 {
        let mut store = OperationStore::open(&path).unwrap();
        assert!(store.recovery_required());
        assert_eq!(
            store.replay(&client, &key, &command).unwrap(),
            Some(blocked.clone())
        );
        assert!(matches!(
            store.replay(
                &client,
                &key,
                &CommandV1::Pause {
                    repo_id: RepoId("one".into())
                }
            ),
            Err(meshed_protocol::ApiErrorV1::IdempotencyConflict)
        ));
        assert!(
            store
                .begin(&client, &IdempotencyKey("new".into()), &command)
                .is_err()
        );
    }
}

#[test]
fn inconsistent_registry_evidence_is_rejected_without_rewriting_receipts() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("operations");
    let mut store = OperationStore::create(&path).unwrap();
    let Begin::New(op) = store
        .begin(
            &ClientId("native".into()),
            &IdempotencyKey("sync".into()),
            &CommandV1::SyncNow {
                repo_id: RepoId("one".into()),
            },
        )
        .unwrap()
    else {
        panic!("expected a new operation");
    };
    store.mark_running(&op.operation_id).unwrap();
    drop(store);
    let mut data: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    data["records"][0]["publication"] = serde_json::json!({
        "before_revision": 1, "before_digest": "a".repeat(64),
        "after_revision": 2, "after_digest": "b".repeat(64)
    });
    let assert_rejected = |data: &serde_json::Value| {
        let malformed = serde_json::to_vec(data).unwrap();
        std::fs::write(&path, &malformed).unwrap();
        assert!(OperationStore::open(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), malformed);
    };
    // A Git sync cannot be resolved from registry evidence.
    assert_rejected(&data);
    data["records"][0]["command"] = serde_json::to_value(CommandV1::ApplyEnrollment {
        preview_id: "preview".into(),
        expected_revision: meshed_protocol::Revision(3),
    })
    .unwrap();
    assert_rejected(&data);
    data["records"][0]["publication"]["before_revision"] = 3.into();
    assert_rejected(&data);
    data["records"][0]["publication"]["after_revision"] = 4.into();
    data["records"][0]["operation"]["state"] = "pending".into();
    assert_rejected(&data);
}

#[test]
fn interrupted_scheduler_receipt_survives_restart_as_uncertain() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("operations");
    let client = ClientId("daemon-scheduler".into());
    let command = CommandV1::SyncNow {
        repo_id: RepoId("one".into()),
    };
    let key = IdempotencyKey("interrupted".into());
    let mut store = OperationStore::create(&path).unwrap();
    let operation = match store.begin(&client, &key, &command).unwrap() {
        Begin::New(op) => op,
        _ => panic!(),
    };
    store.mark_running(&operation.operation_id).unwrap();
    drop(store);
    let mut store = OperationStore::open(&path).unwrap();
    assert_eq!(
        store.get(&client, &operation.operation_id).unwrap().state,
        OperationState::Blocked
    );
    assert!(matches!(
        store.begin(&client, &key, &command).unwrap(),
        Begin::Existing(_)
    ));
    assert!(
        store
            .begin(&client, &IdempotencyKey("new".into()), &command)
            .is_err()
    );
    let data: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(data["records"][0]["uncertain"], true);
}

#[test]
fn capacity_rejection_preserves_state_and_reserved_terminal_space() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("operations");
    let client = ClientId("native".into());
    let command = CommandV1::SyncNow {
        repo_id: RepoId("one".into()),
    };
    let mut store = OperationStore::create(&path).unwrap();
    let mut first = None;
    for i in 0..200 {
        let before = std::fs::read(&path).unwrap();
        match store.begin(&client, &IdempotencyKey(format!("key-{i}")), &command) {
            Ok(Begin::New(op)) => {
                if first.is_none() {
                    first = Some(op);
                }
            }
            Err(meshed_protocol::ApiErrorV1::Capacity) => {
                assert_eq!(before, std::fs::read(&path).unwrap());
                break;
            }
            _ => panic!("unexpected admission"),
        }
        assert!(i < 199, "capacity must be bounded");
    }
    let op = first.unwrap();
    let before = std::fs::read(&path).unwrap();
    assert!(matches!(
        store.finish(
            &op.operation_id,
            OperationState::Succeeded,
            Some(serde_json::json!("x".repeat(70_000)))
        ),
        Err(meshed_protocol::ApiErrorV1::Capacity)
    ));
    assert_eq!(before, std::fs::read(&path).unwrap());
    assert_eq!(
        store.get(&client, &op.operation_id).unwrap().state,
        OperationState::Pending
    );
    store
        .finish(
            &op.operation_id,
            OperationState::Succeeded,
            Some(serde_json::json!({"ok": true})),
        )
        .unwrap();
    assert!(!store.is_poisoned());
}
