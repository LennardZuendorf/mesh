//! Shared reconciliation cases. The fixture simulates an isolated fetch.
use meshed_core::{
    backup::{
        history::{History, Save},
        scan::{ScanPolicy, scan},
    },
    sync::{Approval, Outcome, Resolution, ReviewKind, bootstrap, reconcile},
};
use std::{
    fs::{self, File},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("/usr/bin/git")
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.test"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .trim_end()
        .to_owned()
}

struct Fixture {
    _tmp: tempfile::TempDir,
    work: PathBuf,
    db: PathBuf,
    other: PathBuf,
    root: File,
    history: History,
    policy: ScanPolicy,
}
impl Fixture {
    async fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let work = dir.join("folder");
        let other = dir.join("peer");
        let db = dir.join("storage");
        fs::create_dir(&work).unwrap();
        fs::create_dir(&other).unwrap();
        let history = History::new(&db);
        history.init().await.unwrap();
        let root = File::open(&work).unwrap();
        git(&other, &["init", "-b", "main"]);
        Self {
            _tmp: tmp,
            work,
            db,
            other,
            root,
            history,
            policy: ScanPolicy::default(),
        }
    }
    async fn save(&self) -> Save {
        self.history
            .capture(&self.root, &scan(&self.root, &self.policy).unwrap())
            .await
            .unwrap()
    }
    async fn start(&self) -> Save {
        fs::write(self.work.join("note"), "initial").unwrap();
        let save = self.save().await;
        git(
            &self.other,
            &["fetch", self.db.to_str().unwrap(), &save.commit],
        );
        git(&self.other, &["checkout", "-B", "main", &save.commit]);
        save
    }
    fn incoming(&self) -> Vec<String> {
        git(&self.other, &["add", "-A"]);
        git(&self.other, &["commit", "-m", "outside"]);
        let id = git(&self.other, &["rev-parse", "HEAD"]);
        git(
            &self.db,
            &[
                "fetch",
                "--no-write-fetch-head",
                self.other.to_str().unwrap(),
                &id,
            ],
        );
        vec![id]
    }
    async fn run(
        &self,
        local: &Save,
        tips: &[String],
        review: Option<&Approval>,
    ) -> std::io::Result<Outcome> {
        reconcile(
            &self.history,
            &self.root,
            &self.policy,
            local,
            tips,
            review,
            || Ok(()),
        )
        .await
    }
}

#[tokio::test]
async fn outside_change_advances_a_clean_folder_without_creating_a_commit() {
    let f = Fixture::new().await;
    let a = f.start().await;
    fs::write(f.other.join("note"), "peer").unwrap();
    let tips = f.incoming();
    let Outcome::Ready(b) = f.run(&a, &tips, None).await.unwrap() else {
        panic!()
    };
    assert_eq!(b.commit, tips[0]);
    assert_eq!(fs::read(f.work.join("note")).unwrap(), b"peer");
    assert!(!f.work.join(".git").exists());
    assert_eq!(f.save().await.commit, b.commit);
    assert!(matches!(f.run(&b,&tips,None).await.unwrap(),Outcome::Ready(s) if s.commit==b.commit));
}
#[tokio::test]
async fn pending_does_not_move_branch_and_first_import_preserves_both_sides() {
    let f = Fixture::new().await;
    fs::write(f.work.join("local"), "mine").unwrap();
    fs::write(f.other.join("outside"), "remote").unwrap();
    let tips = f.incoming();
    let p = f
        .history
        .pending(&f.root, &scan(&f.root, &f.policy).unwrap())
        .await
        .unwrap();
    assert!(f.history.tip().await.unwrap().is_none());
    assert_eq!(git(&f.db, &["show", &format!("{}:local", p.tree)]), "mine");
    let Outcome::Ready(s) = bootstrap(&f.history, &f.root, &f.policy, &p, &tips, || Ok(()))
        .await
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(
        git(&f.db, &["rev-parse", &format!("{}^", s.commit)]),
        tips[0]
    );
    assert_eq!(fs::read(f.work.join("outside")).unwrap(), b"remote");
    assert_eq!(fs::read(f.work.join("local")).unwrap(), b"mine");
}

#[tokio::test]
async fn import_can_inspect_both_sides_of_a_directory_collision() {
    for local_directory in [true, false] {
        let f = Fixture::new().await;
        let (directory, file) = if local_directory {
            (&f.work, &f.other)
        } else {
            (&f.other, &f.work)
        };
        fs::create_dir(directory.join("item")).unwrap();
        fs::write(directory.join("item/child"), b"child").unwrap();
        fs::set_permissions(
            directory.join("item/child"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        fs::write(file.join("item"), b"file").unwrap();
        let tips = f.incoming();
        let p = f
            .history
            .pending(&f.root, &scan(&f.root, &f.policy).unwrap())
            .await
            .unwrap();
        let Outcome::Review(review) =
            bootstrap(&f.history, &f.root, &f.policy, &p, &tips, || Ok(()))
                .await
                .unwrap()
        else {
            panic!()
        };
        assert_eq!(review.paths, [b"item".to_vec(), b"item/child".to_vec()]);
        let (directory, file) = if local_directory {
            (&review.local, &review.incoming)
        } else {
            (&review.incoming, &review.local)
        };
        assert_eq!(
            f.history.review_mode(directory, b"item").await.unwrap(),
            "040000"
        );
        assert_eq!(
            f.history
                .review_mode(directory, b"item/child")
                .await
                .unwrap(),
            "100755"
        );
        assert_eq!(
            f.history.review_mode(file, b"item").await.unwrap(),
            "100644"
        );
        assert_eq!(
            f.history.review_mode(file, b"item/child").await.unwrap(),
            "absent"
        );
        assert_eq!(
            f.history
                .review_range(directory, b"item/child", 0)
                .await
                .unwrap()
                .unwrap()
                .0,
            b"child"
        );
        assert_eq!(
            f.history
                .review_range(file, b"item", 0)
                .await
                .unwrap()
                .unwrap()
                .0,
            b"file"
        );
        assert!(f.history.tip().await.unwrap().is_none());
    }
}

#[tokio::test]
async fn differing_modes_stop_first_import_before_any_write() {
    let f = Fixture::new().await;
    fs::write(f.work.join("note"), "hello").unwrap();
    fs::write(f.other.join("note"), "hello").unwrap();
    fs::set_permissions(f.other.join("note"), fs::Permissions::from_mode(0o700)).unwrap();
    let tips = f.incoming();
    let p = f
        .history
        .pending(&f.root, &scan(&f.root, &f.policy).unwrap())
        .await
        .unwrap();
    assert!(
        matches!(bootstrap(&f.history,&f.root,&f.policy,&p,&tips,||Ok(())).await.unwrap(),Outcome::Review(x) if x.kind==ReviewKind::Import)
    );
    assert!(f.history.tip().await.unwrap().is_none());
}

#[tokio::test]
async fn merge_keeps_both_parents_and_unrelated_held_bytes() {
    let mut f = Fixture::new().await;
    f.start().await;
    f.policy.byte_limit = 10;
    fs::write(f.work.join("note"), "too many words").unwrap();
    fs::write(f.work.join("local"), "mine").unwrap();
    let local = f.save().await;
    fs::write(f.other.join("outside"), "theirs").unwrap();
    let tips = f.incoming();
    let Outcome::Ready(result) = f.run(&local, &tips, None).await.unwrap() else {
        panic!()
    };
    assert_eq!(
        git(&f.db, &["show", "-s", "--format=%P", &result.commit]),
        format!("{} {}", local.commit, tips[0])
    );
    assert_eq!(fs::read(f.work.join("note")).unwrap(), b"too many words");
    assert_eq!(git(&f.db, &["show", "HEAD:note"]), "initial");
    assert_eq!(fs::read(f.work.join("outside")).unwrap(), b"theirs");
    fs::write(f.other.join("note"), "incoming").unwrap();
    assert!(f.run(&result, &f.incoming(), None).await.is_err());
    assert_eq!(fs::read(f.work.join("note")).unwrap(), b"too many words");
}

#[tokio::test]
async fn later_revert_cannot_mask_an_earlier_change_to_a_held_path() {
    let mut f = Fixture::new().await;
    let base = f.start().await;
    f.policy.byte_limit = 10;
    fs::write(f.work.join("note"), b"oversized local bytes").unwrap();
    let local = f.save().await;
    assert_eq!(local.held.len(), 1);
    fs::write(f.other.join("note"), b"edited").unwrap();
    let mut tips = f.incoming();
    fs::write(f.other.join("note"), b"initial").unwrap();
    tips.extend(f.incoming());
    assert!(f.run(&local, &tips, None).await.is_err());
    assert_eq!(f.history.tip().await.unwrap().unwrap(), base.commit);
    assert_eq!(
        fs::read(f.work.join("note")).unwrap(),
        b"oversized local bytes"
    );
}

#[tokio::test]
async fn conflict_requires_an_exact_resolution() {
    let f = Fixture::new().await;
    f.start().await;
    fs::write(f.work.join("note"), "mine").unwrap();
    let a = f.save().await;
    fs::write(f.other.join("clean"), "incoming").unwrap();
    fs::write(f.other.join("note"), "theirs").unwrap();
    let tips = f.incoming();
    let Outcome::Review(review) = f.run(&a, &tips, None).await.unwrap() else {
        panic!()
    };
    assert_eq!(review.kind, ReviewKind::Conflict);
    assert_eq!(review.paths, vec![b"note".to_vec()]);
    assert_eq!(fs::read(f.work.join("note")).unwrap(), b"mine");
    let inspected = meshed_core::sync::contents(&f.history, &review, b"note")
        .await
        .unwrap();
    assert_eq!(inspected.local.unwrap(), b"mine");
    assert_eq!(inspected.incoming.unwrap(), b"theirs");
    let approval = Approval {
        id: review.id.clone(),
        resolutions: vec![Resolution {
            path: b"note".to_vec(),
            contents: Some(b"reviewed".to_vec()),
            blob: None,
            executable: false,
        }],
    };
    let (tree, changes) = f
        .history
        .proposed_merge(&review, &approval.resolutions)
        .await
        .unwrap();
    assert_eq!(changes, [b"clean".to_vec(), b"note".to_vec()]);
    assert_eq!(git(&f.db, &["show", &format!("{tree}:clean")]), "incoming");
    let Outcome::Ready(b) = f.run(&a, &tips, Some(&approval)).await.unwrap() else {
        panic!()
    };
    assert_eq!(b.tree, tree);
    assert_eq!(fs::read(f.work.join("note")).unwrap(), b"reviewed");
    assert_eq!(
        git(&f.db, &["show", "-s", "--format=%P", &b.commit]),
        format!("{} {}", a.commit, tips[0])
    );
}

#[tokio::test]
async fn deletion_waits_for_review_and_does_not_erase_a_late_edit() {
    let f = Fixture::new().await;
    let a = f.start().await;
    fs::remove_file(f.other.join("note")).unwrap();
    let tips = f.incoming();
    let Outcome::Review(review) = f.run(&a, &tips, None).await.unwrap() else {
        panic!()
    };
    assert_eq!(review.kind, ReviewKind::Deletion);
    assert_eq!(fs::read(f.work.join("note")).unwrap(), b"initial");
    let approval = Approval {
        id: review.id,
        resolutions: vec![],
    };
    fs::write(f.work.join("note"), "late edit").unwrap();
    assert!(f.run(&a, &tips, Some(&approval)).await.is_err());
    assert_eq!(fs::read(f.work.join("note")).unwrap(), b"late edit");
    assert_eq!(f.history.tip().await.unwrap(), Some(a.commit));
}

#[tokio::test]
async fn approved_delete_retains_preimage_and_external_index() {
    let f = Fixture::new().await;
    let a = f.start().await;
    fs::remove_file(f.other.join("note")).unwrap();
    let tips = f.incoming();
    let Outcome::Review(review) = f.run(&a, &tips, None).await.unwrap() else {
        panic!()
    };
    let approval = Approval {
        id: review.id,
        resolutions: vec![],
    };
    let Outcome::Ready(result) = f.run(&a, &tips, Some(&approval)).await.unwrap() else {
        panic!()
    };
    assert_eq!(result.commit, tips[0]);
    assert!(!f.work.join("note").exists());
    assert!(f.db.join("index").is_file());
    assert_eq!(git(&f.db, &["write-tree"]), result.tree);
    assert!(
        fs::read_dir(&f.db)
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| fs::read(e.path().join("files/0")).ok().as_deref() == Some(b"initial"))
    );
}

#[tokio::test]
async fn ignore_rules_survive_removal_and_cover_new_private_files() {
    let mut f = Fixture::new().await;
    fs::create_dir(f.work.join("notes")).unwrap();
    let rule = f.work.join("notes/.gitignore");
    fs::write(&rule, b"*.local\n").unwrap();
    let first = scan(&f.root, &f.policy).unwrap();
    assert!(!f.history.retain_exclusions(&first, &mut f.policy).unwrap());
    fs::remove_file(rule).unwrap();
    fs::write(f.work.join("notes/new.local"), "private").unwrap();
    let restarted = History::new(&f.db);
    let next = scan(&f.root, &f.policy).unwrap();
    assert!(restarted.retain_exclusions(&next, &mut f.policy).unwrap());
    let save = f.save().await;
    assert_eq!(git(&f.db, &["ls-tree", "-r", &save.commit]), "");
    fs::create_dir(f.other.join("notes")).unwrap();
    fs::write(f.other.join("notes/new.local"), "incoming").unwrap();
    let tips = f.incoming();
    assert!(f.run(&save, &tips, None).await.is_err());
    assert_eq!(
        fs::read(f.work.join("notes/new.local")).unwrap(),
        b"private"
    );
}

#[tokio::test]
async fn interruption_after_install_finishes_once_against_matching_tips() {
    let f = Fixture::new().await;
    let a = f.start().await;
    fs::write(f.other.join("note"), "peer").unwrap();
    let tips = f.incoming();
    let result = reconcile(&f.history, &f.root, &f.policy, &a, &tips, None, || {
        if fs::read(f.work.join("note")).ok().as_deref() == Some(b"peer") {
            Err(std::io::Error::other("simulated stop"))
        } else {
            Ok(())
        }
    })
    .await;
    assert!(result.is_err());
    assert!(f.db.join("mesh-applying").exists());
    let restarted = History::new(&f.db);
    assert!(
        restarted
            .recover_sync(&f.root, &f.policy, &[], || Ok(()))
            .await
            .is_err()
    );
    restarted
        .recover_sync(&f.root, &f.policy, &tips, || Ok(()))
        .await
        .unwrap();
    assert_eq!(restarted.tip().await.unwrap(), Some(tips[0].clone()));
    assert_eq!(f.save().await.commit, tips[0]);
    assert_eq!(
        git(&f.db, &["write-tree"]),
        git(&f.db, &["rev-parse", "HEAD^{tree}"])
    );
}

#[tokio::test]
async fn recreated_name_after_displacement_is_never_replaced() {
    let f = Fixture::new().await;
    let a = f.start().await;
    fs::write(f.other.join("note"), "peer").unwrap();
    let tips = f.incoming();
    let result = reconcile(&f.history, &f.root, &f.policy, &a, &tips, None, || {
        if !f.work.join("note").exists() {
            fs::write(f.work.join("note"), "racing writer")?
        }
        Ok(())
    })
    .await;
    assert!(result.is_err());
    assert_eq!(fs::read(f.work.join("note")).unwrap(), b"racing writer");
    assert_eq!(f.history.tip().await.unwrap(), Some(a.commit));
    assert!(
        f.history
            .recover_sync(&f.root, &f.policy, &tips, || Ok(()))
            .await
            .is_err()
    );
    assert!(
        fs::read_dir(&f.db)
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| fs::read(e.path().join("files/0")).ok().as_deref() == Some(b"initial"))
    );
}

#[tokio::test]
async fn occupied_index_is_untouched() {
    let f = Fixture::new().await;
    let a = f.start().await;
    fs::write(f.other.join("note"), "peer").unwrap();
    let tips = f.incoming();
    fs::write(f.db.join("index"), "unrelated user state").unwrap();
    assert!(f.run(&a, &tips, None).await.is_err());
    assert_eq!(
        fs::read(f.db.join("index")).unwrap(),
        b"unrelated user state"
    );
    assert_eq!(fs::read(f.work.join("note")).unwrap(), b"initial");
}

#[tokio::test]
async fn conflict_and_unrelated_deletion_require_separate_approvals() {
    let f = Fixture::new().await;
    fs::write(f.work.join("remove"), "keep until reviewed").unwrap();
    f.start().await;
    fs::write(f.work.join("note"), "mine").unwrap();
    let a = f.save().await;
    fs::remove_file(f.other.join("remove")).unwrap();
    fs::write(f.other.join("note"), "peer").unwrap();
    let tips = f.incoming();
    let Outcome::Review(conflict) = f.run(&a, &tips, None).await.unwrap() else {
        panic!()
    };
    let decision = Approval {
        id: conflict.id,
        resolutions: vec![Resolution {
            path: b"note".to_vec(),
            contents: Some(b"reviewed".to_vec()),
            blob: None,
            executable: false,
        }],
    };
    let Outcome::Review(deletion) = f.run(&a, &tips, Some(&decision)).await.unwrap() else {
        panic!()
    };
    assert_eq!(deletion.kind, ReviewKind::Deletion);
    assert_eq!(
        fs::read(f.work.join("remove")).unwrap(),
        b"keep until reviewed"
    );
    assert_eq!(fs::read(f.work.join("note")).unwrap(), b"mine");
    let answers = [
        decision,
        Approval {
            id: deletion.id,
            resolutions: vec![],
        },
    ];
    let result = meshed_core::sync::reconcile_many(
        &f.history,
        &f.root,
        &f.policy,
        &a,
        &tips,
        &answers,
        || Ok(()),
    )
    .await
    .unwrap();
    assert!(matches!(result, Outcome::Ready(_)));
    assert_eq!(fs::read(f.work.join("note")).unwrap(), b"reviewed");
    assert!(!f.work.join("remove").exists());
}

#[tokio::test]
async fn unchanged_remote_cannot_authorize_delivery_after_a_late_local_edit() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let f = Fixture::new().await;
    let a = f.start().await;
    let calls = AtomicUsize::new(0);
    let result = reconcile(
        &f.history,
        &f.root,
        &f.policy,
        &a,
        std::slice::from_ref(&a.commit),
        None,
        || {
            if calls.fetch_add(1, Ordering::SeqCst) == 1 {
                fs::write(f.work.join("note"), "changed")?;
            }
            Ok(())
        },
    )
    .await;
    assert!(result.is_err());
    assert_eq!(fs::read(f.work.join("note")).unwrap(), b"changed");
}

#[tokio::test]
async fn a_repository_or_foreign_ref_lock_stops_checkout_before_any_file_moves() {
    let f = Fixture::new().await;
    let a = f.start().await;
    fs::write(f.other.join("note"), "remote").unwrap();
    let tips = f.incoming();
    let lock = f.db.join("refs/heads/mesh/device.lock");
    fs::write(&lock, b"other").unwrap();
    assert!(f.run(&a, &tips, None).await.is_err());
    assert_eq!(fs::read(f.work.join("note")).unwrap(), b"initial");
    assert_eq!(fs::read(lock).unwrap(), b"other");
    let g = Fixture::new().await;
    let a = g.start().await;
    fs::write(g.other.join("note"), "remote").unwrap();
    let tips = g.incoming();
    git(&g.work, &["init", "-b", "main"]);
    assert!(g.run(&a, &tips, None).await.is_err());
    assert_eq!(fs::read(g.work.join("note")).unwrap(), b"initial");
}

async fn stop_after(f: &Fixture, point: &str) -> (Save, Vec<String>, PathBuf) {
    fs::write(f.work.join("second"), "old second").unwrap();
    let local = f.start().await;
    fs::write(f.other.join("note"), "peer").unwrap();
    fs::write(f.other.join("second"), "new second").unwrap();
    fs::write(f.other.join("third"), "added").unwrap();
    let tips = f.incoming();
    let result = reconcile(&f.history, &f.root, &f.policy, &local, &tips, None, || {
        if let Ok(name) = fs::read_to_string(f.db.join("mesh-applying"))
            && f.db.join(name).join(point).is_file()
        {
            return Err(std::io::Error::other("simulated stop"));
        }
        Ok(())
    })
    .await;
    assert!(result.is_err(), "missed interruption {point}");
    let journal =
        f.db.join(fs::read_to_string(f.db.join("mesh-applying")).unwrap());
    assert!(journal.join(point).is_file());
    assert_eq!(f.history.tip().await.unwrap().as_ref(), Some(&local.commit));
    (local, tips, journal)
}

#[tokio::test]
async fn each_interrupted_edit_resumes_only_from_proven_inodes() {
    for phase in [
        "0-prepared",
        "0-displaced",
        "0-applied",
        "1-displaced",
        "1-applied",
        "2-applied",
    ] {
        let f = Fixture::new().await;
        let (_, tips, journal) = stop_after(&f, phase).await;
        let restarted = History::new(&f.db);
        restarted
            .recover_sync(&f.root, &f.policy, &tips, || Ok(()))
            .await
            .unwrap_or_else(|e| panic!("{phase}: {e}"));
        assert_eq!(restarted.tip().await.unwrap().as_ref(), Some(&tips[0]));
        assert_eq!(fs::read(f.work.join("note")).unwrap(), b"peer");
        assert_eq!(fs::read(f.work.join("second")).unwrap(), b"new second");
        assert_eq!(fs::read(f.work.join("third")).unwrap(), b"added");
        assert_eq!(fs::read(journal.join("files/0")).unwrap(), b"initial");
        assert_eq!(fs::read(journal.join("files/1")).unwrap(), b"old second");
        assert!(!f.db.join("mesh-applying").exists());
        restarted
            .recover_sync(&f.root, &f.policy, &tips, || Ok(()))
            .await
            .unwrap();
        assert_eq!(f.save().await.commit, tips[0]);
    }
}

#[tokio::test]
async fn recovery_blocks_equal_byte_replacements_of_incoming_and_live_files() {
    for (phase, file) in [
        ("0-prepared", "new-0"),
        ("0-displaced", "0"),
        ("0-applied", "note"),
        ("0-applied", "second"),
        ("2-applied", "third"),
    ] {
        let f = Fixture::new().await;
        let (local, tips, journal) = stop_after(&f, phase).await;
        let path = if file == "new-0" || file == "0" {
            journal.join("files").join(file)
        } else {
            f.work.join(file)
        };
        let bytes = fs::read(&path).unwrap();
        fs::rename(&path, f.db.join("saved-by-editor")).unwrap();
        fs::write(&path, &bytes).unwrap();
        let restarted = History::new(&f.db);
        assert!(
            restarted
                .recover_sync(&f.root, &f.policy, &tips, || Ok(()))
                .await
                .is_err(),
            "{phase} {file}"
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(restarted.tip().await.unwrap().as_ref(), Some(&local.commit));
        assert!(f.db.join("mesh-applying").exists());
    }
}

#[tokio::test]
async fn resume_checks_the_whole_batch_before_touching_a_displaced_file() {
    let f = Fixture::new().await;
    let (a, tips, journal) = stop_after(&f, "0-displaced").await;
    fs::write(f.work.join("second"), "competing edit").unwrap();
    let restarted = History::new(&f.db);
    assert!(
        restarted
            .recover_sync(&f.root, &f.policy, &tips, || Ok(()))
            .await
            .is_err()
    );
    assert_eq!(fs::read(f.work.join("second")).unwrap(), b"competing edit");
    assert_eq!(fs::read(journal.join("files/0")).unwrap(), b"initial");
    assert_eq!(fs::read(journal.join("files/new-0")).unwrap(), b"peer");
    assert!(!f.work.join("note").exists());
    assert_eq!(restarted.tip().await.unwrap().as_ref(), Some(&a.commit));
}

#[tokio::test]
async fn resume_recognizes_the_rename_before_a_progress_marker() {
    let f = Fixture::new().await;
    let (_, tips, journal) = stop_after(&f, "0-displaced").await;
    // Simulate process death directly after renaming, before journaling.
    fs::remove_file(journal.join("0-displaced")).unwrap();
    let restarted = History::new(&f.db);
    restarted
        .recover_sync(&f.root, &f.policy, &tips, || Ok(()))
        .await
        .unwrap();
    assert_eq!(fs::read(f.work.join("note")).unwrap(), b"peer");
    assert_eq!(fs::read(journal.join("files/0")).unwrap(), b"initial");
    assert_eq!(restarted.tip().await.unwrap().as_ref(), Some(&tips[0]));
}

#[tokio::test]
async fn revoked_parent_pin_cannot_be_bypassed_by_moving_an_installed_file() {
    let f = Fixture::new().await;
    let local = f.start().await;
    fs::create_dir(f.other.join("sub")).unwrap();
    fs::write(f.other.join("sub/new"), "added").unwrap();
    let tips = f.incoming();
    let failed = reconcile(&f.history, &f.root, &f.policy, &local, &tips, None, || {
        if f.work.join("sub/new").exists() {
            return Err(std::io::Error::other("simulated stop"));
        }
        Ok(())
    })
    .await;
    assert!(failed.is_err());
    fs::rename(f.work.join("sub"), f.db.join("editor-dir")).unwrap();
    fs::create_dir(f.work.join("sub")).unwrap();
    fs::rename(f.db.join("editor-dir/new"), f.work.join("sub/new")).unwrap();
    let restarted = History::new(&f.db);
    assert!(
        restarted
            .recover_sync(&f.root, &f.policy, &tips, || Ok(()))
            .await
            .is_err()
    );
    assert_eq!(fs::read(f.work.join("sub/new")).unwrap(), b"added");
    assert_eq!(restarted.tip().await.unwrap().as_ref(), Some(&local.commit));
}

#[tokio::test]
async fn replacing_a_held_inode_during_installation_blocks_advance_and_recovery() {
    let mut f = Fixture::new().await;
    f.start().await;
    f.policy.byte_limit = 10;
    fs::write(f.work.join("note"), "too many words").unwrap();
    let local = f.save().await;
    fs::write(f.other.join("outside"), "peer").unwrap();
    let tips = f.incoming();
    let outcome = reconcile(&f.history, &f.root, &f.policy, &local, &tips, None, || {
        if f.work.join("outside").exists() && !f.db.join("old-note").exists() {
            fs::rename(f.work.join("note"), f.db.join("old-note"))?;
            fs::write(f.work.join("note"), "too many words")?;
        }
        Ok(())
    })
    .await;
    assert!(outcome.is_err());
    assert!(f.db.join("old-note").exists());
    let restarted = History::new(&f.db);
    assert_eq!(restarted.tip().await.unwrap().as_ref(), Some(&local.commit));
    assert!(
        restarted
            .recover_sync(&f.root, &f.policy, &tips, || Ok(()))
            .await
            .is_err()
    );
    assert_eq!(restarted.tip().await.unwrap().as_ref(), Some(&local.commit));
    assert_eq!(fs::read(f.work.join("note")).unwrap(), b"too many words");
}

#[tokio::test]
async fn remote_nested_rule_removal_keeps_private_matches_through_restart_and_push() {
    let mut f = Fixture::new().await;
    fs::create_dir(f.work.join("nested")).unwrap();
    fs::write(f.work.join("nested/.gitignore"), "*.private\n").unwrap();
    fs::write(f.work.join("nested/a.private"), "private").unwrap();
    let local = f.start().await;
    fs::remove_file(f.other.join("nested/.gitignore")).unwrap();
    let tips = f.incoming();
    let Outcome::Review(review) = f.run(&local, &tips, None).await.unwrap() else {
        panic!()
    };
    assert_eq!(review.kind, ReviewKind::Deletion);
    let approve = Approval {
        id: review.id,
        resolutions: vec![],
    };
    let Outcome::Ready(done) = f.run(&local, &tips, Some(&approve)).await.unwrap() else {
        panic!()
    };
    assert_eq!(done.commit, tips[0]);
    assert!(!f.work.join("nested/.gitignore").exists());
    assert_eq!(
        fs::read(f.work.join("nested/a.private")).unwrap(),
        b"private"
    );
    let restarted = History::new(&f.db);
    fs::write(f.work.join("nested/new.private"), "still private").unwrap();
    fs::write(f.work.join("nested/public"), "visible").unwrap();
    let inv = scan(&f.root, &f.policy).unwrap();
    assert!(restarted.retain_exclusions(&inv, &mut f.policy).unwrap());
    let checked = scan(&f.root, &f.policy).unwrap();
    let saved = restarted.capture(&f.root, &checked).await.unwrap();
    restarted
        .validate_input(&saved.commit, &checked, &f.policy)
        .await
        .unwrap();
    let remote = f.db.parent().unwrap().join("remote.git");
    git(&f.db, &["init", "--bare", remote.to_str().unwrap()]);
    git(
        &f.db,
        &[
            "push",
            remote.to_str().unwrap(),
            &format!("{}:refs/heads/main", saved.commit),
        ],
    );
    assert_eq!(
        git(
            &remote,
            &["ls-tree", "-r", "--name-only", "refs/heads/main"]
        ),
        "nested/public\nnote"
    );
}

#[tokio::test]
async fn remote_ignore_of_a_tracked_or_historical_name_fails_before_installation() {
    for deleted in [false, true] {
        let f = Fixture::new().await;
        let local = f.start().await;
        let local = if deleted {
            fs::remove_file(f.work.join("note")).unwrap();
            let latest = f.save().await;
            git(&f.other, &["fetch", f.db.to_str().unwrap(), &latest.commit]);
            git(&f.other, &["checkout", "--detach", &latest.commit]);
            latest
        } else {
            local
        };
        fs::write(f.other.join(".gitignore"), "note\n").unwrap();
        let tips = f.incoming();
        assert!(f.run(&local, &tips, None).await.is_err());
        assert!(!f.work.join(".gitignore").exists());
        assert!(!f.db.join("mesh-applying").exists());
        assert_eq!(f.history.tip().await.unwrap(), Some(local.commit));
        assert_eq!(f.work.join("note").exists(), !deleted);
    }
}

#[tokio::test]
async fn recovery_finishes_only_the_pinned_edit_after_a_verified_fast_forward() {
    let f = Fixture::new().await;
    let local = f.start().await;
    fs::write(f.other.join("note"), "first").unwrap();
    let tips = f.incoming();
    let interrupted = reconcile(&f.history, &f.root, &f.policy, &local, &tips, None, || {
        if fs::read(f.work.join("note")).ok().as_deref() == Some(b"first") {
            return Err(std::io::Error::other("stop"));
        }
        Ok(())
    })
    .await;
    assert!(interrupted.is_err());
    fs::write(f.other.join("note"), "later").unwrap();
    let next = f.incoming();
    let restarted = History::new(&f.db);
    assert!(
        restarted
            .recover_sync(
                &f.root,
                &f.policy,
                std::slice::from_ref(&local.commit),
                || Ok(())
            )
            .await
            .is_err()
    );
    restarted
        .recover_sync(&f.root, &f.policy, &next, || Ok(()))
        .await
        .unwrap();
    assert_eq!(restarted.tip().await.unwrap(), Some(tips[0].clone()));
    assert_eq!(fs::read(f.work.join("note")).unwrap(), b"first");
    let captured = f.save().await;
    assert!(matches!(
        f.run(&captured, &next, None).await.unwrap(),
        Outcome::Ready(_)
    ));
    assert_eq!(fs::read(f.work.join("note")).unwrap(), b"later");
}

#[tokio::test]
async fn incoming_ignore_cannot_change_a_held_exception_during_installation() {
    let mut f = Fixture::new().await;
    f.policy.byte_limit = 10;
    fs::write(f.work.join("huge"), "too many words").unwrap();
    let local = f.start().await;
    fs::write(f.other.join(".gitignore"), "huge\n").unwrap();
    let tips = f.incoming();
    assert!(f.run(&local, &tips, None).await.is_err());
    assert!(!f.work.join(".gitignore").exists());
    assert!(!f.db.join("mesh-applying").exists());
}

#[tokio::test]
async fn approved_partial_install_does_not_consume_later_deletions() {
    let f = Fixture::new().await;
    let (_, tips, journal) = stop_after(&f, "1-displaced").await;
    fs::remove_file(f.other.join("third")).unwrap();
    let next = f.incoming();
    let restarted = History::new(&f.db);
    restarted
        .recover_sync(&f.root, &f.policy, &next, || Ok(()))
        .await
        .unwrap();
    assert_eq!(restarted.tip().await.unwrap(), Some(tips[0].clone()));
    assert_eq!(fs::read(journal.join("files/1")).unwrap(), b"old second");
    assert_eq!(fs::read(f.work.join("third")).unwrap(), b"added");
    let captured = f.save().await;
    assert!(
        matches!(f.run(&captured,&next,None).await.unwrap(), Outcome::Review(review) if review.kind==ReviewKind::Deletion)
    );
    assert_eq!(fs::read(f.work.join("third")).unwrap(), b"added");
}

#[tokio::test]
async fn recovery_keeps_newly_populated_copy_out_of_the_pinned_installation() {
    let mut f = Fixture::new().await;
    let local = f.start().await;
    fs::write(f.other.join("note"), "primary").unwrap();
    let primary = f.incoming().remove(0);
    f.history = f
        .history
        .with_observations(vec![
            ("primary".into(), Some(primary.clone())),
            ("copy".into(), None),
        ])
        .unwrap();
    let interrupted = reconcile(
        &f.history,
        &f.root,
        &f.policy,
        &local,
        std::slice::from_ref(&primary),
        None,
        || {
            if let Ok(name) = fs::read_to_string(f.db.join("mesh-applying"))
                && f.db.join(name).join("0-displaced").is_file()
            {
                return Err(std::io::Error::other("simulated stop"));
            }
            Ok(())
        },
    )
    .await;
    assert!(interrupted.is_err());
    assert!(f.db.join("mesh-applying").is_file());

    fs::remove_file(f.other.join("note")).unwrap();
    let copy = f.incoming().remove(0);
    let unrelated = git(&f.db, &["commit-tree", &local.tree, "-m", "unrelated"]);
    let latest = vec![primary.clone(), copy.clone()];
    let restart = History::new(&f.db);
    let first = ("primary".to_owned(), Some(primary.clone()));
    let second = ("copy".to_owned(), Some(copy.clone()));
    for rows in [
        vec![("copy".into(), None), first.clone()],
        vec![second.clone(), first.clone()],
        vec![first.clone()],
        vec![("primary".into(), None), second.clone()],
        vec![
            ("primary".into(), Some(local.commit.clone())),
            second.clone(),
        ],
        vec![first.clone(), ("copy".into(), Some(unrelated))],
    ] {
        let tips = rows
            .iter()
            .filter_map(|(_, t)| t.clone())
            .collect::<Vec<_>>();
        let bound = restart.with_observations(rows).unwrap();
        assert!(
            bound
                .recover_sync(&f.root, &f.policy, &tips, || Ok(()))
                .await
                .is_err()
        );
        assert!(f.db.join("mesh-applying").is_file());
        assert_eq!(restart.tip().await.unwrap().as_ref(), Some(&local.commit));
    }
    f.history = restart.with_observations(vec![first, second]).unwrap();
    f.history
        .recover_sync(&f.root, &f.policy, &latest, || Ok(()))
        .await
        .unwrap();
    assert!(!f.db.join("mesh-applying").exists());
    assert_eq!(f.history.tip().await.unwrap(), Some(primary));
    assert_eq!(fs::read(f.work.join("note")).unwrap(), b"primary");
    let captured = f.save().await;
    assert!(matches!(
        f.run(&captured, &latest, None).await.unwrap(),
        Outcome::Review(review) if review.kind == ReviewKind::Deletion
    ));
    assert_eq!(fs::read(f.work.join("note")).unwrap(), b"primary");
}

#[tokio::test]
async fn recovery_checks_the_observed_descendant_of_a_retained_parent() {
    let mut f = Fixture::new().await;
    let local = f.start().await;
    fs::write(f.other.join("note"), "retained").unwrap();
    let retained = f.incoming();
    fs::write(f.other.join("note"), "queued").unwrap();
    let queued = f.incoming();
    let bound = |tip: &str| {
        History::new(&f.db)
            .with_observations(vec![("primary".into(), Some(tip.into()))])
            .unwrap()
    };
    f.history = bound(&queued[0]);
    let interrupted = reconcile(
        &f.history,
        &f.root,
        &f.policy,
        &local,
        &retained,
        None,
        || {
            if fs::read(f.work.join("note")).ok().as_deref() == Some(b"retained") {
                return Err(std::io::Error::other("simulated stop"));
            }
            Ok(())
        },
    )
    .await;
    assert!(interrupted.is_err());
    assert!(f.db.join("mesh-applying").is_file());
    assert!(
        bound(&retained[0])
            .recover_sync(&f.root, &f.policy, &retained, || Ok(()))
            .await
            .is_err()
    );
    bound(&queued[0])
        .recover_sync(&f.root, &f.policy, &queued, || Ok(()))
        .await
        .unwrap();
    assert_eq!(f.history.tip().await.unwrap(), Some(retained[0].clone()));
    assert_eq!(fs::read(f.work.join("note")).unwrap(), b"retained");
}

#[tokio::test]
async fn bootstrap_interruptions_recheck_the_unborn_branch_before_and_after_commit() {
    for after_commit in [false, true] {
        let f = Fixture::new().await;
        fs::write(f.work.join(".gitignore"), "private\n").unwrap();
        fs::write(f.work.join("private"), "ignored").unwrap();
        fs::write(f.work.join("local"), "mine").unwrap();
        fs::write(f.other.join("outside"), "peer").unwrap();
        let tips = f.incoming();
        let primary = ("primary".to_owned(), None);
        let copy = ("copy".to_owned(), Some(tips[0].clone()));
        let bound = |rows| History::new(&f.db).with_observations(rows).unwrap();
        let h = bound(vec![primary.clone(), copy.clone()]);
        let inv = scan(&f.root, &f.policy).unwrap();
        let pending = h.pending(&f.root, &inv).await.unwrap();
        let marker = f.db.join("mesh-bootstrap");
        let result = || {
            git(
                &f.db,
                &[
                    "for-each-ref",
                    "--format=%(objectname)",
                    "refs/mesh/results",
                ],
            )
        };
        let stopped = bootstrap(&h, &f.root, &f.policy, &pending, &tips, || {
            if marker.exists() && result().is_empty() != after_commit {
                return Err(std::io::Error::other("simulated stop"));
            }
            Ok(())
        })
        .await;
        assert!(stopped.is_err());
        assert!(marker.is_file());
        assert!(!f.db.join("mesh-applying").exists());
        assert!(!f.db.join("index").exists());
        assert!(!f.work.join("outside").exists());
        let pinned = result();
        assert_eq!(!pinned.is_empty(), after_commit);
        let restart = bound(vec![primary.clone(), copy.clone()]);
        // The prefetch snapshot remains available without authorizing a new root.
        let retry = restart.pending(&f.root, &inv).await.unwrap();
        assert_eq!(retry.tree, pending.tree);
        assert!(f.history.capture(&f.root, &inv).await.is_err());
        assert!(
            bound(vec![copy, primary])
                .recover_sync(&f.root, &f.policy, &tips, || Ok(()))
                .await
                .is_err()
        );
        assert!(
            bound(vec![("primary".into(), None), ("copy".into(), None)])
                .recover_sync(&f.root, &f.policy, &[], || Ok(()))
                .await
                .is_err()
        );
        assert!(restart.tip().await.unwrap().is_none());
        assert!(marker.is_file());
        restart
            .recover_sync(&f.root, &f.policy, &tips, || Ok(()))
            .await
            .unwrap();
        let Outcome::Ready(done) =
            bootstrap(&restart, &f.root, &f.policy, &retry, &tips, || Ok(()))
                .await
                .unwrap()
        else {
            panic!()
        };
        if after_commit {
            assert_eq!(done.commit, pinned);
        }
        assert_eq!(git(&f.db, &["rev-parse", "HEAD^"]), tips[0]);
        assert_eq!(fs::read(f.work.join("local")).unwrap(), b"mine");
        assert_eq!(fs::read(f.work.join("outside")).unwrap(), b"peer");
        assert!(!marker.exists());
    }
}

#[tokio::test]
async fn bootstrap_recovery_rejects_index_and_equal_byte_working_tree_replacements() {
    let f = Fixture::new().await;
    fs::write(f.work.join("local"), "mine").unwrap();
    fs::write(f.other.join("outside"), "peer").unwrap();
    let tips = f.incoming();
    let pending = f
        .history
        .pending(&f.root, &scan(&f.root, &f.policy).unwrap())
        .await
        .unwrap();
    let marker = f.db.join("mesh-bootstrap");
    let stopped = bootstrap(&f.history, &f.root, &f.policy, &pending, &tips, || {
        if marker.is_file() {
            return Err(std::io::Error::other("simulated stop"));
        }
        Ok(())
    })
    .await;
    assert!(stopped.is_err());
    let restart = History::new(&f.db);
    git(&f.db, &["read-tree", &pending.tree]);
    assert!(
        restart
            .recover_sync(&f.root, &f.policy, &tips, || Ok(()))
            .await
            .is_err()
    );
    fs::rename(f.db.join("index"), f.db.join("editor-index")).unwrap();
    fs::rename(f.work.join("local"), f.db.join("editor-local")).unwrap();
    fs::write(f.work.join("local"), "mine").unwrap();
    assert!(
        restart
            .recover_sync(&f.root, &f.policy, &tips, || Ok(()))
            .await
            .is_err()
    );
    assert!(marker.is_file());
    assert!(restart.tip().await.unwrap().is_none());
    assert!(!f.work.join("outside").exists());
}

#[tokio::test]
async fn bootstrap_empty_bindings_are_journaled_and_cannot_replace_a_populated_base() {
    let f = Fixture::new().await;
    fs::write(f.work.join("local"), "mine").unwrap();
    fs::write(f.other.join("outside"), "peer").unwrap();
    let tips = f.incoming();
    let inventory = scan(&f.root, &f.policy).unwrap();
    let bound = |tip| {
        History::new(&f.db)
            .with_observations(vec![("primary".into(), tip)])
            .unwrap()
    };
    assert!(
        bound(Some(tips[0].clone()))
            .capture(&f.root, &inventory)
            .await
            .is_err()
    );
    // Simulate failure pinning the first result before index or ref publication.
    let blocker = f.db.join("refs/mesh/results");
    let pending = f.history.pending(&f.root, &inventory).await.unwrap();
    git(&f.db, &["update-ref", "refs/mesh/results", &pending.tree]);
    assert!(bound(None).capture(&f.root, &inventory).await.is_err());
    assert!(f.db.join("mesh-bootstrap").is_file());
    assert!(f.history.tip().await.unwrap().is_none());
    fs::rename(blocker, f.db.join("obstruction")).unwrap();
    let restarted = bound(None);
    restarted
        .recover_sync(&f.root, &f.policy, &[], || Ok(()))
        .await
        .unwrap();
    let saved = restarted.capture(&f.root, &inventory).await.unwrap();
    assert_eq!(
        git(&f.db, &["rev-list", "--parents", "-1", "HEAD"]),
        saved.commit
    );
    assert!(!f.db.join("mesh-bootstrap").exists());
}

fn index_stages(db: &Path) -> Vec<PathBuf> {
    fs::read_dir(db)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .as_encoded_bytes()
                .starts_with(b"index-")
        })
        .collect()
}

#[tokio::test]
async fn successful_publications_remove_only_their_own_index_stage() {
    let f = Fixture::new().await;
    let unrelated = f.db.join("index-unrelated");
    fs::create_dir(&unrelated).unwrap();
    fs::write(unrelated.join("previous"), "keep").unwrap();
    for edit in ["first", "second", "third"] {
        fs::write(f.work.join("note"), edit).unwrap();
        f.save().await;
        assert_eq!(git(&f.db, &["show", "HEAD:note"]), edit);
        assert_eq!(index_stages(&f.db), std::slice::from_ref(&unrelated));
        assert_eq!(fs::read(unrelated.join("previous")).unwrap(), b"keep");
    }
}

#[tokio::test]
async fn bootstrap_empty_rechecks_bindings_after_the_first_index_is_installed() {
    let f = Fixture::new().await;
    fs::write(f.work.join("local"), "mine").unwrap();
    fs::write(f.other.join("outside"), "peer").unwrap();
    let tips = f.incoming();
    // A packed prefix collision makes the first device ref update fail after
    // the index move, without obstructing the bootstrap or result journal.
    git(&f.db, &["update-ref", "refs/heads/mesh", &tips[0]]);
    git(&f.db, &["pack-refs", "--all"]);
    let inventory = scan(&f.root, &f.policy).unwrap();
    let bound = |id: &str| {
        History::new(&f.db)
            .with_observations(vec![(id.into(), None)])
            .unwrap()
    };
    assert!(bound("primary").capture(&f.root, &inventory).await.is_err());
    assert!(f.db.join("index").is_file());
    assert!(f.db.join("mesh-updating").is_file());
    assert_eq!(index_stages(&f.db).len(), 1);
    fs::rename(f.db.join("packed-refs"), f.db.join("fixture-refs")).unwrap();
    assert!(
        bound("replacement")
            .recover_sync(&f.root, &f.policy, &[], || Ok(()))
            .await
            .is_err()
    );
    assert!(f.history.tip().await.unwrap().is_none());
    bound("primary")
        .recover_sync(&f.root, &f.policy, &[], || Ok(()))
        .await
        .unwrap();
    assert_eq!(git(&f.db, &["show", "HEAD:local"]), "mine");
    assert!(!f.db.join("mesh-updating").exists());
    assert!(index_stages(&f.db).is_empty());
    assert!(!f.db.join("mesh-bootstrap").exists());
}

#[tokio::test]
async fn bootstrap_held_collision_allows_correction_and_fresh_conflict_approval() {
    for first in [true, false] {
        let mut f = Fixture::new().await;
        f.policy.byte_limit = 10;
        fs::write(f.work.join("held"), b"oversized local bytes").unwrap();
        fs::write(f.work.join("new"), b"mine").unwrap();
        fs::write(f.other.join("outside"), b"remote").unwrap();
        if first {
            fs::write(f.other.join("held"), b"small").unwrap();
        }
        let mut tips = f.incoming();
        fs::write(f.other.join("held"), b"small").unwrap();
        fs::write(f.other.join("new"), b"peer").unwrap();
        tips.extend(f.incoming());
        let bound = || {
            History::new(&f.db)
                .with_observations(vec![
                    ("primary".into(), Some(tips[0].clone())),
                    ("copy".into(), Some(tips[1].clone())),
                ])
                .unwrap()
        };
        let h = bound();
        let pending = h
            .pending(&f.root, &scan(&f.root, &f.policy).unwrap())
            .await
            .unwrap();
        assert_eq!(pending.held.len(), 1);
        let err = bootstrap(&h, &f.root, &f.policy, &pending, &tips, || Ok(()))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("held file"));
        assert!(!f.db.join("mesh-bootstrap").exists());
        assert!(!f.db.join("index").exists());
        assert!(h.tip().await.unwrap().is_none());
        assert!(!f.work.join("outside").exists());
        assert_eq!(
            fs::read(f.work.join("held")).unwrap(),
            b"oversized local bytes"
        );

        fs::write(f.work.join("held"), b"small").unwrap();
        let restart = bound();
        restart
            .recover_sync(&f.root, &f.policy, &tips, || Ok(()))
            .await
            .unwrap();
        let fresh = restart
            .pending(&f.root, &scan(&f.root, &f.policy).unwrap())
            .await
            .unwrap();
        let Outcome::Review(review) =
            bootstrap(&restart, &f.root, &f.policy, &fresh, &tips, || Ok(()))
                .await
                .unwrap()
        else {
            panic!()
        };
        assert_eq!(review.kind, ReviewKind::Conflict);
        assert_eq!(review.paths, [b"new".to_vec()]);
        assert_eq!(fs::read(f.work.join("new")).unwrap(), b"mine");
        let answer = Approval {
            id: review.id,
            resolutions: vec![Resolution {
                path: b"new".to_vec(),
                contents: Some(b"reviewed".to_vec()),
                blob: None,
                executable: false,
            }],
        };
        let outcome = meshed_core::sync::bootstrap_many(
            &restart,
            &f.root,
            &f.policy,
            &fresh,
            &tips,
            &[answer],
            || Ok(()),
        )
        .await
        .unwrap();
        assert!(matches!(outcome, Outcome::Ready(_)));
        assert_eq!(fs::read(f.work.join("new")).unwrap(), b"reviewed");
        assert_eq!(fs::read(f.work.join("outside")).unwrap(), b"remote");
        assert_eq!(fs::read(f.work.join("held")).unwrap(), b"small");
        assert_eq!(git(&f.db, &["rev-parse", "HEAD^2"]), tips[1]);
    }
}

#[tokio::test]
async fn incoming_links_create_replace_and_delete_only_after_review() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new().await;
    let initial = f.start().await;
    let remote = f.other.join("pointer");
    let local = f.work.join("pointer");
    symlink("./note", &remote).unwrap();
    fs::write(f.other.join("sibling"), "replacement").unwrap();
    let tips = f.incoming();
    let Outcome::Ready(created) = f.run(&initial, &tips, None).await.unwrap() else {
        panic!()
    };
    assert_eq!(fs::read_link(&local).unwrap().as_os_str(), "./note");
    assert_eq!(fs::read(f.work.join("sibling")).unwrap(), b"replacement");
    assert_eq!(f.save().await.commit, tips[0]);

    fs::remove_file(&remote).unwrap();
    symlink("sibling", &remote).unwrap();
    let tips = f.incoming();
    let Outcome::Ready(replaced) = f.run(&created, &tips, None).await.unwrap() else {
        panic!()
    };
    assert_eq!(fs::read_link(&local).unwrap().as_os_str(), "sibling");
    assert_eq!(fs::read(f.work.join("note")).unwrap(), b"initial");

    fs::remove_file(remote).unwrap();
    let tips = f.incoming();
    let Outcome::Review(review) = f.run(&replaced, &tips, None).await.unwrap() else {
        panic!()
    };
    assert_eq!(review.kind, ReviewKind::Deletion);
    assert_eq!(fs::read_link(&local).unwrap().as_os_str(), "sibling");
    let approval = Approval {
        id: review.id,
        resolutions: vec![],
    };
    let Outcome::Ready(deleted) = f.run(&replaced, &tips, Some(&approval)).await.unwrap() else {
        panic!()
    };
    assert_eq!(deleted.commit, tips[0]);
    assert!(fs::symlink_metadata(&local).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound));
    assert_eq!(fs::read(f.work.join("sibling")).unwrap(), b"replacement");
    assert!(fs::read_dir(&f.db).unwrap().flatten().any(|entry| {
        entry
            .file_name()
            .to_string_lossy()
            .starts_with("reconcile-")
            && fs::read_link(entry.path().join("files/0"))
                .is_ok_and(|target| target.as_os_str() == "sibling")
    }));
}

#[tokio::test]
async fn incoming_links_refuse_unsafe_targets_before_installing_siblings() {
    use std::os::unix::fs::symlink;
    for target in ["../outside", "./.git/config", "/outside"] {
        let f = Fixture::new().await;
        let initial = f.start().await;
        symlink(target, f.other.join("pointer")).unwrap();
        fs::write(f.other.join("note"), "changed").unwrap();
        let tips = f.incoming();
        assert!(f.run(&initial, &tips, None).await.is_err(), "{target}");
        assert!(fs::symlink_metadata(f.work.join("pointer")).is_err());
        assert_eq!(fs::read(f.work.join("note")).unwrap(), b"initial");
        assert_eq!(f.history.tip().await.unwrap(), Some(initial.commit));
    }
}

#[tokio::test]
async fn incoming_links_recovery_pins_the_link_inode_and_target_text() {
    use std::os::unix::fs::symlink;
    for compete in [false, true] {
        let f = Fixture::new().await;
        symlink("note", f.work.join("pointer")).unwrap();
        let initial = f.start().await;
        fs::remove_file(f.other.join("pointer")).unwrap();
        symlink("./note", f.other.join("pointer")).unwrap();
        let tips = f.incoming();
        let result = reconcile(
            &f.history,
            &f.root,
            &f.policy,
            &initial,
            &tips,
            None,
            || {
                if let Ok(name) = fs::read_to_string(f.db.join("mesh-applying"))
                    && f.db.join(name).join("0-displaced").is_file()
                {
                    return Err(std::io::Error::other("simulated stop"));
                }
                Ok(())
            },
        )
        .await;
        assert!(result.is_err());
        let journal =
            f.db.join(fs::read_to_string(f.db.join("mesh-applying")).unwrap());
        let saved = journal.join("files/0");
        assert_eq!(fs::read_link(&saved).unwrap().as_os_str(), "note");
        let staged = journal.join("files/new-0");
        if compete {
            fs::rename(&staged, f.db.join("retained")).unwrap();
            symlink("./note", &staged).unwrap();
        }
        let restarted = History::new(&f.db);
        let recovered = restarted
            .recover_sync(&f.root, &f.policy, &tips, || Ok(()))
            .await;
        if compete {
            assert!(recovered.is_err());
            assert!(fs::symlink_metadata(f.work.join("pointer")).is_err());
            assert_eq!(restarted.tip().await.unwrap(), Some(initial.commit));
        } else {
            recovered.unwrap();
            assert_eq!(
                fs::read_link(f.work.join("pointer")).unwrap().as_os_str(),
                "./note"
            );
            assert_eq!(restarted.tip().await.unwrap(), Some(tips[0].clone()));
        }
        assert_eq!(fs::read(f.work.join("note")).unwrap(), b"initial");
    }
}

#[tokio::test]
async fn incoming_links_never_replace_a_competing_entry_at_installation() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new().await;
    let initial = f.start().await;
    let outside = f.work.parent().unwrap().join("outside");
    fs::write(&outside, "untouched").unwrap();
    let pointer = f.work.join("pointer");
    symlink("note", f.other.join("pointer")).unwrap();
    let tips = f.incoming();
    let result = reconcile(
        &f.history,
        &f.root,
        &f.policy,
        &initial,
        &tips,
        None,
        || {
            if let Ok(name) = fs::read_to_string(f.db.join("mesh-applying"))
                && f.db.join(name).join("0-prepared").is_file()
                && fs::symlink_metadata(&pointer).is_err()
            {
                symlink("../outside", &pointer)?;
            }
            Ok(())
        },
    )
    .await;
    assert!(result.is_err());
    assert_eq!(fs::read_link(pointer).unwrap().as_os_str(), "../outside");
    assert_eq!(fs::read(outside).unwrap(), b"untouched");
    assert_eq!(f.history.tip().await.unwrap(), Some(initial.commit));
}

async fn transition(f: &Fixture, to_directory: bool) -> (Save, Vec<String>, Approval) {
    let source = f.work.join("notes");
    let peer = f.other.join("notes");
    let directory = |path: &Path| {
        fs::create_dir_all(path.join("sub")).unwrap();
        fs::write(path.join("draft"), "draft").unwrap();
        fs::write(path.join("sub/nested"), "nested").unwrap();
    };
    if to_directory {
        fs::write(&source, "before").unwrap();
    } else {
        directory(&source);
    }
    let local = f.start().await;
    if to_directory {
        fs::remove_file(&peer).unwrap();
        directory(&peer);
    } else {
        fs::remove_dir_all(&peer).unwrap();
        fs::write(&peer, "replacement").unwrap();
    }
    // Sorts between the transition root and its children in a flat diff.
    fs::write(f.other.join("notes.md"), "sibling").unwrap();
    let tips = f.incoming();
    let Outcome::Review(review) = f.run(&local, &tips, None).await.unwrap() else {
        panic!()
    };
    assert_eq!(review.kind, ReviewKind::Deletion);
    assert_eq!(source.is_file(), to_directory);
    (
        local,
        tips,
        Approval {
            id: review.id,
            resolutions: vec![],
        },
    )
}

#[tokio::test]
async fn approved_file_directory_transitions_preserve_displaced_contents() {
    for to_directory in [true, false] {
        let f = Fixture::new().await;
        let (local, tips, approval) = transition(&f, to_directory).await;
        let Outcome::Ready(result) = f.run(&local, &tips, Some(&approval)).await.unwrap() else {
            panic!()
        };
        assert_eq!(result.commit, tips[0]);
        assert_eq!(f.save().await.commit, tips[0]);
        let old = fs::read_dir(&f.db)
            .unwrap()
            .flatten()
            .find(|e| e.file_name().to_string_lossy().starts_with("reconcile-"))
            .unwrap()
            .path()
            .join("files/0");
        let live = f.work.join("notes");
        assert_eq!(fs::read(f.work.join("notes.md")).unwrap(), b"sibling");
        let (dir, file) = if to_directory {
            (&live, &old)
        } else {
            (&old, &live)
        };
        assert_eq!(fs::read(dir.join("draft")).unwrap(), b"draft");
        assert_eq!(fs::read(dir.join("sub/nested")).unwrap(), b"nested");
        assert_eq!(
            fs::read_to_string(file).unwrap(),
            if to_directory {
                "before"
            } else {
                "replacement"
            }
        );
    }
}

#[tokio::test]
async fn file_directory_transitions_recover_only_approved_subtrees() {
    for to_directory in [true, false] {
        for compete in [false, true] {
            let f = Fixture::new().await;
            let (local, tips, approval) = transition(&f, to_directory).await;
            let stopped = reconcile(
                &f.history,
                &f.root,
                &f.policy,
                &local,
                &tips,
                Some(&approval),
                || {
                    if let Ok(name) = fs::read_to_string(f.db.join("mesh-applying"))
                        && f.db.join(name).join("0-displaced").is_file()
                    {
                        return Err(std::io::Error::other("simulated stop"));
                    }
                    Ok(())
                },
            )
            .await;
            assert!(stopped.is_err());
            let operation =
                f.db.join(fs::read_to_string(f.db.join("mesh-applying")).unwrap());
            assert!(operation.join("0-displaced").is_file());
            let dir = operation.join(if to_directory {
                "files/new-0"
            } else {
                "files/0"
            });
            if compete {
                fs::rename(dir.join("draft"), f.db.join("editor-copy")).unwrap();
                fs::write(dir.join("draft"), "draft").unwrap();
            }
            let restarted = History::new(&f.db);
            let result = restarted
                .recover_sync(&f.root, &f.policy, &tips, || Ok(()))
                .await;
            if compete {
                assert!(result.is_err());
                assert_eq!(restarted.tip().await.unwrap(), Some(local.commit));
                assert!(!f.work.join("notes").exists());
                assert_eq!(fs::read(dir.join("draft")).unwrap(), b"draft");
            } else {
                result.unwrap();
                assert_eq!(restarted.tip().await.unwrap(), Some(tips[0].clone()));
                assert_eq!(f.work.join("notes").is_dir(), to_directory);
                assert_eq!(f.save().await.commit, tips[0]);
            }
        }
    }
}

#[tokio::test]
async fn file_directory_transitions_refuse_unreviewed_or_excluded_descendants() {
    for excluded in [true, false] {
        let mut f = Fixture::new().await;
        let (local, tips, _) = transition(&f, false).await;
        let private = f.work.join("notes/private");
        if excluded {
            f.policy.exclusions.push(b"notes/private".to_vec());
            fs::write(&private, "private").unwrap();
        } else {
            fs::create_dir(&private).unwrap();
        }
        let result = f.run(&local, &tips, None).await;
        if let Ok(Outcome::Review(review)) = result {
            let approve = Approval {
                id: review.id,
                resolutions: vec![],
            };
            assert!(f.run(&local, &tips, Some(&approve)).await.is_err());
        } else {
            assert!(result.is_err());
        }
        assert!(private.exists());
        assert_eq!(fs::read(f.work.join("notes/draft")).unwrap(), b"draft");
        assert_eq!(f.history.tip().await.unwrap(), Some(local.commit));
    }
}

#[tokio::test]
async fn file_directory_transitions_leave_a_late_private_child_in_place() {
    let mut f = Fixture::new().await;
    f.policy.exclusions.push(b"notes/private".to_vec());
    let (local, tips, approval) = transition(&f, false).await;
    let private = f.work.join("notes/private");
    let result = reconcile(
        &f.history,
        &f.root,
        &f.policy,
        &local,
        &tips,
        Some(&approval),
        || {
            if let Ok(name) = fs::read_to_string(f.db.join("mesh-applying"))
                && f.db.join(name).join("0-prepared").is_file()
                && f.work.join("notes").is_dir()
            {
                fs::write(&private, "private")?;
            }
            Ok(())
        },
    )
    .await;
    assert!(result.is_err());
    assert_eq!(fs::read(private).unwrap(), b"private");
    assert_eq!(fs::read(f.work.join("notes/draft")).unwrap(), b"draft");
    assert_eq!(f.history.tip().await.unwrap(), Some(local.commit));
}

#[tokio::test]
async fn deletion_review_includes_replacement_files_and_binds_their_contents() {
    for directory in [false, true] {
        let f = Fixture::new().await;
        let old = f.work.join("item");
        if directory {
            fs::create_dir_all(old.join("nested")).unwrap();
            fs::write(old.join("first"), "old").unwrap();
            fs::write(old.join("nested/child"), "old").unwrap();
        } else {
            fs::write(&old, "old").unwrap();
        }
        let local = f.start().await;
        let item = f.other.join("item");
        let replacement = if directory {
            fs::remove_dir_all(&item).unwrap();
            item
        } else {
            fs::remove_file(&item).unwrap();
            fs::create_dir_all(item.join("nested")).unwrap();
            fs::write(item.join("first"), "new").unwrap();
            item.join("nested/child")
        };
        fs::write(&replacement, "replacement").unwrap();
        fs::write(f.other.join("item-other"), "unrelated").unwrap();
        let tips = f.incoming();
        let Outcome::Review(review) = f.run(&local, &tips, None).await.unwrap() else {
            panic!()
        };
        assert_eq!(review.kind, ReviewKind::Deletion);
        assert_eq!(
            review.paths,
            [
                b"item".to_vec(),
                b"item/first".to_vec(),
                b"item/nested/child".to_vec()
            ]
        );
        let path = replacement
            .strip_prefix(&f.other)
            .unwrap()
            .as_os_str()
            .as_encoded_bytes();
        assert_eq!(
            f.history
                .review_range(&review.incoming, path, 0)
                .await
                .unwrap()
                .unwrap()
                .0,
            b"replacement"
        );
        let approval = Approval {
            id: review.id,
            resolutions: vec![],
        };
        fs::write(&replacement, "edited").unwrap();
        let changed = f.incoming();
        let Outcome::Review(fresh) = f.run(&local, &changed, Some(&approval)).await.unwrap() else {
            panic!()
        };
        assert_ne!(fresh.id, approval.id);
        assert_eq!(f.history.tip().await.unwrap(), Some(local.commit));
    }
}

#[tokio::test]
async fn held_path_intersections_distinguish_large_disjoint_sets_and_component_boundaries() {
    use meshed_core::backup::history::Held;
    let f = Fixture::new().await;
    let mut local = f.start().await;
    let held = |path| Held {
        path,
        reason: "oversized".into(),
    };
    let mut entries = Vec::new();
    fs::create_dir(f.other.join("notes")).unwrap();
    for i in 0..2048 {
        entries.push(held(format!("notes/{i:04}-held").into_bytes()));
        fs::write(f.other.join(format!("notes/{i:04}")), "incoming").unwrap();
    }
    let tips = f.incoming();
    local.held = entries.try_into().unwrap();
    let mut count = 0;
    f.history
        .visit_incoming(Some(&local.commit), &local, &tips[0], |_, _| {
            count += 1;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(count, 2048);
    for path in ["notes", "notes/0001", "notes/0001/held"] {
        local.held = vec![held(path.as_bytes().to_vec())].try_into().unwrap();
        let err = f
            .history
            .visit_incoming(Some(&local.commit), &local, &tips[0], |_, _| Ok(()))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("held file"));
    }
}
