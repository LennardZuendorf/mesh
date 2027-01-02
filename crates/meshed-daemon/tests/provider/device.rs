use super::*;
use std::os::unix::fs::PermissionsExt;

#[test]
fn transient_device_errors_allow_revalidation_of_the_original_repository() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().canonicalize().unwrap();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
    let path = parent.join("repo");
    fs::create_dir(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    for name in ["HEAD", "config"] {
        fs::write(path.join(name), "").unwrap();
    }
    for name in ["objects", "refs"] {
        fs::create_dir(path.join(name)).unwrap();
    }
    let identity = local_repository(&path).unwrap();
    for errno in [libc::EIO, libc::ENODEV] {
        let error = || std::io::Error::from_raw_os_error(errno);
        assert_eq!(directory_error(error()), BackupError::Unavailable);
        for name in ["HEAD", "objects/info/alternates"] {
            let check = inspect_local(&path, |p| {
                if p == path.join(name) {
                    Err(error())
                } else {
                    fs::symlink_metadata(p)
                }
            });
            assert_eq!(check, Err(BackupError::Unavailable));
            assert_eq!(local_repository(&path), Ok(identity));
        }
    }
    fs::write(path.join("commondir"), "foreign").unwrap();
    assert_eq!(local_repository(&path), Err(BackupError::UnsafePath));
}

struct Disconnect {
    replacement: Option<PathBuf>,
}

impl GitRunner for Disconnect {
    async fn run(
        &self,
        repo: &Path,
        args: &[OsString],
        timeout: Duration,
        input: Option<&[u8]>,
        _env: &[(OsString, OsString)],
        context: &OperationContext,
    ) -> Result<meshed_core::GitOutput, meshed_core::GitError> {
        assert_eq!(args[0], "rev-parse");
        let parent = repo.parent().unwrap();
        fs::rename(repo, parent.join("disconnected")).unwrap();
        let failed = ProcessGitRunner::isolated()
            .run(
                parent,
                args,
                timeout,
                input,
                &[("GIT_DIR".into(), repo.into())],
                context,
            )
            .await?;
        assert!(!failed.status.success());
        if let Some(new) = &self.replacement {
            fs::rename(new, repo).unwrap();
        }
        Ok(failed)
    }
}

#[tokio::test]
async fn disconnection_during_rev_parse_retries_only_the_original_storage() {
    use meshed_core::backup::{
        history::{DEVICE_REF, History},
        scan::{ScanPolicy, scan},
        transport::{Transport as GitTransport, TransportTarget},
    };
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
    let path = base.join("destination");
    History::new(&path).init().await.unwrap();
    let identity = local_repository(&path).unwrap();
    let ctx = Provider::new(&base).context();
    assert_eq!(
        probe_local(&path, identity, &Disconnect { replacement: None }, &ctx).await,
        Err(BackupError::Unavailable)
    );
    fs::rename(base.join("disconnected"), &path).unwrap();
    probe_local(&path, identity, &ProcessGitRunner::isolated(), &ctx)
        .await
        .unwrap();
    let private = base.join("local");
    let history = History::new(&private);
    history.init().await.unwrap();
    let source = base.join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("note"), "reconnected").unwrap();
    let root = fs::File::open(source).unwrap();
    let save = history
        .capture(&root, &scan(&root, &ScanPolicy::default()).unwrap())
        .await
        .unwrap();
    let target = TransportTarget {
        network: None,
        url: path.display().to_string(),
        identity: Some(identity),
        device_ref: DEVICE_REF.into(),
        args: vec![],
        env: vec![("GIT_ALLOW_PROTOCOL".into(), "file".into())],
    };
    let transport = GitTransport::new(&private);
    transport.push(&target, &save.commit).await.unwrap();
    assert_eq!(
        transport.read_device(&target).await.unwrap(),
        Some(save.commit)
    );
    let new = base.join("replacement");
    History::new(&new).init().await.unwrap();
    assert_eq!(
        probe_local(
            &path,
            identity,
            &Disconnect {
                replacement: Some(new)
            },
            &ctx
        )
        .await,
        Err(BackupError::IdentityMismatch)
    );
}
