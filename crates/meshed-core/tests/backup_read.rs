use meshed_core::backup::{
    history::{History, Save},
    read::{HistoryReader, Selection},
    scan::{Inventory, ScanPolicy, scan},
};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    process::Command,
};

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    private: PathBuf,
    reader: HistoryReader,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let root = base.join("root");
        let private = base.join("private");
        fs::create_dir(&root).unwrap();
        History::new(&private).init().await.unwrap();
        Self {
            _dir: dir,
            root,
            reader: HistoryReader::new(&private),
            private,
        }
    }
    async fn save(&self) -> Save {
        let fd = File::open(&self.root).unwrap();
        let inv = scan(&fd, &ScanPolicy::default()).unwrap();
        History::new(&self.private)
            .capture(&fd, &inv)
            .await
            .unwrap()
    }
}
fn selection(tip: &Save, commit: &Save) -> Selection {
    Selection {
        tip: tip.commit.clone(),
        tip_tree: tip.tree.clone(),
        commit: commit.commit.clone(),
    }
}
fn git(dir: &Path, args: &[&str], input: &[u8]) -> String {
    use std::{io::Write, process::Stdio};
    let mut child = Command::new("/usr/bin/git")
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
        ])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout)
        .unwrap()
        .trim_end()
        .to_owned()
}

#[tokio::test]
async fn read_verified_older_copy() {
    let f = Fixture::new().await;
    fs::create_dir(f.root.join("dir")).unwrap();
    fs::write(f.root.join("dir/file"), b"before").unwrap();
    let first = f.save().await;
    fs::write(f.root.join("dir/file"), b"later\0binary").unwrap();
    fs::write(f.root.join("other"), b"more").unwrap();
    let next = f.save().await;
    let original = f.reader.open(&selection(&next, &first)).await.unwrap();
    let latest = f.reader.open(&selection(&next, &next)).await.unwrap();
    fs::write(f.root.join("other"), b"newer").unwrap();
    let newer = f.save().await;
    assert!(f.reader.open(&selection(&next, &newer)).await.is_err());
    let page = original.compare(&latest, Some(b"dir")).await.unwrap();
    assert_eq!(page.version.commit, first.commit);
    assert_eq!(page.entries.len(), 1);
    assert!(page.entries[0].binary);
    assert_eq!(page.entries[0].path, b"dir/file");
    assert_eq!(page.entries[0].change, "modified");
    let versions = f
        .reader
        .versions(&selection(&next, &next), None)
        .await
        .unwrap();
    assert_eq!(
        versions
            .entries
            .iter()
            .map(|v| &v.commit)
            .collect::<Vec<_>>(),
        [&next.commit, &first.commit]
    );
    assert!(original.compare(&latest, Some(b"../etc")).await.is_err());
}

#[tokio::test]
async fn filtered_directory_history_can_continue_after_an_empty_page() {
    let f = Fixture::new().await;
    fs::create_dir(f.root.join("dir")).unwrap();
    fs::write(f.root.join("dir/deleted"), b"old").unwrap();
    let oldest = f.save().await;
    fs::remove_file(f.root.join("dir/deleted")).unwrap();
    fs::write(f.root.join("dir/public"), b"a").unwrap();
    let first = f.save().await;
    fs::write(f.root.join("dir/private"), b"secret").unwrap();
    // The hidden change shares a commit with a large unrelated subtree.
    // None of those names should affect a literal directory query.
    fs::create_dir(f.root.join("dir-extra")).unwrap();
    for index in 0..512 {
        fs::write(f.root.join(format!("dir-extra/{index}")), b"other").unwrap();
    }
    let hidden = f.save().await;
    fs::write(f.root.join("dir/public"), b"b").unwrap();
    let changed = f.save().await;
    // A whole page of commits touches excluded names only. The deletion
    // and original file remain visible in the next batch.
    let mut pin = selection(&changed, &changed);
    for tree in [&hidden.tree, &changed.tree].into_iter().cycle().take(49) {
        pin.commit = git(
            &f.private,
            &["commit-tree", tree, "-p", &pin.commit, "-m", "fixture"],
            b"",
        );
        pin.tip.clone_from(&pin.commit);
        pin.tip_tree.clone_from(tree);
    }
    let inventory = scan(&File::open(&f.root).unwrap(), &ScanPolicy::default()).unwrap();
    let mut tree = f.reader.open(&pin).await.unwrap();
    let exclusions = [b"dir/private".to_vec(), b"dir/public".to_vec()];
    tree.restrict(&inventory, &exclusions).unwrap();
    let page = tree
        .versions_scoped(None, Some(b"dir"), &inventory, &())
        .await
        .unwrap();
    assert!(page.entries.is_empty());
    let cursor = page.next.unwrap();
    let last = tree
        .versions_scoped(Some(&cursor), Some(b"dir"), &inventory, &())
        .await
        .unwrap();
    assert_eq!(last.entries.len(), 2);
    assert_eq!(last.entries[0].commit, first.commit);
    assert_eq!(last.entries[1].commit, oldest.commit);
    assert!(last.next.is_none());

    // A changed rule can affect only historical names. The selected tree and
    // current list of excluded names remain identical.
    fs::write(f.root.join("dir/.gitignore"), b"deleted\n").unwrap();
    let current = scan(&File::open(&f.root).unwrap(), &ScanPolicy::default()).unwrap();
    let mut policy = Vec::new();
    current.write_recovery_policy(&mut policy).unwrap();
    let offline = Inventory::read_recovery_policy(&policy[..]).unwrap();
    for inventory in [&current, &offline] {
        let mut changed = f.reader.open(&pin).await.unwrap();
        changed.restrict(inventory, &exclusions).unwrap();
        assert!(
            changed
                .versions_scoped(Some(&cursor), Some(b"dir"), inventory, &())
                .await
                .is_err()
        );
    }

    let mut changed = f.reader.open(&pin).await.unwrap();
    changed.restrict(&current, &exclusions).unwrap();
    let page = changed
        .versions_scoped(None, Some(b"dir"), &current, &())
        .await
        .unwrap();
    assert!(page.entries.is_empty());
    let last = changed
        .versions_scoped(Some(&page.next.unwrap()), Some(b"dir"), &current, &())
        .await
        .unwrap();
    assert!(last.entries.is_empty());
    assert!(last.next.is_none());
}

#[tokio::test]
async fn mixed_revision_cursor() {
    let f = Fixture::new().await;
    let first = f.save().await;
    for i in 0..52 {
        fs::write(f.root.join(format!("file-{i}")), b"hello").unwrap();
    }
    let next = f.save().await;
    let empty = f.reader.open(&selection(&next, &first)).await.unwrap();
    let tree = f.reader.open(&selection(&next, &next)).await.unwrap();
    let page = empty.compare(&tree, None).await.unwrap();
    let cursor = page.next.unwrap();
    let last = empty
        .compare_page(&tree, None, Some(&cursor))
        .await
        .unwrap();
    assert_eq!(page.entries.len() + last.entries.len(), 52);
    assert!(
        tree.compare_page(&empty, None, Some(&cursor))
            .await
            .is_err()
    );
    assert!(
        empty
            .compare_page(&tree, None, Some(&format!("{cursor}0")))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn untrusted_tree() {
    let f = Fixture::new().await;
    fs::write(f.root.join("file"), b"first").unwrap();
    let save = f.save().await;
    let mut proof = selection(&save, &save);
    proof.tip_tree = save.commit.clone();
    assert!(f.reader.open(&proof).await.is_err());
    for bytes in [b"../outside".as_slice(), b"/absolute", b".GiT/config"] {
        let id = git(&f.private, &["hash-object", "-w", "--stdin"], bytes);
        let tree = git(
            &f.private,
            &["mktree", "-z"],
            format!("120000 blob {id}\tlink\0").as_bytes(),
        );
        let tip = git(&f.private, &["commit-tree", &tree, "-m", "fixture"], b"");
        assert!(
            f.reader
                .open(&Selection {
                    tip: tip.clone(),
                    tip_tree: tree,
                    commit: tip
                })
                .await
                .is_err()
        );
    }
    let id = git(&f.private, &["hash-object", "-w", "--stdin"], b"dup");
    for records in [
        format!("100644 blob {id}\tσ\0100644 blob {id}\tς\0"),
        format!("100644 blob {id}\tStraße\0100644 blob {id}\tSTRASSE\0"),
        format!("160000 commit {}\tinner\0", save.commit),
        format!("100644 blob {id}\tA\0100644 blob {id}\ta\0"),
    ] {
        let tree = git(&f.private, &["mktree", "-z"], records.as_bytes());
        let tip = git(&f.private, &["commit-tree", &tree, "-m", "fixture"], b"");
        assert!(
            f.reader
                .open(&Selection {
                    tip: tip.clone(),
                    tip_tree: tree,
                    commit: tip
                })
                .await
                .is_err()
        );
    }
    let blob = git(
        &f.private,
        &["rev-parse", &format!("{}:file", save.commit)],
        b"",
    );
    let path = f.private.join("objects").join(&blob[..2]).join(&blob[2..]);
    fs::remove_file(path).unwrap();
    assert!(f.reader.open(&selection(&save, &save)).await.is_err());
}

#[tokio::test]
async fn missing_ignored_file_is_filtered_from_older_version() {
    let f = Fixture::new().await;
    fs::write(f.root.join("hidden.tmp"), b"previous").unwrap();
    let first = f.save().await;
    fs::remove_file(f.root.join("hidden.tmp")).unwrap();
    fs::write(f.root.join(".gitignore"), b"*.tmp\n").unwrap();
    let last = f.save().await;
    let mut before = f.reader.open(&selection(&last, &first)).await.unwrap();
    let mut now = f.reader.open(&selection(&last, &last)).await.unwrap();
    let root = File::open(&f.root).unwrap();
    let inv = scan(&root, &ScanPolicy::default()).unwrap();
    before.restrict(&inv, &[]).unwrap();
    now.restrict(&inv, &[]).unwrap();
    let diff = before.compare(&now, None).await.unwrap();
    assert_eq!(diff.entries.len(), 1);
    assert_eq!(diff.entries[0].path, b".gitignore");
}

#[tokio::test]
async fn history_limits_versions_to_a_literal_file_or_subtree() {
    let f = Fixture::new().await;
    fs::create_dir(f.root.join("dir")).unwrap();
    fs::write(f.root.join("dir/*"), "original").unwrap();
    let first = f.save().await;
    fs::write(f.root.join("dir/sibling"), "unrelated").unwrap();
    let second = f.save().await;
    fs::remove_file(f.root.join("dir/*")).unwrap();
    let last = f.save().await;
    let pin = selection(&last, &last);
    let list = |path| f.reader.versions_at(&pin, None, Some(path));
    let file = list(b"dir/*").await.unwrap();
    assert_eq!(
        file.entries.iter().map(|v| &v.commit).collect::<Vec<_>>(),
        [&last.commit, &first.commit]
    );
    let dir = list(b"dir").await.unwrap();
    assert_eq!(dir.entries[1].commit, second.commit);
    assert_eq!(dir.entries.len(), 3);
    assert!(list(b"unknown").await.unwrap().entries.is_empty());
    assert!(list(b"../dir").await.is_err());
}

#[tokio::test]
async fn capture_and_extract_past_the_git_output_limit() {
    // Reuse a synthetic subtree to exceed the reader's 16 MiB listing budget
    // without creating 66,000 files. Even the shortest listing exceeds the cap.
    let f = Fixture::new().await;
    let blob = git(&f.private, &["hash-object", "-w", "--stdin"], b"x");
    let leaves = (0..100)
        .map(|i| format!("100644 blob {blob}\t{i:0200}\0"))
        .collect::<String>();
    let subtree = git(&f.private, &["mktree", "-z"], leaves.as_bytes());
    let branches = (0..660)
        .map(|i| format!("040000 tree {subtree}\t{i:03}\0"))
        .collect::<String>();
    let big = git(&f.private, &["mktree", "-z"], branches.as_bytes());
    let tree = git(
        &f.private,
        &["mktree", "-z"],
        format!("040000 tree {big}\tbig\0").as_bytes(),
    );
    let old = git(&f.private, &["commit-tree", &tree, "-m", "fixture"], b"");
    git(&f.private, &["update-ref", "HEAD", &old], b"");
    // Match a completed capture, which installs both the branch tip and its index.
    git(&f.private, &["read-tree", &old], b"");
    fs::write(f.root.join("big"), "oversized").unwrap();
    fs::write(f.root.join("new"), "ok").unwrap();
    let root = File::open(&f.root).unwrap();
    let inv = scan(
        &root,
        &ScanPolicy {
            byte_limit: 2,
            ..Default::default()
        },
    )
    .unwrap();
    let h = History::new(&f.private);
    assert!(660 * leaves.len() + 660 * 100 * b"big/659/".len() > 16 * 1024 * 1024);
    let save = h.capture(&root, &inv).await.unwrap();
    assert_ne!(save.commit, old);
    assert_eq!(h.tip().await.unwrap(), Some(save.commit.clone()));
    let mut verified = f.reader.open(&selection(&save, &save)).await.unwrap();
    verified.restrict(&inv, &[]).unwrap();
    let dest = f.private.with_file_name("recovered");
    let leaf = format!("big/659/{:0200}", 99);
    let report =
        meshed_core::backup::restore::extract_selected(&verified, &dest, Some(leaf.as_bytes()))
            .await
            .unwrap();
    assert_eq!(report.files, 1);
    assert_eq!(fs::read(dest.join(leaf)).unwrap(), b"x");
}

#[tokio::test]
async fn exclusion_stream_covers_nested_paths_but_not_adjacent_siblings() {
    let f = Fixture::new().await;
    let empty = f.save().await;
    fs::create_dir_all(f.root.join("a/sub")).unwrap();
    for path in ["a-", "a/sub/inside", "a/z", "aa", "b"] {
        fs::write(f.root.join(path), "value").unwrap();
    }
    let full = f.save().await;
    let before = f.reader.open(&selection(&full, &empty)).await.unwrap();
    let mut after = f.reader.open(&selection(&full, &full)).await.unwrap();
    let root = File::open(&f.root).unwrap();
    let inv = scan(&root, &ScanPolicy::default()).unwrap();
    after
        .restrict(&inv, &[b"a".to_vec(), b"a/sub".to_vec()])
        .unwrap();
    after.restrict(&inv, &[b"b".to_vec()]).unwrap();
    let diff = before.compare(&after, None).await.unwrap();
    assert_eq!(
        diff.entries
            .iter()
            .map(|d| d.path.as_slice())
            .collect::<Vec<_>>(),
        [b"a-", b"aa"]
    );
    assert!(
        after
            .compare(&after, None)
            .await
            .unwrap()
            .entries
            .is_empty()
    );
}

#[tokio::test]
async fn canonical_aliases_are_rejected_for_files_and_directories() {
    let f = Fixture::new().await;
    let id = git(&f.private, &["hash-object", "-w", "--stdin"], b"x");
    let subtree = |leaf: &str| {
        git(
            &f.private,
            &["mktree", "-z"],
            format!("100644 blob {id}\t{leaf}\0").as_bytes(),
        )
    };
    let a = subtree("one");
    let b = subtree("two");
    for records in [
        format!("100644 blob {id}\té\0100644 blob {id}\te\u{301}\0"),
        format!("040000 tree {a}\té\0040000 tree {b}\te\u{301}\0"),
    ] {
        let tree = git(&f.private, &["mktree", "-z"], records.as_bytes());
        let tip = git(&f.private, &["commit-tree", &tree, "-m", "fixture"], b"");
        assert!(
            f.reader
                .open(&Selection {
                    tip: tip.clone(),
                    tip_tree: tree,
                    commit: tip
                })
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn capture_holds_both_spellings_of_canonically_equivalent_files_and_directories() {
    let f = Fixture::new().await;
    fs::write(f.root.join("é"), b"one").unwrap();
    if f.root.join("e\u{301}").exists() {
        eprintln!("this volume cannot store both canonical spellings");
        return;
    }
    fs::write(f.root.join("e\u{301}"), b"two").unwrap();
    for dir in ["dir-é", "dir-e\u{301}"] {
        fs::create_dir(f.root.join(dir)).unwrap();
        fs::write(f.root.join(dir).join("inside"), b"private").unwrap();
    }
    fs::write(f.root.join("safe"), b"ok").unwrap();
    let save = f.save().await;
    assert_eq!(
        git(
            &f.private,
            &["ls-tree", "-r", "--name-only", &save.tree],
            b""
        ),
        "safe"
    );
    let held = save
        .held
        .iter()
        .map(|h| h.unwrap().path)
        .collect::<Vec<_>>();
    assert_eq!(
        held,
        ["dir-e\u{301}", "dir-é", "e\u{301}", "é"].map(|s| s.as_bytes())
    );
}

#[tokio::test]
async fn directory_negation_retains_history_for_included_children() {
    let f = Fixture::new().await;
    fs::create_dir(f.root.join("folder")).unwrap();
    fs::write(f.root.join("folder/public"), b"keep").unwrap();
    let visible = f.save().await;
    fs::write(f.root.join("folder/private"), b"hidden").unwrap();
    let latest = f.save().await;
    fs::write(f.root.join(".gitignore"), b"*\n!folder/\n!folder/public\n").unwrap();
    let online = scan(&File::open(&f.root).unwrap(), &ScanPolicy::default()).unwrap();
    let mut policy = Vec::new();
    online.write_recovery_policy(&mut policy).unwrap();
    let offline = Inventory::read_recovery_policy(&policy[..]).unwrap();
    for inventory in [&online, &offline] {
        let mut tree = f.reader.open(&selection(&latest, &latest)).await.unwrap();
        tree.restrict(inventory, &[]).unwrap();
        let page = tree
            .versions_scoped(None, Some(b"folder"), inventory, &())
            .await
            .unwrap();
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].commit, visible.commit);
    }
}
