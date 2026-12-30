use std::{
    fs::{self, File},
    os::{fd::FromRawFd, unix::fs::PermissionsExt},
    ptr::null_mut,
    time::Duration,
};
use tokio::process::Command;

#[tokio::test]
async fn setup_forwards_termination_and_waits_for_login_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let (mut command, _master) = setup_command(
        &dir,
        dir.path(),
        r#"#!/bin/sh
trap 'sleep 0.2; echo done > "${0%/*}/cleaned"; exit 1' TERM
kill -TERM "$PPID"
sleep 2
"#,
    );
    let status = tokio::time::timeout(Duration::from_secs(6), command.status())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.code(), Some(143));
    assert_eq!(
        fs::read_to_string(dir.path().join("cleaned")).unwrap(),
        "done\n"
    );
}

fn setup_command(
    dir: &tempfile::TempDir,
    runtime: &std::path::Path,
    script: &str,
) -> (Command, File) {
    let cli = dir.path().join("mesh");
    fs::copy(env!("CARGO_BIN_EXE_mesh"), &cli).unwrap();
    let helper = dir.path().join("mesh-identity");
    fs::write(&helper, script).unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();

    // Only the terminal check needs a tty. No interactive input is read.
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: openpty initializes both descriptors on success. Each is
    // transferred to exactly one File, and the master stays open until exit.
    let (master, tty) = unsafe {
        assert_eq!(
            libc::openpty(&mut master, &mut slave, null_mut(), null_mut(), null_mut()),
            0
        );
        (File::from_raw_fd(master), File::from_raw_fd(slave))
    };
    let mut command = Command::new(cli);
    command
        .args([
            "destination",
            "setup",
            "archive",
            "--owner",
            "example",
            "--method",
            "container",
            "--image",
            &format!("mesh/cli@sha256:{}", "a".repeat(64)),
            "--runtime",
        ])
        .arg(runtime)
        .stdin(tty.try_clone().unwrap())
        .stderr(tty)
        .kill_on_drop(true);
    (command, master)
}

// This fixture runs a copied CLI with a private helper and only needs the mock socket.
#[allow(dead_code)]
mod handoff {
    include!("peer/mod.rs");

    #[tokio::test]
    async fn login_stays_owned_until_the_verified_preview_is_delivered() {
        for (exit, failed_ack) in [(143, false), (5, false), (0, false), (5, true)] {
            let peer = Peer::new();
            let dir = tempfile::tempdir().unwrap();
            if failed_ack {
                fs::write(dir.path().join("fail"), "").unwrap();
            }
            let (mut command, mut master) = super::setup_command(
                &dir,
                &peer.dir.path().canonicalize().unwrap(),
                r#"#!/bin/sh
test "$1" = guided-login || exit 2
trap 'echo removed > "${0%/*}/outcome"; exit 1' TERM
echo '{"container":{"session_id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","account_id":42}}'
if [ "$(dd bs=1 count=1 2>/dev/null)" = 1 ]; then
    echo delivered > "${0%/*}/outcome"
    if [ -f "${0%/*}/fail" ]; then exit 1; fi
    exit 0
fi
echo removed > "${0%/*}/outcome"
exit 1
"#,
            );
            let child = command
                .arg("--json")
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut preview = peer.request().await;
            let mut profile = preview.command()["backup"]["preview"]["profile"].clone();
            assert_eq!(profile["owner"], "example");
            assert!(!dir.path().join("outcome").exists());
            if exit == 143 {
                assert_eq!(
                    unsafe { libc::kill(child.id().unwrap() as libc::pid_t, libc::SIGTERM) },
                    0
                );
            } else if exit == 5 && !failed_ack {
                preview
                    .ok(json!({"backup":{"error":"access_denied"}}))
                    .await;
            } else {
                profile["revision"] = json!(1);
                profile["account"]["github"] =
                    json!({"user_id":42,"owner_id":74,"login":"archive","context":null});
                preview.ok(json!({"backup":{"preview":{"preview_id":"0123456789abcdef0123456789abcdef","revision":7,"sources":[],"profiles":[profile],"bindings":[],"effects":[],"exposure":[],"included":0,"bytes":0,"excluded":0,"held":0,"history":false,"access":false}}})).await;
            }
            let output = timeout(Duration::from_secs(5), child.wait_with_output())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(output.status.code(), Some(exit));
            if failed_ack {
                use std::io::Read;
                let record: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(record["kind"], "preview");
                use std::os::fd::AsRawFd;
                // Keep the slave open until the diagnostic is read on macOS.
                let mut poll = libc::pollfd {
                    fd: master.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                assert_eq!(unsafe { libc::poll(&mut poll, 1, 1000) }, 1);
                let mut diagnostics = [0; 1024];
                let len = master.read(&mut diagnostics).unwrap();
                assert!(
                    String::from_utf8_lossy(&diagnostics[..len])
                        .contains("Could not confirm the dedicated login")
                );
            }
            assert_eq!(
                fs::read_to_string(dir.path().join("outcome"))
                    .unwrap()
                    .trim(),
                if exit == 0 || failed_ack {
                    "delivered"
                } else {
                    "removed"
                }
            );
        }
    }
}
