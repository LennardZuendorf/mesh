mod peer;
use peer::Peer;
use serde_json::json;

#[tokio::test]
async fn pending_lists_then_reads_a_specific_saved_version() {
    let version = "a".repeat(64);
    let p = Peer::new();
    for args in [vec![], vec!["--cursor", version.as_str()]] {
        let child = p.run(&[&["sync", "pending", "notes"][..], &args].concat());
        let mut req = p.request().await;
        let pending = req.command()["backup"]["sync"]["pending"].clone();
        assert_eq!(pending["source_id"], "notes");
        assert!(pending["path"].is_null());
        assert_eq!(pending["cursor"].as_str(), args.get(1).copied());
        assert!(req.frame.idempotency_key.is_none());
        req.ok(json!({"backup":{"sync":{"saves":[{"version":version}],"next":null}}}))
            .await;
        assert_eq!(
            Peer::finish(child, 0).await["data"]["saves"][0]["version"],
            version
        );
    }
    let child = p.run(&[
        "sync",
        "pending",
        "notes",
        "--version",
        &version,
        "--path",
        "draft",
        "--byte-offset",
        "65536",
    ]);
    let mut req = p.request().await;
    let pending = req.command()["backup"]["sync"]["pending"].clone();
    assert_eq!(pending["version"], version);
    assert_eq!(pending["path"]["utf8"]["path"], "draft");
    assert_eq!(pending["byte_offset"], 65536);
    req.ok(json!({"backup":{"sync":{"contents":[42],"length":65537,"version":version}}}))
        .await;
    assert_eq!(
        Peer::finish(child, 0).await["data"]["contents"],
        json!([42])
    );
}
