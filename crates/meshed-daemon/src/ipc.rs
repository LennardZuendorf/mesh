//! Owner-only authenticated Unix transport. No scheduler or actor is started here.
use meshed_protocol::{
    ApiErrorV1, ClientFrameV1, ClientId, RequestV1, ResponseV1, ServerFrameV1, VERSION,
    read_client_frame, write_frame,
};
use sha2::{Digest, Sha256};
use std::{
    ffi::CStr,
    future::Future,
    io::{self, Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        net::UnixListener as StdListener,
    },
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::{UnixListener, UnixStream},
    sync::{Semaphore, mpsc},
    task::JoinSet,
    time::timeout,
};

const CREDENTIAL_LEN: usize = 32;
const MAX_CONNECTIONS: usize = 32;
const DEADLINE: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
pub struct ActorContext {
    pub client_id: ClientId,
    pub grants: ClientGrants,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientGrants {
    NativeAdmin,
    Observer,
}
pub type HandlerFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;
pub trait Handler: Send + Sync + 'static {
    fn request(&self, context: ActorContext, request: RequestV1) -> HandlerFuture<ResponseV1>;
    fn subscribe(
        &self,
        context: ActorContext,
        after_sequence: Option<u64>,
    ) -> HandlerFuture<Result<mpsc::Receiver<ServerFrameV1>, ApiErrorV1>>;
    fn subscribe_confirmed(
        &self,
        _context: ActorContext,
        _after_sequence: u64,
    ) -> HandlerFuture<Result<mpsc::Receiver<ServerFrameV1>, ApiErrorV1>> {
        Box::pin(async { Err(ApiErrorV1::UnsupportedCommand) })
    }
}

/// Holds both advisory locks and owns only the socket inode it created.
pub struct Runtime {
    dir: PathBuf,
    dir_identity: (u64, u64),
    directory: std::fs::File,
    socket: PathBuf,
    socket_identity: Option<(u64, u64)>,
    _lock: std::fs::File,
    hash: [u8; 32],
    observer: Option<[u8; 32]>,
    fresh_auth: bool,
    session: Option<Session>,
}
pub struct WriterClaim {
    _locks: Vec<std::fs::File>,
    pub state_identity: [u64; 2],
}

impl Runtime {
    pub fn create(path: &Path) -> io::Result<Self> {
        Self::acquire(path, true)
    }
    /// Reopen existing authority without creating or replacing credentials.
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::acquire(path, false)
    }
    fn acquire(path: &Path, initialize: bool) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(io::Error::other("runtime path must be absolute"));
        }
        if initialize {
            match std::fs::DirBuilder::new().mode(0o700).create(path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        let meta = std::fs::symlink_metadata(path)?;
        let uid = unsafe { libc::geteuid() };
        if !meta.is_dir()
            || meta.uid() != uid
            || meta.mode() & 0o7777 != 0o700
            || std::fs::canonicalize(path)? != path
        {
            return Err(io::Error::other(
                "runtime directory is not private and canonical",
            ));
        }
        let directory = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let pinned = directory.metadata()?;
        if !pinned.is_dir()
            || pinned.uid() != uid
            || pinned.mode() & 0o7777 != 0o700
            || (pinned.dev(), pinned.ino()) != (meta.dev(), meta.ino())
        {
            return Err(io::Error::other("runtime directory changed"));
        }
        // A renamed lock file must not admit another writer during startup or drain.
        // Keep the file lock too, for exclusion with earlier daemons.
        directory.try_lock()?;
        let check_socket = || match stat_at(&directory, c"daemon.sock") {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "socket collision requires inspection",
            )),
        };
        // Do not leave a first-use lock behind for a foreign socket.
        check_socket()?;
        if initialize {
            for name in [c"status.json", c"operations.json"] {
                if !matches!(stat_at(&directory,name), Err(e) if e.kind() == io::ErrorKind::NotFound)
                {
                    return Err(io::Error::other("runtime is not fresh"));
                }
            }
        }
        let (lock, new_lock) = if !initialize {
            (open_at(&directory, c"daemon.lock", libc::O_RDWR)?, false)
        } else {
            match open_at(
                &directory,
                c"daemon.lock",
                libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
            ) {
                Ok(file) => {
                    set_file_mode(&file)?;
                    (file, true)
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    (open_at(&directory, c"daemon.lock", libc::O_RDWR)?, false)
                }
                Err(e) => return Err(e),
            }
        };
        validate_file(&lock.metadata()?, uid)?;
        lock.try_lock()?;
        // An older daemon may have bound the socket before we held both locks.
        check_socket()?;
        let socket = path.join("daemon.sock");
        let mut fresh_auth = false;
        let mut observer = None;
        let hash = match (
            stat_at(&directory, c"admin.credential"),
            stat_at(&directory, c"auth.json"),
        ) {
            // daemon.lock persists across restarts. Never silently replace a lost
            // credential pair in an existing runtime.
            (Err(a), Err(b))
                if new_lock
                    && a.kind() == io::ErrorKind::NotFound
                    && b.kind() == io::ErrorKind::NotFound =>
            {
                let mut secret = [0u8; CREDENTIAL_LEN];
                std::fs::File::open("/dev/urandom")?.read_exact(&mut secret)?;
                let mut credential = open_at(
                    &directory,
                    c"admin.credential",
                    libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
                )?;
                let mut credential_guard =
                    OwnedArtifact::new(&directory, c"admin.credential", &credential)?;
                set_file_mode(&credential)?;
                credential.write_all(&secret)?;
                credential.sync_all()?;
                let digest: [u8; 32] = Sha256::digest(secret).into();
                let mut auth = open_at(
                    &directory,
                    c"auth.json",
                    libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
                )?;
                let mut auth_guard = OwnedArtifact::new(&directory, c"auth.json", &auth)?;
                set_file_mode(&auth)?;
                serde_json::to_writer(&mut auth, &digest)?;
                auth.sync_all()?;
                let mut reader = open_at(
                    &directory,
                    c"observer.credential",
                    libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
                )?;
                let mut guard = OwnedArtifact::new(&directory, c"observer.credential", &reader)?;
                set_file_mode(&reader)?;
                let mut token = [0u8; CREDENTIAL_LEN];
                std::fs::File::open("/dev/urandom")?.read_exact(&mut token)?;
                reader.write_all(&token)?;
                reader.sync_all()?;
                observer = Some(Sha256::digest(token).into());
                directory.sync_all()?;
                guard.keep = true;
                auth_guard.keep = true;
                credential_guard.keep = true;
                fresh_auth = true;
                digest
            }
            (Ok(_), Ok(_)) => {
                let credential = open_at(&directory, c"admin.credential", libc::O_RDONLY)?;
                validate_file(&credential.metadata()?, uid)?;
                let auth = open_at(&directory, c"auth.json", libc::O_RDONLY)?;
                validate_file(&auth.metadata()?, uid)?;
                if auth.metadata()?.len() > 256 {
                    return Err(io::Error::other("auth state too large"));
                }
                let expected: [u8; 32] = serde_json::from_reader(auth.take(257))?;
                let mut secret = Vec::new();
                credential
                    .take((CREDENTIAL_LEN + 1) as u64)
                    .read_to_end(&mut secret)?;
                if secret.len() != CREDENTIAL_LEN
                    || !constant_eq(&Sha256::digest(&secret), &expected)
                {
                    return Err(io::Error::other("invalid credential state"));
                }
                // Older runtimes have only the administrator grant. Never provision on open.
                match stat_at(&directory, c"observer.credential") {
                    Ok(_) => {
                        let mut file = open_at(&directory, c"observer.credential", libc::O_RDONLY)?;
                        validate_file(&file.metadata()?, uid)?;
                        if file.metadata()?.len() != CREDENTIAL_LEN as u64 {
                            return Err(io::Error::other("invalid observer credential"));
                        }
                        let mut token = [0u8; CREDENTIAL_LEN];
                        file.read_exact(&mut token)?;
                        let digest: [u8; 32] = Sha256::digest(token).into();
                        if constant_eq(&digest, &expected) {
                            return Err(io::Error::other("credential collision"));
                        }
                        observer = Some(digest);
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                    Err(e) => return Err(e),
                }
                expected
            }
            _ => return Err(io::Error::other("credential collision requires inspection")),
        };
        Ok(Self {
            dir: path.to_owned(),
            dir_identity: (meta.dev(), meta.ino()),
            directory,
            socket,
            socket_identity: None,
            _lock: lock,
            hash,
            observer,
            fresh_auth,
            session: None,
        })
    }
    /// Keep a single writer for the private registry and state directories,
    /// even when the registry or a lock file is atomically replaced. These
    /// directories can coincide with each other or the locked runtime.
    pub fn claim_writer(&self, registry: &Path, state: &Path) -> io::Result<WriterClaim> {
        let parent = registry
            .parent()
            .ok_or_else(|| io::Error::other("missing registry parent"))?;
        let mut identities = vec![self.dir_identity];
        let mut locks = Vec::new();
        let mut state_identity = self.dir_identity;
        for path in [parent, state] {
            if !path.is_absolute() || std::fs::canonicalize(path)? != path {
                return Err(io::Error::other("noncanonical writer directory"));
            }
            let dir = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(path)?;
            let meta = dir.metadata()?;
            if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o7777 != 0o700 {
                return Err(io::Error::other("writer directory is not private"));
            }
            let identity = (meta.dev(), meta.ino());
            if path == state {
                state_identity = identity;
            }
            if !identities.contains(&identity) {
                dir.try_lock()?;
                identities.push(identity);
                locks.push(dir);
            }
            let current = std::fs::symlink_metadata(path)?;
            if (current.dev(), current.ino()) != identity {
                return Err(io::Error::other("writer directory changed"));
            }
        }
        Ok(WriterClaim {
            _locks: locks,
            state_identity: [state_identity.0, state_identity.1],
        })
    }

    pub fn fresh_auth(&self) -> bool {
        self.fresh_auth
    }
    pub fn credential_path(&self) -> PathBuf {
        self.dir.join("admin.credential")
    }
    pub fn socket_path(&self) -> &Path {
        &self.socket
    }
    fn bind(&mut self) -> io::Result<UnixListener> {
        // The socket is made private before it is published at the public name.
        let current = std::fs::symlink_metadata(&self.dir)?;
        let pinned = self.directory.metadata()?;
        if !current.is_dir()
            || current.uid() != unsafe { libc::geteuid() }
            || current.mode() & 0o7777 != 0o700
            || (current.dev(), current.ino()) != self.dir_identity
            || (pinned.dev(), pinned.ino()) != self.dir_identity
        {
            return Err(io::Error::other("runtime directory changed"));
        }
        let mut nonce = [0u8; 4];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut nonce)?;
        let staging = self.dir.join(format!(".{:08x}", u32::from_ne_bytes(nonce)));
        std::fs::DirBuilder::new().mode(0o700).create(&staging)?;
        let stage_meta = std::fs::symlink_metadata(&staging)?;
        let mut stage_guard = StagingGuard {
            dir: staging.clone(),
            dir_identity: (stage_meta.dev(), stage_meta.ino()),
            socket_identity: None,
        };
        if !stage_meta.is_dir()
            || stage_meta.uid() != unsafe { libc::geteuid() }
            || stage_meta.mode() & 0o7777 != 0o700
        {
            return Err(io::Error::other("staging directory is not private"));
        }
        let staged_socket = staging.join("s");
        let listener = StdListener::bind(&staged_socket)?;
        let before = std::fs::symlink_metadata(&staged_socket)?;
        stage_guard.socket_identity = Some((before.dev(), before.ino()));
        if !before.file_type().is_socket() || before.uid() != unsafe { libc::geteuid() } {
            return Err(io::Error::other("staged socket changed"));
        }
        let directory = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&staging)?;
        let opened_stage = directory.metadata()?;
        if (opened_stage.dev(), opened_stage.ino()) != (stage_meta.dev(), stage_meta.ino()) {
            return Err(io::Error::other("staging directory changed"));
        }
        let name = c"s";
        if unsafe {
            libc::fchmodat(
                directory.as_raw_fd(),
                name.as_ptr(),
                0o600,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        let after = std::fs::symlink_metadata(&staged_socket)?;
        if !after.file_type().is_socket()
            || (before.dev(), before.ino()) != (after.dev(), after.ino())
            || after.mode() & 0o7777 != 0o600
        {
            return Err(io::Error::other("staged socket changed"));
        }
        std::fs::hard_link(&staged_socket, &self.socket)?;
        let published = std::fs::symlink_metadata(&self.socket)?;
        if !published.file_type().is_socket()
            || (before.dev(), before.ino()) != (published.dev(), published.ino())
        {
            return Err(io::Error::other("published socket changed"));
        }
        self.socket_identity = Some((published.dev(), published.ino()));
        let staged_now = std::fs::symlink_metadata(&staged_socket)?;
        let stage_now = std::fs::symlink_metadata(&staging)?;
        if !staged_now.file_type().is_socket()
            || (staged_now.dev(), staged_now.ino()) != (before.dev(), before.ino())
            || !stage_now.is_dir()
            || (stage_now.dev(), stage_now.ino()) != (stage_meta.dev(), stage_meta.ino())
        {
            return Err(io::Error::other("staged socket changed before cleanup"));
        }
        std::fs::remove_file(&staged_socket)?;
        stage_guard.socket_identity = None;
        std::fs::remove_dir(&staging)?;
        listener.set_nonblocking(true)?;
        UnixListener::from_std(listener)
    }
    /// Only the wizard that owns the session pipe may enroll sources.
    pub fn restrict_to_setup(&mut self) {
        self.session = Some(Session::Setup(unsafe { libc::getppid() }));
    }
    pub fn restrict_to_foreground(&mut self, source: meshed_protocol::RootId) {
        self.session = Some(Session::Foreground(unsafe { libc::getppid() }, source));
    }

    pub async fn serve(
        self,
        handler: Arc<dyn Handler>,
        shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> io::Result<()> {
        self.serve_with_ready(handler, shutdown, None).await
    }
    pub async fn serve_with_ready(
        mut self,
        handler: Arc<dyn Handler>,
        shutdown: tokio::sync::watch::Receiver<bool>,
        ready: Option<tokio::sync::oneshot::Sender<()>>,
    ) -> io::Result<()> {
        self.serve_borrowed(handler, shutdown, ready).await
    }
    pub async fn serve_borrowed(
        &mut self,
        handler: Arc<dyn Handler>,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
        ready: Option<tokio::sync::oneshot::Sender<()>>,
    ) -> io::Result<()> {
        if *shutdown.borrow() {
            return Ok(());
        }
        let listener = self.bind()?;
        if let Some(ready) = ready {
            let _ = ready.send(());
        }
        let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        let mut tasks = JoinSet::new();
        loop {
            tokio::select! {
                changed = shutdown.changed() => if changed.is_err() || *shutdown.borrow() { break; },
                result = listener.accept() => {
                    let (stream, _) = result?;
                    if let Ok(permit) = permits.clone().try_acquire_owned() {
                        let handler = handler.clone(); let hash = self.hash; let observer=self.observer; let parent = self.session.clone();
                        tasks.spawn(async move { let _permit = permit; let _ = connection(stream, hash, observer, handler, parent).await; });
                    }
                },
                Some(_) = tasks.join_next(), if !tasks.is_empty() => {},
            }
        }
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        Ok(())
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        if let (Some((dev, ino)), Ok(m)) = (
            self.socket_identity,
            std::fs::symlink_metadata(&self.socket),
        ) && m.file_type().is_socket()
            && (m.dev(), m.ino()) == (dev, ino)
        {
            let _ = std::fs::remove_file(&self.socket);
        }
    }
}
use std::os::unix::fs::FileTypeExt;
// A failed bootstrap removes only files created by this invocation and still at their original inode.
// A process crash leaves partial state for inspected recovery.
struct StagingGuard {
    dir: PathBuf,
    dir_identity: (u64, u64),
    socket_identity: Option<(u64, u64)>,
}
impl Drop for StagingGuard {
    fn drop(&mut self) {
        let Ok(dir) = std::fs::symlink_metadata(&self.dir) else {
            return;
        };
        if !dir.is_dir() || (dir.dev(), dir.ino()) != self.dir_identity {
            return;
        }
        if let Some(identity) = self.socket_identity {
            let socket = self.dir.join("s");
            if let Ok(meta) = std::fs::symlink_metadata(&socket)
                && meta.file_type().is_socket()
                && (meta.dev(), meta.ino()) == identity
            {
                let _ = std::fs::remove_file(socket);
            }
        }
        let _ = std::fs::remove_dir(&self.dir);
    }
}
fn open_at(dir: &std::fs::File, name: &CStr, flags: i32) -> io::Result<std::fs::File> {
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { std::fs::File::from_raw_fd(fd) })
    }
}
fn stat_at(dir: &std::fs::File, name: &CStr) -> io::Result<libc::stat> {
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            &mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        Err(io::Error::last_os_error())
    } else {
        Ok(stat)
    }
}
fn set_file_mode(file: &std::fs::File) -> io::Result<()> {
    if unsafe { libc::fchmod(file.as_raw_fd(), 0o600) } != 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
struct OwnedArtifact {
    dir: std::fs::File,
    name: &'static CStr,
    identity: (u64, u64),
    keep: bool,
}
impl OwnedArtifact {
    fn new(dir: &std::fs::File, name: &'static CStr, file: &std::fs::File) -> io::Result<Self> {
        let meta = file.metadata()?;
        Ok(Self {
            dir: dir.try_clone()?,
            name,
            identity: (meta.dev(), meta.ino()),
            keep: false,
        })
    }
}
impl Drop for OwnedArtifact {
    fn drop(&mut self) {
        // `st_dev` is `u64` on Linux and `i32` on macOS, so the cast is
        // required on one platform and redundant on the other.
        #[allow(clippy::unnecessary_cast)]
        if !self.keep
            && let Ok(meta) = stat_at(&self.dir, self.name)
            && (meta.st_dev as u64, meta.st_ino) == self.identity
        {
            unsafe {
                libc::unlinkat(self.dir.as_raw_fd(), self.name.as_ptr(), 0);
            }
        }
    }
}
fn validate_file(m: &std::fs::Metadata, uid: u32) -> io::Result<()> {
    if !m.is_file() || m.uid() != uid || m.mode() & 0o7777 != 0o600 || m.nlink() != 1 {
        Err(io::Error::other("file is not private and owned"))
    } else {
        Ok(())
    }
}
fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= std::hint::black_box(*x) ^ std::hint::black_box(*y);
    }
    std::hint::black_box(diff) == 0
}
async fn send(stream: &mut UnixStream, frame: &ServerFrameV1) -> io::Result<()> {
    timeout(DEADLINE, write_frame(stream, frame))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "write timeout"))?
        .map_err(io::Error::other)
}
#[derive(Clone)]
enum Session {
    Setup(libc::pid_t),
    Foreground(libc::pid_t, meshed_protocol::RootId),
}
impl Session {
    fn allows(&self, command: &meshed_protocol::CommandV1, pid: Option<libc::pid_t>) -> bool {
        use meshed_protocol::{
            CommandV1 as C,
            backup::{BackupCommand as B, FileCommand as F},
        };
        let owner = |parent: &libc::pid_t| *parent > 1 && pid == Some(*parent);
        match self {
            Self::Setup(parent) => setup_allowed(command, owner(parent)),
            Self::Foreground(parent, source) => match command {
                C::Status => true,
                C::Backup(B::ListSources) | C::GetOperation { .. } => owner(parent),
                C::Backup(B::Files(files)) if owner(parent) => match files.as_ref() {
                    F::History { selection, .. }
                    | F::Compare { selection, .. }
                    | F::Extract { selection, .. } => &selection.source == source,
                    _ => false,
                },
                _ => false,
            },
        }
    }
}

fn setup_allowed(command: &meshed_protocol::CommandV1, owner: bool) -> bool {
    use meshed_protocol::{
        CommandV1 as C,
        backup::{BackupCommand as B, Change},
    };
    match command {
        C::Status => true,
        C::Backup(
            B::ListProfiles
            | B::ListSources
            | B::Preview(Change::Profile(_) | Change::Synchronize { .. })
            | B::Details { .. }
            | B::Confirm(_),
        )
        | C::GetOperation { .. }
        | C::IdentityOwner { .. }
        | C::ReserveIdentityOperation { .. } => owner,
        _ => false,
    }
}

async fn connection(
    mut stream: UnixStream,
    hash: [u8; 32],
    observer: Option<[u8; 32]>,
    handler: Arc<dyn Handler>,
    session: Option<Session>,
) -> io::Result<()> {
    let peer = stream.peer_cred()?;
    if peer.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "peer uid"));
    }
    let first = timeout(DEADLINE, read_client_frame(&mut stream))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "read timeout"))?
        .map_err(io::Error::other)?;
    let credential = match first {
        Ok(ClientFrameV1::Authenticate { credential, .. }) => credential,
        Err(e) => {
            send(&mut stream, &ServerFrameV1::Error(e.error)).await?;
            return Ok(());
        }
        _ => {
            send(&mut stream, &ServerFrameV1::Error(ApiErrorV1::Unauthorized)).await?;
            return Ok(());
        }
    };
    let digest = Sha256::digest(&credential.0);
    let (role, grants) = if constant_eq(&digest, &hash) {
        ("native-admin", ClientGrants::NativeAdmin)
    } else if observer.is_some_and(|expected| constant_eq(&digest, &expected)) {
        ("native-observer", ClientGrants::Observer)
    } else {
        send(&mut stream, &ServerFrameV1::Error(ApiErrorV1::Unauthorized)).await?;
        return Ok(());
    };
    let context = ActorContext {
        client_id: ClientId(format!("{role}:{}", peer.uid())),
        grants,
    };
    send(
        &mut stream,
        &ServerFrameV1::Authenticated {
            client_id: context.client_id.clone(),
        },
    )
    .await?;
    let mut identity_connection = false;
    let subscription = loop {
        let deadline = if identity_connection {
            Duration::from_secs(310)
        } else {
            DEADLINE
        };
        let frame = timeout(deadline, read_client_frame(&mut stream))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "read timeout"))?
            .map_err(io::Error::other)?;
        match frame {
            Ok(ClientFrameV1::Request(request)) => {
                let id = request.request_id.clone();
                let reserves_identity = matches!(
                    request.command,
                    meshed_protocol::CommandV1::ReserveIdentityOperation { .. }
                );
                let checks_identity = matches!(
                    request.command,
                    meshed_protocol::CommandV1::IdentityOwner { .. }
                );
                if (identity_connection && !checks_identity && !reserves_identity)
                    || (reserves_identity && !identity_connection)
                    || session
                        .as_ref()
                        .is_some_and(|session| !session.allows(&request.command, peer.pid()))
                    || context.grants == ClientGrants::Observer
                        && (!matches!(request.command, meshed_protocol::CommandV1::Status)
                            || request.idempotency_key.is_some())
                {
                    send(
                        &mut stream,
                        &ServerFrameV1::Response(ResponseV1 {
                            version: VERSION,
                            request_id: id,
                            result: Err(ApiErrorV1::Unauthorized),
                        }),
                    )
                    .await?;
                    continue;
                }
                let mut response = handler.request(context.clone(), request).await;
                identity_connection |= matches!(
                    response.result,
                    Ok(meshed_protocol::CommandResultV1::IdentityOwner { .. })
                );
                response.version = VERSION;
                response.request_id = id;
                send(&mut stream, &ServerFrameV1::Response(response)).await?;
            }
            Ok(ClientFrameV1::Subscribe { after_sequence }) if !identity_connection => {
                break handler.subscribe(context, after_sequence);
            }
            Ok(ClientFrameV1::SubscribeConfirmed { after_sequence }) if !identity_connection => {
                break handler.subscribe_confirmed(context, after_sequence);
            }
            Ok(_) => {
                send(&mut stream, &ServerFrameV1::Error(ApiErrorV1::Unauthorized)).await?;
                return Ok(());
            }
            Err(e) => {
                let frame = if let Some(request_id) = e.request_id {
                    ServerFrameV1::Response(ResponseV1 {
                        version: VERSION,
                        request_id,
                        result: Err(e.error),
                    })
                } else {
                    ServerFrameV1::Error(e.error)
                };
                send(&mut stream, &frame).await?;
            }
        }
    };
    let mut events = match subscription.await {
        Ok(events) => events,
        Err(error) => return send(&mut stream, &ServerFrameV1::Error(error)).await,
    };
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Some(event) => send(&mut stream, &event).await?,
                None => return Ok(()),
            },
            result = stream.readable() => {
                result?;
                let mut byte = [0u8; 1];
                match stream.try_read(&mut byte) {
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                    _ => return Ok(()),
                }
            },
        }
    }
}
