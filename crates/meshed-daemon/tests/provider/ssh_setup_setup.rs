use super::*;
use meshed_protocol::Revision;

fn setup() -> SshSetup {
    let mut blob = vec![0, 0, 0, 11];
    blob.extend(b"ssh-ed25519");
    blob.extend([0, 0, 0, 32]);
    blob.extend([1; 32]);
    let host_public_key = format!("ssh-ed25519 {}", general_purpose::STANDARD.encode(blob));
    let host_fingerprint = public_parts(&host_public_key).unwrap().2;
    SshSetup {
        profile: Profile {
            profile_id: ProfileId("copy".into()),
            revision: Revision(0),
            label: "copy".into(),
            host: "github.com".into(),
            owner: "fixture".into(),
            account: Account::Github {
                user_id: 21,
                owner_id: 22,
                login: "fixture".into(),
                context: None,
            },
            transport: Transport::Isolated {
                grant: Grant {
                    generation: 1,
                    git: GitIdentity::Ssh {
                        key_id: "0".repeat(64),
                        host_key: "0".repeat(64),
                    },
                    api: Some(GithubAuthority::App {
                        app_id: 11,
                        installation_id: 21,
                        signer_id: "1".repeat(64),
                    }),
                    create: false,
                },
            },
            byte_limit: GITHUB_FILE_LIMIT,
        },
        location: Location {
            url: "git@github.com:fixture/example.git".into(),
        },
        branch: "refs/heads/main".into(),
        repository_id: 41,
        host_public_key,
        host_fingerprint,
        import_fingerprint: None,
        scope: SshKeyScope::DeployKey,
    }
}

fn temp() -> tempfile::TempDir {
    tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap()
}

#[tokio::test]
async fn stages_one_real_key_and_keeps_app_and_prior_generation() {
    let scratch = temp();
    let state = scratch.path().canonicalize().unwrap();
    let identities = state.join("identities");
    private_directory(&identities).unwrap();
    let parent = identities.join("copy");
    private_directory(&parent).unwrap();
    let generation = parent.join("1");
    private_directory(&generation).unwrap();
    write_private(&generation.join("app.pem"), b"disposable signer fixture").unwrap();

    let mut input = setup();
    input.branch = "refs/heads/reviewed".into();
    let approval = preview_token(&state, &input, now().unwrap() + RECEIPT_SECONDS).unwrap();
    assert!(!generation.join("ssh").exists());
    let saved = prepare(
        &state,
        &input,
        None,
        &approval,
        Path::new("/usr/bin/ssh-keygen"),
    )
    .await
    .unwrap();
    let key = generation.join("ssh/ssh.key");
    let bytes = fs::read(&key).unwrap();
    assert_eq!(key.metadata().unwrap().mode() & 0o777, 0o600);
    assert_eq!(saved.public_key, load(&state, &input).unwrap().public_key);
    assert_eq!(
        saved.public_key,
        prepare(
            &state,
            &input,
            None,
            &approval,
            Path::new("/usr/bin/ssh-keygen")
        )
        .await
        .unwrap()
        .public_key
    );
    assert_eq!(
        fs::read(generation.join("app.pem")).unwrap(),
        b"disposable signer fixture"
    );
    assert!(
        !serde_json::to_string(&saved)
            .unwrap()
            .contains("PRIVATE KEY")
    );

    let provider = Provider::new(&state);
    let credential = standard_git::worker_credential(
        &provider,
        &saved.setup.profile,
        saved.setup.grant().unwrap(),
        &input.location,
        input.repository_id,
    )
    .await
    .unwrap();
    let crate::isolation::Credential::Ssh {
        key: material,
        known_hosts,
    } = credential
    else {
        panic!("wrong worker credential");
    };
    assert_eq!(material, bytes);
    assert_eq!(known_hosts, input.known_hosts().unwrap().as_bytes());
    assert!(matches!(
        standard_git::worker_credential(
            &provider,
            &saved.setup.profile,
            saved.setup.grant().unwrap(),
            &input.location,
            input.repository_id + 1,
        )
        .await,
        Err(BackupError::IdentityMismatch)
    ));

    assert_eq!(
        provider.verified_ssh_ref(
            &saved.setup.profile,
            &input.location,
            Some(input.repository_id)
        ),
        Err(BackupError::Unverified)
    );
    let repository = state.join("branches");
    let git = |args: &[&str]| {
        let out = std::process::Command::new("/usr/bin/git")
            .env_clear()
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args([
                "-C",
                state.to_str().unwrap(),
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgSign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-b", "main", "branches"]);
    let repo = repository.to_str().unwrap();
    git(&["-C", repo, "commit", "--allow-empty", "-m", "main"]);
    let main = git(&["-C", repo, "rev-parse", "refs/heads/main"]);
    git(&["-C", repo, "checkout", "-b", "reviewed"]);
    git(&["-C", repo, "commit", "--allow-empty", "-m", "reviewed"]);
    let reviewed = git(&["-C", repo, "rev-parse", "refs/heads/reviewed"]);
    assert_ne!(main, reviewed);
    record_verification(&state, &saved, &reviewed).unwrap();
    assert_eq!(
        provider.verified_ssh_ref(
            &saved.setup.profile,
            &input.location,
            Some(input.repository_id)
        ),
        Ok(Some("refs/heads/reviewed".into())),
    );
    assert!(
        provider
            .check_ssh_ref(
                &saved.setup.profile,
                &input.location,
                Some(input.repository_id),
                "refs/heads/reviewed"
            )
            .is_ok()
    );
    assert_eq!(
        provider.check_ssh_ref(
            &saved.setup.profile,
            &input.location,
            Some(input.repository_id),
            "refs/heads/main"
        ),
        Err(BackupError::IdentityMismatch)
    );

    let rejected = Location {
        url: "git@github.com:fixture/wrong.git".into(),
    };
    assert!(matches!(
        Provider::new(&state).transport(&saved.setup.profile, &rejected),
        Err(BackupError::Unsupported)
    ));

    if let Transport::Isolated { grant } = &mut input.profile.transport {
        grant.generation = 2;
    }
    assert!(matches!(
        prepare(
            &state,
            &input,
            None,
            &approval,
            Path::new("/usr/bin/ssh-keygen")
        )
        .await,
        Err(BackupError::Stale)
    ));
    assert_eq!(fs::read(&key).unwrap(), bytes);
    assert!(!parent.join("2").exists());

    let hosts = generation.join("ssh/known_hosts");
    fs::write(hosts, b"changed pin").unwrap();
    assert!(matches!(
        load(&state, &saved.setup),
        Err(BackupError::IdentityMismatch)
    ));
}

#[test]
fn rejects_changed_host_fingerprint_and_captures_scope_in_preview() {
    let scratch = temp();
    let root = scratch.path().canonicalize().unwrap();
    let mut input = setup();
    let expires = now().unwrap() + RECEIPT_SECONDS;
    let approval = preview_token(&root, &input, expires).unwrap();
    assert!(validate_confirmation(&root, &input, &approval).is_ok());
    input.scope = SshKeyScope::AccountKey;
    assert_eq!(
        validate_confirmation(&root, &input, &approval),
        Err(BackupError::Stale)
    );
    input.host_fingerprint = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into();
    assert_eq!(input.known_hosts(), Err(BackupError::IdentityMismatch));
}

#[test]
fn descriptor_input_requires_a_private_regular_file() {
    let scratch = temp();
    let path = scratch.path().join("credential");
    write_private(&path, b"disposable credential fixture").unwrap();
    let file = fs::File::open(&path).unwrap();
    assert_eq!(
        protected_input(file.as_raw_fd()).unwrap(),
        b"disposable credential fixture"
    );
    assert_eq!(
        protected_input(file.as_raw_fd()),
        Err(BackupError::UnsafePath)
    );
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let file = fs::File::open(&path).unwrap();
    assert_eq!(
        protected_input(file.as_raw_fd()),
        Err(BackupError::UnsafePath)
    );
    let dir = fs::File::open(scratch.path()).unwrap();
    assert_eq!(
        protected_input(dir.as_raw_fd()),
        Err(BackupError::UnsafePath)
    );
}

#[test]
fn required_package_never_uses_standalone_or_damaged_tools() {
    use crate::isolation::Error;
    assert_eq!(keygen(), Err(BackupError::Unsupported));
    assert_eq!(
        transfer::package_policy(Err(Error::MissingPackage), true),
        Err(BackupError::Unsupported)
    );
    assert_eq!(
        transfer::package_policy(Err(Error::MissingPackage), false),
        Ok(false)
    );
    for required in [true, false] {
        assert_eq!(
            transfer::package_policy(Err(Error::Invalid), required),
            Err(BackupError::Unavailable)
        );
    }
}
