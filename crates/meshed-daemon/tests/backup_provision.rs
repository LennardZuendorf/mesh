//! folder-backup/10 — one durable intent, at most one private creation.
mod common;
use common::fake_gh::{self, requests, respond};
use meshed_daemon::{
    activation::{BindingPermit, BindingPermits},
    provider::Provider,
    provision::Provisioner,
};
use meshed_protocol::{backup::*, *};
use serde_json::{Value, json};
use std::path::PathBuf;

const ID: &str = "0123456789abcdef0123456789abcdef";

struct Fixture {
    dir: tempfile::TempDir,
    ctx: PathBuf,
    profile: Profile,
    binding: Binding,
    permit: BindingPermit,
    endpoint: String,
}

impl Fixture {
    fn new() -> Self {
        let dir = fake_gh::storage();
        let ctx = dir.path().join("alex");
        std::fs::create_dir(&ctx).unwrap();
        fake_gh::install(dir.path());
        fake_gh::bare(dir.path(), "remote.git");
        fake_gh::ssh(dir.path());
        let profile = Profile {
            profile_id: ProfileId("archive".into()),
            revision: Revision(1),
            label: "Archive".into(),
            host: "example.test".into(),
            owner: "alex".into(),
            account: Account::Github {
                user_id: 1,
                owner_id: 1,
                login: "alex".into(),
                context: Some(ctx.display().to_string()),
            },
            transport: Transport::Ssh {
                agent: "/control/agent.sock".into(),
            },
            byte_limit: 1000,
        };
        let binding = Binding {
            binding_id: TargetId(ID.into()),
            source_id: RootId("source".into()),
            profile_id: profile.profile_id.clone(),
            profile_revision: profile.revision,
            revision: Revision(1),
            role: Role::Primary,
            location: Location {
                url: format!("git@example.test:alex/mesh-{ID}.git"),
            },
            owner: "alex".into(),
            access: AccessPolicy {
                private: true,
                reviewed: true,
                readers: vec!["alex".into()],
                incomplete: true,
            },
            remote_id: None,
            device_ref: "refs/heads/mesh-device".into(),
        };
        let permit = BindingPermits::default()
            .try_acquire(&binding.binding_id)
            .unwrap()
            .unwrap();
        let endpoint = format!("GET /repos/alex/mesh-{ID}");
        respond(&ctx, "GET /user", 200, json!({"login":"alex","id":1}));
        respond(&ctx, &endpoint, 404, json!({}));
        respond(&ctx, "POST /user/repos", 201, json!({"id":8}));
        Self {
            dir,
            ctx,
            profile,
            binding,
            permit,
            endpoint,
        }
    }
    fn meta(&self) -> Value {
        json!({"name":format!("mesh-{ID}"),"id":8,"owner":{"id":1,"login":"alex"},"private":true,"visibility":"private","ssh_url":self.binding.location.url})
    }
    fn after(&self, meta: Value) {
        respond(&self.ctx, &format!("AFTER {}", self.endpoint), 200, meta);
    }
    fn service(&self) -> Provisioner {
        let dir = self.dir.path();
        Provisioner::new(
            dir,
            Provider::with_tools(dir, &dir.join("gh"), &dir.join("ssh")),
        )
    }
    async fn attempt(&self) -> Result<(), BackupError> {
        self.service()
            .ensure(&self.profile, &self.binding, &self.permit, 19)
            .await
            .map(|_| ())
    }
    fn posts(&self) -> Vec<Value> {
        requests(&self.ctx)
            .into_iter()
            .filter(|v| v["method"] == "POST")
            .collect()
    }
    fn no_uploads(&self) {
        let requests =
            std::fs::read_to_string(self.dir.path().join("transport")).unwrap_or_default();
        assert_eq!(requests.lines().filter(|r| *r == "push").count(), 0);
    }
}

#[tokio::test]
async fn lost_create_reply() {
    let f = Fixture::new();
    respond(&f.ctx, "POST /user/repos", 0, json!({}));
    f.after(f.meta());
    assert_eq!(f.attempt().await, Err(BackupError::Unverified));
    assert_eq!(f.attempt().await, Err(BackupError::Unverified));
    assert_eq!(f.posts().len(), 1);
    f.no_uploads();
}

#[tokio::test]
async fn reconnect_requires_the_pinned_account_and_created_id() {
    let f = Fixture::new();
    respond(&f.ctx, "GET /user", 401, json!({}));
    assert_eq!(f.attempt().await, Err(BackupError::SignInRequired));
    respond(&f.ctx, "GET /user", 200, json!({"login":"alex","id":9}));
    assert_eq!(f.attempt().await, Err(BackupError::SignInRequired));
    assert!(f.posts().is_empty());
    respond(&f.ctx, "GET /user", 200, json!({"login":"alex","id":1}));
    respond(&f.ctx, &format!("AFTER {}", f.endpoint), 404, json!({}));
    assert_eq!(f.attempt().await, Err(BackupError::AccessDenied));
    let mut other = f.meta();
    other["id"] = json!(9);
    f.after(other);
    assert_eq!(f.attempt().await, Err(BackupError::IdentityMismatch));
    f.after(f.meta());
    f.attempt().await.unwrap();
    assert_eq!(f.posts().len(), 1);
    f.no_uploads();
}

#[tokio::test]
async fn wrong_owner_after_post() {
    let f = Fixture::new();
    let mut repo = f.meta();
    repo["owner"]["id"] = json!(4);
    f.after(repo);
    assert_eq!(f.attempt().await, Err(BackupError::IdentityMismatch));
    assert_eq!(f.posts().len(), 1);
    f.no_uploads();
}

#[tokio::test]
async fn non_private_result() {
    let f = Fixture::new();
    let mut repo = f.meta();
    repo["private"] = json!(false);
    f.after(repo);
    assert_eq!(f.attempt().await, Err(BackupError::Unverified));
    assert_eq!(f.posts().len(), 1);
    f.no_uploads();
}

#[tokio::test]
async fn existing_name() {
    let mut f = Fixture::new();
    respond(&f.ctx, &f.endpoint, 200, f.meta());
    assert_eq!(f.attempt().await, Err(BackupError::Collision));
    assert_eq!(f.posts().len(), 0);
    f.binding.remote_id = Some(8);
    f.attempt().await.unwrap();
    assert_eq!(f.posts().len(), 0);
    f.no_uploads();
}

#[tokio::test]
async fn id_saved_before_restart() {
    let f = Fixture::new();
    respond(&f.ctx, &format!("AFTER {}", f.endpoint), 503, json!({}));
    assert!(f.attempt().await.is_err());
    f.after(f.meta());
    f.attempt().await.unwrap();
    f.attempt().await.unwrap();
    assert_eq!(f.posts().len(), 1);
    assert_eq!(
        f.posts()[0]["body"],
        json!({"name":format!("mesh-{ID}"),"private":true,"auto_init":false})
    );
    f.no_uploads();
}

#[tokio::test]
async fn second_copy_denied() {
    let a = Fixture::new();
    a.after(a.meta());
    let mut b = Fixture::new();
    b.binding.role = Role::Copy;
    respond(&b.ctx, "POST /user/repos", 403, json!({}));
    a.attempt().await.unwrap();
    assert!(b.attempt().await.is_err());
    a.attempt().await.unwrap();
    assert!(b.attempt().await.is_err());
    assert_eq!(a.posts().len(), 1);
    assert_eq!(b.posts().len(), 1);
    a.no_uploads();
    b.no_uploads();
}

#[tokio::test]
async fn mismatched_permit_denies_all_requests() {
    let mut f = Fixture::new();
    f.binding.binding_id = TargetId("other".into());
    assert!(f.attempt().await.is_err());
    assert!(requests(&f.ctx).is_empty());
}

fn organization() -> Fixture {
    let mut f = Fixture::new();
    f.profile.owner = "company".into();
    if let Account::Github { owner_id, .. } = &mut f.profile.account {
        *owner_id = 22;
    }
    f.binding.owner = "company".into();
    f.binding.access.readers.push("company".into());
    f.binding.location.url = format!("git@example.test:company/mesh-{ID}.git");
    f.endpoint = format!("GET /repos/company/mesh-{ID}");
    respond(&f.ctx, &f.endpoint, 404, json!({}));
    respond(
        &f.ctx,
        "GET /orgs/company",
        200,
        json!({"login":"company","id":22}),
    );
    respond(&f.ctx, "POST /orgs/company/repos", 201, json!({"id":8}));
    let mut repo = f.meta();
    repo["owner"] = json!({"login":"company","id":22});
    f.after(repo);
    f
}

#[tokio::test]
async fn creation_accepts_inherited_members_but_blocks_an_outside_reader() {
    let mut f = organization();
    respond(
        &f.ctx,
        "GET /orgs/company",
        200,
        json!({"login":"company","id":22,"default_repository_permission":"read"}),
    );
    respond(
        &f.ctx,
        "GET /orgs/company/members?role=admin&per_page=100",
        200,
        json!([{"login":"alex"}]),
    );
    let all = format!("{}/collaborators?per_page=100", f.endpoint);
    let outside = format!(
        "{}/collaborators?affiliation=outside&per_page=100",
        f.endpoint
    );
    respond(
        &f.ctx,
        &all,
        200,
        json!([{"login":"member","role_name":"read"}]),
    );
    respond(&f.ctx, &outside, 200, json!([]));
    respond(
        &f.ctx,
        &format!("{}/teams?per_page=100", f.endpoint),
        200,
        json!([]),
    );
    let dir = f.dir.path();
    let provider = Provider::with_tools(dir, &dir.join("gh"), &dir.join("ssh"));
    let reviewed = provider
        .inspect_binding(&f.profile, &f.binding)
        .await
        .unwrap();
    assert!(reviewed.missing && reviewed.readers.contains(&"company members (read)".into()));
    f.binding.access.readers = reviewed.readers;
    f.attempt().await.unwrap();
    respond(
        &f.ctx,
        &outside,
        200,
        json!([{"login":"outsider","role_name":"read"}]),
    );
    assert_eq!(f.attempt().await, Err(BackupError::Unverified));
    // Unknown or absent base permissions require the full collaborator list.
    respond(&f.ctx, &outside, 200, json!([]));
    for role in [json!("none"), json!(null)] {
        respond(
            &f.ctx,
            "GET /orgs/company",
            200,
            json!({"login":"company","id":22,"default_repository_permission":role}),
        );
        assert_eq!(f.attempt().await, Err(BackupError::Unverified));
    }
    assert_eq!(f.posts().len(), 1);
    f.no_uploads();
}

#[tokio::test]
async fn organization_creation_and_account_switch() {
    let f = organization();
    respond(
        &f.ctx,
        "AFTER GET /user",
        200,
        json!({"login":"someone","id":4}),
    );
    assert_eq!(f.attempt().await, Err(BackupError::SignInRequired));
    assert_eq!(f.posts().len(), 1);
    assert_eq!(f.posts()[0]["endpoint"], "/orgs/company/repos");
    f.no_uploads();
}

#[tokio::test]
async fn confirmed_local_repository_cannot_be_substituted() {
    use meshed_daemon::{provider::local_user, provision::pin_local};
    use std::os::unix::fs::MetadataExt;
    let mut f = Fixture::new();
    let user = local_user().unwrap();
    f.profile.owner = user.clone();
    f.profile.host = "localhost".into();
    f.profile.transport = Transport::Local;
    f.profile.account = Account::Generic { name: user.clone() };
    f.binding.owner = user;
    let path = f.dir.path().join("remote.git");
    f.binding.location.url = path.display().to_string();
    assert!(f.attempt().await.is_err());
    let m = std::fs::metadata(&path).unwrap();
    pin_local(f.dir.path(), &f.binding, (m.dev(), m.ino()), &f.permit).unwrap();
    f.attempt().await.unwrap();
    std::fs::rename(&path, f.dir.path().join("old.git")).unwrap();
    fake_gh::bare(f.dir.path(), "remote.git");
    assert_eq!(f.attempt().await, Err(BackupError::IdentityMismatch));
    assert!(requests(&f.ctx).is_empty());
}

#[tokio::test]
async fn changed_visibility_or_new_readers_block_a_previously_ready_target() {
    let f = Fixture::new();
    f.after(f.meta());
    f.attempt().await.unwrap();
    let mut public = f.meta();
    public["visibility"] = json!("public");
    f.after(public);
    assert_eq!(f.attempt().await, Err(BackupError::Unverified));
    f.after(f.meta());
    respond(
        &f.ctx,
        &format!("{}/collaborators?per_page=100", f.endpoint),
        200,
        json!([{"login":"guest"}]),
    );
    assert_eq!(f.attempt().await, Err(BackupError::Unverified));
    assert_eq!(f.posts().len(), 1);
    f.no_uploads();
}

#[tokio::test]
async fn reviewed_binding_retries_transient_reader_and_repository_outages_without_creation() {
    let mut f = Fixture::new();
    f.binding.remote_id = Some(8);
    f.binding.access.incomplete = false;
    let collaborators = format!("{}/collaborators?per_page=100", f.endpoint);
    respond(&f.ctx, &f.endpoint, 200, f.meta());
    respond(&f.ctx, &collaborators, 200, json!([]));
    f.attempt().await.unwrap();

    respond(&f.ctx, &f.endpoint, 404, json!({}));
    assert_eq!(f.attempt().await, Err(BackupError::AccessDenied));
    respond(&f.ctx, &f.endpoint, 200, f.meta());
    f.attempt().await.unwrap();

    for code in [503, 403] {
        respond(&f.ctx, &collaborators, code, json!({}));
        assert_eq!(f.attempt().await, Err(BackupError::Unavailable));
        respond(&f.ctx, &collaborators, 200, json!([]));
        f.attempt().await.unwrap();
    }
    assert!(f.posts().is_empty());
    f.no_uploads();
}

#[tokio::test]
async fn transient_reader_error_cannot_authorize_incomplete_access_after_creation() {
    let f = Fixture::new();
    f.after(f.meta());
    let collaborators = format!("{}/collaborators?per_page=100", f.endpoint);
    respond(&f.ctx, &collaborators, 429, json!({}));
    assert_eq!(f.attempt().await, Err(BackupError::Unavailable));
    f.no_uploads();
    respond(&f.ctx, &collaborators, 200, json!([]));
    f.attempt().await.unwrap();
    assert_eq!(f.posts().len(), 1);
}

#[tokio::test]
async fn reviewed_profile_edit_resumes_created_repository_without_repeating_creation() {
    let mut f = Fixture::new();
    respond(&f.ctx, &format!("AFTER {}", f.endpoint), 503, json!({}));
    assert_eq!(f.attempt().await, Err(BackupError::Unavailable));
    assert_eq!(f.posts().len(), 1);
    f.after(f.meta());

    // The edit preview observed the durable creation's exact repository.
    f.profile.revision = Revision(2);
    f.profile.label = "Renamed archive".into();
    f.profile.byte_limit += 1;
    f.binding.profile_revision = f.profile.revision;
    f.binding.revision = Revision(2);
    let account = f.profile.account.clone();
    let before = requests(&f.ctx).len();
    for remote_id in [None, Some(99)] {
        f.binding.remote_id = remote_id;
        assert_eq!(f.attempt().await, Err(BackupError::IdentityMismatch));
    }
    f.binding.remote_id = Some(8);
    if let Account::Github { user_id, .. } = &mut f.profile.account {
        *user_id = 42;
    }
    assert_eq!(f.attempt().await, Err(BackupError::IdentityMismatch));
    assert_eq!(requests(&f.ctx).len(), before);
    f.profile.account = account;
    let mut replacement = f.meta();
    replacement["id"] = json!(9);
    f.after(replacement);
    assert_eq!(f.attempt().await, Err(BackupError::IdentityMismatch));
    // A replacement context must still authenticate the original account.
    let updated = f.dir.path().join("updated");
    std::fs::create_dir(&updated).unwrap();
    f.profile.revision = Revision(3);
    f.binding.profile_revision = f.profile.revision;
    f.binding.revision = Revision(3);
    if let Account::Github { context, .. } = &mut f.profile.account {
        *context = Some(updated.display().to_string());
    }
    respond(&updated, &f.endpoint, 200, f.meta());
    respond(&updated, "GET /user", 200, json!({"login":"alex","id":9}));
    assert_eq!(f.attempt().await, Err(BackupError::SignInRequired));
    respond(&updated, "GET /user", 200, json!({"login":"alex","id":1}));
    f.attempt().await.unwrap();
    f.attempt().await.unwrap();
    assert_eq!(f.posts().len(), 1);
    assert!(requests(&updated).iter().all(|v| v["method"] == "GET"));
    f.no_uploads();
}

#[tokio::test]
async fn export_before_first_verification_pins_created_repository() {
    use meshed_daemon::{
        backup::SourceRecord, history, recovery_export::record, registry::Registry,
    };
    let f = Fixture::new();
    // The POST succeeds but the first delivery cannot reach the new repository.
    respond(&f.ctx, &format!("AFTER {}", f.endpoint), 404, json!({}));
    assert_eq!(f.attempt().await, Err(BackupError::AccessDenied));
    assert_eq!(f.posts().len(), 1);
    let mut reg = Registry {
        revision: 19,
        ..Registry::default()
    };
    let source = &f.binding.source_id;
    reg.sources.insert(
        source.0.clone(),
        SourceRecord {
            source: Source {
                source_id: source.clone(),
                label: "Notes".into(),
                path: "/Notes".into(),
                mode: SourceMode::Backup,
                exclusions: vec![],
                paused: false,
            },
            dev: 1,
            ino: 2,
            common_dir: None,
        },
    );
    reg.profiles
        .insert(f.profile.profile_id.0.clone(), f.profile.clone());
    reg.bindings.insert(ID.into(), f.binding.clone());
    let dir = f.dir.path();
    let export = |reg: &Registry| record(reg, dir, source, &f.binding.binding_id);
    let r = export(&reg).unwrap();
    assert_eq!(r.binding.remote_id, Some(8));
    assert!(r.version.is_none());
    assert_ne!(r.binding.revision.0, reg.revision);
    assert_eq!(
        serde_json::to_value(&r).unwrap()["source_revision"],
        reg.revision
    );
    let mut replacement = f.meta();
    replacement["id"] = json!(9);
    f.after(replacement);
    let provider = Provider::with_tools(dir, &dir.join("gh"), &dir.join("ssh"));
    assert!(matches!(
        history::fetch(
            &provider,
            &r.profile,
            &r.binding,
            dir,
            None,
            Some(reg.revision)
        )
        .await,
        Err(BackupError::IdentityMismatch)
    ));
    f.attempt().await.unwrap_err();
    reg.bindings.get_mut(ID).unwrap().remote_id = Some(9);
    assert!(matches!(export(&reg), Err(BackupError::IdentityMismatch)));
    f.no_uploads();
}
