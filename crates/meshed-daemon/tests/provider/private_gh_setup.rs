use super::*;
use meshed_protocol::Revision;

fn profile() -> Profile {
    Profile {
        profile_id: ProfileId("copy".into()),
        revision: Revision(0),
        label: "copy".into(),
        host: "github.com".into(),
        owner: "fixture".into(),
        account: Account::Github {
            user_id: 33,
            owner_id: 33,
            login: "fixture".into(),
            context: None,
        },
        transport: Transport::Isolated {
            grant: Grant {
                generation: 1,
                git: GitIdentity::GithubHttps,
                api: Some(GithubAuthority::PrivateGh { account_id: 33 }),
                create: false,
            },
        },
        byte_limit: GITHUB_FILE_LIMIT,
    }
}

#[test]
fn keychain_identity_is_scoped_to_generation_host_and_writer_state() {
    let root = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let state = root.path().canonicalize().unwrap();
    let another = temp(&state).unwrap();
    let mut p = profile();
    let original = scope(&state, &p).unwrap();
    assert_ne!(scope(another.path(), &p).unwrap(), original);
    p.host = "fixture.ghe.com".into();
    let tenant = scope(&state, &p).unwrap();
    assert_ne!(tenant, original);
    p.host = "ghe.example.test".into();
    assert!(scope(&state, &p).is_err());
    p.host = "fixture.ghe.com".into();
    if let Transport::Isolated { grant } = &mut p.transport {
        grant.generation += 1;
    }
    assert_ne!(tenant, scope(&state, &p).unwrap());
    assert_eq!(token_account(&p).unwrap(), "33");
}

#[test]
fn gh_request_has_private_config_and_no_credential_arguments() {
    let root = Path::new("/isolated-mesh-fixture");
    let cmd = command(Path::new("/signed/gh"), root, "fixture-secret-marker");
    let command = cmd.as_std();
    assert_eq!(command.get_current_dir(), Some(root));
    assert_eq!(command.get_args().count(), 0);
    let env = command
        .get_envs()
        .collect::<std::collections::BTreeMap<_, _>>();
    for key in ["HOME", "XDG_CONFIG_HOME", "GH_CONFIG_DIR"] {
        assert_eq!(env[std::ffi::OsStr::new(key)], Some(root.as_os_str()));
    }
    for key in [
        "GH_ENTERPRISE_TOKEN",
        "GITHUB_TOKEN",
        "SSH_AUTH_SOCK",
        "GH_DEBUG",
    ] {
        assert!(!env.contains_key(std::ffi::OsStr::new(key)));
    }
}

#[test]
fn verifies_principal_and_rejects_changes() {
    let p = profile();
    assert!(check_account(&p, &serde_json::json!({"id":33,"login":"fixture"})).is_ok());
    assert_eq!(
        check_account(&p, &serde_json::json!({"id":34,"login":"fixture"})),
        Err(BackupError::IdentityMismatch),
    );
    assert_eq!(
        check_account(&p, &serde_json::json!({"id":33,"login":"someone"})),
        Err(BackupError::IdentityMismatch),
    );
}
