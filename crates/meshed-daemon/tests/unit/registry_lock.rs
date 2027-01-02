use super::*;
use std::os::unix::fs::PermissionsExt;

// A spawning child holds a copy of every descriptor until it execs.
#[test]
fn a_finished_transaction_frees_the_registry_while_a_descriptor_copy_remains() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    std::fs::write(&path, br#"{"version":2,"revision":1,"repositories":{}}"#).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let store = RegistryStore::new(path);
    let tx = store.locked_read().unwrap();
    assert!(store.locked_read().is_err());
    let _copy = tx._lock.try_clone().unwrap();
    drop(tx);
    store.locked_read().unwrap();
}
