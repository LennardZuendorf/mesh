#![cfg(target_os = "macos")]

use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

const TEST_PARENT: &str = r#"
#include <stdlib.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

int main(int argc, char **argv) {
    const char *name = strrchr(argv[0], '/');
    if (name && strcmp(name, "/curl") == 0) {
        char auth[128];
        char directory[4096];
        int redirect_disabled = 0;
        if (argc < 3 || strcmp(argv[1], "-q") ||
            !getcwd(directory, sizeof(directory)) || !strstr(directory, "/mesh-transfer-") ||
            !fgets(auth, sizeof(auth), stdin) || strcmp(auth, "Authorization: Bearer fixture\n"))
            return 1;
        for (int i = 1; i < argc; ++i) {
            if (strstr(argv[i], "fixture")) return 1;
            if (strcmp(argv[i], "--no-location") == 0) redirect_disabled = 1;
        }
        if (!redirect_disabled) return 1;
        if (strcmp(argv[argc-1], "https://api.github.com/app/installations/12") == 0) {
            printf("HTTP/2 200 OK\r\n\r\n{\"id\":12}");
            return 0;
        }
        if (strcmp(argv[argc-1], "https://api.team-one.ghe.com/app/installations/12/access_tokens") == 0) {
            char body[128];
            FILE *input = fopen("body.json", "r");
            if (!input || !fgets(body, sizeof(body), input) || fclose(input) != 0 ||
                strcmp(body, "{\"permissions\":{\"metadata\":\"read\"}}")) return 1;
            printf("HTTP/2 201 Created\r\n\r\n{\"token\":\"fixture-installation-token\"}");
            return 0;
        }
        return 1;
    }
    if (argc > 2 && strcmp(argv[1], "api") == 0) {
        const char *config = getenv("GH_CONFIG_DIR");
        const char *token = getenv("GH_TOKEN");
        if (!config || !token || !getenv("HOME") || strcmp(config, getenv("HOME")) ||
            strcmp(token, "fixture") || strcmp(argv[argc-1], "/user") ||
            !strstr(config, "mesh-transfer-")) return 1;
        printf("HTTP/2 200 OK\r\n\r\n{\"id\":42}");
        return 0;
    }
    if (argc != 2) {
        const char *protocol = getenv("GIT_ALLOW_PROTOCOL");
        if (argc < 4 || protocol == NULL || strcmp(protocol, "ssh") != 0 ||
            strcmp(argv[argc - 2], "git@fixture.invalid:workspace/repo.git") != 0 ||
            strcmp(argv[argc - 1], "refs/heads/reviewed") != 0) return 1;
        printf("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\trefs/heads/reviewed\n");
        return 0;
    }
    char *args[] = {argv[1], NULL};
    char *env[] = {NULL};
    pid_t pid = fork();
    if (pid < 0) return 1;
    if (pid == 0) { execve(argv[1], args, env); return 1; }
    int status;
    if (waitpid(pid, &status, 0) != pid || !WIFEXITED(status)) return 1;
    return WEXITSTATUS(status);
}
"#;

fn checked(command: &mut Command) -> Output {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{command:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn sign(path: &Path, id: &str, entitlements: Option<&Path>) {
    let mut command = Command::new("/usr/bin/codesign");
    command.args([
        "--force",
        "--sign",
        "-",
        "--timestamp=none",
        "--identifier",
        id,
    ]);
    if let Some(entitlements) = entitlements {
        command.arg("--entitlements").arg(entitlements);
    }
    checked(command.arg(path));
}

fn hash(path: &Path) -> String {
    let info = checked(
        Command::new("/usr/bin/codesign")
            .args(["-d", "--verbose=4"])
            .arg(path),
    );
    String::from_utf8(info.stderr)
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix("CDHash="))
        .unwrap()
        .to_owned()
}

fn run(parent: Option<&Path>, worker: &Path, job: &Value) -> Output {
    let mut command = if let Some(parent) = parent {
        let mut command = Command::new(parent);
        command.arg(worker);
        command
    } else {
        Command::new(worker)
    };
    let mut child = command
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut pipe = child.stdin.take().unwrap();
    // A denied parent can cause the worker to exit before reading the frame.
    let line = format!("{job}\n");
    if let Err(error) = pipe.write_all(line.as_bytes()) {
        assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
    }
    drop(pipe);
    child.wait_with_output().unwrap()
}

#[test]
fn signed_identity_peer_can_probe_but_cannot_fetch_or_use_an_unpinned_executable() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let app = root.join("Mesh.app");
    let outer = app.join("Contents/MacOS");
    let inner = app.join("Contents/Helpers/MeshTransfer.app");
    let resources = inner.join("Contents/Resources");
    let program = inner.join("Contents/MacOS");
    let tools = inner.join("Contents/Helpers/MeshTools");
    for path in [&outer, &resources, &program, &tools] {
        std::fs::create_dir_all(path).unwrap();
    }
    let source = root.join("peer.c");
    std::fs::write(&source, TEST_PARENT).unwrap();
    let identity = outer.join("mesh-identity");
    checked(
        Command::new("/usr/bin/cc")
            .arg(&source)
            .arg("-o")
            .arg(&identity),
    );
    let git = tools.join("git");
    let daemon = outer.join("meshed-daemon");
    std::fs::copy(&identity, &git).unwrap();
    std::fs::copy(&identity, &daemon).unwrap();

    let entitlements = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/macos");
    sign(
        &git,
        "com.meshed.test.probe.git",
        Some(&entitlements.join("inherit.entitlements")),
    );
    for name in ["curl", "gh"] {
        let tool = tools.join(name);
        std::fs::copy(&identity, &tool).unwrap();
        sign(
            &tool,
            &format!("com.meshed.test.probe.{name}"),
            Some(&entitlements.join("inherit.entitlements")),
        );
    }
    sign(&identity, "com.meshed.test.probe.identity", None);
    sign(&daemon, "com.meshed.test.probe.daemon", None);
    let pin = hash(&identity);
    std::fs::write(resources.join("identity-cdhash"), format!("{pin}\n")).unwrap();
    std::fs::write(
        resources.join("daemon-cdhash"),
        format!("{}\n", hash(&daemon)),
    )
    .unwrap();
    let worker = program.join("mesh-transfer");
    std::fs::copy(env!("CARGO_BIN_EXE_mesh-transfer"), &worker).unwrap();
    let id = format!("com.meshed.test.probe.{}", std::process::id());
    std::fs::write(
        inner.join("Contents/Info.plist"),
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>{id}</string>
<key>CFBundleExecutable</key><string>mesh-transfer</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleVersion</key><string>1</string>
</dict></plist>"#
        ),
    )
    .unwrap();
    sign(
        &inner,
        &id,
        Some(&entitlements.join("transfer.entitlements")),
    );
    checked(
        Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(&inner),
    );

    let api = json!({"github_api":{"host":"github.com","token":"fixture","generation":1,"endpoint":"/user","body":null}});
    for peer in [&identity, &daemon] {
        let response = run(Some(peer), &worker, &api);
        assert!(response.status.success(), "{response:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&response.stdout).unwrap(),
            json!({"Ok":{"id":42}})
        );
    }
    assert!(!run(None, &worker, &api).status.success());

    let app_get = json!({"github_app_api":{
        "host":"github.com", "token":"fixture", "generation":2,
        "endpoint":"/app/installations/12", "body":null
    }});
    let mut app_post = json!({"github_app_api":{
        "host":"team-one.ghe.com", "token":"fixture", "generation":2,
        "endpoint":"/app/installations/12/access_tokens",
        "body":r#"{"permissions":{"metadata":"read"}}"#
    }});
    for (job, expected) in [
        (&app_get, json!({"Ok":{"id":12}})),
        (
            &app_post,
            json!({"Ok":{"token":"fixture-installation-token"}}),
        ),
    ] {
        for peer in [&identity, &daemon] {
            let response = run(Some(peer), &worker, job);
            assert!(response.status.success(), "{response:?}");
            assert_eq!(
                serde_json::from_slice::<Value>(&response.stdout).unwrap(),
                expected
            );
        }
        assert!(!run(None, &worker, job).status.success());
    }
    app_post["github_app_api"]["body"] =
        json!(r#"{"permissions":{"contents":"write"},"repository_ids":[12]}"#);
    let denied = run(Some(&identity), &worker, &app_post);
    assert!(!denied.status.success());
    assert!(denied.stdout.is_empty());

    let binding = json!({
        "source_revision": null, "repository_id": 291, "generation": 2,
        "url": "git@fixture.invalid:workspace/repo.git", "target_ref": "refs/heads/reviewed"
    });
    let mut job = json!({
        "binding": binding,
        "operation": "probe",
        "credential": {"ssh": {"key": "ZGlzcG9zYWJsZQ==", "known_hosts": "ZGlzcG9zYWJsZQ=="}}
    });
    let proof = run(Some(&identity), &worker, &job);
    assert!(proof.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&proof.stdout).unwrap(),
        json!({"Ok": {"binding": binding, "tip": "a".repeat(40)}})
    );

    job["operation"] = json!({"fetch": {"expected_tip": "b".repeat(40)}});
    let rejected = run(Some(&identity), &worker, &job);
    assert!(!rejected.status.success());
    assert!(rejected.stdout.is_empty());
    let permitted = run(Some(&daemon), &worker, &job);
    assert!(permitted.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&permitted.stdout).unwrap(),
        json!({"Err": "changed"})
    );

    job["operation"] = json!("probe");
    let unrelated = run(None, &worker, &job);
    assert!(!unrelated.status.success());
    assert!(unrelated.stdout.is_empty());
    sign(&identity, "com.meshed.test.probe.replaced", None);
    assert_ne!(hash(&identity), pin);
    let replaced = run(Some(&identity), &worker, &job);
    assert!(!replaced.status.success());
    assert!(replaced.stdout.is_empty());
}
