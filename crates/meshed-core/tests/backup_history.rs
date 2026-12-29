use meshed_core::backup::{
    history::{DEVICE_REF, History, Save},
    read::{HistoryReader, Selection},
    restore::preview_in_place,
    scan::{Inventory, ScanPolicy, scan},
};
use std::{
    fs::{self, File},
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};

fn git(dir: &Path, args: &[&str]) -> Vec<u8> {
    let output = Command::new("/usr/bin/git")
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {:?}", output.stderr);
    output.stdout
}

struct Fixture {
    _dir: tempfile::TempDir,
    source: PathBuf,
    storage: PathBuf,
    history: History,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let source = base.join("source");
        fs::create_dir(&source).unwrap();
        let storage = base.join("private");
        let history = History::new(&storage);
        assert!(history.tip().await.unwrap().is_none());
        assert!(!storage.exists());
        history.init().await.unwrap();
        assert_eq!(
            git(&storage, &["rev-parse", "--is-bare-repository"]),
            b"true\n"
        );
        assert_eq!(
            fs::metadata(&storage).unwrap().permissions().mode() & 0o077,
            0
        );
        Self {
            _dir: dir,
            source,
            storage,
            history,
        }
    }

    async fn save(&self, byte_limit: u64) -> Save {
        let root = File::open(&self.source).unwrap();
        let inventory = scan(
            &root,
            &ScanPolicy {
                byte_limit,
                ..Default::default()
            },
        )
        .unwrap();
        self.history.capture(&root, &inventory).await.unwrap()
    }
    fn blob(&self, commit: &str, path: &str) -> Vec<u8> {
        git(
            &self.storage,
            &["cat-file", "blob", &format!("{commit}:{path}")],
        )
    }
}

#[tokio::test]
async fn repository_ignore_case_matches_git_during_capture_restore_and_recovery() {
    for (setting, flipped) in [("false", "true"), ("true", "false")] {
        let f = Fixture::new().await;
        git(&f.source, &["init", "--quiet"]);
        git(&f.source, &["config", "core.ignoreCase", setting]);
        let root = File::open(&f.source).unwrap();
        let rules = f.source.join(".gitignore");
        fs::write(&rules, "*.local\n").unwrap();
        fs::write(f.source.join("private.LOCAL"), "private").unwrap();
        let expected = git(&f.source, &["check-ignore", "private.LOCAL", "other.local"]);
        let ignored = expected.starts_with(b"private.LOCAL\n");
        assert_eq!(ignored, setting == "true");
        let inv = scan(&root, &ScanPolicy::default()).unwrap();
        let save = f.history.capture(&root, &inv).await.unwrap();
        assert_eq!(
            git(&f.storage, &["ls-tree", &save.tree, "private.LOCAL"]).is_empty(),
            ignored
        );
        let mut policy = Vec::new();
        inv.write_recovery_policy(&mut policy).unwrap();
        let recovered = Inventory::read_recovery_policy(&policy[..]).unwrap();
        assert_eq!(
            recovered
                .ignored_paths(&[b"deleted.LOCAL".to_vec()])
                .unwrap()
                .len(),
            usize::from(ignored)
        );

        fs::write(&rules, "*.LOCAL\n").unwrap();
        let current = scan(&root, &ScanPolicy::default()).unwrap();
        let mut tree = HistoryReader::new(&f.storage)
            .open(&Selection {
                tip: save.commit.clone(),
                tip_tree: save.tree,
                commit: save.commit.clone(),
            })
            .await
            .unwrap();
        tree.restrict(&current, &[]).unwrap();
        // The old pattern protects the currently ignored file only when Git folds case.
        assert_eq!(
            preview_in_place(&tree, &root, &current, Some(b".gitignore"))
                .await
                .is_ok(),
            ignored
        );
        git(&f.source, &["config", "core.ignoreCase", flipped]);
        assert!(current.recheck(&root).is_err());
        assert!(f.history.capture(&root, &current).await.is_err());
        assert_eq!(f.history.tip().await.unwrap(), Some(save.commit));
    }
}

#[tokio::test]
async fn configured_excludes_keep_local_files_out_of_history_and_recovery() {
    let f = Fixture::new().await;
    git(&f.source, &["init", "--quiet"]);
    let root = File::open(&f.source).unwrap();
    let extra = f.source.join(".git/info/local-ignore");
    git(
        &f.source,
        &["config", "core.excludesFile", ".git/info/local-ignore"],
    );
    fs::write(&extra, "*.local\n").unwrap();
    fs::write(f.source.join(".git/info/exclude"), "!shared.local\n").unwrap();
    fs::write(f.source.join("private.local"), "local only").unwrap();
    fs::write(f.source.join("shared.local"), "shared").unwrap();
    let inventory = scan(&root, &ScanPolicy::default()).unwrap();
    let save = f.history.capture(&root, &inventory).await.unwrap();
    assert_eq!(
        git(&f.storage, &["ls-tree", "--name-only", &save.tree]),
        b"shared.local\n"
    );
    let mut policy = Vec::new();
    inventory.write_recovery_policy(&mut policy).unwrap();
    let recovered = Inventory::read_recovery_policy(&policy[..]).unwrap();
    let paths = [b"deleted.local".to_vec(), b"shared.local".to_vec()];
    assert_eq!(
        recovered.ignored_paths(&paths).unwrap(),
        [paths[0].clone()].into()
    );
    fs::write(&extra, "shared.local\n").unwrap();
    assert!(inventory.recheck(&root).is_err());
    fs::remove_file(&extra).unwrap();
    assert!(scan(&root, &ScanPolicy::default()).is_err());
    symlink(f.source.join("private.local"), &extra).unwrap();
    assert!(scan(&root, &ScanPolicy::default()).is_err());
    git(
        &f.source,
        &["config", "core.excludesFile", ".git/info/../config"],
    );
    assert!(scan(&root, &ScanPolicy::default()).is_err());
    git(
        &f.source,
        &["config", "core.excludesFile", ".git/info/exclude"],
    );
    fs::write(f.source.join(".git/info/exclude"), "private.local\n").unwrap();
    assert_eq!(f.save(100).await.commit, save.commit);
}

#[tokio::test]
async fn external_git_excludes_block_initial_scan_and_stale_capture() {
    let f = Fixture::new().await;
    git(&f.source, &["init", "--quiet"]);
    let root = File::open(&f.source).unwrap();
    fs::write(f.source.join("local"), b"must stay local").unwrap();
    let external = f.source.with_file_name("external");
    fs::write(&external, b"local\n").unwrap();
    git(&f.source, &["config", "core.excludesFile", "/dev/null"]);
    let previous = scan(&root, &ScanPolicy::default()).unwrap();
    git(
        &f.source,
        &["config", "core.excludesFile", external.to_str().unwrap()],
    );
    assert_eq!(git(&f.source, &["check-ignore", "local"]), b"local\n");
    assert!(scan(&root, &ScanPolicy::default()).is_err());
    assert!(f.history.capture(&root, &previous).await.is_err());
    assert!(f.history.tip().await.unwrap().is_none());
}

#[tokio::test]
async fn offline_exact_bytes() {
    let f = Fixture::new().await;
    git(&f.source, &["init", "--quiet"]);
    let path = f.source.join("run");
    fs::write(&path, "staged").unwrap();
    git(&f.source, &["add", "run"]);
    let index = fs::read(f.source.join(".git/index")).unwrap();
    for dir in [f.source.join(".git"), f.storage.clone()] {
        fs::create_dir_all(dir.join("hooks")).unwrap();
        let hook = dir.join("hooks/reference-transaction");
        fs::write(&hook, "#!/bin/sh\ntouch touched\nexit 1\n").unwrap();
        fs::set_permissions(hook, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::write(f.source.join(".gitattributes"), "run text eol=lf\n").unwrap();
    let bytes = b"working\r\n\xff\0\n";
    fs::write(&path, bytes).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    symlink("run", f.source.join("link")).unwrap();
    let save = f.save(100).await;
    assert!(save.changed);
    assert_eq!(f.blob(&save.commit, "run"), bytes);
    assert_eq!(f.blob(&save.commit, "link"), b"run");
    assert!(git(&f.storage, &["ls-tree", &save.tree, "run"]).starts_with(b"100755 blob "));
    assert!(git(&f.storage, &["ls-tree", &save.tree, "link"]).starts_with(b"120000 blob "));
    assert!(git(&f.storage, &["ls-tree", &save.tree, ".git"]).is_empty());
    assert_eq!(fs::read(f.source.join(".git/index")).unwrap(), index);
    assert!(!f.storage.join("touched").exists());
    assert!(!f.source.join("touched").exists());
}

#[tokio::test]
async fn invalid_reserved_blobs_stay_out_of_storage_while_siblings_advance() {
    let f = Fixture::new().await;
    let modules = f.source.join(".gitmodules");
    let attributes = f.source.join(".gitattributes");
    let valid = b"[submodule \"docs\"]\npath = docs\nurl = ../docs.git\n";
    fs::write(&modules, valid).unwrap();
    fs::write(&attributes, b"notes text\n").unwrap();
    fs::write(f.source.join("notes"), "old").unwrap();
    let first = f.save(200_000).await;
    assert!(first.held.is_empty());
    assert_eq!(f.blob(&first.commit, ".gitmodules"), valid);

    fs::write(&modules, b"[submodule \"docs\"]\npath = -invalid\n").unwrap();
    fs::write(&attributes, vec![b'x'; 100_000]).unwrap();
    fs::create_dir(f.source.join("nested")).unwrap();
    let nested = f.source.join("nested/.GitModules");
    fs::write(&nested, b"invalid module entry\n").unwrap();
    fs::write(f.source.join("notes"), "new").unwrap();
    let next = f.save(200_000).await;
    assert_eq!(next.held.len(), 3);
    assert_eq!(f.blob(&next.commit, ".gitmodules"), valid);
    assert_eq!(f.blob(&next.commit, ".gitattributes"), b"notes text\n");
    assert_eq!(f.blob(&next.commit, "notes"), b"new");
    assert!(git(&f.storage, &["ls-tree", &next.tree, "nested"]).is_empty());
    let objects = git(
        &f.storage,
        &[
            "cat-file",
            "--batch-all-objects",
            "--batch-check=%(objectname)",
        ],
    );
    for path in [&modules, &attributes, &nested] {
        let id = git(
            &f.storage,
            &["hash-object", "--no-filters", path.to_str().unwrap()],
        );
        assert!(!objects.windows(id.len()).any(|row| row == id));
    }
    let retry = f.save(200_000).await;
    assert_eq!(retry.commit, next.commit);
    assert_eq!(retry.held.len(), 3);
}

#[tokio::test]
async fn reserved_symlinks_hold_prior_blobs_without_blocking_a_sibling() {
    let f = Fixture::new().await;
    let paths = [
        ".gitmodules",
        ".gitattributes",
        ".mailmap",
        "sub/.GitModules",
    ];
    fs::create_dir(f.source.join("sub")).unwrap();
    for path in paths {
        fs::write(f.source.join(path), b"# original\n").unwrap();
    }
    let sibling = f.source.join("notes");
    fs::write(&sibling, "old").unwrap();
    let first = f.save(100).await;
    assert!(first.held.is_empty());
    for path in paths {
        let target = f.source.join(path);
        fs::remove_file(&target).unwrap();
        symlink("notes", target).unwrap();
    }
    fs::write(&sibling, "new").unwrap();
    symlink("notes", f.source.join("ordinary")).unwrap();
    fs::create_dir(f.source.join("alias")).unwrap();
    let aliases = ["gitmod~1", "GI7EB~10", "alias/.git\u{200d}modules"];
    for path in aliases {
        symlink("notes", f.source.join(path)).unwrap();
    }
    let next = f.save(100).await;
    assert_eq!(next.held.len(), paths.len() + aliases.len());
    for path in paths {
        assert_eq!(f.blob(&next.commit, path), b"# original\n");
        assert_eq!(
            fs::read_link(f.source.join(path)).unwrap(),
            Path::new("notes")
        );
    }
    assert_eq!(f.blob(&next.commit, "notes"), b"new");
    assert_eq!(f.blob(&next.commit, "ordinary"), b"notes");
    assert!(!f.source.join(".git").exists());
}

#[tokio::test]
async fn reserved_non_blob_directories_are_held_before_tree_validation() {
    let f = Fixture::new().await;
    for path in [".gitmodules", ".gitattributes"] {
        let dir = f.source.join(path);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("child"), "held").unwrap();
    }
    fs::write(f.source.join("notes"), "new").unwrap();
    let save = f.save(100).await;
    assert_eq!(save.held.len(), 2);
    assert_eq!(
        git(&f.storage, &["ls-tree", "--name-only", &save.tree]),
        b"notes\n"
    );
}

#[tokio::test]
async fn held_is_not_deleted() {
    let f = Fixture::new().await;
    fs::write(f.source.join("one"), b"old").unwrap();
    let first = f.save(3).await;
    fs::write(f.source.join("one"), b"too large").unwrap();
    fs::write(f.source.join("two"), b"new").unwrap();
    let next = f.save(3).await;
    assert!(next.changed);
    assert_eq!(next.held.len(), 1);
    assert_eq!(next.held.iter().next().unwrap().unwrap().path, b"one");
    assert_eq!(f.blob(&next.commit, "one"), f.blob(&first.commit, "one"));
    assert_eq!(f.blob(&next.commit, "two"), b"new");
    let exposure = f.history.exposure(&next.commit).await.unwrap();
    assert_eq!(exposure.largest_blob, 3);
}

#[tokio::test]
async fn unchanged_retry() {
    let f = Fixture::new().await;
    fs::write(f.source.join("note"), b"data").unwrap();
    let first = f.save(4).await;
    let retry = f.save(4).await;
    assert!(!retry.changed);
    assert_eq!(first.commit, retry.commit);
    assert_eq!(first.tree, retry.tree);
    assert_eq!(first.time, retry.time);
    assert_eq!(
        git(&f.storage, &["rev-list", "--count", DEVICE_REF]),
        b"1\n"
    );
    assert!(!f.source.join(".git").exists());
}

#[tokio::test]
async fn deleted_path_still_in_history() {
    let f = Fixture::new().await;
    let name = ":(glob)*\nfile";
    fs::create_dir(f.source.join("dir")).unwrap();
    let file = f.source.join("dir").join(name);
    fs::write(&file, b"data").unwrap();
    fs::write(f.source.join("copy"), b"data").unwrap();
    let first = f.save(4).await;
    fs::remove_file(file).unwrap();
    let last = f.save(4).await;
    assert!(git(&f.storage, &["ls-tree", &last.tree, "dir"]).is_empty());
    assert_eq!(f.blob(&first.commit, &format!("dir/{name}")), b"data");
    let exposure = History::new(&f.storage)
        .exposure(&last.commit)
        .await
        .unwrap();
    assert_eq!(exposure.first, first.commit);
    assert_eq!(exposure.tip, last.commit);
    assert_eq!(
        exposure.paths,
        vec![b"copy".to_vec(), format!("dir/{name}").into_bytes()]
    );
    let objects = git(
        &f.storage,
        &[
            "cat-file",
            "--batch-all-objects",
            "--batch-check=%(objectsize)",
        ],
    );
    let bytes = std::str::from_utf8(&objects)
        .unwrap()
        .lines()
        .map(|line| line.parse::<u64>().unwrap())
        .sum::<u64>();
    assert_eq!(exposure.bytes, bytes);
    assert_eq!(exposure.largest_blob, 4);
}

#[tokio::test]
async fn interrupted_ref_update() {
    let f = Fixture::new().await;
    fs::write(f.source.join("note"), b"one").unwrap();
    let first = f.save(4).await;
    let lock = f.storage.join(format!("{DEVICE_REF}.lock"));
    fs::write(&lock, b"other").unwrap();
    fs::write(f.source.join("note"), b"two").unwrap();
    let root = File::open(&f.source).unwrap();
    let inventory = scan(
        &root,
        &ScanPolicy {
            byte_limit: 4,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(f.history.capture(&root, &inventory).await.is_err());
    let reopened = History::new(&f.storage);
    assert_eq!(reopened.tip().await.unwrap(), Some(first.commit.clone()));
    assert_eq!(fs::read(lock).unwrap(), b"other");
    assert_eq!(f.blob(&first.commit, "note"), b"one");
}

#[tokio::test]
async fn prior_copy_survives_unreadable_and_racing_replacements() {
    let f = Fixture::new().await;
    let path = f.source.join("do-not-drop");
    fs::write(&path, "original").unwrap();
    let first = f.save(100).await;
    let root = File::open(&f.source).unwrap();
    let inventory = scan(&root, &ScanPolicy::default()).unwrap();
    fs::write(&path, "modified during capture").unwrap();
    let raced = f.history.capture(&root, &inventory).await.unwrap();
    assert_eq!(raced.commit, first.commit);
    assert_eq!(raced.held.iter().next().unwrap().unwrap().reason, "changed");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    let held = f.save(100).await;
    assert_eq!(held.commit, first.commit);
    assert_eq!(
        held.held.iter().next().unwrap().unwrap().reason,
        "unreadable"
    );
    assert_eq!(f.blob(&held.commit, "do-not-drop"), b"original");
}

#[tokio::test]
async fn newly_excluded_path_leaves_the_tree_but_remains_disclosed() {
    let f = Fixture::new().await;
    let name = "was-included";
    let path = f.source.join(name);
    fs::write(&path, "original").unwrap();
    let first = f.save(100).await;
    fs::write(&path, "no longer included").unwrap();
    let root = File::open(&f.source).unwrap();
    let inventory = scan(
        &root,
        &ScanPolicy {
            exclusions: vec![name.as_bytes().to_vec()],
            ..Default::default()
        },
    )
    .unwrap();
    let last = f.history.capture(&root, &inventory).await.unwrap();
    assert_ne!(first.commit, last.commit);
    assert!(git(&f.storage, &["ls-tree", &last.tree]).is_empty());
    let exposure = f.history.exposure(&last.commit).await.unwrap();
    assert_eq!(exposure.largest_blob, 8);
    assert_eq!(exposure.paths, vec![name.as_bytes()]);
}

#[tokio::test]
async fn large_blob_uses_file_stdin_and_metadata_only_exposure() {
    let f = Fixture::new().await;
    let size = 17 * 1024 * 1024;
    File::create(f.source.join("large"))
        .unwrap()
        .set_len(size)
        .unwrap();
    let save = f.save(size).await;
    let exposure = f.history.exposure(&save.commit).await.unwrap();
    assert_eq!(exposure.largest_blob, size);
    assert_eq!(exposure.paths, vec![b"large"]);
}

#[tokio::test]
async fn refuse_aliased_storage_and_history_overrides() {
    let f = Fixture::new().await;
    let alias = f.source.with_file_name("alias");
    symlink(&f.storage, &alias).unwrap();
    assert!(History::new(alias).init().await.is_err());
    let save = f.save(10).await;
    assert!(f.history.exposure("--all").await.is_err());
    git(&f.storage, &["config", "core.hooksPath", "./elsewhere"]);
    assert!(f.history.tip().await.is_err());
    assert!(f.history.exposure(&save.commit).await.is_err());
    assert!(f.history.version(&save.commit).await.is_err());
}

#[tokio::test]
async fn exposure_lists_previous_root_even_when_now_a_subtree() {
    let f = Fixture::new().await;
    fs::write(f.source.join("note"), b"old").unwrap();
    let first = f.save(8).await;
    fs::create_dir(f.source.join("moved")).unwrap();
    fs::rename(f.source.join("note"), f.source.join("moved/note")).unwrap();
    let next = f.save(8).await;
    let exposure = f.history.exposure(&next.commit).await.unwrap();
    assert_eq!(exposure.first, first.commit);
    assert_eq!(exposure.paths, [b"moved/note".to_vec(), b"note".to_vec()]);
}

#[test]
fn legacy_held_rows_round_trip_with_independent_readers() {
    let wire = serde_json::json!({
        "commit": "a".repeat(40),
        "tree": "b".repeat(40),
        "time": 1,
        "changed": true,
        "held": [
            {"path": [255, 10], "reason": "unreadable"},
            {"path": [9, 97], "reason": "oversized"}
        ]
    });
    let save: Save = serde_json::from_value(wire.clone()).unwrap();
    let mut rows = save.held.iter();
    assert_eq!(rows.next().unwrap().unwrap().path, [255, 10]);
    assert_eq!(serde_json::to_value(save.clone()).unwrap(), wire);
    assert_eq!(rows.next().unwrap().unwrap().path, [9, 97]);
    assert!(rows.next().is_none());
}

#[tokio::test]
async fn excluded_directory_churn_does_not_block_capture_but_replacement_does() {
    let f = Fixture::new().await;
    let cache = f.source.join("work/cache");
    fs::create_dir_all(&cache).unwrap();
    fs::write(f.source.join("work/note"), "save me").unwrap();
    let root = File::open(&f.source).unwrap();
    let policy = ScanPolicy {
        exclusions: vec![b"work/cache".to_vec()],
        ..Default::default()
    };
    let inventory = scan(&root, &policy).unwrap();
    fs::create_dir(cache.join("active")).unwrap();
    fs::write(cache.join("active/generated"), "excluded").unwrap();
    let saved = f.history.capture(&root, &inventory).await.unwrap();
    assert_eq!(f.blob(&saved.commit, "work/note"), b"save me");
    assert_eq!(
        git(&f.storage, &["ls-tree", "-r", "--name-only", &saved.tree]),
        b"work/note\n"
    );

    fs::write(f.source.join("work/note"), "next").unwrap();
    let inventory = scan(&root, &policy).unwrap();
    fs::rename(&cache, f.source.join("work/moved")).unwrap();
    fs::create_dir(cache).unwrap();
    assert!(f.history.capture(&root, &inventory).await.is_err());
    assert_eq!(f.history.tip().await.unwrap(), Some(saved.commit));
}

#[tokio::test]
async fn entered_ignored_directory_still_requires_a_complete_listing() {
    let f = Fixture::new().await;
    fs::create_dir(f.source.join("ignored")).unwrap();
    fs::write(f.source.join(".gitignore"), "ignored/\n").unwrap();
    let root = File::open(&f.source).unwrap();
    let inventory = scan(&root, &ScanPolicy::default()).unwrap();
    fs::create_dir(f.source.join("ignored/new")).unwrap();
    assert!(f.history.capture(&root, &inventory).await.is_err());
    assert!(f.history.tip().await.unwrap().is_none());
}

#[tokio::test]
async fn backup_index_migration_rechecks_tip_and_never_replaces_an_existing_index() {
    let f = Fixture::new().await;
    fs::write(f.source.join("file"), b"first").unwrap();
    let first = f.save(100).await;
    let index = f.storage.join("index");
    let previous = fs::read(&index).unwrap();
    fs::write(f.source.join("file"), b"second").unwrap();
    let second = f.save(100).await;
    fs::rename(&index, f.storage.join("original-index")).unwrap();
    let reviewed = Some(second.commit.as_str());
    assert!(
        f.history
            .initialize_backup_index(Some(&first.commit), || Ok(()))
            .await
            .is_err()
    );
    assert!(!index.exists());
    assert!(
        f.history
            .initialize_backup_index(reviewed, || Err(std::io::Error::other("lost lease")))
            .await
            .is_err()
    );
    assert!(!index.exists());
    assert!(
        f.history
            .initialize_backup_index(reviewed, || fs::write(&index, &previous))
            .await
            .is_err()
    );
    assert!(
        f.history
            .initialize_backup_index(reviewed, || Ok(()))
            .await
            .is_err()
    );
    assert_eq!(fs::read(&index).unwrap(), previous);
    fs::rename(&index, f.storage.join("unrelated-index")).unwrap();
    fs::write(f.source.join("file"), b"working edits").unwrap();
    for _ in 0..2 {
        f.history
            .initialize_backup_index(reviewed, || Ok(()))
            .await
            .unwrap();
        assert_eq!(
            git(&f.storage, &["write-tree"]),
            format!("{}\n", second.tree).as_bytes()
        );
        assert_eq!(f.history.tip().await.unwrap().as_deref(), reviewed);
        assert_eq!(fs::read(f.source.join("file")).unwrap(), b"working edits");
    }
}
