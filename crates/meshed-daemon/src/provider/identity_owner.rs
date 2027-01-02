//! Bind identity preparation to the same authenticated owner as destination setup.
use super::{private_dir, ssh_setup::sha256};
use crate::backup::{read_record, write_record};
use meshed_core::{LockGuard, acquire_lock, peer::matches_daemon};
use meshed_protocol::{
    ApiErrorV1, ClientFrameV1, ClientId, CommandResultV1, CommandV1, IdempotencyKey, RequestId,
    RequestV1, Revision, ServerFrameV1, StrictValue, VERSION, backup::BackupError, read_frame,
    write_frame,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io::ErrorKind,
    os::{
        fd::{FromRawFd, RawFd},
        unix::fs::{FileTypeExt, MetadataExt},
    },
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{net::UnixStream, time::timeout};

const TTL: u64 = 300;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request<T> {
    pub setup: T,
    pub approval: Option<String>,
    pub key: Option<String>,
    pub revision: Option<Revision>,
    pub import_fd: Option<RawFd>,
    pub session: Option<Session>,
}

pub(super) fn read_request<T: serde::de::DeserializeOwned>() -> Result<Request<T>, BackupError> {
    let input = meshed_core::config::read_bounded(std::io::stdin().lock(), 128 * 1024)
        .map_err(|_| BackupError::Invalid)?;
    let data: StrictValue = serde_json::from_slice(&input).map_err(|_| BackupError::Invalid)?;
    serde_json::from_value(data.0).map_err(|_| BackupError::Invalid)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Session {
    fd: RawFd,
    runtime: PathBuf,
    endpoint: [u64; 4],
}

#[derive(Debug, PartialEq, Eq, Serialize)]
struct Scope {
    client: ClientId,
    revision: Revision,
    state: [u64; 2],
    pid: u32,
    endpoint: [u64; 4],
}

pub(super) struct Owner {
    stream: UnixStream,
    runtime: PathBuf,
    scope: Scope,
}

fn state_pin(state: &Path) -> Result<[u64; 2], BackupError> {
    let metadata = private_dir(state)?;
    Ok([metadata.dev(), metadata.ino()])
}

impl Owner {
    pub async fn connect(state: &Path, session: Option<Session>) -> Result<Self, BackupError> {
        let Session {
            fd,
            runtime,
            endpoint,
        } = session.ok_or(BackupError::Unauthorized)?;
        if fd < 3 || unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            return Err(BackupError::Unauthorized);
        }
        // SAFETY: the inherited socket descriptor belongs to this single-use helper.
        let socket = unsafe { std::os::unix::net::UnixStream::from_raw_fd(fd) };
        socket
            .set_nonblocking(true)
            .map_err(|_| BackupError::Unauthorized)?;
        let mut stream = UnixStream::from_std(socket).map_err(|_| BackupError::Unauthorized)?;
        let peer = stream.peer_cred().map_err(|_| BackupError::Unauthorized)?;
        let pid = peer
            .pid()
            .and_then(|pid| u32::try_from(pid).ok())
            .ok_or(BackupError::Unauthorized)?;
        let daemon = std::env::current_exe()
            .and_then(|path| path.canonicalize())
            .map_err(|_| BackupError::Unavailable)?
            .with_file_name("meshed-daemon");
        let packaged = daemon
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .is_some_and(|app| app.extension().is_some_and(|ext| ext == "app"));
        if peer.uid() != unsafe { libc::geteuid() } || !matches_daemon(pid, &daemon, packaged) {
            return Err(BackupError::Unauthorized);
        }
        check_endpoint(&runtime, endpoint)?;
        let state = state_pin(state)?;
        let (client, revision) = attest(&mut stream, state).await?;
        Ok(Self {
            stream,
            runtime,
            scope: Scope {
                client,
                revision,
                state,
                pid,
                endpoint,
            },
        })
    }

    async fn recheck(&mut self, state: &Path) -> Result<(), BackupError> {
        check_endpoint(&self.runtime, self.scope.endpoint)?;
        let pin = state_pin(state)?;
        if self.scope.state != pin {
            return Err(BackupError::Stale);
        }
        let (client, revision) = attest(&mut self.stream, pin).await?;
        if self.scope.client != client || self.scope.revision != revision {
            return Err(BackupError::Stale);
        }
        Ok(())
    }

    async fn reserve(&mut self, key: &str, payload: &str) -> Result<(), BackupError> {
        let response = request_owner(
            &mut self.stream,
            "identity-reservation",
            Some(IdempotencyKey(key.into())),
            CommandV1::ReserveIdentityOperation {
                state: self.scope.state,
                revision: self.scope.revision,
                payload: payload.into(),
            },
        )
        .await?;
        match response {
            Ok(CommandResultV1::IdentityOperationReserved) => Ok(()),
            Err(ApiErrorV1::IdempotencyConflict) => Err(BackupError::Conflict),
            Err(ApiErrorV1::Capacity) => Err(BackupError::Capacity),
            Err(ApiErrorV1::InvalidRequest) => Err(BackupError::Stale),
            Err(ApiErrorV1::Internal) => Err(BackupError::Unavailable),
            _ => Err(BackupError::Unauthorized),
        }
    }

    pub fn revision(&self) -> Revision {
        self.scope.revision
    }

    pub(super) fn preview(
        &self,
        action: &str,
        setup: &impl Serialize,
    ) -> Result<(String, u64), BackupError> {
        let expires = super::ssh_setup::now()? + TTL;
        Ok((token(&self.scope, action, setup, expires)?, expires))
    }
}

fn check_endpoint(runtime: &Path, expected: [u64; 4]) -> Result<(), BackupError> {
    let dir = private_dir(runtime)?;
    let socket = runtime
        .join("daemon.sock")
        .symlink_metadata()
        .map_err(|_| BackupError::Unauthorized)?;
    if socket.file_type().is_socket()
        && socket.uid() == dir.uid()
        && [dir.dev(), dir.ino(), socket.dev(), socket.ino()] == expected
    {
        Ok(())
    } else {
        Err(BackupError::Unauthorized)
    }
}

async fn attest(
    stream: &mut UnixStream,
    state: [u64; 2],
) -> Result<(ClientId, Revision), BackupError> {
    match request_owner(
        stream,
        "identity-owner",
        None,
        CommandV1::IdentityOwner { state },
    )
    .await?
    {
        Ok(CommandResultV1::IdentityOwner {
            client_id,
            revision,
        }) => Ok((client_id, revision)),
        _ => Err(BackupError::Unauthorized),
    }
}

async fn request_owner(
    stream: &mut UnixStream,
    id: &str,
    idempotency_key: Option<IdempotencyKey>,
    command: CommandV1,
) -> Result<Result<CommandResultV1, ApiErrorV1>, BackupError> {
    let request_id = RequestId(id.into());
    let request = ClientFrameV1::Request(RequestV1 {
        version: VERSION,
        request_id: request_id.clone(),
        idempotency_key,
        command,
    });
    let frame = timeout(Duration::from_secs(5), async {
        write_frame(stream, &request).await?;
        read_frame(stream).await
    })
    .await
    .map_err(|_| BackupError::Unavailable)?
    .map_err(|_| BackupError::Unauthorized)?;
    match frame {
        ServerFrameV1::Response(reply)
            if reply.request_id == request_id && reply.version == VERSION =>
        {
            Ok(reply.result)
        }
        _ => Err(BackupError::Unauthorized),
    }
}

fn digest(input: &impl Serialize) -> Result<String, BackupError> {
    serde_json::to_vec(input)
        .map(|data| sha256(&data))
        .map_err(|_| BackupError::Invalid)
}

fn token(
    scope: &Scope,
    action: &str,
    setup: &impl Serialize,
    expires: u64,
) -> Result<String, BackupError> {
    let hash = digest(&(scope, action, setup, expires))?;
    Ok(format!("{expires}.{hash}"))
}

fn current(
    scope: &Scope,
    action: &str,
    setup: &impl Serialize,
    approval: &str,
) -> Result<bool, BackupError> {
    let Some(expires) = approval
        .split_once('.')
        .and_then(|(until, _)| until.parse().ok())
    else {
        return Ok(false);
    };
    let now = super::ssh_setup::now()?;
    Ok((now..=now + TTL).contains(&expires) && approval == token(scope, action, setup, expires)?)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    payload: String,
    result: Option<Value>,
    #[serde(default)]
    credential_verified: bool,
}

pub(super) enum Admission {
    Replay(Value),
    Apply(Mutation),
}

pub(super) struct Mutation {
    _runner: LockGuard,
    path: PathBuf,
    receipt: Receipt,
    current: bool,
}

impl Mutation {
    /// A pending receipt is reserved before any side effect. Only matching
    /// completed receipts replay across preview expiration or an owner restart.
    pub async fn admit(
        owner: &mut Owner,
        state: &Path,
        action: &str,
        setup: &impl Serialize,
        confirmation: (&str, Revision),
        key: &str,
        import: Option<&[u8]>,
    ) -> Result<Admission, BackupError> {
        if key.is_empty() || key.len() > 256 || key.chars().any(char::is_control) {
            return Err(BackupError::Invalid);
        }
        let _runner = acquire_lock(&state.join("runner.lock"))
            .map_err(|_| BackupError::Io)?
            .ok_or(BackupError::Unavailable)?;
        owner.recheck(state).await?;
        let payload = digest(&(action, setup, confirmation, import.map(sha256)))?;
        let dir = state.join("identity-operations");
        let path = dir.join(digest(&(&owner.scope.client, key))?);
        let previous = match dir.symlink_metadata() {
            Ok(_) => {
                private_dir(&dir)?;
                read_record::<Receipt>(&path)?
            }
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(_) => return Err(BackupError::Io),
        };
        let current = confirmation.1 == owner.scope.revision
            && current(&owner.scope, action, setup, confirmation.0)?;
        if previous
            .as_ref()
            .is_some_and(|saved| saved.payload != payload)
        {
            return Err(BackupError::Conflict);
        }
        if previous.is_none() && !current {
            return Err(BackupError::Stale);
        }
        // The daemon owns client/key reservations across mutation types.
        // A local receipt only tracks the identity-specific work and result.
        owner.reserve(key, &payload).await?;
        let receipt = match previous {
            Some(Receipt {
                result: Some(result),
                ..
            }) => return Ok(Admission::Replay(result)),
            Some(pending) => pending,
            None => {
                super::ssh_setup::private_directory(&dir)?;
                std::fs::File::open(state)
                    .and_then(|dir| dir.sync_all())
                    .map_err(|_| BackupError::Io)?;
                let pending = Receipt {
                    payload,
                    result: None,
                    credential_verified: false,
                };
                write_record(&path, &pending)?;
                pending
            }
        };
        Ok(Admission::Apply(Self {
            _runner,
            path,
            receipt,
            current,
        }))
    }

    pub fn operation(&self) -> Result<String, BackupError> {
        digest(&(self.path.file_name(), &self.receipt.payload))
    }

    pub async fn authorize(&self, owner: &mut Owner, state: &Path) -> Result<(), BackupError> {
        if !self.current {
            return Err(BackupError::Stale);
        }
        owner.recheck(state).await
    }

    pub fn credential_verified(&self) -> bool {
        self.receipt.credential_verified
    }

    pub fn record_credential_verification(&mut self) -> Result<(), BackupError> {
        self.receipt.credential_verified = true;
        write_record(&self.path, &self.receipt)
    }

    pub fn complete(mut self, result: Value) -> Result<Value, BackupError> {
        self.receipt.result = Some(result.clone());
        write_record(&self.path, &self.receipt)?;
        Ok(result)
    }
}

pub(super) fn import(fd: RawFd) -> Result<Vec<u8>, BackupError> {
    if std::fs::File::open("/dev/tty").is_err() {
        return Err(BackupError::Invalid);
    }
    super::ssh_setup::protected_input(fd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshed_protocol::ResponseV1;
    use serde_json::json;
    use std::{
        fs,
        os::unix::{fs::PermissionsExt, net::UnixListener},
    };

    struct Fixture {
        _dir: tempfile::TempDir,
        state: PathBuf,
        runtime: PathBuf,
        _listener: UnixListener,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let state = root.join("state");
            let runtime = root.join("runtime");
            for path in [&state, &runtime] {
                fs::create_dir(path).unwrap();
                fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
            }
            let listener = UnixListener::bind(runtime.join("daemon.sock")).unwrap();
            Self {
                _dir: dir,
                state,
                runtime,
                _listener: listener,
            }
        }

        fn owner(&self, user: &str, pid: u32, revision: u64) -> Owner {
            self.owner_task(user, pid, revision).0
        }

        fn owner_task(
            &self,
            user: &str,
            pid: u32,
            revision: u64,
        ) -> (Owner, tokio::task::JoinHandle<()>) {
            let (stream, mut server) = UnixStream::pair().unwrap();
            let dir = self.runtime.symlink_metadata().unwrap();
            let socket = self.runtime.join("daemon.sock").symlink_metadata().unwrap();
            let scope = Scope {
                client: ClientId(user.into()),
                revision: Revision(revision),
                state: state_pin(&self.state).unwrap(),
                pid,
                endpoint: [dir.dev(), dir.ino(), socket.dev(), socket.ino()],
            };
            let state = scope.state;
            let client_id = scope.client.clone();
            let task = tokio::spawn(async move {
                while let Ok(Ok(ClientFrameV1::Request(request))) =
                    meshed_protocol::read_client_frame(&mut server).await
                {
                    let result = match request.command {
                        CommandV1::IdentityOwner { state: observed } => {
                            assert_eq!(observed, state);
                            assert!(request.idempotency_key.is_none());
                            CommandResultV1::IdentityOwner {
                                client_id: client_id.clone(),
                                revision: Revision(revision),
                            }
                        }
                        CommandV1::ReserveIdentityOperation {
                            state: observed,
                            revision: expected,
                            payload,
                        } => {
                            assert_eq!(observed, state);
                            assert_eq!(expected, Revision(revision));
                            assert!(request.idempotency_key.is_some());
                            assert_eq!(payload.len(), 64);
                            CommandResultV1::IdentityOperationReserved
                        }
                        _ => panic!("unexpected command"),
                    };
                    let reply = ServerFrameV1::Response(ResponseV1 {
                        version: VERSION,
                        request_id: request.request_id,
                        result: Ok(result),
                    });
                    write_frame(&mut server, &reply).await.unwrap();
                }
            });
            (
                Owner {
                    stream,
                    runtime: self.runtime.clone(),
                    scope,
                },
                task,
            )
        }
    }

    #[tokio::test]
    async fn ssh_key_is_discarded_when_owner_exits_while_keygen_is_running() {
        use crate::provider::ssh_setup::{prepare_key, tests::setup};
        let fixture = Fixture::new();
        let input = setup();
        let (mut owner, daemon) = fixture.owner_task("admin-a", 11, 3);
        let action = "ssh-prepare";
        let (approval, _) = owner.preview(action, &input).unwrap();
        let Admission::Apply(pending) = Mutation::admit(
            &mut owner,
            &fixture.state,
            action,
            &input,
            (&approval, Revision(3)),
            "prepare",
            None,
        )
        .await
        .unwrap() else {
            panic!("expected a new mutation")
        };
        pending.authorize(&mut owner, &fixture.state).await.unwrap();
        let keygen = fixture.state.join("ssh-keygen-fixture");
        fs::write(
            &keygen,
            r#"#!/bin/sh
set -eu
if [ "$1" = -q ]; then
    /usr/bin/ssh-keygen "$@"
    : > "${0%/*}/key-generated"
    while [ ! -f "${0%/*}/owner-exited" ]; do /bin/sleep 0.02; done
else
    exec /usr/bin/ssh-keygen "$@"
fi
"#,
        )
        .unwrap();
        fs::set_permissions(&keygen, fs::Permissions::from_mode(0o700)).unwrap();
        let disappear = async {
            timeout(Duration::from_secs(5), async {
                while !fixture.state.join("key-generated").exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            daemon.abort();
            assert!(daemon.await.unwrap_err().is_cancelled());
            fs::write(fixture.state.join("owner-exited"), b"").unwrap();
        };
        let (result, ()) = tokio::join!(
            prepare_key(
                &fixture.state,
                &input,
                None,
                &keygen,
                pending.authorize(&mut owner, &fixture.state)
            ),
            disappear,
        );
        assert!(matches!(result, Err(BackupError::Unauthorized)));
        let generation = fixture.state.join("identities/copy/1");
        assert_eq!(fs::read_dir(generation).unwrap().count(), 0);
        assert!(
            read_record::<Receipt>(&pending.path)
                .unwrap()
                .unwrap()
                .result
                .is_none()
        );
    }

    #[tokio::test]
    async fn verification_replay_survives_expiration_restart_and_secret_free_receipts() {
        let fixture = Fixture::new();
        let setup = json!({"ref": "refs/heads/main", "generation": 3});
        let key = "operator retry key";
        let action = "ssh-verify";
        let mut owner = fixture.owner("admin-a", 11, 3);
        let expires = super::super::ssh_setup::now().unwrap() + 1;
        let approval = token(&owner.scope, action, &setup, expires).unwrap();
        let result = json!({"read":"verified", "tip":"fixture-tip"});
        let admitted = Mutation::admit(
            &mut owner,
            &fixture.state,
            action,
            &setup,
            (&approval, Revision(3)),
            key,
            None,
        )
        .await
        .unwrap();
        let Admission::Apply(pending) = admitted else {
            panic!("expected a new mutation")
        };
        pending.authorize(&mut owner, &fixture.state).await.unwrap();
        pending.complete(result.clone()).unwrap();
        drop(owner);
        tokio::time::sleep(Duration::from_secs(2)).await;
        let mut restarted = fixture.owner("admin-a", 12, 4);
        let replay = Mutation::admit(
            &mut restarted,
            &fixture.state,
            action,
            &setup,
            (&approval, Revision(3)),
            key,
            None,
        )
        .await
        .unwrap();
        assert!(matches!(replay, Admission::Replay(saved) if saved == result));
        let different = Mutation::admit(
            &mut restarted,
            &fixture.state,
            "ssh-prepare",
            &setup,
            (&approval, Revision(3)),
            key,
            None,
        )
        .await;
        assert!(matches!(different, Err(BackupError::Conflict)));
        let mut second_client = fixture.owner("admin-b", 12, 4);
        let second = Mutation::admit(
            &mut second_client,
            &fixture.state,
            action,
            &setup,
            (&approval, Revision(3)),
            key,
            None,
        )
        .await;
        assert!(matches!(second, Err(BackupError::Stale)));
        let (fresh, _) = second_client.preview(action, &setup).unwrap();
        let second = Mutation::admit(
            &mut second_client,
            &fixture.state,
            action,
            &setup,
            (&fresh, Revision(4)),
            key,
            None,
        )
        .await
        .unwrap();
        assert!(matches!(second, Admission::Apply(_)));
    }

    #[tokio::test]
    async fn interrupted_sign_in_reserves_the_key_for_the_exact_approved_payload() {
        let fixture = Fixture::new();
        let setup = json!({"account": "fixture", "generation": 3});
        let action = "private-gh-login";
        let key = "retry";
        let mut owner = fixture.owner("admin-a", 11, 3);
        let (approval, _) = owner.preview(action, &setup).unwrap();
        let import = b"private fixture material";
        let admitted = Mutation::admit(
            &mut owner,
            &fixture.state,
            action,
            &setup,
            (&approval, Revision(3)),
            key,
            Some(import),
        )
        .await
        .unwrap();
        let Admission::Apply(mut pending) = admitted else {
            panic!("expected pending")
        };
        assert!(!pending.credential_verified());
        pending.record_credential_verification().unwrap();
        let operation = pending.operation().unwrap();
        let bytes = fs::read(&pending.path).unwrap();
        assert!(!bytes.windows(import.len()).any(|window| window == import));
        drop(pending);
        let wrong = Mutation::admit(
            &mut owner,
            &fixture.state,
            action,
            &setup,
            (&approval, Revision(3)),
            key,
            Some(b"changed"),
        )
        .await;
        assert!(matches!(wrong, Err(BackupError::Conflict)));
        let right = Mutation::admit(
            &mut owner,
            &fixture.state,
            action,
            &setup,
            (&approval, Revision(3)),
            key,
            Some(import),
        )
        .await
        .unwrap();
        assert!(
            matches!(right, Admission::Apply(pending) if pending.operation().unwrap() == operation && pending.credential_verified())
        );
    }
}
