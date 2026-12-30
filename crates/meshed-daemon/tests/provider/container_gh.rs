use super::*;
use serde_json::json;

#[test]
fn runtime_selection_uses_only_trusted_installed_clients() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let desktop = temp.path().join("desktop");
    let kiri = temp.path().join("kiri");
    let candidates = [desktop.as_path(), kiri.as_path()];
    let install = |file: &Path, mode| {
        fs::write(file, b"fixture").unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(mode)).unwrap();
    };
    assert_eq!(docker_binary(&candidates), Err(BackupError::Unavailable));
    install(&kiri, 0o755);
    assert_eq!(docker_binary(&candidates).unwrap(), kiri);
    install(&desktop, 0o755);
    assert_eq!(docker_binary(&candidates).unwrap(), desktop);
    for mode in [0o644, 0o777] {
        install(&desktop, mode);
        assert_eq!(docker_binary(&candidates), Err(BackupError::UnsafePath));
    }
}

#[test]
fn reject_plaintext_fallback_and_cross_account_logins() {
    let mut reply = json!({"hosts":{"github.com":[{"host":"github.com","active":true,"login":"example","state":"success","tokenSource":"keyring","gitProtocol":"https"}]}});
    assert_eq!(keyring_login(&reply), Ok("example"));
    for key in ["tokenSource", "gitProtocol", "state", "active", "host"] {
        let mut invalid = reply.clone();
        invalid["hosts"]["github.com"][0][key] = json!("config");
        assert!(keyring_login(&invalid).is_err());
    }
    reply["hosts"]["github.com"]
        .as_array_mut()
        .unwrap()
        .push(json!({"login":"other"}));
    assert!(keyring_login(&reply).is_err());
}

fn inspected_session() -> Value {
    json!({"Id":"fixture","State":{"Running":true},"Mounts":[],
       "Config":{"Image":format!("mesh/cli@sha256:{}","a".repeat(64)),"User":"10001:10001",
       "Labels":{"mesh.profile":"notes","mesh.generation":"3"}},
       "HostConfig":{"CapDrop":["ALL"],"SecurityOpt":["no-new-privileges"],"Privileged":false,"ReadonlyRootfs":true,"NetworkMode":"bridge","PidMode":"",
        "Tmpfs":{"/run/mesh":"rw,noexec,nosuid,nodev,size=16m,uid=10001,gid=10001,mode=0700"}}})
}

#[test]
fn session_pin_rejects_mounted_credentials_and_other_profile() {
    let mut info = inspected_session();
    let valid = |info: &Value| checked_container(info, "notes", 3, "fixture").is_ok();
    assert!(valid(&info));
    assert!(checked_container(&info, "other", 3, "fixture").is_err());
    assert!(checked_container(&info, "notes", 4, "fixture").is_err());
    assert!(checked_container(&info, "notes", 3, "new").is_err());
    for (field, val) in [
        ("Privileged", json!(true)),
        ("SecurityOpt", json!([])),
        ("CapDrop", json!([])),
        ("CapAdd", json!(["SYS_ADMIN"])),
        ("ReadonlyRootfs", json!(false)),
        ("NetworkMode", json!("host")),
        ("Binds", json!(["home"])),
    ] {
        let mut copy = info.clone();
        copy["HostConfig"][field] = val;
        assert!(!valid(&copy));
    }
    info["Mounts"] = json!([{"Type":"bind","Source":"/var/run/docker.sock"}]);
    assert!(!valid(&info));
    info["Mounts"] = json!([]);
    info["State"]["Running"] = json!(false);
    assert!(!valid(&info));
}

// Deliver real process signals only to a private test subprocess.
#[tokio::test]
async fn interrupted_login_removes_only_its_container() {
    const STAGE: &str = "MESHED_TEST_LOGIN_STAGE";
    let Ok(stage) = std::env::var(STAGE) else {
        for phase in [
            "create",
            "start",
            "exec",
            "timeout",
            "lost_id",
            "foreign",
            "delayed",
            "deadline",
            "unavailable",
            "malformed",
            "ack",
            "eof",
            "disconnect",
        ] {
            let mut child = Command::new(std::env::current_exe().unwrap());
            child
                .env(STAGE, phase)
                .arg("interrupted_login_removes_only_its_container")
                .arg("--nocapture")
                .kill_on_drop(true);
            let output = tokio::time::timeout(Duration::from_secs(8), async {
                if !matches!(phase, "ack" | "eof") {
                    return child.output().await;
                }
                use std::process::Stdio;
                use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
                let mut process = child
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()?;
                let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
                while let Some(line) = lines.next_line().await? {
                    if line.contains("session_id") {
                        if phase == "ack" {
                            process.stdin.as_mut().unwrap().write_all(b"1").await?;
                        }
                        break;
                    }
                }
                drop(process.stdin.take());
                process.wait_with_output().await
            })
            .await
            .unwrap()
            .unwrap();
            let diagnostics = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{phase}: {diagnostics}");
            assert_eq!(
                diagnostics.contains(CLEANUP_WARNING),
                matches!(phase, "foreign" | "unavailable" | "malformed")
            );
            assert!(!diagnostics.contains("private-fixture"));
            assert!(!String::from_utf8_lossy(&output.stdout).contains(CLEANUP_WARNING));
        }
        return;
    };
    let temp = tempfile::tempdir().unwrap();
    let id = "b".repeat(64);
    let mut info = inspected_session();
    info["Id"] = json!(id);
    let runtime = || {
        let mut cmd = credentials::command(Path::new("/bin/sh"));
        cmd.current_dir(temp.path())
            .env("STAGE", &stage)
            .env("ID", &id)
            .env("INFO", json!([info]).to_string())
            .args([
                "-c",
                r#"
echo "$1" >> calls
case "$STAGE:$1" in
    ack:exec|eof:exec)
        case "$*" in
            *"auth login"*) exit 0 ;;
            *"auth status"*) echo '{"hosts":{"github.com":[{"host":"github.com","active":true,"login":"example","state":"success","tokenSource":"keyring","gitProtocol":"https"}]}}' ;;
            *"/user"*) echo '{"login":"example","id":42}' ;;
            *) exit 1 ;;
        esac
        exit 0 ;;
    deadline:exec|disconnect:exec)
        echo "$$" > interactive_pid
        echo "$STAGE" > interrupted
        exec sleep 10 ;;
    unavailable:create|malformed:create) echo "$STAGE" > interrupted; exit 1 ;;
    malformed:container) echo private-fixture; exit 0 ;;
    unavailable:container) echo private-fixture >&2; touch unavailable; exit 1 ;;
    lost_id:create|foreign:create|delayed:create)
        while [ "$#" -gt 0 ]; do
            case "$1" in
                --name) echo "$2" > name ;;
                mesh.login=*) echo "${1#mesh.login=}" > marker ;;
            esac
            shift
        done
        echo "$STAGE" > interrupted
        exec sleep 5 ;;
    lost_id:container|foreign:container|delayed:container)
        test "$2" = inspect && test "$3" = "$(cat name)" || exit 1
        if [ "$STAGE" = delayed ] && [ ! -f inspected ]; then
            touch inspected
            exit 1
        fi
        marker=$(cat marker)
        test -n "$marker" || exit 1
        if [ "$STAGE" = foreign ]; then marker=other; fi
        printf '[{"Name":"/%s","Id":"%s","Config":{"Labels":{"mesh.login":"%s"}}}]' "$3" "$ID" "$marker"
        exit 0 ;;
esac
if [ "$STAGE" = timeout ] && [ "$1" = start ]; then
    echo timeout > interrupted
    exec sleep 5
fi
if [ "$STAGE" = "$1" ]; then
    echo "$1" > interrupted
    case "$1" in
        create) kill -TERM "$PPID"; sleep 0.1 ;;
        start) kill -INT "$PPID"; exec sleep 5 ;;
        exec) kill -TERM "$PPID"; exec sleep 10 ;;
    esac
fi
case "$1" in
    create) echo "$ID" ;;
    start) test "$2" = "$ID" ;;
    container) echo "$INFO" ;;
    rm) sleep 0.1; echo "$*" > removed ;;
    *) exit 1 ;;
esac
"#,
                "docker",
            ]);
        Ok(cmd)
    };
    let expire = async {
        if stage == "unavailable" {
            while !temp.path().join("unavailable").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            tokio::time::pause();
            tokio::time::advance(TIMEOUT + Duration::from_secs(1)).await;
            tokio::time::resume();
        } else if matches!(
            stage.as_str(),
            "timeout" | "lost_id" | "foreign" | "delayed" | "deadline"
        ) {
            while !temp.path().join("interrupted").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            tokio::time::pause();
            let limit = if stage == "deadline" {
                Duration::from_secs(600)
            } else {
                TIMEOUT
            };
            tokio::time::advance(limit + Duration::from_secs(1)).await;
            tokio::time::resume();
        }
    };
    let mut disconnect = None;
    let ack = if matches!(stage.as_str(), "ack" | "eof") {
        use std::os::fd::AsFd;
        Some(
            Receiver::from_owned_fd(std::io::stdin().as_fd().try_clone_to_owned().unwrap())
                .unwrap(),
        )
    } else if stage == "disconnect" {
        let (writer, reader) = tokio::net::unix::pipe::pipe().unwrap();
        disconnect = Some(writer);
        Some(reader)
    } else {
        None
    };
    let close_pipe = async {
        if let Some(writer) = disconnect {
            while !temp.path().join("interrupted").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            drop(writer);
        }
    };
    let login = login_with(
        "notes",
        3,
        "fixture",
        runtime,
        fs::File::create(temp.path().join("tty")).unwrap(),
        ack,
    );
    let (result, (), ()) = tokio::join!(login, expire, close_pipe);
    if stage == "ack" {
        assert_eq!(result, Ok((id, 42)));
        assert!(!temp.path().join("removed").exists());
        return;
    }
    if stage == "eof" {
        assert_eq!(result, Err(BackupError::Unavailable));
        assert_eq!(
            fs::read_to_string(temp.path().join("removed")).unwrap(),
            format!("rm --force {id}\n")
        );
        return;
    }
    if matches!(stage.as_str(), "unavailable" | "malformed") {
        assert_eq!(result, Err(BackupError::SignInRequired));
        assert!(!temp.path().join("removed").exists());
        return;
    }
    assert_eq!(result, Err(BackupError::Unavailable));
    let read = |file| fs::read_to_string(temp.path().join(file)).unwrap();
    assert_eq!(read("interrupted").trim(), stage);
    if stage == "foreign" {
        assert_eq!(read("calls"), "create\ncontainer\n");
        assert!(!temp.path().join("removed").exists());
        return;
    }
    if matches!(stage.as_str(), "deadline" | "disconnect") {
        assert_eq!(read("calls"), "create\nstart\ncontainer\nexec\nrm\n");
        let pid: libc::pid_t = read("interactive_pid").trim().parse().unwrap();
        // Signal zero only probes whether the helper has reaped the child.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
    }
    if stage == "delayed" {
        assert_eq!(read("calls"), "create\ncontainer\ncontainer\nrm\n");
    }
    if stage == "lost_id" {
        assert_eq!(read("calls"), "create\ncontainer\nrm\n");
    }
    assert_eq!(read("removed"), format!("rm --force {id}\n"));
    if stage == "create" {
        assert_eq!(read("calls"), "create\nrm\n");
    }
}
