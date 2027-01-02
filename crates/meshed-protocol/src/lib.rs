pub mod backup;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const VERSION: u16 = 1;
pub const MAX_FRAME_SIZE: usize = 2 * 1024 * 1024;

pub enum FrameError {
    Io(std::io::Error),
    Json(serde_json::Error),
    InvalidLength(u32),
}
impl std::fmt::Debug for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}
impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "frame I/O error: {:?}", e.kind()),
            Self::Json(_) => f.write_str("invalid frame JSON"),
            Self::InvalidLength(n) => write!(f, "invalid frame length: {n}"),
        }
    }
}
impl std::error::Error for FrameError {}
impl From<std::io::Error> for FrameError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<serde_json::Error> for FrameError {
    fn from(e: serde_json::Error) -> Self {
        Self::Json(e)
    }
}
pub async fn read_frame<R: AsyncRead + Unpin, T: DeserializeOwned>(
    reader: &mut R,
) -> Result<T, FrameError> {
    let len = reader.read_u32().await?;
    if len == 0 || len as usize > MAX_FRAME_SIZE {
        return Err(FrameError::InvalidLength(len));
    }
    let mut bytes = vec![0; len as usize];
    reader.read_exact(&mut bytes).await?;
    Ok(serde_json::from_slice(&bytes)?)
}
pub async fn write_frame<W: AsyncWrite + Unpin, T: Serialize + ?Sized>(
    writer: &mut W,
    value: &T,
) -> Result<(), FrameError> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.is_empty() || bytes.len() > MAX_FRAME_SIZE {
        return Err(FrameError::InvalidLength(
            u32::try_from(bytes.len()).unwrap_or(u32::MAX),
        ));
    }
    writer.write_u32(bytes.len() as u32).await?;
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}
macro_rules! id { ($($n:ident),*) => { $(#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)] #[serde(transparent)] pub struct $n(pub String);)* }; }
id!(
    RootId,
    RepoId,
    ClientId,
    RequestId,
    IdempotencyKey,
    OperationId,
    TargetId
);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Revision(pub u64);
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretBytes(pub Vec<u8>);
impl std::fmt::Debug for SecretBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretBytes([redacted])")
    }
}
impl From<Vec<u8>> for SecretBytes {
    fn from(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AggregateStateV1 {
    Unavailable,
    Blocked,
    Running,
    Paused,
    Partial,
    Pending,
    Synchronized,
}

/// Use the same state precedence for full snapshots and filtered views.
pub fn aggregate_states(states: impl IntoIterator<Item = AggregateStateV1>) -> AggregateStateV1 {
    use AggregateStateV1 as State;
    fn rank(s: &State) -> u8 {
        match s {
            State::Unavailable => 0,
            State::Blocked => 1,
            State::Running => 2,
            State::Paused => 3,
            State::Partial => 4,
            State::Pending => 5,
            State::Synchronized => 6,
        }
    }
    states
        .into_iter()
        .min_by_key(rank)
        .unwrap_or(State::Unavailable)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepositoryPhaseV1 {
    Idle,
    Queued,
    Fetching,
    Committing,
    Integrating,
    Pushing,
    Verifying,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryResultV1 {
    NotAttempted,
    Delivered,
    Failed,
    Blocked,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetBindingV1 {
    pub fingerprint: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DestinationStatusV1 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<backup::Role>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub target_id: TargetId,
    pub enabled: bool,
    pub latest_result: DeliveryResultV1,
    pub reason: Option<String>,
    pub last_verified_at: Option<String>,
    pub last_verified_sha: Option<String>,
    pub binding: TargetBindingV1,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepositoryStatusV1 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<backup::BackupStatus>,
    pub repository_id: RepoId,
    pub phase: RepositoryPhaseV1,
    pub state: AggregateStateV1,
    pub destinations: Vec<DestinationStatusV1>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusSnapshotV1 {
    pub sequence: u64,
    pub registry_revision: Revision,
    pub aggregate: AggregateStateV1,
    pub paused: bool,
    pub current_operation: Option<OperationId>,
    pub repositories: Vec<RepositoryStatusV1>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusEventV1 {
    pub sequence: u64,
    pub registry_revision: Revision,
    pub repository_id: RepoId,
    pub operation_id: Option<OperationId>,
    pub status: StatusSnapshotV1,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum RelativePath {
    Utf8 { path: String },
    UnixBytes { base64: String },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandV1 {
    Backup(backup::BackupCommand),
    IdentityOwner {
        state: [u64; 2],
    },
    ReserveIdentityOperation {
        state: [u64; 2],
        revision: Revision,
        payload: String,
    },
    Status,
    ListRepositories,
    Pause {
        repo_id: RepoId,
    },
    Resume {
        repo_id: RepoId,
    },
    SyncNow {
        repo_id: RepoId,
    },
    PreviewTargets {
        repo_id: RepoId,
        expected_revision: Revision,
        targets: serde_json::Value,
    },
    ApplyTargets {
        repo_id: RepoId,
        preview_id: String,
        expected_revision: Revision,
    },
    PreviewEnrollment {
        config: serde_json::Value,
    },
    ApplyEnrollment {
        preview_id: String,
        expected_revision: Revision,
    },
    GetOperation {
        operation_id: OperationId,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestV1 {
    pub version: u16,
    pub request_id: RequestId,
    pub idempotency_key: Option<IdempotencyKey>,
    pub command: CommandV1,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiErrorV1 {
    UnsupportedVersion,
    UnsupportedCommand,
    IdempotencyConflict,
    InvalidCursor,
    Capacity,
    Unauthorized,
    InvalidRequest,
    Internal,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandResultV1 {
    Backup(backup::BackupReply),
    IdentityOwner {
        client_id: ClientId,
        revision: Revision,
    },
    IdentityOperationReserved,
    Status(StatusSnapshotV1),
    Event(StatusEventV1),
    Repositories(serde_json::Value),
    Control(serde_json::Value),
    Targets(serde_json::Value),
    Enrollment(serde_json::Value),
    Operation(OperationSnapshot),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationState {
    Pending,
    Running,
    Succeeded,
    Failed,
    Blocked,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationSnapshot {
    pub operation_id: OperationId,
    pub state: OperationState,
    pub result: Option<serde_json::Value>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponseV1 {
    pub version: u16,
    pub request_id: RequestId,
    pub result: Result<CommandResultV1, ApiErrorV1>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientFrameV1 {
    Authenticate {
        version: u16,
        credential: SecretBytes,
    },
    Request(RequestV1),
    Subscribe {
        after_sequence: Option<u64>,
    },
    /// Opt in to a confirmation after replay. Legacy Subscribe receives only events.
    SubscribeConfirmed {
        after_sequence: u64,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerFrameV1 {
    Authenticated {
        client_id: ClientId,
    },
    Response(ResponseV1),
    Event(StatusEventV1),
    /// Current snapshot at the end of replay. A restart can invalidate
    /// observations between connections without changing the sequence.
    Subscribed(StatusSnapshotV1),
    Error(ApiErrorV1),
    ResyncRequired {
        oldest_sequence: u64,
        latest_sequence: u64,
    },
}

impl RelativePath {
    pub fn from_bytes(bytes: &[u8]) -> Self {
        use base64::Engine;
        match std::str::from_utf8(bytes) {
            Ok(path) => Self::Utf8 {
                path: path.to_owned(),
            },
            Err(_) => Self::UnixBytes {
                base64: base64::engine::general_purpose::STANDARD.encode(bytes),
            },
        }
    }
    pub fn decode(&self) -> Result<Vec<u8>, ApiErrorV1> {
        use base64::Engine;
        let bytes = match self {
            Self::Utf8 { path } => path.as_bytes().to_vec(),
            Self::UnixBytes { base64 } => base64::engine::general_purpose::STANDARD
                .decode(base64)
                .map_err(|_| ApiErrorV1::InvalidRequest)?,
        };
        if bytes.contains(&0)
            || bytes
                .split(|b| *b == b'/')
                .any(|part| part.is_empty() || part == b"." || part == b"..")
        {
            return Err(ApiErrorV1::InvalidRequest);
        }
        Ok(bytes)
    }
}

pub fn decode_request(bytes: &[u8]) -> Result<RequestV1, ApiErrorV1> {
    let value = serde_json::from_slice::<StrictValue>(bytes)
        .map_err(|_| ApiErrorV1::InvalidRequest)?
        .0;
    if value.get("version").and_then(serde_json::Value::as_u64) != Some(u64::from(VERSION)) {
        return Err(ApiErrorV1::UnsupportedVersion);
    }
    let command = value.get("command").ok_or(ApiErrorV1::InvalidRequest)?;
    let name = match command {
        serde_json::Value::String(name) => Some(name.as_str()),
        serde_json::Value::Object(map) if map.len() == 1 => map.keys().next().map(String::as_str),
        _ => None,
    }
    .ok_or(ApiErrorV1::InvalidRequest)?;
    if !matches!(
        name,
        "status"
            | "backup"
            | "identity_owner"
            | "reserve_identity_operation"
            | "list_repositories"
            | "pause"
            | "resume"
            | "sync_now"
            | "preview_targets"
            | "apply_targets"
            | "preview_enrollment"
            | "apply_enrollment"
            | "get_operation"
    ) {
        return Err(ApiErrorV1::UnsupportedCommand);
    }
    let request: RequestV1 =
        serde_json::from_value(value).map_err(|_| ApiErrorV1::InvalidRequest)?;
    // Historical records remain decodable. Old clients cannot acknowledge incoming changes.
    if matches!(
        request.command,
        CommandV1::Backup(backup::BackupCommand::Preview(backup::Change::Add { .. }))
    ) {
        return Err(ApiErrorV1::UnsupportedCommand);
    }
    Ok(request)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestDecodeError {
    pub request_id: Option<RequestId>,
    pub error: ApiErrorV1,
}
/// Read one framed client message and retain correlation for typed request failures.
pub async fn read_client_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<Result<ClientFrameV1, RequestDecodeError>, FrameError> {
    let value = read_frame::<_, StrictValue>(reader).await?.0;
    if value.as_object().is_none_or(|o| o.len() != 1) {
        return Ok(Err(RequestDecodeError {
            request_id: None,
            error: ApiErrorV1::InvalidRequest,
        }));
    }
    if let Some(request) = value.get("request") {
        let request_id = request
            .get("request_id")
            .and_then(serde_json::Value::as_str)
            .map(|s| RequestId(s.to_owned()));
        let bytes = serde_json::to_vec(request)?;
        return Ok(decode_request(&bytes)
            .map(ClientFrameV1::Request)
            .map_err(|error| RequestDecodeError { request_id, error }));
    }
    let frame: ClientFrameV1 = match serde_json::from_value(value) {
        Ok(frame) => frame,
        Err(_) => {
            return Ok(Err(RequestDecodeError {
                request_id: None,
                error: ApiErrorV1::InvalidRequest,
            }));
        }
    };
    if matches!(frame, ClientFrameV1::Authenticate { version, .. } if version != VERSION) {
        return Ok(Err(RequestDecodeError {
            request_id: None,
            error: ApiErrorV1::UnsupportedVersion,
        }));
    }
    Ok(Ok(frame))
}

/// JSON value that rejects duplicate keys at every nesting level.
pub struct StrictValue(pub serde_json::Value);
impl<'de> Deserialize<'de> for StrictValue {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = StrictValue;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("JSON with unique object keys")
            }
            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(StrictValue(v.into()))
            }
            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(StrictValue(v.into()))
            }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(StrictValue(v.into()))
            }
            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Self::Value, E> {
                serde_json::Number::from_f64(v)
                    .map(|n| StrictValue(n.into()))
                    .ok_or_else(|| E::custom("invalid number"))
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(StrictValue(v.into()))
            }
            fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(StrictValue(v.into()))
            }
            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(StrictValue(serde_json::Value::Null))
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(StrictValue(serde_json::Value::Null))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut values = Vec::new();
                while let Some(value) = seq.next_element::<StrictValue>()? {
                    values.push(value.0);
                }
                Ok(StrictValue(values.into()))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut values = serde_json::Map::new();
                while let Some((key, value)) = map.next_entry::<String, StrictValue>()? {
                    if values.insert(key, value.0).is_some() {
                        return Err(serde::de::Error::custom("duplicate key"));
                    }
                }
                Ok(StrictValue(values.into()))
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}
