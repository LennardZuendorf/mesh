mod peer;
use peer::Peer;
use serde_json::json;
const ID: &str = "0123456789abcdef0123456789abcdef";
const ENABLE: &[&str] = &[
    "backup",
    "enable",
    "--preview",
    ID,
    "--revision",
    "7",
    "--key",
    "review-1",
    "--access",
];

async fn success(req: &mut peer::Request) {
    req.ok(json!({"operation":{"operation_id":ID,"state":"succeeded","result":{"accepted":true,"revision":9,"sources":["notes"]}}})).await;
}

#[tokio::test]
async fn preview_then_enable() {
    let p = Peer::new();
    let process = p.run(&[
        "backup",
        "preview",
        "/fixture/Notes",
        "--primary",
        "home",
        "--copy",
        "disk=/fixture/archive",
        "--reviewed-access",
        "--exclude",
        "build",
    ]);
    let mut request = p.request().await;
    assert!(request.frame.idempotency_key.is_none());
    let command = request.command();
    let add = &command["backup"]["preview"]["synchronize"];
    assert_eq!(add["path"], "/fixture/Notes");
    assert_eq!(add["label"], "Notes");
    assert_eq!(add["destinations"][0]["role"], "primary");
    assert_eq!(
        add["destinations"][1]["location"]["url"],
        "/fixture/archive"
    );
    assert_eq!(add["destinations"][1]["reviewed"], true);
    assert_eq!(add["exclusions"][0]["utf8"]["path"], "build");
    request.ok(json!({"backup":{"preview":{"preview_id":ID,"revision":7,"sources":[],"profiles":[],"bindings":[],"effects":["Create private repository"],"exposure":[],"included":3,"bytes":42,"excluded":1,"held":0,"history":false,"access":true}}})).await;
    let record = Peer::finish(process, 0).await;
    assert_eq!(record["kind"], "preview");
    assert_eq!(record["data"]["revision"], "7");
    let child = p.run(ENABLE);
    let mut req = p.request().await;
    assert_eq!(req.frame.idempotency_key.as_ref().unwrap().0, "review-1");
    assert_eq!(
        req.command(),
        json!({"backup":{"confirm":{"category":"folder","preview_id":ID,"expected_revision":7,"access":true,"history":false}}})
    );
    success(&mut req).await;
    let record = Peer::finish(child, 0).await;
    assert_eq!(record["kind"], "operation");
    assert_eq!(record["data"]["operation_id"], ID);
    assert_eq!(record["data"]["revision"], "9");
}

#[tokio::test]
async fn no_implicit_sync() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap();
    std::fs::create_dir(path.join(".git")).unwrap();
    let p = Peer::new();
    let process = p.run(&[
        "backup",
        "preview",
        path.to_str().unwrap(),
        "--primary",
        "home",
    ]);
    let mut request = p.request().await;
    assert_eq!(
        request.command()["backup"]["preview"]["synchronize"]["path"],
        path.to_str().unwrap()
    );
    request.ok(json!({"backup":{"error":"conflict"}})).await;
    assert_eq!(Peer::finish(process, 5).await["error"]["code"], "conflict");
    assert!(path.join(".git").is_dir());
}

#[tokio::test]
async fn refuses_unacknowledged_history() {
    let p = Peer::new();
    let process = p.run(ENABLE);
    let mut request = p.request().await;
    assert_eq!(request.command()["backup"]["confirm"]["history"], false);
    request
        .ok(json!({"backup":{"error":"access_denied"}}))
        .await;
    assert_eq!(
        Peer::finish(process, 5).await["error"]["code"],
        "access_denied"
    );
}

#[tokio::test]
async fn receipt_after_timeout() {
    let p = Peer::new();
    let mut args = ENABLE.to_vec();
    args.extend(["--timeout", "1"]);
    let child = p.run(&args);
    let request = p.request().await;
    let unknown = Peer::finish(child, 6).await;
    assert_eq!(unknown["error"]["key"], "review-1");
    let child = p.run(&args);
    let mut replay = p.request().await;
    assert_eq!(request.frame.idempotency_key, replay.frame.idempotency_key);
    assert_eq!(request.command(), replay.command());
    success(&mut replay).await;
    assert_eq!(Peer::finish(child, 0).await["data"]["operation_id"], ID);
}

#[tokio::test]
async fn destination_discovery_has_no_credentials() {
    let p = Peer::new();
    let child = p.run(&[
        "destination",
        "preview",
        "home",
        "--owner",
        "alex",
        "--context",
        "/accounts/home",
    ]);
    let mut request = p.request().await;
    let req = request.command();
    let profile = &req["backup"]["preview"]["profile"];
    assert_eq!(profile["host"], "github.com");
    assert_eq!(profile["transport"], "github_cli");
    assert_eq!(profile["account"]["github"]["user_id"], 0);
    assert_eq!(profile["account"]["github"]["context"], "/accounts/home");
    request
        .ok(json!({"backup":{"error":"sign_in_required"}}))
        .await;
    assert_eq!(
        Peer::finish(child, 5).await["error"]["code"],
        "sign_in_required"
    );
}

#[tokio::test]
async fn backup_changes_always_start_with_a_preview() {
    let peer = Peer::new();
    for verb in ["pause", "resume", "detach", "rebind"] {
        let mut args = vec!["backup", verb, "notes"];
        if verb == "rebind" {
            args.extend(["--primary", "archive", "--copy", "home"]);
        }
        let child = peer.run(&args);
        let mut req = peer.request().await;
        assert!(req.frame.idempotency_key.is_none());
        assert_eq!(
            req.command()["backup"]["preview"][verb]["source_id"],
            "notes"
        );
        req.ok(json!({"backup":{"error":"stale"}})).await;
        assert_eq!(Peer::finish(child, 5).await["error"]["code"], "stale");
    }
}

#[tokio::test]
async fn details_pin_revision_and_offset() {
    let p = Peer::new();
    let child = p.run(&[
        "backup",
        "details",
        "--preview",
        ID,
        "--revision",
        "7",
        "--offset",
        "100",
    ]);
    let mut request = p.request().await;
    assert_eq!(
        request.command()["backup"]["details"]["cursor"],
        json!({"revision":7,"offset":100})
    );
    request.ok(json!({"backup":{"details":{"entries":[{"source_id":"notes-a","path":{"utf8":{"path":"name\nline"}},"reason":"oversized"}],"next":{"revision":7,"offset":101}}}})).await;
    let page = Peer::finish(child, 0).await;
    assert_eq!(page["data"]["entries"][0]["source_id"], "notes-a");
    assert_eq!(page["data"]["next"]["revision"], "7");
    assert_eq!(
        page["data"]["entries"][0]["path"]["utf8"]["path"],
        "name\nline"
    );
}

#[tokio::test]
async fn details_distinguish_identical_names_and_paths() {
    let p = Peer::new();
    let child = p.run_human(&["backup", "details", "--preview", ID]);
    let mut request = p.request().await;
    let entries = ["notes-a", "notes-b"].map(|id| {
        json!({
            "source_id":id, "path":{"utf8":{"path":"draft"}}, "reason":"retained history of Notes"
        })
    });
    request
        .ok(json!({"backup":{"details":{"entries":entries,"next":null}}}))
        .await;
    let output = child.wait_with_output().await.unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    for id in ["notes-a", "notes-b"] {
        assert!(
            text.contains(&format!("{id} · retained history of Notes · draft")),
            "{text}"
        );
    }
}

#[tokio::test]
async fn local_profile_defaults_to_the_current_account() {
    let peer = Peer::new();
    let child = peer.run(&["destination", "preview", "disk", "--local"]);
    let mut req = peer.request().await;
    let value = req.command();
    let profile = &value["backup"]["preview"]["profile"];
    assert_eq!(profile["host"], "localhost");
    assert_eq!(profile["transport"], "local");
    assert_eq!(profile["owner"], profile["account"]["generic"]["name"]);
    assert!(!profile["owner"].as_str().unwrap().is_empty());
    req.ok(json!({"backup":{"error":"stale"}})).await;
    Peer::finish(child, 5).await;
}

#[tokio::test]
async fn preview_preserves_explicit_ssh_login_port_and_reviewed_location() {
    let peer = Peer::new();
    let child = peer.run(&[
        "backup",
        "preview",
        "/fixture/Notes",
        "--primary",
        "archive=ssh://backup@archive.example:2222/srv/repos/notes.git",
        "--copy",
        "mirror=backup@mirror.example:notes.git",
        "--copy",
        "offsite=backup@storage.example:/srv/notes.git",
        "--reviewed-access",
    ]);
    let mut request = peer.request().await;
    let command = request.command();
    let destinations = &command["backup"]["preview"]["synchronize"]["destinations"];
    assert_eq!(
        destinations[0]["location"]["url"],
        "ssh://backup@archive.example:2222/srv/repos/notes.git"
    );
    assert_eq!(
        destinations[1]["location"]["url"],
        "backup@mirror.example:notes.git"
    );
    assert_eq!(
        destinations[2]["location"]["url"],
        "backup@storage.example:/srv/notes.git"
    );
    assert_eq!(destinations[0]["reviewed"], true);
    request.ok(json!({"backup":{"error":"stale"}})).await;
    Peer::finish(child, 5).await;
}

#[tokio::test]
async fn scripts_must_supply_a_review_and_cannot_embed_credentials() {
    let peer = Peer::new();
    for args in [
        vec!["backup", "enable", "--preview", ID, "--revision", "7"],
        vec!["destination", "apply", "--revision", "7", "--key", "key"],
        vec![
            "backup",
            "preview",
            "/fixture",
            "--primary",
            "home=https://user:private@example.test/a/b",
        ],
        vec![
            "backup",
            "preview",
            "/fixture",
            "--primary",
            "home=ssh://backup:private@example.test/notes.git",
        ],
        vec![
            "backup",
            "preview",
            "/fixture",
            "--primary",
            "home",
            "--exclude",
            "../outside",
        ],
        vec!["backup", "details", "--preview", ID, "--offset", "100"],
    ] {
        let record = Peer::finish(peer.run(&args), 2).await;
        assert!(!record.to_string().contains("private@example"));
    }
}

#[tokio::test]
async fn destination_selects_generic_https_and_rejects_an_excessive_github_limit() {
    let peer = Peer::new();
    let basic = ["destination", "preview", "home", "--owner", "team"];
    let rejected = peer.run(
        &[
            &basic[..],
            &["--host", "GitHub.COM", "--byte-limit", "104857601"],
        ]
        .concat(),
    );
    assert_eq!(
        Peer::finish(rejected, 2).await["error"]["code"],
        "invalid_input"
    );
    for flags in [
        &["--host", "GitHub.COM:443", "--account", "alex"][..],
        &["--host", "example.test:8443"],
        &["--host", "example.test:0", "--account", "alex"],
    ] {
        let child = peer.run(&[&basic[..], flags].concat());
        assert_eq!(
            Peer::finish(child, 2).await["error"]["code"],
            "invalid_input"
        );
    }
    let child = peer.run(
        &[
            &basic[..],
            &["--host", "example.test:8443", "--account", "alex"],
        ]
        .concat(),
    );
    let mut request = peer.request().await;
    let req = request.command();
    let profile = &req["backup"]["preview"]["profile"];
    assert_eq!(profile["transport"], "https");
    assert_eq!(profile["host"], "example.test:8443");
    assert_eq!(profile["account"], json!({"generic":{"name":"alex"}}));
    request
        .ok(json!({"backup":{"error":"access_denied"}}))
        .await;
    assert_eq!(
        Peer::finish(child, 5).await["error"]["code"],
        "access_denied"
    );
}

#[tokio::test]
async fn exclusion_changes_preview_the_entire_list_and_require_confirmation() {
    let peer = Peer::new();
    for (flags, paths) in [
        (
            vec!["--exclude", "build", "--exclude", "tools/repo"],
            json!([{"utf8":{"path":"build"}},{"utf8":{"path":"tools/repo"}}]),
        ),
        (vec!["--clear"], json!([])),
    ] {
        let mut args = vec!["backup", "exclusions", "notes"];
        args.extend(flags);
        let child = peer.run_human(&args);
        let mut req = peer.request().await;
        assert!(req.frame.idempotency_key.is_none());
        assert_eq!(
            req.command(),
            json!({"backup":{"preview":{"exclusions":{"source_id":"notes","exclusions":paths}}}})
        );
        req.ok(json!({"backup":{"preview":{"preview_id":ID,"revision":7,
            "sources":[{"source_id":"notes","label":"Notes","path":"/fixture/Notes","mode":"sync","exclusions":paths,"paused":false}],
            "profiles":[],"bindings":[],"effects":["Allow 1 previously protected file."],"exposure":[],"included":3,"bytes":42,"excluded":0,"held":0,"history":false,"access":true}}})).await;
        let output = child.wait_with_output().await.unwrap();
        assert!(output.status.success());
        let human = String::from_utf8(output.stdout).unwrap();
        assert!(
            human.contains("history")
                && human.contains(&format!("mesh backup enable --preview {ID} --revision 7")),
            "{human}"
        );
        assert!(
            human.contains(&format!(
                "mesh sync details --preview {ID} --runtime \"$RUNTIME\""
            )),
            "{human}"
        );
        assert!(human.contains("--access"), "{human}");
        if paths == json!([]) {
            assert!(human.contains("Clear all"), "{human}");
        } else {
            assert!(
                human.contains("Replace all") && human.contains("tools/repo"),
                "{human}"
            );
        }
    }
}

#[tokio::test]
async fn exclusions_require_explicit_replacement_or_clear() {
    let peer = Peer::new();
    for flags in [
        vec![],
        vec!["--clear", "--exclude", "build"],
        vec!["--exclude", "../outside"],
        vec!["--exclude", "/outside"],
    ] {
        let mut args = vec!["backup", "exclusions", "notes"];
        args.extend(flags);
        Peer::finish(peer.run(&args), 2).await;
    }
}

#[tokio::test]
async fn destination_apply_requires_a_destination_preview() {
    let peer = Peer::new();
    let child = peer.run(&[
        "destination",
        "apply",
        "--preview",
        ID,
        "--revision",
        "7",
        "--key",
        "configure",
    ]);
    let mut request = peer.request().await;
    assert_eq!(
        request.command()["backup"]["confirm"]["category"],
        "destination"
    );
    success(&mut request).await;
    Peer::finish(child, 0).await;
}
