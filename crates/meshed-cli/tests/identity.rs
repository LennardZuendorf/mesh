use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    time::Duration,
};

const LARGE: u64 = 9_007_199_254_740_993;
const KEY_FILE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HOSTS_FILE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const FINGERPRINT: &str = "SHA256:fixture-public-key";
const PREVIEW: &str = "fixture-preview-reference";

struct Cli {
    dir: tempfile::TempDir,
    runtime: PathBuf,
    daemon: Child,
}

impl Drop for Cli {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

// Run in a separate executable so the CLI verifies an actual socket peer PID.
#[test]
fn identity_fixture_daemon() {
    let Some(runtime) = std::env::var_os("MESH_IDENTITY_FIXTURE_RUNTIME") else {
        return;
    };
    let listener = UnixListener::bind(PathBuf::from(runtime).join("daemon.sock")).unwrap();
    let bytes = serde_json::to_vec(&json!({"authenticated":{"client_id":"fixture"}})).unwrap();
    for stream in listener.incoming() {
        let mut stream = stream.unwrap();
        let mut header = [0; 4];
        if stream.read_exact(&mut header).is_err() {
            continue;
        }
        let mut request = vec![0; u32::from_be_bytes(header) as usize];
        stream.read_exact(&mut request).unwrap();
        stream
            .write_all(&(bytes.len() as u32).to_be_bytes())
            .unwrap();
        stream.write_all(&bytes).unwrap();
    }
}

impl Cli {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::copy(env!("CARGO_BIN_EXE_mesh"), dir.path().join("mesh")).unwrap();
        let runtime = dir.path().canonicalize().unwrap().join("runtime");
        fs::create_dir(&runtime).unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
        let credential = runtime.join("admin.credential");
        fs::write(&credential, [1; 32]).unwrap();
        fs::set_permissions(&credential, fs::Permissions::from_mode(0o600)).unwrap();
        let daemon = dir.path().join("meshed-daemon");
        fs::copy(std::env::current_exe().unwrap(), &daemon).unwrap();
        let daemon = Command::new(daemon)
            .args(["--exact", "identity_fixture_daemon"])
            .env("MESH_IDENTITY_FIXTURE_RUNTIME", &runtime)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let fixture = Self {
            dir,
            runtime,
            daemon,
        };
        for _ in 0..200 {
            if fixture.runtime.join("daemon.sock").exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(fixture.runtime.join("daemon.sock").exists());
        let dir = &fixture.dir;
        let helper = dir.path().join("mesh-identity");
        fs::write(
            &helper,
            r#"#!/bin/sh
root=${0%/*}
/bin/cat > "$root/request.json"
printf "%s\n" private-fixture-marker >&2
case "$1" in
    ssh-prepare|ssh-public|ssh-verify|private-gh-login) /bin/cat "$root/reply.json" ;;
    *) exit 2 ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(helper, fs::Permissions::from_mode(0o700)).unwrap();
        fixture
    }

    fn set(&self, name: &str, value: &Value) {
        fs::write(
            self.dir.path().join(name),
            serde_json::to_vec(value).unwrap(),
        )
        .unwrap();
    }

    fn request(&self) -> Value {
        serde_json::from_slice(&fs::read(self.dir.path().join("request.json")).unwrap()).unwrap()
    }

    fn ssh(&self, command: &str, args: &[&str]) -> Output {
        let output = Command::new(self.dir.path().join("mesh"))
            .args(["identity", "ssh", command, "--state"])
            .arg(self.dir.path())
            .arg("--runtime")
            .arg(&self.runtime)
            .arg("--file")
            .arg(self.dir.path().join("input.json"))
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }
}

fn setup(key_id: &str, host_key: &str) -> Value {
    json!({
        "profile": {
            "profile_id": LARGE.to_string(), "revision": LARGE,
            "account": {"github": {"user_id": LARGE + 1, "owner_id": LARGE + 2, "login": "fixture"}},
            "transport": {"isolated": {"grant": {
                "api": {"app": {"app_id": LARGE + 3, "installation_id": LARGE + 4}},
                "git": {"ssh": {"key_id": key_id, "host_key": host_key}}
            }}}
        },
        "repository_id": LARGE + 5,
        "location": {"url": "git@fixture.invalid:workspace/repo.git"}
    })
}

fn registration(setup: &Value) -> Value {
    json!({
        "ok": {
            "stage": "register_key",
            "identity": {
                "setup": setup,
                "fingerprint": FINGERPRINT,
                "public_key": "ssh-ed25519 disposable-public-fixture"
            }
        }
    })
}

#[test]
fn human_ssh_prepare_and_public_explain_the_two_destination_setup_pins() {
    let cli = Cli::new();
    let setup = setup(KEY_FILE, HOSTS_FILE);
    cli.set("input.json", &setup);
    cli.set("reply.json", &registration(&setup));
    for (command, args) in [
        (
            "prepare",
            ["--confirm", PREVIEW, "--key", "one", "--revision", "3"].as_slice(),
        ),
        ("public", [].as_slice()),
    ] {
        let output = cli.ssh(command, args);
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains(&format!("Public key fingerprint {FINGERPRINT}")));
        assert!(text.contains(&format!("--key-id) {KEY_FILE}")));
        assert!(text.contains(&format!("--host-key) {HOSTS_FILE}")));
        assert!(!text.contains("private-fixture-marker"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("private-fixture-marker"));
    }
}

fn assert_decimal_ids(setup: &Value) {
    let profile = &setup["profile"];
    let account = &profile["account"]["github"];
    let app = &profile["transport"]["isolated"]["grant"]["api"]["app"];
    for (field, expected) in [
        (&profile["revision"], LARGE),
        (&account["user_id"], LARGE + 1),
        (&account["owner_id"], LARGE + 2),
        (&app["app_id"], LARGE + 3),
        (&app["installation_id"], LARGE + 4),
        (&setup["repository_id"], LARGE + 5),
    ] {
        assert_eq!(field, &Value::String(expected.to_string()));
    }
}

#[test]
fn ssh_preview_and_public_preserve_large_ids_when_used_as_the_next_input() {
    let cli = Cli::new();
    let draft = setup(&"0".repeat(64), &"0".repeat(64));
    let saved = setup(KEY_FILE, HOSTS_FILE);
    cli.set("input.json", &draft);
    cli.set(
        "reply.json",
        &json!({"ok": {"stage": "preview", "preview": PREVIEW, "setup": draft}}),
    );
    let preview: Value = serde_json::from_slice(&cli.ssh("prepare", &["--json"]).stdout).unwrap();
    assert_eq!(preview["schema"], "meshed.cli.v1");
    assert_eq!(cli.request()["setup"], draft);
    let preview_setup = &preview["data"]["setup"];
    assert_decimal_ids(preview_setup);

    cli.set("input.json", preview_setup);
    cli.set("reply.json", &registration(&saved));
    let prepared: Value = serde_json::from_slice(
        &cli.ssh(
            "prepare",
            &[
                "--confirm",
                PREVIEW,
                "--key",
                "one",
                "--revision",
                "3",
                "--json",
            ],
        )
        .stdout,
    )
    .unwrap();
    assert_eq!(cli.request()["setup"], draft);
    assert_eq!(cli.request()["approval"], PREVIEW);
    assert_eq!(cli.request()["key"], "one");
    assert_eq!(cli.request()["revision"], 3);
    let prepared_setup = &prepared["data"]["identity"]["setup"];
    assert_decimal_ids(prepared_setup);

    cli.set("input.json", prepared_setup);
    let output: Value = serde_json::from_slice(&cli.ssh("public", &["--json"]).stdout).unwrap();
    assert_eq!(cli.request()["setup"], saved);
    let public_setup = &output["data"]["identity"]["setup"];
    assert_decimal_ids(public_setup);
    cli.set("input.json", public_setup);
    cli.ssh("public", &["--json"]);
    assert_eq!(cli.request()["setup"], saved);
}

#[test]
fn private_gh_failures_guide_the_user_to_the_reviewed_git_hub_identity() {
    let cli = Cli::new();
    cli.set("input.json", &json!({}));
    for (error, code, detail) in [
        ("stale", "preview_stale", "fresh preview"),
        ("sign_in_required", "sign_in_required", "login Keychain"),
        (
            "identity_mismatch",
            "identity_mismatch",
            "account ID and owner ID",
        ),
        ("invalid", "invalid_input", "credential generation"),
        ("unsupported", "unsupported", "signed macOS Mesh package"),
    ] {
        cli.set("reply.json", &json!({"error": error}));
        for json_mode in [false, true] {
            let mut command = Command::new(cli.dir.path().join("mesh"));
            command
                .args(["identity", "gh", "login", "--state"])
                .arg(cli.dir.path())
                .arg("--runtime")
                .arg(&cli.runtime)
                .arg("--file")
                .arg(cli.dir.path().join("input.json"))
                .stdin(Stdio::null());
            if json_mode {
                command.arg("--json");
            }
            let output = command.output().unwrap();
            assert_eq!(output.status.code(), Some(6));
            let text = if json_mode {
                let record: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(record["schema"], "meshed.cli.v1");
                assert_eq!(record["error"]["code"], code);
                String::from_utf8_lossy(&output.stdout).into_owned()
            } else {
                String::from_utf8_lossy(&output.stderr).into_owned()
            };
            assert!(text.contains(detail), "{text}");
            assert!(!text.contains("SSH"), "{text}");
            assert!(!text.contains("private-fixture-marker"), "{text}");
        }
    }
}

#[test]
fn standalone_verification_refuses_missing_owner_before_starting_helper() {
    let mut cli = Cli::new();
    cli.daemon.kill().unwrap();
    cli.daemon.wait().unwrap();
    cli.set("input.json", &setup(KEY_FILE, HOSTS_FILE));
    let output = Command::new(cli.dir.path().join("mesh"))
        .args(["identity", "ssh", "verify", "--state"])
        .arg(cli.dir.path())
        .arg("--runtime")
        .arg(&cli.runtime)
        .arg("--file")
        .arg(cli.dir.path().join("input.json"))
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(6));
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["error"]["code"], "owner_required");
    assert!(!cli.dir.path().join("request.json").exists());
}
