//! folder-backup/11 — independently read back only the approved device ref.
mod common;
use common::fake_gh;
use meshed_core::{
    acquire_lock,
    backup::{
        history::{History, Save},
        scan::{ScanPolicy, scan},
        transport::{Transport as GitTransport, parse_device},
    },
};
use meshed_daemon::{
    activation::BindingPermits,
    backup::{SourceRecord, write_record},
    delivery::{Delivery, read_attempt},
    ownership::{Ownership, identify},
    provider::Provider,
    provision::transport_target,
    registry::{Registry, RegistryStore},
};
use meshed_protocol::{backup::*, *};
use std::{
    fs::{self, File},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

const DEVICE: &str = "refs/heads/mesh-device";

struct Fixture {
    dir: tempfile::TempDir,
    owner: Ownership,
    permits: BindingPermits,
    profile: Profile,
    h: History,
}

fn id(s: &str) -> TargetId {
    TargetId(s.into())
}

fn git(path: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("/usr/bin/git")
        .current_dir(path)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap().trim().into()
}

impl Fixture {
    async fn new() -> Self {
        let dir = fake_gh::storage();
        let base = dir.path();
        let state = base.join("state");
        let source = base.join("notes");
        fs::create_dir(&state).unwrap();
        fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir(&source).unwrap();
        let owner = Ownership::new(
            state.clone(),
            base.join("registry"),
            base.join("runtime"),
            base.join("logs"),
            None,
        )
        .unwrap();
        let profile = Profile {
            profile_id: ProfileId("archive".into()),
            revision: Revision(1),
            label: "Archive".into(),
            host: "example.test".into(),
            owner: "team".into(),
            account: Account::Generic { name: "git".into() },
            transport: Transport::Ssh {
                agent: "/control/agent.sock".into(),
            },
            byte_limit: 1000,
        };
        let original = Registry::default();
        write_record(&owner.registry, &original).unwrap();
        let mut reg = original.upgrade_v2().unwrap();
        reg.revision = 1;
        reg.profiles.insert("archive".into(), profile.clone());
        let claim = identify("notes", &source).unwrap();
        let source = Source {
            source_id: RootId("notes".into()),
            label: "Notes".into(),
            path: source.display().to_string(),
            mode: SourceMode::Backup,
            exclusions: vec![],
            paused: false,
        };
        reg.sources.insert(
            "notes".into(),
            SourceRecord {
                source,
                dev: claim.dev,
                ino: claim.ino,
                common_dir: None,
            },
        );
        for (name, role) in [("primary", Role::Primary), ("copy", Role::Copy)] {
            fake_gh::bare(base, &format!("{name}.git"));
            reg.bindings.insert(
                name.into(),
                Binding {
                    binding_id: id(name),
                    source_id: RootId("notes".into()),
                    profile_id: profile.profile_id.clone(),
                    profile_revision: profile.revision,
                    revision: Revision(1),
                    role,
                    location: Location {
                        url: format!("git@example.test:team/{name}.git"),
                    },
                    owner: "team".into(),
                    access: AccessPolicy {
                        private: true,
                        reviewed: true,
                        readers: vec![],
                        incomplete: true,
                    },
                    remote_id: None,
                    device_ref: DEVICE.into(),
                },
            );
        }
        let guard = acquire_lock(&state.join("runner.lock")).unwrap().unwrap();
        RegistryStore::new(owner.registry.clone())
            .commit_backups(&original, &reg)
            .unwrap();
        owner.publish(&guard, 1, reg.source_claims()).unwrap();
        fake_gh::script(
            &base.join("ssh"),
            r#"#!/usr/bin/python3
import os,sys,pathlib,subprocess,time
root=pathlib.Path(__file__).parent
command,path=sys.argv[-1].split(' ')
assert command in ['git-upload-pack','git-receive-pack']
name=path.strip("'").split('/')[1].split('.')[0]
assert name in ['primary','copy']
def marker(key): return root / (name+'.'+key)
if marker("revoked").exists():
    print("Permission denied (publickey).",file=sys.stderr)
    sys.exit(1)
if marker("offline").exists():
    print("Could not resolve hostname",file=sys.stderr)
    sys.exit(1)
if marker("slow").exists():
    marker("held").touch()
    for _ in range(500):
        if not marker("slow").exists(): break
        time.sleep(0.02)
    else: sys.exit(1)
args=['/usr/bin/git',command[4:],str(root/(name+'.git'))]
if command=='git-receive-pack':
    with marker("pushes").open('a') as f: print('push',file=f)
    if marker("lost").exists():
        assert subprocess.call(args)==0
        marker("offline").touch()
        sys.exit(1)
os.execv(args[0],args)
"#,
        );
        let h = History::new(state.join("history-notes"));
        h.init().await.unwrap();
        Self {
            dir,
            owner,
            profile,
            permits: BindingPermits::default(),
            h,
        }
    }
    fn provider(&self) -> Provider {
        Provider::with_tools(
            &self.owner.state,
            &self.dir.path().join("missing-gh"),
            &self.dir.path().join("ssh"),
        )
    }
    fn worker(&self) -> Delivery {
        Delivery::new(self.owner.clone(), self.provider(), self.permits.clone())
    }
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    async fn save(&self, text: &str) -> Save {
        let _guard = acquire_lock(&self.owner.state.join("runner.lock"))
            .unwrap()
            .unwrap();
        fs::write(self.path("notes/note"), text.as_bytes()).unwrap();
        let root = File::open(self.path("notes")).unwrap();
        let inventory = scan(&root, &ScanPolicy::default()).unwrap();
        let save = self.h.capture(&root, &inventory).await.unwrap();
        write_record(&self.owner.state.join("save-notes.json"), &save).unwrap();
        save
    }
    fn pushes(&self) -> usize {
        fs::read_to_string(self.path("primary.pushes"))
            .unwrap_or_default()
            .lines()
            .count()
    }
    async fn pause(&self) {
        for _ in 0..250 {
            if self.path("primary.held").exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("network operation never reached the fixture")
    }
}

#[test]
fn wrong_ref_same_suffix() {
    assert_eq!(parse_device(b"", DEVICE).unwrap(), None);
    let sibling = format!("{}\trefs/heads/old/{DEVICE}\n", "1".repeat(40));
    assert!(parse_device(sibling.as_bytes(), DEVICE).is_err());
}

#[test]
fn malformed_advertisement() {
    let valid = format!("{}\t{DEVICE}\n", "2".repeat(40));
    for data in [
        format!("{valid}{valid}"),
        format!("abcd\t{DEVICE}\n"),
        format!("{valid}junk"),
        format!("{}\t{DEVICE}\n", "0".repeat(40)),
    ] {
        assert!(parse_device(data.as_bytes(), DEVICE).is_err());
    }
}

#[tokio::test]
async fn slow_primary_new_tip() {
    let f = Fixture::new().await;
    let first = f.save("first").await;
    fs::write(f.path("primary.slow"), "").unwrap();
    let worker = f.worker();
    let primary = id("primary");
    let later = async {
        f.pause().await;
        assert!(f.permits.try_acquire(&primary).unwrap().is_none());
        let second = f.save("second").await;
        let copy = f.worker().attempt(&id("copy"), &second).await.unwrap();
        assert_eq!(copy.commit, second.commit);
        assert_eq!(
            git(&f.path("copy.git"), &["rev-parse", DEVICE]),
            second.commit
        );
        fs::remove_file(f.path("primary.slow")).unwrap();
        second
    };
    let (result, second) = tokio::join!(worker.attempt(&primary, &first), later);
    assert_eq!(result.unwrap().commit, first.commit);
    let record = read_attempt(&f.owner.state, &primary).unwrap().unwrap();
    let reg = RegistryStore::new(f.owner.registry.clone()).load().unwrap();
    assert!(record.due(&f.profile, &reg.bindings["primary"], &second, 0));
    worker.attempt(&primary, &second).await.unwrap();
    assert_eq!(
        git(&f.path("primary.git"), &["rev-parse", DEVICE]),
        second.commit
    );
}

#[tokio::test]
async fn lost_push_reply() {
    let f = Fixture::new().await;
    let save = f.save("one").await;
    fs::write(f.path("primary.lost"), "").unwrap();
    let primary = id("primary");
    assert!(f.worker().attempt(&primary, &save).await.is_err());
    assert_eq!(f.pushes(), 1);
    assert_eq!(
        git(&f.path("primary.git"), &["rev-parse", DEVICE]),
        save.commit
    );
    assert!(
        read_attempt(&f.owner.state, &primary)
            .unwrap()
            .unwrap()
            .last
            .is_none()
    );
    fs::remove_file(f.path("primary.offline")).unwrap();
    let proof = f.worker().attempt(&primary, &save).await.unwrap();
    assert_eq!(proof.commit, save.commit);
    assert_eq!(f.pushes(), 1);
}

#[tokio::test]
async fn foreign_tip() {
    let f = Fixture::new().await;
    let save = f.save("one").await;
    f.worker().attempt(&id("primary"), &save).await.unwrap();
    let remote = f.path("primary.git");
    let foreign = "refs/heads/unexpected";
    git(&remote, &["update-ref", foreign, &save.commit]);
    git(&remote, &["symbolic-ref", DEVICE, foreign]);
    let second = f.save("two").await;
    // Simulate an unexpected external advance via a private bare plumbing commit.
    let oid = git(
        &remote,
        &[
            "-c",
            "user.name=Other",
            "-c",
            "user.email=o@example.test",
            "commit-tree",
            &save.tree,
            "-p",
            &save.commit,
            "-m",
            "external",
        ],
    );
    git(&remote, &["update-ref", foreign, &oid]);
    assert!(f.worker().attempt(&id("primary"), &second).await.is_err());
    assert_eq!(git(&remote, &["rev-parse", DEVICE]), oid);
    assert_eq!(f.pushes(), 1);
}

#[tokio::test]
async fn revoked_access() {
    let f = Fixture::new().await;
    let first = f.save("one").await;
    f.worker().attempt(&id("primary"), &first).await.unwrap();
    let second = f.save("two").await;
    fs::write(f.path("primary.revoked"), "").unwrap();
    assert!(f.worker().attempt(&id("primary"), &second).await.is_err());
    let row = read_attempt(&f.owner.state, &id("primary"))
        .unwrap()
        .unwrap();
    assert_eq!(row.reason, Some(BackupError::AccessDenied));
    let next = row
        .retry_at
        .expect("recheck the selected account after backoff");
    let reg = RegistryStore::new(f.owner.registry.clone()).load().unwrap();
    let primary = &reg.bindings["primary"];
    let third = f.save("third").await;
    assert!(!row.due(&f.profile, primary, &third, next - 1));
    assert!(row.due(&f.profile, primary, &third, next));
    assert_eq!(row.last.as_ref().unwrap().commit, first.commit);
    assert_eq!(f.pushes(), 1);
    let copy = f.worker().attempt(&id("copy"), &third).await.unwrap();
    assert_eq!(copy.commit, third.commit);
    let mut attempts = [
        row,
        read_attempt(&f.owner.state, &id("copy")).unwrap().unwrap(),
    ];
    let status =
        meshed_daemon::status::project_backup(&reg, &reg.sources["notes"], Some(&third), &attempts);
    assert_eq!(status.state, AggregateStateV1::Partial);
    assert_eq!(
        status.destinations[0].reason.as_deref(),
        Some("sign in again")
    );
    assert_eq!(
        status.destinations[0].last_verified_sha.as_ref(),
        Some(&first.commit)
    );
    assert_eq!(
        status.destinations[1].last_verified_sha.as_ref(),
        Some(&third.commit)
    );
    fs::remove_file(f.path("primary.revoked")).unwrap();
    let proof = f.worker().attempt(&id("primary"), &third).await.unwrap();
    assert_eq!(proof.commit, third.commit);
    attempts[0] = read_attempt(&f.owner.state, &id("primary"))
        .unwrap()
        .unwrap();
    let status =
        meshed_daemon::status::project_backup(&reg, &reg.sources["notes"], Some(&third), &attempts);
    assert_eq!(status.state, AggregateStateV1::Synchronized);
    assert!(status.destinations.iter().all(|d| d.reason.is_none()));
    assert_eq!(
        git(&f.path("primary.git"), &["rev-parse", DEVICE]),
        third.commit
    );
    assert_eq!(f.pushes(), 2);
}

#[tokio::test]
async fn all_offline_then_restart() {
    let f = Fixture::new().await;
    let save = f.save("local").await;
    for name in ["primary", "copy"] {
        fs::write(f.path(&format!("{name}.offline")), "").unwrap();
        assert!(f.worker().attempt(&id(name), &save).await.is_err());
        assert!(
            read_attempt(&f.owner.state, &id(name))
                .unwrap()
                .unwrap()
                .retry_at
                .is_some()
        );
    }
    fs::remove_file(f.path("copy.offline")).unwrap();
    let proof = f.worker().attempt(&id("copy"), &save).await.unwrap();
    let reg = RegistryStore::new(f.owner.registry.clone()).load().unwrap();
    let target = transport_target(&f.provider(), &f.profile, &reg.bindings["copy"]).unwrap();
    let quarantine = fake_gh::bare(f.dir.path(), "recover.git");
    let transport = GitTransport::new(&quarantine);
    transport.fetch(&target, &proof.commit).await.unwrap();
    assert_eq!(
        git(
            &quarantine,
            &["rev-parse", &format!("{}^{{tree}}", proof.commit)]
        ),
        save.tree
    );
    assert!(git(&quarantine, &["for-each-ref"]).is_empty());
}

#[tokio::test]
async fn detach_during_transfer() {
    let f = Fixture::new().await;
    let save = f.save("one").await;
    fs::write(f.path("primary.slow"), "").unwrap();
    let worker = f.worker();
    let primary = id("primary");
    let detach = async {
        f.pause().await;
        let lease = acquire_lock(&f.owner.state.join("runner.lock"))
            .unwrap()
            .unwrap();
        let store = RegistryStore::new(f.owner.registry.clone());
        let old = store.load().unwrap();
        let mut next = old.clone();
        next.sources.clear();
        next.bindings.clear();
        next.revision += 1;
        store.commit_backups(&old, &next).unwrap();
        f.owner.publish(&lease, next.revision, vec![]).unwrap();
        fs::remove_file(f.path("primary.slow")).unwrap();
    };
    let (result, ()) = tokio::join!(worker.attempt(&primary, &save), detach);
    assert!(result.is_err());
    assert_eq!(f.pushes(), 0);
}

#[tokio::test]
async fn no_delivery_without_a_matching_local_save() {
    let f = Fixture::new().await;
    let mut save = f.save("text").await;
    save.tree = "1".repeat(40);
    assert!(f.worker().attempt(&id("primary"), &save).await.is_err());
    assert_eq!(f.pushes(), 0);
    assert!(
        read_attempt(&f.owner.state, &id("primary"))
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn lost_reply_then_newer_save() {
    let f = Fixture::new().await;
    let first = f.save("first").await;
    fs::write(f.path("primary.lost"), "").unwrap();
    let primary = id("primary");
    assert!(f.worker().attempt(&primary, &first).await.is_err());
    let next = f.save("second").await;
    fs::remove_file(f.path("primary.offline")).unwrap();
    fs::remove_file(f.path("primary.lost")).unwrap();
    let proof = f.worker().attempt(&primary, &next).await.unwrap();
    assert_eq!(proof.commit, next.commit);
    assert_eq!(
        git(
            &f.path("primary.git"),
            &["rev-parse", &format!("{DEVICE}^")]
        ),
        first.commit
    );
    assert_eq!(f.pushes(), 2);
}

#[tokio::test]
async fn missing_previously_verified_ref_blocks_recreation() {
    let f = Fixture::new().await;
    let first = f.save("first").await;
    let primary = id("primary");
    f.worker().attempt(&primary, &first).await.unwrap();
    fs::rename(f.path("primary.git"), f.path("old.git")).unwrap();
    fake_gh::bare(f.dir.path(), "primary.git");
    let next = f.save("second").await;
    assert_eq!(
        f.worker().attempt(&primary, &next).await.unwrap_err(),
        BackupError::Conflict
    );
    assert!(git(&f.path("primary.git"), &["for-each-ref"]).is_empty());
    assert_eq!(f.pushes(), 1);
}

#[tokio::test]
async fn local_delivery_uses_exact_reviewed_directory_and_branch() {
    use meshed_daemon::{provider::local_user, provision::pin_local};
    use std::os::unix::fs::MetadataExt;
    let f = Fixture::new().await;
    let user = local_user().unwrap();
    {
        let _lease = acquire_lock(&f.owner.state.join("runner.lock"))
            .unwrap()
            .unwrap();
        let store = RegistryStore::new(f.owner.registry.clone());
        let before = store.load().unwrap();
        let mut next = before.clone();
        next.revision += 1;
        let p = next.profiles.get_mut("archive").unwrap();
        p.host = "localhost".into();
        p.owner = user.clone();
        p.account = Account::Generic { name: user.clone() };
        p.transport = Transport::Local;
        for (key, b) in &mut next.bindings {
            let path = f.path(&format!("{key}.git"));
            b.location.url = path.display().to_string();
            b.owner = user.clone();
            let m = fs::metadata(path).unwrap();
            let permit = f.permits.try_acquire(&b.binding_id).unwrap().unwrap();
            pin_local(&f.owner.state, b, (m.dev(), m.ino()), &permit).unwrap();
        }
        store.commit_backups(&before, &next).unwrap();
    }
    let one = f.save("local").await;
    let worker = f.worker();
    worker.attempt(&id("primary"), &one).await.unwrap();
    let two = f.save("new").await;
    fs::rename(f.path("primary.git"), f.path("offline.git")).unwrap();
    assert_eq!(
        worker.attempt(&id("primary"), &two).await.unwrap_err(),
        BackupError::Unavailable
    );
    let failed = read_attempt(&f.owner.state, &id("primary"))
        .unwrap()
        .unwrap();
    let retry = failed.retry_at.unwrap();
    let reg = RegistryStore::new(f.owner.registry.clone()).load().unwrap();
    assert!(failed.due(
        &reg.profiles["archive"],
        &reg.bindings["primary"],
        &two,
        retry
    ));
    fs::rename(f.path("offline.git"), f.path("primary.git")).unwrap();
    worker.attempt(&id("primary"), &two).await.unwrap();
    assert_eq!(
        git(&f.path("primary.git"), &["rev-parse", DEVICE]),
        two.commit
    );
    fs::rename(f.path("primary.git"), f.path("original.git")).unwrap();
    fake_gh::bare(f.dir.path(), "primary.git");
    let three = f.save("third").await;
    assert_eq!(
        worker.attempt(&id("primary"), &three).await.unwrap_err(),
        BackupError::IdentityMismatch
    );
    assert!(git(&f.path("primary.git"), &["for-each-ref"]).is_empty());
}

#[tokio::test]
async fn generic_https_checks_authenticated_empty_refs_and_delivers_and_recovers() {
    let f = Fixture::new().await;
    let save = f.save("local").await;
    let mut profile = f.profile.clone();
    profile.transport = Transport::Https;
    profile.host = "example.test:8443".into();
    let mut binding = RegistryStore::new(f.owner.registry.clone())
        .load()
        .unwrap()
        .bindings["primary"]
        .clone();
    binding.location.url = "https://example.test:8443/srv/repos/primary.git".into();
    let dir = f.dir.path();
    // Substitute the Git HTTPS remote helper itself. The Git process, credential
    // protocol, upload-pack, receive-pack and local bare stores are real.
    fake_gh::script(
        &dir.join("git-remote-https"),
        r#"#!/usr/bin/python3
import os, pathlib, sys, subprocess
root = pathlib.Path(__file__).parent
assert sys.argv[-1] == "https://example.test:8443/srv/repos/primary.git"
if not (root/"public").exists():
    result = subprocess.run(["/usr/bin/git", "credential", "fill"],
        input=("url="+sys.argv[-1]+"\n\n").encode(), stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL)
    if result.returncode:
        print("Authentication failed",file=sys.stderr)
        sys.exit(1)
for line in sys.stdin:
    if line == "capabilities\n":
        print("connect\n",flush=True)
    else:
        command = line.strip().split(" ")
        assert command[0] == "connect" and command[1] in ["git-upload-pack","git-receive-pack"]
        print(flush=True)
        os.execv("/usr/bin/git", ["git", command[1][4:], str(root/"primary.git")])
"#,
    );
    for helper in ["osxkeychain", "libsecret"] {
        fake_gh::script(
            &dir.join(format!("git-credential-{helper}")),
            r#"#!/usr/bin/python3
import pathlib, sys
root = pathlib.Path(__file__).parent
assert sys.argv[1:] == ["get"]
fields = dict(line.rstrip().split("=",1) for line in sys.stdin if line.strip())
assert fields["protocol"] == "https" and fields["host"] == "example.test:8443" and fields["username"] == "git"
(root/"selected").touch()
if not (root/"revoked").exists():
    print("password=fixture")
"#,
        );
    }
    let provider = f.provider().with_git_exec_path(dir);
    fs::write(f.path("public"), "").unwrap();
    assert!(matches!(
        provider.inspect_binding(&profile, &binding).await,
        Err(BackupError::Unverified)
    ));
    fs::remove_file(f.path("public")).unwrap();
    fs::write(f.path("revoked"), "").unwrap();
    assert!(matches!(
        provider.inspect_binding(&profile, &binding).await,
        Err(BackupError::AccessDenied)
    ));
    fs::remove_file(f.path("revoked")).unwrap();
    provider
        .check_empty(&profile, &binding.location)
        .await
        .unwrap();
    assert!(f.path("selected").is_file());
    let t = transport_target(&provider, &profile, &binding).unwrap();
    let source = GitTransport::new(&f.owner.state.join("history-notes"));
    source.push(&t, &save.commit).await.unwrap();
    assert_eq!(
        source.read_device(&t).await.unwrap(),
        Some(save.commit.clone())
    );
    assert_eq!(
        provider.check_empty(&profile, &binding.location).await,
        Err(BackupError::NotEmpty)
    );
    let recovery = fake_gh::bare(dir, "recovery.git");
    GitTransport::new(&recovery)
        .fetch(&t, &save.commit)
        .await
        .unwrap();
    assert_eq!(
        git(
            &recovery,
            &["rev-parse", &format!("{}^{{tree}}", save.commit)]
        ),
        save.tree
    );
}

#[tokio::test]
async fn local_disconnect_during_push_retries_only_the_pinned_directory() {
    use meshed_core::backup::transport::{TransportError, TransportTarget};
    use std::os::unix::fs::MetadataExt;
    let f = Fixture::new().await;
    let saved = f.save("local").await;
    let disk = f.path("primary.git");
    let offline = f.path("offline.git");
    let m = fs::metadata(&disk).unwrap();
    let transport = GitTransport::new(&f.owner.state.join("history-notes"));
    // Only the fixture enables a pre-push hook. It runs after Git has
    // contacted the receiver, before sending the new objects.
    fake_gh::script(
        &f.path("pre-push"),
        r#"#!/bin/sh
set -eu
cd "$(dirname "$0")"
mv primary.git offline.git
exit 1
"#,
    );
    let mut target = TransportTarget {
        url: disk.display().to_string(),
        identity: Some((m.dev(), m.ino())),
        device_ref: DEVICE.into(),
        args: vec![
            "-c".into(),
            format!("core.hooksPath={}", f.dir.path().display()).into(),
        ],
        env: vec![("GIT_ALLOW_PROTOCOL".into(), "file".into())],
    };
    let result = transport.push(&target, &saved.commit).await;
    assert!(offline.is_dir() && !disk.exists());
    assert_eq!(result, Err(TransportError::Unavailable));
    target.args.clear();
    assert_eq!(
        transport.read_device(&target).await,
        Err(TransportError::Unavailable)
    );
    fs::rename(&offline, &disk).unwrap();
    transport.push(&target, &saved.commit).await.unwrap();
    assert_eq!(
        transport.read_device(&target).await.unwrap(),
        Some(saved.commit.clone())
    );
    fs::rename(&disk, &offline).unwrap();
    std::os::unix::fs::symlink("missing.git", &disk).unwrap();
    assert_eq!(
        transport.read_device(&target).await,
        Err(TransportError::Changed)
    );
    fs::remove_file(&disk).unwrap();
    fake_gh::bare(f.dir.path(), "primary.git");
    assert_eq!(
        transport.push(&target, &saved.commit).await,
        Err(TransportError::Changed)
    );
    assert!(git(&disk, &["for-each-ref"]).is_empty());
}
