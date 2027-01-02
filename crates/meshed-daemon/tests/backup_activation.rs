use meshed_daemon::activation::BindingPermits;
use meshed_protocol::TargetId;
#[test]
fn busy_binding_defers_detach() {
    let locks = BindingPermits::default();
    let a = TargetId("a".into());
    let b = TargetId("b".into());
    let active = locks.try_acquire(&a).unwrap().unwrap();
    assert!(active.matches(&a));
    assert!(!active.matches(&b));
    assert!(locks.try_acquire(&a).unwrap().is_none());
    assert!(locks.try_acquire(&b).unwrap().is_some());
    drop(active);
    assert!(locks.try_acquire(&a).unwrap().is_some());
}
#[path = "fixtures/backup.rs"]
mod fixture;
use fixture::Fixture;
use meshed_daemon::{
    actor::{Actor, initial_snapshot},
    ipc::Handler,
    operations::OperationStore,
    status::StatusJournal,
};
use meshed_protocol::{
    ApiErrorV1, CommandResultV1, CommandV1, IdempotencyKey, OperationState, RequestId, RequestV1,
    VERSION, backup::*,
};
use std::sync::Arc;
async fn start(f: &Fixture) -> Actor {
    let reg = f.service.registry().unwrap();
    let journal = StatusJournal::create(
        &f.path("runtime/status.json"),
        initial_snapshot(&reg),
        128,
        16,
    )
    .unwrap();
    let ops = OperationStore::create(&f.path("runtime/operations.json")).unwrap();
    let actor =
        Actor::new(journal, ops).with_backup(Arc::new(meshed_daemon::activation::Activation::new(
            f.service.owner.clone(),
            f.service.provider.clone(),
        )));
    actor.reconcile_registry(&reg).await.unwrap();
    actor
}
async fn command(
    f: &Fixture,
    a: &Actor,
    c: BackupCommand,
    key: Option<&str>,
) -> Result<CommandResultV1, ApiErrorV1> {
    a.request(
        f.ctx.clone(),
        RequestV1 {
            version: VERSION,
            request_id: RequestId("test".into()),
            command: CommandV1::Backup(c),
            idempotency_key: key.map(|k| IdempotencyKey(k.into())),
        },
    )
    .await
    .result
}
async fn prepare(f: &Fixture, a: &Actor, change: Change) -> (Preview, BackupCommand) {
    let category = change.category();
    let result = command(f, a, BackupCommand::Preview(change), None)
        .await
        .unwrap();
    let CommandResultV1::Backup(BackupReply::Preview(p)) = result else {
        panic!("{result:?}")
    };
    let c = BackupCommand::Confirm(Confirmation {
        category: Some(category),
        preview_id: p.preview_id.clone(),
        expected_revision: p.revision,
        access: true,
        history: true,
    });
    (*p, c)
}
#[tokio::test]
async fn client_key_payload_replay() {
    let f = Fixture::new();
    let a = start(&f).await;
    let (p, c) = prepare(&f, &a, f.add("a")).await;
    let first = command(&f, &a, c.clone(), Some("key")).await.unwrap();
    assert!(
        matches!(&first,CommandResultV1::Operation(op) if op.state==OperationState::Succeeded),
        "{first:?}"
    );
    assert_eq!(
        command(&f, &a, c.clone(), Some("key")).await.unwrap(),
        first
    );
    let BackupCommand::Confirm(mut bad) = c else {
        unreachable!()
    };
    bad.access = false;
    assert_eq!(
        command(&f, &a, BackupCommand::Confirm(bad), Some("key"))
            .await
            .unwrap_err(),
        ApiErrorV1::IdempotencyConflict
    );
    let reg = f.service.registry().unwrap();
    assert_eq!(reg.sources.len(), 1);
    assert!(!reg.sources[&p.sources[0].source_id.0].paused);
    assert!(!f.path("a/Notes/.git").exists());
}
#[tokio::test]
async fn confirm_changed_scope() {
    let f = Fixture::new();
    let a = start(&f).await;
    let (_, c) = prepare(&f, &a, f.add("a")).await;
    std::fs::write(f.path("a/Notes/new"), "new").unwrap();
    assert!(matches!(
        command(&f, &a, c, Some("key")).await,
        Ok(CommandResultV1::Backup(BackupReply::Error(
            BackupError::Stale
        )))
    ));
    assert!(f.service.registry().unwrap().sources.is_empty());
}

#[tokio::test]
async fn identity_and_destination_mutations_share_retry_keys_across_restart() {
    let f = Fixture::new();
    let runtime = meshed_daemon::ipc::Runtime::create(&f.path("runtime")).unwrap();
    let owner = runtime
        .claim_writer(&f.path("registry.json"), &f.path("state"))
        .unwrap();
    let actor = start(&f).await.with_identity_owner(&owner);
    let identity = |actor: &Actor, key: &str, payload: &str| {
        actor.request(
            f.ctx.clone(),
            RequestV1 {
                version: VERSION,
                request_id: RequestId("identity-reservation".into()),
                idempotency_key: Some(IdempotencyKey(key.into())),
                command: CommandV1::ReserveIdentityOperation {
                    state: owner.state_identity,
                    revision: meshed_protocol::Revision(f.service.registry().unwrap().revision),
                    payload: payload.into(),
                },
            },
        )
    };
    let clean_payload = "a".repeat(64);
    let changed_payload = "b".repeat(64);
    let (_, destination) = prepare(&f, &actor, f.add("a")).await;
    assert_eq!(
        identity(&actor, "identity-first", &clean_payload)
            .await
            .result,
        Ok(CommandResultV1::IdentityOperationReserved)
    );
    assert_eq!(
        command(&f, &actor, destination.clone(), Some("identity-first")).await,
        Err(ApiErrorV1::IdempotencyConflict)
    );
    assert!(f.service.registry().unwrap().sources.is_empty());
    let published = command(&f, &actor, destination.clone(), Some("destination-first"))
        .await
        .unwrap();
    assert!(
        matches!(&published, CommandResultV1::Operation(op) if op.state == OperationState::Succeeded)
    );
    assert_eq!(
        identity(&actor, "destination-first", &clean_payload)
            .await
            .result,
        Err(ApiErrorV1::IdempotencyConflict)
    );
    drop(actor);

    let restarted = restart(&f).with_identity_owner(&owner);
    assert_eq!(
        identity(&restarted, "identity-first", &clean_payload)
            .await
            .result,
        Ok(CommandResultV1::IdentityOperationReserved)
    );
    assert_eq!(
        identity(&restarted, "identity-first", &changed_payload)
            .await
            .result,
        Err(ApiErrorV1::IdempotencyConflict)
    );
    assert_eq!(
        identity(&restarted, "destination-first", &clean_payload)
            .await
            .result,
        Err(ApiErrorV1::IdempotencyConflict)
    );
    assert_eq!(
        command(&f, &restarted, destination.clone(), Some("identity-first")).await,
        Err(ApiErrorV1::IdempotencyConflict)
    );
    assert_eq!(
        command(&f, &restarted, destination, Some("destination-first")).await,
        Ok(published)
    );
    assert_eq!(f.service.registry().unwrap().sources.len(), 1);
}

use meshed_core::{backup::history::History, ownership::load_claims};
use meshed_daemon::watch::CaptureQueue;
use std::fs;

fn restart(f: &Fixture) -> Actor {
    let journal = StatusJournal::open(&f.path("runtime/status.json"), 128, 16).unwrap();
    let ops = OperationStore::open(&f.path("runtime/operations.json")).unwrap();
    // A restart reopens the original pinned paths with a fresh process. A
    // clone would retain the previous process's halted writer latch.
    let owner = meshed_daemon::ownership::Ownership::new(
        f.path("state"),
        f.path("registry.json"),
        f.path("runtime"),
        f.path("logs"),
        None,
    )
    .unwrap();
    Actor::new(journal, ops).with_backup(Arc::new(meshed_daemon::activation::Activation::new(
        owner,
        f.service.provider.clone(),
    )))
}

async fn interrupted(f: &Fixture) -> (Preview, BackupCommand) {
    let actor = start(f).await;
    let (review, confirm) = prepare(f, &actor, f.add("a")).await;
    let record = f.path(&format!(
        "state/provision-{}.json",
        review.bindings[0].binding_id.0
    ));
    // Stop after the actual durable paused publication, before pinning storage.
    fs::create_dir(&record).unwrap();
    assert_eq!(
        command(f, &actor, confirm.clone(), Some("enable")).await,
        Err(ApiErrorV1::Internal)
    );
    let registry = f.service.registry().unwrap();
    assert!(registry.sources[&review.sources[0].source_id.0].paused);
    assert!(meshed_daemon::actor::initial_snapshot(&registry).paused);
    let runner = meshed_core::acquire_lock(&f.path("state/runner.lock"))
        .unwrap()
        .unwrap();
    assert!(
        f.service
            .owner
            .verify(&runner, registry.source_claims())
            .is_err()
    );
    fs::rename(record, f.path("fault")).unwrap();
    (review, confirm)
}

#[tokio::test]
async fn crash_each_publication() {
    let f = Fixture::new();
    let before = fs::read(f.path("registry.json")).unwrap();
    let (review, confirm) = interrupted(&f).await;
    let id = &review.sources[0].source_id;
    let registry = f.path("registry.json");
    let operations = f.path("runtime/operations.json");
    let paused = fs::read(&registry).unwrap();
    let receipt = fs::read(&operations).unwrap();
    let claims = f.path("state/backup-claims.json");
    let marker = f.path("state/backup-claims.required");
    let history = f.path(&format!("state/history-{}", id.0));

    // Reconstruct earlier durable boundaries using this same approved operation.
    fs::write(&registry, &before).unwrap();
    fs::rename(&claims, f.path("claims")).unwrap();
    fs::rename(&marker, f.path("marker")).unwrap();
    let mut accepted = None;
    for stage in [
        "intent",
        "marker",
        "reserved",
        "paused",
        "initialized",
        "active",
        "completed",
    ] {
        if stage != "completed" {
            fs::write(&operations, &receipt).unwrap();
        }
        if stage == "marker" {
            fs::rename(&claims, f.path("saved-claims")).unwrap();
        }
        if matches!(stage, "marker" | "reserved") {
            fs::write(&registry, &before).unwrap();
        }
        if matches!(stage, "paused" | "initialized") {
            fs::write(&registry, &paused).unwrap();
        }
        let actor = restart(&f);
        actor.recover_backups().await.unwrap();
        let reply = command(&f, &actor, confirm.clone(), Some("enable"))
            .await
            .unwrap();
        assert!(
            matches!(&reply, CommandResultV1::Operation(op) if op.state == OperationState::Succeeded),
            "{stage}: {reply:?}"
        );
        assert_eq!(&reply, accepted.get_or_insert(reply.clone()));
        let reg = f.service.registry().unwrap();
        assert_eq!(reg.sources.len(), 1);
        assert!(!reg.sources[&id.0].paused);
        assert_eq!(reg.revision, review.revision.0 + 2);
        let claims = load_claims(&f.path("state")).unwrap().unwrap();
        assert_eq!(claims.claims, reg.source_claims());
        assert_eq!(claims.revision, reg.revision);
        assert!(history.join("HEAD").is_file());
        assert!(!f.path("a/Notes/.git").exists());
        if matches!(stage, "intent" | "marker" | "reserved") {
            fs::rename(&history, f.path(&format!("history-{stage}"))).unwrap();
        }
    }
}

#[tokio::test]
async fn changed_publication_cannot_activate_a_paused_source() {
    let f = Fixture::new();
    let (preview, _) = interrupted(&f).await;
    let path = f.path("runtime/operations.json");
    let mut data: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let id = &preview.sources[0].source_id.0;
    data["records"][0]["backup"]["after"]["sources"][id]["source"]["label"] = "other".into();
    fs::write(&path, serde_json::to_vec(&data).unwrap()).unwrap();
    assert!(OperationStore::open(&path).is_err());
    assert!(f.service.registry().unwrap().sources[id].paused);
}

#[tokio::test]
async fn new_source_cannot_adopt_an_existing_history() {
    let f = Fixture::new();
    let actor = start(&f).await;
    let (p, c) = prepare(&f, &actor, f.add("a")).await;
    let history = History::new(f.path(&format!("state/history-{}", p.sources[0].source_id.0)));
    history.init().await.unwrap();
    let reply = command(&f, &actor, c, Some("enable")).await.unwrap();
    assert!(
        matches!(reply, CommandResultV1::Backup(BackupReply::Error(_))),
        "{reply:?}"
    );
    assert!(f.service.registry().unwrap().sources.is_empty());
    assert!(!f.path("state/backup-claims.required").exists());
}

async fn reject_wrong_category(f: &Fixture, actor: &Actor, command_to_apply: &BackupCommand) {
    let BackupCommand::Confirm(c) = command_to_apply else {
        panic!()
    };
    let wrong = match c.category.unwrap() {
        ConfirmationCategory::Destination => ConfirmationCategory::Folder,
        ConfirmationCategory::Folder => ConfirmationCategory::Destination,
    };
    let before = f.service.registry().unwrap();
    for category in [Some(wrong), None] {
        let request = BackupCommand::Confirm(Confirmation {
            category,
            ..c.clone()
        });
        let result = command(f, actor, request, Some("wrong-category"))
            .await
            .unwrap();
        assert!(
            matches!(
                result,
                CommandResultV1::Backup(BackupReply::Error(BackupError::Invalid))
            ),
            "{result:?}"
        );
        assert_eq!(f.service.registry().unwrap(), before);
    }
}

#[tokio::test]
async fn detach_keeps_history() {
    let f = Fixture::new();
    fs::write(f.path("a/Notes/note"), "private").unwrap();
    let actor = start(&f).await;
    let (p, c) = prepare(&f, &actor, f.add("a")).await;
    command(&f, &actor, c, Some("enable")).await.unwrap();
    let id = p.sources[0].source_id.clone();
    let save = CaptureQueue::new(f.service.owner.clone())
        .run_one(&id)
        .await
        .unwrap();
    let (_, detach) = prepare(
        &f,
        &actor,
        Change::Detach {
            source_id: id.clone(),
        },
    )
    .await;
    reject_wrong_category(&f, &actor, &detach).await;
    command(&f, &actor, detach, Some("detach")).await.unwrap();
    let history = History::new(f.path(&format!("state/history-{}", id.0)));
    assert_eq!(history.tip().await.unwrap(), Some(save.commit));
    assert!(f.service.registry().unwrap().sources.is_empty());
    assert!(
        load_claims(&f.path("state"))
            .unwrap()
            .unwrap()
            .claims
            .is_empty()
    );
    assert_eq!(fs::read(f.path("a/Notes/note")).unwrap(), b"private");
    assert!(f.path("storage/a/HEAD").exists());
}

#[tokio::test]
async fn past_paths_need_consent() {
    let f = Fixture::new();
    let actor = start(&f).await;
    let (review, enable) = prepare(&f, &actor, f.add("a")).await;
    command(&f, &actor, enable, Some("enable")).await.unwrap();
    let source_id = review.sources[0].source_id.clone();
    let copy = f.destination("copy", Role::Copy);
    let primary = Destination {
        profile_id: review.bindings[0].profile_id.clone(),
        role: Role::Primary,
        location: Some(review.bindings[0].location.clone()),
        reviewed: true,
    };
    let change = Change::Rebind {
        source_id: source_id.clone(),
        destinations: vec![primary, copy],
    };
    let (empty, old_confirm) = prepare(&f, &actor, change.clone()).await;
    assert!(!empty.history);
    let queue = CaptureQueue::new(f.service.owner.clone());
    fs::write(f.path("a/Notes/lost"), "old note").unwrap();
    let initial = queue.run_one(&source_id).await.unwrap();
    fs::rename(f.path("a/Notes/lost"), f.path("removed")).unwrap();
    let current = queue.run_one(&source_id).await.unwrap();
    // Inventory is identical to the empty preview. Only history changed.
    assert_eq!(
        command(&f, &actor, old_confirm, Some("copy"))
            .await
            .unwrap(),
        CommandResultV1::Backup(BackupReply::Error(BackupError::Stale))
    );
    let (p, confirm) = prepare(&f, &actor, change).await;
    assert!(p.history);
    assert_eq!(p.exposure[0].first, initial.commit);
    assert_eq!(p.exposure[0].tip, current.commit);
    let details = BackupCommand::Details {
        preview_id: p.preview_id.clone(),
        cursor: None,
    };
    let CommandResultV1::Backup(BackupReply::Details(page)) =
        command(&f, &actor, details.clone(), None).await.unwrap()
    else {
        panic!()
    };
    assert!(
        page.entries
            .iter()
            .any(|e| e.path.decode().unwrap() == b"lost")
    );
    let BackupCommand::Confirm(mut declined) = confirm.clone() else {
        panic!()
    };
    declined.history = false;
    assert_eq!(
        command(&f, &actor, BackupCommand::Confirm(declined), Some("copy"))
            .await
            .unwrap(),
        CommandResultV1::Backup(BackupReply::Error(BackupError::AccessDenied))
    );
    assert_eq!(f.service.registry().unwrap().bindings.len(), 1);
    let mut profile = p.profiles[0].clone();
    profile.byte_limit = 2;
    let narrowed = BackupCommand::Preview(Change::Profile(Box::new(profile)));
    assert_eq!(
        command(&f, &actor, narrowed, None).await.unwrap(),
        CommandResultV1::Backup(BackupReply::Error(BackupError::Capacity))
    );
    command(&f, &actor, confirm, Some("copy")).await.unwrap();
    assert_eq!(f.service.registry().unwrap().bindings.len(), 2);
    assert_eq!(
        command(&f, &actor, details, None).await.unwrap(),
        CommandResultV1::Backup(BackupReply::Error(BackupError::Stale))
    );
}

#[tokio::test]
async fn concurrent_confirmation_replays_one_receipt() {
    let f = Fixture::new();
    let actor = start(&f).await;
    let (_, confirm) = prepare(&f, &actor, f.add("a")).await;
    let (first, retry) = tokio::join!(
        command(&f, &actor, confirm.clone(), Some("same")),
        command(&f, &actor, confirm, Some("same"))
    );
    assert_eq!(first, retry);
    assert!(
        matches!(first, Ok(CommandResultV1::Operation(op)) if op.state == OperationState::Succeeded)
    );
    assert_eq!(f.service.registry().unwrap().sources.len(), 1);
}

#[tokio::test]
async fn profile_change_fanout() {
    let f = Fixture::new();
    let actor = start(&f).await;
    for name in ["a", "b"] {
        let (_, confirm) = prepare(&f, &actor, f.add(name)).await;
        command(&f, &actor, confirm, Some(name)).await.unwrap();
    }
    let before = f.service.registry().unwrap();
    let mut profile = before.profiles["disk"].clone();
    profile.label = "My archive".into();
    let (review, confirm) = prepare(&f, &actor, Change::Profile(Box::new(profile))).await;
    reject_wrong_category(&f, &actor, &confirm).await;
    assert_eq!(review.sources.len(), 2);
    assert_eq!(review.bindings.len(), 2);
    let result = command(&f, &actor, confirm, Some("edit")).await.unwrap();
    assert!(
        matches!(result, CommandResultV1::Operation(ref op) if op.state == OperationState::Succeeded),
        "{result:?}"
    );
    let after = f.service.registry().unwrap();
    assert_eq!(after.revision, before.revision + 1);
    for (id, binding) in &after.bindings {
        assert_eq!(
            binding.profile_revision.0,
            before.bindings[id].profile_revision.0 + 1
        );
    }
}

#[tokio::test]
async fn profile_preview_identifies_history_and_current_issues_for_each_notes_folder() {
    let f = Fixture::new();
    let actor = start(&f).await;
    let queue = CaptureQueue::new(f.service.owner.clone());
    let mut expected = Vec::new();
    for (name, note) in [("a", "deleted"), ("b", "retained")] {
        let root = f.path(&format!("{name}/Notes"));
        fs::write(root.join(note), "saved").unwrap();
        fs::write(root.join("private"), "excluded").unwrap();
        fs::write(root.join("large"), [0; 1025]).unwrap();
        let mut add = f.add(name);
        let Change::Add { exclusions, .. } = &mut add else {
            unreachable!()
        };
        exclusions.push(meshed_protocol::RelativePath::from_bytes(b"private"));
        let (review, enable) = prepare(&f, &actor, add).await;
        let id = &review.sources[0].source_id;
        let reply = command(&f, &actor, enable, Some(name)).await.unwrap();
        assert!(
            matches!(reply, CommandResultV1::Operation(op) if op.state == OperationState::Succeeded)
        );
        queue.run_one(id).await.unwrap();
        if name == "a" {
            fs::remove_file(root.join(note)).unwrap();
            queue.run_one(id).await.unwrap();
        }
        for (path, reason) in [
            (note, "retained history of Notes"),
            ("private", "excluded"),
            ("large", "oversized"),
        ] {
            expected.push(Detail {
                source_id: id.clone(),
                path: meshed_protocol::RelativePath::from_bytes(path.as_bytes()),
                reason: reason.into(),
            });
        }
    }

    let mut profile = f.service.registry().unwrap().profiles["disk"].clone();
    profile.label = "My archive".into();
    let (review, _) = prepare(&f, &actor, Change::Profile(Box::new(profile))).await;
    assert_eq!(review.sources.len(), 2);
    assert!(review.sources.iter().all(|s| s.label == "Notes"));
    assert_eq!(
        (review.exposure.len(), review.excluded, review.held),
        (2, 2, 2)
    );
    let details = BackupCommand::Details {
        preview_id: review.preview_id,
        cursor: None,
    };
    let CommandResultV1::Backup(BackupReply::Details(page)) =
        command(&f, &actor, details, None).await.unwrap()
    else {
        panic!()
    };
    assert!(page.next.is_none());
    assert_eq!(page.entries.len(), expected.len());
    for row in expected {
        assert!(page.entries.contains(&row), "missing detail {row:?}");
    }
}

#[tokio::test]
async fn paused_registration_needs_its_original_reservation() {
    let f = Fixture::new();
    let (review, _) = interrupted(&f).await;
    let id = &review.sources[0].source_id;
    fs::rename(f.path("state/backup-claims.required"), f.path("marker")).unwrap();
    fs::rename(f.path("state/backup-claims.json"), f.path("claims")).unwrap();
    let actor = restart(&f);
    assert_eq!(actor.recover_backups().await, Err(ApiErrorV1::Internal));
    assert!(f.service.registry().unwrap().sources[&id.0].paused);
    assert!(!f.path(&format!("state/history-{}", id.0)).exists());
}

mod common;

#[tokio::test]
async fn changing_github_readers_invalidates_confirmation() {
    use common::fake_gh::{bare, install, respond, ssh};
    use meshed_daemon::provider::Provider;
    use serde_json::json;
    let mut f = Fixture::new();
    let dir = f.dir.path();
    let ctx = f.path("context");
    fs::create_dir(&ctx).unwrap();
    f.service.provider = Provider::with_tools(&f.path("state"), &install(dir), &dir.join("ssh"));
    bare(dir, "remote.git");
    ssh(dir);
    respond(&ctx, "GET /user", 200, json!({"login":"alex","id":1}));
    let account = Account::Github {
        user_id: 1,
        owner_id: 1,
        login: "alex".into(),
        context: Some(ctx.display().to_string()),
    };
    let mut profile = f.service.registry().unwrap().profiles["disk"].clone();
    profile.host = "example.test".into();
    profile.owner = "alex".into();
    profile.account = account;
    profile.transport = Transport::Ssh {
        agent: "/control/agent.sock".into(),
    };
    let actor = start(&f).await;
    let (_, apply) = prepare(&f, &actor, Change::Profile(Box::new(profile))).await;
    command(&f, &actor, apply, Some("profile")).await.unwrap();
    let url = "git@example.test:alex/notes.git";
    respond(
        &ctx,
        "GET /repos/alex/notes",
        200,
        json!({"name":"notes","id":13,"private":true,"visibility":"private","owner":{"id":1,"login":"alex"},"ssh_url":url}),
    );
    let readers = "GET /repos/alex/notes/collaborators?per_page=100";
    respond(&ctx, readers, 200, json!([{"login":"sam"}]));
    let mut change = f.add("a");
    if let Change::Add { destinations, .. } = &mut change {
        destinations[0].location = Some(Location { url: url.into() });
    }
    let (review, confirm) = prepare(&f, &actor, change).await;
    assert_eq!(review.bindings[0].access.readers, ["alex", "sam"]);
    respond(&ctx, readers, 200, json!([{"login":"sam"},{"login":"new"}]));
    assert_eq!(
        command(&f, &actor, confirm, Some("access")).await.unwrap(),
        CommandResultV1::Backup(BackupReply::Error(BackupError::Stale))
    );
    assert!(f.service.registry().unwrap().sources.is_empty());
}

#[tokio::test]
async fn copy_discloses_over_one_hundred_thousand_deleted_paths_in_bounded_pages() {
    use fixture::git;
    use std::{
        io::{BufWriter, Seek, Write},
        process::Command,
    };
    let f = Fixture::new();
    let actor = start(&f).await;
    let (review, enable) = prepare(&f, &actor, f.add("a")).await;
    command(&f, &actor, enable, Some("enable")).await.unwrap();
    let source_id = review.sources[0].source_id.clone();
    let history = f.path(&format!("state/history-{}", source_id.0));
    // Build two ordinary linear saves without starting Git for every blob.
    // Reuse a basename range across roots to exercise global deduplication.
    let runner = meshed_core::acquire_lock(&f.path("state/runner.lock"))
        .unwrap()
        .unwrap();
    let blob = git(&history, &["hash-object", "-w", "--stdin"]);
    let mut parent = None;
    for start in [0, 50_000] {
        let mut rows = BufWriter::new(tempfile::tempfile().unwrap());
        for n in start..=start + 50_000 {
            write!(rows, "100644 blob {blob}\tfile-{n:06}\0").unwrap();
        }
        rows.rewind().unwrap();
        let tree = Command::new("/usr/bin/git")
            .current_dir(&history)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["mktree", "-z"])
            .stdin(rows.into_inner().unwrap())
            .output()
            .unwrap();
        assert!(tree.status.success());
        let tree = String::from_utf8(tree.stdout).unwrap();
        let mut args = vec![
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.test",
            "commit-tree",
            tree.trim(),
            "-m",
            "saved",
        ];
        if let Some(prior) = parent.as_deref() {
            args.extend(["-p", prior]);
        }
        parent = Some(git(&history, &args));
    }
    git(
        &history,
        &[
            "update-ref",
            "refs/heads/mesh/device",
            parent.as_deref().unwrap(),
            &"0".repeat(40),
        ],
    );
    // Mirror an installed save. The hand-built ref alone has no matching index.
    git(&history, &["read-tree", "refs/heads/mesh/device"]);
    drop(runner);
    let queue = CaptureQueue::new(f.service.owner.clone());
    let tip = queue.run_one(&source_id).await.unwrap();
    let change = Change::Rebind {
        source_id,
        destinations: vec![
            Destination {
                profile_id: review.bindings[0].profile_id.clone(),
                role: Role::Primary,
                location: Some(review.bindings[0].location.clone()),
                reviewed: true,
            },
            f.destination("copy", Role::Copy),
        ],
    };
    let (p, confirm) = prepare(&f, &actor, change).await;
    assert_eq!(p.exposure[0].paths, 100_001);
    assert_eq!(p.exposure[0].tip, tip.commit);
    let mut cursor = None;
    let mut count = 0;
    loop {
        let details = BackupCommand::Details {
            preview_id: p.preview_id.clone(),
            cursor,
        };
        let CommandResultV1::Backup(BackupReply::Details(page)) =
            command(&f, &actor, details, None).await.unwrap()
        else {
            panic!()
        };
        assert!(!page.entries.is_empty() && page.entries.len() <= 100);
        assert!(serde_json::to_vec(&page).unwrap().len() <= MAX_PAGE_BYTES);
        for row in page.entries {
            assert_eq!(
                row.path.decode().unwrap(),
                format!("file-{count:06}").as_bytes()
            );
            count += 1;
        }
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(count, 100_001);
    command(&f, &actor, confirm, Some("copy")).await.unwrap();
    assert_eq!(f.service.registry().unwrap().bindings.len(), 2);
}

#[tokio::test]
async fn recover_first_profile_after_interrupted_archive_write() {
    use meshed_daemon::registry::{RegistryError, RegistryStore};
    use std::process::Command;

    // Limit only the disposable child. Fail the archive write before byte
    // one and again after a short write, leaving the actor's intent intact.
    if let Some(limit) = std::env::var_os("MESH_TEST_ARCHIVE_LIMIT") {
        let store = RegistryStore::new(fs::canonicalize("registry.json").unwrap());
        let before = store.load().unwrap();
        let after = RegistryStore::new(fs::canonicalize("expected.json").unwrap())
            .load()
            .unwrap();
        let mut size = std::mem::MaybeUninit::uninit();
        unsafe {
            assert_eq!(libc::getrlimit(libc::RLIMIT_FSIZE, size.as_mut_ptr()), 0);
            let mut size = size.assume_init();
            size.rlim_cur = limit.to_str().unwrap().parse().unwrap();
            libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
            assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &size), 0);
        }
        assert!(
            matches!(store.commit_backups(&before, &after), Err(RegistryError::Io(e)) if e.raw_os_error() == Some(libc::EFBIG))
        );
        return;
    }
    for limit in ["0", "7"] {
        let f = Fixture::new();
        let profile = f.service.registry().unwrap().profiles["disk"].clone();
        let path = f.path("registry.json");
        let archive = f.path("registry.json.v2");
        fs::rename(&path, f.path("expected.json")).unwrap();
        fs::copy(&archive, &path).unwrap();
        fs::rename(&archive, f.path("expected.json.v2")).unwrap();
        let original = fs::read(&path).unwrap();
        let actor = start(&f).await;
        let (_, confirm) = prepare(&f, &actor, Change::Profile(Box::new(profile))).await;
        fs::write(&archive, b"unrelated").unwrap();
        assert_eq!(
            command(&f, &actor, confirm, Some("profile")).await,
            Err(ApiErrorV1::Internal)
        );
        drop(actor);
        assert_eq!(fs::read(&archive).unwrap(), b"unrelated");
        fs::rename(&archive, f.path("other")).unwrap();
        assert!(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "recover_first_profile_after_interrupted_archive_write"
                ])
                .current_dir(f.path(""))
                .env("MESH_TEST_ARCHIVE_LIMIT", limit)
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(!archive.exists());
        assert_eq!(fs::read(&path).unwrap(), original);
        restart(&f).recover_backups().await.unwrap();
        assert_eq!(fs::read(&archive).unwrap(), original);
        assert!(f.service.registry().unwrap().profiles.contains_key("disk"));
        assert_eq!(fs::read(f.path("other")).unwrap(), b"unrelated");
    }
}

#[tokio::test]
async fn rejected_publication_never_replays_as_pending() {
    use meshed_daemon::operations::Begin;
    use meshed_protocol::{ClientId, RepoId};
    let f = Fixture::new();
    drop(start(&f).await);
    let path = f.path("runtime/operations.json");
    // Reserve room for a small request and its terminal result, but not
    // for the before, paused and after registry images needed for recovery.
    let mut store = OperationStore::open(&path).unwrap();
    let Begin::New(op) = store
        .begin(
            &ClientId("client".into()),
            &IdempotencyKey("prior".into()),
            &CommandV1::SyncNow {
                repo_id: RepoId("repo".into()),
            },
        )
        .unwrap()
    else {
        panic!()
    };
    store
        .finish(
            &op.operation_id,
            OperationState::Succeeded,
            Some(serde_json::json!("")),
        )
        .unwrap();
    drop(store);
    let mut data: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let template = data["records"][0].clone();
    let rows = data["records"].as_array_mut().unwrap();
    for i in 1..128 {
        let mut row = template.clone();
        row["key"] = serde_json::json!(format!("old-{i}"));
        row["operation"]["operation_id"] = serde_json::json!(format!("{i:032x}"));
        rows.push(row);
    }
    let padding = (8 * 1024 * 1024 - 65536 - 1024 - serde_json::to_vec(&data).unwrap().len()) / 128;
    for row in data["records"].as_array_mut().unwrap() {
        row["operation"]["result"] = serde_json::json!("x".repeat(padding));
    }
    let full = serde_json::to_vec(&data).unwrap();
    fs::write(&path, &full).unwrap();
    let actor = restart(&f);
    let (_, confirm) = prepare(&f, &actor, f.add("a")).await;
    for _ in 0..2 {
        assert_eq!(
            command(&f, &actor, confirm.clone(), Some("enable")).await,
            Err(ApiErrorV1::Capacity)
        );
    }
    assert!(f.service.registry().unwrap().sources.is_empty());
    assert_eq!(fs::metadata(path).unwrap().len(), full.len() as u64);
}

#[tokio::test]
async fn exclusion_edit_resumes_capture_without_replacing_history() {
    let f = Fixture::new();
    let actor = start(&f).await;
    fs::write(f.path("a/Notes/file"), "first").unwrap();
    let (review, enable) = prepare(&f, &actor, f.add("a")).await;
    command(&f, &actor, enable, Some("enable")).await.unwrap();
    let id = review.sources[0].source_id.clone();
    let before = f.service.registry().unwrap();
    let queue = CaptureQueue::new(f.service.owner.clone());
    let first = queue.run_one(&id).await.unwrap();
    fs::create_dir_all(f.path("a/Notes/project/.git")).unwrap();
    fs::write(f.path("a/Notes/project/private"), "excluded").unwrap();
    fs::write(f.path("a/Notes/file"), "second").unwrap();
    assert_eq!(
        queue.run_one(&id).await.unwrap_err(),
        BackupError::UnsafePath
    );
    let change = Change::Exclusions {
        source_id: id.clone(),
        exclusions: vec![meshed_protocol::RelativePath::from_bytes(b"project")],
    };
    let (_, stale) = prepare(&f, &actor, change.clone()).await;
    let (edit, confirm) = prepare(&f, &actor, change).await;
    assert_eq!((edit.excluded, edit.included), (1, 1));
    assert_eq!(f.service.registry().unwrap(), before);
    command(&f, &actor, confirm, Some("rules")).await.unwrap();
    assert_eq!(
        command(&f, &actor, stale, Some("stale")).await.unwrap(),
        CommandResultV1::Backup(BackupReply::Error(BackupError::Stale))
    );
    let after = f.service.registry().unwrap();
    assert_eq!(after.revision, before.revision + 1);
    assert_eq!(after.bindings, before.bindings);
    assert_eq!(after.sources[&id.0].source, edit.sources[0]);
    let second = queue.run_one(&id).await.unwrap();
    let history = f.path(&format!("state/history-{}", id.0));
    assert_eq!(
        fixture::git(&history, &["rev-parse", &format!("{}^", second.commit)]),
        first.commit
    );
    assert_eq!(
        fixture::git(&history, &["ls-tree", "-r", "--name-only", &second.commit]),
        "file"
    );
    assert_eq!(
        fixture::git(&history, &["show", &format!("{}:file", second.commit)]),
        "second"
    );
    assert_eq!(
        fs::read(f.path("a/Notes/project/private")).unwrap(),
        b"excluded"
    );
}

#[tokio::test]
async fn explicit_rebind_of_uncertain_creation_checks_an_empty_repository_without_reposting() {
    use common::fake_gh::{bare, install, requests, respond, ssh};
    use meshed_daemon::{provider::Provider, provision::Provisioner};
    use serde_json::json;
    let mut f = Fixture::new();
    let dir = f.dir.path();
    let ctx = f.path("context");
    fs::create_dir(&ctx).unwrap();
    let gh = install(dir);
    // The automatic repository name is generated during the first preview.
    respond(&ctx, "GET /repos/alex/mesh-*", 404, json!({}));
    f.service.provider = Provider::with_tools(&f.path("state"), &gh, &dir.join("ssh"));
    bare(dir, "remote.git");
    ssh(dir);
    respond(&ctx, "GET /user", 200, json!({"login":"alex","id":1}));
    let mut profile = f.service.registry().unwrap().profiles["disk"].clone();
    profile.host = "example.test".into();
    profile.owner = "alex".into();
    profile.account = Account::Github {
        user_id: 1,
        owner_id: 1,
        login: "alex".into(),
        context: Some(ctx.display().to_string()),
    };
    profile.transport = Transport::Ssh {
        agent: "/control/agent.sock".into(),
    };
    let actor = start(&f).await;
    let (_, apply) = prepare(&f, &actor, Change::Profile(Box::new(profile))).await;
    command(&f, &actor, apply, Some("profile")).await.unwrap();
    let mut add = f.add("a");
    let Change::Add { destinations, .. } = &mut add else {
        panic!()
    };
    destinations[0].location = None;
    fs::write(f.path("a/Notes/file"), "saved").unwrap();
    let (review, enable) = prepare(&f, &actor, add).await;
    command(&f, &actor, enable, Some("enable")).await.unwrap();
    let b = &review.bindings[0];
    let id = &b.source_id;
    let name = format!("mesh-{}", b.binding_id.0);
    let endpoint = format!("GET /repos/alex/{name}");
    let profile = f.service.registry().unwrap().profiles["disk"].clone();
    let permits = BindingPermits::default();
    let provision = Provisioner::new(&f.path("state"), f.service.provider.clone());
    let permit = permits.try_acquire(&b.binding_id).unwrap().unwrap();
    respond(&ctx, "POST /user/repos", 0, json!({}));
    assert!(matches!(
        provision
            .ensure(&profile, b, &permit, f.service.registry().unwrap().revision)
            .await,
        Err(BackupError::Unverified)
    ));
    drop(permit);
    let evidence = f.path(&format!("state/provision-{}.json", b.binding_id.0));
    let bytes = fs::read(&evidence).unwrap();
    CaptureQueue::new(f.service.owner.clone())
        .run_one(id)
        .await
        .unwrap();
    respond(
        &ctx,
        &endpoint,
        200,
        json!({"name":name,"id":13,"private":true,"visibility":"private","owner":{"id":1,"login":"alex"},"ssh_url":b.location.url}),
    );
    respond(
        &ctx,
        &format!("{endpoint}/collaborators?per_page=100"),
        200,
        json!([]),
    );
    let rebind = |location| Change::Rebind {
        source_id: id.clone(),
        destinations: vec![Destination {
            profile_id: b.profile_id.clone(),
            role: Role::Primary,
            location,
            reviewed: true,
        }],
    };
    let (implicit, _) = prepare(&f, &actor, rebind(None)).await;
    assert_eq!(implicit.bindings[0], *b);
    let (new, apply) = prepare(&f, &actor, rebind(Some(b.location.clone()))).await;
    let replacement = &new.bindings[0];
    assert_ne!(replacement.binding_id, b.binding_id);
    assert_eq!(replacement.remote_id, Some(13));
    assert!(new.access && new.history);
    command(&f, &actor, apply, Some("recover")).await.unwrap();
    assert_eq!(
        f.service.registry().unwrap().bindings[&replacement.binding_id.0],
        *replacement
    );
    let permit = permits
        .try_acquire(&replacement.binding_id)
        .unwrap()
        .unwrap();
    provision
        .ensure(
            &profile,
            replacement,
            &permit,
            f.service.registry().unwrap().revision,
        )
        .await
        .unwrap();
    assert_eq!(fs::read(evidence).unwrap(), bytes);
    assert_eq!(
        requests(&ctx)
            .iter()
            .filter(|v| v["method"] == "POST")
            .count(),
        1
    );
}
#[tokio::test]
async fn shared_profile_requires_explicit_locations_if_copy_sorts_first() {
    let f = Fixture::new();
    let actor = start(&f).await;
    let mut add = f.add("a");
    let Change::Add { destinations, .. } = &mut add else {
        panic!()
    };
    destinations.push(f.destination("copy", Role::Copy));
    let (review, enable) = prepare(&f, &actor, add).await;
    command(&f, &actor, enable, Some("enable")).await.unwrap();
    let source_id = review.sources[0].source_id.clone();
    let mut sorted = review.bindings;
    sorted.sort_by_key(|b| b.binding_id.0.clone());
    let pick = |i: usize, role| Destination {
        profile_id: sorted[i].profile_id.clone(),
        role,
        location: Some(sorted[i].location.clone()),
        reviewed: true,
    };
    let choose = |destinations| Change::Rebind {
        source_id: source_id.clone(),
        destinations,
    };
    let explicit = choose(vec![pick(1, Role::Primary), pick(0, Role::Copy)]);
    let (_, apply) = prepare(&f, &actor, explicit).await;
    command(&f, &actor, apply, Some("roles")).await.unwrap();
    let before = f.service.registry().unwrap();
    assert_eq!(before.bindings.values().next().unwrap().role, Role::Copy);
    let mut primary = pick(1, Role::Primary);
    primary.location = None;
    let ambiguous = BackupCommand::Preview(choose(vec![primary]));
    assert_eq!(
        command(&f, &actor, ambiguous, None).await.unwrap(),
        CommandResultV1::Backup(BackupReply::Error(BackupError::Invalid))
    );
    assert_eq!(f.service.registry().unwrap(), before);
}

#[tokio::test]
async fn exclusion_approval_after_restart_only_releases_reviewed_names() {
    use meshed_core::backup::scan::{ScanPolicy, scan};
    let f = Fixture::new();
    let actor = start(&f).await;
    let root = f.path("a/Notes");
    fs::create_dir(root.join("nested")).unwrap();
    let rule = root.join("nested/.gitignore");
    fs::write(&rule, "*.local\n").unwrap();
    fs::write(root.join("nested/review.local"), "sensitive bytes").unwrap();
    fs::write(root.join("nested/deny.local"), "retained").unwrap();
    let denied = meshed_protocol::RelativePath::from_bytes(b"nested/deny.local");
    let (review, enable) = prepare(
        &f,
        &actor,
        Change::Synchronize {
            path: root.to_str().unwrap().into(),
            label: "Notes".into(),
            exclusions: vec![denied.clone()],
            destinations: vec![f.destination("a", Role::Primary)],
        },
    )
    .await;
    command(&f, &actor, enable, Some("enable")).await.unwrap();
    let id = review.sources[0].source_id.clone();
    let history = f.path(&format!("state/history-{}", id.0));
    let source = fs::File::open(&root).unwrap();
    let retained = || {
        let reg = f.service.registry().unwrap();
        let mut policy = meshed_daemon::enrollment::policy(&reg, &reg.sources[&id.0]).unwrap();
        let inventory = scan(&source, &policy).unwrap();
        History::new(&history)
            .retain_exclusions(&inventory, &mut policy)
            .unwrap();
        policy
    };
    fs::remove_file(&rule).unwrap();
    drop(actor);
    let actor = restart(&f);
    actor.recover_backups().await.unwrap();
    assert!(
        retained()
            .exclusions
            .contains(&b"nested/review.local".to_vec())
    );
    let (unchanged, _) = prepare(
        &f,
        &actor,
        Change::Resume {
            source_id: id.clone(),
        },
    )
    .await;
    assert_eq!(unchanged.included, 0);
    let change = Change::Exclusions {
        source_id: id.clone(),
        exclusions: vec![denied],
    };
    let (review, confirm) = prepare(&f, &actor, change.clone()).await;
    let details = BackupCommand::Details {
        preview_id: review.preview_id.clone(),
        cursor: None,
    };
    let CommandResultV1::Backup(BackupReply::Details(page)) =
        command(&f, &actor, details, None).await.unwrap()
    else {
        panic!()
    };
    let paths = page
        .entries
        .iter()
        .map(|d| d.path.decode().unwrap())
        .collect::<Vec<_>>();
    assert!(paths.contains(&b"nested/review.local".to_vec()));
    assert!(paths.contains(&b"nested/.gitignore".to_vec()));
    assert!(
        !serde_json::to_string(&page)
            .unwrap()
            .contains("sensitive bytes")
    );
    assert!(
        retained()
            .exclusions
            .contains(&b"nested/review.local".to_vec())
    );
    // A changed retained rule invalidates the review even with no live changes.
    fs::write(&rule, "other-*.secret\n").unwrap();
    retained();
    fs::remove_file(&rule).unwrap();
    assert!(matches!(
        command(&f, &actor, confirm, Some("stale")).await.unwrap(),
        CommandResultV1::Backup(BackupReply::Error(BackupError::Stale))
    ));
    let (_, confirm) = prepare(&f, &actor, change).await;
    let result = command(&f, &actor, confirm.clone(), Some("approve"))
        .await
        .unwrap();
    assert!(
        matches!(&result,CommandResultV1::Operation(op) if op.state==OperationState::Succeeded)
    );
    drop(actor);
    let actor = restart(&f);
    actor.recover_backups().await.unwrap();
    assert_eq!(
        command(&f, &actor, confirm, Some("approve")).await.unwrap(),
        result
    );
    fs::write(root.join("nested/later.local"), "still protected").unwrap();
    fs::write(root.join("nested/other-new.secret"), "still protected").unwrap();
    let policy: ScanPolicy = retained();
    let pending = History::new(&history)
        .pending(&source, &scan(&source, &policy).unwrap())
        .await
        .unwrap();
    assert_eq!(
        fixture::git(&history, &["ls-tree", "-r", "--name-only", &pending.tree]),
        "nested/review.local"
    );
    // Seeing the same rule again withdraws the release, even if later removed.
    fs::write(&rule, "*.local\n").unwrap();
    retained();
    fs::remove_file(&rule).unwrap();
    assert!(
        retained()
            .exclusions
            .contains(&b"nested/review.local".to_vec())
    );
}

#[tokio::test]
async fn interrupted_sync_enrollment_recovers_reviewed_rules_before_first_scan() {
    use meshed_core::backup::scan::scan;
    let f = Fixture::new();
    let actor = start(&f).await;
    let folder = f.path("a/Notes");
    let rule = folder.join(".gitignore");
    fs::write(&rule, "*.secret\n").unwrap();
    let (review, confirm) = prepare(
        &f,
        &actor,
        Change::Synchronize {
            path: folder.to_str().unwrap().into(),
            label: "Notes".into(),
            exclusions: vec![],
            destinations: vec![f.destination("a", Role::Primary)],
        },
    )
    .await;
    let fault = f.path(&format!(
        "state/provision-{}.json",
        review.bindings[0].binding_id.0
    ));
    fs::create_dir(&fault).unwrap();
    assert_eq!(
        command(&f, &actor, confirm, Some("enable")).await,
        Err(ApiErrorV1::Internal)
    );
    drop(actor);
    fs::rename(&fault, f.path("fault")).unwrap();
    fs::remove_file(rule).unwrap();
    fs::write(folder.join("new.secret"), "must remain hidden").unwrap();
    let actor = restart(&f);
    actor.recover_backups().await.unwrap();
    let id = &review.sources[0].source_id;
    let reg = f.service.registry().unwrap();
    let mut policy = meshed_daemon::enrollment::policy(&reg, &reg.sources[&id.0]).unwrap();
    let root = fs::File::open(&folder).unwrap();
    let inv = scan(&root, &policy).unwrap();
    let history = History::new(f.path(&format!("state/history-{}", id.0)));
    assert!(history.retain_exclusions(&inv, &mut policy).unwrap());
    assert_eq!(policy.exclusions, vec![b"new.secret".to_vec()]);
}

#[tokio::test]
async fn reviewed_upgrade_initializes_missing_index_for_the_pinned_backup_tip() {
    use meshed_core::backup::scan::{ScanPolicy, scan};
    let f = Fixture::new();
    let actor = start(&f).await;
    let (review, enable) = prepare(&f, &actor, f.add("a")).await;
    command(&f, &actor, enable, Some("enable")).await.unwrap();
    let id = review.sources[0].source_id.clone();
    let base = f.path(&format!("state/history-{}", id.0));
    let history = History::new(&base);
    let root = fs::File::open(f.path("a/Notes")).unwrap();
    let policy = ScanPolicy::default();
    fs::write(f.path("a/Notes/file"), "saved").unwrap();
    let inventory = scan(&root, &policy).unwrap();
    let saved = history.capture(&root, &inventory).await.unwrap();
    // The #41 backup writer kept a branch but no persistent index.
    fs::rename(base.join("index"), f.path("old-index")).unwrap();
    let (review, upgrade) = prepare(
        &f,
        &actor,
        Change::Upgrade {
            source_id: id.clone(),
        },
    )
    .await;
    assert_eq!(review.exposure[0].tip, saved.commit);
    assert!(!base.join("index").exists());
    let result = command(&f, &actor, upgrade, Some("upgrade")).await.unwrap();
    assert!(
        matches!(&result, CommandResultV1::Operation(op) if op.state == OperationState::Succeeded),
        "{result:?}"
    );
    assert_eq!(
        f.service.registry().unwrap().sources[&id.0].mode,
        SourceMode::Sync
    );
    assert!(base.join("index").is_file());
    assert_eq!(history.tip().await.unwrap(), Some(saved.commit));
    history.sync_evidence(&inventory, &policy).await.unwrap();
}

#[path = "fixtures/incoming.rs"]
mod incoming;

#[tokio::test]
async fn existing_receipt_without_category_survives_restart() {
    let f = Fixture::new();
    let actor = start(&f).await;
    let (_, request) = prepare(&f, &actor, f.add("a")).await;
    let first = command(&f, &actor, request.clone(), Some("old"))
        .await
        .unwrap();
    assert!(matches!(first, CommandResultV1::Operation(_)));
    drop(actor);

    let path = f.path("runtime/operations.json");
    let mut store: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let saved = &mut store["records"][0]["command"]["backup"]["confirm"];
    assert_eq!(
        saved.as_object_mut().unwrap().remove("category"),
        Some(serde_json::json!("folder"))
    );
    fs::write(&path, serde_json::to_vec(&store).unwrap()).unwrap();

    let actor = restart(&f);
    let BackupCommand::Confirm(mut legacy) = request else {
        unreachable!()
    };
    legacy.category = None;
    let replay = command(&f, &actor, BackupCommand::Confirm(legacy), Some("old"))
        .await
        .unwrap();
    assert_eq!(replay, first);
}
