use super::*;

#[test]
fn empty_copy_credential_renewal_changes_authority_without_changing_tips() {
    let source = ("primary".to_owned(), Some("old".to_owned()));
    let old = [source.clone(), ("old copy".into(), None)];
    let new = [source, ("renewed copy".into(), None)];
    assert!(different_authority(&old, &new));
    assert!(!different_authority(&old, &old));
}

#[test]
fn stale_reconciliation_archives_each_proposal_without_approval() {
    let mut state = State::default();
    for id in ["first", "second"] {
        state.review = Some(saved_review(ReviewKind::Conflict, id));
        state.remember_conflict();
    }
    let mut deletion = saved_review(ReviewKind::Deletion, "deletion");
    deletion.proposed.clear();
    state.review = Some(deletion);
    state.invalidate();
    let restored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    assert!(restored.approvals.is_empty() && restored.review.is_none());
    assert_eq!(restored.previous.unwrap().nonce, "second");
    assert_eq!(
        restored.archived[0].proposed[0].contents.as_deref(),
        Some(b"first".as_slice())
    );
}

#[tokio::test]
async fn exclusion_between_inspection_and_return_blocks_bytes_and_persists() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap();
    let folder = path.join("working");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("note"), "initial").unwrap();
    let root = std::fs::File::open(&folder).unwrap();
    let history = History::new(path.join("history"));
    history.init().await.unwrap();
    let mut policy = ScanPolicy::default();
    let before = scan(&root, &policy).unwrap();
    archive::allowed(&history, &before, &policy, b"note").unwrap();
    std::fs::write(folder.join(".gitignore"), "note\n").unwrap();
    assert_eq!(
        archive::recheck(&history, &root, &before, &mut policy),
        Err(BackupError::Stale)
    );
    assert!(
        History::new(path.join("history"))
            .check_review_access(b"note")
            .is_err()
    );
}

#[test]
fn decline_retracts_only_the_queued_decision_and_allows_renewal() {
    let answer = |id: &str| Approval {
        id: id.into(),
        resolutions: vec![],
    };
    let mut approvals = vec![answer("prior")];
    record_decision(&mut approvals, answer("active"), false);
    record_decision(&mut approvals, answer("active"), true);
    let mut restored: Vec<Approval> =
        serde_json::from_slice(&serde_json::to_vec(&approvals).unwrap()).unwrap();
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].id, "prior");
    record_decision(&mut restored, answer("active"), false);
    assert_eq!(restored[1].id, "active");
}

#[test]
fn conflict_review_rejects_a_different_incoming_tip() {
    let mut review = saved_review(ReviewKind::Conflict, "pending");
    let other = "another".to_owned();
    review.tips.push(other.clone());
    let original = &review.tips[0];
    assert_eq!(review.incoming_tip(None), Ok(Some(original)));
    assert_eq!(review.incoming_tip(Some(original)), Ok(Some(original)));
    assert_eq!(review.incoming_tip(Some(&other)), Err(BackupError::Invalid));
}

#[test]
fn grant_renewal_retains_the_original_tip_across_restart() {
    let mut review = saved_review(ReviewKind::Conflict, "pending");
    let id = meshed_protocol::TargetId("primary".into());
    review.observations = vec![(id.clone(), Some("original".into()), false)];
    review.original_bindings = vec![("old authority".into(), Some("original".into()))];
    let restored: Review = serde_json::from_slice(&serde_json::to_vec(&review).unwrap()).unwrap();
    let pins = vec![("new authority".into(), Some("advanced".into()))];
    assert_eq!(
        restored
            .renewed_bindings(&[(id, Some("advanced".into()), false)], &pins)
            .unwrap(),
        vec![("new authority".into(), Some("original".into()))]
    );
    let other = meshed_protocol::TargetId("replacement".into());
    assert!(
        restored
            .renewed_bindings(&[(other, None, false)], &pins)
            .is_err()
    );
    assert_eq!(
        restored.proposed[0].contents.as_deref(),
        Some(b"pending".as_slice())
    );
}

#[test]
fn import_overlap_requires_a_new_confirmation_after_edit() {
    let mut state = State {
        review: Some(saved_review(ReviewKind::Import, "collision")),
        ..State::default()
    };
    state.invalidate();
    let restored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    assert!(restored.import_required);
    assert!(restored.approvals.is_empty());
}

#[test]
fn oversized_inline_proposal_can_be_corrected_before_approval() {
    assert_eq!(check_inline(Some(b"large"), 4), Err(BackupError::Capacity));
    assert!(check_inline(Some(b"fits"), 4).is_ok());
    assert!(check_inline(None, 0).is_ok());
}

fn saved_review(kind: ReviewKind, id: &str) -> Review {
    Review {
        nonce: id.into(),
        revision: 1,
        pins: "pins".into(),
        tips: vec!["original".into()],
        observations: vec![],
        original_bindings: vec![],
        result_tree: None,
        recreate: false,
        preview: Some(Preview {
            kind,
            id: id.into(),
            base: None,
            local: "local".into(),
            incoming: "original".into(),
            paths: vec![b"note".to_vec()],
        }),
        queued_tips: vec![],
        declined: false,
        exposure: vec![],
        staged: vec![],
        pages: BTreeMap::new(),
        proposed: vec![Resolution {
            path: b"note".to_vec(),
            contents: Some(id.as_bytes().to_vec()),
            blob: None,
            executable: false,
        }],
    }
}

#[test]
fn replacing_a_declined_preview_keeps_the_pause_after_restart() {
    let mut review = saved_review(ReviewKind::Deletion, "deletion");
    review.declined = true;
    let mut state = State {
        review: Some(review),
        ..State::default()
    };
    state.invalidate();
    let restored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    assert!(restored.resume_required);
    assert_eq!(restored.phase(), SyncStatus::Declined);
}

#[test]
fn repeated_conflicts_survive_a_subsequent_deletion_preview() {
    let mut state = State::default();
    for id in ["first", "second"] {
        state.review = Some(saved_review(ReviewKind::Conflict, id));
        state.remember_conflict();
    }
    state.review = Some(saved_review(ReviewKind::Deletion, "deletion"));
    let mut restored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    restored.reopen_conflict();
    assert_eq!(restored.phase(), SyncStatus::Conflict);
    assert_eq!(
        restored.review.unwrap().proposed[0].contents.as_deref(),
        Some(b"first".as_slice())
    );
    assert_eq!(
        restored.conflicts[1].proposed[0].contents.as_deref(),
        Some(b"second".as_slice())
    );
}

#[path = "../../tests/sync/staging.rs"]
mod staging;
