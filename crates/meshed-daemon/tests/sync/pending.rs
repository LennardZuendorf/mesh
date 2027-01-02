use super::*;
use crate::watch::fixture::Fixture;
use crate::{activation::Publication, watch::CaptureQueue};
use std::{fs, sync::Arc};

fn open(f: &Fixture) -> Activation {
    Activation::new(f.service.owner.clone(), f.service.provider.clone())
}

fn queue(f: &Fixture) -> CaptureQueue {
    let service = open(f);
    let delivery = Delivery::new(
        f.service.owner.clone(),
        f.service.provider.clone(),
        service.permits,
    );
    CaptureQueue::with_delivery(f.service.owner.clone(), Arc::new(delivery))
}

async fn start(f: &Fixture) -> RootId {
    let change = Change::Synchronize {
        label: "Offline notes".into(),
        path: f.path("a/Notes").display().to_string(),
        exclusions: vec![],
        destinations: vec![f.destination("a", Role::Primary)],
    };
    apply(f, change).await
}

async fn apply(f: &Fixture, change: Change) -> RootId {
    let service = open(f);
    let p = service.enrollment.preview(&f.ctx, change).await.unwrap();
    let confirm = Confirmation {
        category: Some(meshed_protocol::backup::ConfirmationCategory::Folder),
        preview_id: p.preview_id,
        expected_revision: p.revision,
        access: true,
        history: true,
    };
    let review = service.enrollment.confirm(&f.ctx, &confirm).await.unwrap();
    let publication = Publication::from_review(&review, confirm).unwrap();
    let tx = service.admit(&publication, false).await.unwrap();
    service.publish(&publication, &tx).await.unwrap();
    p.sources[0].source_id.clone()
}

#[tokio::test]
async fn inspection_retries_a_transient_source_lock_under_the_runner() {
    let f = Fixture::new();
    let id = start(&f).await;
    let service = open(&f);
    let lock = std::fs::File::open(f.path("a/Notes")).unwrap();
    // A concurrent Git child can briefly inherit the previous lease before
    // exec. Acquire our own fixture lock before testing the reader's retry.
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) => {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                Err(error) => panic!("fixture lock failed: {error}"),
            }
        }
    })
    .await
    .expect("prior source lease did not drain");
    let cmd = SyncCommand::Inspect {
        source_id: id,
        path: None,
        archived: false,
        preview_id: None,
        offset: 0,
        byte_offset: 0,
        tip: None,
    };
    let (result, ()) = tokio::join!(request(&service, &f.ctx.client_id, None, cmd), async move {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        drop(lock);
    });
    assert!(result.unwrap()["review"].is_null());
}

async fn read(
    f: &Fixture,
    id: &RootId,
    path: Option<&str>,
    version: Option<&str>,
) -> Result<Value> {
    let cmd = SyncCommand::Pending {
        source_id: id.clone(),
        path: path.map(|v| RelativePath::from_bytes(v.as_bytes())),
        version: version.map(str::to_owned),
        cursor: None,
        byte_offset: 0,
    };
    request(&open(f), &f.ctx.client_id, None, cmd).await
}

#[tokio::test]
async fn paused_source_keeps_saved_versions_readable_without_resuming_sync() {
    let f = Fixture::new();
    let id = start(&f).await;
    queue(&f).run_one(&id).await.unwrap();
    fs::rename(f.path("storage/a"), f.path("storage/offline")).unwrap();
    fs::write(f.path("a/Notes/draft"), "saved").unwrap();
    assert!(queue(&f).run_one(&id).await.is_err());
    apply(
        &f,
        Change::Pause {
            source_id: id.clone(),
        },
    )
    .await;

    let list = read(&f, &id, None, None).await.unwrap();
    let version = list["saves"][0]["version"].as_str().unwrap();
    let saved = read(&f, &id, Some("draft"), Some(version)).await.unwrap();
    assert_eq!(saved["contents"], json!(b"saved"));
    let refresh = SyncCommand::Refresh {
        source_id: id.clone(),
    };
    assert_eq!(
        request(&open(&f), &f.ctx.client_id, None, refresh).await,
        Err(BackupError::Invalid)
    );
    fs::write(f.path("a/Notes/.gitignore"), "draft\n").unwrap();
    assert!(read(&f, &id, Some("draft"), Some(version)).await.is_err());
}

#[tokio::test]
async fn cached_pending_pages_still_require_the_version_and_current_access() {
    let f = Fixture::new();
    let id = start(&f).await;
    queue(&f).run_one(&id).await.unwrap();
    fs::rename(f.path("storage/a"), f.path("storage/offline")).unwrap();
    fs::write(f.path("a/Notes/draft"), [7; 11]).unwrap();
    assert!(queue(&f).run_one(&id).await.is_err());
    let service = open(&f);
    let read_page = |version, byte_offset| {
        let cmd = SyncCommand::Pending {
            source_id: id.clone(),
            path: Some(RelativePath::from_bytes(b"draft")),
            version,
            cursor: None,
            byte_offset,
        };
        request(&service, &f.ctx.client_id, None, cmd)
    };
    let first = read_page(None, 0).await.unwrap();
    let version = first["version"].as_str().unwrap().to_owned();
    assert_eq!(first["contents"].as_array().unwrap().len(), 11);
    assert!(read_page(None, 8).await.is_err());
    assert_eq!(
        read_page(Some(version.clone()), 8).await.unwrap()["contents"],
        json!([7, 7, 7])
    );
    fs::write(f.path("a/Notes/.gitignore"), "draft\n").unwrap();
    assert!(read_page(Some(version), 8).await.is_err());
}

#[tokio::test]
async fn offline_edits_survive_deletion_restart_and_success() {
    let f = Fixture::new();
    let file = f.path("a/Notes/draft");
    fs::write(f.path("a/Notes/base"), "baseline").unwrap();
    let id = start(&f).await;
    let base = queue(&f).run_one(&id).await.unwrap();
    fs::rename(f.path("storage/a"), f.path("storage/offline")).unwrap();
    let mut ids = Vec::new();
    for contents in ["one", "two"] {
        fs::write(&file, contents).unwrap();
        assert!(queue(&f).run_one(&id).await.is_err());
        let latest = read(&f, &id, Some("draft"), None).await.unwrap();
        assert_eq!(latest["contents"], json!(contents.as_bytes()));
        assert_eq!(latest["base"], base.commit);
        ids.push(latest["version"].as_str().unwrap().to_string());
    }
    fs::remove_file(&file).unwrap();
    for _ in 0..2 {
        assert!(queue(&f).run_one(&id).await.is_err())
    }
    fs::rename(f.path("a/Notes"), f.path("disconnected")).unwrap();
    let saves = read(&f, &id, None, None).await.unwrap();
    assert_eq!(saves["saves"][1]["version"], ids[1]);
    assert_eq!(saves["saves"][2]["version"], ids[0]);
    assert!(saves["saves"][2]["evidence"].is_string());
    let saved = read(&f, &id, Some("draft"), Some(&ids[0])).await.unwrap();
    assert_eq!(saved["contents"], json!(b"one"));
    assert!(!f.path("a/Notes").exists());
    fs::rename(f.path("disconnected"), f.path("a/Notes")).unwrap();
    fs::rename(f.path("storage/offline"), f.path("storage/a")).unwrap();
    queue(&f).run_one(&id).await.unwrap();
    assert!(read(&f, &id, None, None).await.unwrap()["pending"].is_null());
    assert_eq!(
        read(&f, &id, Some("draft"), Some(&ids[1])).await.unwrap()["contents"],
        json!(b"two")
    );
    assert!(!file.exists());
    fs::write(f.path("a/Notes/.gitignore"), "draft\n").unwrap();
    assert!(read(&f, &id, Some("draft"), Some(&ids[0])).await.is_err());
    fs::remove_file(f.path("a/Notes/.gitignore")).unwrap();
    assert!(read(&f, &id, Some("draft"), Some(&ids[0])).await.is_err());
}

#[test]
fn pinned_cursor_is_stable_and_saved_metadata_is_source_scoped() {
    let f = Fixture::new();
    let dir = f.path("state");
    let id = RootId("notes".into());
    let mut state = State {
        pending: Some("1".repeat(40)),
        base: Some("2".repeat(40)),
        revision: 1,
        evidence: Some("3".repeat(64)),
        ..State::default()
    };
    migrate(&dir, &id, &mut state).unwrap();
    let original = state.saved_head.clone().unwrap();
    assert!(load(&dir, &id, &original).unwrap().saved_at.is_none());
    remember(&dir, &id, &mut state, Some(12), None, None).unwrap();
    assert_eq!(state.saved_head.as_deref(), Some(original.as_str()));
    for n in 1..=PAGE + 1 {
        state.pending = Some(format!("{n:040x}"));
        remember(&dir, &id, &mut state, Some(12), None, None).unwrap();
    }
    let page = list(&dir, &id, &state, None).unwrap();
    assert_eq!(page["saves"].as_array().unwrap().len(), PAGE);
    let cursor = page["next"].as_str().unwrap();
    state.pending = Some("f".repeat(40));
    remember(&dir, &id, &mut state, Some(13), Some(1), None).unwrap();
    let next = list(&dir, &id, &state, Some(cursor)).unwrap();
    assert_eq!(next["saves"].as_array().unwrap().len(), 2);
    assert_eq!(next["saves"][0]["version"], cursor);
    assert_eq!(next["saves"][1]["version"], original);
    assert!(next["next"].is_null());
    assert!(list(&dir, &RootId("other".into()), &state, Some(cursor)).is_err());
    assert!(list(&dir, &id, &state, Some("../../unrelated")).is_err());
    let other = load(&dir, &id, &original).unwrap();
    write_record(&file(&dir, cursor).unwrap(), &other).unwrap();
    assert!(list(&dir, &id, &state, Some(cursor)).is_err());
}

#[test]
fn status_shows_only_current_source_bound_pending_evidence() {
    let f = Fixture::new();
    let dir = f.path("state");
    let id = RootId("notes".into());
    let path = dir.join("sync-notes.json");
    let runner = meshed_core::acquire_lock(&dir.join("runner.lock"))
        .unwrap()
        .unwrap();
    let mut state = State {
        pending: Some("a".repeat(40)),
        revision: 3,
        ..State::default()
    };
    remember(&dir, &id, &mut state, Some(100), Some(2), None).unwrap();
    let version = state.saved_head.clone().unwrap();
    pages::save(&path, &state, &runner).unwrap();
    let current = || pages::status(&path, &id, 3);
    assert_eq!(
        current().unwrap(),
        (
            SyncStatus::Pending,
            Some(PendingSave {
                version: version.clone(),
                saved_at: Some(100),
                held: Some(2),
                excluded: None,
            })
        )
    );
    assert!(pages::status(&path, &RootId("other".into()), 3).is_err());
    assert!(pages::status(&path, &id, 4).unwrap().1.is_none());
    let manifest: Value = read_record(&path).unwrap().unwrap();
    let mut changed = manifest.clone();
    changed["version"] = json!(2);
    write_record(&path, &changed).unwrap();
    assert!(current().is_err());
    let mut legacy = manifest.clone();
    legacy.as_object_mut().unwrap().remove("pending_version");
    write_record(&path, &legacy).unwrap();
    assert!(current().unwrap().1.is_none());
    assert_eq!(pages::load(&path).unwrap().saved_head, state.saved_head);
    write_record(&path, &manifest).unwrap();
    let evidence = file(&dir, &version).unwrap();
    let mut save: Value = read_record(&evidence).unwrap().unwrap();
    save["held"] = json!(0);
    write_record(&evidence, &save).unwrap();
    assert!(current().is_err());
    // The historical save list can still have a head after reconciliation.
    state.pending = None;
    pages::save(&path, &state, &runner).unwrap();
    assert_eq!(current().unwrap(), (SyncStatus::Idle, None));
}

async fn issues(f: &Fixture, id: &RootId, cursor: Option<String>) -> Result<Value> {
    crate::history::files(
        &open(f),
        FileCommand::Issues {
            source: id.clone(),
            cursor,
        },
    )
    .await
}

#[tokio::test]
async fn first_offline_capture_reports_held_and_excluded_paths_and_rejects_stale_pages() {
    let f = Fixture::new();
    let id = start(&f).await;
    fs::rename(f.path("storage/a"), f.path("storage/offline")).unwrap();
    fs::write(f.path("a/Notes/.gitignore"), "private\n").unwrap();
    fs::write(f.path("a/Notes/private"), b"ignored").unwrap();
    for index in 0..101 {
        fs::write(f.path(&format!("a/Notes/large-{index:03}")), [1; 1025]).unwrap();
    }
    assert!(queue(&f).run_one(&id).await.is_err());
    let latest = read(&f, &id, None, None).await.unwrap();
    let first = issues(&f, &id, None).await.unwrap();
    assert_eq!(first["version"]["pending"], latest["pending"]);
    assert!(first["version"]["commit"].is_null());
    assert_eq!(first["version"]["time"], latest["saves"][0]["saved_at"]);
    assert_eq!(first["result"]["held"], 101);
    assert_eq!(first["result"]["excluded"], 1);
    let entries = first["result"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 100);
    assert_eq!(entries[0]["reason"], "oversized");
    assert_eq!(entries[0]["path"]["utf8"]["path"], "large-000");
    let cursor = first["result"]["next"].as_str().unwrap().to_owned();
    let second = issues(&f, &id, Some(cursor.clone())).await.unwrap();
    assert_eq!(second["result"]["entries"][1]["reason"], "ignored");
    assert_eq!(
        second["result"]["entries"][1]["path"]["utf8"]["path"],
        "private"
    );
    assert!(second["result"]["next"].is_null());
    fs::rename(f.path("a/Notes/large-000"), f.path("a/Notes/large-101")).unwrap();
    assert!(queue(&f).run_one(&id).await.is_err());
    assert_eq!(issues(&f, &id, Some(cursor)).await, Err(BackupError::Stale));
    let current = issues(&f, &id, None).await.unwrap();
    assert_eq!(
        current["result"]["entries"][0]["path"]["utf8"]["path"],
        "large-001"
    );
}

#[tokio::test]
async fn pending_reads_identify_retained_bytes_even_after_a_later_offline_edit() {
    let f = Fixture::new();
    let id = start(&f).await;
    let file = f.path("a/Notes/draft");
    fs::write(&file, b"old").unwrap();
    let committed = queue(&f).run_one(&id).await.unwrap();
    fs::rename(f.path("storage/a"), f.path("storage/offline")).unwrap();
    fs::write(&file, [1; 1025]).unwrap();
    fs::write(f.path("a/Notes/draft-more"), b"new").unwrap();
    assert!(queue(&f).run_one(&id).await.is_err());
    let retained = read(&f, &id, Some("draft"), None).await.unwrap();
    assert_eq!(retained["contents"], json!(b"old"));
    assert_eq!(retained["content_origin"], "retained");
    assert_eq!(retained["held_reason"], "oversized");
    assert_eq!(retained["base"], committed.commit);
    let current = read(&f, &id, Some("draft-more"), None).await.unwrap();
    assert_eq!(current["content_origin"], "captured");
    assert!(current["held_reason"].is_null());
    let page = issues(&f, &id, None).await.unwrap();
    assert_eq!(page["version"]["pending"], retained["version"]);
    assert_eq!(page["result"]["entries"][0]["reason"], "oversized");
    fs::write(&file, b"old").unwrap();
    assert!(queue(&f).run_one(&id).await.is_err());
    assert_eq!(issues(&f, &id, None).await.unwrap()["result"]["held"], 0);
    assert_eq!(
        read(&f, &id, Some("draft"), None).await.unwrap()["content_origin"],
        "captured"
    );
    let version = retained["version"].as_str().unwrap();
    assert_eq!(
        read(&f, &id, Some("draft"), Some(version)).await.unwrap(),
        retained
    );
    let dir = f.path("state");
    let metadata: Value = read_record(&super::file(&dir, version).unwrap())
        .unwrap()
        .unwrap();
    let pin = metadata["issues"]["pages"][0].as_str().unwrap();
    write_record(&dir.join(format!("pending-issues-{pin}.json")), &json!([])).unwrap();
    assert_eq!(
        read(&f, &id, Some("draft"), Some(version)).await,
        Err(BackupError::Unverified)
    );
}
