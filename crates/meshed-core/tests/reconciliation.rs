use meshed_core::{
    Config, OperationContext, OperationId, Remote, Repository,
    legacy::{SyncOptions, SyncReport, sync_repository},
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use tokio_util::sync::CancellationToken;
fn git(p: &Path, a: &[&str]) -> String {
    let o = Command::new("/usr/bin/git")
        .current_dir(p)
        .args(a)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout).unwrap().trim().into()
}
struct Fixture {
    _dir: tempfile::TempDir,
    repo: PathBuf,
    state: PathBuf,
    log: PathBuf,
    config: Config,
}
fn fixture() -> Fixture {
    let d = if cfg!(target_os = "macos") {
        tempfile::tempdir_in("/private/tmp")
    } else {
        tempfile::tempdir()
    }
    .unwrap();
    let p = d.path().join("work");
    fs::create_dir(&p).unwrap();
    git(&p, &["init", "-b", "main"]);
    git(&p, &["config", "user.name", "Fixture"]);
    git(&p, &["config", "user.email", "fixture@example.test"]);
    git(&p, &["config", "gc.auto", "0"]);
    git(&p, &["config", "commit.gpgsign", "false"]);
    git(&p, &["config", "tag.gpgsign", "false"]);
    // The engine spawns its own git and inherits the ambient configuration, so a
    // global core.hooksPath (this fleet sets one) would shadow every hook this
    // fixture installs and the hook assertions would silently test nothing.
    // Pin the hook directory locally: local config outranks global.
    let hooks = p.join(".git/hooks");
    git(&p, &["config", "core.hooksPath", hooks.to_str().unwrap()]);
    fs::write(p.join("tracked"), "old").unwrap();
    git(&p, &["add", "."]);
    git(&p, &["commit", "-m", "initial"]);
    let mut remotes = vec![];
    for name in ["origin", "mirror"] {
        let r = d.path().join(format!("{name}.git"));
        git(
            d.path(),
            &["init", "--bare", "-b", "main", r.to_str().unwrap()],
        );
        git(&p, &["remote", "add", name, r.to_str().unwrap()]);
        git(&p, &["push", name, "main"]);
        remotes.push(Remote {
            name: name.into(),
            url: r.to_str().unwrap().into(),
        });
    }
    let state = d.path().join("state");
    let log = d.path().join("log");
    fs::create_dir(&state).unwrap();
    fs::create_dir(&log).unwrap();
    let repo = Repository {
        id: "test".into(),
        path: p.clone(),
        branch: "main".into(),
        commit_message: "chore: sync".into(),
        groups: vec![],
        remotes,
    };
    Fixture {
        _dir: d,
        repo: p,
        state,
        log,
        config: Config {
            repos: vec![repo],
            command_timeout_seconds: 10,
            ssh_auth_sock: None,
        },
    }
}
async fn run(f: &Fixture) -> SyncReport {
    let c = OperationContext {
        operation_id: OperationId("test".into()),
        cancellation: CancellationToken::new(),
    };
    sync_repository(
        &f.config,
        SyncOptions {
            repository: &f.config.repos[0],
            state_dir: &f.state,
            log_dir: &f.log,
            dry_run: false,
            context: &c,
            emit: &mut |s| eprintln!("{s}"),
        },
    )
    .await
    .unwrap()
}
#[tokio::test]
async fn ignored_parent_deletion_preserves_private_siblings() {
    let f = fixture();
    fs::create_dir(f.repo.join("private")).unwrap();
    fs::write(f.repo.join("private/tracked"), "old").unwrap();
    git(&f.repo, &["add", "."]);
    git(&f.repo, &["commit", "-m", "track"]);
    fs::remove_file(f.repo.join("private/tracked")).unwrap();
    fs::write(f.repo.join("private/secret"), "secret").unwrap();
    fs::write(f.repo.join(".gitignore"), "private/\n").unwrap();
    assert!(matches!(run(&f).await, SyncReport::Published { .. }));
    assert_eq!(fs::read(f.repo.join("private/secret")).unwrap(), b"secret");
    assert!(!git(&f.repo, &["ls-tree", "-r", "--name-only", "HEAD"]).contains("private/"));
}
#[tokio::test]
async fn two_parent_pr_from_either_remote_preserves_ancestry() {
    for remote in ["origin", "mirror"] {
        let f = fixture();
        let writer = f._dir.path().join("writer");
        git(
            f._dir.path(),
            &[
                "clone",
                &f.config.repos[0]
                    .remotes
                    .iter()
                    .find(|r| r.name == remote)
                    .unwrap()
                    .url,
                writer.to_str().unwrap(),
            ],
        );
        git(&writer, &["config", "user.name", "Fixture"]);
        git(&writer, &["config", "user.email", "fixture@example.test"]);
        git(&writer, &["config", "commit.gpgsign", "false"]);
        git(&writer, &["checkout", "-b", "pr"]);
        fs::write(writer.join("pr"), "pr").unwrap();
        git(&writer, &["add", "."]);
        git(&writer, &["commit", "-m", "pr"]);
        let pr_head = git(&writer, &["rev-parse", "HEAD"]);
        git(&writer, &["checkout", "main"]);
        fs::write(writer.join("remote"), "remote").unwrap();
        git(&writer, &["add", "."]);
        git(&writer, &["commit", "-m", "remote"]);
        let base_head = git(&writer, &["rev-parse", "HEAD"]);
        git(&writer, &["merge", "--no-ff", "--no-edit", "pr"]);
        let remote_head = git(&writer, &["rev-parse", "HEAD"]);
        assert_eq!(git(&writer, &["rev-parse", "HEAD^1"]), base_head);
        assert_eq!(git(&writer, &["rev-parse", "HEAD^2"]), pr_head);
        git(&writer, &["push", "origin", "main"]);
        fs::write(f.repo.join("local"), "local").unwrap();
        assert!(matches!(run(&f).await, SyncReport::Published { .. }));
        let parents = git(&f.repo, &["rev-list", "--parents", "-n", "1", "HEAD"]);
        let p: Vec<_> = parents.split_whitespace().collect();
        assert_eq!(p.len(), 3);
        assert_eq!(p[2], remote_head);
        git(
            &f.repo,
            &["merge-base", "--is-ancestor", &base_head, "HEAD"],
        );
        git(&f.repo, &["merge-base", "--is-ancestor", &pr_head, "HEAD"]);
        for r in &f.config.repos[0].remotes {
            assert_eq!(
                git(f._dir.path(), &["--git-dir", &r.url, "rev-parse", "main"]),
                p[0]
            );
        }
    }
}
#[tokio::test]
async fn group_hook_recreated_deletion_blocks_staging_and_commit() {
    use std::os::unix::fs::PermissionsExt;
    for ignored in [false, true] {
        let mut f = fixture();
        fs::create_dir(f.repo.join("a")).unwrap();
        fs::create_dir(f.repo.join("private")).unwrap();
        fs::write(f.repo.join("private/deleted"), "old").unwrap();
        git(&f.repo, &["add", "."]);
        git(&f.repo, &["commit", "-m", "track"]);
        git(&f.repo, &["rm", "private/deleted"]);
        fs::write(f.repo.join("a/new"), "first").unwrap();
        if ignored {
            fs::write(f.repo.join(".gitignore"), "private/\n").unwrap()
        };
        let hook = f.repo.join(".git/hooks/post-commit");
        let index_snapshot = f._dir.path().join("hook-index");
        fs::write(
            &hook,
            format!(
                "#!/bin/sh\nmkdir -p private\nprintf replacement > private/deleted\ncp '{}' '{}'\n",
                f.repo.join(".git/index").display(),
                index_snapshot.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();
        f.config.repos[0].groups = vec![
            meshed_core::Group {
                path: "a".into(),
                commit_message: "chore: first".into(),
            },
            meshed_core::Group {
                path: "private".into(),
                commit_message: "chore: second".into(),
            },
        ];
        let tips: Vec<_> = f.config.repos[0]
            .remotes
            .iter()
            .map(|r| git(f._dir.path(), &["--git-dir", &r.url, "rev-parse", "main"]))
            .collect();
        assert!(matches!(run(&f).await, SyncReport::Failed));
        assert_eq!(git(&f.repo, &["log", "-1", "--format=%s"]), "chore: first");
        assert_eq!(
            fs::read(&index_snapshot).unwrap(),
            fs::read(f.repo.join(".git/index")).unwrap()
        );
        assert_eq!(
            git(
                &f.repo,
                &["diff", "--cached", "--name-only", "--diff-filter=D"]
            ),
            "private/deleted"
        );
        assert_eq!(
            fs::read(f.repo.join("private/deleted")).unwrap(),
            b"replacement"
        );
        for (r, tip) in f.config.repos[0].remotes.iter().zip(tips) {
            assert_eq!(
                git(f._dir.path(), &["--git-dir", &r.url, "rev-parse", "main"]),
                tip
            )
        }
    }
}
#[tokio::test]
async fn group_preservation_reads_real_index() {
    use std::os::unix::fs::PermissionsExt;
    let mut f = fixture();
    fs::create_dir(f.repo.join("a")).unwrap();
    fs::create_dir(f.repo.join("b")).unwrap();
    fs::write(f.repo.join("a/file"), "a").unwrap();
    fs::write(f.repo.join("b/file"), "staged").unwrap();
    git(&f.repo, &["add", "b/file"]);
    let marker = f._dir.path().join("evidence");
    let hook = f.repo.join(".git/hooks/pre-commit");
    fs::write(
        &hook,
        format!(
            "#!/bin/sh\nGIT_INDEX_FILE='{}' git show :b/file >> '{}'\n",
            f.repo.join(".git/index").display(),
            marker.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();
    f.config.repos[0].groups = vec![
        meshed_core::Group {
            path: "a".into(),
            commit_message: "chore: a".into(),
        },
        meshed_core::Group {
            path: "b".into(),
            commit_message: "chore: b".into(),
        },
    ];
    assert!(matches!(run(&f).await, SyncReport::Published { .. }));
    assert_eq!(fs::read(marker).unwrap(), b"stagedstaged");
    assert_eq!(git(&f.repo, &["show", "HEAD:b/file"]), "staged");
}
#[tokio::test]
async fn unix_non_utf8_filename_survives_reconcile() {
    use std::os::unix::ffi::OsStringExt;
    let f = fixture();
    let name = std::ffi::OsString::from_vec(b"raw-\xff".to_vec());
    if let Err(e) = fs::write(f.repo.join(&name), "x") {
        if e.raw_os_error() == Some(libc::EILSEQ) {
            return;
        }
        panic!("{e}")
    }
    assert!(matches!(run(&f).await, SyncReport::Published { .. }));
    let out = Command::new("/usr/bin/git")
        .current_dir(&f.repo)
        .args(["ls-tree", "-rz", "--name-only", "HEAD"])
        .output()
        .unwrap();
    assert!(out.stdout.split(|b| *b == 0).any(|p| p == b"raw-\xff"));
}
#[tokio::test]
async fn case_aliased_addition_publishes_in_its_index_group_on_first_run() {
    let mut f = fixture();
    let upper = f.repo.join("Agents");
    let lower = f.repo.join("agents");
    fs::create_dir(&upper).unwrap();
    fs::write(upper.join("anchor"), "keep").unwrap();
    fs::write(upper.join("old"), "old task").unwrap();
    git(&f.repo, &["add", "Agents"]);
    git(&f.repo, &["commit", "-m", "seed tasks"]);
    let base = git(&f.repo, &["rev-parse", "HEAD"]);
    let aliased = lower.is_dir();
    if aliased {
        fs::rename(&upper, f.repo.join("temporary")).unwrap();
        fs::rename(f.repo.join("temporary"), &lower).unwrap();
    } else {
        fs::create_dir(&lower).unwrap();
    }
    fs::remove_file(upper.join("old")).unwrap();
    fs::write(lower.join("new"), "new task").unwrap();
    fs::write(f.repo.join("tracked"), "already staged").unwrap();
    git(&f.repo, &["add", "tracked"]);
    assert_eq!(
        git(&f.repo, &["ls-files", "--others", "--exclude-standard"]),
        "agents/new"
    );
    f.config.repos[0].groups.push(meshed_core::Group {
        path: "Agents".into(),
        commit_message: "sync tasks".into(),
    });
    let SyncReport::Published { head } = run(&f).await else {
        panic!("one sync must publish both groups");
    };
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD~2"]), base);
    assert_eq!(
        git(&f.repo, &["log", "-2", "--format=%s"]),
        "chore: sync\nsync tasks"
    );
    let tasks = git(
        &f.repo,
        &["diff", "--no-renames", "--name-only", "HEAD~2", "HEAD~1"],
    );
    let other = git(
        &f.repo,
        &["diff", "--no-renames", "--name-only", "HEAD~1", "HEAD"],
    );
    if aliased {
        assert_eq!(tasks, "Agents/new\nAgents/old");
        assert_eq!(other, "tracked");
        assert_eq!(git(&f.repo, &["show", "HEAD:Agents/new"]), "new task");
    } else {
        assert_eq!(tasks, "Agents/old");
        assert_eq!(other, "agents/new\ntracked");
        assert_eq!(git(&f.repo, &["show", "HEAD:agents/new"]), "new task");
    }
    assert_eq!(git(&f.repo, &["show", "HEAD:tracked"]), "already staged");
    assert!(git(&f.repo, &["status", "--porcelain"]).is_empty());
    for r in &f.config.repos[0].remotes {
        assert_eq!(
            git(f._dir.path(), &["--git-dir", &r.url, "rev-parse", "main"]),
            head
        );
    }
}
