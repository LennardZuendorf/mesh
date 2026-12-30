use super::{
    fixture::{Fixture, git},
    *,
};
use crate::{
    activation::{Activation, Publication},
    delivery::{Delivery, read_attempt},
};
use meshed_protocol::backup::{Change, Confirmation, Role, SyncStatus};
use std::fs;

async fn enroll(f: &Fixture) -> RootId {
    enroll_with(f, vec![f.destination("a", Role::Primary)]).await
}

async fn enroll_with(
    f: &Fixture,
    destinations: Vec<meshed_protocol::backup::Destination>,
) -> RootId {
    let a = Activation::new(f.service.owner.clone(), f.service.provider.clone());
    let preview = a
        .enrollment
        .preview(
            &f.ctx,
            Change::Synchronize {
                path: f.path("a/Notes").display().to_string(),
                label: "Notes".into(),
                exclusions: vec![],
                destinations,
            },
        )
        .await
        .unwrap();
    let confirmation = Confirmation {
        category: Some(meshed_protocol::backup::ConfirmationCategory::Folder),
        preview_id: preview.preview_id,
        expected_revision: preview.revision,
        access: true,
        history: true,
    };
    let review = a.enrollment.confirm(&f.ctx, &confirmation).await.unwrap();
    let plan = Publication::from_review(&review, confirmation).unwrap();
    let tx = a.admit(&plan, false).await.unwrap();
    a.publish(&plan, &tx).await.unwrap();
    preview.sources[0].source_id.clone()
}

fn queue(f: &Fixture) -> CaptureQueue {
    let delivery = Delivery::new(
        f.service.owner.clone(),
        f.service.provider.clone(),
        Default::default(),
    );
    CaptureQueue::with_delivery(f.service.owner.clone(), Arc::new(delivery))
}

#[tokio::test]
async fn empty_capture_has_no_commit_tip() {
    let f = Fixture::new();
    let id = enroll(&f).await;
    let q = queue(&f);
    q.run_one(&id).await.unwrap();
    assert_eq!(q.status(&id).tip, None);
    assert!(q.status(&id).completed_empty);
    fs::write(f.path("a/Notes/large"), [0; 1025]).unwrap();
    q.run_one(&id).await.unwrap();
    assert_eq!(q.status(&id).tip, None);
    assert!(!q.status(&id).completed_empty);
}

#[tokio::test]
async fn damaged_branch_stops_automatic_retry_and_requires_review_after_repair() {
    let f = Fixture::new();
    let id = enroll(&f).await;
    let reg = f.service.registry().unwrap();
    let target = reg.sync_targets(&id).unwrap().remove(0);
    let branch = &reg.bindings[&target.0].device_ref;
    let remote = f.path("storage/a");
    let file = f.path("a/Notes/file");
    let q = queue(&f);
    fs::write(&file, b"first").unwrap();
    let first = q.run_one(&id).await.unwrap().commit;
    fs::write(&file, b"second").unwrap();
    let trusted = q.run_one(&id).await.unwrap().commit;
    assert_ne!(first, trusted);
    fs::write(&file, b"pending").unwrap();
    git(&remote, &["update-ref", branch, &first, &trusted]);
    for reason in ["branch_rewritten", "branch_missing"] {
        let q = queue(&f);
        let err = q.run_one(&id).await.unwrap_err();
        assert!(
            q.due(&id).is_none(),
            "unexpected automatic retry after {err:?}"
        );
        assert_eq!(serde_json::to_value(err).unwrap(), reason);
        let attempt = read_attempt(&f.service.owner.state, &target)
            .unwrap()
            .unwrap();
        assert_eq!(attempt.reason, Some(err));
        assert_eq!(attempt.last.unwrap().commit, trusted);
        assert_eq!(fs::read(&file).unwrap(), b"pending");
        if reason == "branch_rewritten" {
            assert_eq!(git(&remote, &["rev-parse", branch]), first);
            git(&remote, &["update-ref", "-d", branch, &first]);
        } else {
            assert!(git(&remote, &["for-each-ref", branch]).is_empty());
        }
    }
    git(&remote, &["update-ref", branch, &trusted]);
    let q = queue(&f);
    assert_eq!(q.run_one(&id).await.unwrap_err(), BackupError::Unverified);
    assert_eq!(
        crate::sync_cycle::status(&f.service.owner, &id, reg.revision)
            .unwrap()
            .0,
        SyncStatus::RemoteHistory
    );
    assert!(q.due(&id).is_none());
    assert_eq!(git(&remote, &["rev-parse", branch]), trusted);
}

#[tokio::test]
async fn unrelated_copy_stays_blocked_across_queue_restart() {
    let f = Fixture::new();
    let id = enroll_with(
        &f,
        vec![
            f.destination("a", Role::Primary),
            f.destination("copy", Role::Copy),
        ],
    )
    .await;
    let reg = f.service.registry().unwrap();
    let targets = reg.sync_targets(&id).unwrap();
    let copy = &targets[1];
    let branch = &reg.bindings[&copy.0].device_ref;
    let primary = remote_commit(&f, "a", branch, "primary", None);
    let other = remote_commit(&f, "copy", branch, "other", None);
    let file = f.path("a/Notes/file");
    fs::write(&file, b"local-only").unwrap();
    for _ in 0..2 {
        let q = queue(&f);
        let err = q.run_one(&id).await.unwrap_err();
        assert!(
            q.due(&id).is_none(),
            "unexpected automatic retry after {err:?}"
        );
        assert_eq!(err, BackupError::BranchRewritten);
        let attempt = read_attempt(&f.service.owner.state, copy).unwrap().unwrap();
        assert_eq!(attempt.reason, Some(err));
        assert!(attempt.last.is_none());
        assert_eq!(git(&f.path("storage/a"), &["rev-parse", branch]), primary);
        assert_eq!(git(&f.path("storage/copy"), &["rev-parse", branch]), other);
        assert_eq!(fs::read(&file).unwrap(), b"local-only");
    }
}

fn remote_commit(
    f: &Fixture,
    name: &str,
    branch: &str,
    message: &str,
    parent: Option<&str>,
) -> String {
    let remote = f.path(&format!("storage/{name}"));
    let tree = git(&remote, &["mktree"]);
    let mut args = vec![
        "-c",
        "user.name=Other",
        "-c",
        "user.email=test@example.invalid",
        "commit-tree",
        &tree,
        "-m",
        message,
    ];
    if let Some(parent) = parent {
        args.extend(["-p", parent]);
    }
    let commit = git(&remote, &args);
    git(&remote, &["update-ref", branch, &commit]);
    commit
}

#[tokio::test]
async fn first_observation_anchors_the_branch_while_a_sibling_is_offline() {
    let f = Fixture::new();
    let id = enroll_with(
        &f,
        vec![
            f.destination("a", Role::Primary),
            f.destination("copy", Role::Copy),
        ],
    )
    .await;
    let reg = f.service.registry().unwrap();
    let targets = reg.sync_targets(&id).unwrap();
    let primary = &targets[0];
    let branch = &reg.bindings[&primary.0].device_ref;
    let anchor = remote_commit(&f, "a", branch, "first", None);
    fs::rename(f.path("storage/copy"), f.path("storage/offline")).unwrap();
    assert!(queue(&f).run_one(&id).await.is_err());
    let record = || {
        let path = f.path(&format!("state/attempt-{}.json", primary.0));
        serde_json::from_slice::<serde_json::Value>(&fs::read(path).unwrap()).unwrap()
    };
    assert_eq!(record()["observation"]["unreviewed"], anchor);
    let replacement = remote_commit(&f, "a", branch, "other", None);
    fs::rename(f.path("storage/offline"), f.path("storage/copy")).unwrap();
    let q = queue(&f);
    assert_eq!(
        q.run_one(&id).await.unwrap_err(),
        BackupError::BranchRewritten
    );
    assert!(q.due(&id).is_none());
    assert_eq!(record()["observation"]["unreviewed"], anchor);
    assert_eq!(
        git(&f.path("storage/a"), &["rev-parse", branch]),
        replacement
    );
    let next = remote_commit(&f, "a", branch, "descendant", Some(&anchor));
    assert_eq!(
        queue(&f).run_one(&id).await.unwrap_err(),
        BackupError::Unverified
    );
    assert_eq!(record()["observation"]["unreviewed"], next);
    assert!(record()["observation"]["trusted"].is_null());
}

#[tokio::test]
async fn trusted_parent_cannot_supersede_a_newer_unapproved_observation() {
    let f = Fixture::new();
    let id = enroll(&f).await;
    let reg = f.service.registry().unwrap();
    let target = reg.sync_targets(&id).unwrap().remove(0);
    let branch = &reg.bindings[&target.0].device_ref;
    fs::write(f.path("a/Notes/file"), b"first").unwrap();
    let trusted = queue(&f).run_one(&id).await.unwrap().commit;
    remote_commit(&f, "a", branch, "foreign", None);
    assert_eq!(
        queue(&f).run_one(&id).await.unwrap_err(),
        BackupError::BranchRewritten
    );
    remote_commit(&f, "a", branch, "repair", Some(&trusted));
    assert_eq!(
        queue(&f).run_one(&id).await.unwrap_err(),
        BackupError::Unverified
    );
    remote_commit(&f, "a", branch, "sibling", Some(&trusted));
    assert_eq!(
        queue(&f).run_one(&id).await.unwrap_err(),
        BackupError::BranchRewritten
    );
    assert_eq!(
        read_attempt(&f.service.owner.state, &target)
            .unwrap()
            .unwrap()
            .last
            .unwrap()
            .commit,
        trusted
    );
}
