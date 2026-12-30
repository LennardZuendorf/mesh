use super::*;
use crate::{activation::Publication, watch::fixture::Fixture};

async fn enroll(f: &Fixture, service: &Activation, name: &str) -> RootId {
    let preview = service
        .enrollment
        .preview(
            &f.ctx,
            Change::Synchronize {
                path: f.path(&format!("{name}/Notes")).display().to_string(),
                label: name.into(),
                exclusions: vec![],
                destinations: vec![f.destination(name, Role::Primary)],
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
    let review = service
        .enrollment
        .confirm(&f.ctx, &confirmation)
        .await
        .unwrap();
    let plan = Publication::from_review(&review, confirmation).unwrap();
    let tx = service.admit(&plan, false).await.unwrap();
    service.publish(&plan, &tx).await.unwrap();
    preview.sources[0].source_id.clone()
}

#[tokio::test]
async fn large_conflict_batches_keep_preview_order_and_allow_other_sources_between_batches() {
    let f = Fixture::new();
    let service = Activation::new(f.service.owner.clone(), f.service.provider.clone());
    let id = enroll(&f, &service, "a").await;
    let other = enroll(&f, &service, "b").await;
    let client = &f.ctx.client_id;
    let owner = &service.enrollment.owner;
    let file = record(owner, &id);
    let paths = (0..10000)
        .map(|i| format!("item-{i}").into_bytes())
        .collect::<Vec<_>>();
    let mut review = saved_review(ReviewKind::Conflict, "large");
    review.revision = service.enrollment.registry().unwrap().revision;
    review.preview.as_mut().unwrap().paths = paths.clone();
    review.proposed.clear();
    let mut preview_id = digest((client, &review.nonce)).unwrap();
    {
        let runner = owner.runner().await.unwrap();
        pages::save(
            &file,
            &State {
                review: Some(review),
                ..State::default()
            },
            &runner,
        )
        .unwrap();
    }
    for batch in 0..3 {
        let resolutions = (batch * 1000..=batch * 1000 + 1000)
            .rev()
            .map(|i| FileResolution {
                path: RelativePath::from_bytes(&paths[i]),
                result: ResolutionValue::Write {
                    contents: vec![batch as u8],
                    executable: false,
                },
            })
            .collect();
        let key = Some(IdempotencyKey(format!("batch-{batch}")));
        let decision = SyncCommand::Decide {
            source_id: id.clone(),
            preview_id,
            decline: false,
            proposal: None,
            resolutions,
        };
        let reply = request(&service, client, key.clone(), decision.clone())
            .await
            .unwrap();
        if batch == 2 {
            std::fs::rename(f.path("a/Notes"), f.path("a/offline")).unwrap();
            let replay = request(&service, client, key, decision.clone())
                .await
                .unwrap();
            assert_eq!(replay, reply);
            assert!(
                request(
                    &service,
                    client,
                    Some(IdempotencyKey("new".into())),
                    decision
                )
                .await
                .is_err()
            );
            std::fs::rename(f.path("a/offline"), f.path("a/Notes")).unwrap();
        }
        preview_id = reply["preview_id"].as_str().unwrap().to_owned();
        request(
            &service,
            client,
            None,
            SyncCommand::Refresh {
                source_id: other.clone(),
            },
        )
        .await
        .unwrap();
        assert!(service.refresh.lock().unwrap().remove(&other));
    }
    let _runner = owner.runner().await.unwrap();
    let proposed = pages::load(&file).unwrap().review.unwrap().proposed;
    assert_eq!(proposed.len(), 3001);
    for (i, resolution) in proposed.iter().enumerate() {
        assert_eq!(resolution.path, paths[i]);
        assert_eq!(resolution.contents, Some(vec![(i / 1000).min(2) as u8]));
    }
}

#[tokio::test]
async fn duplicate_decoded_paths_are_rejected_before_staging_any_file() {
    let f = Fixture::new();
    let service = Activation::new(f.service.owner.clone(), f.service.provider.clone());
    let id = enroll(&f, &service, "a").await;
    let client = &f.ctx.client_id;
    let owner = &service.enrollment.owner;
    let file = record(owner, &id);
    let mut review = saved_review(ReviewKind::Conflict, "original");
    review.revision = service.enrollment.registry().unwrap().revision;
    review
        .preview
        .as_mut()
        .unwrap()
        .paths
        .push(b"other".to_vec());
    let preview_id = digest((client, &review.nonce)).unwrap();
    {
        let runner = owner.runner().await.unwrap();
        pages::save(
            &file,
            &State {
                review: Some(review),
                ..State::default()
            },
            &runner,
        )
        .unwrap();
    }
    let note = RelativePath::from_bytes(b"note");
    let submit = |resolutions| {
        request(
            &service,
            client,
            Some(IdempotencyKey("edit".into())),
            SyncCommand::Decide {
                source_id: id.clone(),
                preview_id: preview_id.clone(),
                decline: false,
                proposal: None,
                resolutions,
            },
        )
    };
    let delete = |path| FileResolution {
        path,
        result: ResolutionValue::Delete,
    };
    let encoded = RelativePath::UnixBytes {
        base64: "bm90ZQ==".into(),
    };
    assert_eq!(encoded.decode().unwrap(), note.decode().unwrap());
    for (result, duplicate) in [
        (
            ResolutionValue::Write {
                contents: b"edit".to_vec(),
                executable: false,
            },
            note.clone(),
        ),
        // Opening this input before validating the batch would return UnsafePath.
        (
            ResolutionValue::File {
                file: "relative".into(),
                sha256: "0".repeat(64),
                executable: false,
            },
            encoded,
        ),
    ] {
        let edit = FileResolution {
            path: note.clone(),
            result,
        };
        assert_eq!(
            submit(vec![edit, delete(duplicate)]).await,
            Err(BackupError::Invalid)
        );
    }
    let before = pages::load(&file).unwrap();
    assert!(before.receipts.is_empty());
    assert_eq!(
        before.review.unwrap().proposed[0].contents.as_deref(),
        Some(b"original".as_slice())
    );
    submit(vec![delete(note)]).await.unwrap();
    let after = pages::load(&file).unwrap().review.unwrap();
    assert_eq!(after.proposed.len(), 1);
    assert!(after.proposed[0].contents.is_none());
}

#[tokio::test]
async fn non_conflict_approvals_reject_a_proposal_without_queuing_work() {
    for remote_history in [false, true] {
        let f = Fixture::new();
        let service = Activation::new(f.service.owner.clone(), f.service.provider.clone());
        let id = enroll(&f, &service, "a").await;
        let client = &f.ctx.client_id;
        let owner = &service.enrollment.owner;
        let file = record(owner, &id);
        let mut review = saved_review(ReviewKind::Deletion, "deletion");
        review.proposed.clear();
        if remote_history {
            review.preview = None;
        }
        review.revision = service.enrollment.registry().unwrap().revision;
        let preview_id = digest((client, &review.nonce)).unwrap();
        review.pages.insert(preview_id.clone(), usize::MAX);
        {
            let runner = owner.runner().await.unwrap();
            pages::save(
                &file,
                &State {
                    review: Some(review),
                    ..State::default()
                },
                &runner,
            )
            .unwrap();
        }
        let decide = |proposal| {
            request(
                &service,
                client,
                Some(IdempotencyKey("accept".into())),
                SyncCommand::Decide {
                    source_id: id.clone(),
                    preview_id: preview_id.clone(),
                    decline: false,
                    proposal,
                    resolutions: vec![],
                },
            )
        };
        assert_eq!(
            decide(Some("0".repeat(64))).await,
            Err(BackupError::Invalid)
        );
        let unchanged = pages::load(&file).unwrap();
        assert!(unchanged.approvals.is_empty() && unchanged.receipts.is_empty());
        assert!(!service.refresh.lock().unwrap().contains(&id));
        assert_eq!(decide(None).await.unwrap()["accepted"], true);
        assert!(service.refresh.lock().unwrap().contains(&id));
    }
}
