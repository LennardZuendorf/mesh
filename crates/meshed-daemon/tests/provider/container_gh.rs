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

#[test]
fn session_pin_rejects_mounted_credentials_and_other_profile() {
    let mut info = json!({"Id":"fixture","State":{"Running":true},"Mounts":[],
       "Config":{"Image":format!("mesh/cli@sha256:{}","a".repeat(64)),"User":"10001:10001",
       "Labels":{"mesh.profile":"notes","mesh.generation":"3"}},
       "HostConfig":{"CapDrop":["ALL"],"SecurityOpt":["no-new-privileges"],"Privileged":false,"ReadonlyRootfs":true,"NetworkMode":"bridge","PidMode":"",
        "Tmpfs":{"/run/mesh":"rw,noexec,nosuid,nodev,size=16m,uid=10001,gid=10001,mode=0700"}}});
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
