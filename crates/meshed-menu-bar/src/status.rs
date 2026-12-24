use meshed_client::DaemonClient;
use meshed_protocol::{
    CommandResultV1, CommandV1, RequestId, RequestV1, StatusSnapshotV1, VERSION,
};
use std::{
    ffi::CString,
    fs::{File, OpenOptions},
    io::{self, Read},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::PathBuf,
    time::Duration,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
pub struct FeedSettings {
    pub socket: PathBuf,
    pub credential: PathBuf,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedState {
    Unavailable { last: Option<StatusSnapshotV1> },
    Current(StatusSnapshotV1),
}

fn credential(settings: &FeedSettings) -> io::Result<Vec<u8>> {
    let directory = settings
        .credential
        .parent()
        .ok_or_else(|| io::Error::other("missing runtime directory"))?;
    if settings.socket.parent() != Some(directory)
        || !directory.is_absolute()
        || std::fs::canonicalize(directory)? != directory
    {
        return Err(io::Error::other("invalid runtime directory"));
    }
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(directory)?;
    let meta = dir.metadata()?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o7777 != 0o700 {
        return Err(io::Error::other("invalid runtime directory"));
    }
    let name = settings
        .credential
        .file_name()
        .ok_or_else(|| io::Error::other("missing credential name"))?;
    let name =
        CString::new(name.as_bytes()).map_err(|_| io::Error::other("invalid credential name"))?;
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { File::from_raw_fd(fd) };
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o7777 != 0o600
        || metadata.nlink() != 1
        || metadata.len() != 32
    {
        return Err(io::Error::other("invalid credential file"));
    }
    let mut bytes = Vec::new();
    file.take(33).read_to_end(&mut bytes)?;
    if bytes.len() != 32 {
        return Err(io::Error::other("invalid credential length"));
    }
    Ok(bytes)
}

async fn connect(settings: &FeedSettings) -> Result<(DaemonClient, StatusSnapshotV1), ()> {
    let secret = credential(settings).map_err(|_| ())?;
    let client = DaemonClient::connect(&settings.socket, secret.into())
        .await
        .map_err(|_| ())?;
    let response = client
        .request(RequestV1 {
            version: VERSION,
            request_id: RequestId("menu-status".into()),
            idempotency_key: None,
            command: CommandV1::Status,
        })
        .await
        .map_err(|_| ())?;
    match response.result {
        Ok(CommandResultV1::Status(snapshot)) => Ok((client, snapshot)),
        _ => Err(()),
    }
}

/// The display assigns a new generation at wake, before any queued callbacks run.
#[derive(Debug)]
pub struct FeedUpdate {
    pub generation: u64,
    pub state: FeedState,
}

async fn follow(
    settings: &FeedSettings,
    sender: &mpsc::Sender<FeedUpdate>,
    generation: u64,
    last: &mut Option<StatusSnapshotV1>,
) -> Result<(), ()> {
    let (client, mut snapshot) = connect(settings).await?;
    let mut stream = client
        .subscribe(Some(snapshot.sequence))
        .await
        .map_err(|_| ())?;
    // The snapshot is authoritative. The protocol has no subscription ACK.
    loop {
        sender
            .send(FeedUpdate {
                generation,
                state: FeedState::Current(snapshot.clone()),
            })
            .await
            .map_err(|_| ())?;
        *last = Some(snapshot);
        snapshot = stream.next().await.map_err(|_| ())?.status;
    }
}

pub async fn run_status_feed(
    settings: FeedSettings,
    mut wake: mpsc::Receiver<u64>,
    sender: mpsc::Sender<FeedUpdate>,
    cancellation: CancellationToken,
) {
    let mut last: Option<StatusSnapshotV1> = None;
    let mut generation = 0;
    let mut wake_open = true;
    let mut publish_unavailable = true;
    let mut retry = false;
    loop {
        if publish_unavailable {
            let update = FeedUpdate {
                generation,
                state: FeedState::Unavailable { last: last.take() },
            };
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => return,
                result = sender.send(update) => if result.is_err() { return; },
            }
        }
        let attempt = async {
            if retry {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            follow(&settings, &sender, generation, &mut last).await
        };
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => return,
            _ = sender.closed() => return,
            signal = wake.recv(), if wake_open => {
                if let Some(next) = signal {
                    generation = next;
                } else {
                    wake_open = false;
                }
                retry = false;
            },
            _ = attempt => retry = true,
        }
        publish_unavailable = last.is_some();
    }
}
