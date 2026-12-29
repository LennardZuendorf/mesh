#[test]
fn disconnected_device_errors_retry_but_unsafe_paths_do_not() {
    use meshed_core::backup::transport::{TransportError, local_directory_error};
    let classify = |errno| local_directory_error(std::io::Error::from_raw_os_error(errno));
    for errno in [
        libc::EIO,
        libc::ENODEV,
        libc::ENXIO,
        libc::ESTALE,
        libc::ETIMEDOUT,
        libc::ENOTCONN,
    ] {
        assert_eq!(
            classify(errno),
            TransportError::Unavailable,
            "errno {errno}"
        );
    }
    for errno in [libc::ELOOP, libc::ENOTDIR, libc::EACCES, libc::EPERM] {
        assert_eq!(classify(errno), TransportError::Changed, "errno {errno}");
    }
}

#[test]
fn local_account_matches_effective_user() {
    let output = std::process::Command::new("/usr/bin/id")
        .arg("-un")
        .env_clear()
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        meshed_core::backup::local_user().unwrap(),
        std::str::from_utf8(&output.stdout).unwrap().trim_end()
    );
}

// An ordinary push can recreate a deleted branch, or fast-forward a ref that
// was rewound after inspection. Only the advertisement in the push is current.
#[tokio::test]
async fn push_requires_the_advertised_predecessor_and_explicit_initial_creation() {
    use meshed_core::backup::transport::{ExpectedRef, Transport, TransportTarget};
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt},
        path::Path,
    };

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("/usr/bin/git")
            .current_dir(dir)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", "/dev/null")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.test"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out.stderr);
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let from = root.join("local");
    let to = root.join("remote");
    for repo in [&root, &from, &to] {
        if repo != &root {
            fs::create_dir(repo).unwrap();
            git(repo, &["init", "--bare", "--template="]);
        }
        fs::set_permissions(repo, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let meta = fs::metadata(&to).unwrap();
    let target = TransportTarget {
        url: to.to_str().unwrap().into(),
        device_ref: "refs/heads/planned".into(),
        args: vec![],
        env: vec![("GIT_ALLOW_PROTOCOL".into(), "file".into())],
        identity: Some((meta.dev(), meta.ino())),
    };
    let tree = git(&from, &["mktree"]);
    let a = git(&from, &["commit-tree", &tree, "-m", "a"]);
    let b = git(&from, &["commit-tree", &tree, "-p", &a, "-m", "b"]);
    let c = git(&from, &["commit-tree", &tree, "-p", &b, "-m", "c"]);
    let transport = Transport::new(&from);
    transport
        .push_exact(&target, &a, ExpectedRef::Create)
        .await
        .unwrap();
    assert!(
        transport
            .push_exact(&target, &b, ExpectedRef::Create)
            .await
            .is_err()
    );
    transport
        .push_exact(&target, &b, ExpectedRef::At(&a))
        .await
        .unwrap();
    assert!(
        transport
            .push_exact(&target, &c, ExpectedRef::At(&a))
            .await
            .is_err()
    );
    assert_eq!(
        transport.read_device(&target).await.unwrap().as_ref(),
        Some(&b)
    );
    git(&to, &["update-ref", &target.device_ref, &a, &b]);
    assert!(
        transport
            .push_exact(&target, &c, ExpectedRef::At(&b))
            .await
            .is_err()
    );
    assert_eq!(
        transport.read_device(&target).await.unwrap().as_ref(),
        Some(&a)
    );
    git(&to, &["update-ref", "-d", &target.device_ref, &a]);
    assert!(
        transport
            .push_exact(&target, &c, ExpectedRef::At(&b))
            .await
            .is_err()
    );
    assert_eq!(transport.read_device(&target).await.unwrap(), None);
}
