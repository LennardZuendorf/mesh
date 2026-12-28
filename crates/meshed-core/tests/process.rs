use meshed_core::{GitRunner, OperationContext, OperationId, ProcessGitRunner, acquire_lock};
use std::{ffi::OsString, time::Duration};
use tokio_util::sync::CancellationToken;
fn context() -> OperationContext {
    OperationContext {
        operation_id: OperationId("test".into()),
        cancellation: CancellationToken::new(),
    }
}
fn args(values: &[&str]) -> Vec<OsString> {
    values.iter().map(OsString::from).collect()
}

#[test]
fn source_excludes_follows_the_open_directory_and_rechecks_includes() {
    use std::{fs, path::PathBuf, process::Command};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("notes");
    let moved = dir.path().join("moved");
    let init = || {
        assert!(
            Command::new("/usr/bin/git")
                .env_clear()
                .env("HOME", dir.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(["init", "-q"])
                .arg(&root)
                .status()
                .unwrap()
                .success()
        );
    };
    init();
    let opened = fs::File::open(&root).unwrap();
    fs::rename(&root, &moved).unwrap();
    init();
    fs::write(moved.join(".git/config"), "[include]\n path = local.inc\n").unwrap();
    let include = moved.join(".git/local.inc");
    for (setting, expected) in [
        ("", false),
        ("ignoreCase = yes", true),
        ("ignoreCase = off", false),
    ] {
        fs::write(&include, format!("[core]\n {setting}\n")).unwrap();
        assert_eq!(
            ProcessGitRunner::source_ignore_case(&opened).unwrap(),
            expected
        );
    }
    fs::write(&include, "[core]\n ignoreCase = invalid\n").unwrap();
    assert!(ProcessGitRunner::source_ignore_case(&opened).is_err());
    for path in [".git/info/extra", "/dev/null"] {
        fs::write(&include, format!("[core]\n excludesFile = {path}\n")).unwrap();
        assert_eq!(
            ProcessGitRunner::source_excludes(&opened).unwrap(),
            Some(PathBuf::from(path))
        );
    }
    fs::write(include, "[malformed").unwrap();
    assert!(ProcessGitRunner::source_excludes(&opened).is_err());
}

#[tokio::test]
async fn raw_git_tree_roundtrips_invalid_utf8() {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        std::process::Command::new("/usr/bin/git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );
    let r = ProcessGitRunner::new(None);
    let c = context();
    let timeout = Duration::from_secs(5);
    let blob = r
        .run(
            dir.path(),
            &args(&["hash-object", "-w", "--stdin"]),
            timeout,
            Some(b"x"),
            &[],
            &c,
        )
        .await
        .unwrap();
    assert!(blob.status.success());
    let mut entry = b"100644 blob ".to_vec();
    entry.extend_from_slice(blob.stdout.strip_suffix(b"\n").unwrap());
    entry.extend_from_slice(b"\tbad\xffname\0");
    let tree = r
        .run(
            dir.path(),
            &args(&["mktree", "-z"]),
            timeout,
            Some(&entry),
            &[],
            &c,
        )
        .await
        .unwrap();
    assert!(tree.status.success());
    let oid = std::str::from_utf8(tree.stdout.strip_suffix(b"\n").unwrap()).unwrap();
    let out = r
        .run(
            dir.path(),
            &args(&["ls-tree", "-rz", oid]),
            timeout,
            None,
            &[],
            &c,
        )
        .await
        .unwrap();
    assert!(out.status.success());
    assert!(out.stdout.ends_with(b"\tbad\xffname\0"));
}
#[test]
fn replacement_lock_is_not_removed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lock");
    let guard = acquire_lock(&path).unwrap().unwrap();
    assert!(acquire_lock(&path).unwrap().is_none());
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, b"replacement").unwrap();
    drop(guard);
    assert_eq!(std::fs::read(&path).unwrap(), b"replacement");
}
#[tokio::test]
async fn cancellation_and_timeout_stop_git() {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        std::process::Command::new("/usr/bin/git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );
    let r = ProcessGitRunner::new(None);
    let c = context();
    let cmd = args(&["-c", "alias.wait=!sleep 30", "wait"]);
    assert!(
        r.run(dir.path(), &cmd, Duration::from_millis(100), None, &[], &c)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("timed out")
    );
    let c = context();
    c.cancellation.cancel();
    assert!(
        r.run(dir.path(), &cmd, Duration::from_secs(5), None, &[], &c)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("cancelled")
    );
}
#[tokio::test]
async fn output_overflow_terminates_child_group() {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        std::process::Command::new("/usr/bin/git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );
    let r = ProcessGitRunner::new(None);
    let c = context();
    let cmd = args(&[
        "-c",
        "alias.flood=!sleep 30 & echo $! > descendant.pid; head -c 9000000 /dev/zero; head -c 9000000 /dev/zero >&2; wait",
        "flood",
    ]);
    assert!(
        r.run(dir.path(), &cmd, Duration::from_secs(10), None, &[], &c)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("16 MiB")
    );
    let pid: i32 = std::fs::read_to_string(dir.path().join("descendant.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    for _ in 0..100 {
        if unsafe { libc::kill(pid, 0) } == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("descendant {pid} survived output overflow");
}

#[tokio::test]
async fn timeout_kills_descendant_process_group() {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        std::process::Command::new("/usr/bin/git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );
    let r = ProcessGitRunner::new(None);
    let c = context();
    let cmd = args(&[
        "-c",
        "alias.wait=!sleep 30 & echo $! > child.tmp && mv child.tmp descendant.pid; wait",
        "wait",
    ]);
    assert!(
        r.run(dir.path(), &cmd, Duration::from_millis(500), None, &[], &c)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("timed out")
    );
    let pid: i32 = std::fs::read_to_string(dir.path().join("descendant.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let mut gone = false;
    for _ in 0..100 {
        if unsafe { libc::kill(pid, 0) } == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(gone, "descendant {pid} survived timeout");
}

#[tokio::test]
async fn cancellation_kills_running_descendant() {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        std::process::Command::new("/usr/bin/git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );
    let r = ProcessGitRunner::new(None);
    let c = context();
    let cmd = args(&[
        "-c",
        "alias.wait=!sleep 30 & echo $! > child.tmp && mv child.tmp descendant.pid; wait",
        "wait",
    ]);
    let run = r.run(dir.path(), &cmd, Duration::from_secs(10), None, &[], &c);
    let cancel = async {
        for _ in 0..200 {
            if dir.path().join("descendant.pid").exists() {
                c.cancellation.cancel();
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("child did not start");
    };
    let (result, ()) = tokio::join!(run, cancel);
    assert!(result.err().unwrap().to_string().contains("cancelled"));
    let pid: i32 = std::fs::read_to_string(dir.path().join("descendant.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let mut gone = false;
    for _ in 0..100 {
        if unsafe { libc::kill(pid, 0) } == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(gone, "descendant {pid} survived cancellation");
}

#[test]
fn lock_receipt_and_directory_permissions_follow_v1() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("private");
    meshed_core::ensure_directory(&dir).unwrap();
    assert_eq!(
        std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let path = dir.join("lock");
    let _guard = acquire_lock(&path).unwrap().unwrap();
    let receipt: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(receipt["pid"].as_u64(), Some(std::process::id().into()));
    assert!(!receipt["token"].as_str().unwrap().is_empty());
    assert!(!receipt["created"].as_str().unwrap().is_empty());
}

#[tokio::test]
async fn stdin_is_drained_after_both_output_streams_close() {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        std::process::Command::new("/usr/bin/git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );
    let runner = ProcessGitRunner::new(None);
    let context = context();
    let data = vec![b'x'; 100 * 1024];
    let command = args(&[
        "-c",
        "alias.drain=!kill -9 $PPID; exec 1>&- 2>&-; sleep 0.2; cat > received",
        "drain",
    ]);
    let result = runner
        .run(
            dir.path(),
            &command,
            Duration::from_secs(3),
            Some(&data),
            &[],
            &context,
        )
        .await
        .unwrap();
    assert!(!result.status.success());
    for _ in 0..200 {
        if std::fs::read(dir.path().join("received")).is_ok_and(|v| v == data) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("stdin was not fully received");
}

#[tokio::test]
async fn abandoning_run_kills_descendant_group() {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        std::process::Command::new("/usr/bin/git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );
    let path = dir.path().to_owned();
    let task = tokio::spawn(async move {
        let r = ProcessGitRunner::new(None);
        let c = context();
        let command = args(&[
            "-c",
            "alias.wait=!sleep 30 & echo $! > child.tmp && mv child.tmp descendant.pid; wait",
            "wait",
        ]);
        r.run(&path, &command, Duration::from_secs(30), None, &[], &c)
            .await
    });
    let marker = dir.path().join("descendant.pid");
    for _ in 0..200 {
        if marker.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let pid: i32 = std::fs::read_to_string(marker)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    task.abort();
    assert!(matches!(task.await, Err(e) if e.is_cancelled()));
    for _ in 0..100 {
        if unsafe { libc::kill(pid, 0) } == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("descendant {pid} survived an abandoned run");
}

#[test]
fn isolated_children_reject_inherited_policy_and_outbound_transport() {
    // Re-enter this one test with hostile ambient policy, without mutating
    // other tests' environment or relying on the developer's configuration.
    if std::env::var_os("MESH_ISOLATION_FIXTURE").is_none() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join(".gitconfig"), "[user]\nname = Ambient\n").unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "isolated_children_reject_inherited_policy_and_outbound_transport",
            ])
            .env("MESH_ISOLATION_FIXTURE", "1")
            .env("HOME", home.path())
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "user.name")
            .env("GIT_CONFIG_VALUE_0", "Inherited")
            .env("GIT_ALLOW_PROTOCOL", "file")
            .env("GIT_AUTHOR_NAME", "Inherited")
            .env("GIT_DIR", home.path().join("wrong"))
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let r = ProcessGitRunner::isolated();
            let c = context();
            let run = async |a: &[&str]| {
                r.run(dir.path(), &args(a), Duration::from_secs(5), None, &[], &c)
                    .await
                    .unwrap()
            };
            assert!(run(&["init", "--bare", "-q"]).await.status.success());
            assert!(
                run(&["var", "GIT_AUTHOR_IDENT"])
                    .await
                    .stdout
                    .starts_with(b"Mesh <")
            );
            assert_eq!(
                run(&["config", "--get", "core.hooksPath"]).await.stdout,
                b"/dev/null\n"
            );
            assert_eq!(
                run(&["config", "--get", "core.autocrlf"]).await.stdout,
                b"false\n"
            );
            assert!(!run(&["ls-remote", "."]).await.status.success());
            assert!(
                r.run(
                    dir.path(),
                    &args(&["ls-remote", "."]),
                    Duration::from_secs(5),
                    None,
                    &[("GIT_ALLOW_PROTOCOL".into(), "file".into())],
                    &c
                )
                .await
                .unwrap()
                .status
                .success()
            );
        });
}

#[tokio::test]
async fn private_transport_rejects_local_repository_url_rewrites() {
    let dir = tempfile::tempdir().unwrap();
    let runner = ProcessGitRunner::isolated();
    let ctx = context();
    let timeout = Duration::from_secs(5);
    assert!(
        runner
            .run(
                dir.path(),
                &args(&["init", "--bare", "-q"]),
                timeout,
                None,
                &[],
                &ctx
            )
            .await
            .unwrap()
            .status
            .success()
    );
    assert!(
        runner
            .run(
                dir.path(),
                &args(&["config", "url...insteadOf", "approved"]),
                timeout,
                None,
                &[],
                &ctx
            )
            .await
            .unwrap()
            .status
            .success()
    );
    let result = runner
        .run(
            dir.path(),
            &args(&["ls-remote", "--", "approved"]),
            timeout,
            None,
            &[("GIT_ALLOW_PROTOCOL".into(), "file".into())],
            &ctx,
        )
        .await;
    assert!(
        result.is_err(),
        "a local rewrite could replace the approved endpoint"
    );
}
