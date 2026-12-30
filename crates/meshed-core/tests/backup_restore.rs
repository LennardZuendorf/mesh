use meshed_core::backup::{
    history::{History, Save},
    read::{HistoryReader, Selection, VerifiedTree},
    restore::{apply_in_place, extract_new, extract_selected, preview_in_place},
    scan::{Inventory, ScanPolicy, scan},
};
use std::{
    fs::{self, File},
    io,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
};

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    private: PathBuf,
    out: PathBuf,
    fd: File,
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
            fd: File::open(&root).unwrap(),
            root,
            private,
            out: base.join("result"),
        }
    }
    fn inventory(&self) -> Inventory {
        scan(&self.fd, &ScanPolicy::default()).unwrap()
    }
    async fn save(&self) -> Save {
        History::new(&self.private)
            .capture(&self.fd, &self.inventory())
            .await
            .unwrap()
    }
    async fn read(&self, save: &Save) -> VerifiedTree {
        let mut tree = HistoryReader::new(&self.private)
            .open(&Selection {
                tip: save.commit.clone(),
                tip_tree: save.tree.clone(),
                commit: save.commit.clone(),
            })
            .await
            .unwrap();
        tree.restrict(&self.inventory(), &[]).unwrap();
        tree
    }
}

#[tokio::test]
async fn missing_source_recovers_unrelated_files_with_rules_at_max_directory_depth() {
    let f = Fixture::new().await;
    fs::write(f.root.join("notes"), b"keep").unwrap();
    fs::write(f.root.join("private"), b"hidden later").unwrap();
    let saved = f.save().await;
    fs::remove_file(f.root.join("private")).unwrap();
    fs::write(f.root.join(".gitignore"), "private\n").unwrap();
    let prefix = "d/".repeat(128);
    let deep = f.root.join(&prefix);
    fs::create_dir_all(&deep).unwrap();
    fs::write(deep.join(".gitignore"), "local\n").unwrap();
    let mut policy = Vec::new();
    f.inventory().write_recovery_policy(&mut policy).unwrap();
    fs::rename(&f.root, f.root.with_file_name("offline")).unwrap();
    drop(f.fd);

    let recovered = Inventory::read_recovery_policy(&policy[..]).unwrap();
    let hidden = format!("{prefix}local").into_bytes();
    assert!(
        recovered
            .ignored_paths(std::slice::from_ref(&hidden))
            .unwrap()
            .contains(&hidden)
    );
    let mut tree = HistoryReader::new(&f.private)
        .open(&Selection {
            tip: saved.commit.clone(),
            tip_tree: saved.tree,
            commit: saved.commit,
        })
        .await
        .unwrap();
    tree.restrict(&recovered, &[]).unwrap();
    assert_eq!(extract_new(&tree, &f.out).await.unwrap().files, 1);
    assert_eq!(fs::read(f.out.join("notes")).unwrap(), b"keep");
    assert!(!f.out.join("private").exists());
}

#[tokio::test]
async fn recover_new_directory_and_subtree() {
    let f = Fixture::new().await;
    fs::create_dir(f.root.join("dir")).unwrap();
    let script = f.root.join("dir/run");
    let bytes = b"\0\xff\nraw\r\n";
    fs::write(&script, bytes).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    symlink("run", f.root.join("dir/link")).unwrap();
    fs::write(f.root.join("outside"), b"extra").unwrap();
    let tree = f.read(&f.save().await).await;
    assert_eq!(
        extract_selected(&tree, &f.out, Some(b"dir"))
            .await
            .unwrap()
            .files,
        2
    );
    assert_eq!(fs::read(f.out.join("dir/run")).unwrap(), bytes);
    assert_ne!(
        fs::metadata(f.out.join("dir/run"))
            .unwrap()
            .permissions()
            .mode()
            & 0o100,
        0
    );
    assert_eq!(
        fs::read_link(f.out.join("dir/link")).unwrap(),
        PathBuf::from("run")
    );
    assert!(!f.out.join("outside").exists());
    let other = f.out.with_file_name("other");
    assert_eq!(extract_new(&tree, &other).await.unwrap().files, 3);
}

#[tokio::test]
async fn refuse_occupied_or_aliased_destination() {
    let f = Fixture::new().await;
    fs::write(f.root.join("one"), b"old").unwrap();
    let tree = f.read(&f.save().await).await;
    fs::create_dir(&f.out).unwrap();
    assert!(extract_new(&tree, &f.out).await.is_err());
    fs::write(f.out.join("one"), b"preserve").unwrap();
    assert!(extract_new(&tree, &f.out).await.is_err());
    assert_eq!(fs::read(f.out.join("one")).unwrap(), b"preserve");
    let alias = f.out.with_file_name("alias");
    symlink(&f.out, &alias).unwrap();
    assert!(extract_new(&tree, &alias.join("new")).await.is_err());
    assert!(!f.out.join("new").exists());
}

#[tokio::test]
async fn ignored_survives_subtree() {
    let f = Fixture::new().await;
    fs::create_dir(f.root.join("dir")).unwrap();
    fs::write(f.root.join("dir/restore"), b"original").unwrap();
    fs::write(f.root.join("dir/create"), b"old file").unwrap();
    let first = f.save().await;
    fs::remove_file(f.root.join("dir/create")).unwrap();
    fs::write(f.root.join("dir/restore"), b"pending").unwrap();
    fs::write(f.root.join("dir/remove"), b"new file").unwrap();
    fs::write(f.root.join("elsewhere"), b"unselected").unwrap();
    fs::write(f.root.join(".gitignore"), b"*.tmp\n").unwrap();
    fs::write(f.root.join("dir/keep.tmp"), b"ignored").unwrap();
    let tree = f.read(&first).await;
    let inventory = f.inventory();
    let plan = preview_in_place(&tree, &f.fd, &inventory, Some(b"dir"))
        .await
        .unwrap();
    assert_eq!(plan.edits.len(), 3);
    let mut phases = vec![];
    apply_in_place(
        &tree,
        &f.fd,
        &inventory,
        &plan,
        &f.out,
        || Ok(()),
        |p| {
            phases.push(p.clone());
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_eq!(
        phases
            .iter()
            .map(|p| (p.index, p.phase.as_str()))
            .collect::<Vec<_>>(),
        [
            (0, "prepared"),
            (0, "applied"),
            (1, "prepared"),
            (1, "displaced"),
            (1, "applied"),
            (2, "prepared"),
            (2, "displaced"),
            (2, "applied")
        ]
    );
    assert_eq!(fs::read(f.root.join("dir/create")).unwrap(), b"old file");
    assert!(!f.root.join("dir/remove").exists());
    assert_eq!(fs::read(f.root.join("dir/restore")).unwrap(), b"original");
    assert_eq!(fs::read(f.out.join("1")).unwrap(), b"new file");
    assert_eq!(fs::read(f.out.join("2")).unwrap(), b"pending");
    assert_eq!(fs::read(f.root.join("dir/keep.tmp")).unwrap(), b"ignored");
    assert_eq!(fs::read(f.root.join("elsewhere")).unwrap(), b"unselected");
}

#[tokio::test]
async fn newly_ignored_target_is_untouched_at_first_and_later_exchanges() {
    for (index, target) in [(0, "a"), (1, "b")] {
        let f = Fixture::new().await;
        fs::create_dir(f.root.join("dir")).unwrap();
        for path in ["dir/a", "dir/b"] {
            fs::write(f.root.join(path), "saved").unwrap();
        }
        let version = f.save().await;
        for path in ["dir/a", "dir/b"] {
            fs::write(f.root.join(path), "working").unwrap();
        }
        let tree = f.read(&version).await;
        let inventory = f.inventory();
        let plan = preview_in_place(&tree, &f.fd, &inventory, None)
            .await
            .unwrap();
        let result = apply_in_place(
            &tree,
            &f.fd,
            &inventory,
            &plan,
            &f.out,
            || Ok(()),
            |p| {
                if p.phase == "prepared" && p.index == index {
                    fs::write(f.root.join("dir/.gitignore"), target)?;
                }
                Ok(())
            },
        )
        .await;
        assert_eq!(
            fs::read(f.root.join("dir").join(target)).unwrap(),
            b"working"
        );
        assert!(result.is_err());
    }
}

#[tokio::test]
async fn reviewed_rule_replacement_allows_the_next_visible_edit() {
    let f = Fixture::new().await;
    fs::write(f.root.join(".gitignore"), "private\n").unwrap();
    fs::write(f.root.join("notes"), "saved").unwrap();
    let version = f.save().await;
    fs::write(f.root.join(".gitignore"), "private\ncache\n").unwrap();
    fs::write(f.root.join("notes"), "working").unwrap();
    let tree = f.read(&version).await;
    let inventory = f.inventory();
    let plan = preview_in_place(&tree, &f.fd, &inventory, None)
        .await
        .unwrap();
    apply_in_place(
        &tree,
        &f.fd,
        &inventory,
        &plan,
        &f.out,
        || Ok(()),
        |_| Ok(()),
    )
    .await
    .unwrap();
    assert_eq!(fs::read(f.root.join("notes")).unwrap(), b"saved");
}

#[tokio::test]
async fn late_editor_survives() {
    let f = Fixture::new().await;
    let path = f.root.join("file");
    fs::write(&path, "selected").unwrap();
    let first = f.save().await;
    fs::write(&path, "pending").unwrap();
    let tree = f.read(&first).await;
    let inventory = f.inventory();
    let plan = preview_in_place(&tree, &f.fd, &inventory, None)
        .await
        .unwrap();
    let mut phases = vec![];
    let result = apply_in_place(
        &tree,
        &f.fd,
        &inventory,
        &plan,
        &f.out,
        || Ok(()),
        |p| {
            if p.phase == "prepared" {
                let path = path.clone();
                std::thread::spawn(move || fs::write(path, "editor bytes").unwrap())
                    .join()
                    .unwrap();
            }
            phases.push(p.phase.clone());
            Ok(())
        },
    )
    .await;
    assert!(result.is_err());
    assert_eq!(phases, ["prepared", "conflict"]);
    assert_eq!(fs::read(&path).unwrap(), b"editor bytes");
    assert_eq!(fs::read(f.out.join("new-0")).unwrap(), b"selected");
    assert!(!f.out.join("0").exists());
}

#[tokio::test]
async fn interrupted_after_exchange_preserves_evidence_and_replay_stops() {
    let f = Fixture::new().await;
    let path = f.root.join("file");
    fs::write(&path, "selected").unwrap();
    let first = f.save().await;
    fs::write(&path, "pending").unwrap();
    let tree = f.read(&first).await;
    let inventory = f.inventory();
    let plan = preview_in_place(&tree, &f.fd, &inventory, None)
        .await
        .unwrap();
    let result = apply_in_place(
        &tree,
        &f.fd,
        &inventory,
        &plan,
        &f.out,
        || Ok(()),
        |p| {
            if p.phase == "applied" {
                return Err(io::Error::other("journal interrupted"));
            }
            Ok(())
        },
    )
    .await;
    assert!(result.is_err());
    assert!(
        apply_in_place(
            &tree,
            &f.fd,
            &inventory,
            &plan,
            &f.out,
            || Ok(()),
            |_| Ok(())
        )
        .await
        .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), b"selected");
    assert_eq!(fs::read(f.out.join("0")).unwrap(), b"pending");
}

#[tokio::test]
async fn refuse_parent_replaced_by_symlink() {
    let f = Fixture::new().await;
    fs::create_dir(f.root.join("dir")).unwrap();
    fs::write(f.root.join("dir/file"), "selected").unwrap();
    let first = f.save().await;
    fs::write(f.root.join("dir/file"), "pending").unwrap();
    let tree = f.read(&first).await;
    let inventory = f.inventory();
    let plan = preview_in_place(&tree, &f.fd, &inventory, None)
        .await
        .unwrap();
    let outside = f.root.with_file_name("outside");
    fs::rename(f.root.join("dir"), &outside).unwrap();
    symlink(&outside, f.root.join("dir")).unwrap();
    assert!(
        apply_in_place(
            &tree,
            &f.fd,
            &inventory,
            &plan,
            &f.out,
            || Ok(()),
            |_| Ok(())
        )
        .await
        .is_err()
    );
    assert_eq!(fs::read(outside.join("file")).unwrap(), b"pending");
}

#[tokio::test]
async fn later_editor_keeps_a_new_change_after_a_successful_exchange() {
    let f = Fixture::new().await;
    let path = f.root.join("file");
    fs::write(&path, "selected").unwrap();
    let first = f.save().await;
    fs::write(&path, "pending").unwrap();
    let tree = f.read(&first).await;
    let inventory = f.inventory();
    let plan = preview_in_place(&tree, &f.fd, &inventory, None)
        .await
        .unwrap();
    let result = apply_in_place(
        &tree,
        &f.fd,
        &inventory,
        &plan,
        &f.out,
        || Ok(()),
        |p| {
            if p.phase == "applied" {
                fs::write(&path, "edited again")?;
            }
            Ok(())
        },
    )
    .await;
    assert!(result.is_err());
    assert_eq!(fs::read(&path).unwrap(), b"edited again");
    assert_eq!(fs::read(f.out.join("0")).unwrap(), b"pending");
}

#[tokio::test]
async fn unsupported_names_cannot_make_a_saved_sibling_unreadable() {
    let f = Fixture::new().await;
    fs::write(f.root.join("run"), "working").unwrap();
    symlink("./run", f.root.join("link")).unwrap();
    for name in ["note.", r"a\b", "trailing "] {
        fs::write(f.root.join(name), "unsupported").unwrap();
    }
    let save = f.save().await;
    let tree = f.read(&save).await;
    extract_new(&tree, &f.out).await.unwrap();
    assert_eq!(fs::read(f.out.join("run")).unwrap(), b"working");
    assert_eq!(
        fs::read_link(f.out.join("link")).unwrap().as_os_str(),
        "./run"
    );
    assert_eq!(save.held.len(), 3);
    assert_eq!(fs::read_dir(f.out).unwrap().count(), 2);
    assert_eq!(fs::read_dir(f.root).unwrap().count(), 5);
}

#[tokio::test]
async fn held_file_is_available_for_extraction_only() {
    let f = Fixture::new().await;
    fs::write(f.root.join("note"), "old").unwrap();
    let save = f.save().await;
    fs::write(f.root.join("note"), "new oversized version").unwrap();
    let inv = scan(
        &f.fd,
        &ScanPolicy {
            byte_limit: 3,
            ..Default::default()
        },
    )
    .unwrap();
    let mut tree = f.read(&save).await;
    tree.restrict(&inv, &[]).unwrap();
    extract_selected(&tree, &f.out, Some(b"note"))
        .await
        .unwrap();
    assert_eq!(fs::read(f.out.join("note")).unwrap(), b"old");
    assert!(
        preview_in_place(&tree, &f.fd, &inv, Some(b"note"))
            .await
            .is_err()
    );
    assert_eq!(
        fs::read(f.root.join("note")).unwrap(),
        b"new oversized version"
    );
}

#[tokio::test]
async fn restoring_nested_ignore_rules_checks_the_effective_exclusions() {
    let f = Fixture::new().await;
    fs::create_dir(f.root.join("dir")).unwrap();
    let rule = f.root.join("dir/.gitignore");
    fs::write(&rule, b"*.tmp\n").unwrap();
    let old = f.save().await;
    fs::write(&rule, b"*.tmp\nlocal\n").unwrap();
    fs::write(f.root.join("dir/cache.tmp"), b"ignored").unwrap();
    let tree = f.read(&old).await;
    let path: Option<&[u8]> = Some(b"dir/.gitignore");
    assert!(
        preview_in_place(&tree, &f.fd, &f.inventory(), path)
            .await
            .is_ok()
    );
    fs::write(f.root.join("dir/local"), b"private").unwrap();
    assert!(
        preview_in_place(&tree, &f.fd, &f.inventory(), path)
            .await
            .is_err()
    );
}

#[test]
fn post_restore_scan_refuses_files_arriving_under_a_removed_rule() {
    let dir = tempfile::tempdir().unwrap();
    let root = File::open(dir.path()).unwrap();
    let rule = dir.path().join(".gitignore");
    fs::write(&rule, b"*.local\n").unwrap();
    let before = scan(&root, &ScanPolicy::default()).unwrap();
    fs::remove_file(rule).unwrap();
    fs::write(dir.path().join("late.local"), b"ignored").unwrap();
    let after = scan(&root, &ScanPolicy::default()).unwrap();
    assert!(before.check_restore_capture(&after).is_err());
}

#[tokio::test]
async fn extraction_rechecks_output_after_staging_before_publication() {
    let f = Fixture::new().await;
    fs::write(f.root.join("note"), b"hello").unwrap();
    let tree = f.read(&f.save().await).await;
    let mut calls = 0;
    let result = meshed_core::backup::restore::extract_checked(&tree, &f.out, None, || {
        calls += 1;
        if calls > 1 {
            return Err(io::Error::other("ownership changed"));
        }
        Ok(())
    })
    .await;
    assert!(result.is_err());
    assert!(!f.out.exists());
    assert_eq!(calls, 2);
}

#[tokio::test]
async fn in_place_displacement_checks_the_actual_inode_and_bytes_before_installing() {
    use std::{cell::Cell, os::unix::fs::MetadataExt};
    for replace in [true, false] {
        let f = Fixture::new().await;
        let path = f.root.join("file");
        fs::write(&path, "selected").unwrap();
        let first = f.save().await;
        fs::write(&path, "pending").unwrap();
        let tree = f.read(&first).await;
        let inventory = f.inventory();
        let plan = preview_in_place(&tree, &f.fd, &inventory, None)
            .await
            .unwrap();
        let competing = f.private.join("competing");
        fs::write(&competing, "pending").unwrap();
        let moved = Cell::new(None);
        let mut phases = Vec::new();
        let result = apply_in_place(
            &tree,
            &f.fd,
            &inventory,
            &plan,
            &f.out,
            || {
                // Land after the last content check, immediately before the move.
                if moved.get().is_none() {
                    if replace {
                        fs::rename(&competing, &path)?;
                    } else {
                        fs::write(&path, "editor")?;
                    }
                    moved.set(Some(fs::metadata(&path)?.ino()));
                }
                Ok(())
            },
            |progress| {
                phases.push(progress.phase.clone());
                Ok(())
            },
        )
        .await;
        assert!(result.is_err());
        assert_eq!(phases, ["prepared", "displaced", "conflict"]);
        assert!(!path.exists());
        assert_eq!(
            fs::metadata(f.out.join("0")).unwrap().ino(),
            moved.get().unwrap()
        );
        assert_eq!(
            fs::read_to_string(f.out.join("0")).unwrap(),
            if replace { "pending" } else { "editor" }
        );
        assert_eq!(fs::read(f.out.join("new-0")).unwrap(), b"selected");
    }
}

#[tokio::test]
async fn in_place_displacement_never_clobbers_a_recreated_destination() {
    let f = Fixture::new().await;
    let path = f.root.join("file");
    fs::write(&path, "selected").unwrap();
    let first = f.save().await;
    fs::write(&path, "pending").unwrap();
    let tree = f.read(&first).await;
    let inventory = f.inventory();
    let plan = preview_in_place(&tree, &f.fd, &inventory, None)
        .await
        .unwrap();
    let result = apply_in_place(
        &tree,
        &f.fd,
        &inventory,
        &plan,
        &f.out,
        || Ok(()),
        |p| {
            if p.phase == "displaced" {
                assert!(!path.exists());
                fs::write(&path, "editor")?;
            }
            Ok(())
        },
    )
    .await;
    assert!(result.is_err());
    assert_eq!(fs::read(path).unwrap(), b"editor");
    assert_eq!(fs::read(f.out.join("0")).unwrap(), b"pending");
    assert_eq!(fs::read(f.out.join("new-0")).unwrap(), b"selected");
}

#[tokio::test]
async fn in_place_restore_rejects_replaced_parent_even_if_file_identity_survives() {
    let f = Fixture::new().await;
    let dir = f.root.join("dir");
    let file = dir.join("note");
    fs::create_dir(&dir).unwrap();
    fs::write(&file, "selected").unwrap();
    let first = f.save().await;
    fs::write(&file, "pending").unwrap();
    let tree = f.read(&first).await;
    let plan = preview_in_place(&tree, &f.fd, &f.inventory(), None)
        .await
        .unwrap();
    let former = dir.with_file_name("former");
    fs::rename(&dir, &former).unwrap();
    fs::create_dir(&dir).unwrap();
    fs::rename(former.join("note"), &file).unwrap();
    let inventory = f.inventory();
    let reviewed_again = preview_in_place(&tree, &f.fd, &inventory, None)
        .await
        .unwrap();
    assert_ne!(plan, reviewed_again);
    let result = apply_in_place(
        &tree,
        &f.fd,
        &inventory,
        &plan,
        &f.out,
        || Ok(()),
        |_| Ok(()),
    )
    .await;
    assert!(result.is_err());
    assert_eq!(fs::read(file).unwrap(), b"pending");
    assert!(!f.out.exists());
}
