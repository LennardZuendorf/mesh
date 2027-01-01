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

fn mixed_status() -> Value {
    let mut snap = snapshot();
    snap["aggregate"] = json!("running");
    snap["paused"] = json!(false);
    snap["current_operation"] = json!("a".repeat(32));
    snap["repositories"][0]["phase"] = json!("fetching");
    snap["repositories"][0]["state"] = json!("running");
    for (id, state) in [("photos", "paused"), ("drafts", "pending")] {
        snap["repositories"].as_array_mut().unwrap().push(json!({
            "repository_id":id, "phase":"idle", "state":state, "destinations":[],
            "backup":{"label":id,"pending":true,"held":0}
        }));
    }
    snap
}

#[tokio::test]
async fn backup_status_excludes_sync_work_from_the_summary() {
    let peer = Peer::new();
    let process = peer.run(&["backup", "status"]);
    peer.request()
        .await
        .ok(json!({"status":mixed_status()}))
        .await;
    let record = Peer::finish(process, 0).await;
    let data = &record["data"];
    assert_eq!(data["repositories"].as_array().unwrap().len(), 2);
    assert_eq!(data["aggregate"], "paused");
    assert_eq!(data["any_paused"], true);
    assert!(data["current_operation"].is_null());
}

#[tokio::test]
async fn backup_status_summarizes_only_the_selected_source() {
    let peer = Peer::new();
    let process = peer.run_human(&["backup", "status", "drafts"]);
    let mut snap = mixed_status();
    snap["paused"] = json!(true);
    peer.request().await.ok(json!({"status":snap})).await;
    let output = timeout(WAIT, process.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.starts_with("Pending | Sequence "), "{text}");
    assert!(text.contains("drafts"));
    for hidden in ["photos", "notes", "paused", "Operation"] {
        assert!(!text.contains(hidden), "{text}");
    }
}

#[tokio::test]
async fn backup_status_with_only_sync_rows_is_unavailable() {
    let peer = Peer::new();
    let process = peer.run(&["backup", "status"]);
    peer.request().await.ok(json!({"status":snapshot()})).await;
    let record = Peer::finish(process, 0).await;
    assert_eq!(record["data"]["repositories"], json!([]));
    assert_eq!(record["data"]["aggregate"], "unavailable");
    assert_eq!(record["data"]["any_paused"], false);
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

async fn pending_subscription(peer: &Peer, snap: &Value) -> peer::Request {
    let mut req = peer.request().await;
    assert_eq!(req.command(), json!("status"));
    req.ok(json!({"status":snap})).await;
    let sub: ClientFrameV1 = timeout(WAIT, read_frame(&mut req.stream))
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        sub,
        ClientFrameV1::SubscribeConfirmed { after_sequence: 7 }
    ));
    req
}

async fn subscribe(peer: &Peer, snap: &Value) -> peer::Request {
    let mut req = pending_subscription(peer, snap).await;
    write_frame(&mut req.stream, &json!({"subscribed":snap}))
        .await
        .unwrap();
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

#[tokio::test]
async fn watch_waits_for_confirmation_and_discards_gapped_replay() {
    let peer = Peer::new();
    let mut child = peer.run(&["status", "watch"]);
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut snap = snapshot();
    snap["sequence"] = json!(7);
    snap["aggregate"] = json!("synchronized");
    let mut first = pending_subscription(&peer, &snap).await;
    write_frame(&mut first.stream, &event(8)).await.unwrap();
    assert!(
        timeout(Duration::from_millis(100), lines.next_line())
            .await
            .is_err()
    );
    write_frame(&mut first.stream, &event(10)).await.unwrap();
    let stale = data(&mut lines).await;
    assert_eq!(stale["connected"], false);
    assert_eq!(stale["aggregate"], Value::Null);
    assert_eq!(stale["sequence"], Value::Null);
    let mut next = pending_subscription(&peer, &snap).await;
    write_frame(&mut next.stream, &event(8)).await.unwrap();
    let confirmed = event(8)["event"]["status"].clone();
    write_frame(&mut next.stream, &json!({"subscribed":confirmed}))
        .await
        .unwrap();
    let current = data(&mut lines).await;
    assert_eq!(current["sequence"], "8");
    assert_eq!(current["aggregate"], "partial");
    assert_eq!(current["connected"], true);
    finish_watch(child, lines).await;
}

#[tokio::test]
async fn watch_rejects_an_older_peer_without_falling_back() {
    let peer = Peer::new();
    let mut child = peer.run(&["status", "watch"]);
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut snap = snapshot();
    snap["sequence"] = json!(7);
    let mut req = pending_subscription(&peer, &snap).await;
    write_frame(&mut req.stream, &json!({"error":"invalid_request"}))
        .await
        .unwrap();
    assert_eq!(data(&mut lines).await["connected"], false);
    let line = timeout(WAIT, lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let record: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(record["error"]["code"], "confirmation_unsupported");
    assert!(
        record["error"]["next_step"]
            .as_str()
            .unwrap()
            .contains("status show")
    );
    assert_eq!(
        timeout(WAIT, child.wait()).await.unwrap().unwrap().code(),
        Some(4)
    );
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

#[tokio::test]
async fn backup_watch_disconnect_preserves_only_stale_verified_history() {
    let peer = Peer::new();
    let mut child = peer.run(&["status", "watch"]);
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut snap = snapshot();
    snap["sequence"] = json!(7);
    let source = &mut snap["repositories"][0];
    source["backup"] = json!({"label":"Notes","commit":"a".repeat(40),"saved_at":100,"pending":true,"held":1,"excluded":4});
    for (i, label, role) in [(0, "Personal", "primary"), (1, "Archive", "copy")] {
        source["destinations"][i]["label"] = json!(label);
        source["destinations"][i]["role"] = json!(role);
    }
    source["destinations"][1]["reason"] = json!("review destination");
    let stream = subscribe(&peer, &snap).await;
    let live = data(&mut lines).await;
    let row = &live["repositories"][0];
    assert_eq!(row["backup"]["held"], 1);
    assert_eq!(row["destinations"][0]["role"], "copy");
    assert_eq!(row["destinations"][0]["reason"], "review destination");
    assert!(!live.to_string().contains("hidden"));
    drop(stream);
    let stale = data(&mut lines).await;
    let row = &stale["repositories"][0];
    assert_eq!(row["stale"], true);
    assert_eq!(row["backup"]["held"], 1);
    assert_eq!(row["destinations"][1]["stale"], true);
    assert_eq!(
        row["destinations"][1]["last_verified_at"],
        "2019-10-12T09:00:00Z"
    );
    let _next = subscribe(&peer, &snap).await;
    let fresh = data(&mut lines).await;
    assert_eq!(fresh["repositories"][0]["stale"], false);
    finish_watch(child, lines).await;
}

#[tokio::test]
async fn dashboard_commands_require_an_explicit_runtime_even_with_a_legacy_default() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let home = home.path().canonicalize().unwrap();
    let path = home.join(".local/share/mesh/runtime");
    fs::create_dir_all(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    let admin = path.join("admin.credential");
    fs::write(&admin, [1; 32]).unwrap();
    fs::set_permissions(&admin, fs::Permissions::from_mode(0o600)).unwrap();
    let listener = tokio::net::UnixListener::bind(path.join("daemon.sock")).unwrap();
    for args in [
        "repo list",
        "repo show notes",
        "destination list",
        "operation show 0123456789abcdef0123456789abcdef",
        "operation wait 0123456789abcdef0123456789abcdef",
        "sync issues notes",
        "backup issues notes",
        "sync review notes",
        "status watch",
        "tui",
    ] {
        let process = tokio::process::Command::new(env!("CARGO_BIN_EXE_mesh"))
            .env_clear()
            .env("HOME", &home)
            .args(args.split_whitespace())
            .kill_on_drop(true)
            .output();
        tokio::select! {
            biased;
            _ = listener.accept() => panic!("implicit socket access: {args}"),
            result = timeout(WAIT,process) => assert_eq!(result.unwrap().unwrap().status.code(),Some(2),"{args}"),
        }
    }
}

#[tokio::test]
async fn watch_never_switches_to_admin_after_an_observer_disappears() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let peer = Peer::new();
    let path = peer.dir.path().join("observer.credential");
    fs::write(&path, [2; 32]).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let mut child = peer.run(&["status", "watch"]);
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut snap = snapshot();
    snap["sequence"] = json!(7);
    let req = subscribe(&peer, &snap).await;
    assert_eq!(data(&mut lines).await["connected"], true);
    fs::remove_file(&path).unwrap();
    drop(req);
    assert_eq!(data(&mut lines).await["connected"], false);
    assert!(
        timeout(Duration::from_millis(1700), peer.listener.accept())
            .await
            .is_err()
    );
    fs::write(&path, [3; 32]).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let (mut stream, _) = timeout(WAIT, peer.listener.accept())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        read_frame::<_, ClientFrameV1>(&mut stream).await.unwrap(),
        ClientFrameV1::Authenticate {
            version: meshed_protocol::VERSION,
            credential: vec![3; 32].into()
        }
    );
    finish_watch(child, lines).await;
}

#[tokio::test]
async fn explicit_status_queries_use_only_the_observer_when_present() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let peer = Peer::new();
    let path = peer.dir.path().join("observer.credential");
    fs::write(&path, [2; 32]).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::remove_file(peer.dir.path().join("admin.credential")).unwrap();
    for args in ["status show", "repo show notes", "backup status"] {
        let child = peer.run(&args.split_whitespace().collect::<Vec<_>>());
        let mut req = peer.request().await;
        assert_eq!(req.command(), json!("status"));
        req.ok(json!({"status":snapshot()})).await;
        Peer::finish(child, 0).await;
    }
    fs::write(peer.dir.path().join("admin.credential"), [1; 32]).unwrap();
    fs::set_permissions(
        peer.dir.path().join("admin.credential"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    fs::write(&path, [2; 31]).unwrap();
    let child = peer.run(&["backup", "status"]);
    let denied = Peer::finish(child, 4).await;
    assert_eq!(denied["error"]["code"], "unsafe_runtime");
}
