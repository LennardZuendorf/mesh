use meshed_core::{
    OperationId,
    candidate::{RepoGit, changed_paths, validate_candidate},
    git::{OperationContext, ProcessGitRunner},
};
use std::{
    ffi::OsString,
    fs,
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use tokio_util::sync::CancellationToken;
fn git(p: &Path, args: &[&str]) {
    let o = Command::new("/usr/bin/git")
        .current_dir(p)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}
fn fixture() -> (tempfile::TempDir, PathBuf) {
    let d = if cfg!(target_os = "macos") {
        tempfile::tempdir_in("/private/tmp")
    } else {
        tempfile::tempdir()
    }
    .unwrap();
    let p = d.path().join("work :\\\"");
    fs::create_dir(&p).unwrap();
    git(&p, &["init", "-b", "main"]);
    git(&p, &["config", "gc.auto", "0"]);
    git(&p, &["config", "maintenance.auto", "false"]);
    git(&p, &["config", "user.name", "Fixture"]);
    git(&p, &["config", "user.email", "f@example.test"]);
    fs::write(p.join("tracked"), "old").unwrap();
    git(&p, &["add", "."]);
    git(&p, &["commit", "-m", "initial"]);
    (d, p)
}
fn object_snapshot(p: &Path) -> Vec<PathBuf> {
    fn walk(p: &Path, v: &mut Vec<PathBuf>) {
        for e in fs::read_dir(p).unwrap() {
            let e = e.unwrap();
            v.push(e.path());
            if e.file_type().unwrap().is_dir() {
                walk(&e.path(), v)
            }
        }
    }
    let mut v = vec![];
    walk(&p.join(".git/objects"), &mut v);
    v.sort();
    v
}
#[tokio::test]
async fn candidate_separates_tracked_ignored_deletions_from_additions() {
    let (d, p) = fixture();
    fs::remove_file(p.join("tracked")).unwrap();
    fs::write(p.join(".gitignore"), "tracked\nprivate\n").unwrap();
    fs::write(p.join("private"), "secret").unwrap();
    fs::write(p.join("new"), "new").unwrap();
    let i = fs::read(p.join(".git/index")).unwrap();
    let o = object_snapshot(&p);
    let runner = ProcessGitRunner::new(None);
    let c = OperationContext {
        operation_id: OperationId("test".into()),
        cancellation: CancellationToken::new(),
    };
    let g = RepoGit {
        runner: &runner,
        repo: &p,
        timeout: Duration::from_secs(10),
        context: &c,
    };
    let paths = changed_paths(&g).await.unwrap();
    assert!(paths.contains(&OsString::from("tracked")));
    assert!(!paths.contains(&OsString::from("private")));
    validate_candidate(&g, d.path(), &paths).await.unwrap();
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), i);
    assert_eq!(object_snapshot(&p), o);
}
#[tokio::test]
async fn recreated_staged_deletion_preserves_real_index() {
    let (d, p) = fixture();
    git(&p, &["rm", "tracked"]);
    fs::write(p.join("tracked"), "replacement").unwrap();
    let i = fs::read(p.join(".git/index")).unwrap();
    let runner = ProcessGitRunner::new(None);
    let c = OperationContext {
        operation_id: OperationId("test".into()),
        cancellation: CancellationToken::new(),
    };
    let g = RepoGit {
        runner: &runner,
        repo: &p,
        timeout: Duration::from_secs(10),
        context: &c,
    };
    assert!(changed_paths(&g).await.unwrap_err().contains("recreated"));
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), i);
    drop(d);
}
#[tokio::test]
async fn unix_non_utf8_filename_survives_candidate() {
    let (d, p) = fixture();
    let name = OsString::from_vec(b"bad-\xff".to_vec());
    if let Err(e) = fs::write(p.join(&name), "x") {
        if e.raw_os_error() == Some(libc::EILSEQ) {
            return;
        }
        panic!("{e}")
    };
    let runner = ProcessGitRunner::new(None);
    let c = OperationContext {
        operation_id: OperationId("test".into()),
        cancellation: CancellationToken::new(),
    };
    let g = RepoGit {
        runner: &runner,
        repo: &p,
        timeout: Duration::from_secs(10),
        context: &c,
    };
    let paths = changed_paths(&g).await.unwrap();
    assert!(paths.contains(&name));
    validate_candidate(&g, d.path(), &paths).await.unwrap();
}
#[tokio::test]
async fn overlap_preserves_index() {
    let (_d, p) = fixture();
    fs::write(p.join("tracked"), "staged").unwrap();
    git(&p, &["add", "tracked"]);
    fs::write(p.join("tracked"), "unstaged").unwrap();
    let i = fs::read(p.join(".git/index")).unwrap();
    let runner = ProcessGitRunner::new(None);
    let c = OperationContext {
        operation_id: OperationId("test".into()),
        cancellation: CancellationToken::new(),
    };
    let g = RepoGit {
        runner: &runner,
        repo: &p,
        timeout: Duration::from_secs(10),
        context: &c,
    };
    assert!(changed_paths(&g).await.is_err());
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), i)
}
#[tokio::test]
async fn candidate_gitlink_leaves_real_index_unchanged() {
    let (d, p) = fixture();
    let nested = p.join("nested");
    fs::create_dir(&nested).unwrap();
    git(&nested, &["init", "-b", "main"]);
    git(&nested, &["config", "user.name", "Fixture"]);
    git(&nested, &["config", "user.email", "f@example.test"]);
    fs::write(nested.join("file"), "nested").unwrap();
    git(&nested, &["add", "."]);
    git(&nested, &["commit", "-m", "initial"]);
    let i = fs::read(p.join(".git/index")).unwrap();
    let o = object_snapshot(&p);
    let runner = ProcessGitRunner::new(None);
    let c = OperationContext {
        operation_id: OperationId("test".into()),
        cancellation: CancellationToken::new(),
    };
    let g = RepoGit {
        runner: &runner,
        repo: &p,
        timeout: Duration::from_secs(10),
        context: &c,
    };
    let paths = changed_paths(&g).await.unwrap();
    assert!(validate_candidate(&g, d.path(), &paths).await.is_err());
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), i);
    assert_eq!(object_snapshot(&p), o)
}
#[test]
fn nul_parser_and_path_terminator_preserve_bytes() {
    use meshed_core::candidate::{path_output, split_nul};
    use std::os::unix::ffi::OsStrExt;
    assert_eq!(
        split_nul(b"a\xff\0b\n\0"),
        vec![OsString::from_vec(b"a\xff".to_vec()), OsString::from("b\n")]
    );
    assert_eq!(
        path_output(b"/tmp/space \n\n".to_vec())
            .as_os_str()
            .as_bytes(),
        b"/tmp/space \n"
    )
}

#[test]
fn gitlink_detection_uses_nul_entries() {
    use meshed_core::candidate::git_has_gitlink;
    assert!(git_has_gitlink(
        b"100644 abc 0\ta\0"
            .iter()
            .copied()
            .chain(b"160000 abc 0\tx\0".iter().copied())
            .collect::<Vec<_>>()
            .as_slice()
    ));
    assert!(!git_has_gitlink(b"100644 abc 0\t160000 x\0"));
}

#[tokio::test]
async fn checked_git_error_includes_operation_and_status() {
    let (_d, p) = fixture();
    let runner = ProcessGitRunner::new(None);
    let c = OperationContext {
        operation_id: OperationId("test".into()),
        cancellation: CancellationToken::new(),
    };
    let g = RepoGit {
        runner: &runner,
        repo: &p,
        timeout: Duration::from_secs(10),
        context: &c,
    };
    let e = g
        .checked(
            &meshed_core::candidate::args(&["rev-parse", "--verify", "nonexistent-ref"]),
            None,
            &[],
        )
        .await
        .unwrap_err();
    assert!(e.contains("Git rev-parse failed (128)"), "{e}");
}
