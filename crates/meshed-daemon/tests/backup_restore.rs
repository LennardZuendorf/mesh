#[path = "fixtures/backup.rs"]
mod fixture;
use fixture::{Fixture, git};
use meshed_core::{acquire_lock, backup::history::History};
use meshed_daemon::{
    activation::Activation,
    backup::{SourceRecord, read_record},
    ownership::identify,
    registry::RegistryStore,
    watch::CaptureQueue,
};
use meshed_protocol::{ClientId, OperationId, RelativePath, Revision, backup::*};
use serde_json::Value;
use std::fs;

async fn active(repo: bool) -> (Fixture, Activation, Selection) {
    active_with_copy(repo, false).await
}

async fn active_with_copy(repo: bool, copy: bool) -> (Fixture, Activation, Selection) {
    let f = Fixture::new();
    let path = f.path("a/Notes");
    if repo {
        git(&path, &["init", "-b", "main"]);
    }
    fs::write(path.join("note"), "original").unwrap();
    let mut change = f.add("a");
    if copy && let Change::Add { destinations, .. } = &mut change {
        destinations.push(f.destination("copy", Role::Copy));
    }
    let preview = f.service.preview(&f.ctx, change).await.unwrap();
    let owner = &f.service.owner;
    let runner = acquire_lock(&owner.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    let mut source = preview.sources[0].clone();
    source.paused = false;
    let id = source.source_id.clone();
    let claim = identify(&id.0, &path).unwrap();
    let registry = RegistryStore::new(owner.registry.clone());
    let before = registry.load().unwrap();
    let mut after = before.clone();
    after.revision += 1;
    after.sources.insert(
        id.0.clone(),
        SourceRecord {
            source,
            dev: claim.dev,
            ino: claim.ino,
            common_dir: claim.common_dir.map(|dir| dir.to_str().unwrap().into()),
        },
    );
    for b in preview.bindings {
        after.bindings.insert(b.binding_id.0.clone(), b);
    }
    owner
        .publish(&runner, after.revision, after.source_claims())
        .unwrap();
    registry.commit_backups(&before, &after).unwrap();
    let history = History::new(owner.state.join(format!("history-{}", id.0)));
    history.init().await.unwrap();
    drop(runner);
    let save = CaptureQueue::new(owner.clone()).run_one(&id).await.unwrap();
    fs::write(path.join("note"), "pending").unwrap();
    let service = Activation::new(owner.clone(), f.service.provider.clone());
    let sel = Selection {
        source: id,
        target: None,
        version: Some(save.commit),
        path: Some(RelativePath::from_bytes(b"note")),
    };
    (f, service, sel)
}

async fn review(f: &Fixture, a: &Activation, s: Selection) -> Confirmation {
    let p = a.preview_restore(&f.ctx, s).await.unwrap();
    assert_eq!(p["edits"][0]["change"], "replace");
    assert_eq!(fs::read(f.path("a/Notes/note")).unwrap(), b"pending");
    Confirmation {
        category: None,
        preview_id: p["preview_id"].as_str().unwrap().into(),
        expected_revision: Revision(p["revision"].as_u64().unwrap()),
        history: false,
        access: false,
    }
}

#[tokio::test]
async fn restore_adds_version() {
    let (f, service, s) = active(false).await;
    fs::write(f.path("a/Notes/large"), [0; 1025]).unwrap();
    fs::write(f.path("a/Notes/.gitignore"), "private\n").unwrap();
    fs::write(f.path("a/Notes/private"), "unused").unwrap();
    let dir = f.path(&format!("state/history-{}", s.source.0));
    let c = review(&f, &service, s.clone()).await;
    assert_eq!(git(&dir, &["rev-list", "--count", "HEAD"]), "1");
    for category in [
        ConfirmationCategory::Folder,
        ConfirmationCategory::Destination,
    ] {
        let wrong = Confirmation {
            category: Some(category),
            ..c.clone()
        };
        assert!(matches!(
            service.prepare_restore(&f.ctx, &wrong).await,
            Err(BackupError::Invalid)
        ));
        assert_eq!(fs::read(f.path("a/Notes/note")).unwrap(), b"pending");
        assert_eq!(git(&dir, &["rev-list", "--count", "HEAD"]), "1");
    }
    let tx = service.prepare_restore(&f.ctx, &c).await.unwrap();
    let op = OperationId("restore1".into());
    let result = tx.apply(&op).await.unwrap();
    let summary = meshed_daemon::backup::read_save(&f.path("state"), &s.source)
        .unwrap()
        .unwrap();
    assert_eq!(summary.held, 1);
    assert_eq!(summary.excluded, Some(1));
    assert_eq!(summary.save.commit, result["commit"]);
    assert_eq!(result["files"], 1);
    assert_eq!(fs::read(f.path("a/Notes/note")).unwrap(), b"original");
    assert_eq!(git(&dir, &["rev-list", "--count", "HEAD"]), "3");
    assert_eq!(git(&dir, &["show", "HEAD^:note"]), "pending");
    assert_eq!(git(&dir, &["rev-parse", "HEAD^^"]), s.version.unwrap());
    assert_eq!(
        fs::read(f.path("state/restore-restore1.files/0")).unwrap(),
        b"pending"
    );
    let journal: Value = read_record(&f.path("state/restore-restore1.json"))
        .unwrap()
        .unwrap();
    assert_eq!(journal["phase"], "saved");
    assert_eq!(journal["commit"], git(&dir, &["rev-parse", "HEAD"]));
    assert!(tx.apply(&op).await.is_err());
    assert_eq!(git(&dir, &["rev-list", "--count", "HEAD"]), "3");
}

#[tokio::test]
async fn staged_target_refused() {
    let (f, service, s) = active(true).await;
    let root = f.path("a/Notes");
    git(&root, &["add", "note"]);
    let index = fs::read(root.join(".git/index")).unwrap();
    assert!(service.preview_restore(&f.ctx, s).await.is_err());
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    assert_eq!(fs::read(root.join("note")).unwrap(), b"pending");
}

#[tokio::test]
async fn unrelated_staged_group_unchanged() {
    let (f, service, s) = active(true).await;
    let root = f.path("a/Notes");
    fs::write(root.join("other"), "staged").unwrap();
    git(&root, &["add", "other"]);
    fs::write(root.join("other"), "working").unwrap();
    let index = fs::read(root.join(".git/index")).unwrap();
    let c = review(&f, &service, s).await;
    let tx = service.prepare_restore(&f.ctx, &c).await.unwrap();
    tx.apply(&OperationId("restore2".into())).await.unwrap();
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    assert_eq!(fs::read(root.join("other")).unwrap(), b"working");
    assert_eq!(fs::read(root.join("note")).unwrap(), b"original");
}

#[tokio::test]
async fn attached_branch_advance_with_unchanged_index_blocks_restore() {
    let (f, service, s) = active(true).await;
    let root = f.path("a/Notes");
    git(&root, &["add", "note"]);
    let tree = git(&root, &["write-tree"]);
    let commit = |parents: &[&str]| {
        let mut args = vec![
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@localhost",
            "commit-tree",
            &tree,
            "-m",
            "fixture",
        ];
        args.extend_from_slice(parents);
        git(&root, &args)
    };
    let first = commit(&[]);
    let next = commit(&["-p", &first]);
    git(&root, &["update-ref", "HEAD", &first]);
    let c = review(&f, &service, s).await;
    let tx = service.prepare_restore(&f.ctx, &c).await.unwrap();
    let index = fs::read(root.join(".git/index")).unwrap();
    let head = fs::read(root.join(".git/HEAD")).unwrap();
    git(&root, &["update-ref", "HEAD", &next, &first]);
    assert_eq!(fs::read(root.join(".git/HEAD")).unwrap(), head);
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    assert_eq!(
        tx.apply(&OperationId("branchadvance".into())).await,
        Err(BackupError::Conflict)
    );
    assert_eq!(fs::read(root.join("note")).unwrap(), b"pending");
    assert_eq!(git(&root, &["rev-parse", "HEAD"]), next);
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
}

#[tokio::test]
async fn broken_branch_references_are_not_unborn_branches() {
    let (f, service, selection) = active(true).await;
    let branch = f.path("a/Notes/.git/refs/heads/main");
    for contents in [
        "malformed\n",
        "ref: refs/heads/not-created\n",
        "1111111111111111111111111111111111111111\n",
    ] {
        fs::write(&branch, contents).unwrap();
        assert_eq!(
            service.preview_restore(&f.ctx, selection.clone()).await,
            Err(BackupError::Conflict)
        );
        assert_eq!(fs::read_to_string(&branch).unwrap(), contents);
        assert_eq!(fs::read(f.path("a/Notes/note")).unwrap(), b"pending");
    }
}

#[tokio::test]
async fn first_commit_invalidates_unborn_restore_preview() {
    let (f, service, s) = active(true).await;
    let root = f.path("a/Notes");
    let tree = git(&root, &["write-tree"]);
    let first = git(
        &root,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@localhost",
            "commit-tree",
            &tree,
            "-m",
            "fixture",
        ],
    );
    let c = review(&f, &service, s).await;
    git(&root, &["update-ref", "HEAD", &first]);
    assert!(matches!(
        service.prepare_restore(&f.ctx, &c).await,
        Err(BackupError::Stale)
    ));
    assert_eq!(fs::read(root.join("note")).unwrap(), b"pending");
}

#[tokio::test]
async fn operation_marker_after_preview_blocks_apply() {
    let (f, service, s) = active(true).await;
    let c = review(&f, &service, s).await;
    let tx = service.prepare_restore(&f.ctx, &c).await.unwrap();
    fs::write(f.path("a/Notes/.git/MERGE_HEAD"), "marker").unwrap();
    assert!(tx.apply(&OperationId("interrupted".into())).await.is_err());
    assert_eq!(fs::read(f.path("a/Notes/note")).unwrap(), b"pending");
}
#[tokio::test]
async fn reject_wrong_client_revision_and_late_editor() {
    let (f, service, s) = active(false).await;
    let mut c = review(&f, &service, s).await;
    let mut other = f.ctx.clone();
    other.client_id = ClientId("other".into());
    assert!(service.prepare_restore(&other, &c).await.is_err());
    c.expected_revision.0 += 1;
    assert!(service.prepare_restore(&f.ctx, &c).await.is_err());
    c.expected_revision.0 -= 1;
    fs::write(f.path("a/Notes/note"), "latest").unwrap();
    assert!(service.prepare_restore(&f.ctx, &c).await.is_err());
    assert_eq!(fs::read(f.path("a/Notes/note")).unwrap(), b"latest");
}

use meshed_daemon::{
    actor::{Actor, initial_snapshot},
    ipc::Handler,
    operations::OperationStore,
    status::StatusJournal,
};
use meshed_protocol::{
    CommandResultV1, CommandV1, IdempotencyKey, OperationState, RequestId, RequestV1, VERSION,
};
use std::sync::Arc;

async fn ready(f: &Fixture, service: Arc<Activation>, s: Selection) -> (Actor, RequestV1) {
    let c = review(f, &service, s).await;
    ready_confirmed(f, service, c).await
}

async fn ready_confirmed(
    f: &Fixture,
    service: Arc<Activation>,
    c: Confirmation,
) -> (Actor, RequestV1) {
    let req = RequestV1 {
        version: VERSION,
        request_id: RequestId("restore".into()),
        command: CommandV1::Backup(BackupCommand::Files(Box::new(FileCommand::ApplyRestore(c)))),
        idempotency_key: Some(IdempotencyKey("restore".into())),
    };
    let status = f.path("runtime/status.json");
    let operations = f.path("runtime/operations.json");
    let registry = f.service.registry().unwrap();
    let actor = Actor::new(
        StatusJournal::create(&status, initial_snapshot(&registry), 128, 16).unwrap(),
        OperationStore::create(&operations).unwrap(),
    )
    .with_backup(service);
    actor.reconcile_registry(&registry).await.unwrap();
    (actor, req)
}

#[tokio::test]
async fn late_editor_blocks_new_writes_and_retains_inspection_receipt() {
    let (f, service, s) = active(false).await;
    let (actor, req) = ready(&f, Arc::new(service), s.clone()).await;
    let status = || {
        actor.request(
            f.ctx.clone(),
            RequestV1 {
                version: VERSION,
                request_id: RequestId("read-restore-status".into()),
                command: CommandV1::Status,
                idempotency_key: None,
            },
        )
    };
    let mut events = actor.subscribe(f.ctx.clone(), None).await.unwrap();
    let file = f.path("a/Notes/note");
    // On the single-threaded executor the final Git capture yields after
    // the exchange, allowing the editor to write before verification.
    let edit = async {
        while match fs::read(&file) {
            Ok(bytes) => bytes != b"original",
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            Err(e) => panic!("{e}"),
        } {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        fs::write(&file, "edited").unwrap();
    };
    let request = actor.request(f.ctx.clone(), req.clone());
    tokio::pin!(request);
    tokio::select! {
        _ = edit => (),
        _ = &mut request => panic!("restore returned before the exchange could be observed"),
    }
    let CommandResultV1::Operation(op) = request.await.result.unwrap() else {
        panic!()
    };
    assert_eq!(op.state, OperationState::Blocked);
    let CommandResultV1::Status(snapshot) = status().await.result.unwrap() else {
        panic!()
    };
    assert_eq!(
        snapshot.aggregate,
        meshed_protocol::AggregateStateV1::Blocked
    );
    let backup = snapshot.repositories[0].backup.as_ref().unwrap();
    assert!(backup.pending && backup.problem.is_some());
    let meshed_protocol::ServerFrameV1::Event(event) = events.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(event.status, snapshot);
    assert_eq!(event.operation_id.as_ref(), Some(&op.operation_id));
    let persisted: serde_json::Value =
        serde_json::from_slice(&fs::read(f.path("runtime/status.json")).unwrap()).unwrap();
    assert_eq!(
        persisted["snapshot"],
        serde_json::to_value(snapshot).unwrap()
    );
    let mut store = OperationStore::open(&f.path("runtime/operations.json")).unwrap();
    assert!(store.recovery_required());
    assert_eq!(
        store.get(&f.ctx.client_id, &op.operation_id),
        Some(op.clone())
    );
    assert!(
        store
            .begin(
                &f.ctx.client_id,
                &IdempotencyKey("another".into()),
                &req.command
            )
            .is_err()
    );
    assert!(
        CaptureQueue::new(f.service.owner.clone())
            .run_one(&s.source)
            .await
            .is_err()
    );
    assert_eq!(fs::read(&file).unwrap(), b"edited");
    assert_eq!(
        fs::read(f.path(&format!("state/restore-{}.files/0", op.operation_id.0))).unwrap(),
        b"pending"
    );
}

#[tokio::test]
async fn restart_proves_saved_restore_without_repeating_it() {
    let (f, service, s) = active(false).await;
    let service = Arc::new(service);
    let (actor, req) = ready(&f, service.clone(), s.clone()).await;
    let operations = f.path("runtime/operations.json");
    let status = f.path("runtime/status.json");
    let reply = actor
        .request(f.ctx.clone(), req.clone())
        .await
        .result
        .unwrap();
    let CommandResultV1::Operation(op) = &reply else {
        panic!("{reply:?}")
    };
    assert_eq!(op.state, OperationState::Succeeded);
    drop(actor);

    // Reconstruct the durable boundary after saving, before finishing the receipt.
    let mut running: Value = read_record(&operations).unwrap().unwrap();
    running["records"][0]["operation"]["state"] = "running".into();
    running["records"][0]["operation"]["result"] = Value::Null;
    let journal = f.path(&format!("state/restore-{}.json", op.operation_id.0));
    let undo = f.path(&format!("state/restore-{}.files/0", op.operation_id.0));
    let source = f.path("a/Notes/note");
    let history = f.path(&format!("state/history-{}", s.source.0));
    let latest = f.path(&format!("state/save-{}.json", s.source.0));
    let saved: Value = read_record(&journal).unwrap().unwrap();
    let save: Value = read_record(&latest).unwrap().unwrap();
    for fault in [
        "phase",
        "operation",
        "selection",
        "plan",
        "pending",
        "key",
        "revision",
        "legacy",
        "tip",
        "undo",
        "file",
        "undo-inode",
        "file-inode",
        "save",
        "inline",
        "none",
        "replay",
    ] {
        let mut evidence = saved.clone();
        let mut receipt = running.clone();
        let mut last = save.clone();
        match fault {
            "phase" => evidence["phase"] = "applied".into(),
            "operation" => evidence["operation"] = "other".into(),
            "selection" => evidence["selection"]["path"] = Value::Null,
            "plan" => evidence["plan"]["sha256"] = serde_json::json!(vec![0; 32]),
            "inline" => {
                let mut plan = saved["plan"]["header"].clone();
                plan["edits"] = read_record::<Value>(&journal.with_extension("plan-0"))
                    .unwrap()
                    .unwrap();
                evidence["plan"] = plan;
            }
            "pending" => evidence["pending"] = saved["before"].clone(),
            "key" => receipt["records"][0]["key"] = "other".into(),
            "revision" => {
                let mut changed = req.command.clone();
                let CommandV1::Backup(BackupCommand::Files(files)) = &mut changed else {
                    unreachable!()
                };
                let FileCommand::ApplyRestore(c) = files.as_mut() else {
                    unreachable!()
                };
                c.expected_revision.0 += 1;
                receipt["records"][0]["command"] = serde_json::json!(changed);
            }
            "legacy" => receipt["records"][0]["restore_pin"] = Value::Null,
            "tip" => {
                fs::rename(&history, f.path("unavailable")).unwrap();
            }
            "undo-inode" | "file-inode" => {
                let path = if fault == "undo-inode" {
                    &undo
                } else {
                    &source
                };
                fs::rename(path, f.path("aside")).unwrap();
                fs::copy(f.path("aside"), path).unwrap();
            }
            "undo" => fs::write(&undo, "editor").unwrap(),
            "file" => fs::write(&source, "later").unwrap(),
            "save" => last["tree"] = "0".repeat(40).into(),
            _ => (),
        }
        if fault != "replay" {
            fs::write(&operations, serde_json::to_vec(&receipt).unwrap()).unwrap();
            fs::write(&journal, serde_json::to_vec(&evidence).unwrap()).unwrap();
            fs::write(&latest, serde_json::to_vec(&last).unwrap()).unwrap();
        }
        let actor = Actor::new(
            StatusJournal::open(&status, 128, 16).unwrap(),
            OperationStore::open(&operations).unwrap(),
        )
        .with_backup(service.clone());
        actor.recover_backups().await.unwrap();
        if fault == "tip" {
            fs::rename(f.path("unavailable"), &history).unwrap();
        }
        let proved = matches!(fault, "inline" | "none" | "replay");
        let store = OperationStore::open(&operations).unwrap();
        assert_eq!(store.recovery_required(), !proved, "{fault}");
        if proved {
            assert_eq!(
                actor
                    .request(f.ctx.clone(), req.clone())
                    .await
                    .result
                    .unwrap(),
                reply
            );
        } else {
            assert_eq!(
                store.get(&f.ctx.client_id, &op.operation_id).unwrap().state,
                OperationState::Blocked,
                "{fault}"
            );
        }
        assert_eq!(
            fs::read_to_string(&source).unwrap(),
            if fault == "file" { "later" } else { "original" }
        );
        assert_eq!(
            fs::read_to_string(&undo).unwrap(),
            if fault == "undo" { "editor" } else { "pending" }
        );
        assert_eq!(git(&history, &["rev-list", "--count", "HEAD"]), "3");
        if fault == "file" {
            fs::write(&source, "original").unwrap();
        }
        if fault == "undo" {
            fs::write(&undo, "pending").unwrap();
        }
        if matches!(fault, "undo-inode" | "file-inode") {
            let path = if fault == "undo-inode" {
                &undo
            } else {
                &source
            };
            fs::rename(f.path("aside"), path).unwrap();
        }
    }
}

#[tokio::test]
async fn subtree_review_limits_entries_and_bytes_before_confirming_the_entire_plan() {
    let (f, service, mut s) = active(false).await;
    s.path = Some(RelativePath::from_bytes(b"drafts"));
    let root = f.path("a/Notes");
    let component = "\u{1}".repeat(180);
    let deep = format!("drafts/z{component}/{component}/{component}");
    fs::create_dir_all(root.join(&deep)).unwrap();
    let expected: Vec<_> = (0..100)
        .map(|i| format!("drafts/a{i:03}"))
        .chain((0..100).map(|i| format!("{deep}/{i:03}")))
        .collect();
    for path in &expected {
        fs::write(root.join(path), "pending").unwrap();
    }
    let mut page = service.preview_restore(&f.ctx, s.clone()).await.unwrap();
    assert_eq!(page["edits"].as_array().unwrap().len(), 100);
    let mut paths = vec![];
    let mut pages = 0;
    loop {
        pages += 1;
        assert!(serde_json::to_vec(&page).unwrap().len() <= MAX_PAGE_BYTES);
        let edits = page["edits"].as_array().unwrap();
        assert!((1..=100).contains(&edits.len()));
        paths.extend(
            edits
                .iter()
                .map(|e| e["path"]["utf8"]["path"].as_str().unwrap().to_owned()),
        );
        let Some(next) = page["next"].as_str() else {
            break;
        };
        assert!(page["preview_id"].is_null());
        let mut other = f.ctx.clone();
        other.client_id = ClientId("other".into());
        assert_eq!(
            service.restore_page(&other, &s, next),
            Err(BackupError::Stale)
        );
        assert_eq!(
            service.restore_page(&f.ctx, &s, &format!("{next}1")),
            Err(BackupError::Stale)
        );
        let mut different = s.clone();
        different.path = None;
        assert_eq!(
            service.restore_page(&f.ctx, &different, next),
            Err(BackupError::Stale)
        );
        page = service.restore_page(&f.ctx, &s, next).unwrap();
    }
    assert!(pages >= 3);
    assert_eq!(paths, expected);
    let c = Confirmation {
        category: None,
        preview_id: page["preview_id"].as_str().unwrap().into(),
        expected_revision: Revision(page["revision"].as_u64().unwrap()),
        history: false,
        access: false,
    };
    fs::write(root.join(&paths[0]), "late").unwrap();
    assert!(matches!(
        service.prepare_restore(&f.ctx, &c).await,
        Err(BackupError::Stale)
    ));
    fs::write(root.join(&paths[0]), "pending").unwrap();
    assert!(service.prepare_restore(&f.ctx, &c).await.is_ok());
}

#[tokio::test]
async fn large_subtree_recovers_one_interrupted_receipt_with_pinned_segments() {
    let (f, service, mut s) = active(false).await;
    let service = Arc::new(service);
    s.path = Some(RelativePath::from_bytes(b"drafts"));
    // Each 'z' takes four bytes in a serialized byte array. These relative
    // paths fit macOS but the combined plan alone exceeds 8 MiB.
    let z = "z".repeat(200);
    let deep = format!("drafts/{z}/{z}/{z}");
    let root = f.path("a/Notes").join(deep);
    fs::create_dir_all(&root).unwrap();
    let count = 2700;
    assert!(count * 800 * 4 > 8 * 1024 * 1024);
    for i in 0..count {
        fs::write(root.join(format!("{z}{i:04}")), "pending").unwrap();
    }
    let mut page = service.preview_restore(&f.ctx, s.clone()).await.unwrap();
    let mut seen = 0;
    loop {
        seen += page["edits"].as_array().unwrap().len();
        let Some(next) = page["next"].as_str() else {
            break;
        };
        assert!(page["preview_id"].is_null());
        page = service.restore_page(&f.ctx, &s, next).unwrap();
    }
    assert_eq!(seen, count);
    let c = Confirmation {
        category: None,
        preview_id: page["preview_id"].as_str().unwrap().into(),
        expected_revision: Revision(page["revision"].as_u64().unwrap()),
        history: false,
        access: false,
    };
    let (actor, req) = ready_confirmed(&f, service.clone(), c).await;
    let reply = actor
        .request(f.ctx.clone(), req.clone())
        .await
        .result
        .unwrap();
    let CommandResultV1::Operation(op) = &reply else {
        panic!("{reply:?}")
    };
    assert_eq!(op.state, OperationState::Succeeded, "{op:?}");
    drop(actor);
    let name = format!("state/restore-{}", op.operation_id.0);
    let journal = f.path(&format!("{name}.json"));
    let saved: Value = read_record(&journal).unwrap().unwrap();
    assert_eq!(saved["plan"]["count"], count);
    assert_eq!(saved["index"], count - 1);
    assert!(journal.metadata().unwrap().len() < 8192);
    assert_eq!(root.read_dir().unwrap().count(), 0);
    let undo = f.path(&format!("{name}.files/{}", count - 1));
    let segment = f.path(&format!("{name}.plan-1"));
    let bytes = fs::read(&segment).unwrap();
    assert!(bytes.len() < 2 * 1024 * 1024);
    let operations = f.path("runtime/operations.json");
    let status = f.path("runtime/status.json");
    let mut running: Value = read_record(&operations).unwrap().unwrap();
    running["records"][0]["operation"]["state"] = "running".into();
    running["records"][0]["operation"]["result"] = Value::Null;
    let history = f.path(&format!("state/history-{}", s.source.0));
    // Interrupt between the final save and the receipt. Recovery must prove
    // the whole plan before accepting the save and must never repeat an edit.
    for fault in ["missing", "swapped", "partial", "intact"] {
        fs::write(&operations, serde_json::to_vec(&running).unwrap()).unwrap();
        let mut evidence = saved.clone();
        match fault {
            "missing" => fs::rename(&segment, f.path("aside")).unwrap(),
            "swapped" => fs::write(
                &segment,
                fs::read(f.path(&format!("{name}.plan-0"))).unwrap(),
            )
            .unwrap(),
            "partial" => {
                evidence["phase"] = "applied".into();
                evidence["index"] = 127.into();
            }
            _ => (),
        }
        fs::write(&journal, serde_json::to_vec(&evidence).unwrap()).unwrap();
        let actor = Actor::new(
            StatusJournal::open(&status, 128, 16).unwrap(),
            OperationStore::open(&operations).unwrap(),
        )
        .with_backup(service.clone());
        actor.recover_backups().await.unwrap();
        let store = OperationStore::open(&operations).unwrap();
        assert_eq!(store.recovery_required(), fault != "intact", "{fault}");
        if fault == "missing" {
            fs::rename(f.path("aside"), &segment).unwrap();
        }
        if fault == "swapped" {
            fs::write(&segment, &bytes).unwrap();
        }
        if fault == "intact" {
            assert_eq!(
                actor
                    .request(f.ctx.clone(), req.clone())
                    .await
                    .result
                    .unwrap(),
                reply
            );
        }
        assert_eq!(fs::read(&undo).unwrap(), b"pending");
        assert_eq!(git(&history, &["rev-list", "--count", "HEAD"]), "3");
    }
}

#[tokio::test]
async fn removing_ignore_rules_cannot_publish_an_unreviewed_local_file() {
    let (f, service, mut s) = active(false).await;
    let root = f.path("a/Notes");
    let history = f.path(&format!("state/history-{}", s.source.0));
    s.path = Some(RelativePath::from_bytes(b".gitignore"));
    fs::write(root.join(".gitignore"), "private/\n").unwrap();
    let preview = service.preview_restore(&f.ctx, s.clone()).await.unwrap();
    let c = Confirmation {
        category: None,
        preview_id: preview["preview_id"].as_str().unwrap().into(),
        expected_revision: Revision(preview["revision"].as_u64().unwrap()),
        history: false,
        access: false,
    };
    fs::create_dir(root.join("private")).unwrap();
    fs::write(root.join("private/local"), "excluded").unwrap();
    assert!(service.preview_restore(&f.ctx, s).await.is_err());
    assert!(service.prepare_restore(&f.ctx, &c).await.is_err());
    assert_eq!(fs::read(root.join(".gitignore")).unwrap(), b"private/\n");
    assert_eq!(git(&history, &["rev-list", "--count", "HEAD"]), "1");
}

#[tokio::test(flavor = "current_thread")]
async fn status_responds_while_restore_scans_on_one_worker() {
    use std::time::Duration;
    const CHILD: &str = "MESH_RESTORE_SCAN_TEST";
    // Isolate scanner scratch without changing the environment of other tests.
    if std::env::var_os(CHILD).is_none() {
        let scratch = tempfile::tempdir().unwrap();
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
            .env(CHILD, "yes")
            .env("TMPDIR", scratch.path())
            .args([
                "--exact",
                "status_responds_while_restore_scans_on_one_worker",
            ])
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(60), child.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
        return;
    }
    let (f, service, mut s) = active(false).await;
    let service = Arc::new(service);
    let (actor, _) = ready(&f, service.clone(), s.clone()).await;
    let root = f.path("a/Notes");
    fs::write(root.join(".gitignore"), "*.tmp\n").unwrap();
    for i in 0..1024 {
        fs::write(root.join(format!("{i}.tmp")), b"ignored").unwrap();
    }
    fs::write(root.join("extra"), b"pending").unwrap();
    s.path = Some(RelativePath::from_bytes(b"extra"));
    // The runner lock distinguishes admission from the preceding history read.
    let scanning = |admitted: bool| {
        f.path("state/runner.lock").exists() == admitted
            && std::env::temp_dir()
                .read_dir()
                .unwrap()
                .any(|entry| entry.unwrap().path().join(".gitignore").exists())
    };
    let observe = async |admitted: bool| {
        while !scanning(admitted) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let status = actor
            .request(
                f.ctx.clone(),
                RequestV1 {
                    version: VERSION,
                    request_id: RequestId("during-scan".into()),
                    command: CommandV1::Status,
                    idempotency_key: None,
                },
            )
            .await
            .result
            .unwrap();
        assert!(matches!(status, CommandResultV1::Status(_)));
        assert!(scanning(admitted));
    };
    let preview = service.preview_restore(&f.ctx, s);
    tokio::pin!(preview);
    tokio::select! {
        () = async {
            observe(false).await; // reading the selected history
            observe(true).await; // preparing an in-place restore
        } => (),
        result = &mut preview => panic!("restore returned before status could run: {result:?}"),
    }
    assert!(preview.await.is_ok());
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn staged_precomposed_name_blocks_restore_of_decomposed_worktree_path() {
    let (f, service, mut s) = active(true).await;
    let root = f.path("a/Notes");
    git(&root, &["config", "core.precomposeunicode", "true"]);
    let name = "cafe\u{301}";
    fs::write(root.join(name), "pending").unwrap();
    git(&root, &["add", "--", name]);
    assert_eq!(
        git(&root, &["diff", "--cached", "--name-only", "-z"]),
        "café\0"
    );
    assert!(
        root.read_dir()
            .unwrap()
            .any(|e| e.unwrap().file_name() == name)
    );
    let index = fs::read(root.join(".git/index")).unwrap();
    s.path = Some(RelativePath::from_bytes(name.as_bytes()));
    assert_eq!(
        service.preview_restore(&f.ctx, s).await,
        Err(BackupError::Conflict)
    );
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    assert_eq!(fs::read(root.join(name)).unwrap(), b"pending");
}

#[tokio::test]
async fn staged_unicode_alias_protects_ancestors_and_descendants_only_at_path_boundaries() {
    for (staged, actual, blocked) in [
        ("Σ", "ς/item", true),
        ("Σ/item", "ς", true),
        ("Σ/item", "ς/i", false),
    ] {
        let (f, service, mut s) = active(true).await;
        let root = f.path("a/Notes");
        let blob = git(&root, &["hash-object", "-w", "--", "note"]);
        git(
            &root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "100644",
                &blob,
                staged,
            ],
        );
        fs::create_dir_all(root.join(actual).parent().unwrap()).unwrap();
        fs::write(root.join(actual), "pending").unwrap();
        s.path = Some(RelativePath::from_bytes(actual.as_bytes()));
        let preview = service.preview_restore(&f.ctx, s).await;
        if blocked {
            assert_eq!(preview, Err(BackupError::Conflict));
        } else {
            assert!(preview.is_ok(), "{preview:?}");
        }
    }
}

async fn read_page(f: &Fixture, actor: &Actor, command: FileCommand) -> Result<Value, BackupError> {
    let request = RequestV1 {
        version: VERSION,
        request_id: RequestId("page".into()),
        command: CommandV1::Backup(BackupCommand::Files(Box::new(command))),
        idempotency_key: None,
    };
    match actor.request(f.ctx.clone(), request).await.result.unwrap() {
        CommandResultV1::Backup(BackupReply::Files(data)) => Ok(data),
        CommandResultV1::Backup(BackupReply::Error(error)) => Err(error),
        other => panic!("{other:?}"),
    }
}

#[test]
fn status_responds_while_history_filters_on_one_worker() {
    // A queued job on the sole blocking thread marks the end of the read.
    // The async worker must still be able to respond to status meanwhile.
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(async {
            let (f, service, mut selection) = active(false).await;
            let (actor, _) = ready(&f, Arc::new(service), selection.clone()).await;
            let root = f.path("a/Notes");
            let private = f.path(&format!("state/history-{}", selection.source.0));
            let original = selection.version.take().unwrap();
            let original_tree = git(&private, &["rev-parse", "HEAD^{tree}"]);
            // Construct a deleted subtree in disposable history. None of the
            // names occur in today's scan, so filtering must check every batch.
            let old = f.path("old");
            fs::create_dir_all(old.join("folder")).unwrap();
            for i in 0..1025 {
                fs::write(old.join(format!("folder/{i}.tmp")), "hidden").unwrap();
            }
            git(
                &private,
                &["--work-tree", old.to_str().unwrap(), "add", "folder"],
            );
            let old_tree = git(&private, &["write-tree"]);
            let commit = |tree: &str, parent: &str| {
                git(
                    &private,
                    &[
                        "-c",
                        "user.name=Fixture",
                        "-c",
                        "user.email=test@localhost",
                        "commit-tree",
                        tree,
                        "-p",
                        parent,
                        "-m",
                        "fixture",
                    ],
                )
            };
            let before = commit(&old_tree, &original);
            let tip = commit(&original_tree, &before);
            git(&private, &["update-ref", "HEAD", &tip, &original]);
            fs::write(root.join(".gitignore"), "*.tmp\n").unwrap();
            selection.path = Some(RelativePath::from_bytes(b"folder"));
            // Hold the sole blocking thread until the history read owns
            // the source. This removes any dependency on disk or Git speed.
            let (release, gate) = std::sync::mpsc::channel();
            let held = tokio::task::spawn_blocking(move || {
                gate.recv_timeout(std::time::Duration::from_secs(60))
            });
            let query = read_page(
                &f,
                &actor,
                FileCommand::History {
                    selection,
                    cursor: None,
                },
            );
            tokio::pin!(query);
            let probe = fs::File::open(&root).unwrap();
            std::future::poll_fn(|cx| {
                use std::task::Poll;
                assert!(query.as_mut().poll(cx).is_pending());
                match probe.try_lock() {
                    Err(fs::TryLockError::WouldBlock) => Poll::Ready(()),
                    Ok(()) => {
                        // Explicitly unlock even if a concurrent test has
                        // forked a Git child with this file still open.
                        probe.unlock().unwrap();
                        Poll::Pending
                    }
                    Err(error) => panic!("{error}"),
                }
            })
            .await;
            let after_read = tokio::task::spawn_blocking(|| ());
            let status = actor
                .request(
                    f.ctx.clone(),
                    RequestV1 {
                        version: VERSION,
                        request_id: RequestId("during-history".into()),
                        command: CommandV1::Status,
                        idempotency_key: None,
                    },
                )
                .await
                .result
                .unwrap();
            assert!(matches!(status, CommandResultV1::Status(_)));
            release.send(()).unwrap();
            held.await.unwrap().unwrap();
            after_read.await.unwrap();
            // The complete page must now be ready on the async worker.
            let result = tokio::select! {
                biased;
                result = &mut query => result.unwrap(),
                () = std::future::ready(()) => panic!("filtering left the blocking worker before finishing"),
            };
            assert!(result["result"]["entries"].as_array().unwrap().is_empty());
        });
}

#[tokio::test]
async fn path_history_hides_excluded_changes_even_after_delete_and_offline() {
    let (f, service, mut selection) = active(false).await;
    let (actor, _) = ready(&f, Arc::new(service), selection.clone()).await;
    let owner = &f.service.owner;
    let q = CaptureQueue::new(owner.clone());
    let root = f.path("a/Notes");
    fs::create_dir(root.join("folder")).unwrap();
    fs::write(root.join("folder/public"), "first").unwrap();
    fs::write(root.join("folder/private"), "old").unwrap();
    let mixed = q.run_one(&selection.source).await.unwrap();
    fs::write(root.join("folder/private"), "changed").unwrap();
    q.run_one(&selection.source).await.unwrap();
    fs::remove_file(root.join("folder/private")).unwrap();
    fs::write(root.join(".gitignore"), "folder/private\n").unwrap();
    {
        let runner = acquire_lock(&owner.state.join("runner.lock"))
            .unwrap()
            .unwrap();
        let store = RegistryStore::new(owner.registry.clone());
        let before = store.load().unwrap();
        let mut next = before.clone();
        next.revision += 1;
        next.sources
            .get_mut(&selection.source.0)
            .unwrap()
            .source
            .exclusions
            .push(RelativePath::from_bytes(b"note"));
        owner
            .publish(&runner, next.revision, next.source_claims())
            .unwrap();
        store.commit_backups(&before, &next).unwrap();
    }
    q.run_one(&selection.source).await.unwrap();
    selection.version = None;
    for offline in [false, true] {
        if offline {
            fs::rename(&root, f.path("offline")).unwrap();
        }
        for path in ["folder/private", "note", "folder"] {
            selection.path = Some(RelativePath::from_bytes(path.as_bytes()));
            let data = read_page(
                &f,
                &actor,
                FileCommand::History {
                    selection: selection.clone(),
                    cursor: None,
                },
            )
            .await
            .unwrap();
            let entries = data["result"]["entries"].as_array().unwrap();
            if path == "folder" {
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0]["commit"], mixed.commit);
            } else {
                assert!(entries.is_empty(), "{path}: {entries:?}");
            }
        }
    }
}

#[tokio::test]
async fn history_and_compare_cursors_stay_on_the_verified_copy_and_registry_revision() {
    use meshed_daemon::{delivery::Delivery, provision::pin_local};
    use std::os::unix::fs::MetadataExt;
    let (f, service, mut selection) = active_with_copy(false, true).await;
    let owner = &f.service.owner;
    let store = RegistryStore::new(owner.registry.clone());
    let reg = store.load().unwrap();
    let service = Arc::new(service);
    let (actor, _) = ready(&f, service.clone(), selection.clone()).await;
    let first = selection.version.take().unwrap();
    selection.path = None;
    // Give both queries a second page without scanning 50 separate saves.
    {
        let _runner = acquire_lock(&owner.state.join("runner.lock"))
            .unwrap()
            .unwrap();
        let path = owner.state.join(format!("history-{}", selection.source.0));
        let tree = git(&path, &["rev-parse", "HEAD^{tree}"]);
        let mut tip = first.clone();
        for _ in 0..50 {
            tip = git(
                &path,
                &[
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=test@localhost",
                    "commit-tree",
                    &tree,
                    "-p",
                    &tip,
                    "-m",
                    "fixture",
                ],
            );
        }
        git(&path, &["update-ref", "HEAD", &tip, &first]);
    }
    for i in 0..52 {
        fs::write(f.path(&format!("a/Notes/file{i}")), "same").unwrap();
    }
    let save = CaptureQueue::new(owner.clone())
        .run_one(&selection.source)
        .await
        .unwrap();
    let delivery = Delivery::new(
        owner.clone(),
        f.service.provider.clone(),
        service.permits.clone(),
    );
    let mut targets = vec![];
    for binding in reg.bindings.values() {
        let id = &binding.binding_id;
        {
            let _runner = acquire_lock(&owner.state.join("runner.lock"))
                .unwrap()
                .unwrap();
            let permit = service.permits.try_acquire(id).unwrap().unwrap();
            let meta = fs::metadata(&binding.location.url).unwrap();
            pin_local(&owner.state, binding, (meta.dev(), meta.ino()), &permit).unwrap();
        }
        delivery.attempt(id, &save).await.unwrap();
        targets.push(id.clone());
    }
    assert_eq!(targets.len(), 2);
    let page = async |compare: bool, target: Option<usize>, cursor: Option<String>| {
        let mut selection = selection.clone();
        selection.target = target.map(|i| targets[i].clone());
        let command = if compare {
            FileCommand::Compare {
                selection,
                other: first.clone(),
                cursor,
            }
        } else {
            FileCommand::History { selection, cursor }
        };
        read_page(&f, &actor, command).await
    };
    let mut cursors = vec![];
    for compare in [false, true] {
        let a = page(compare, Some(0), None).await.unwrap();
        let b = page(compare, Some(1), None).await.unwrap();
        assert_eq!(a["result"]["entries"], b["result"]["entries"]);
        let token = a["result"]["next"].as_str().unwrap().to_owned();
        assert_eq!(
            page(compare, Some(1), Some(token.clone())).await,
            Err(BackupError::Stale)
        );
        let local = page(compare, None, None).await.unwrap();
        cursors.push((
            compare,
            token,
            local["result"]["next"].as_str().unwrap().to_owned(),
        ));
    }
    fs::write(f.path("a/Notes/newer"), "new").unwrap();
    let newer = CaptureQueue::new(owner.clone())
        .run_one(&selection.source)
        .await
        .unwrap();
    delivery.attempt(&targets[0], &newer).await.unwrap();
    for (compare, remote, local) in &cursors {
        for (target, token) in [(Some(0), remote), (None, local)] {
            let next = page(*compare, target, Some(token.clone())).await.unwrap();
            assert_eq!(next["version"]["commit"], save.commit);
            assert!(next["result"]["next"].is_null());
            assert_eq!(
                next["result"]["entries"].as_array().unwrap().len(),
                if *compare { 3 } else { 2 }
            );
            assert_eq!(
                page(*compare, target, Some(format!("{token}0"))).await,
                Err(BackupError::Stale)
            );
        }
    }
    {
        let runner = acquire_lock(&owner.state.join("runner.lock"))
            .unwrap()
            .unwrap();
        let mut next = reg.clone();
        next.revision += 1;
        owner
            .publish(&runner, next.revision, next.source_claims())
            .unwrap();
        store.commit_backups(&reg, &next).unwrap();
    }
    for (compare, token, _) in cursors {
        assert_eq!(
            page(compare, Some(0), Some(token)).await,
            Err(BackupError::Stale)
        );
    }
    // Move the entire bare repository into a different directory at the
    // same path. Even identical refs and objects do not transfer the pin.
    let path = std::path::Path::new(&reg.bindings[&targets[0].0].location.url);
    let original = f.path("former-destination");
    fs::rename(path, &original).unwrap();
    fs::create_dir(path).unwrap();
    fs::set_permissions(path, fs::metadata(&original).unwrap().permissions()).unwrap();
    for entry in fs::read_dir(&original).unwrap() {
        let entry = entry.unwrap();
        fs::rename(entry.path(), path.join(entry.file_name())).unwrap();
    }
    assert_eq!(
        page(false, Some(0), None).await.unwrap_err(),
        BackupError::IdentityMismatch
    );
    assert!(page(false, Some(1), None).await.is_ok());
}

#[tokio::test]
async fn in_place_restore_rejects_an_identical_replacement_after_review() {
    let (f, service, s) = active(false).await;
    let c = review(&f, &service, s).await;
    let note = f.path("a/Notes/note");
    fs::rename(&note, f.path("original-note")).unwrap();
    fs::write(&note, "pending").unwrap();
    assert!(matches!(
        service.prepare_restore(&f.ctx, &c).await,
        Err(BackupError::Stale)
    ));
    assert_eq!(fs::read(&note).unwrap(), b"pending");
}
