#[path = "../src/runtime.rs"]
mod runtime;

use meshed_client::ClientError;
use meshed_protocol::{
    ApiErrorV1, ClientFrameV1, ClientId, ServerFrameV1, VERSION, read_frame, write_frame,
};
use runtime::{RuntimeError, connect_runtime};
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use tokio::net::UnixListener;

fn mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn fixture() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("rt");
    fs::create_dir(&path).unwrap();
    mode(&path, 0o700);
    let credential = path.join("admin.credential");
    fs::write(&credential, [1; 32]).unwrap();
    mode(&credential, 0o600);
    (dir, path)
}

async fn denied(path: &Path) {
    assert!(matches!(
        connect_runtime(path).await,
        Err(RuntimeError::Unsafe)
    ));
}

#[tokio::test]
async fn requires_canonical_private_runtime_and_exact_credential() {
    let (_dir, path) = fixture();
    let link = path.with_file_name("linked");
    symlink(&path, &link).unwrap();
    denied(&link).await;
    let dangling = path.with_file_name("dangling");
    symlink(path.join("missing"), &dangling).unwrap();
    denied(&dangling).await;
    denied(&path.join("../rt")).await;
    denied(Path::new("rt")).await;
    mode(&path, 0o750);
    denied(&path).await;
    mode(&path, 0o700);
    let credential = path.join("admin.credential");
    mode(&credential, 0o640);
    denied(&path).await;
    mode(&credential, 0o600);
    for size in [0, 31, 33] {
        fs::write(&credential, vec![1; size]).unwrap();
        denied(&path).await;
    }
}

#[tokio::test]
async fn refuses_linked_credentials_fifo_and_socket_symlink() {
    let (_dir, path) = fixture();
    let credential = path.join("admin.credential");
    let other = path.join("other");
    fs::hard_link(&credential, &other).unwrap();
    denied(&path).await;
    fs::remove_file(&credential).unwrap();
    symlink(&other, &credential).unwrap();
    denied(&path).await;
    fs::remove_file(&credential).unwrap();
    let name = CString::new(credential.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    denied(&path).await;
    fs::rename(&other, &credential).unwrap();
    let _peer = UnixListener::bind(&other).unwrap();
    symlink(&other, path.join("daemon.sock")).unwrap();
    denied(&path).await;
}

#[tokio::test]
async fn missing_runtime_and_socket_are_transient() {
    let (_dir, path) = fixture();
    assert!(matches!(
        connect_runtime(&path.join("missing")).await,
        Err(RuntimeError::Unavailable)
    ));
    assert!(matches!(
        connect_runtime(&path).await,
        Err(RuntimeError::Unavailable)
    ));
}

#[tokio::test]
async fn reconnect_reloads_credential_and_preserves_authentication_failure() {
    let (_dir, path) = fixture();
    let listener = UnixListener::bind(path.join("daemon.sock")).unwrap();
    let peer = tokio::spawn(async move {
        for byte in [1, 2] {
            let (mut stream, _) = listener.accept().await.unwrap();
            assert_eq!(
                read_frame::<_, ClientFrameV1>(&mut stream).await.unwrap(),
                ClientFrameV1::Authenticate {
                    version: VERSION,
                    credential: vec![byte; 32].into()
                }
            );
            let frame = if byte == 1 {
                ServerFrameV1::Authenticated {
                    client_id: ClientId("test".into()),
                }
            } else {
                ServerFrameV1::Error(ApiErrorV1::Unauthorized)
            };
            write_frame(&mut stream, &frame).await.unwrap();
        }
    });
    connect_runtime(&path).await.unwrap();
    fs::write(path.join("admin.credential"), [2; 32]).unwrap();
    assert!(matches!(
        connect_runtime(&path).await,
        Err(RuntimeError::Client(ClientError::Api(
            ApiErrorV1::Unauthorized
        )))
    ));
    peer.await.unwrap();
}

#[tokio::test]
async fn discovery_never_borrows_admin_when_observer_is_missing_or_invalid() {
    let (_dir, path) = fixture();
    let socket = UnixListener::bind(path.join("daemon.sock")).unwrap();
    assert!(matches!(
        runtime::connect_observer(&path).await,
        Err(RuntimeError::Unavailable)
    ));
    symlink(
        path.join("admin.credential"),
        path.join("observer.credential"),
    )
    .unwrap();
    assert!(matches!(
        runtime::connect_observer(&path).await,
        Err(RuntimeError::Unsafe)
    ));
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), socket.accept())
            .await
            .is_err()
    );
}

#[test]
fn existing_owner_requires_the_reviewed_process_image() {
    let pid = std::process::id();
    let executable = std::env::current_exe().unwrap().canonicalize().unwrap();
    assert!(!runtime::matches_daemon(
        pid,
        &executable.with_file_name("another-daemon"),
        false
    ));
    assert_eq!(
        runtime::matches_daemon(pid, &executable, false),
        cfg!(any(target_os = "macos", target_os = "linux"))
    );
    #[cfg(target_os = "macos")]
    assert!(!runtime::matches_daemon(pid, &executable, true));
}
