use meshed_client::{ClientError, DaemonClient};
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

fn credential(path: &Path, name: &std::ffi::CStr) -> Result<SecretBytes, RuntimeError> {
    let owner = unsafe { libc::geteuid() };
    if !path.is_absolute() {
        return Err(RuntimeError::Unsafe);
    }
    let initial = fs::symlink_metadata(path)?;
    if !initial.is_dir()
        || !private(&initial, owner, 0o700)
        || path.canonicalize()?.as_os_str() != path.as_os_str()
    {
        return Err(RuntimeError::Unsafe);
    }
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
    Ok(secret.into())
}

pub async fn connect_runtime(path: &Path) -> Result<DaemonClient, RuntimeError> {
    let secret = credential(path, c"admin.credential")?;
    DaemonClient::connect(&path.join("daemon.sock"), secret)
        .await
        .map_err(RuntimeError::Client)
}

pub async fn connect_observer(path: &Path) -> Result<DaemonClient, RuntimeError> {
    let secret = credential(path, c"observer.credential")?;
    DaemonClient::connect(&path.join("daemon.sock"), secret)
        .await
        .map_err(RuntimeError::Client)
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
