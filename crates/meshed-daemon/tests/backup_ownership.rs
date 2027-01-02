//! folder-backup/3: admission must be checked on every capture and restore.
mod common;
use meshed_core::{acquire_lock, ownership::Claim};
use meshed_daemon::ownership::{Ownership, identify};
use std::fs;

fn setup() -> (tempfile::TempDir, Ownership, Claim) {
    let dir = common::short_tempdir();
    let root = dir.path();
    for d in ["state", "logs", "runtime", "notes"] {
        fs::create_dir(root.join(d)).unwrap();
    }
    let owner = Ownership::new(
        root.join("state"),
        root.join("registry.json"),
        root.join("runtime"),
        root.join("logs"),
        Some(root.join("sync.json")),
    )
    .unwrap();
    let claim = identify("notes", &root.join("notes")).unwrap();
    (dir, owner, claim)
}

fn configure(root: &std::path::Path, path: &std::path::Path) {
    fs::write(root.join("sync.json"),serde_json::to_vec(&serde_json::json!({"version":1,"repos":[{"id":"work","path":path,"branch":"main","commitMessage":"chore: sync","remotes":[{"name":"origin","url":"https://example.test/a"},{"name":"mirror","url":"https://example.test/b"}]}]})).unwrap()).unwrap();
}

fn init(root: &std::path::Path, args: &[&str]) {
    let status = std::process::Command::new("/usr/bin/git")
        .env_clear()
        .env("HOME", root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(root)
        .args(["init", "--quiet", "--initial-branch=main"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn repository_guards_require_the_working_tree_root() {
    let dir = common::short_tempdir();
    let root = dir.path();
    init(root, &["--separate-git-dir=admin", "project"]);
    let project = root.join("project");
    let subdir = project.join("src/private");
    fs::create_dir_all(&subdir).unwrap();
    fs::write(project.join(".gitignore"), "src/private/\n").unwrap();
    fs::write(subdir.join("file"), "ignored").unwrap();
    let claim = identify("project", &project).unwrap();
    assert_eq!(claim.common_dir, Some(root.join("admin")));
    assert!(identify("private", &subdir).is_err());
    assert_eq!(fs::read(subdir.join("file")).unwrap(), b"ignored");
}

#[test]
fn ordinary_files_named_like_git_directories_do_not_block_backup() {
    let dir = common::short_tempdir();
    for path in ["HEAD", "objects", "refs"] {
        fs::write(dir.path().join(path), "text").unwrap();
    }
    assert!(identify("notes", dir.path()).unwrap().common_dir.is_none());
}

#[test]
fn git_metadata_and_its_descendants_are_never_sources() {
    let dir = common::short_tempdir();
    let root = dir.path();
    init(root, &["project"]);
    assert!(identify("project", &root.join("project")).is_ok());
    init(root, &["--bare", "storage"]);
    init(root, &["--separate-git-dir=admin", "second"]);
    fs::create_dir_all(root.join("orphan/.git/config.d")).unwrap();
    fs::create_dir_all(root.join("alias/GIT~1/config.d")).unwrap();
    fs::create_dir_all(root.join("worktree-admin/logs")).unwrap();
    fs::write(root.join("worktree-admin/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(root.join("worktree-admin/commondir"), "../admin\n").unwrap();
    for path in [
        "project/.git",
        "project/.git/objects/info",
        "storage",
        "storage/refs/heads",
        "admin",
        "admin/objects",
        "orphan/.git/config.d",
        "alias/GIT~1/config.d",
        "worktree-admin/logs",
    ] {
        assert!(identify("metadata", &root.join(path)).is_err(), "{path}");
    }
}

#[test]
fn new_repository_ancestor_invalidates_existing_and_future_permits() {
    let (dir, owner, claim) = setup();
    let lock = acquire_lock(&owner.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let other = dir.path().join("other");
    fs::create_dir(&other).unwrap();
    configure(dir.path(), &other);
    let permit = owner.admit(&lock, &claim).unwrap();
    init(dir.path(), &["."]);
    assert!(permit.recheck().is_err());
    drop(permit);
    assert!(owner.admit(&lock, &claim).is_err());
    assert_eq!(fs::read_dir(claim.root).unwrap().count(), 0);
}

#[test]
fn v1_first() {
    let (dir, owner, claim) = setup();
    let lock = acquire_lock(&owner.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    assert!(owner.admit(&lock, &claim).is_err());
    configure(dir.path(), &claim.root);
    assert!(owner.admit(&lock, &claim).is_err());
    assert_eq!(fs::read_dir(claim.root).unwrap().count(), 0);
}

#[test]
fn v1_added_after_backup() {
    let (dir, owner, claim) = setup();
    let lock = acquire_lock(&owner.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let other = dir.path().join("other");
    fs::create_dir(&other).unwrap();
    configure(dir.path(), &other);
    let permit = owner.admit(&lock, &claim).unwrap();
    assert!(owner.admit(&lock, &claim).is_err());
    drop(permit);
    configure(dir.path(), &claim.root);
    assert!(owner.admit(&lock, &claim).is_err());
    assert_eq!(fs::read_dir(claim.root).unwrap().count(), 0);
}

#[test]
fn ancestor_alias_common_dir() {
    let (dir, owner, claim) = setup();
    let lock = acquire_lock(&owner.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let alias = dir.path().join("alias");
    std::os::unix::fs::symlink(&claim.root, &alias).unwrap();
    configure(dir.path(), &alias);
    assert!(owner.admit(&lock, &claim).is_err());
    let nested = claim.root.join("nested");
    fs::create_dir(&nested).unwrap();
    configure(dir.path(), &nested);
    assert!(owner.admit(&lock, &claim).is_err());
    let repo = dir.path().join("repo");
    fs::create_dir_all(repo.join(".git/worktrees/notes")).unwrap();
    fs::create_dir(repo.join(".git/objects")).unwrap();
    fs::create_dir(repo.join(".git/refs")).unwrap();
    fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main").unwrap();
    fs::write(
        repo.join(".git/worktrees/notes/HEAD"),
        "ref: refs/heads/notes",
    )
    .unwrap();
    fs::write(repo.join(".git/worktrees/notes/commondir"), "../..\n").unwrap();
    fs::write(
        claim.root.join(".git"),
        "gitdir: ../repo/.git/worktrees/notes\n",
    )
    .unwrap();
    init(dir.path(), &["."]);
    let linked = identify("link", &claim.root).unwrap();
    let child = claim.root.join("child");
    fs::create_dir(&child).unwrap();
    assert!(identify("child", &child).is_err());
    configure(dir.path(), &repo);
    assert!(owner.admit(&lock, &linked).is_err());
}

#[test]
fn replacement_while_waiting() {
    let (dir, owner, claim) = setup();
    let lock = acquire_lock(&owner.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let other = dir.path().join("other");
    fs::create_dir(&other).unwrap();
    configure(dir.path(), &other);
    let permit = owner.admit(&lock, &claim).unwrap();
    fs::rename(&claim.root, dir.path().join("old")).unwrap();
    fs::create_dir(&claim.root).unwrap();
    assert!(permit.recheck().is_err());
    drop(permit);
    assert!(owner.admit(&lock, &claim).is_err());
}

#[test]
fn two_daemons_one_root() {
    let (dir, first, claim) = setup();
    let other = dir.path().join("other");
    fs::create_dir(&other).unwrap();
    configure(dir.path(), &other);
    let second = Ownership::new(
        other.clone(),
        dir.path().join("other.json"),
        dir.path().join("runtime"),
        dir.path().join("logs"),
        None,
    )
    .unwrap();
    let a = acquire_lock(&first.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let b = acquire_lock(&other.join("runner.lock")).unwrap().unwrap();
    assert!(first.admit(&b, &claim).is_err());
    let _permit = first.admit(&a, &claim).unwrap();
    assert!(second.admit(&b, &claim).is_err());
}

#[test]
fn explicit_policy_requires_writer() {
    let dir = common::short_tempdir();
    let command = |args: &[&str]| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_meshed-daemon"))
            .arg("--runtime")
            .arg(dir.path())
            .arg("--registry")
            .arg(dir.path().join("registry"))
            .args(args)
            .output()
            .unwrap();
        assert!(!out.status.success());
        String::from_utf8(out.stderr).unwrap()
    };
    assert!(command(&["--no-v1"]).contains("requires writer"));
    assert!(command(&["--github-cli", "/usr/bin/gh"]).contains("requires backup writer"));
    assert!(command(&["--no-v1", "--github-cli", "./gh"]).contains("canonical absolute"));
    let gh = dir.path().join("gh");
    fs::write(&gh, b"").unwrap();
    use std::os::unix::fs::PermissionsExt;
    for mode in [0o600, 0o777] {
        fs::set_permissions(&gh, fs::Permissions::from_mode(mode)).unwrap();
        assert!(command(&["--no-v1", "--github-cli", gh.to_str().unwrap()]).contains("trusted"));
    }
    assert!(command(&["--v1-config", "/missing", "--no-v1"]).contains("one version 1 policy"));
}

#[test]
fn startup_requires_matching_registry_and_shared_state() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, owner, claim) = setup();
    fs::set_permissions(&owner.state, fs::Permissions::from_mode(0o700)).unwrap();
    let other = dir.path().join("other");
    fs::create_dir(&other).unwrap();
    configure(dir.path(), &other);
    let lock = acquire_lock(&owner.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    owner.publish(&lock, 1, vec![claim.clone()]).unwrap();
    owner.verify(&lock, vec![claim]).unwrap();
    assert!(owner.verify(&lock, vec![]).is_err());
    drop(lock);
    owner.check_startup().unwrap();
    let mut wrong = owner.clone();
    wrong.registry = dir.path().join("different.json");
    assert!(wrong.check_startup().is_err());
}

#[test]
fn ownership_is_checked_after_the_previous_lock_is_released_and_on_recheck() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, owner, claim) = setup();
    fs::set_permissions(&owner.state, fs::Permissions::from_mode(0o700)).unwrap();
    let other = dir.path().join("other");
    fs::create_dir(&other).unwrap();
    configure(dir.path(), &other);
    let runner = acquire_lock(&owner.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    owner.publish(&runner, 1, vec![claim.clone()]).unwrap();
    let worker = owner.admit(&runner, &claim).unwrap();
    worker.recheck().unwrap();
    owner.publish(&runner, 2, vec![claim.clone()]).unwrap();
    assert!(worker.recheck().is_err());
    // A fork can retain the same lock until exec. Never release a child's
    // exclusion from the parent, even after dropping the original permit.
    let inherited = worker.root.try_clone().unwrap();
    drop(worker);
    let competitor = identify("another-owner", &claim.root).unwrap();
    assert!(
        matches!(owner.admit(&runner, &competitor), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
    );
    drop(inherited);

    // Other parallel tests also launch children. Recheck admission under the
    // same runner after transient contention, never after an ownership error.
    let admit = |candidate: &Claim| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            match owner.admit(&runner, candidate) {
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                result => break result,
            }
        }
    };
    assert!(matches!(admit(&competitor), Err(e) if e.kind() == std::io::ErrorKind::Other));
    let worker = admit(&claim).unwrap();
    configure(dir.path(), &claim.root);
    assert!(worker.recheck().is_err());
}

#[test]
fn changing_worktree_pointer_under_the_same_common_directory_invalidates_a_permit() {
    let (dir, owner, claim) = setup();
    let repo = dir.path().join("repo");
    init(dir.path(), &["repo"]);
    let other = dir.path().join("other");
    fs::create_dir(&other).unwrap();
    configure(dir.path(), &other);
    for name in ["one", "two"] {
        let git = repo.join(".git/worktrees").join(name);
        fs::create_dir_all(&git).unwrap();
        fs::write(git.join("HEAD"), format!("ref: refs/heads/{name}\n")).unwrap();
        fs::write(git.join("commondir"), "../..\n").unwrap();
    }
    let point = |name: &str| {
        fs::write(
            claim.root.join(".git"),
            format!("gitdir: ../repo/.git/worktrees/{name}\n"),
        )
        .unwrap()
    };
    point("one");
    let linked = identify("notes", &claim.root).unwrap();
    let runner = acquire_lock(&owner.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let worker = owner.admit(&runner, &linked).unwrap();
    point("two");
    assert!(worker.recheck().is_err());
}
