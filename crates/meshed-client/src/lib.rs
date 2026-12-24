use meshed_protocol::{
    ClientFrameV1, FrameError, RequestV1, ResponseV1, SecretBytes, ServerFrameV1, StatusEventV1,
    StatusSnapshotV1, VERSION, read_frame, write_frame,
};
use std::path::{Path, PathBuf};
use tokio::net::UnixStream;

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
pub struct DaemonClient {
    socket: PathBuf,
    credential: SecretBytes,
}
impl DaemonClient {
    pub async fn connect(socket: &Path, credential: SecretBytes) -> Result<Self, ClientError> {
        let client = Self {
            socket: socket.to_owned(),
            credential,
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), client.open())
            .await
            .map_err(|_| ClientError::Timeout)??;
        Ok(client)
    }
    async fn open(&self) -> Result<UnixStream, ClientError> {
        let mut stream = UnixStream::connect(&self.socket)
            .await
            .map_err(ClientError::Connect)?;
        let peer = stream.peer_cred().map_err(ClientError::Connect)?;
        if peer.uid() != unsafe { libc::geteuid() } {
            return Err(ClientError::UntrustedPeer);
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
            ServerFrameV1::Authenticated { .. } => Ok(stream),
            ServerFrameV1::Error(error) => Err(ClientError::Api(error)),
            _ => Err(ClientError::UnexpectedFrame),
        }
    }
    pub async fn request(&self, request: RequestV1) -> Result<ResponseV1, ClientError> {
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            self.request_inner(request),
        )
        .await
        .map_err(|_| ClientError::Timeout)?
    }
    async fn request_inner(&self, request: RequestV1) -> Result<ResponseV1, ClientError> {
        let mut stream = self.open().await?;
        let id = request.request_id.clone();
        write_frame(&mut stream, &ClientFrameV1::Request(request)).await?;
        let value = read_frame::<_, meshed_protocol::StrictValue>(&mut stream)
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
            _ => Err(ClientError::UnexpectedFrame),
        }
    }
    pub async fn subscribe(
        &self,
        after_sequence: Option<u64>,
    ) -> Result<StatusStream, ClientError> {
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            self.subscribe_inner(after_sequence),
        )
        .await
        .map_err(|_| ClientError::Timeout)?
    }
    /// Catch up from a status snapshot before reporting a live connection.
    /// Older daemons reject this frame. Never fall back to an unconfirmed stream.
    pub async fn subscribe_confirmed(
        &self,
        mut after_sequence: u64,
    ) -> Result<(StatusSnapshotV1, StatusStream), ClientError> {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut stream = self.open().await?;
            write_frame(
                &mut stream,
                &ClientFrameV1::SubscribeConfirmed { after_sequence },
            )
            .await?;
            loop {
                let frame = read_frame(&mut stream).await?;
                if let ServerFrameV1::Subscribed(snapshot) = frame {
                    if after_sequence != snapshot.sequence {
                        return Err(ClientError::InvalidCursor);
                    }
                    return Ok((
                        snapshot,
                        StatusStream {
                            stream: Some(stream),
                            last_sequence: Some(after_sequence),
                        },
                    ));
                }
                after_sequence =
                    StatusStream::validate_event(frame, Some(after_sequence))?.sequence;
            }
        })
        .await
        .map_err(|_| ClientError::Timeout)?
    }
    async fn subscribe_inner(
        &self,
        after_sequence: Option<u64>,
    ) -> Result<StatusStream, ClientError> {
        let mut stream = self.open().await?;
        write_frame(&mut stream, &ClientFrameV1::Subscribe { after_sequence }).await?;
        Ok(StatusStream {
            stream: Some(stream),
            last_sequence: after_sequence,
        })
    }
}
pub struct StatusStream {
    stream: Option<UnixStream>,
    last_sequence: Option<u64>,
}
impl StatusStream {
    pub async fn next(&mut self) -> Result<StatusEventV1, ClientError> {
        let mut stream = self.stream.take().ok_or(ClientError::StreamInvalidated)?;
        let event = Self::validate_event(read_frame(&mut stream).await?, self.last_sequence)?;
        self.last_sequence = Some(event.sequence);
        self.stream = Some(stream);
        Ok(event)
    }

    fn validate_event(
        frame: ServerFrameV1,
        last_sequence: Option<u64>,
    ) -> Result<StatusEventV1, ClientError> {
        match frame {
            ServerFrameV1::Event(event) => {
                if event.sequence == 0 || event.status.sequence != event.sequence {
                    return Err(ClientError::InvalidEventSequence);
                }
                if let Some(last) = last_sequence
                    && last.checked_add(1) != Some(event.sequence)
                {
                    return Err(ClientError::SequenceGap {
                        expected: last.saturating_add(1),
                        actual: event.sequence,
                    });
                }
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
