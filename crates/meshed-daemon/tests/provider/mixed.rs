//! Exercise the real registry, private capture, transport, delivery and retry
//! journal. Replace only external provider tools and remote Git servers.
use super::*;
use crate::{
    activation::BindingPermits,
    backup::{SourceRecord, write_record},
    delivery::{Delivery, read_attempt},
    ownership::{Ownership, identify},
    registry::{Registry, RegistryStore},
};
use meshed_core::{
    acquire_lock,
    backup::{
        history::{History, Save},
        scan::{ScanPolicy, scan},
    },
};
use meshed_protocol::{Revision, RootId, TargetId};
use sha2::{Digest, Sha256};
use std::{fs::File, os::unix::fs::PermissionsExt};

fn directory(path: &Path) {
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}
fn git(path: &Path, args: &[&str]) -> String {
    let r = std::process::Command::new("/usr/bin/git")
        .current_dir(path)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(args)
        .output()
        .unwrap();
    assert!(r.status.success(), "{args:?}");
    String::from_utf8(r.stdout).unwrap().trim().into()
}
fn pair(state: &Path, index: u64, generation: u64) -> (Profile, Binding) {
    let label = format!("d{index}");
    let profile_id = ProfileId(format!("p{index}"));
    let host = if index < 2 {
        "github.com"
    } else {
        "team-one.ghe.com"
    };
    let ssh = index % 2 == 1;
    let owner = format!("owner{index}");
    let mut dir = state.to_owned();
    for piece in ["identities", &profile_id.0, &generation.to_string()] {
        dir.push(piece);
        directory(&dir);
    }
    let pin = |name: &str| {
        let data = format!("fixture-{name}-{index}-{generation}");
        let path = dir.join(name);
        fs::write(&path, &data).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };
    let api = GithubAuthority::App {
        app_id: 10 + index,
        installation_id: 100 + index,
        signer_id: pin("app.pem"),
    };
    let git = if ssh {
        GitIdentity::Ssh {
            key_id: pin("ssh.key"),
            host_key: pin("known_hosts"),
        }
    } else {
        GitIdentity::GithubHttps
    };
    let login = format!("app{index}");
    let profile = Profile {
        profile_id: profile_id.clone(),
        revision: Revision(generation),
        label: label.clone(),
        host: host.into(),
        owner: owner.clone(),
        byte_limit: 1000,
        account: Account::Github {
            user_id: 100 + index,
            owner_id: 100 + index,
            login,
            context: None,
        },
        transport: Transport::Isolated {
            grant: Grant {
                generation,
                git,
                api: Some(api),
                create: false,
            },
        },
    };
    let url = if ssh {
        format!("{}@{host}:{owner}/{label}.git", profile.github_ssh_login())
    } else {
        format!("https://{host}/{owner}/{label}.git")
    };
    let binding = Binding {
        binding_id: TargetId(label),
        source_id: RootId("notes".into()),
        profile_id,
        profile_revision: profile.revision,
        revision: profile.revision,
        role: if index == 0 {
            Role::Primary
        } else {
            Role::Copy
        },
        location: Location { url },
        owner: owner.clone(),
        access: AccessPolicy {
            private: true,
            reviewed: true,
            readers: vec![owner],
            incomplete: false,
        },
        remote_id: Some(200 + index),
        device_ref: "refs/heads/mesh-device".into(),
    };
    (profile, binding)
}

fn publish(owner: &Ownership, before: &Registry, after: &Registry) {
    let guard = acquire_lock(&owner.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    RegistryStore::new(owner.registry.clone())
        .commit_backups(before, after)
        .unwrap();
    owner
        .publish(&guard, after.revision, after.source_claims())
        .unwrap();
}

async fn capture(owner: &Ownership, history: &History, root: &Path, text: &str) -> Save {
    let _guard = acquire_lock(&owner.state.join("runner.lock"))
        .unwrap()
        .unwrap();
    fs::write(root.join("note"), text).unwrap();
    let dir = File::open(root).unwrap();
    let inventory = scan(&dir, &ScanPolicy::default()).unwrap();
    let save = history.capture(&dir, &inventory).await.unwrap();
    write_record(&owner.state.join("save-notes.json"), &save).unwrap();
    save
}

#[tokio::test]
async fn mixed_managed_delivery_survives_revocation_and_rotation() {
    // Give only this test process a hostile host environment. A child must
    // neither inherit a host identity nor fall back to the host SSH command.
    const CHILD: &str = "MESH_MIXED_FIXTURE";
    if std::env::var_os(CHILD).is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "provider::mixed::mixed_managed_delivery_survives_revocation_and_rotation",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("GH_TOKEN", "synthetic-host-token")
            .env("GH_ENTERPRISE_TOKEN", "synthetic-host-token")
            .env("GITHUB_TOKEN", "synthetic-host-token")
            .env("GITHUB_ENTERPRISE_TOKEN", "synthetic-host-token")
            .env("GH_HOST", "unexpected.invalid")
            .env("SSH_AUTH_SOCK", "/synthetic-agent")
            .env("GIT_SSH_COMMAND", "/usr/bin/false")
            .output()
            .unwrap();
        for stream in [&result.stdout, &result.stderr] {
            assert!(!String::from_utf8_lossy(stream).contains("synthetic-host-token"));
        }
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    directory(&root);
    let state = root.join("state");
    let source = root.join("notes");
    directory(&state);
    directory(&source);
    let owner = Ownership::new(
        state.clone(),
        root.join("registry"),
        root.join("runtime"),
        root.join("logs"),
        None,
    )
    .unwrap();
    let claim = identify("notes", &source).unwrap();
    let before = Registry::default();
    write_record(&owner.registry, &before).unwrap();
    let mut reg = before.upgrade_v2().unwrap();
    reg.revision = 1;
    reg.sources.insert(
        "notes".into(),
        SourceRecord {
            source: Source {
                source_id: RootId("notes".into()),
                label: "Notes".into(),
                path: source.display().to_string(),
                mode: SourceMode::Backup,
                exclusions: vec![],
                paused: false,
            },
            dev: claim.dev,
            ino: claim.ino,
            common_dir: None,
        },
    );
    let mut provider = Provider::new(&state);
    provider.ssh = root.join("ssh");
    provider.test_tools = Some(root.clone());
    for name in [
        "mesh-transfer",
        "openssl",
        "ssh",
        "mesh-identity",
        "git-remote-https",
    ] {
        let path = root.join(name);
        fs::write(&path, include_str!("mixed_tools.py")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    for i in 0..4 {
        let (p, b) = pair(&state, i, 1);
        git(&root, &["init", "--bare", &format!("d{i}.git")]);
        assert_eq!(provider.discover(&p).await.unwrap(), p);
        reg.profiles.insert(p.profile_id.0.clone(), p);
        reg.bindings.insert(b.binding_id.0.clone(), b);
    }
    publish(&owner, &before, &reg);
    let history = History::new(state.join("history-notes"));
    history.init().await.unwrap();
    let first = capture(&owner, &history, &source, "original").await;
    let worker = Delivery::new(owner.clone(), provider.clone(), BindingPermits::default());
    for b in reg.bindings.values() {
        let p = &reg.profiles[&b.profile_id.0];
        let Transport::Isolated { grant } = &p.transport else {
            unreachable!()
        };
        if grant.git == GitIdentity::GithubHttps {
            let token = app::git_token(&provider, p, grant, b.remote_id.unwrap())
                .await
                .unwrap();
            assert_eq!(token, format!("fixture-{}", b.binding_id.0));
        }
        let receipt = worker
            .attempt(&b.binding_id, &first)
            .await
            .unwrap_or_else(|e| panic!("{}: {e:?}", b.binding_id.0));
        assert_eq!(receipt.commit, first.commit);
        assert_eq!(receipt.remote_id, b.remote_id);
    }
    // Revoke one installation and one dedicated key.
    let pending = capture(&owner, &history, &source, "pending").await;
    // Metadata and permission checks can stay valid while the exact
    // branch changes between reviewing and confirming a rotation.
    let enrollment = crate::enrollment::Enrollment::new(owner.clone(), provider.clone());
    let ctx = crate::ipc::ActorContext {
        client_id: meshed_protocol::ClientId("rotation".into()),
        grants: crate::ipc::ClientGrants::NativeAdmin,
    };
    let (replacement, _) = pair(&state, 1, 2);
    let review = enrollment
        .preview(&ctx, Change::Profile(Box::new(replacement)))
        .await
        .unwrap();
    let approval = Confirmation {
        category: Some(ConfirmationCategory::Destination),
        preview_id: review.preview_id,
        expected_revision: review.revision,
        access: true,
        history: true,
    };
    enrollment.confirm(&ctx, &approval).await.unwrap();
    worker
        .attempt(&TargetId("d1".into()), &pending)
        .await
        .unwrap();
    assert!(matches!(
        enrollment.confirm(&ctx, &approval).await,
        Err(BackupError::Stale)
    ));
    assert_eq!(enrollment.registry().unwrap(), reg);
    let revoked = [0, 3];
    for i in revoked {
        fs::write(root.join(format!("d{i}.revoked")), "").unwrap();
    }
    let mut rotated = reg.clone();
    rotated.revision += 1;
    for i in 0..4 {
        let id = TargetId(format!("d{i}"));
        let remote = root.join(format!("d{i}.git"));
        let result = worker.attempt(&id, &pending).await;
        let b = &reg.bindings[&id.0];
        if revoked.contains(&i) {
            assert!(
                matches!(
                    result,
                    Err(BackupError::AccessDenied | BackupError::SignInRequired)
                ),
                "{id:?}: {result:?}"
            );
            let record = read_attempt(&state, &id).unwrap().unwrap();
            assert_eq!(record.tip, pending.commit);
            assert_eq!(record.last.unwrap().commit, first.commit);
            assert_eq!(git(&remote, &["rev-parse", &b.device_ref]), first.commit);
            let old = &reg.profiles[&b.profile_id.0];
            let (new, updated) = pair(&state, i, 2);
            let mut stale = new.clone();
            let Transport::Isolated { grant } = &mut stale.transport else {
                unreachable!()
            };
            grant.generation = 1;
            assert_eq!(replacing_grant(old, &stale), Err(BackupError::Conflict));
            assert_eq!(replacing_grant(old, &new), Ok(true));
            assert_eq!(
                provider.inspect_binding(&new, b).await.unwrap_err(),
                BackupError::IdentityMismatch
            );
            rotated.profiles.insert(new.profile_id.0.clone(), new);
            rotated.bindings.insert(id.0, updated);
        } else {
            assert_eq!(result.unwrap().commit, pending.commit);
            assert_eq!(git(&remote, &["rev-parse", &b.device_ref]), pending.commit);
        }
    }
    assert_eq!(history.tip().await.unwrap().unwrap(), pending.commit);
    assert_eq!(fs::read_to_string(source.join("note")).unwrap(), "pending");
    publish(&owner, &reg, &rotated);
    let restarted = Delivery::new(owner, provider, BindingPermits::default());
    for i in revoked {
        let id = TargetId(format!("d{i}"));
        let receipt = restarted
            .attempt(&id, &pending)
            .await
            .unwrap_or_else(|e| panic!("{id:?}: {e:?}"));
        assert_eq!(receipt.commit, pending.commit);
        let remote = root.join(format!("d{i}.git"));
        assert_eq!(
            git(&remote, &["rev-parse", &receipt.device_ref]),
            pending.commit
        );
        assert_eq!(
            git(&remote, &["rev-parse", &format!("{}^", receipt.device_ref)]),
            first.commit
        );
    }
}
