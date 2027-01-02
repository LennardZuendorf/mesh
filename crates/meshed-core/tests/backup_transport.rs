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
        network: None,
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

#[tokio::test]
async fn isolated_port_roundtrips_an_exact_pack_without_host_network_or_private_paths() {
    use meshed_core::backup::transport::*;
    use std::sync::{Arc, Mutex};
    #[derive(Default)]
    struct Worker(Mutex<Option<(String, Vec<u8>)>>);
    impl NetworkPort for Worker {
        fn exchange<'a>(
            &'a self,
            url: &'a str,
            reference: &'a str,
            op: Exchange,
        ) -> ExchangeResult<'a> {
            Box::pin(async move {
                assert_eq!(url, "https://example.test/owner/project.git");
                assert_eq!(reference, "refs/heads/main");
                let mut current = self.0.lock().unwrap();
                let mut pack = vec![];
                match op {
                    Exchange::Read => (),
                    Exchange::Publish { old, tip, pack } => {
                        if old.as_ref() != current.as_ref().map(|(id, _)| id) {
                            return Err(TransportError::Changed);
                        }
                        assert!(pack.starts_with(b"PACK"));
                        *current = Some((tip, pack));
                    }
                    Exchange::Fetch(expected) => {
                        let (tip, bytes) = current.as_ref().ok_or(TransportError::Changed)?;
                        assert_eq!(&expected, tip);
                        pack.clone_from(bytes);
                    }
                }
                Ok(Received {
                    tip: current.as_ref().map(|(id, _)| id.clone()),
                    pack,
                })
            })
        }
    }
    let worker = Arc::new(Worker::default());
    let target = TransportTarget {
        network: Some(worker.clone()),
        url: "https://example.test/owner/project.git".into(),
        device_ref: "refs/heads/main".into(),
        identity: None,
        args: vec![],
        env: vec![],
    };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let src = root.join("src.git");
    let dst = root.join("dst.git");
    let git = |repo: &std::path::Path, args: &[&str]| {
        let out = std::process::Command::new("/usr/bin/git")
            .current_dir(repo)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.test"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    for p in [&src, &dst] {
        std::fs::create_dir(p).unwrap();
        git(p, &["init", "--bare", "--template="]);
    }
    // Exercise incompressible data above both the old worker and Git text caps.
    let mut random = std::fs::File::open("/dev/urandom").unwrap();
    let mut file = std::fs::File::create(src.join("payload")).unwrap();
    std::io::copy(
        &mut std::io::Read::take(&mut random, 17 * 1024 * 1024),
        &mut file,
    )
    .unwrap();
    drop(file);
    let blob = git(&src, &["hash-object", "-w", "payload"]);
    git(
        &src,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "100644",
            &blob,
            "payload",
        ],
    );
    let tree = git(&src, &["write-tree"]);

    let commit = git(&src, &["commit-tree", &tree, "-m", "port"]);
    let outgoing = Transport::new(&src);
    assert_eq!(
        outgoing.push(&target, &commit).await,
        Err(TransportError::Denied)
    );
    outgoing
        .push_exact(&target, &commit, ExpectedRef::Create)
        .await
        .unwrap();
    let incoming = Transport::new(&dst);
    incoming.fetch(&target, &commit).await.unwrap();
    assert_eq!(git(&dst, &["cat-file", "-t", &commit]), "commit");
    assert_eq!(git(&dst, &["for-each-ref"]), "");
    assert_eq!(
        outgoing
            .push_exact(&target, &commit, ExpectedRef::Create)
            .await,
        Err(TransportError::Changed)
    );
    assert!(worker.0.lock().unwrap().as_ref().unwrap().1.len() > 16 * 1024 * 1024);
    let update = git(&src, &["commit-tree", &tree, "-p", &commit, "-m", "next"]);
    outgoing
        .push_exact(&target, &update, ExpectedRef::At(&commit))
        .await
        .unwrap();
    assert!(worker.0.lock().unwrap().as_ref().unwrap().1.len() < 1024);
    incoming.fetch(&target, &update).await.unwrap();
    assert_eq!(git(&dst, &["cat-file", "-t", &update]), "commit");
    worker.0.lock().unwrap().as_mut().unwrap().1 = vec![42; 96];
    assert!(incoming.fetch(&target, &update).await.is_err());
}
