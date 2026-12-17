use meshed_daemon::operations::{Begin, OperationStore};
use meshed_protocol::{ClientId, CommandV1, IdempotencyKey, OperationState, RepoId};
use std::os::unix::fs::PermissionsExt;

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
