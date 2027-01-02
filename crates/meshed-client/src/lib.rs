pub mod scheduled;

use meshed_protocol::{
    ClientFrameV1, CommandResultV1, CommandV1, FrameError, RequestId, RequestV1, ResponseV1,
    Revision, SecretBytes, ServerFrameV1, StatusEventV1, StatusSnapshotV1, VERSION, read_frame,
    write_frame,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use std::{
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
};
use tokio::{
    net::UnixStream,
    time::{Instant, timeout_at},
};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// Select a status role once per session. A missing runtime or any other
/// metadata error must never silently select an administrator.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StatusRole {
    Observer,
    LegacyAdmin,
}

impl StatusRole {
    pub fn for_explicit_runtime(path: &Path) -> Self {
        if matches!(path.join("observer.credential").symlink_metadata(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound)
            && path
                .join("admin.credential")
                .symlink_metadata()
                .is_ok_and(|m| m.is_file())
        {
            Self::LegacyAdmin
        } else {
            Self::Observer
        }
    }
}

/// A transport failure after dispatch cannot rule out admission of a mutation.
/// A correlated rejection is returned in ResponseV1::result instead.
#[derive(Debug)]
pub enum RequestError {
    BeforeSend(ClientError),
    AfterSend(ClientError),
}

impl RequestError {
    fn into_inner(self) -> ClientError {
        match self {
            Self::BeforeSend(error) | Self::AfterSend(error) => error,
        }
    }
}

#[derive(Debug)]
pub enum ClientError {
    Transport(FrameError),
    Connect(std::io::Error),
    UnexpectedFrame,
    Correlation,
    Eof,
    Timeout,
    UntrustedPeer,
    StreamInvalidated,
    UnsupportedVersion(u16),
    UnsupportedResult,
    ConfirmationUnsupported,
    Api(meshed_protocol::ApiErrorV1),
    InvalidCursor,
    InvalidEventSequence,
    ResyncRequired {
        oldest_sequence: u64,
        latest_sequence: u64,
    },
    SequenceGap {
        expected: u64,
        actual: u64,
    },
}
impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for ClientError {}
impl From<FrameError> for ClientError {
    fn from(e: FrameError) -> Self {
        match e {
            FrameError::Io(ref io) if io.kind() == std::io::ErrorKind::UnexpectedEof => Self::Eof,
            other => Self::Transport(other),
        }
    }
}
// Tokio polls the inner future first. After suspension, a queued reply and the
// timer may both be ready, so check the clock again before accepting the result.
async fn by_deadline<T>(
    deadline: Instant,
    action: impl Future<Output = Result<T, ClientError>>,
) -> Result<T, ClientError> {
    if Instant::now() >= deadline {
        return Err(ClientError::Timeout);
    }
    let result = timeout_at(deadline, action)
        .await
        .map_err(|_| ClientError::Timeout)?;
    if Instant::now() >= deadline {
        return Err(ClientError::Timeout);
    }
    result
}

/// The kernel PID and filesystem identity of one authenticated daemon endpoint.
#[derive(Clone, Copy)]
pub struct DaemonPeer {
    pub pid: u32,
    pub endpoint: [u64; 4],
}

fn check_endpoint(socket: &Path, expected: [u64; 4]) -> Result<(), ClientError> {
    let path = socket.parent().ok_or(ClientError::UntrustedPeer)?;
    let dir = path
        .symlink_metadata()
        .map_err(|_| ClientError::UntrustedPeer)?;
    let entry = socket
        .symlink_metadata()
        .map_err(|_| ClientError::UntrustedPeer)?;
    if !dir.is_dir()
        || !entry.file_type().is_socket()
        || [dir.dev(), dir.ino(), entry.dev(), entry.ino()] != expected
    {
        return Err(ClientError::UntrustedPeer);
    }
    Ok(())
}

pub struct DaemonClient {
    socket: PathBuf,
    credential: SecretBytes,
    pin: Option<DaemonPeer>,
}
impl DaemonClient {
    pub async fn connect(socket: &Path, credential: SecretBytes) -> Result<Self, ClientError> {
        let client = Self {
            socket: socket.to_owned(),
            credential,
            pin: None,
        };
        by_deadline(Instant::now() + DEFAULT_TIMEOUT, client.open()).await?;
        Ok(client)
    }

    /// Check the endpoint and any expected process before disclosing the
    /// credential. Keep the authenticated process pinned on every reconnect.
    pub async fn connect_pinned(
        socket: &Path,
        credential: SecretBytes,
        endpoint: [u64; 4],
        expected_pid: Option<u32>,
    ) -> Result<(Self, DaemonPeer), ClientError> {
        let mut client = Self {
            socket: socket.to_owned(),
            credential,
            pin: None,
        };
        let (_, pid) = by_deadline(
            Instant::now() + DEFAULT_TIMEOUT,
            client.open_checked(Some(endpoint), expected_pid),
        )
        .await?;
        let pin = DaemonPeer {
            pid: pid.ok_or(ClientError::UntrustedPeer)?,
            endpoint,
        };
        client.pin = Some(pin);
        Ok((client, pin))
    }

    /// Open an authenticated connection for an operation delegated to a local helper.
    pub async fn authenticated_connection(&self) -> Result<UnixStream, ClientError> {
        if self.pin.is_none() {
            return Err(ClientError::UntrustedPeer);
        }
        by_deadline(Instant::now() + DEFAULT_TIMEOUT, self.open()).await
    }

    async fn open(&self) -> Result<UnixStream, ClientError> {
        let endpoint = self.pin.map(|pin| pin.endpoint);
        let pid = self.pin.map(|pin| pin.pid);
        self.open_checked(endpoint, pid)
            .await
            .map(|(stream, _)| stream)
    }

    async fn open_checked(
        &self,
        endpoint: Option<[u64; 4]>,
        expected_pid: Option<u32>,
    ) -> Result<(UnixStream, Option<u32>), ClientError> {
        if let Some(endpoint) = endpoint {
            check_endpoint(&self.socket, endpoint)?;
        }
        let mut stream = UnixStream::connect(&self.socket)
            .await
            .map_err(ClientError::Connect)?;
        let peer = stream.peer_cred().map_err(ClientError::Connect)?;
        let pid = peer
            .pid()
            .and_then(|pid| u32::try_from(pid).ok())
            .filter(|pid| *pid != 0);
        if peer.uid() != unsafe { libc::geteuid() }
            || (endpoint.is_some() && pid.is_none())
            || expected_pid.is_some_and(|expected| pid != Some(expected))
        {
            return Err(ClientError::UntrustedPeer);
        }
        if let Some(endpoint) = endpoint {
            check_endpoint(&self.socket, endpoint)?;
        }
        write_frame(
            &mut stream,
            &ClientFrameV1::Authenticate {
                version: VERSION,
                credential: self.credential.clone(),
            },
        )
        .await?;
        match read_frame(&mut stream).await? {
            ServerFrameV1::Authenticated { .. } => {
                if let Some(endpoint) = endpoint {
                    check_endpoint(&self.socket, endpoint)?;
                }
                Ok((stream, pid))
            }
            ServerFrameV1::Error(error) => Err(ClientError::Api(error)),
            _ => Err(ClientError::UnexpectedFrame),
        }
    }
    pub async fn request(&self, request: RequestV1) -> Result<ResponseV1, ClientError> {
        self.request_until(request, Instant::now() + DEFAULT_TIMEOUT)
            .await
            .map_err(RequestError::into_inner)
    }

    /// The deadline covers the entire request, including connection and authentication.
    /// Authentication never inherits a longer operation or preview timeout.
    pub async fn request_until(
        &self,
        request: RequestV1,
        deadline: Instant,
    ) -> Result<ResponseV1, RequestError> {
        let (_, response) = self.exchange(request, deadline).await?;
        Ok(response)
    }

    async fn exchange(
        &self,
        request: RequestV1,
        deadline: Instant,
    ) -> Result<(UnixStream, ResponseV1), RequestError> {
        use RequestError::{AfterSend, BeforeSend};

        let auth_deadline = deadline.min(Instant::now() + DEFAULT_TIMEOUT);
        let mut stream = by_deadline(auth_deadline, self.open())
            .await
            .map_err(BeforeSend)?;
        let id = request.request_id.clone();
        timeout_at(
            deadline,
            write_frame(&mut stream, &ClientFrameV1::Request(request)),
        )
        .await
        .map_err(|_| AfterSend(ClientError::Timeout))?
        .map_err(|error| match error {
            // write_frame encodes and bounds the frame before the first byte.
            FrameError::Json(_) | FrameError::InvalidLength(_) => BeforeSend(error.into()),
            FrameError::Io(_) => AfterSend(error.into()),
        })?;
        let response = by_deadline(deadline, Self::read_response(&mut stream, id))
            .await
            .map_err(AfterSend)?;
        Ok((stream, response))
    }

    async fn read_response(
        stream: &mut UnixStream,
        id: RequestId,
    ) -> Result<ResponseV1, ClientError> {
        let value = read_frame::<_, meshed_protocol::StrictValue>(stream)
            .await?
            .0;
        if let Some(response) = value.get("response") {
            if response
                .get("request_id")
                .and_then(serde_json::Value::as_str)
                != Some(id.0.as_str())
            {
                return Err(ClientError::Correlation);
            }
            if let Some(version) = response.get("version").and_then(serde_json::Value::as_u64)
                && version != u64::from(VERSION)
            {
                return Err(ClientError::UnsupportedVersion(
                    u16::try_from(version).unwrap_or(u16::MAX),
                ));
            }
            if let Some(ok) = response.pointer("/result/Ok") {
                let name = ok.as_str().or_else(|| {
                    ok.as_object().and_then(|o| {
                        if o.len() == 1 {
                            o.keys().next().map(String::as_str)
                        } else {
                            None
                        }
                    })
                });
                if let Some(name) = name
                    && !matches!(
                        name,
                        "status"
                            | "event"
                            | "repositories"
                            | "control"
                            | "targets"
                            | "enrollment"
                            | "operation"
                            | "backup"
                    )
                {
                    return Err(ClientError::UnsupportedResult);
                }
            }
        }
        let frame: ServerFrameV1 = serde_json::from_value(value)
            .map_err(|e| ClientError::Transport(FrameError::Json(e)))?;
        match frame {
            ServerFrameV1::Response(response) if response.request_id != id => {
                Err(ClientError::Correlation)
            }
            ServerFrameV1::Response(response) if response.version != VERSION => {
                Err(ClientError::UnsupportedVersion(response.version))
            }
            ServerFrameV1::Response(response) => Ok(response),
            ServerFrameV1::Error(error) => Err(ClientError::Api(error)),
            _ => Err(ClientError::UnexpectedFrame),
        }
    }
    async fn snapshot_on_socket(
        &self,
        deadline: Instant,
    ) -> Result<(UnixStream, StatusSnapshotV1), ClientError> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let request = RequestV1 {
            version: VERSION,
            request_id: RequestId(format!(
                "watch-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            )),
            command: CommandV1::Status,
            idempotency_key: None,
        };
        let (stream, response) = self
            .exchange(request, deadline)
            .await
            .map_err(RequestError::into_inner)?;
        let CommandResultV1::Status(snapshot) = response.result.map_err(ClientError::Api)? else {
            return Err(ClientError::UnsupportedResult);
        };
        Ok((stream, snapshot))
    }

    /// One authenticated socket binds the cursor to the daemon that supplied it.
    pub async fn snapshot_and_subscribe(
        &self,
    ) -> Result<(StatusSnapshotV1, StatusStream), ClientError> {
        let deadline = Instant::now() + DEFAULT_TIMEOUT;
        let (stream, snapshot) = self.snapshot_on_socket(deadline).await?;
        let feed = by_deadline(
            deadline,
            Self::subscribe_on(
                stream,
                Some(snapshot.sequence),
                Some(snapshot.registry_revision),
            ),
        )
        .await?;
        Ok((snapshot, feed))
    }

    /// Return only the daemon's confirmed snapshot after replay on the status socket.
    pub async fn snapshot_and_subscribe_confirmed(
        &self,
    ) -> Result<(StatusSnapshotV1, StatusStream), ClientError> {
        let deadline = Instant::now() + DEFAULT_TIMEOUT;
        let (stream, snapshot) = self.snapshot_on_socket(deadline).await?;
        by_deadline(
            deadline,
            Self::confirm_on(stream, snapshot.sequence, Some(snapshot.registry_revision)),
        )
        .await
    }

    /// Confirm a caller-provided cursor. The new connection can have a different
    /// authoritative snapshot after a daemon restart at the same sequence.
    pub async fn subscribe_confirmed(
        &self,
        after_sequence: u64,
    ) -> Result<(StatusSnapshotV1, StatusStream), ClientError> {
        let deadline = Instant::now() + DEFAULT_TIMEOUT;
        let stream = by_deadline(deadline, self.open()).await?;
        by_deadline(deadline, Self::confirm_on(stream, after_sequence, None)).await
    }

    async fn confirm_on(
        mut stream: UnixStream,
        after_sequence: u64,
        last_revision: Option<Revision>,
    ) -> Result<(StatusSnapshotV1, StatusStream), ClientError> {
        write_frame(
            &mut stream,
            &ClientFrameV1::SubscribeConfirmed { after_sequence },
        )
        .await?;
        let mut feed = StatusStream {
            stream: None,
            last_sequence: Some(after_sequence),
            last_revision,
        };
        loop {
            let frame = read_frame(&mut stream).await?;
            if let ServerFrameV1::Subscribed(snapshot) = frame {
                if feed.last_sequence != Some(snapshot.sequence)
                    || feed
                        .last_revision
                        .is_some_and(|last| last != snapshot.registry_revision)
                {
                    return Err(ClientError::InvalidCursor);
                }
                feed.last_revision = Some(snapshot.registry_revision);
                feed.stream = Some(stream);
                return Ok((snapshot, feed));
            }
            // Daemons predating SubscribeConfirmed reject the frame itself.
            if matches!(
                frame,
                ServerFrameV1::Error(
                    meshed_protocol::ApiErrorV1::InvalidRequest
                        | meshed_protocol::ApiErrorV1::UnsupportedCommand
                )
            ) {
                return Err(ClientError::ConfirmationUnsupported);
            }
            feed.accept_event(frame)?;
        }
    }

    pub async fn subscribe(
        &self,
        after_sequence: Option<u64>,
    ) -> Result<StatusStream, ClientError> {
        let deadline = Instant::now() + DEFAULT_TIMEOUT;
        let stream = by_deadline(deadline, self.open()).await?;
        by_deadline(deadline, Self::subscribe_on(stream, after_sequence, None)).await
    }
    async fn subscribe_on(
        mut stream: UnixStream,
        after_sequence: Option<u64>,
        last_revision: Option<Revision>,
    ) -> Result<StatusStream, ClientError> {
        write_frame(&mut stream, &ClientFrameV1::Subscribe { after_sequence }).await?;
        Ok(StatusStream {
            stream: Some(stream),
            last_sequence: after_sequence,
            last_revision,
        })
    }
}
pub struct StatusStream {
    stream: Option<UnixStream>,
    last_sequence: Option<u64>,
    last_revision: Option<Revision>,
}
impl StatusStream {
    pub async fn next(&mut self) -> Result<StatusEventV1, ClientError> {
        let mut stream = self.stream.take().ok_or(ClientError::StreamInvalidated)?;
        let event = self.accept_event(read_frame(&mut stream).await?)?;
        self.stream = Some(stream);
        Ok(event)
    }

    fn accept_event(&mut self, frame: ServerFrameV1) -> Result<StatusEventV1, ClientError> {
        match frame {
            ServerFrameV1::Event(event) => {
                if event.sequence == 0
                    || event.status.sequence != event.sequence
                    || event.registry_revision != event.status.registry_revision
                    || self
                        .last_revision
                        .is_some_and(|last| last.0 > event.registry_revision.0)
                {
                    return Err(ClientError::InvalidEventSequence);
                }
                if let Some(last) = self.last_sequence
                    && last.checked_add(1) != Some(event.sequence)
                {
                    return Err(ClientError::SequenceGap {
                        expected: last.saturating_add(1),
                        actual: event.sequence,
                    });
                }
                self.last_sequence = Some(event.sequence);
                self.last_revision = Some(event.registry_revision);
                Ok(event)
            }
            ServerFrameV1::Error(meshed_protocol::ApiErrorV1::InvalidCursor) => {
                Err(ClientError::InvalidCursor)
            }
            ServerFrameV1::Error(error) => Err(ClientError::Api(error)),
            ServerFrameV1::ResyncRequired {
                oldest_sequence,
                latest_sequence,
            } => Err(ClientError::ResyncRequired {
                oldest_sequence,
                latest_sequence,
            }),
            _ => Err(ClientError::UnexpectedFrame),
        }
    }
}
