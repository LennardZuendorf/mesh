#[path = "fixtures/backup.rs"]
mod backup;

use backup::{Fixture, git};
use meshed_core::{
    acquire_lock,
    backup::history::{History, Save},
};
use meshed_daemon::{
    backup::{read_record, read_save},
    registry::RegistryStore,
    watch::{CaptureQueue, ScanCause},
};
use meshed_protocol::{
    AggregateStateV1, DeliveryResultV1, RepositoryPhaseV1, RepositoryStatusV1, RootId,
    backup::{BackupError, Change, Role, SyncStatus},
};
use std::{fs, sync::Arc, time::Duration};
use tokio::{
    sync::watch,
    time::{sleep, timeout},
};

async fn active() -> (Fixture, RootId, Arc<CaptureQueue>, Actor) {
    enrolled(|f| f.add("a")).await
}

// Actor-driven tests require incoming consent. The standalone capture queue
// above exercises the earlier local-only format without a delivery worker.
async fn active_sync(copy: bool) -> (Fixture, RootId, Arc<Actor>) {
    let (f, id, _, actor) = enrolled(|f| {
        let mut destinations = vec![f.destination("a", Role::Primary)];
        if copy {
            destinations.push(f.destination("copy", Role::Copy));
        }
        Change::Synchronize {
            label: "Notes".into(),
            path: f.path("a/Notes").to_str().unwrap().into(),
            exclusions: vec![],
            destinations,
        }
    })
    .await;
    (f, id, Arc::new(actor))
}

async fn enrolled(
    change: impl FnOnce(&Fixture) -> Change,
) -> (Fixture, RootId, Arc<CaptureQueue>, Actor) {
    let f = Fixture::new();
    fs::write(f.path("a/Notes/file"), b"first").unwrap();
    let actor = fixture_actor(&f);
    actor
        .reconcile_registry(&f.service.registry().unwrap())
        .await
        .unwrap();
    let request = |command, key| RequestV1 {
        version: VERSION,
        request_id: RequestId("activate".into()),
        command: CommandV1::Backup(command),
        idempotency_key: key,
    };
    let add = change(&f);
    let preview = actor
        .request(f.ctx.clone(), request(BackupCommand::Preview(add), None))
        .await
        .result
        .unwrap();
    let CommandResultV1::Backup(BackupReply::Preview(p)) = preview else {
        panic!("{preview:?}");
    };
    let id = p.sources[0].source_id.clone();
    let confirm = BackupCommand::Confirm(Confirmation {
        category: Some(meshed_protocol::backup::ConfirmationCategory::Folder),
        preview_id: p.preview_id,
        expected_revision: p.revision,
        access: true,
        history: true,
    });
    let op = actor
        .request(
            f.ctx.clone(),
            request(
                confirm,
                Some(meshed_protocol::IdempotencyKey("enable".into())),
            ),
        )
        .await
        .result
        .unwrap();
    assert!(
        matches!(op,CommandResultV1::Operation(op) if op.state == meshed_protocol::OperationState::Succeeded)
    );
    let queue = Arc::new(CaptureQueue::new(f.service.owner.clone()));
    (f, id, queue, actor)
}

#[test]
fn subscription_reports_live_capture_and_push_before_verification() {
    use meshed_protocol::{AggregateStateV1, RepositoryPhaseV1 as Phase, ServerFrameV1};
    use std::os::unix::fs::PermissionsExt;
    tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build().unwrap().block_on(async {
            let (f, _, actor) = active_sync(false).await;
            let hook = f.path("storage/a/hooks/post-receive");
            fs::write(&hook, "#!/bin/sh\ncat > received\nn=0\nuntil test -f release; do n=$((n+1)); test \"$n\" -lt 400 || exit 1; sleep 0.05; done\n").unwrap();
            fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();
            let mut events = actor.subscribe(f.ctx.clone(), None).await.unwrap();
            // Hold the sole blocking thread so the inventory scan cannot finish.
            let (release, gate) = std::sync::mpsc::channel::<()>();
            let blocker = tokio::task::spawn_blocking(move || gate.recv_timeout(Duration::from_secs(15)));
            let (stop, rx) = watch::channel(false);
            let worker = tokio::spawn(actor.clone().run_backups(rx));
            let mut release = Some(release);
            let mut saw_push = false;
            timeout(Duration::from_secs(12), async {
                loop {
                    let Some(ServerFrameV1::Event(event)) = events.recv().await else { panic!("subscription ended") };
                    let row = &event.status.repositories[0];
                    match row.phase {
                        Phase::Committing => {
                            assert!(row.backup.as_ref().unwrap().pending);
                            if let Some(tx) = release.take() { tx.send(()).unwrap(); }
                        }
                        Phase::Pushing => {
                            assert!(release.is_none());
                            assert!(row.destinations[0].last_verified_sha.is_none());
                            while !f.path("storage/a/received").exists() {
                                sleep(Duration::from_millis(10)).await;
                            }
                            fs::write(f.path("storage/a/release"), []).unwrap();
                            saw_push = true;
                        }
                        Phase::Idle if row.state == AggregateStateV1::Synchronized => {
                            assert!(saw_push);
                            break;
                        }
                        _ => {}
                    }
                }
            }).await.unwrap();
            stop.send(true).unwrap();
            blocker.await.unwrap().unwrap();
            worker.await.unwrap().unwrap();
        });
}

#[tokio::test]
async fn journal_failure_cannot_serve_last_verified_status() {
    let (f, _, actor) = active_sync(false).await;
    let status = || {
        actor.request(
            f.ctx.clone(),
            RequestV1 {
                version: VERSION,
                request_id: RequestId("read-status".into()),
                command: CommandV1::Status,
                idempotency_key: None,
            },
        )
    };
    let (_stop, rx) = watch::channel(false);
    let worker = tokio::spawn(actor.clone().run_backups(rx));
    timeout(Duration::from_secs(30), async {
        loop {
            let CommandResultV1::Status(snapshot) = status().await.result.unwrap() else {
                panic!()
            };
            if snapshot.aggregate == meshed_protocol::AggregateStateV1::Synchronized {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    let journal = f.path("runtime/status.json");
    fs::rename(&journal, f.path("runtime/last-good")).unwrap();
    fs::create_dir(journal).unwrap();
    fs::write(f.path("a/Notes/file"), b"new draft").unwrap();
    let outcome = timeout(Duration::from_secs(15), worker)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(outcome, Err(meshed_protocol::ApiErrorV1::Internal));
    assert_eq!(
        status().await.result,
        Err(meshed_protocol::ApiErrorV1::Internal)
    );
}

// Restart the scanner for each step. Make changes to the simulated storage
// only after the previous worker has relinquished both leases.
async fn scan_until(
    f: &Fixture,
    actor: &Arc<Actor>,
    ready: impl Fn(&RepositoryStatusV1) -> bool,
) -> RepositoryStatusV1 {
    let (stop, rx) = watch::channel(false);
    let worker = tokio::spawn(actor.clone().run_backups(rx));
    let row = timeout(Duration::from_secs(30), async {
        loop {
            let result = actor
                .request(
                    f.ctx.clone(),
                    RequestV1 {
                        version: VERSION,
                        request_id: RequestId("read-status".into()),
                        command: CommandV1::Status,
                        idempotency_key: None,
                    },
                )
                .await
                .result
                .unwrap();
            let CommandResultV1::Status(snapshot) = result else {
                panic!()
            };
            let row = &snapshot.repositories[0];
            if row.phase == RepositoryPhaseV1::Idle && ready(row) {
                break row.clone();
            }
            assert!(
                !worker.is_finished(),
                "scanner exited before publishing status"
            );
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("scanner did not publish the expected result");
    stop.send(true).unwrap();
    timeout(Duration::from_secs(10), worker)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    row
}

#[tokio::test]
async fn broken_destination_record_is_local_to_its_binding_in_either_order() {
    for damaged in [0, 1] {
        let (f, id, actor) = active_sync(true).await;
        let reg = f.service.registry().unwrap();
        let order = reg.sync_targets(&id).unwrap();
        let bad = &reg.bindings[&order[damaged].0];
        let good = &reg.bindings[&order[1 - damaged].0];
        let initial = scan_until(&f, &actor, |row| {
            row.state == AggregateStateV1::Synchronized
        })
        .await;
        let committed = initial.backup.unwrap();
        let commit = committed.commit.unwrap();
        assert!(committed.pending_save.is_none());
        let record = f.path(&format!("state/attempt-{}.json", bad.binding_id.0));
        fs::write(&record, b"{").unwrap();
        fs::write(f.path("a/Notes/file"), b"second").unwrap();
        fs::write(f.path("a/Notes/too-large"), [0; 1025]).unwrap();
        let row = scan_until(&f, &actor, |row| {
            let local = row.backup.as_ref().unwrap();
            local.problem == Some(BackupError::Invalid) && local.pending_save.is_some()
        })
        .await;
        assert_eq!(row.state, AggregateStateV1::Blocked);
        let local = row.backup.as_ref().unwrap();
        assert_eq!(local.sync, Some(SyncStatus::Pending));
        assert!(local.pending);
        assert_eq!(local.commit.as_ref(), Some(&commit));
        assert_eq!(local.saved_at, committed.saved_at);
        assert_eq!(local.held, 0);
        let capture = local.pending_save.as_ref().unwrap();
        assert_eq!(capture.held, Some(1));
        assert_ne!(capture.version, commit);
        let dest = |b: &meshed_protocol::backup::Binding| {
            row.destinations
                .iter()
                .find(|d| d.target_id == b.binding_id)
                .unwrap()
        };
        assert_eq!(dest(bad).latest_result, DeliveryResultV1::Blocked);
        assert!(dest(bad).reason.is_some());
        assert!(dest(bad).last_verified_sha.is_none());
        assert_eq!(dest(good).latest_result, DeliveryResultV1::Delivered);
        assert_eq!(dest(good).last_verified_sha.as_ref(), Some(&commit));
        // A corrupt required input blocks every new commit and send, while
        // the unaffected destination retains its own prior verified receipt.
        assert_eq!(fs::read(record).unwrap(), b"{");
        assert_eq!(
            git(
                &f.path(&format!("state/history-{}", id.0)),
                &["rev-parse", "HEAD"]
            ),
            commit
        );
        for b in [bad, good] {
            assert_eq!(
                git(
                    std::path::Path::new(&b.location.url),
                    &["rev-parse", &b.device_ref]
                ),
                commit
            );
        }
    }
}

async fn wait_tip(queue: &CaptureQueue, id: &RootId, previous: Option<&str>) -> String {
    timeout(Duration::from_secs(10), async {
        loop {
            let status = queue.status(id);
            if let Some(tip) = status.tip
                && Some(tip.as_str()) != previous
                && !status.pending
            {
                return tip;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("capture failed to converge")
}

#[tokio::test]
async fn dropped_event_rescan() {
    let (f, id, q, actor) = active().await;
    let first = q.run_one(&id).await.unwrap();
    fs::write(f.path("a/Notes/.gitignore"), b"private\n").unwrap();
    fs::write(f.path("a/Notes/private"), b"ignored").unwrap();
    fs::write(f.path("a/Notes/large"), [0; 1025]).unwrap();
    fs::write(f.path("a/Notes/file"), b"second").unwrap();
    q.signal(id.clone(), ScanCause::Overflow);
    let second = q.run_one(&id).await.unwrap();
    assert_ne!(first.commit, second.commit);
    let save: Save = read_record(&f.path(&format!("state/save-{}.json", id.0)))
        .unwrap()
        .unwrap();
    let summary = read_save(&f.path("state"), &id).unwrap().unwrap();
    assert_eq!(summary.held, 1);
    assert_eq!(summary.excluded, Some(1));
    assert_eq!(save.commit, second.commit);
    assert_eq!(second.held.len(), 1);
    let page = issues(&f, &actor, &id, None).await.unwrap();
    let rows = &page["result"]["entries"];
    assert_eq!(rows[0]["path"]["utf8"]["path"], "large");
    assert_eq!(rows[0]["reason"], "oversized");
    assert_eq!(rows[0]["held"], true);
    assert_eq!(rows[1]["path"]["utf8"]["path"], "private");
    assert_eq!(rows[1]["reason"], "ignored");
    assert_eq!(rows[1]["held"], false);
    assert_eq!(q.status(&id).excluded, Some(1));
    assert!(!q.status(&id).pending);
}

#[tokio::test]
async fn wake_and_restart() {
    let (f, id, q, _) = active().await;
    let first = q.run_one(&id).await.unwrap();
    q.signal(id.clone(), ScanCause::Wake);
    assert_eq!(q.run_one(&id).await.unwrap().commit, first.commit);
    let restarted = Arc::new(CaptureQueue::new(f.service.owner.clone()));
    let (tx, rx) = watch::channel(false);
    let task = tokio::spawn(restarted.clone().run(rx));
    assert_eq!(wait_tip(&restarted, &id, None).await, first.commit);
    tx.send(true).unwrap();
    task.await.unwrap();
    let path = f.path(&format!("state/history-{}", id.0));
    assert_eq!(git(&path, &["rev-list", "--count", "HEAD"]), "1");
}

#[tokio::test(start_paused = true)]
async fn slow_capture_does_not_send_overdue_sources_to_the_back_of_the_queue() {
    let f = Fixture::new();
    let q = CaptureQueue::new(f.service.owner.clone());
    let slow = RootId("a".into());
    let waiting = RootId("b".into());
    q.signal(waiting.clone(), ScanCause::Startup);
    let first = q.due(&waiting).unwrap();

    // A is being captured while B is waiting. The next registry pass
    // signals A first, after the 15 minute reconciliation interval.
    tokio::time::advance(Duration::from_secs(901)).await;
    q.signal(slow.clone(), ScanCause::Periodic);
    tokio::time::advance(Duration::from_millis(1)).await;
    q.signal(waiting.clone(), ScanCause::Periodic);
    assert_eq!(q.due(&waiting), Some(first));
    assert!(q.due(&waiting) < q.due(&slow));
}

#[tokio::test(start_paused = true)]
async fn event_storm() {
    let f = Fixture::new();
    let q = CaptureQueue::new(f.service.owner.clone());
    let id = RootId("source".into());
    let start = tokio::time::Instant::now();
    for _ in 0..50 {
        q.signal(id.clone(), ScanCause::Change);
        tokio::time::advance(Duration::from_millis(100)).await;
    }
    assert_eq!(q.due(&id), Some(start + Duration::from_secs(5)));
    q.signal(id.clone(), ScanCause::WatcherError);
    assert!(q.due(&id).unwrap() <= tokio::time::Instant::now());
}

#[tokio::test]
async fn missing_root() {
    let (f, id, q, _) = active().await;
    let first = q.run_one(&id).await.unwrap();
    fs::rename(f.path("a/Notes"), f.path("moved")).unwrap();
    assert!(q.run_one(&id).await.is_err());
    fs::create_dir(f.path("a/Notes")).unwrap();
    assert!(q.run_one(&id).await.is_err());
    assert!(q.status(&id).error.is_some());
    let path = f.path(&format!("state/history-{}", id.0));
    assert_eq!(
        History::new(path).tip().await.unwrap().as_ref(),
        Some(&first.commit)
    );
}

#[tokio::test]
async fn real_change_captured_after_busy_runner() {
    let (f, id, q, _) = active().await;
    let (tx, rx) = watch::channel(false);
    let task = tokio::spawn(q.clone().run(rx));
    let first = wait_tip(&q, &id, None).await;
    let runner = acquire_lock(&f.path("state/runner.lock")).unwrap().unwrap();
    fs::write(f.path("a/Notes/file"), b"after event").unwrap();
    timeout(Duration::from_secs(8), async {
        while q.status(&id).error != Some(BackupError::Conflict) {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("no native event");
    drop(runner);
    let next = wait_tip(&q, &id, Some(&first)).await;
    tx.send(true).unwrap();
    task.await.unwrap();
    let path = f.path(&format!("state/history-{}", id.0));
    assert_eq!(
        git(&path, &["show", &format!("{next}:file")]),
        "after event"
    );
    assert_eq!(git(&path, &["rev-list", "--count", "HEAD"]), "2");
}

#[tokio::test]
async fn events_during_capture_stay_pending() {
    let (_f, id, q, _) = active().await;
    let save = q.run_one(&id);
    tokio::pin!(save);
    // Poll until the first Git child yields. Admission has consumed old events.
    tokio::select! {
        biased;
        _=&mut save=>panic!("expected asynchronous capture"),
        _=tokio::task::yield_now()=>{},
    }
    assert!(q.status(&id).pending);
    q.signal(id.clone(), ScanCause::Change);
    let first = save.await.unwrap();
    assert!(q.status(&id).pending);
    let second = q.run_one(&id).await.unwrap();
    assert_eq!(second.commit, first.commit);
    assert!(!q.status(&id).pending);
}

#[tokio::test]
async fn resume_reconciles_without_a_new_event() {
    let (f, id, q, _) = active().await;
    let pause = |value: bool| {
        let owner = &f.service.owner;
        let runner = acquire_lock(&owner.state.join("runner.lock"))
            .unwrap()
            .unwrap();
        let store = RegistryStore::new(owner.registry.clone());
        let before = store.load().unwrap();
        let mut after = before.clone();
        after.revision += 1;
        after.sources.get_mut(&id.0).unwrap().source.paused = value;
        owner
            .publish(&runner, after.revision, after.source_claims())
            .unwrap();
        store.commit_backups(&before, &after).unwrap();
    };
    pause(true);
    assert!(q.run_one(&id).await.is_err());
    let (tx, rx) = watch::channel(false);
    let task = tokio::spawn(q.clone().run(rx));
    timeout(Duration::from_secs(5), async {
        while q.status(&id).error.is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let path = f.path(&format!("state/history-{}", id.0));
    assert!(History::new(path).tip().await.unwrap().is_none());
    pause(false);
    wait_tip(&q, &id, None).await;
    tx.send(true).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn large_held_inventory_keeps_eligible_changes_deliverable() {
    let (f, id, q, actor) = active().await;
    let root = f.path("a/Notes");
    let prefix = "x".repeat(220);
    for n in 0..9600 {
        fs::File::create(root.join(format!("{prefix}-{n}")))
            .unwrap()
            .set_len(1025)
            .unwrap();
    }
    let save = q.run_one(&id).await.unwrap();
    assert_eq!(save.held.len(), 9600);
    assert!(serde_json::to_vec(&save).unwrap().len() > 8 * 1024 * 1024);
    let summary = f.path(&format!("state/save-{}.json", id.0));
    assert!(summary.metadata().unwrap().len() < 1024);
    let stored: Save = read_record(&summary).unwrap().unwrap();
    assert_eq!(stored.commit, save.commit);
    let registry = f.service.registry().unwrap();
    let binding = registry.bindings.values().next().unwrap();
    let delivery = meshed_daemon::delivery::Delivery::new(
        f.service.owner.clone(),
        f.service.provider.clone(),
        Default::default(),
    );
    let receipt = delivery
        .attempt(&binding.binding_id, &stored)
        .await
        .unwrap();
    assert_eq!(receipt.commit, save.commit);
    assert_eq!(
        git(
            &f.path("storage/a"),
            &["show", &format!("{}:file", binding.device_ref)]
        ),
        "first"
    );
    let mut cursor = None;
    let mut count = 0;
    loop {
        let page = issues(&f, &actor, &id, cursor).await.unwrap();
        assert_eq!(page["result"]["held"], 9600);
        let entries = page["result"]["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 100);
        count += entries.len();
        cursor = page["result"]["next"].as_str().map(String::from);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(count, save.held.len());
}

use meshed_daemon::{
    activation::Activation,
    actor::{Actor, initial_snapshot},
    ipc::Handler,
    operations::OperationStore,
    status::StatusJournal,
};
use meshed_protocol::{
    CommandResultV1, CommandV1, RequestId, RequestV1, VERSION,
    backup::{BackupCommand, BackupReply, Confirmation, FileCommand, MAX_PAGE_BYTES},
};

fn fixture_actor(f: &Fixture) -> Actor {
    let registry = f.service.registry().unwrap();
    Actor::new(
        StatusJournal::create(
            &f.path("runtime/status.json"),
            initial_snapshot(&registry),
            128,
            16,
        )
        .unwrap(),
        OperationStore::create(&f.path("runtime/operations.json")).unwrap(),
    )
    .with_backup(Arc::new(Activation::new(
        f.service.owner.clone(),
        f.service.provider.clone(),
    )))
}

async fn issues(
    f: &Fixture,
    actor: &Actor,
    id: &RootId,
    cursor: Option<String>,
) -> Result<serde_json::Value, BackupError> {
    read_files(
        f,
        actor,
        FileCommand::Issues {
            source: id.clone(),
            cursor,
        },
    )
    .await
}

async fn read_files(
    f: &Fixture,
    actor: &Actor,
    command: FileCommand,
) -> Result<serde_json::Value, BackupError> {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let key = matches!(
        &command,
        FileCommand::Extract { .. } | FileCommand::Export { .. }
    )
    .then(|| {
        meshed_protocol::IdempotencyKey(format!(
            "out-{}",
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ))
    });
    let request = RequestV1 {
        version: VERSION,
        request_id: RequestId("read-files".into()),
        command: CommandV1::Backup(BackupCommand::Files(Box::new(command))),
        idempotency_key: key,
    };
    match actor.request(f.ctx.clone(), request).await.result.unwrap() {
        CommandResultV1::Backup(BackupReply::Files(data)) => {
            assert!(serde_json::to_vec(&data).unwrap().len() <= MAX_PAGE_BYTES);
            Ok(data)
        }
        CommandResultV1::Backup(BackupReply::Error(error)) => Err(error),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn stale_issue_page_when_held_files_change_without_a_new_commit() {
    let (f, id, q, actor) = active().await;
    let root = f.path("a/Notes");
    for n in 0..101 {
        fs::write(root.join(format!("held-{n}")), [0; 1025]).unwrap();
    }
    let first = q.run_one(&id).await.unwrap();
    let page = issues(&f, &actor, &id, None).await.unwrap();
    let cursor = page["result"]["next"].as_str().unwrap();
    let wrong = format!("9999-{}", cursor.split_once('-').unwrap().1);
    assert_eq!(
        issues(&f, &actor, &id, Some(wrong)).await,
        Err(BackupError::Stale)
    );
    let invalid = format!("{}-1", cursor.rsplit_once('-').unwrap().0);
    assert_eq!(
        issues(&f, &actor, &id, Some(invalid)).await,
        Err(BackupError::Stale)
    );
    fs::remove_file(root.join("held-0")).unwrap();
    assert_eq!(q.run_one(&id).await.unwrap().commit, first.commit);
    assert_eq!(
        issues(&f, &actor, &id, Some(cursor.into())).await,
        Err(BackupError::Stale)
    );
    let changed = issues(&f, &actor, &id, None).await.unwrap();
    assert_eq!(changed["result"]["held"], 100);
    assert!(changed["result"]["next"].is_null());
}

#[tokio::test]
async fn issue_pages_bound_bytes_even_for_escaped_paths() {
    let (f, id, q, actor) = active().await;
    let component = "\u{1}".repeat(220);
    let root = f
        .path("a/Notes")
        .join(&component)
        .join(&component)
        .join(&component);
    fs::create_dir_all(&root).unwrap();
    for n in 0..96 {
        fs::write(root.join(format!("held-{n}")), [0; 1025]).unwrap();
    }
    q.run_one(&id).await.unwrap();
    let page = issues(&f, &actor, &id, None).await.unwrap();
    let cursor = page["result"]["next"].as_str().unwrap();
    let next = issues(&f, &actor, &id, Some(cursor.into())).await.unwrap();
    let first = page["result"]["entries"].as_array().unwrap();
    let second = next["result"]["entries"].as_array().unwrap();
    assert_eq!(first.len() + second.len(), 96);
    assert_ne!(first.last(), second.first());
    assert!(next["result"]["next"].is_null());
}

#[tokio::test]
async fn missing_source_recovers_only_to_new_output_with_latest_exclusions() {
    use meshed_protocol::backup::Selection;
    let (f, id, q, actor) = active().await;
    let root = f.path("a/Notes");
    fs::write(root.join("private"), "old secret").unwrap();
    let first = q.run_one(&id).await.unwrap();
    fs::remove_file(root.join("private")).unwrap();
    fs::write(root.join(".gitignore"), "private\n").unwrap();
    let latest = q.run_one(&id).await.unwrap();
    fs::rename(&root, f.path("offline")).unwrap();
    let selection = Selection {
        source: id.clone(),
        target: None,
        version: Some(first.commit),
        path: None,
    };
    let history = || FileCommand::History {
        selection: selection.clone(),
        cursor: None,
    };
    let extract = |p: &str| FileCommand::Extract {
        selection: selection.clone(),
        directory: f.path(p).to_str().unwrap().into(),
    };
    read_files(&f, &actor, history()).await.unwrap();
    let changes = read_files(
        &f,
        &actor,
        FileCommand::Compare {
            selection: selection.clone(),
            other: latest.commit,
            cursor: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(changes["result"]["entries"].as_array().unwrap().len(), 1);
    assert!(
        read_files(&f, &actor, FileCommand::PreviewRestore(selection.clone()))
            .await
            .is_err()
    );
    assert!(read_files(&f, &actor, extract("a/Notes")).await.is_err());
    assert!(!root.exists());
    read_files(&f, &actor, extract("out")).await.unwrap();
    assert_eq!(fs::read(f.path("out/file")).unwrap(), b"first");
    assert!(!f.path("out/private").exists());
    assert!(read_files(&f, &actor, extract("out")).await.is_err());
    fs::create_dir(&root).unwrap();
    assert!(read_files(&f, &actor, history()).await.is_err());
    fs::remove_dir(&root).unwrap();
    std::os::unix::fs::symlink(f.path("absent"), &root).unwrap();
    assert!(read_files(&f, &actor, history()).await.is_err());
    fs::remove_file(&root).unwrap();
    let summary = f.path(&format!("state/save-{}.json", id.0));
    let record: serde_json::Value = serde_json::from_slice(&fs::read(&summary).unwrap()).unwrap();
    let slot = u8::from(record["slot"].as_bool().unwrap());
    let policy = f.path(&format!("state/policy-{}-{slot}", id.0));
    // This is a valid, empty policy. Its digest must fail even though there
    // are no currently excluded files in the saved inventory.
    fs::write(policy, [0, 0]).unwrap();
    assert_eq!(
        read_files(&f, &actor, extract("leaked")).await,
        Err(BackupError::Unverified)
    );
    assert!(!f.path("leaked").exists());
    fs::remove_file(summary).unwrap();
    assert_eq!(
        read_files(&f, &actor, history()).await,
        Err(BackupError::Unavailable)
    );
}

#[tokio::test]
async fn failed_scan_preserves_pending_bytes_and_blocks_publication_until_revalidated() {
    let (f, id, actor) = active_sync(false).await;
    let remote = f.path("storage/a");
    let offline = f.path("disconnected");
    let history = f.path(&format!("state/history-{}", id.0));
    let pending = || {
        let path = f.path(&format!("state/sync-{}.json", id.0));
        let record: serde_json::Value = read_record(&path).unwrap().unwrap();
        record["pending"].as_str().unwrap().to_string()
    };
    fs::write(f.path("a/Notes/too-large"), [0; 1025]).unwrap();
    fs::rename(&remote, &offline).unwrap();
    let row = scan_until(&f, &actor, |row| {
        let local = row.backup.as_ref().unwrap();
        local.sync == Some(SyncStatus::Pending) && local.problem.is_some()
    })
    .await;
    let local = row.backup.unwrap();
    assert!(local.commit.is_none() && local.saved_at.is_none());
    assert_eq!(local.held, 0);
    let first = local.pending_save.unwrap();
    assert_eq!(first.held, Some(1));
    assert!(first.saved_at.unwrap() > 0);
    let version = &first.version;
    let evidence: serde_json::Value =
        read_record(&f.path(&format!("state/sync-save-{version}.json")))
            .unwrap()
            .unwrap();
    assert_eq!(first.saved_at, evidence["saved_at"].as_u64());
    let saved = pending();
    assert_eq!(evidence["tree"], saved);
    drop(actor);
    let actor = Arc::new(
        Actor::new(
            // Rebuild status from capture evidence, without the prior snapshot.
            StatusJournal::create(
                &f.path("runtime/restarted-status.json"),
                initial_snapshot(&f.service.registry().unwrap()),
                128,
                16,
            )
            .unwrap(),
            OperationStore::open(&f.path("runtime/operations.json")).unwrap(),
        )
        .with_backup(Arc::new(Activation::new(
            f.service.owner.clone(),
            f.service.provider.clone(),
        ))),
    );
    let restarted = scan_until(&f, &actor, |row| {
        let local = row.backup.as_ref().unwrap();
        local.sync == Some(SyncStatus::Pending) && local.problem.is_some()
    })
    .await;
    assert_eq!(
        restarted.backup.unwrap().pending_save.as_ref(),
        Some(&first)
    );
    assert_eq!(git(&history, &["show", &format!("{saved}:file")]), "first");
    fs::write(f.path("a/Notes/file"), "later edit").unwrap();
    fs::create_dir_all(f.path("a/Notes/nested/.git")).unwrap();
    fs::rename(&offline, &remote).unwrap();
    let blocked = scan_until(&f, &actor, |row| {
        row.backup.as_ref().unwrap().problem == Some(BackupError::UnsafePath)
    })
    .await;
    assert_eq!(blocked.state, AggregateStateV1::Blocked);
    let local = blocked.backup.unwrap();
    assert!(local.pending && local.commit.is_none() && local.saved_at.is_none());
    assert_eq!(local.pending_save, Some(first));
    assert!(blocked.destinations[0].last_verified_sha.is_none());
    assert_eq!(pending(), saved);
    assert!(History::new(&history).tip().await.unwrap().is_none());
    assert!(git(&remote, &["for-each-ref"]).is_empty());

    fs::rename(f.path("a/Notes/nested"), f.path("outside")).unwrap();
    fs::remove_file(f.path("a/Notes/too-large")).unwrap();
    let healthy = scan_until(&f, &actor, |row| {
        row.state == AggregateStateV1::Synchronized
    })
    .await;
    let local = healthy.backup.unwrap();
    assert!(local.pending_save.is_none());
    let current = local.commit.unwrap();
    assert_eq!(
        healthy.destinations[0].last_verified_sha.as_ref(),
        Some(&current)
    );
    assert_eq!(git(&remote, &["rev-parse", "refs/heads/main"]), current);
    assert_eq!(git(&remote, &["show", "main:file"]), "later edit");
    assert_eq!(git(&remote, &["rev-list", "--count", "main"]), "1");
    assert_eq!(git(&history, &["show", &format!("{saved}:file")]), "first");
}

#[tokio::test]
async fn output_receipts_replay_the_same_version_and_never_repeat_publication() {
    use meshed_protocol::{ApiErrorV1, IdempotencyKey, backup::Selection};
    let (f, id, queue, actor) = active().await;
    queue.run_one(&id).await.unwrap();
    let extract = |p: &str| FileCommand::Extract {
        selection: Selection {
            source: id.clone(),
            target: None,
            version: None,
            path: None,
        },
        directory: f.path(p).display().to_string(),
    };
    let request = |command| RequestV1 {
        version: VERSION,
        request_id: RequestId("read-files".into()),
        command: CommandV1::Backup(BackupCommand::Files(Box::new(command))),
        idempotency_key: Some(IdempotencyKey("output".into())),
    };
    let first = actor
        .request(f.ctx.clone(), request(extract("out")))
        .await
        .result
        .unwrap();
    assert!(matches!(
        first,
        CommandResultV1::Backup(BackupReply::Files(_))
    ));
    fs::rename(f.path("out"), f.path("moved")).unwrap();
    fs::write(f.path("a/Notes/file"), "next").unwrap();
    queue.run_one(&id).await.unwrap();
    let replay = actor
        .request(f.ctx.clone(), request(extract("out")))
        .await
        .result
        .unwrap();
    assert_eq!(replay, first);
    assert!(!f.path("out").exists());
    assert_eq!(fs::read(f.path("moved/file")).unwrap(), b"first");
    assert_eq!(
        actor
            .request(f.ctx.clone(), request(extract("other")))
            .await
            .result,
        Err(ApiErrorV1::IdempotencyConflict)
    );
    assert!(!f.path("other").exists());
}

#[tokio::test]
async fn empty_completed_sync_has_no_pending_save_or_publication() {
    let (f, id, actor) = active_sync(false).await;
    fs::remove_file(f.path("a/Notes/file")).unwrap();
    let marker = f.path(&format!("state/sync-{}.json", id.0));
    let row = scan_until(&f, &actor, |row| {
        let local = row.backup.as_ref().unwrap();
        marker.is_file() && !local.pending && local.sync == Some(SyncStatus::Idle)
    })
    .await;
    let local = row.backup.unwrap();
    assert!(local.commit.is_none());
    assert!(local.pending_save.is_none());
    assert!(local.problem.is_none());
    assert_eq!(
        row.destinations[0].latest_result,
        DeliveryResultV1::NotAttempted
    );
    assert!(git(&f.path("storage/a"), &["for-each-ref"]).is_empty());
}
