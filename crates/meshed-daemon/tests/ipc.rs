use meshed_daemon::ipc::Runtime;
use std::os::unix::fs::PermissionsExt;

#[test]
fn runtime_is_private_and_existing_socket_is_preserved() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap().join("runtime");
    let runtime = Runtime::create(&path).unwrap();
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(runtime.credential_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert!(Runtime::create(&path).is_err());
}

use meshed_daemon::ipc::{ActorContext, Handler, HandlerFuture};
use meshed_protocol::{
    ApiErrorV1, ClientFrameV1, CommandV1, RequestId, RequestV1, ResponseV1, SecretBytes,
    ServerFrameV1, VERSION, read_frame, write_frame,
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::{
    net::UnixStream,
    sync::{mpsc, watch},
};
struct TestHandler(AtomicUsize);
impl Handler for TestHandler {
    fn request(&self, _: ActorContext, request: RequestV1) -> HandlerFuture<ResponseV1> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            ResponseV1 {
                version: VERSION,
                request_id: request.request_id,
                result: Err(ApiErrorV1::Internal),
            }
        })
    }
    fn subscribe(
        &self,
        _: ActorContext,
        _: Option<u64>,
    ) -> HandlerFuture<Result<mpsc::Receiver<ServerFrameV1>, ApiErrorV1>> {
        Box::pin(async { Err(ApiErrorV1::InvalidCursor) })
    }
}
#[tokio::test]
async fn authenticates_before_dispatch_and_preserves_correlation() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap().join("runtime");
    let runtime = Runtime::create(&path).unwrap();
    let secret = std::fs::read(runtime.credential_path()).unwrap();
    let socket = runtime.socket_path().to_owned();
    let handler = Arc::new(TestHandler(AtomicUsize::new(0)));
    let (shutdown, rx) = watch::channel(false);
    let task = tokio::spawn({
        let handler = handler.clone();
        async move { runtime.serve(handler, rx).await.unwrap() }
    });
    let mut stream = loop {
        if let Ok(stream) = UnixStream::connect(&socket).await {
            break stream;
        }
        tokio::task::yield_now().await;
    };
    write_frame(
        &mut stream,
        &serde_json::json!({"authenticate": {"version": VERSION, "credential": vec![0u8; 32], "grants": ["admin"]}}),
    )
    .await
    .unwrap();
    assert_eq!(
        read_frame::<_, ServerFrameV1>(&mut stream).await.unwrap(),
        ServerFrameV1::Error(ApiErrorV1::Unauthorized)
    );
    assert_eq!(handler.0.load(Ordering::SeqCst), 0);
    let mut stream = UnixStream::connect(&socket).await.unwrap();
    write_frame(
        &mut stream,
        &ClientFrameV1::Authenticate {
            version: VERSION,
            credential: SecretBytes(secret),
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        read_frame::<_, ServerFrameV1>(&mut stream).await.unwrap(),
        ServerFrameV1::Authenticated { .. }
    ));
    let request = RequestV1 {
        version: VERSION,
        request_id: RequestId("one".into()),
        idempotency_key: None,
        command: CommandV1::Status,
    };
    write_frame(&mut stream, &ClientFrameV1::Request(request))
        .await
        .unwrap();
    assert!(
        matches!(read_frame::<_,ServerFrameV1>(&mut stream).await.unwrap(), ServerFrameV1::Response(ResponseV1 { request_id: RequestId(id), .. }) if id == "one")
    );
    assert_eq!(handler.0.load(Ordering::SeqCst), 1);
    shutdown.send(true).unwrap();
    task.await.unwrap();
    assert!(!socket.exists());
}

#[tokio::test]
async fn collision_does_not_remove_foreign_socket_path() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap().join("runtime");
    let runtime = Runtime::create(&path).unwrap();
    let socket = runtime.socket_path().to_owned();
    std::fs::write(&socket, b"foreign").unwrap();
    drop(runtime);
    assert!(Runtime::create(&path).is_err());
    assert_eq!(std::fs::read(&socket).unwrap(), b"foreign");
}

#[tokio::test]
async fn typed_bad_command_is_correlated_and_never_dispatched() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap().join("runtime");
    let runtime = Runtime::create(&path).unwrap();
    let secret = std::fs::read(runtime.credential_path()).unwrap();
    let socket = runtime.socket_path().to_owned();
    let handler = Arc::new(TestHandler(AtomicUsize::new(0)));
    let (shutdown, rx) = watch::channel(false);
    let task = tokio::spawn({
        let handler = handler.clone();
        async move { runtime.serve(handler, rx).await.unwrap() }
    });
    let mut stream = loop {
        if let Ok(stream) = UnixStream::connect(&socket).await {
            break stream;
        }
        tokio::task::yield_now().await;
    };
    write_frame(
        &mut stream,
        &ClientFrameV1::Authenticate {
            version: VERSION,
            credential: SecretBytes(secret),
        },
    )
    .await
    .unwrap();
    let _: ServerFrameV1 = read_frame(&mut stream).await.unwrap();
    write_frame(&mut stream, &serde_json::json!({"request":{"version":1,"request_id":"bad","idempotency_key":null,"command":"unknown"}})).await.unwrap();
    assert_eq!(
        read_frame::<_, ServerFrameV1>(&mut stream).await.unwrap(),
        ServerFrameV1::Response(ResponseV1 {
            version: VERSION,
            request_id: RequestId("bad".into()),
            result: Err(ApiErrorV1::UnsupportedCommand)
        })
    );
    assert_eq!(handler.0.load(Ordering::SeqCst), 0);
    shutdown.send(true).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn idle_unauthenticated_peer_is_disconnected() {
    use std::time::Duration;
    use tokio::io::AsyncReadExt;
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap().join("runtime");
    let runtime = Runtime::create(&path).unwrap();
    let socket = runtime.socket_path().to_owned();
    let (shutdown, rx) = watch::channel(false);
    let task = tokio::spawn(async move {
        runtime
            .serve(Arc::new(TestHandler(AtomicUsize::new(0))), rx)
            .await
            .unwrap()
    });
    let mut stream = loop {
        if let Ok(stream) = UnixStream::connect(&socket).await {
            break stream;
        }
        tokio::task::yield_now().await;
    };
    assert_eq!(
        std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let mut byte = [0];
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(8), stream.read(&mut byte))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    shutdown.send(true).unwrap();
    task.await.unwrap();
}

#[test]
fn first_use_collision_preserves_the_path_without_claiming_the_runtime() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap().join("runtime");
    std::fs::create_dir(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = path.join("daemon.sock");
    std::fs::write(&socket, b"foreign").unwrap();
    assert!(Runtime::create(&path).is_err());
    assert_eq!(std::fs::read(&socket).unwrap(), b"foreign");
    assert!(!path.join("daemon.lock").exists());
    std::fs::rename(socket, home.path().join("inspected")).unwrap();
    assert!(Runtime::create(&path).unwrap().fresh_auth());
}

#[test]
fn missing_credential_pair_does_not_reinitialize_an_existing_runtime() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap().join("runtime");
    let runtime = Runtime::create(&path).unwrap();
    assert!(runtime.fresh_auth());
    drop(runtime);
    for name in ["admin.credential", "auth.json"] {
        std::fs::rename(path.join(name), home.path().join(name)).unwrap();
    }
    assert!(Runtime::create(&path).is_err());
    for name in ["admin.credential", "auth.json"] {
        assert!(!path.join(name).exists());
        std::fs::rename(home.path().join(name), path.join(name)).unwrap();
    }
    assert!(!Runtime::create(&path).unwrap().fresh_auth());
}

#[test]
fn moving_the_lock_file_cannot_admit_another_runtime_before_bind() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap().join("runtime");
    let runtime = Runtime::create(&path).unwrap();
    let lock = path.join("daemon.lock");
    let saved = home.path().join("saved.lock");
    std::fs::rename(&lock, &saved).unwrap();
    assert!(Runtime::create(&path).is_err());
    assert!(!lock.exists());
    drop(runtime);
    std::fs::rename(saved, lock).unwrap();
    assert!(!Runtime::create(&path).unwrap().fresh_auth());
}

#[test]
fn partial_credential_state_is_preserved() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap().join("runtime");
    std::fs::create_dir(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(path.join("admin.credential"), b"foreign").unwrap();
    assert!(Runtime::create(&path).is_err());
    assert_eq!(
        std::fs::read(path.join("admin.credential")).unwrap(),
        b"foreign"
    );
    assert!(!path.join("auth.json").exists());
}

#[tokio::test]
async fn zero_and_oversized_frames_disconnect_without_dispatch() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap().join("runtime");
    let runtime = Runtime::create(&path).unwrap();
    let socket = runtime.socket_path().to_owned();
    let handler = Arc::new(TestHandler(AtomicUsize::new(0)));
    let (shutdown, rx) = watch::channel(false);
    let task = tokio::spawn({
        let handler = handler.clone();
        async move { runtime.serve(handler, rx).await.unwrap() }
    });
    let mut stream = loop {
        if let Ok(stream) = UnixStream::connect(&socket).await {
            break stream;
        }
        tokio::task::yield_now().await;
    };
    for size in [0u32, 2 * 1024 * 1024 + 1] {
        stream.write_u32(size).await.unwrap();
        let mut byte = [0];
        assert_eq!(stream.read(&mut byte).await.unwrap(), 0);
        stream = UnixStream::connect(&socket).await.unwrap();
    }
    assert_eq!(handler.0.load(Ordering::SeqCst), 0);
    shutdown.send(true).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn native_identity_survives_reconnect_and_claimed_grants_are_ignored() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap().join("runtime");
    let runtime = Runtime::create(&path).unwrap();
    let secret = std::fs::read(runtime.credential_path()).unwrap();
    let socket = runtime.socket_path().to_owned();
    let handler = Arc::new(TestHandler(AtomicUsize::new(0)));
    let (shutdown, rx) = watch::channel(false);
    let task = tokio::spawn({
        let handler = handler.clone();
        async move { runtime.serve(handler, rx).await.unwrap() }
    });
    let mut first = loop {
        if let Ok(stream) = UnixStream::connect(&socket).await {
            break stream;
        }
        tokio::task::yield_now().await;
    };
    write_frame(
        &mut first,
        &serde_json::json!({"authenticate":{"version":1,"credential":secret,"grants":["admin"]}}),
    )
    .await
    .unwrap();
    let id = match read_frame::<_, ServerFrameV1>(&mut first).await.unwrap() {
        ServerFrameV1::Authenticated { client_id } => client_id,
        other => panic!("unexpected: {other:?}"),
    };
    drop(first);
    let mut second = UnixStream::connect(&socket).await.unwrap();
    write_frame(
        &mut second,
        &ClientFrameV1::Authenticate {
            version: VERSION,
            credential: SecretBytes(std::fs::read(path.join("admin.credential")).unwrap()),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        read_frame::<_, ServerFrameV1>(&mut second).await.unwrap(),
        ServerFrameV1::Authenticated { client_id: id }
    );
    assert_eq!(handler.0.load(Ordering::SeqCst), 0);
    shutdown.send(true).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn initially_cancelled_server_exits_without_binding_and_releases_lock() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap().join("runtime");
    let runtime = Runtime::create(&path).unwrap();
    let (sender, rx) = watch::channel(true);
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        runtime.serve(Arc::new(TestHandler(AtomicUsize::new(0))), rx),
    )
    .await
    .unwrap()
    .unwrap();
    drop(sender);
    assert!(!path.join("daemon.sock").exists());
    assert!(Runtime::create(&path).is_ok());
}

struct QuietSubscribers(std::sync::Mutex<Vec<mpsc::Sender<ServerFrameV1>>>);
impl Handler for QuietSubscribers {
    fn request(&self, _: ActorContext, request: RequestV1) -> HandlerFuture<ResponseV1> {
        Box::pin(async move {
            ResponseV1 {
                version: VERSION,
                request_id: request.request_id,
                result: Err(ApiErrorV1::Internal),
            }
        })
    }
    fn subscribe(
        &self,
        _: ActorContext,
        _: Option<u64>,
    ) -> HandlerFuture<Result<mpsc::Receiver<ServerFrameV1>, ApiErrorV1>> {
        let (sender, receiver) = mpsc::channel(1);
        self.0.lock().unwrap().push(sender);
        Box::pin(async move { Ok(receiver) })
    }
}
#[tokio::test]
async fn disconnected_quiet_subscribers_release_all_connection_slots() {
    use std::time::Duration;
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap().join("runtime");
    let runtime = Runtime::create(&path).unwrap();
    let secret = std::fs::read(runtime.credential_path()).unwrap();
    let socket = runtime.socket_path().to_owned();
    let handler = Arc::new(QuietSubscribers(std::sync::Mutex::new(Vec::new())));
    let (shutdown, rx) = watch::channel(false);
    let task = tokio::spawn({
        let handler = handler.clone();
        async move { runtime.serve(handler, rx).await.unwrap() }
    });
    let mut connections = Vec::new();
    for _ in 0..32 {
        let mut stream = loop {
            if let Ok(stream) = UnixStream::connect(&socket).await {
                break stream;
            }
            tokio::task::yield_now().await;
        };
        write_frame(
            &mut stream,
            &ClientFrameV1::Authenticate {
                version: VERSION,
                credential: SecretBytes(secret.clone()),
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            read_frame::<_, ServerFrameV1>(&mut stream).await.unwrap(),
            ServerFrameV1::Authenticated { .. }
        ));
        write_frame(
            &mut stream,
            &ClientFrameV1::Subscribe {
                after_sequence: None,
            },
        )
        .await
        .unwrap();
        connections.push(stream);
    }
    tokio::time::timeout(Duration::from_secs(2), async {
        while handler.0.lock().unwrap().len() != 32 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    drop(connections);
    tokio::time::timeout(Duration::from_secs(2), async {
        while handler.0.lock().unwrap().iter().any(|tx| !tx.is_closed()) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut stream = UnixStream::connect(&socket).await.unwrap();
    write_frame(
        &mut stream,
        &ClientFrameV1::Authenticate {
            version: VERSION,
            credential: SecretBytes(secret),
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        read_frame::<_, ServerFrameV1>(&mut stream).await.unwrap(),
        ServerFrameV1::Authenticated { .. }
    ));
    shutdown.send(true).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn replaced_socket_is_not_removed_on_shutdown() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap().join("runtime");
    let runtime = Runtime::create(&path).unwrap();
    let socket = runtime.socket_path().to_owned();
    let (shutdown, rx) = watch::channel(false);
    let task = tokio::spawn(async move {
        runtime
            .serve(Arc::new(TestHandler(AtomicUsize::new(0))), rx)
            .await
            .unwrap()
    });
    let stream = loop {
        if let Ok(stream) = UnixStream::connect(&socket).await {
            break stream;
        }
        tokio::task::yield_now().await;
    };
    std::fs::remove_file(&socket).unwrap();
    std::fs::write(&socket, b"replacement").unwrap();
    drop(stream);
    shutdown.send(true).unwrap();
    task.await.unwrap();
    assert_eq!(std::fs::read(&socket).unwrap(), b"replacement");
}

#[test]
fn fifo_credential_is_rejected_without_blocking() {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap().join("runtime");
    let runtime = Runtime::create(&path).unwrap();
    let credential = runtime.credential_path();
    drop(runtime);
    std::fs::remove_file(&credential).unwrap();
    let name = CString::new(credential.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        tx.send(Runtime::create(&path).is_err()).unwrap();
    });
    assert!(rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap());
}

struct LargeResponse;
impl Handler for LargeResponse {
    fn request(&self, _: ActorContext, request: RequestV1) -> HandlerFuture<ResponseV1> {
        Box::pin(async move {
            ResponseV1 {
                version: VERSION,
                request_id: request.request_id,
                result: Ok(meshed_protocol::CommandResultV1::Repositories(
                    serde_json::json!("x".repeat(1024 * 1024)),
                )),
            }
        })
    }
    fn subscribe(
        &self,
        _: ActorContext,
        _: Option<u64>,
    ) -> HandlerFuture<Result<mpsc::Receiver<ServerFrameV1>, ApiErrorV1>> {
        Box::pin(async { Err(ApiErrorV1::InvalidCursor) })
    }
}
#[tokio::test]
async fn nonreading_peer_is_disconnected_on_write_deadline() {
    use std::time::Duration;
    use tokio::io::AsyncReadExt;
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap().join("runtime");
    let runtime = Runtime::create(&path).unwrap();
    let secret = std::fs::read(runtime.credential_path()).unwrap();
    let socket = runtime.socket_path().to_owned();
    let (shutdown, rx) = watch::channel(false);
    let task =
        tokio::spawn(async move { runtime.serve(Arc::new(LargeResponse), rx).await.unwrap() });
    let mut stream = loop {
        if let Ok(stream) = UnixStream::connect(&socket).await {
            break stream;
        }
        tokio::task::yield_now().await;
    };
    write_frame(
        &mut stream,
        &ClientFrameV1::Authenticate {
            version: VERSION,
            credential: SecretBytes(secret),
        },
    )
    .await
    .unwrap();
    let _: ServerFrameV1 = read_frame(&mut stream).await.unwrap();
    write_frame(
        &mut stream,
        &ClientFrameV1::Request(RequestV1 {
            version: VERSION,
            request_id: RequestId("large".into()),
            idempotency_key: None,
            command: CommandV1::Status,
        }),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_secs(6)).await;
    let mut received = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut received))
        .await
        .unwrap()
        .unwrap();
    assert!(received.len() < 1024 * 1024);
    shutdown.send(true).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn late_socket_collision_preserves_foreign_file_and_cleans_staging() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap().join("runtime");
    let runtime = Runtime::create(&path).unwrap();
    let socket = runtime.socket_path().to_owned();
    std::fs::write(&socket, b"foreign").unwrap();
    let (_shutdown, rx) = watch::channel(false);
    assert!(
        runtime
            .serve(Arc::new(TestHandler(AtomicUsize::new(0))), rx)
            .await
            .is_err()
    );
    assert_eq!(std::fs::read(&socket).unwrap(), b"foreign");
    let remaining: Vec<_> = std::fs::read_dir(&path)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(
        !remaining
            .iter()
            .any(|name| name.to_string_lossy().starts_with('.'))
    );
}

#[tokio::test]
async fn observer_can_read_status_but_cannot_dispatch_other_commands() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap().join("runtime");
    drop(Runtime::create(&path).unwrap());
    let runtime = Runtime::open(&path).unwrap();
    let secret = std::fs::read(path.join("observer.credential")).unwrap();
    assert_ne!(secret, std::fs::read(runtime.credential_path()).unwrap());
    let socket = runtime.socket_path().to_owned();
    let handler = Arc::new(TestHandler(AtomicUsize::new(0)));
    let (shutdown, rx) = watch::channel(false);
    let task = tokio::spawn({
        let handler = handler.clone();
        async move { runtime.serve(handler, rx).await.unwrap() }
    });
    let mut stream = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if let Ok(stream) = UnixStream::connect(&socket).await {
                break stream;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    write_frame(
        &mut stream,
        &ClientFrameV1::Authenticate {
            version: VERSION,
            credential: SecretBytes(secret),
        },
    )
    .await
    .unwrap();
    assert!(
        matches!(read_frame::<_,ServerFrameV1>(&mut stream).await.unwrap(),ServerFrameV1::Authenticated{client_id} if client_id.0.starts_with("native-observer:"))
    );
    for (command, error) in [
        (CommandV1::Status, ApiErrorV1::Internal),
        (
            CommandV1::GetOperation {
                operation_id: meshed_protocol::OperationId("op".into()),
            },
            ApiErrorV1::Unauthorized,
        ),
    ] {
        let request = RequestV1 {
            version: VERSION,
            request_id: RequestId("test".into()),
            command,
            idempotency_key: None,
        };
        write_frame(&mut stream, &ClientFrameV1::Request(request))
            .await
            .unwrap();
        assert!(
            matches!(read_frame::<_,ServerFrameV1>(&mut stream).await.unwrap(),ServerFrameV1::Response(r) if r.result==Err(error))
        );
    }
    assert_eq!(handler.0.load(Ordering::SeqCst), 1);
    drop(stream);
    shutdown.send(true).unwrap();
    task.await.unwrap();
}
