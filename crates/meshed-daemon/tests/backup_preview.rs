//! folder-backup/7
#[path = "fixtures/backup.rs"]
mod fixture;
use fixture::{Fixture, git};
use meshed_protocol::{ClientId, Revision, backup::*};
use std::fs;

#[tokio::test]
async fn cancel_is_read_only() {
    let f = Fixture::new();
    let path = f.path("registry.json");
    let before = fs::read(&path).unwrap();
    let change = f.add("a");
    fs::write(f.path("a/Notes/work"), "hello").unwrap();
    fs::write(f.path("a/Notes/big"), vec![1u8; 1025]).unwrap();
    let preview = f.service.preview(&f.ctx, change).await.unwrap();
    assert_eq!((preview.included, preview.held, preview.bytes), (1, 1, 5));
    assert_eq!(fs::read(path).unwrap(), before);
    assert!(!f.path("a/Notes/.git").exists());
    assert_eq!(git(&f.path("storage/a"), &["for-each-ref"]), "");
    let mut other = f.ctx.clone();
    other.client_id = ClientId("other".into());
    assert!(
        f.service
            .details(&other, &preview.preview_id, None)
            .is_err()
    );
    let bad = PageCursor {
        revision: Revision(33),
        offset: 0,
    };
    assert!(
        f.service
            .details(&f.ctx, &preview.preview_id, Some(bad))
            .is_err()
    );
    let page = f
        .service
        .details(&f.ctx, &preview.preview_id, None)
        .unwrap();
    assert!(
        page.entries
            .iter()
            .any(|e| e.path.decode().unwrap() == b"big")
    );
}
#[tokio::test]
async fn two_notes_folders() {
    let f = Fixture::new();
    let a = f.service.preview(&f.ctx, f.add("a")).await.unwrap();
    let b = f.service.preview(&f.ctx, f.add("b")).await.unwrap();
    assert_ne!(a.bindings[0].binding_id, b.bindings[0].binding_id);
    assert_ne!(a.sources[0].source_id, b.sources[0].source_id);
    assert_eq!(a.profiles[0].profile_id, b.profiles[0].profile_id);
}
#[tokio::test]
async fn own_remote_rejected() {
    let f = Fixture::new();
    let change = f.add("a");
    let repo = f.path("a/Notes");
    git(&repo, &["init", "-b", "main"]);
    git(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            f.path("storage/a").to_str().unwrap(),
        ],
    );
    assert_eq!(
        f.service.preview(&f.ctx, change).await.unwrap_err(),
        BackupError::Collision
    );
}

#[tokio::test]
async fn effective_fetch_and_push_aliases_cannot_target_the_backup_disk() {
    for (scope, rewrite) in [
        ("--local", "insteadOf"),
        ("--worktree", "pushInsteadOf"),
        ("--worktree", "insteadOf"),
        ("--local", "pushInsteadOf"),
    ] {
        let f = Fixture::new();
        let change = f.add("a");
        let repo = f.path("a/Notes");
        git(&repo, &["init", "-b", "main"]);
        git(&repo, &["config", "extensions.worktreeConfig", "true"]);
        git(
            &repo,
            &["config", scope, "remote.team.notes.url", "archive:a"],
        );
        let key = format!("url.file://{}/.{rewrite}", f.path("storage").display());
        git(&repo, &["config", scope, &key, "archive:"]);
        let before = fs::read(f.path("registry.json")).unwrap();
        assert_eq!(
            f.service.preview(&f.ctx, change).await.err(),
            Some(BackupError::Collision),
            "{scope} {rewrite}"
        );
        assert_eq!(fs::read(f.path("registry.json")).unwrap(), before);
        assert!(git(&f.path("storage/a"), &["for-each-ref"]).is_empty());
    }
}

#[tokio::test]
async fn effective_absolute_scp_paths_block_preview_before_provider_access() {
    use meshed_daemon::provider::Provider;
    use std::os::unix::fs::PermissionsExt;

    let mut f = Fixture::new();
    let tool = f.path("provider");
    fs::write(&tool, "#!/bin/sh\ntouch \"$0.called\"\nexit 1\n").unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
    f.service.provider = Provider::with_tools(&f.path("state"), &tool, &tool);
    let mut registry = f.service.registry().unwrap();
    let profile = registry.profiles.get_mut("disk").unwrap();
    profile.host = "example.test".into();
    profile.owner = "team".into();
    profile.account = Account::Generic { name: "git".into() };
    profile.transport = Transport::Ssh {
        agent: f.path("agent").display().to_string(),
    };
    let before = serde_json::to_vec(&registry).unwrap();
    fs::write(f.path("registry.json"), &before).unwrap();
    let mut change = f.add("a");
    if let Change::Add { destinations, .. } = &mut change {
        destinations[0].location = Some(Location {
            url: "ssh://git@example.test/team/notes.git".into(),
        });
    }
    let repo = f.path("a/Notes");
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["remote", "add", "origin", "alias:notes.git"]);
    let mut errors = Vec::new();
    for rewrite in ["insteadOf", "pushInsteadOf"] {
        let key = format!("url.git@example.test:/team/.{rewrite}");
        git(&repo, &["config", &key, "alias:"]);
        errors.push(f.service.preview(&f.ctx, change.clone()).await.err());
        git(&repo, &["config", "--unset", &key]);
    }
    assert_eq!(errors, vec![Some(BackupError::Collision); 2]);
    assert!(!f.path("provider.called").exists());
    assert_eq!(fs::read(f.path("registry.json")).unwrap(), before);
}

#[tokio::test]
async fn global_and_xdg_rewrites_cannot_hide_source_remotes() {
    // Keep user configuration isolated from the test harness and its other threads.
    if std::env::var_os("MESH_REMOTE_FIXTURE").is_none() {
        let home = tempfile::tempdir_in(fs::canonicalize("/tmp").unwrap()).unwrap();
        let xdg = home.path().join("custom");
        fs::create_dir_all(xdg.join("git")).unwrap();
        for (file, prefix) in [
            (home.path().join(".gitconfig"), "global"),
            (xdg.join("git/config"), "xdg"),
        ] {
            fs::write(
                file,
                format!(
                    "[url \"../../storage/\"]\n insteadOf = {prefix}-fetch:\n pushInsteadOf = {prefix}-push:\n"
                ),
            )
            .unwrap();
        }
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "global_and_xdg_rewrites_cannot_hide_source_remotes",
            ])
            .env_clear()
            .current_dir(home.path())
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", &xdg)
            .env("PATH", "/usr/bin:/bin")
            .env("MESH_REMOTE_FIXTURE", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_DIR", "/nonexistent")
            .status()
            .unwrap();
        assert!(child.success());
        return;
    }

    let f = Fixture::new();
    let change = f.add("a");
    let repo = f.path("a/Notes");
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["remote", "add", "origin", "other:a"]);
    f.service.preview(&f.ctx, change.clone()).await.unwrap();
    let mut results = Vec::new();
    for alias in [
        "global-fetch:a",
        "global-push:a",
        "xdg-fetch:a",
        "xdg-push:a",
    ] {
        git(&repo, &["config", "remote.origin.url", alias]);
        results.push(f.service.preview(&f.ctx, change.clone()).await.err());
    }
    assert_eq!(results, vec![Some(BackupError::Collision); 4]);
    assert!(git(&f.path("storage/a"), &["for-each-ref"]).is_empty());

    // Private storage rejects any URL rewrite in its effective configuration.
    let history = meshed_core::backup::history::History::new(f.path("state/private"));
    history.init().await.unwrap();
    assert!(history.tip().await.unwrap().is_none());
}

#[tokio::test]
async fn every_explicit_push_url_is_checked_after_rewriting() {
    let f = Fixture::new();
    let change = f.add("a");
    let repo = f.path("a/Notes");
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["remote", "add", "origin", "archive:a"]);
    let base = f.path("storage");
    let key = format!("url.{}/.pushInsteadOf", base.display());
    git(&repo, &["config", &key, "archive:"]);
    // Explicit push URLs disable pushInsteadOf, but ordinary insteadOf still applies.
    git(&repo, &["config", "remote.origin.pushurl", "other:repo"]);
    f.service.preview(&f.ctx, change.clone()).await.unwrap();
    let key = format!("url.{}/.insteadOf", base.display());
    git(&repo, &["config", &key, "backup:"]);
    git(
        &repo,
        &["config", "--add", "remote.origin.pushurl", "backup:a"],
    );
    assert_eq!(
        f.service.preview(&f.ctx, change).await.err(),
        Some(BackupError::Collision)
    );
}

#[tokio::test]
async fn relative_remote_with_a_colon_after_a_slash_is_local_storage() {
    let f = Fixture::new();
    let mut change = f.add("a");
    let repo = f.path("a/Notes");
    git(&repo, &["init", "-b", "main"]);
    fs::rename(f.path("storage/a"), f.path("storage/notes:archive")).unwrap();
    if let Change::Add { destinations, .. } = &mut change {
        destinations[0].location = Some(Location {
            url: f.path("storage/notes:archive").display().to_string(),
        });
    }
    git(
        &repo,
        &["remote", "add", "origin", "../../storage/notes:archive"],
    );
    assert_eq!(
        f.service.preview(&f.ctx, change).await.err(),
        Some(BackupError::Collision)
    );
}

#[tokio::test]
async fn slash_aliases_use_the_effective_fetch_and_push_locations() {
    let f = Fixture::new();
    let change = f.add("a");
    let repo = f.path("a/Notes");
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["remote", "add", "origin", "work/a"]);
    let distinct = "url.https://example.test/team/.insteadOf";
    git(&repo, &["config", distinct, "work/"]);
    f.service.preview(&f.ctx, change.clone()).await.unwrap();
    fs::write(repo.join("work"), "a regular file, not a local remote").unwrap();
    f.service.preview(&f.ctx, change.clone()).await.unwrap();

    let base = f.path("storage");
    for kind in ["pushInsteadOf", "insteadOf"] {
        if kind == "insteadOf" {
            git(&repo, &["config", "--unset", distinct]);
        }
        let key = format!("url.{}/.{kind}", base.display());
        git(&repo, &["config", &key, "work/"]);
        assert_eq!(
            f.service.preview(&f.ctx, change.clone()).await.err(),
            Some(BackupError::Collision),
            "{kind}"
        );
        git(&repo, &["config", "--unset", &key]);
    }
    // Without a rewrite this is an unresolved local remote.
    assert_eq!(
        f.service.preview(&f.ctx, change).await.err(),
        Some(BackupError::UnsafePath)
    );
}

#[tokio::test]
async fn rewriting_a_raw_backup_path_away_still_blocks_enrollment() {
    let f = Fixture::new();
    let change = f.add("a");
    let repo = f.path("a/Notes");
    git(&repo, &["init", "-b", "main"]);
    let disk = f.path("storage/a");
    let url = disk.to_str().unwrap();
    git(&repo, &["remote", "add", "origin", url]);
    git(&repo, &["config", "url.other:repo.insteadOf", url]);
    assert_eq!(git(&repo, &["remote", "get-url", "origin"]), "other:repo");
    assert_eq!(
        f.service.preview(&f.ctx, change).await.err(),
        Some(BackupError::Collision)
    );
}

#[tokio::test]
async fn ambiguous_remote_lines_and_empty_urls_are_rejected() {
    let f = Fixture::new();
    let change = f.add("a");
    let repo = f.path("a/Notes");
    git(&repo, &["init", "-b", "main"]);
    let config = repo.join(".git/config");
    let base = fs::read_to_string(&config).unwrap();
    // Git versions differ in how the config writer quotes control bytes.
    // Pin the fixture's representation and check what the reader actually sees.
    for (encoded, expected) in [
        ("one:repo\\ntwo:repo", "one:repo\ntwo:repo"),
        ("one:repo\rtwo:repo", "one:repo\rtwo:repo"),
        ("", ""),
    ] {
        fs::write(
            &config,
            format!("{base}\n[remote \"origin\"]\n  url = \"{encoded}\"\n"),
        )
        .unwrap();
        assert_eq!(
            git(&repo, &["config", "--null", "--get", "remote.origin.url"]),
            format!("{expected}\0"),
            "stored URL for {encoded:?}"
        );
        assert_eq!(
            f.service.preview(&f.ctx, change.clone()).await.err(),
            Some(BackupError::Invalid),
            "preview with URL {expected:?}"
        );
    }
    fs::write(config, base).unwrap();
    git(&repo, &["config", "remote.origin.url", "alias:repo"]);
    git(&repo, &["config", "url.missing/.insteadOf", "alias:"]);
    assert_eq!(
        f.service.preview(&f.ctx, change).await.err(),
        Some(BackupError::UnsafePath)
    );
}

#[tokio::test]
async fn preview_waits_for_a_transient_capture_lock() {
    let f = Fixture::new();
    let change = f.add("a");
    let file = std::fs::File::open(f.path("a/Notes")).unwrap();
    file.try_lock().unwrap();
    let (result, ()) = tokio::join!(f.service.preview(&f.ctx, change), async {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        drop(file)
    });
    result.unwrap();
}

#[tokio::test]
async fn local_file_url_cannot_alias_source_remote() {
    let f = Fixture::new();
    let change = f.add("a");
    let repo = f.path("a/Notes");
    git(&repo, &["init", "-b", "main"]);
    for (host, path) in [
        ("", "storage/a"),
        ("", "storage/%61"),
        ("localhost", "storage/a"),
    ] {
        let url = format!("file://{host}{}", f.path(path).display());
        git(&repo, &["config", "remote.origin.url", &url]);
        assert_eq!(
            f.service.preview(&f.ctx, change.clone()).await.unwrap_err(),
            BackupError::Collision
        );
    }
}

#[tokio::test]
async fn working_tree_preview_preserves_the_git_directory() {
    let f = Fixture::new();
    let change = f.add("a");
    let repo = f.path("a/Notes");
    git(&repo, &["init", "-b", "main"]);
    let head = fs::read(repo.join(".git/HEAD")).unwrap();
    let config = fs::read(repo.join(".git/config")).unwrap();
    fs::write(repo.join("hello"), "world").unwrap();
    let preview = f.service.preview(&f.ctx, change).await.unwrap();
    assert_eq!(preview.included, 1);
    assert_eq!(fs::read(repo.join(".git/HEAD")).unwrap(), head);
    assert_eq!(fs::read(repo.join(".git/config")).unwrap(), config);
}

#[tokio::test]
async fn byte_limited_disclosure_resumes_at_the_first_complete_unread_name() {
    let f = Fixture::new();
    let part = "\u{1}".repeat(220);
    let nested = f.path("a/Notes").join(&part).join(&part).join(&part);
    fs::create_dir_all(&nested).unwrap();
    let mut names = std::collections::BTreeSet::new();
    for n in 0..96 {
        let path = nested.join(format!("held\n{n}"));
        fs::write(&path, [0; 1025]).unwrap();
        names.insert(
            path.strip_prefix(f.path("a/Notes"))
                .unwrap()
                .as_os_str()
                .as_encoded_bytes()
                .to_vec(),
        );
    }
    let preview = f.service.preview(&f.ctx, f.add("a")).await.unwrap();
    let mut cursor = None;
    let mut pages = 0;
    loop {
        let page = f
            .service
            .details(&f.ctx, &preview.preview_id, cursor)
            .unwrap();
        assert!(serde_json::to_vec(&page).unwrap().len() <= MAX_PAGE_BYTES);
        for entry in page.entries {
            assert_eq!(entry.reason, "oversized");
            assert!(names.remove(&entry.path.decode().unwrap()));
        }
        pages += 1;
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
    }
    assert!(names.is_empty());
    assert_eq!(pages, 2);
}
