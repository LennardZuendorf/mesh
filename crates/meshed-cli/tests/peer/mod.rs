use meshed_protocol::{ClientFrameV1, ClientId, RequestV1, ServerFrameV1, read_frame, write_frame};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    process::{Output, Stdio},
    time::Duration,
};
use tokio::{
    net::{UnixListener, UnixStream},
    process::Command,
    time::timeout,
};

pub struct Peer {
    pub(super) dir: tempfile::TempDir,
    pub(super) listener: UnixListener,
}
pub struct Request {
    pub stream: UnixStream,
    pub frame: RequestV1,
}
impl Peer {
    pub fn new() -> Self {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let path = dir.path().canonicalize().unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        let cred = path.join("admin.credential");
        fs::write(&cred, [0; 32]).unwrap();
        fs::set_permissions(cred, fs::Permissions::from_mode(0o600)).unwrap();
        Self {
            dir,
            listener: UnixListener::bind(path.join("daemon.sock")).unwrap(),
        }
    }
    pub fn run(&self, args: &[&str]) -> tokio::process::Child {
        self.run_human(&[args, &["--json"]].concat())
    }
    pub fn run_human(&self, args: &[&str]) -> tokio::process::Child {
        let path = self.dir.path().canonicalize().unwrap();
        Command::new(env!("CARGO_BIN_EXE_meshed"))
            .env_clear()
            .env("HOME", &path)
            .args(args)
            .arg("--runtime")
            .arg(path)
            .kill_on_drop(true)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }
    pub async fn request(&self) -> Request {
        timeout(Duration::from_secs(5), async {
            loop {
                let (mut stream, _) = self.listener.accept().await.unwrap();
                assert!(matches!(
                    read_frame(&mut stream).await.unwrap(),
                    ClientFrameV1::Authenticate { .. }
                ));
                write_frame(
                    &mut stream,
                    &ServerFrameV1::Authenticated {
                        client_id: ClientId("fixture".into()),
                    },
                )
                .await
                .unwrap();
                // connect() first probes the socket. Subsequent requests open new connections.
                if let Ok(ClientFrameV1::Request(frame)) = read_frame(&mut stream).await {
                    return Request { stream, frame };
                }
            }
        })
        .await
        .expect("CLI did not request a frame")
    }
    pub async fn finish(process: tokio::process::Child, code: i32) -> Value {
        let output: Output = timeout(Duration::from_secs(6), process.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        assert!(output.stderr.is_empty());
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["schema"], "meshed.cli.v1");
        assert!(output.stdout.ends_with(b"\n"));
        value
    }
}
impl Request {
    pub fn command(&self) -> Value {
        serde_json::to_value(&self.frame.command).unwrap()
    }
    pub async fn ok(&mut self, result: Value) {
        self.respond(json!({"Ok":result})).await;
    }
    pub async fn respond(&mut self, result: Value) {
        write_frame(
            &mut self.stream,
            &json!({"response":{"version":1,"request_id":self.frame.request_id,"result":result}}),
        )
        .await
        .unwrap();
    }
}
