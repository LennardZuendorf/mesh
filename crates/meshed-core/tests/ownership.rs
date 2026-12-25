use meshed_core::{
    acquire_lock,
    ownership::{Claim, Claims, common_dir, load_claims, publish_claims},
};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::Path,
};

fn example(state: &Path) -> Claims {
    Claims {
        registry: state.join("registry.json"),
        revision: 1,
        private_paths: vec![state.into()],
        claims: vec![Claim {
            source_id: "notes".into(),
            root: state.parent().unwrap().join("notes"),
            dev: 1,
            ino: u64::MAX,
            common_dir: None,
        }],
    }
}
#[test]
fn guarded_publication_binds_registry_revision_and_owner() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().canonicalize().unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    let runner = acquire_lock(&state.join("runner.lock")).unwrap().unwrap();
    let claims = example(&state);
    assert_eq!(load_claims(&state).unwrap(), None);
    publish_claims(&state, &runner, &claims).unwrap();
    assert_eq!(load_claims(&state).unwrap(), Some(claims.clone()));
    for file in ["backup-claims.required", "backup-claims.json"] {
        let path = state.join(file);
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load_claims(&state).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut changed = claims.clone();
    changed.claims.clear();
    assert!(publish_claims(&state, &runner, &changed).is_err());
    changed.revision += 1;
    changed.registry = state.join("other.json");
    assert!(publish_claims(&state, &runner, &changed).is_err());
    changed.registry = claims.registry.clone();
    publish_claims(&state, &runner, &changed).unwrap();
    assert!(publish_claims(&state, &runner, &claims).is_err());
    fs::remove_file(state.join("runner.lock")).unwrap();
    fs::write(state.join("runner.lock"), "foreign").unwrap();
    assert!(
        publish_claims(
            &state,
            &runner,
            &Claims {
                revision: 3,
                ..claims
            }
        )
        .is_err()
    );
    assert_eq!(load_claims(&state).unwrap(), Some(changed));
    drop(runner);
    assert_eq!(fs::read(state.join("runner.lock")).unwrap(), b"foreign");
}
#[test]
fn interrupted_publication_only_accepts_exact_retry() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().canonicalize().unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    let runner = acquire_lock(&state.join("runner.lock")).unwrap().unwrap();
    let claims = example(&state);
    publish_claims(&state, &runner, &claims).unwrap();
    fs::remove_file(state.join("backup-claims.json")).unwrap();
    assert!(load_claims(&state).is_err());
    assert!(
        publish_claims(
            &state,
            &runner,
            &Claims {
                revision: 2,
                ..claims.clone()
            }
        )
        .is_err()
    );
    publish_claims(&state, &runner, &claims).unwrap();
    assert_eq!(load_claims(&state).unwrap(), Some(claims));
}
#[test]
fn plain_root_and_invalid_git_metadata_are_distinct() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    assert_eq!(common_dir(&root).unwrap(), None);
    let dotgit = root.join(".git");
    fs::write(&dotgit, "gitdir: missing\n").unwrap();
    assert!(common_dir(&root).is_err());
    fs::remove_file(&dotgit).unwrap();
    symlink(&root, &dotgit).unwrap();
    assert!(common_dir(&root).is_err());
}
