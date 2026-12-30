use super::*;

fn archive(size: usize) -> State {
    let paths = (0..size)
        .map(|i| format!("note-{i}").into_bytes())
        .collect::<Vec<_>>();
    let review = serde_json::from_value(json!({
        "nonce":"review","revision":1,"pins":"pins","tips":["tip"],"recreate":false,"declined":false,
        "preview":{"kind":"conflict","id":"saved","local":"local","incoming":"tip","paths":paths},
        "proposed":paths.iter().map(|name| json!({"path":name,"executable":false})).collect::<Vec<_>>()
    })).unwrap();
    State {
        archived: vec![review],
        ..State::default()
    }
}

fn page(offset: usize, preview_id: Option<String>) -> SyncCommand {
    SyncCommand::Inspect {
        source_id: RootId("notes".into()),
        path: None,
        archived: true,
        preview_id,
        offset,
        byte_offset: 0,
        tip: None,
    }
}

#[tokio::test]
async fn archive_offsets_survive_exclusions_between_pages() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap();
    let folder = path.join("working");
    std::fs::create_dir(&folder).unwrap();
    let root = std::fs::File::open(&folder).unwrap();
    let history = History::new(path.join("history"));
    history.init().await.unwrap();
    let rules = ScanPolicy::default();
    let state = archive(35);
    let before = scan(&root, &rules).unwrap();
    let first = inspect(&state, &history, &before, &rules, &page(0, None))
        .await
        .unwrap();
    assert_eq!(first["archives"].as_array().unwrap().len(), 32);
    let next = page(
        first["next_offset"].as_u64().unwrap() as usize,
        Some(first["preview_id"].as_str().unwrap().to_owned()),
    );
    std::fs::write(folder.join(".gitignore"), "note-0\nnote-33\n").unwrap();
    let after = scan(&root, &rules).unwrap();
    let second = inspect(&state, &history, &after, &rules, &next)
        .await
        .unwrap();
    let entries = second["archives"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(
        entries[0]["path"],
        json!(RelativePath::from_bytes(b"note-32"))
    );
    assert_eq!(
        entries[1]["path"],
        json!(RelativePath::from_bytes(b"note-34"))
    );
    assert!(second["next_offset"].is_null());
}

#[tokio::test]
async fn ignored_archive_yields_the_runner_and_still_allows_targeted_reads() {
    let f = crate::watch::fixture::Fixture::new();
    let owner = &f.service.owner;
    let runner = owner.runner().await.unwrap();
    let folder = f.path("a/Notes");
    std::fs::write(folder.join(".gitignore"), "note-*\n!note-4096\n").unwrap();
    let root = std::fs::File::open(&folder).unwrap();
    let history = History::new(owner.state.join("history-notes"));
    history.init().await.unwrap();
    let mut rules = ScanPolicy::default();
    let current = scan(&root, &rules).unwrap();
    history.retain_exclusions(&current, &mut rules).unwrap();
    let state = archive(4097);
    let version = digest(("saved", "saved", &state.archived[0].proposed)).unwrap();
    let ((), first) = tokio::join!(biased;
        async {
            let _runner = owner.runner().await.unwrap();
            let other = std::fs::File::open(f.path("b/Notes")).unwrap();
            scan(&other, &ScanPolicy::default()).unwrap();
        },
        async {
            let result = inspect(&state,&history,&current,&rules,&page(0,None)).await.unwrap();
            drop(runner);
            result
        }
    );
    assert_eq!(first["archives"], json!([]));
    assert_eq!(first["next_offset"], 32);
    let _runner = owner.runner().await.unwrap();
    let mut cmd = page(0, Some(version));
    if let SyncCommand::Inspect { path, .. } = &mut cmd {
        *path = Some(RelativePath::from_bytes(b"note-4096"));
    }
    let item = inspect(&state, &history, &current, &rules, &cmd)
        .await
        .unwrap();
    assert_eq!(item["length"], 0);
    let next = page(32, Some(first["preview_id"].as_str().unwrap().to_owned()));
    let second = inspect(&state, &history, &current, &rules, &next)
        .await
        .unwrap();
    assert_eq!(second["archives"], json!([]));
    assert_eq!(second["next_offset"], 64);
}

#[tokio::test]
async fn archive_fails_when_retained_policy_cannot_be_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap();
    let history = History::new(path.join("history"));
    history.init().await.unwrap();
    let folder = path.join("working");
    std::fs::create_dir(&folder).unwrap();
    let root = std::fs::File::open(folder).unwrap();
    let rules = ScanPolicy::default();
    let current = scan(&root, &rules).unwrap();
    std::fs::write(path.join("history/mesh-policy.json"), b"broken").unwrap();
    assert_eq!(
        inspect(&archive(35), &history, &current, &rules, &page(0, None)).await,
        Err(BackupError::Unverified)
    );
}
