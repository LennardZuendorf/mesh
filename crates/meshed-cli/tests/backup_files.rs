mod peer;
use peer::Peer;
use serde_json::json;
const VERSION: &str = "12abcde0123456789abcdef0123456789abcdef0";

#[tokio::test]
async fn selected_history_shows_location_age_and_cursor() {
    let peer = Peer::new();
    let args = [
        "backup",
        "history",
        "notes",
        "--target",
        "archive",
        "--path",
        "dir/*",
        "--version",
        VERSION,
    ];
    let child = peer.run_human(&args);
    let mut request = peer.request().await;
    let cmd = request.command();
    let selection = &cmd["backup"]["files"]["history"]["selection"];
    assert_eq!(selection["path"]["utf8"]["path"], "dir/*");
    assert_eq!(selection["version"], VERSION);
    let version = json!({"commit":VERSION,"tree":"abcd","time":1600000000});
    let reply = json!({"backup":{"files":{"source":"notes","location":"archive","version":version,"age_seconds":180,"result":{"entries":[version],"next":"cursor-2"}}}});
    request.ok(reply.clone()).await;
    let output = child.wait_with_output().await.unwrap();
    let human = String::from_utf8(output.stdout).unwrap();
    assert!(human.contains("archive") && human.contains(VERSION));
    assert!(
        human.contains("ago") && human.contains("--cursor cursor-2"),
        "{human}"
    );
    let child = peer.run(&args);
    peer.request().await.ok(reply.clone()).await;
    assert_eq!(
        Peer::finish(child, 0).await["data"],
        reply["backup"]["files"]
    );
}

#[tokio::test]
async fn restore_preview_shows_changes_and_confirmation_without_terminal_controls() {
    let peer = Peer::new();
    let child = peer.run_human(&["backup", "restore", "notes", "--in-place"]);
    peer.request()
        .await
        .ok(
            json!({"backup":{"files":{"preview_id":"approval","in_place":true,"revision":7,
        "selection":{"source":"notes","target":null},"version":{"commit":VERSION,"time":1600000000},
        "edits":[{"change":"replace","path":{"utf8":{"path":"name\nline"}}}]}}}),
        )
        .await;
    let output = child.wait_with_output().await.unwrap();
    let human = String::from_utf8(output.stdout).unwrap();
    assert!(
        human.contains("replace") && human.contains(r"name\nline"),
        "{human}"
    );
    assert!(
        human.contains("restore-apply --in-place") && human.contains("--revision 7"),
        "{human}"
    );
}

#[tokio::test]
async fn issues_names_held_and_excluded_files_from_the_latest_capture() {
    let peer = Peer::new();
    let child = peer.run_human(&["backup", "issues", "notes", "--cursor", "2-scan-10"]);
    let mut request = peer.request().await;
    assert_eq!(
        request.command()["backup"]["files"]["issues"],
        json!({"source":"notes","cursor":"2-scan-10"})
    );
    request
        .ok(json!({"backup":{"files":{
            "source":"notes","location":"local","version":{"commit":VERSION,"time":1600000000},
            "result":{"held":1,"excluded":2,"entries":[
                {"held":true,"reason":"oversized","path":{"utf8":{"path":"name\nline"}}},
                {"held":false,"reason":"ignored","path":{"utf8":{"path":"private"}}}
            ],"next":"2-scan-20"}
        }}}))
        .await;
    let output = child.wait_with_output().await.unwrap();
    let human = String::from_utf8(output.stdout).unwrap();
    assert!(human.contains(r"Held · oversized · name\nline"), "{human}");
    assert!(human.contains("Excluded · ignored · private"), "{human}");
    assert!(human.contains("--cursor 2-scan-20"), "{human}");
}

#[tokio::test]
async fn restore_cursor_continues_review_without_offering_early_confirmation() {
    let peer = Peer::new();
    let child = peer.run_human(&[
        "backup",
        "restore",
        "notes",
        "--in-place",
        "--cursor",
        "second",
    ]);
    let mut request = peer.request().await;
    let cmd = request.command();
    let page = &cmd["backup"]["files"]["restore_page"];
    assert_eq!(page["selection"]["source"], "notes");
    assert_eq!(page["cursor"], "second");
    request
        .ok(
            json!({"backup":{"files":{"in_place":true,"revision":7,"next":"third",
    "selection":{"source":"notes","target":null},"version":{"commit":VERSION,"time":1600000000},
    "edits":[{"change":"replace","path":{"utf8":{"path":"name"}}}]}}}),
        )
        .await;
    let output = child.wait_with_output().await.unwrap();
    let human = String::from_utf8(output.stdout).unwrap();
    assert!(
        human.contains("--cursor third") && !human.contains("restore-apply"),
        "{human}"
    );
}

#[tokio::test]
async fn daemon_file_writes_require_keys_and_in_place_previews_reject_them() {
    let peer = Peer::new();
    for args in [
        vec!["backup", "restore", "notes", "--to", "/new"],
        vec![
            "backup", "recovery", "export", "notes", "--target", "disk", "--file", "/new",
        ],
        vec![
            "backup",
            "restore",
            "notes",
            "--in-place",
            "--key",
            "preview",
        ],
    ] {
        Peer::finish(peer.run(&args), 2).await;
    }
}

#[tokio::test]
async fn file_writes_keep_the_same_key_and_payload_after_a_lost_reply() {
    for (mut args, data) in [
        (
            vec!["backup", "restore", "notes", "--to", "/new"],
            json!({"source":"notes","location":"local","version":{"commit":VERSION,"time":1600000000},"result":{"restored":1,"directory":"/new"}}),
        ),
        (
            vec![
                "backup", "recovery", "export", "notes", "--target", "disk", "--file", "/new",
            ],
            json!({"record":"/new","location":{"url":"/disk"},"verified":null}),
        ),
    ] {
        let peer = Peer::new();
        args.extend(["--key", "write-1"]);
        let child = peer.run(&args);
        let request = peer.request().await;
        assert_eq!(request.frame.idempotency_key.as_ref().unwrap().0, "write-1");
        let command = request.command();
        drop(request);
        let unknown = Peer::finish(child, 6).await;
        assert_eq!(unknown["error"]["code"], "submission_unknown");
        assert_eq!(unknown["error"]["key"], "write-1");
        let child = peer.run(&args);
        let mut replay = peer.request().await;
        assert_eq!(replay.frame.idempotency_key.as_ref().unwrap().0, "write-1");
        assert_eq!(replay.command(), command);
        replay.ok(json!({"backup":{"files":data}})).await;
        assert_eq!(Peer::finish(child, 0).await["data"], data);
        let dest = args.iter_mut().find(|item| **item == "/new").unwrap();
        *dest = "/different";
        let child = peer.run(&args);
        let mut conflict = peer.request().await;
        assert_eq!(
            conflict.frame.idempotency_key.as_ref().unwrap().0,
            "write-1"
        );
        assert_ne!(conflict.command(), command);
        conflict
            .respond(json!({"Err":"idempotency_conflict"}))
            .await;
        assert_eq!(
            Peer::finish(child, 5).await["error"]["code"],
            "key_conflict"
        );
    }
}
