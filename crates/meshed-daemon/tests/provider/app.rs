use super::*;

fn installation() -> (Profile, Grant, Value) {
    let grant = Grant {
        generation: 3,
        git: GitIdentity::GithubHttps,
        create: false,
        api: Some(GithubAuthority::App {
            app_id: 10,
            installation_id: 11,
            signer_id: "a".repeat(64),
        }),
    };
    let profile = Profile {
        profile_id: ProfileId("notes".into()),
        revision: meshed_protocol::Revision(3),
        label: "Notes".into(),
        host: "github.com".into(),
        owner: "example".into(),
        byte_limit: 1000,
        account: Account::Github {
            user_id: 11,
            owner_id: 21,
            login: "notes".into(),
            context: None,
        },
        transport: Transport::Isolated {
            grant: grant.clone(),
        },
    };
    let info = json!({"id":11,"app_id":10,"app_slug":"notes","account":{"id":21,"login":"example","type":"Organization"},"target_id":21,"suspended_at":null, "permissions":{"contents":"write"}});
    (profile, grant, info)
}

#[test]
fn app_https_requires_contents_write_before_setup_or_creation() {
    let (mut profile, mut grant, mut info) = installation();
    info["repository_selection"] = json!("all");
    for create in [false, true] {
        grant.create = create;
        profile.transport = Transport::Isolated {
            grant: grant.clone(),
        };
        info["permissions"] = json!({"administration":"write","metadata":"read"});
        assert_eq!(
            check_installation(&profile, &grant, &info),
            Err(BackupError::AccessDenied)
        );
        info["permissions"]["contents"] = json!("read");
        assert_eq!(
            check_installation(&profile, &grant, &info),
            Err(BackupError::AccessDenied)
        );
        info["permissions"]["contents"] = json!("write");
        assert!(check_installation(&profile, &grant, &info).is_ok());
    }
}

#[test]
fn an_independent_ssh_key_keeps_git_authority_separate_from_app_metadata_access() {
    let (mut profile, mut grant, mut info) = installation();
    grant.git = GitIdentity::Ssh {
        key_id: "b".repeat(64),
        host_key: "c".repeat(64),
    };
    profile.transport = Transport::Isolated {
        grant: grant.clone(),
    };
    info["permissions"] = json!({"metadata":"read","members":"read"});
    assert!(check_installation(&profile, &grant, &info).is_ok());
}

#[test]
fn installation_is_distinct_from_user_and_not_implicit_create_authority() {
    let (profile, mut grant, mut info) = installation();
    assert_eq!(
        check_installation(&profile, &grant, &info),
        Ok((profile.clone(), true))
    );
    for field in ["id", "app_id", "target_id", "app_slug", "suspended_at"] {
        let mut bad = info.clone();
        bad[field] = json!(15);
        assert!(check_installation(&profile, &grant, &bad).is_err());
    }
    grant.create = true;
    assert_eq!(
        check_installation(&profile, &grant, &info),
        Err(BackupError::AccessDenied)
    );
    info["permissions"]["administration"] = json!("write");
    info["repository_selection"] = json!("all");
    assert!(check_installation(&profile, &grant, &info).is_ok());
    info["account"]["type"] = json!("User");
    assert!(check_installation(&profile, &grant, &info).is_err());
}

#[test]
fn rejects_expired_or_overbroad_grants() {
    let now = OffsetDateTime::now_utc();
    let mut r = json!({"token":"mock","permissions":{"contents":"write"},"expires_at":now.format(&Rfc3339).unwrap(),"repositories":[{"id":99}]});
    assert!(checked_token(&r, Some(99)).is_err());
    r["expires_at"] = json!(
        (now + time::Duration::minutes(55))
            .format(&Rfc3339)
            .unwrap()
    );
    assert!(checked_token(&r, Some(99)).is_ok());
    assert!(checked_token(&r, Some(101)).is_err());
    r["permissions"]["administration"] = json!("write");
    assert!(checked_token(&r, Some(99)).is_err());
    r["permissions"] = json!({"contents":"write","metadata":"read"});
    assert!(checked_token(&r, Some(99)).is_ok());
    r["repositories"] = json!([{"id":99},{"id":101}]);
    assert!(checked_token(&r, Some(99)).is_err());
}

#[tokio::test]
async fn signer_uses_only_verified_bytes_even_if_the_source_is_replaced() {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.pem");
    let sample = b"synthetic-material";
    fs::write(&path, sample).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let digest = Sha256::digest(sample)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let checked = credentials::pin(&path, &digest).unwrap();
    fs::write(&path, b"changed").unwrap();
    assert!(matches!(
        credentials::pin(&path, &digest),
        Err(BackupError::IdentityMismatch)
    ));
    let mut probe = credentials::command(Path::new("/bin/sh"));
    probe.args(["-c", r#"test "$5" = "-sign" && cat "$6" "$7""#, "probe"]);
    let provider = Provider::new(dir.path());
    assert_eq!(
        sign_challenge(probe, &checked, "fixture", &provider.context())
            .await
            .unwrap(),
        b"synthetic-materialfixture"
    );
}

#[test]
fn enterprise_identity_binds_host_and_ssh_login() {
    let (mut p, mut g, _) = installation();
    p.host = "team-one.ghe.com".into();
    g.git = GitIdentity::Ssh {
        key_id: "b".repeat(64),
        host_key: "c".repeat(64),
    };
    p.transport = Transport::Isolated { grant: g };
    let check = |url: &str| validate_location(&p, &Location { url: url.into() });
    check("team-one@team-one.ghe.com:example/notes.git").unwrap();
    assert!(check("git@team-one.ghe.com:example/notes.git").is_err());
    assert!(check("team-one@team-two.ghe.com:example/notes.git").is_err());
    for bad in [
        "github.com.test",
        "a.b.ghe.com",
        "-a.ghe.com",
        "a-.ghe.com",
        "A.ghe.com",
        "a.ghe.com:123",
        "a.ghe.com/path",
    ] {
        p.host = bad.into();
        assert!(validate_profile(&p).is_err());
    }
}

#[test]
fn legacy_enterprise_ssh_preserves_existing_and_generated_git_login() {
    let (mut p, _, _) = installation();
    p.host = "team-one.ghe.com".into();
    p.transport = Transport::Ssh {
        agent: "/private/example/agent.sock".into(),
    };
    let existing = Location {
        url: "git@team-one.ghe.com:example/notes.git".into(),
    };
    validate_location(&p, &existing).unwrap();
    let generated = Location {
        url: format!(
            "{}@{}:{}/mesh-notes.git",
            p.github_ssh_login(),
            p.host,
            p.owner
        ),
    };
    assert_eq!(generated.url, "git@team-one.ghe.com:example/mesh-notes.git");
    validate_location(&p, &generated).unwrap();
    assert!(
        validate_location(
            &p,
            &Location {
                url: "other@team-one.ghe.com:example/notes.git".into()
            }
        )
        .is_err()
    );
}
