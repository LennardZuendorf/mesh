mod peer;
use peer::Peer;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;

const ID: &str = "0123456789abcdef0123456789abcdef";
const DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn reply(mut profile: Value, principal: u64) -> Value {
    profile["revision"] = json!(1);
    profile["account"]["github"] =
        json!({"user_id":principal,"owner_id":74,"login":"archive","context":null});
    json!({"backup":{"preview":{"preview_id":ID,"revision":7,"sources":[],"profiles":[profile],"bindings":[],"effects":[],"exposure":[],"included":0,"bytes":0,"excluded":0,"held":0,"history":false,"access":false}}})
}

fn app(path: &str) -> Vec<&str> {
    vec![
        "destination",
        "setup",
        "home",
        "--method",
        "app",
        "--owner",
        "example",
        "--app-id",
        "17",
        "--installation-id",
        "31",
        "--signer-id",
        DIGEST,
        "--create",
        "--save-grant",
        path,
    ]
}

#[test]
fn setup_help_explains_the_three_github_methods_and_advanced_import() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_mesh"))
        .args(["destination", "setup", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    for item in [
        "GitHub",
        "app",
        "container",
        "ssh",
        "--api-method",
        "--save-grant",
        "--grant-file",
    ] {
        assert!(help.contains(item), "{help}");
    }
}

#[tokio::test]
async fn app_setup_verifies_installation_then_exports_an_importable_grant() {
    let p = Peer::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("grant.json");
    let child = p.run(&app(path.to_str().unwrap()));
    let mut req = p.request().await;
    assert!(req.frame.idempotency_key.is_none());
    let profile = req.command()["backup"]["preview"]["profile"].clone();
    assert_eq!(profile["host"], "github.com");
    assert_eq!(profile["owner"], "example");
    let grant = json!({"generation":1,"git":"github_https","create":true,"api":{"app":{"app_id":17,"installation_id":31,"signer_id":DIGEST}}});
    assert_eq!(profile["transport"]["isolated"]["grant"], grant);
    assert!(!path.exists());
    req.ok(reply(profile, 31)).await;
    let result = Peer::finish(child, 0).await;
    assert_eq!(result["kind"], "preview");
    let mut displayed = grant.clone();
    displayed["api"]["app"]["app_id"] = json!("17");
    displayed["api"]["app"]["installation_id"] = json!("31");
    assert_eq!(result["data"]["setup"]["grant"], displayed);
    assert_eq!(result["data"]["setup"]["principal_id"], "31");
    assert_eq!(result["data"]["setup"]["owner_id"], "74");
    assert!(
        result["data"]["setup"]["permissions"]
            .as_str()
            .unwrap()
            .contains("administration")
    );
    assert!(
        result["data"]["setup"]["recovery"]
            .as_str()
            .unwrap()
            .contains("recovery export")
    );
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(&path).unwrap()).unwrap(),
        grant
    );
    let child = p.run(&[
        "destination",
        "preview",
        "home",
        "--owner",
        "example",
        "--grant-file",
        path.to_str().unwrap(),
    ]);
    let mut req = p.request().await;
    assert_eq!(
        req.command()["backup"]["preview"]["profile"]["transport"]["isolated"]["grant"],
        grant
    );
    req.ok(json!({"backup":{"error":"access_denied"}})).await;
    Peer::finish(child, 5).await;
}

#[tokio::test]
async fn private_gh_setup_previews_the_same_account_in_the_selected_cloud_tenant() {
    let peer = Peer::new();
    let account = 9_007_199_254_740_993_u64;
    let input_id = account.to_string();
    let child = peer.run(&[
        "destination",
        "setup",
        "archive",
        "--owner",
        "example",
        "--host",
        "tenant.ghe.com",
        "--method",
        "private-gh",
        "--generation",
        "5",
        "--account-id",
        &input_id,
    ]);
    let mut request = peer.request().await;
    assert!(request.frame.idempotency_key.is_none());
    let profile = request.command()["backup"]["preview"]["profile"].clone();
    assert_eq!(profile["host"], "tenant.ghe.com");
    assert_eq!(profile["owner"], "example");
    assert_eq!(
        profile["transport"]["isolated"]["grant"],
        json!({
            "generation": 5,
            "git": "github_https",
            "api": {"private_gh": {"account_id": account}},
            "create": false
        })
    );
    request.ok(reply(profile, account)).await;
    let result = Peer::finish(child, 0).await;
    assert_eq!(result["kind"], "preview");
    assert_eq!(result["data"]["setup"]["principal_id"], input_id);
    assert_eq!(
        result["data"]["setup"]["grant"]["api"]["private_gh"]["account_id"],
        input_id
    );
}

#[tokio::test]
async fn container_setup_reviews_existing_private_storage_and_recovery() {
    let p = Peer::new();
    let child = p.run_human(&[
        "destination",
        "setup",
        "archive",
        "--owner",
        "example",
        "--method",
        "container",
        "--generation",
        "4",
        "--account-id",
        "39",
        "--session-id",
        DIGEST,
    ]);
    let mut req = p.request().await;
    let profile = req.command()["backup"]["preview"]["profile"].clone();
    let grant = &profile["transport"]["isolated"]["grant"];
    assert_eq!(grant["create"], false);
    assert_eq!(grant["generation"], 4);
    assert_eq!(grant["api"]["container"]["account_id"], 39);
    req.ok(reply(profile, 39)).await;
    let output = child.wait_with_output().await.unwrap();
    assert!(output.status.success());
    let review = String::from_utf8(output.stdout).unwrap();
    for phrase in [
        "github.com/example",
        "archive",
        "39",
        "74",
        "existing private",
        "destination apply",
        "mesh sync recovery export",
        "mesh destination setup",
    ] {
        assert!(review.contains(phrase), "{phrase} missing from {review}");
    }
}

#[tokio::test]
async fn wrong_installation_cannot_create_a_grant() {
    let p = Peer::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("grant.json");
    let child = p.run(&app(path.to_str().unwrap()));
    let mut req = p.request().await;
    let profile = req.command()["backup"]["preview"]["profile"].clone();
    req.ok(reply(profile, 49)).await;
    assert_eq!(Peer::finish(child, 4).await["error"]["code"], "protocol");
    assert!(!path.exists());
}

#[tokio::test]
async fn setup_refuses_mixed_identities_and_malformed_references() {
    for args in [
        vec![
            "--method",
            "app",
            "--app-id",
            "4",
            "--installation-id",
            "31",
            "--signer-id",
            "synthetic-invalid",
        ],
        vec![
            "--method",
            "container",
            "--account-id",
            "39",
            "--session-id",
            DIGEST,
            "--app-id",
            "17",
        ],
        vec![
            "--method",
            "container",
            "--account-id",
            "0",
            "--session-id",
            DIGEST,
        ],
    ] {
        let p = Peer::new();
        let child = p.run(
            &[
                &["destination", "setup", "archive", "--owner", "example"][..],
                args.as_slice(),
            ]
            .concat(),
        );
        let reply = Peer::finish(child, 2).await;
        assert_eq!(reply["error"]["code"], "invalid_input");
        assert!(!reply.to_string().contains("synthetic-invalid"));
    }
}

#[tokio::test]
async fn verified_setup_never_overwrites_a_previous_grant() {
    let p = Peer::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("grant.json");
    std::fs::write(&path, "previous").unwrap();
    let child = p.run(&app(path.to_str().unwrap()));
    let mut req = p.request().await;
    let profile = req.command()["backup"]["preview"]["profile"].clone();
    req.ok(reply(profile, 31)).await;
    assert_eq!(
        Peer::finish(child, 2).await["error"]["code"],
        "invalid_input"
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), "previous");
}

#[tokio::test]
async fn github_ids_stay_exact_in_setup_and_preview_json() {
    let p = Peer::new();
    let id = "9007199254740993";
    for (method, flags, keys) in [
        (
            "app",
            vec![
                "--app-id",
                id,
                "--installation-id",
                id,
                "--signer-id",
                DIGEST,
            ],
            vec!["app_id", "installation_id"],
        ),
        (
            "container",
            vec!["--account-id", id, "--session-id", DIGEST],
            vec!["account_id"],
        ),
    ] {
        let mut args = vec![
            "destination",
            "setup",
            "home",
            "--method",
            method,
            "--owner",
            "example",
        ];
        args.extend(flags);
        let child = p.run(&args);
        let mut req = p.request().await;
        let profile = req.command()["backup"]["preview"]["profile"].clone();
        req.ok(reply(profile, id.parse().unwrap())).await;
        let result = Peer::finish(child, 0).await;
        let data = &result["data"];
        for grant in [
            &data["setup"]["grant"],
            &data["profiles"][0]["transport"]["isolated"]["grant"],
        ] {
            for key in &keys {
                assert_eq!(grant["api"][method][*key], id);
            }
        }
    }
}

#[tokio::test]
async fn ssh_setup_pairs_app_authority_with_distinct_transport_pins() {
    let host = "b".repeat(64);
    for domain in ["github.com", "example.ghe.com"] {
        let p = Peer::new();
        let mut args = vec![
            "destination",
            "setup",
            "home",
            "--owner",
            "example",
            "--host",
            domain,
            "--method",
            "ssh",
            "--api-method",
            "app",
            "--key-id",
            DIGEST,
            "--host-key",
            &host,
        ];
        args.extend([
            "--app-id",
            "17",
            "--installation-id",
            "31",
            "--signer-id",
            DIGEST,
        ]);
        let child = p.run(&args);
        let mut req = p.request().await;
        let profile = req.command()["backup"]["preview"]["profile"].clone();
        assert_eq!(profile["host"], domain);
        let grant = &profile["transport"]["isolated"]["grant"];
        assert_eq!(
            grant["git"],
            json!({"ssh":{"key_id":DIGEST,"host_key":host}})
        );
        assert!(grant["api"]["app"].is_object());
        req.ok(reply(profile, 31)).await;
        let result = Peer::finish(child, 0).await;
        assert_eq!(result["data"]["setup"]["transport"], "ssh");
        assert_eq!(
            result["data"]["setup"]["grant"]["git"]["ssh"]["host_key"],
            host
        );
    }
}

#[tokio::test]
async fn ssh_setup_rejects_missing_authority_malformed_or_misplaced_pins() {
    for flags in [
        vec!["--method", "ssh", "--key-id", DIGEST, "--host-key", DIGEST],
        vec![
            "--method",
            "ssh",
            "--api-method",
            "app",
            "--key-id",
            "synthetic-invalid",
            "--host-key",
            DIGEST,
        ],
        vec!["--method", "ssh", "--api-method", "app", "--key-id", DIGEST],
        vec!["--method", "app", "--key-id", DIGEST, "--host-key", DIGEST],
        vec!["--method", "app", "--api-method", "app"],
    ] {
        let p = Peer::new();
        let mut args = vec![
            "destination",
            "setup",
            "home",
            "--owner",
            "example",
            "--app-id",
            "17",
            "--installation-id",
            "31",
            "--signer-id",
            DIGEST,
        ];
        args.extend(flags);
        let result = Peer::finish(p.run(&args), 2).await;
        assert_eq!(result["error"]["code"], "invalid_input");
        assert!(!result.to_string().contains("synthetic-invalid"));
    }
}

#[tokio::test]
async fn setup_rejects_unreviewed_host_and_cross_host_reply() {
    let p = Peer::new();
    let mut args = vec![
        "destination",
        "setup",
        "home",
        "--owner",
        "example",
        "--method",
        "app",
        "--app-id",
        "17",
        "--installation-id",
        "31",
        "--signer-id",
        DIGEST,
        "--host",
        "tenant.ghe.com.invalid",
    ];
    let result = Peer::finish(p.run(&args), 2).await;
    assert_eq!(result["error"]["code"], "invalid_input");
    *args.last_mut().unwrap() = "example.ghe.com";
    let child = p.run(&args);
    let mut req = p.request().await;
    let mut profile = req.command()["backup"]["preview"]["profile"].clone();
    assert_eq!(profile["host"], "example.ghe.com");
    profile["host"] = json!("github.com");
    req.ok(reply(profile, 31)).await;
    assert_eq!(Peer::finish(child, 4).await["error"]["code"], "protocol");
}

#[tokio::test]
async fn enterprise_import_enforces_host_and_file_limit_without_reclassifying_generic_ssh() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("grant.json");
    let mut grant = json!({"generation":1,"git":{"ssh":{"key_id":DIGEST,"host_key":DIGEST}},"create":false,"api":{"app":{"app_id":17,"installation_id":31,"signer_id":DIGEST}}});
    std::fs::write(&path, grant.to_string()).unwrap();
    let p = Peer::new();
    let base = [
        "destination",
        "preview",
        "home",
        "--owner",
        "example",
        "--grant-file",
        path.to_str().unwrap(),
        "--host",
    ];
    for invalid in [
        vec!["example.ghe.com", "--byte-limit", "104857601"],
        vec!["example.ghe.com.invalid"],
    ] {
        let child = p.run(&[base.as_slice(), invalid.as_slice()].concat());
        assert_eq!(
            Peer::finish(child, 2).await["error"]["code"],
            "invalid_input"
        );
    }
    let child = p.run(&[base.as_slice(), &["example.ghe.com"]].concat());
    let mut req = p.request().await;
    assert_eq!(
        req.command()["backup"]["preview"]["profile"]["host"],
        "example.ghe.com"
    );
    req.ok(json!({"backup":{"error":"access_denied"}})).await;
    Peer::finish(child, 5).await;
    grant["api"] = Value::Null;
    std::fs::write(&path, grant.to_string()).unwrap();
    let child = p.run(
        &[
            base.as_slice(),
            &[
                "example.ghe.com",
                "--account",
                "example",
                "--byte-limit",
                "104857601",
            ],
        ]
        .concat(),
    );
    let mut req = p.request().await;
    assert_eq!(
        req.command()["backup"]["preview"]["profile"]["account"]["generic"]["name"],
        "example"
    );
    req.ok(json!({"backup":{"error":"access_denied"}})).await;
    Peer::finish(child, 5).await;
}

#[tokio::test]
async fn isolated_setup_errors_guide_session_and_pin_checks() {
    let p = Peer::new();
    for (error, hint) in [
        ("sign_in_required", "app.pem"),
        ("identity_mismatch", "host pin"),
        ("conflict", "--generation"),
    ] {
        let child = p.run(&[
            "destination",
            "setup",
            "home",
            "--owner",
            "example",
            "--method",
            "ssh",
            "--api-method",
            "app",
            "--app-id",
            "17",
            "--installation-id",
            "31",
            "--signer-id",
            DIGEST,
            "--key-id",
            DIGEST,
            "--host-key",
            DIGEST,
        ]);
        let mut req = p.request().await;
        req.ok(json!({"backup":{"error":error}})).await;
        let result = Peer::finish(child, 5).await;
        assert!(
            result["error"]["next_step"]
                .as_str()
                .unwrap()
                .contains(hint),
            "{result}"
        );
    }
}

#[tokio::test]
async fn explicit_legacy_context_reaches_daemon_but_isolated_import_requires_managed_host() {
    let p = Peer::new();
    let base = [
        "destination",
        "preview",
        "home",
        "--owner",
        "alex",
        "--host",
        "example.test",
    ];
    let file = tempfile::NamedTempFile::new().unwrap();
    let grant = json!({"generation":1,"git":"github_https","create":false,"api":{"app":{"app_id":17,"installation_id":31,"signer_id":DIGEST}}});
    std::fs::write(file.path(), grant.to_string()).unwrap();
    let invalid = p.run(
        &[
            base.as_slice(),
            &["--grant-file", file.path().to_str().unwrap()],
        ]
        .concat(),
    );
    assert_eq!(
        Peer::finish(invalid, 2).await["error"]["code"],
        "invalid_input"
    );
    let child = p.run(&[base.as_slice(), &["--context", "/fixture/gh"]].concat());
    let mut req = p.request().await;
    let cmd = req.command();
    let profile = &cmd["backup"]["preview"]["profile"];
    assert_eq!(profile["host"], "example.test");
    assert_eq!(profile["account"]["github"]["context"], "/fixture/gh");
    assert_eq!(profile["transport"], "github_cli");
    req.ok(json!({"backup":{"error":"access_denied"}})).await;
    Peer::finish(child, 5).await;
}

#[tokio::test]
async fn legacy_enterprise_limits_are_preserved_by_preview() {
    let p = Peer::new();
    for legacy in [
        ["--context", "/fixture/gh"],
        ["--ssh-agent", "/fixture/agent.sock"],
    ] {
        let child = p.run(&[
            "destination",
            "preview",
            "work",
            "--owner",
            "team",
            "--host",
            "team-one.ghe.com",
            "--byte-limit",
            "104857601",
            legacy[0],
            legacy[1],
        ]);
        let mut req = p.request().await;
        assert_eq!(
            req.command()["backup"]["preview"]["profile"]["byte_limit"],
            104857601
        );
        req.ok(json!({"backup":{"error":"access_denied"}})).await;
        Peer::finish(child, 5).await;
    }
}

#[tokio::test]
async fn enterprise_rejects_container_before_starting_login_or_requesting_preview() {
    let p = Peer::new();
    let child = p.run(&[
        "destination",
        "setup",
        "work",
        "--owner",
        "example",
        "--host",
        "example.ghe.com",
        "--method",
        "container",
        "--account-id",
        "39",
        "--session-id",
        DIGEST,
    ]);
    assert_eq!(
        Peer::finish(child, 2).await["error"]["code"],
        "invalid_input"
    );
    let file = tempfile::NamedTempFile::new().unwrap();
    let grant = json!({"generation":1,"git":"github_https","create":false,"api":{"container":{"account_id":39,"session_id":DIGEST}}});
    std::fs::write(file.path(), grant.to_string()).unwrap();
    let child = p.run(&[
        "destination",
        "preview",
        "work",
        "--owner",
        "example",
        "--host",
        "example.ghe.com",
        "--grant-file",
        file.path().to_str().unwrap(),
    ]);
    assert_eq!(
        Peer::finish(child, 2).await["error"]["code"],
        "invalid_input"
    );
}
