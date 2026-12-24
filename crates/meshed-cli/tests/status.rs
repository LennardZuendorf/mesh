use serde_json::Value;
use std::process::Command;

#[test]
fn unavailable_runtime_is_structured_and_does_not_create_anything() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().canonicalize().unwrap().join("missing");
    let output = Command::new(env!("CARGO_BIN_EXE_meshed"))
        .env_clear()
        .env("HOME", dir.path())
        .args(["status", "show", "--json", "--runtime"])
        .arg(&runtime)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    assert!(!runtime.exists());
    assert!(output.stderr.is_empty());
    let record: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(record["kind"], "error");
    assert_eq!(record["error"]["code"], "unavailable");
}

mod peer;
use peer::Peer;
use serde_json::json;
fn snapshot() -> Value {
    json!({"sequence":u64::MAX,"registry_revision":42,"aggregate":"partial","paused":true,"current_operation":null,
    "repositories":[{"repository_id":"notes","phase":"idle","state":"partial","destinations":[
     {"target_id":"primary","enabled":true,"latest_result":"delivered","reason":null,
      "last_verified_at":"2019-10-12T11:00:00+02:00","last_verified_sha":"hidden-sha","binding":{"fingerprint":"hidden-binding"}},
     {"target_id":"mirror","enabled":true,"latest_result":"failed","reason":"hidden\u{1b}git error",
      "last_verified_at":null,"last_verified_sha":null,"binding":{"fingerprint":"hidden-binding"}}
    ]}]})
}
#[tokio::test]
async fn filtered_status_is_safe_and_precise() {
    let peer = Peer::new();
    let process = peer.run(&["repo", "show", "notes"]);
    let mut request = peer.request().await;
    assert_eq!(request.command(), json!("status"));
    request.ok(json!({"status":snapshot()})).await;
    let data = Peer::finish(process, 0).await;
    assert_eq!(data["kind"], "status");
    let row = &data["data"];
    assert_eq!(row["sequence"], u64::MAX.to_string());
    assert_eq!(row["selected_repository_id"], "notes");
    assert_eq!(row["aggregate"], "partial");
    assert_eq!(row["any_paused"], true);
    let destinations = &row["repositories"][0]["destinations"];
    assert_eq!(destinations[0]["id"], "mirror");
    assert_eq!(destinations[1]["last_verified_at"], "2019-10-12T09:00:00Z");
    assert!(!data.to_string().contains("hidden"));
}

#[tokio::test]
async fn rejects_missing_repo_and_wrong_response_kind() {
    for (response, code) in [
        (json!({"status":snapshot()}), 5),
        (json!({"repositories":[]}), 4),
    ] {
        let peer = Peer::new();
        let process = peer.run(&["repo", "show", "absent"]);
        peer.request().await.ok(response).await;
        assert_eq!(Peer::finish(process, code).await["kind"], "error");
    }
}

use meshed_protocol::{ClientFrameV1, read_frame, write_frame};
use std::os::fd::AsRawFd;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdout},
    time::{Duration, sleep, timeout},
};

type Output = Lines<BufReader<ChildStdout>>;
const WAIT: Duration = Duration::from_secs(5);

async fn subscribe(peer: &Peer, snap: &Value) -> peer::Request {
    let mut req = peer.request().await;
    assert_eq!(req.command(), json!("status"));
    req.ok(json!({"status":snap})).await;
    let sub: ClientFrameV1 = timeout(WAIT, read_frame(&mut req.stream))
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        sub,
        ClientFrameV1::Subscribe {
            after_sequence: Some(7)
        }
    ));
    req
}

async fn data(lines: &mut Output) -> Value {
    let line = timeout(WAIT, lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .expect("watch closed");
    let row: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(row["kind"], "status");
    row["data"].clone()
}

async fn finish_watch(mut child: Child, lines: Output) {
    drop(lines);
    assert!(
        timeout(WAIT, child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
}

fn event(sequence: u64) -> Value {
    let mut status = snapshot();
    status["sequence"] = json!(sequence);
    json!({"event":{"sequence":sequence,"registry_revision":42,"repository_id":"notes","operation_id":null,"status":status}})
}

enum Interruption {
    Gap,
    BadJson,
    BadLength,
    DuplicateRepository,
    Resume,
}
async fn recover(interruption: Interruption) {
    let peer = Peer::new();
    let mut child = peer.run(&["status", "watch"]);
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut snap = snapshot();
    snap["sequence"] = json!(7);
    let mut req = subscribe(&peer, &snap).await;
    let first = data(&mut lines).await;
    assert_eq!(first["connected"], true);
    assert_eq!(first["sequence"], "7");
    match interruption {
        Interruption::Gap => write_frame(&mut req.stream, &event(9)).await.unwrap(),
        Interruption::BadJson => req.stream.write_all(&[0, 0, 0, 1, b'{']).await.unwrap(),
        Interruption::BadLength => req.stream.write_u32(0).await.unwrap(),
        Interruption::DuplicateRepository => {
            let mut frame = event(8);
            let rows = frame["event"]["status"]["repositories"]
                .as_array_mut()
                .unwrap();
            rows.push(rows[0].clone());
            write_frame(&mut req.stream, &frame).await.unwrap();
        }
        Interruption::Resume => {
            // Queue an otherwise valid next frame while the client is stopped.
            let pid = child.id().unwrap() as i32;
            assert_eq!(unsafe { libc::kill(pid, libc::SIGSTOP) }, 0);
            timeout(WAIT, async {
                let mut status = 0;
                while unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG | libc::WUNTRACED) }
                    == 0
                {
                    sleep(Duration::from_millis(10)).await;
                }
                assert!(libc::WIFSTOPPED(status));
            })
            .await
            .unwrap();
            write_frame(&mut req.stream, &event(8)).await.unwrap();
            assert_eq!(unsafe { libc::kill(pid, libc::SIGCONT) }, 0);
        }
    }
    let old = data(&mut lines).await;
    assert_eq!(old["sequence"], "7");
    assert_eq!(old["stale"], true);
    assert_eq!(old["repositories"][0]["stale"], true);
    assert_eq!(old["aggregate"], Value::Null);
    let _next = subscribe(&peer, &snap).await;
    assert_eq!(data(&mut lines).await, first);
    finish_watch(child, lines).await;
}

#[tokio::test]
async fn watch_rejects_gaps_and_resnapshots_even_at_same_sequence() {
    recover(Interruption::Gap).await;
}

#[tokio::test]
async fn watch_resnapshots_after_invalid_stream_json() {
    recover(Interruption::BadJson).await;
}

#[tokio::test]
async fn watch_resnapshots_after_invalid_stream_length() {
    recover(Interruption::BadLength).await;
}

#[tokio::test]
async fn watch_resnapshots_after_duplicate_repository_in_event() {
    recover(Interruption::DuplicateRepository).await;
}

#[tokio::test]
async fn resume_invalidates_an_already_readable_frame() {
    recover(Interruption::Resume).await;
}

#[tokio::test]
async fn incompatible_initial_response_is_fatal() {
    let peer = Peer::new();
    let mut child = peer.run(&["status", "watch"]);
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    peer.request().await.ok(json!({"repositories":[]})).await;
    assert_eq!(data(&mut lines).await["connected"], false);
    let line = timeout(WAIT, lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap()["error"]["code"],
        "protocol"
    );
    assert_eq!(
        timeout(WAIT, child.wait()).await.unwrap().unwrap().code(),
        Some(4)
    );
}

async fn backpressured(peer: &Peer) -> (Child, ChildStdout, peer::Request) {
    let mut child = peer.run(&["status", "watch"]);
    // Keep the read end open and unread. A single record exceeds the pipe capacity.
    let stdout = child.stdout.take().unwrap();
    let mut snap = snapshot();
    snap["sequence"] = json!(7);
    let row = snap["repositories"][0].clone();
    snap["repositories"] = json!(
        (0..1800)
            .map(|i| {
                let mut repo = row.clone();
                repo["repository_id"] = json!(format!("item-{i}"));
                repo
            })
            .collect::<Vec<_>>()
    );
    let req = subscribe(peer, &snap).await;
    let mut ready = libc::pollfd {
        fd: stdout.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    timeout(WAIT, async {
        while unsafe { libc::poll(&mut ready, 1, 0) } == 0 {
            sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .unwrap();
    assert!(ready.revents & libc::POLLIN != 0);
    (child, stdout, req)
}

#[tokio::test]
async fn termination_survives_backpressure_on_json_output() {
    let peer = Peer::new();
    let (mut child, stdout, _req) = backpressured(&peer).await;
    assert_eq!(
        unsafe { libc::kill(child.id().unwrap() as i32, libc::SIGTERM) },
        0
    );
    let result = timeout(Duration::from_secs(2), child.wait()).await;
    drop(stdout);
    assert_eq!(
        result
            .expect("SIGTERM cannot wait for the pipe reader")
            .unwrap()
            .code(),
        Some(143)
    );
}

#[tokio::test]
async fn full_queue_drops_stream_and_discards_obsolete_current_rows() {
    let peer = Peer::new();
    let (child, stdout, mut req) = backpressured(&peer).await;
    // Eight queued events and one overflow. Keep the server socket open.
    for i in 8..=16 {
        write_frame(&mut req.stream, &event(i)).await.unwrap();
    }
    assert_eq!(
        timeout(WAIT, req.stream.read(&mut [0]))
            .await
            .expect("full queue kept the old stream alive")
            .unwrap(),
        0
    );
    let mut lines = BufReader::new(stdout).lines();
    assert_eq!(data(&mut lines).await["sequence"], "7");
    let stale = data(&mut lines).await;
    assert_eq!(stale["stale"], true);
    let mut snap = snapshot();
    snap["sequence"] = json!(7);
    let _next = subscribe(&peer, &snap).await;
    assert_eq!(data(&mut lines).await["connected"], true);
    finish_watch(child, lines).await;
}
