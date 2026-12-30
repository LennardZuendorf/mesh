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
fn setup_help_explains_the_two_github_methods_and_advanced_import() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_mesh"))
        .args(["destination", "setup", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    for item in ["GitHub", "app", "container", "--save-grant", "--grant-file"] {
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
