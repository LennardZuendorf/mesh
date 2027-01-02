//! Exercise real Git worktrees and the folder writer on separate private
//! copies of the same starting graph. No checkout is registered with Mesh.
use super::*;
use meshed_core::{
    Config, OperationContext, OperationId, Repository,
    targets::{
        BlockReason, Delivery as Sent, DeliveryFailure, RepositoryIdentity, TargetOutcome,
        TargetSpec, TargetSyncConfig, TargetSyncReport, reconcile_targets,
    },
};

async fn publish(f: &Fixture, save: &Save) -> Vec<bool> {
    let (guard, permit) = f.sync_lease();
    let worker = f.worker();
    let inputs = worker
        .fetch_inputs(&guard, &permit, &RootId("notes".into()), &targets())
        .await
        .unwrap();
    let expected = targets().map(|name| {
        let tip = git(
            &f.path(&format!("{}.git", name.0)),
            &["for-each-ref", "--format=%(objectname)", DEVICE],
        );
        (name, (!tip.is_empty()).then_some(tip), false)
    });
    assert_eq!(inputs.observations(), expected);
    let receipts = worker
        .publish_inputs(&guard, &permit, inputs, save, &f.evidence().await)
        .await
        .unwrap();
    assert_eq!(receipts.len(), 2);
    receipts
        .into_iter()
        .zip(targets())
        .map(|((name, result), expected)| {
            assert_eq!(name, expected);
            if let Ok(receipt) = result {
                assert_eq!(receipt.commit, save.commit);
                assert_eq!(receipt.tree, save.tree);
                assert_eq!(receipt.target, name);
                assert_eq!(
                    git(&f.path(&format!("{}.git", name.0)), &["rev-parse", DEVICE]),
                    receipt.commit
                );
                true
            } else {
                false
            }
        })
        .collect()
}

fn checkout_source(f: &Fixture) -> meshed_core::source::Source {
    let path = f.path("checkout").canonicalize().unwrap();
    let reg = RegistryStore::new(f.owner.registry.clone()).load().unwrap();
    let mut source = reg.normalized_sources().unwrap().remove("notes").unwrap();
    source.storage = meshed_core::source::Storage::Existing {
        common_dir: Some(path.join(".git")),
    };
    source.root = path;
    for binding in &mut source.bindings {
        binding.url = f
            .path(&format!("checkout-{}.git", binding.id.0))
            .to_str()
            .unwrap()
            .to_owned();
    }
    source
}

async fn checkout(f: &Fixture) -> TargetSyncReport {
    let review = checkout_source(f);
    checkout_reviewed(f, &review, &targets()).await.unwrap()
}

async fn checkout_reviewed(
    f: &Fixture,
    review: &meshed_core::source::Source,
    requested: &[TargetId],
) -> Result<TargetSyncReport, &'static str> {
    let current = checkout_source(f);
    if !review.matches_review(&current, requested.iter().map(|id| id.0.as_str())) {
        return Err("checkout review changed");
    }
    let path = current.root;
    let state = f.path("checkout-state");
    let lease = acquire_lock(&state.join("runner.lock")).unwrap().unwrap();
    let repo = Repository {
        id: "notes".into(),
        path: path.clone(),
        branch: "mesh-device".into(),
        commit_message: "save".into(),
        groups: vec![],
        remotes: vec![],
    };
    let config = Config {
        repos: vec![repo.clone()],
        command_timeout_seconds: 15,
        ssh_auth_sock: None,
    };
    let admitted = RepositoryIdentity {
        common_dir: path.join(".git"),
        canonical_root: path,
    };
    let context = OperationContext {
        operation_id: OperationId("parity".into()),
        cancellation: Default::default(),
    };
    let targets = requested
        .iter()
        .map(|id| {
            let b = current.bindings.iter().find(|b| b.id.0 == id.0).unwrap();
            TargetSpec {
                id: id.0.clone(),
                url: b.url.clone(),
                target_ref: b.target_ref.clone(),
            }
        })
        .collect();
    reconcile_targets(TargetSyncConfig {
        lease: &lease,
        admitted: &admitted,
        config: &config,
        repository: &repo,
        state_dir: &state,
        log_dir: &state,
        dry_run: false,
        context: &context,
        emit: &mut |_| {},
        phase: &mut |_| {},
        targets,
    })
    .await
    .map_err(|_| "checkout reconciliation could not start")
}

fn verified(f: &Fixture, report: &TargetSyncReport) -> Vec<bool> {
    assert_eq!(report.targets.len(), 2);
    report
        .targets
        .iter()
        .zip(targets())
        .map(|(row, name)| {
            assert_eq!(row.id, name.0);
            if let Sent::Verified { sha } = &row.delivery {
                assert_eq!(
                    &git(
                        &f.path(&format!("checkout-{}.git", row.id)),
                        &["rev-parse", DEVICE]
                    ),
                    sha
                );
                assert_eq!(&git(&f.path("checkout"), &["rev-parse", "HEAD"]), sha);
                true
            } else {
                false
            }
        })
        .collect()
}

fn initialize_checkout(f: &Fixture) {
    let root = f.dir.path();
    for target in ["primary", "copy"] {
        git(
            root,
            &[
                "clone",
                "--bare",
                "--no-local",
                &format!("{target}.git"),
                &format!("checkout-{target}.git"),
            ],
        );
    }
    git(
        root,
        &[
            "clone",
            "--no-local",
            "-b",
            "mesh-device",
            "checkout-primary.git",
            "checkout",
        ],
    );
    fs::create_dir(f.path("checkout-state")).unwrap();
    let work = f.path("checkout");
    for (key, value) in [
        ("user.name", "Test"),
        ("user.email", "test@example.test"),
        ("commit.gpgsign", "false"),
        ("core.hooksPath", ".git/hooks"),
        ("gc.auto", "0"),
    ] {
        git(&work, &["config", key, value]);
    }
}

#[tokio::test]
async fn folder_and_checkout_keep_the_same_pending_copy_across_restart_and_retain_conflicts() {
    let f = Fixture::new().await;
    let initial = f.save("initial").await;
    assert_eq!(publish(&f, &initial).await, [true, true]);
    initialize_checkout(&f);
    let root = f.dir.path();
    let work = f.path("checkout");
    fs::write(f.path("copy.reject"), b"").unwrap();
    let hook = f.path("checkout-copy.git/hooks/pre-receive");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fake_gh::script(&hook, "#!/bin/sh\nexit 1\n");
    fs::write(work.join("note"), "update").unwrap();
    let update = f.save("update").await;
    let partial = checkout(&f).await;
    assert_eq!(partial.outcome, TargetOutcome::Partial, "{partial:?}");
    assert!(
        partial
            .targets
            .iter()
            .all(|row| row.fetched.as_ref() == Some(&initial.commit))
    );
    assert_eq!(git(&work, &["rev-parse", "HEAD^{tree}"]), update.tree);
    let first = publish(&f, &update).await;
    assert_eq!(first, [true, false]);
    assert_eq!(verified(&f, &partial), first);
    for name in ["copy.git", "checkout-copy.git"] {
        assert_eq!(git(&f.path(name), &["rev-parse", DEVICE]), initial.commit);
    }
    fs::remove_file(hook).unwrap();
    fs::remove_file(f.path("copy.reject")).unwrap();
    // Advance only the disposable retry deadline, preserving the failed
    // attempt, prior receipt and pending commit across the worker restart.
    {
        let _guard = acquire_lock(&f.owner.state.join("runner.lock"))
            .unwrap()
            .unwrap();
        let journal = f.owner.state.join("attempt-copy.json");
        let mut row: serde_json::Value =
            serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
        assert_eq!(row["last"]["commit"], initial.commit);
        assert_eq!(row["tip"], update.commit);
        assert!(row["retry_at"].is_number());
        row["retry_at"] = serde_json::json!(0);
        write_record(&journal, &row).unwrap();
    }
    let retry = checkout(&f).await;
    assert_eq!(retry.outcome, TargetOutcome::Published, "{retry:?}");
    let delivered = publish(&f, &update).await;
    assert_eq!(delivered, [true, true]);
    assert_eq!(verified(&f, &retry), delivered);
    assert_eq!(retry.targets[0].fetched, retry.head);
    assert_eq!(
        retry.targets[1].fetched.as_deref(),
        Some(initial.commit.as_str())
    );
    // Make competing edits to the same line in each independent graph.
    for prefix in ["", "checkout-"] {
        let peer = format!("{prefix}peer");
        git(
            root,
            &[
                "clone",
                "--no-local",
                "-b",
                "mesh-device",
                &format!("{prefix}primary.git"),
                &peer,
            ],
        );
        let dir = f.path(&peer);
        fs::write(dir.join("note"), "peer").unwrap();
        git(
            &dir,
            &[
                "-c",
                "user.name=Peer",
                "-c",
                "user.email=p@example.test",
                "commit",
                "-am",
                "peer",
            ],
        );
        git(&dir, &["push", "origin", "mesh-device"]);
    }
    fs::write(work.join("note"), "mine").unwrap();
    let local = f.save("mine").await;
    let conflict = checkout(&f).await;
    assert!(
        matches!(conflict.outcome, TargetOutcome::Blocked { .. }),
        "{conflict:?}"
    );
    assert_eq!(verified(&f, &conflict), [false, false]);
    assert_eq!(git(&work, &["show", ":2:note"]), "mine");
    assert_eq!(git(&work, &["show", ":3:note"]), "peer");
    let (guard, permit) = f.sync_lease();
    let inputs = f
        .worker()
        .fetch_inputs(&guard, &permit, &RootId("notes".into()), &targets())
        .await
        .unwrap();
    let reg = RegistryStore::new(f.owner.registry.clone()).load().unwrap();
    let policy = meshed_daemon::enrollment::policy(&reg, &reg.sources["notes"]).unwrap();
    let result = meshed_core::sync::reconcile(
        &f.h,
        &permit.root,
        &policy,
        &local,
        inputs.tips(),
        None,
        || permit.recheck(),
    )
    .await
    .unwrap();
    let meshed_core::sync::Outcome::Review(review) = result else {
        panic!("conflict must require a review")
    };
    assert_eq!(review.kind, meshed_core::sync::ReviewKind::Conflict);
    assert_eq!(review.local, local.commit);
    assert_eq!(
        review.incoming,
        git(&f.path("primary.git"), &["rev-parse", DEVICE])
    );
    assert_eq!(fs::read(f.path("notes/note")).unwrap(), b"mine");
    for prefix in ["", "checkout-"] {
        assert_eq!(
            git(
                &f.path(&format!("{prefix}primary.git")),
                &["show", "mesh-device:note"]
            ),
            "peer"
        );
        assert_eq!(
            git(
                &f.path(&format!("{prefix}copy.git")),
                &["show", "mesh-device:note"]
            ),
            "update"
        );
    }
}

#[tokio::test]
async fn a_failed_fetch_preserves_successful_observations_and_blocks_publication_in_both_layouts() {
    let f = Fixture::new().await;
    let initial = f.save("initial").await;
    assert_eq!(publish(&f, &initial).await, [true, true]);
    initialize_checkout(&f);
    let folder_tip = f.advance("primary", &initial);
    let checkout_tip = f.advance("checkout-primary", &initial);
    let local = f.save("pending").await;
    let work = f.path("checkout");
    fs::write(work.join("note"), b"pending").unwrap();
    fs::write(f.path("copy.offline"), b"").unwrap();
    fs::rename(
        f.path("checkout-copy.git"),
        f.path("checkout-copy.offline.git"),
    )
    .unwrap();

    let report = checkout(&f).await;
    assert_eq!(
        report.outcome,
        TargetOutcome::Blocked {
            reason: BlockReason::FetchFailed
        }
    );
    assert_eq!(
        report.targets[0].fetched.as_deref(),
        Some(checkout_tip.as_str())
    );
    assert!(report.targets[1].fetch_failed);
    assert_eq!(report.targets[1].fetched, None);
    assert!(
        report
            .targets
            .iter()
            .all(|row| !row.integrated && row.delivery == Sent::NotAttempted)
    );
    assert_eq!(git(&work, &["rev-parse", "HEAD"]), initial.commit);
    assert_eq!(fs::read(work.join("note")).unwrap(), b"pending");

    let (guard, permit) = f.sync_lease();
    let fetched = f
        .worker()
        .fetch_inputs(&guard, &permit, &RootId("notes".into()), &targets())
        .await;
    assert!(matches!(fetched, Err(BackupError::Unavailable)));
    let primary: serde_json::Value =
        serde_json::from_slice(&fs::read(f.owner.state.join("attempt-primary.json")).unwrap())
            .unwrap();
    let copy: serde_json::Value =
        serde_json::from_slice(&fs::read(f.owner.state.join("attempt-copy.json")).unwrap())
            .unwrap();
    assert_eq!(primary["observation"]["trusted"], folder_tip);
    assert_eq!(copy["observation"]["trusted"], initial.commit);
    assert_eq!(primary["last"]["commit"], initial.commit);
    assert_eq!(copy["last"]["commit"], initial.commit);
    assert_eq!(f.h.tip().await.unwrap(), Some(local.commit));
    assert_eq!(f.pushes(), 1);
    assert_eq!(
        git(&f.path("primary.git"), &["rev-parse", DEVICE]),
        folder_tip
    );
    assert_eq!(
        git(&f.path("checkout-primary.git"), &["rev-parse", DEVICE]),
        checkout_tip
    );
    for name in ["copy.git", "checkout-copy.offline.git"] {
        assert_eq!(git(&f.path(name), &["rev-parse", DEVICE]), initial.commit);
    }
}

#[tokio::test]
async fn stale_generation_and_changed_order_block_both_reviewed_layouts() {
    let f = Fixture::new().await;
    let initial = f.save("initial").await;
    assert_eq!(publish(&f, &initial).await, [true, true]);
    initialize_checkout(&f);
    let update = f.save("pending").await;
    let work = f.path("checkout");
    fs::write(work.join("note"), b"pending").unwrap();
    let order = targets();
    let reversed = [order[1].clone(), order[0].clone()];
    let review = checkout_source(&f);
    let notes = RootId("notes".into());
    let (guard, permit) = f.sync_lease();
    let worker = f.worker();
    assert!(matches!(
        worker
            .fetch_inputs(&guard, &permit, &notes, &reversed)
            .await,
        Err(BackupError::Invalid)
    ));
    assert!(checkout_reviewed(&f, &review, &reversed).await.is_err());
    let pending = worker
        .fetch_inputs(&guard, &permit, &notes, &order)
        .await
        .unwrap();
    assert_eq!(
        pending.tips(),
        &[initial.commit.clone(), initial.commit.clone()]
    );
    let evidence = f.evidence().await;

    let store = RegistryStore::new(f.owner.registry.clone());
    let before = store.load().unwrap();
    let mut next = before.clone();
    let profile = next.profiles.get_mut("archive").unwrap();
    let Transport::Isolated { grant } = &mut profile.transport else {
        unreachable!()
    };
    grant.generation += 1;
    next.revision += 1;
    store.commit_backups(&before, &next).unwrap();
    f.owner
        .publish(&guard, next.revision, next.source_claims())
        .unwrap();

    // Refresh ownership so the stale publication is rejected for its old
    // destination generation, independently of the invalidated source lease.
    drop(permit);
    let permit =
        common::admit_after_release(&f.owner, &guard, &next.sources["notes"].claim()).unwrap();
    assert!(matches!(
        worker
            .publish_inputs(&guard, &permit, pending, &update, &evidence)
            .await,
        Err(BackupError::Stale)
    ));
    assert!(checkout_reviewed(&f, &review, &order).await.is_err());
    assert_eq!(f.h.tip().await.unwrap(), Some(update.commit));
    assert_eq!(f.pushes(), 1);
    assert_eq!(git(&work, &["rev-parse", "HEAD"]), initial.commit);
    assert_eq!(fs::read(work.join("note")).unwrap(), b"pending");
    for prefix in ["", "checkout-"] {
        for id in &order {
            let remote = f.path(&format!("{prefix}{}.git", id.0));
            assert_eq!(git(&remote, &["rev-parse", DEVICE]), initial.commit);
        }
    }
}

#[tokio::test]
async fn wrong_readback_retains_the_last_verified_copy_in_both_layouts() {
    let f = Fixture::new().await;
    let initial = f.save("initial").await;
    assert_eq!(publish(&f, &initial).await, [true, true]);
    initialize_checkout(&f);
    let wrong = f.advance("copy", &initial);
    let checkout_wrong = f.advance("checkout-copy", &initial);
    for (name, unexpected) in [("copy.git", &wrong), ("checkout-copy.git", &checkout_wrong)] {
        let path = f.path(name);
        git(&path, &["update-ref", DEVICE, &initial.commit, unexpected]);
        let hook = path.join("hooks/post-receive");
        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        fake_gh::script(
            &hook,
            &format!(
                "#!/bin/sh\nread old new ref\nexec /usr/bin/git update-ref \"$ref\" '{unexpected}' \"$new\"\n"
            ),
        );
    }
    let update = f.save("update").await;
    let work = f.path("checkout");
    fs::write(work.join("note"), b"update").unwrap();
    let report = checkout(&f).await;
    assert_eq!(report.outcome, TargetOutcome::Partial);
    assert_eq!(verified(&f, &report), [true, false]);
    assert_eq!(
        report.targets[1].delivery,
        Sent::Failed {
            reason: DeliveryFailure::VerificationFailed
        }
    );
    assert!(
        report
            .targets
            .iter()
            .all(|row| row.fetched.as_ref() == Some(&initial.commit))
    );

    let (guard, permit) = f.sync_lease();
    let worker = f.worker();
    let inputs = worker
        .fetch_inputs(&guard, &permit, &RootId("notes".into()), &targets())
        .await
        .unwrap();
    assert_eq!(
        inputs.tips(),
        &[initial.commit.clone(), initial.commit.clone()]
    );
    assert!(matches!(
        worker
            .publish_inputs(&guard, &permit, inputs, &update, &f.evidence().await)
            .await,
        Err(BackupError::Conflict)
    ));
    for (name, saved, trusted) in [
        ("primary", &update.commit, &update.commit),
        ("copy", &initial.commit, &initial.commit),
    ] {
        let row: serde_json::Value = serde_json::from_slice(
            &fs::read(f.owner.state.join(format!("attempt-{name}.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(row["last"]["commit"], *saved);
        assert_eq!(row["observation"]["trusted"], *trusted);
    }
    assert_eq!(git(&work, &["rev-parse", "HEAD^{tree}"]), update.tree);
    assert_eq!(git(&f.path("copy.git"), &["rev-parse", DEVICE]), wrong);
    assert_eq!(
        git(&f.path("checkout-copy.git"), &["rev-parse", DEVICE]),
        checkout_wrong
    );
}

#[tokio::test]
async fn rotation_probes_every_existing_branch_without_displacing_the_active_generation() {
    use meshed_daemon::{
        enrollment::Enrollment,
        ipc::{ActorContext, ClientGrants},
    };
    let f = Fixture::new().await;
    let first = f.save("first").await;
    assert_eq!(publish(&f, &first).await, [true, true]);
    let owner = Enrollment::new(f.owner.clone(), f.provider());
    let before = owner.registry().unwrap();
    let mut profile = before.profiles["archive"].clone();
    let Transport::Isolated { grant } = &mut profile.transport else {
        unreachable!()
    };
    grant.generation = 2;
    let keys = f.owner.state.join("identities/archive");
    fs::create_dir(keys.join("2")).unwrap();
    fs::set_permissions(keys.join("2"), fs::Permissions::from_mode(0o700)).unwrap();
    for file in ["ssh.key", "known_hosts"] {
        fs::copy(keys.join("1").join(file), keys.join("2").join(file)).unwrap();
    }
    let ctx = ActorContext {
        client_id: ClientId("client".into()),
        grants: ClientGrants::NativeAdmin,
    };
    let change = Change::Profile(Box::new(profile));
    for name in ["primary", "copy"] {
        let denied = f.path(&format!("{name}.revoked"));
        fs::write(&denied, b"").unwrap();
        assert!(owner.preview(&ctx, change.clone()).await.is_err());
        assert_eq!(owner.registry().unwrap(), before);
        fs::remove_file(denied).unwrap();
    }
    let preview = owner.preview(&ctx, change).await.unwrap();
    assert!(preview.history);
    assert_eq!(preview.bindings.len(), 2);
    assert_eq!(owner.registry().unwrap(), before);
}
