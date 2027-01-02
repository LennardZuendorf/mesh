use meshed_core::folder_grant::*;
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
};
#[test]
fn a_permission_tracks_identity_and_never_follows_a_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let state = base.join("state");
    let root = base.join("folder");
    fs::create_dir(&state).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(&root).unwrap();
    let m = root.metadata().unwrap();
    let mut info = serde_json::json!({"version":1,"path":root,"device":m.dev(),"inode":m.ino()});
    let resolve = serde_json::to_vec(&info).unwrap();
    assert!(store(&state, &resolve, None).is_err());
    info["bookmark"] = serde_json::json!("fixture");
    let grant = serde_json::to_vec(&info).unwrap();
    assert_eq!(store(&state, &grant, None).unwrap(), root);
    assert_eq!(read(&state, &root).unwrap(), grant);
    check_resolution(&root, &resolve).unwrap();
    let original = revision(&state, &root).unwrap().unwrap();
    info["bookmark"] = serde_json::json!("replacement");
    let new = serde_json::to_vec(&info).unwrap();
    assert!(store(&state, &new, None).is_err());
    store(&state, &new, Some(original)).unwrap();
    assert!(revoke(&state, &root, original).is_err());
    let latest = revision(&state, &root).unwrap().unwrap();
    fs::rename(&root, base.join("moved")).unwrap();
    fs::create_dir(&root).unwrap();
    assert!(check_resolution(&root, &resolve).is_err());
    assert!(read(&state, &root).is_err());
    fs::rename(&root, base.join("other")).unwrap();
    revoke(&state, &root, latest).unwrap();
    revoke(&state, &root, latest).unwrap();
    assert_eq!(revision(&state, &root).unwrap(), None);
    assert!(read(&state, &root).is_err());
}
