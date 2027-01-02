use meshed_client::{ClientError, DaemonClient, DaemonPeer};
use meshed_protocol::SecretBytes;
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    path::Path,
};

#[derive(Debug)]
pub enum RuntimeError {
    Unavailable,
    Unsafe,
    Client(ClientError),
    OwnerChanged,
}

tokio::task_local! {
    // All operations in a single wizard reuse the reviewed endpoint across
    // admin and observer connections, including inside the existing RPC paths.
    pub(crate) static SESSION_PEER: DaemonPeer;
}

pub(crate) enum SessionOwner {
    Existing([u64; 4]),
    Child { pid: u32, directory: [u64; 2] },
}

impl From<io::Error> for RuntimeError {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::Interrupted | io::ErrorKind::TimedOut => {
                Self::Unavailable
            }
            _ => Self::Unsafe,
        }
    }
}

fn private(meta: &Metadata, owner: u32, mode: u32) -> bool {
    meta.uid() == owner && meta.mode() & 0o7777 == mode
}

fn runtime_directory(path: &Path) -> Result<Metadata, RuntimeError> {
    if !path.is_absolute() {
        return Err(RuntimeError::Unsafe);
    }
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir()
        || !private(&meta, unsafe { libc::geteuid() }, 0o700)
        || path.canonicalize()?.as_os_str() != path.as_os_str()
    {
        return Err(RuntimeError::Unsafe);
    }
    Ok(meta)
}

pub(crate) fn session_directory(path: &Path) -> Result<[u64; 2], RuntimeError> {
    let meta = runtime_directory(path)?;
    Ok([meta.dev(), meta.ino()])
}

pub(crate) fn credential(
    path: &Path,
    name: &std::ffi::CStr,
) -> Result<(SecretBytes, [u64; 4]), RuntimeError> {
    let owner = unsafe { libc::geteuid() };
    let initial = runtime_directory(path)?;
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let pinned = dir.metadata()?;
    if !private(&pinned, owner, 0o700)
        || (pinned.dev(), pinned.ino()) != (initial.dev(), initial.ino())
    {
        return Err(RuntimeError::Unsafe);
    }

    // Open relative to the checked directory. A FIFO must not stall authentication.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: openat returned a new descriptor, transferred to this File once.
    let file = unsafe { File::from_raw_fd(fd) };
    let meta = file.metadata()?;
    if !meta.is_file() || !private(&meta, owner, 0o600) || meta.nlink() != 1 || meta.len() != 32 {
        return Err(RuntimeError::Unsafe);
    }
    let mut secret = Vec::new();
    file.take(33).read_to_end(&mut secret)?;
    if secret.len() != 32 {
        return Err(RuntimeError::Unsafe);
    }

    let socket = fs::symlink_metadata(path.join("daemon.sock"))?;
    let current = fs::symlink_metadata(path)?;
    if !socket.file_type().is_socket()
        || socket.uid() != owner
        || (pinned.dev(), pinned.ino()) != (current.dev(), current.ino())
        || !private(&current, owner, 0o700)
    {
        return Err(RuntimeError::Unsafe);
    }
    Ok((
        secret.into(),
        [pinned.dev(), pinned.ino(), socket.dev(), socket.ino()],
    ))
}

pub(crate) fn session_error(error: ClientError) -> RuntimeError {
    if matches!(error, ClientError::UntrustedPeer) {
        RuntimeError::OwnerChanged
    } else {
        RuntimeError::Client(error)
    }
}

pub(crate) async fn session_peer(
    path: &Path,
    owner: SessionOwner,
) -> Result<DaemonPeer, RuntimeError> {
    let name = match owner {
        SessionOwner::Existing(_) => c"observer.credential",
        SessionOwner::Child { .. } => c"admin.credential",
    };
    let (secret, endpoint) = credential(path, name)?;
    let pid = match owner {
        SessionOwner::Existing(reviewed) if endpoint == reviewed => None,
        SessionOwner::Child { pid, directory } if endpoint[..2] == directory => Some(pid),
        _ => return Err(RuntimeError::OwnerChanged),
    };
    DaemonClient::connect_pinned(&path.join("daemon.sock"), secret, endpoint, pid)
        .await
        .map(|(_, peer)| peer)
        .map_err(session_error)
}

pub(crate) use meshed_core::peer::matches_daemon;

async fn connect(path: &Path, name: &std::ffi::CStr) -> Result<DaemonClient, RuntimeError> {
    let (secret, endpoint) = credential(path, name)?;
    if let Ok(peer) = SESSION_PEER.try_with(|peer| *peer) {
        if endpoint != peer.endpoint {
            return Err(RuntimeError::OwnerChanged);
        }
        return DaemonClient::connect_pinned(
            &path.join("daemon.sock"),
            secret,
            endpoint,
            Some(peer.pid),
        )
        .await
        .map(|(client, _)| client)
        .map_err(session_error);
    }
    DaemonClient::connect(&path.join("daemon.sock"), secret)
        .await
        .map_err(RuntimeError::Client)
}

pub async fn connect_runtime(path: &Path) -> Result<DaemonClient, RuntimeError> {
    connect(path, c"admin.credential").await
}

pub async fn connect_observer(path: &Path) -> Result<DaemonClient, RuntimeError> {
    connect(path, c"observer.credential").await
}

#[tokio::test]
async fn setup_scope_refuses_replaced_peer_for_admin_and_observer() {
    use meshed_protocol::{ClientFrameV1, ClientId, ServerFrameV1, read_frame, write_frame};
    use std::{io::Write, os::unix::fs::PermissionsExt};
    use tokio::net::UnixListener;

    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().canonicalize().unwrap();
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
    for name in ["admin.credential", "observer.credential"] {
        OpenOptions::new()
            .write(true)
            .mode(0o600)
            .create_new(true)
            .open(runtime.join(name))
            .unwrap()
            .write_all(&[1; 32])
            .unwrap();
    }

    let path = runtime.join("daemon.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let (_, endpoint) = credential(&runtime, c"admin.credential").unwrap();
    let directory = session_directory(&runtime).unwrap();
    assert_eq!(directory, endpoint[..2]);
    assert!(matches!(
        session_peer(
            &runtime,
            SessionOwner::Child {
                pid: std::process::id(),
                directory: [directory[0], directory[1].wrapping_add(1)],
            }
        )
        .await,
        Err(RuntimeError::OwnerChanged)
    ));
    let server = async {
        let (mut client, _) = listener.accept().await.unwrap();
        assert!(matches!(
            read_frame::<_, ClientFrameV1>(&mut client).await.unwrap(),
            ClientFrameV1::Authenticate { .. }
        ));
        write_frame(
            &mut client,
            &ServerFrameV1::Authenticated {
                client_id: ClientId("test".into()),
            },
        )
        .await
        .unwrap();
    };
    let (review, ()) = tokio::join!(
        session_peer(&runtime, SessionOwner::Existing(endpoint)),
        server
    );
    let review = review.unwrap();

    fs::rename(&path, runtime.join("old.sock")).unwrap();
    let _replacement = UnixListener::bind(&path).unwrap();
    assert!(matches!(
        session_peer(&runtime, SessionOwner::Existing(endpoint)).await,
        Err(RuntimeError::OwnerChanged)
    ));
    SESSION_PEER
        .scope(review, async {
            assert!(matches!(
                connect_runtime(&runtime).await,
                Err(RuntimeError::OwnerChanged)
            ));
            assert!(matches!(
                connect_observer(&runtime).await,
                Err(RuntimeError::OwnerChanged)
            ));
        })
        .await;
}

#[test]
fn rejects_a_different_owner_even_with_private_mode() {
    use std::os::unix::fs::PermissionsExt;
    let file = tempfile::tempfile().unwrap();
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .unwrap();
    let meta = file.metadata().unwrap();
    assert!(private(&meta, meta.uid(), 0o600));
    assert!(!private(&meta, meta.uid().wrapping_add(1), 0o600));
}
