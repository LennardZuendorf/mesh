use super::fixture::git;
use super::*;
use std::path::{Path, PathBuf};

fn author(f: &Fixture) -> PathBuf {
    let dir = f.path("peer");
    fs::create_dir(&dir).unwrap();
    git(&dir, &["init", "-b", "main"]);
    git(&dir, &["config", "user.name", "Test"]);
    git(&dir, &["config", "user.email", "test@example.invalid"]);
    dir
}

fn publish(dir: &Path, destination: &Path, branch: &str) -> String {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-m", "fixture"]);
    git(
        dir,
        &[
            "push",
            "--",
            destination.to_str().unwrap(),
            &format!("HEAD:{branch}"),
        ],
    );
    git(dir, &["rev-parse", "HEAD"])
}

async fn details(f: &Fixture, a: &Actor, p: &Preview) -> Vec<(Vec<u8>, String)> {
    let mut result = Vec::new();
    let mut cursor = None;
    loop {
        let request = BackupCommand::Details {
            preview_id: p.preview_id.clone(),
            cursor,
        };
        let CommandResultV1::Backup(BackupReply::Details(page)) =
            command(f, a, request, None).await.unwrap()
        else {
            panic!()
        };
        for row in page.entries {
            result.push((row.path.decode().unwrap(), row.reason));
        }
        cursor = page.next;
        if cursor.is_none() {
            return result;
        }
    }
}

#[tokio::test]
async fn incoming_pages_pin_every_branch_and_preserve_local_only_files() {
    let f = Fixture::new();
    let a = start(&f).await;
    let root = f.path("a/Notes");
    fs::write(root.join("mine"), "mine").unwrap();
    fs::write(root.join("both"), "here").unwrap();
    let destinations = vec![
        f.destination("empty", Role::Primary),
        f.destination("copy", Role::Copy),
    ];
    let change = Change::Synchronize {
        path: root.display().to_string(),
        label: "Notes".into(),
        exclusions: vec![],
        destinations,
    };
    let dir = author(&f);
    fs::write(dir.join("both"), "there").unwrap();
    for i in 0..105 {
        fs::write(dir.join(format!("incoming-{i}")), "outside").unwrap();
    }
    let tip = publish(&dir, &f.path("storage/copy"), "refs/heads/main");
    let (review, confirm) = prepare(&f, &a, change.clone()).await;
    assert!(
        review
            .effects
            .iter()
            .any(|e| e.contains(&tip) && e.contains("refs/heads/main"))
    );
    let rows = details(&f, &a, &review).await;
    assert_eq!(
        rows.iter()
            .filter(|(p, r)| p.starts_with(b"incoming-") && r.contains("add"))
            .count(),
        105
    );
    assert!(
        rows.iter()
            .any(|(p, r)| p == b"both" && r.contains("overlap"))
    );
    assert!(!rows.iter().any(|(p, _)| p == b"mine"));
    let storage = f.path(&format!("state/history-{}", review.sources[0].source_id.0));
    assert!(!storage.exists());
    assert_eq!(fs::read(root.join("both")).unwrap(), b"here");
    assert!(!root.join("incoming-0").exists());
    assert!(git(&f.path("storage/empty"), &["for-each-ref"]).is_empty());
    assert_eq!(git(&f.path("storage/copy"), &["rev-parse", "main"]), tip);
    fs::write(root.join("both"), "late").unwrap();
    assert_eq!(
        command(&f, &a, confirm, Some("local-drift")).await.unwrap(),
        CommandResultV1::Backup(BackupReply::Error(BackupError::Stale))
    );
    let (_, confirm) = prepare(&f, &a, change).await;
    git(
        &dir,
        &[
            "push",
            "--",
            f.path("storage/empty").to_str().unwrap(),
            "HEAD:refs/heads/main",
        ],
    );
    assert_eq!(
        command(&f, &a, confirm, Some("empty-filled"))
            .await
            .unwrap(),
        CommandResultV1::Backup(BackupReply::Error(BackupError::Stale))
    );
    assert!(f.service.registry().unwrap().sources.is_empty());
    assert!(!storage.exists());
}

#[tokio::test]
async fn upgrade_previews_real_edits_and_deletions_without_importing_objects() {
    use meshed_core::backup::scan::{ScanPolicy, scan};
    let f = Fixture::new();
    let a = start(&f).await;
    let (initial, enable) = prepare(&f, &a, f.add("a")).await;
    command(&f, &a, enable, Some("backup")).await.unwrap();
    let id = initial.sources[0].source_id.clone();
    let base = f.path(&format!("state/history-{}", id.0));
    let history = History::new(&base);
    let work = f.path("a/Notes");
    fs::write(work.join("edit"), "original").unwrap();
    fs::write(work.join("remove"), "prior").unwrap();
    let root = fs::File::open(&work).unwrap();
    let saved = history
        .capture(&root, &scan(&root, &ScanPolicy::default()).unwrap())
        .await
        .unwrap();
    let dir = author(&f);
    git(&dir, &["fetch", base.to_str().unwrap(), &saved.commit]);
    git(&dir, &["checkout", "-B", "main", "FETCH_HEAD"]);
    fs::write(dir.join("edit"), "changed").unwrap();
    fs::remove_file(dir.join("remove")).unwrap();
    let branch = &initial.bindings[0].device_ref;
    let remote = f.path("storage/a");
    let tip = publish(&dir, &remote, branch);
    let (review, confirm) = prepare(
        &f,
        &a,
        Change::Upgrade {
            source_id: id.clone(),
        },
    )
    .await;
    let rows = details(&f, &a, &review).await;
    assert!(
        rows.iter()
            .any(|(p, r)| p == b"edit" && r.contains("edit") && r.contains(branch))
    );
    assert!(
        rows.iter()
            .any(|(p, r)| p == b"remove" && r.contains("delet") && r.contains(branch))
    );
    assert_eq!(history.tip().await.unwrap(), Some(saved.commit));
    assert!(history.version(&tip).await.is_err());
    assert_eq!(fs::read(work.join("remove")).unwrap(), b"prior");
    fs::write(dir.join("edit"), "newer").unwrap();
    publish(&dir, &remote, branch);
    assert_eq!(
        command(&f, &a, confirm, Some("upgrade")).await.unwrap(),
        CommandResultV1::Backup(BackupReply::Error(BackupError::Stale))
    );
    assert_eq!(
        f.service.registry().unwrap().sources[&id.0].mode,
        SourceMode::Backup
    );
}

#[tokio::test]
async fn preview_rejects_excluded_history_and_reads_only_the_selected_branch() {
    let f = Fixture::new();
    let a = start(&f).await;
    let root = f.path("a/Notes");
    let destination = f.destination("remote", Role::Primary);
    let change = Change::Synchronize {
        path: root.display().to_string(),
        label: "Notes".into(),
        exclusions: vec![meshed_protocol::RelativePath::from_bytes(b"excluded")],
        destinations: vec![destination],
    };
    let dir = author(&f);
    let remote = f.path("storage/remote");
    fs::write(dir.join("excluded"), "fixture").unwrap();
    publish(&dir, &remote, "refs/heads/other");
    let (review, _) = prepare(&f, &a, change.clone()).await;
    assert!(details(&f, &a, &review).await.is_empty());
    fs::remove_file(dir.join("excluded")).unwrap();
    fs::write(dir.join("ok"), "ok").unwrap();
    let tip = publish(&dir, &remote, "refs/heads/main");
    assert_eq!(
        command(&f, &a, BackupCommand::Preview(change), None)
            .await
            .unwrap(),
        CommandResultV1::Backup(BackupReply::Error(BackupError::Unverified))
    );
    assert_eq!(git(&remote, &["rev-parse", "main"]), tip);
    assert!(!root.join("ok").exists());
    assert!(f.service.registry().unwrap().sources.is_empty());
}
