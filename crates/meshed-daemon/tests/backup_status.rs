//! folder-backup/12
#[path = "fixtures/backup.rs"]
mod fixture;
use fixture::Fixture;
use meshed_core::backup::history::{Held, Save};
use meshed_daemon::{
    delivery::{Attempt, Phase, Receipt, fingerprint},
    registry::{Registry, RegistryStore},
    status::project_backup,
};
use meshed_protocol::{AggregateStateV1 as State, backup::*};

async fn verified_pair() -> (Registry, Source, Save, Vec<Attempt>) {
    let f = Fixture::new();
    let mut add = f.add("a");
    if let Change::Add { destinations, .. } = &mut add {
        destinations.push(f.destination("b", Role::Copy));
    }
    let p = f.service.preview(&f.ctx, add).await.unwrap();
    let mut reg = RegistryStore::new(f.path("registry.json")).load().unwrap();
    for b in &p.bindings {
        reg.bindings.insert(b.binding_id.0.clone(), b.clone());
    }
    let s = &p.sources[0];
    let save = Save {
        commit: "a".repeat(40),
        tree: "b".repeat(40),
        time: 5,
        changed: false,
        held: Default::default(),
    };
    let mut attempts = vec![];
    for b in &p.bindings {
        let fingerprint = fingerprint(&p.profiles[0], b);
        let receipt = Receipt {
            source: s.source_id.clone(),
            target: b.binding_id.clone(),
            fingerprint: fingerprint.clone(),
            device_ref: b.device_ref.clone(),
            commit: save.commit.clone(),
            tree: save.tree.clone(),
            verified_at: 10,
            remote_id: None,
        };
        attempts.push(Attempt {
            source: s.source_id.clone(),
            target: b.binding_id.clone(),
            fingerprint,
            tip: save.commit.clone(),
            phase: Phase::Verified,
            reason: None,
            last: Some(receipt),
            retry_at: None,
            failures: 0,
            in_flight: None,
        });
    }
    attempts.sort_by_key(|a| reg.bindings[&a.target.0].role != Role::Primary);
    (reg, s.clone(), save, attempts)
}

#[tokio::test]
async fn active_delivery_phase_does_not_hide_verified_copies() {
    use meshed_protocol::RepositoryPhaseV1;
    let (reg, mut s, save, mut attempts) = verified_pair().await;
    attempts[0].phase = Phase::Checking;
    let row = project_backup(&reg, &s, Some(&save), &attempts);
    assert_eq!(row.phase, RepositoryPhaseV1::Verifying);
    assert_eq!(row.state, State::Partial);
    attempts[1].phase = Phase::Pushing;
    assert_eq!(
        project_backup(&reg, &s, Some(&save), &attempts).phase,
        RepositoryPhaseV1::Pushing
    );
    s.paused = true;
    assert_eq!(
        project_backup(&reg, &s, Some(&save), &attempts).phase,
        RepositoryPhaseV1::Idle
    );
}

#[tokio::test]
async fn held_despite_verification() {
    let (reg, s, mut held, attempts) = verified_pair().await;
    held.held = vec![Held {
        path: b"large".to_vec(),
        reason: "oversized".into(),
    }]
    .try_into()
    .unwrap();
    let row = project_backup(&reg, &s, Some(&held), &attempts);
    assert_eq!(row.state, State::Partial);
    assert_eq!(row.backup.unwrap().held, 1);
}

#[tokio::test]
async fn partial_without_prior_success() {
    let (reg, s, mut save, mut first) = verified_pair().await;
    first[0].phase = Phase::Failed;
    first[0].reason = Some(BackupError::SignInRequired);
    first[0].last = None;
    assert_eq!(
        project_backup(&reg, &s, Some(&save), &first).state,
        State::Partial
    );
    save.commit = "d".repeat(40);
    let row = project_backup(&reg, &s, Some(&save), &first);
    assert_eq!(row.state, State::Blocked);
    assert!(
        row.destinations
            .iter()
            .any(|d| d.reason.as_deref() == Some("sign in again"))
    );
}

#[tokio::test]
async fn rebind_invalidates_only_changed_target() {
    let (mut reg, s, save, attempts) = verified_pair().await;
    reg.bindings
        .get_mut(&attempts[1].target.0)
        .unwrap()
        .revision
        .0 += 1;
    let row = project_backup(&reg, &s, Some(&save), &attempts);
    assert_eq!(row.state, State::Partial);
    assert_eq!(
        row.destinations[0].last_verified_sha.as_ref(),
        Some(&save.commit)
    );
    assert_eq!(row.destinations[1].last_verified_sha, None);
    for a in &attempts {
        let b = &reg.bindings[&a.target.0];
        let p = &reg.profiles[&b.profile_id.0];
        assert_eq!(a.due(p, b, &save, 0), b.role == Role::Copy);
    }
}

#[tokio::test]
async fn wrong_device_receipt_requires_review_without_hiding_the_copy() {
    let (reg, s, save, mut attempts) = verified_pair().await;
    attempts[0].last.as_mut().unwrap().device_ref = "refs/heads/another".into();
    let row = project_backup(&reg, &s, Some(&save), &attempts);
    assert_eq!(row.state, State::Partial);
    assert_eq!(row.destinations[0].last_verified_sha, None);
    assert_eq!(
        row.destinations[0].reason.as_deref(),
        Some("review destination")
    );
    assert_eq!(
        row.destinations[1].last_verified_sha.as_ref(),
        Some(&save.commit)
    );
}

#[tokio::test]
async fn stale_attempt_only_requeues_the_affected_binding() {
    let (reg, s, save, mut attempts) = verified_pair().await;
    attempts[0].tip = "d".repeat(40);
    let row = project_backup(&reg, &s, Some(&save), &attempts);
    assert_eq!(row.state, State::Partial);
    assert_eq!(
        row.destinations[0].latest_result,
        meshed_protocol::DeliveryResultV1::NotAttempted
    );
    assert_eq!(
        row.destinations[1].last_verified_sha.as_ref(),
        Some(&save.commit)
    );
    for a in &attempts {
        let b = &reg.bindings[&a.target.0];
        let p = &reg.profiles[&b.profile_id.0];
        assert_eq!(a.due(p, b, &save, 0), b.role == Role::Primary);
    }
}

#[tokio::test]
async fn stale_receipt_and_failed_primary_are_independent() {
    let (reg, s, save, mut attempts) = verified_pair().await;
    let status = |a: &[Attempt]| project_backup(&reg, &s, Some(&save), a);
    assert_eq!(status(&attempts).state, State::Synchronized);
    attempts[0].last.as_mut().unwrap().commit = "c".repeat(40);
    assert_eq!(status(&attempts).state, State::Partial);
    attempts[0].phase = Phase::Failed;
    attempts[0].reason = Some(BackupError::SignInRequired);
    assert_eq!(status(&attempts).state, State::Partial);
    assert!(
        status(&attempts)
            .destinations
            .iter()
            .any(|d| d.reason.as_deref() == Some("sign in again"))
    );
    attempts[1].fingerprint = "other".into();
    assert_eq!(status(&attempts).state, State::Blocked);
    assert_eq!(
        status(&attempts).backup.unwrap().commit,
        Some(save.commit.clone())
    );
}

#[tokio::test]
async fn backup_evidence_survives_unrelated_publication_but_never_grants_startup_success() {
    use meshed_daemon::{
        actor::initial_snapshot, backup::SourceRecord, status::reconcile_observations,
    };
    let (mut reg, s, save, attempts) = verified_pair().await;
    let id = s.source_id.0.clone();
    reg.sources.insert(
        id.clone(),
        SourceRecord {
            source: s.clone(),
            dev: 1,
            ino: 2,
            common_dir: None,
        },
    );
    let mut previous = initial_snapshot(&reg);
    previous.repositories[0] = project_backup(&reg, &s, Some(&save), &attempts);
    previous.aggregate = State::Synchronized;
    reg.revision += 1;
    let mut unrelated = reg.profiles["disk"].clone();
    unrelated.profile_id = ProfileId("other".into());
    reg.profiles.insert("other".into(), unrelated);
    let reconcile = |registry: &Registry, restart| {
        let mut next = initial_snapshot(registry);
        reconcile_observations(&previous, &mut next, registry, restart);
        next.repositories.remove(0)
    };
    assert_eq!(reconcile(&reg, false), previous.repositories[0]);
    let stale = reconcile(&reg, true);
    assert_eq!(stale.state, State::Unavailable);
    assert_eq!(stale.backup.unwrap().commit, Some(save.commit.clone()));
    assert_eq!(stale.destinations, previous.repositories[0].destinations);
    let mut changed = reg.clone();
    changed
        .bindings
        .get_mut(&attempts[0].target.0)
        .unwrap()
        .revision
        .0 += 1;
    let row = reconcile(&changed, false);
    assert_ne!(row.state, State::Synchronized);
    assert!(row.destinations[0].last_verified_sha.is_none());
    assert_eq!(
        row.destinations[1].last_verified_sha.as_ref(),
        Some(&save.commit)
    );
    reg.sources.get_mut(&id).unwrap().ino += 1;
    let replaced = reconcile(&reg, false);
    assert!(replaced.backup.unwrap().commit.is_none());
    assert!(
        replaced
            .destinations
            .iter()
            .all(|d| d.last_verified_sha.is_none())
    );
}
