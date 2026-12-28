#![allow(dead_code)]
use meshed_daemon::{
    enrollment::Enrollment,
    ipc::{ActorContext, ClientGrants},
    ownership::Ownership,
    provider::{Provider, local_user},
    registry::{Registry, RegistryStore},
};
use meshed_protocol::{ClientId, Revision, backup::*};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

pub struct Fixture {
    pub dir: tempfile::TempDir,
    pub service: Enrollment,
    pub ctx: ActorContext,
}
pub fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("/usr/bin/git")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ALLOW_PROTOCOL", "file")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}
impl Fixture {
    pub fn new() -> Self {
        let dir = tempfile::tempdir_in(fs::canonicalize("/tmp").unwrap()).unwrap();
        let base = dir.path();
        for name in [
            "", "state", "logs", "runtime", "a/Notes", "b/Notes", "storage",
        ] {
            fs::create_dir_all(base.join(name)).unwrap();
            fs::set_permissions(base.join(name), fs::Permissions::from_mode(0o700)).unwrap();
        }
        let path = base.join("registry.json");
        let v2 = Registry::default();
        fs::write(&path, serde_json::to_vec(&v2).unwrap()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let mut v3 = v2.upgrade_v2().unwrap();
        v3.revision = 1;
        let name = local_user().unwrap();
        v3.profiles.insert(
            "disk".into(),
            Profile {
                profile_id: ProfileId("disk".into()),
                revision: Revision(1),
                label: "Disk".into(),
                host: "localhost".into(),
                owner: name.clone(),
                account: Account::Generic { name },
                transport: Transport::Local,
                byte_limit: 1024,
            },
        );
        RegistryStore::new(path.clone())
            .commit_backups(&v2, &v3)
            .unwrap();
        let owner = Ownership::new(
            base.join("state"),
            path,
            base.join("runtime"),
            base.join("logs"),
            None,
        )
        .unwrap();
        let service = Enrollment::new(owner, Provider::new(&base.join("state")));
        let ctx = ActorContext {
            client_id: ClientId("client".into()),
            grants: ClientGrants::NativeAdmin,
        };
        Self { dir, service, ctx }
    }
    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    pub fn destination(&self, name: &str, role: Role) -> Destination {
        let path = self.path("storage").join(name);
        git(
            &self.path("storage"),
            &["init", "--bare", "-b", "main", name],
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Destination {
            profile_id: ProfileId("disk".into()),
            role,
            location: Some(Location {
                url: path.to_str().unwrap().into(),
            }),
            reviewed: true,
        }
    }
    pub fn add(&self, name: &str) -> Change {
        Change::Add {
            label: "Notes".into(),
            path: self.path(name).join("Notes").to_str().unwrap().into(),
            exclusions: vec![],
            destinations: vec![self.destination(name, Role::Primary)],
        }
    }
}
