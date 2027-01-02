//! One job per sandboxed process. The signed daemon owns transfer pipes. The
//! signed identity helper may submit SSH branch probes. Neither job carries
//! local source paths or arbitrary command arguments.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const MAX_PACK: usize = meshed_core::git::PACK_LIMIT;
const MAX_OBJECTS: u32 = 1_000_000;
const MAX_HEADER: usize = 256 * 1024;
pub const MAX_MESSAGE: u64 = (MAX_PACK + MAX_HEADER) as u64;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    /// No source is present during credential verification or legacy detached recovery.
    pub source_revision: Option<u64>,
    pub repository_id: u64,
    pub generation: u64,
    pub url: String,
    pub target_ref: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub binding: Binding,
    pub operation: Operation,
    pub credential: Credential,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Credential {
    None,
    Https {
        authorization: String,
    },
    Ssh {
        #[serde(with = "bytes")]
        key: Vec<u8>,
        #[serde(with = "bytes")]
        known_hosts: Vec<u8>,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Probe,
    CheckEmpty,
    Fetch {
        expected_tip: String,
    },
    Push {
        previous_tip: Option<String>,
        tip: String,
        #[serde(skip)]
        pack: Vec<u8>,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub binding: Binding,
    pub tip: Option<String>,
    #[serde(skip)]
    pub pack: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Error {
    MissingPackage,
    HistoryCapacity,
    Unavailable,
    Invalid,
    Changed,
    Denied,
}

fn oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        && value.bytes().any(|c| c != b'0')
}

fn validate_pack_header(header: &[u8; 12]) -> Result<(), Error> {
    if &header[..4] != b"PACK" {
        return Err(Error::Invalid);
    }
    let version = u32::from_be_bytes(header[4..8].try_into().unwrap());
    let objects = u32::from_be_bytes(header[8..].try_into().unwrap());
    if !matches!(version, 2 | 3) || objects == 0 {
        return Err(Error::Invalid);
    }
    if objects > MAX_OBJECTS {
        return Err(Error::HistoryCapacity);
    }
    Ok(())
}

pub fn validate_pack(pack: &[u8]) -> Result<(), Error> {
    if pack.len() > MAX_PACK {
        return Err(Error::HistoryCapacity);
    }
    if pack.len() < 32 {
        return Err(Error::Invalid);
    }
    validate_pack_header(pack[..12].try_into().unwrap())
}

impl Job {
    fn validate(&self) -> Result<(), Error> {
        use meshed_core::{
            backup::transport::parse_remote_location, targets::validate_target_fields,
        };

        let b = &self.binding;
        let remote = parse_remote_location(&b.url).ok_or(Error::Invalid)?;
        if b.generation == 0
            || b.source_revision == Some(0)
            || !b.target_ref.starts_with("refs/heads/")
            || (b.source_revision.is_none()
                && matches!(
                    self.operation,
                    Operation::CheckEmpty | Operation::Push { .. }
                ))
        {
            return Err(Error::Invalid);
        }
        validate_target_fields("device", &b.url, &b.target_ref).map_err(|_| Error::Invalid)?;
        match (&self.credential, remote.ssh_login) {
            (Credential::None, None) => {}
            (Credential::Https { authorization }, None)
                if authorization.len() <= 8192
                    && authorization
                        .bytes()
                        .all(|c| c == b' ' || c.is_ascii_graphic())
                    && ["Basic ", "Bearer "].iter().any(|kind| {
                        authorization
                            .strip_prefix(kind)
                            .is_some_and(|v| !v.is_empty())
                    }) => {}
            (Credential::Ssh { key, known_hosts }, Some(_))
                if (1..=65536).contains(&key.len()) && (1..=65536).contains(&known_hosts.len()) => {
            }
            _ => return Err(Error::Invalid),
        }
        match &self.operation {
            Operation::Probe | Operation::CheckEmpty => Ok(()),
            Operation::Fetch { expected_tip } if oid(expected_tip) => Ok(()),
            Operation::Push {
                previous_tip,
                tip,
                pack,
            } if oid(tip)
                && previous_tip
                    .as_deref()
                    .is_none_or(|old| oid(old) && old.len() == tip.len()) =>
            {
                validate_pack(pack)
            }
            _ => Err(Error::Invalid),
        }
    }

    #[cfg(any(target_os = "macos", test))]
    fn check_reply(&self, reply: &Reply) -> Result<(), Error> {
        if self.binding != reply.binding || reply.tip.as_deref().is_some_and(|v| !oid(v)) {
            return Err(Error::Invalid);
        }
        match &self.operation {
            Operation::Fetch { expected_tip } if reply.tip.as_ref() == Some(expected_tip) => {
                validate_pack(&reply.pack)
            }
            Operation::Probe if reply.pack.is_empty() => Ok(()),
            Operation::CheckEmpty if reply.tip.is_none() && reply.pack.is_empty() => Ok(()),
            Operation::Push { tip, .. }
                if reply.tip.as_ref() == Some(tip) && reply.pack.is_empty() =>
            {
                Ok(())
            }
            _ => Err(Error::Invalid),
        }
    }
}

#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy)]
enum Parent {
    Daemon,
    Identity,
}

#[cfg(any(target_os = "macos", test))]
impl Parent {
    fn authorize(self, job: &Job) -> Result<(), Error> {
        match (self, &job.operation, &job.credential) {
            (Self::Daemon, _, _) => Ok(()),
            (Self::Identity, Operation::Probe, Credential::Ssh { .. })
                if job.binding.repository_id != 0 && job.binding.source_revision.is_none() =>
            {
                Ok(())
            }
            _ => Err(Error::Denied),
        }
    }
}

mod bytes {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(value: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(value))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let value = <&str>::deserialize(deserializer)?;
        if value.len() > 65536_usize.div_ceil(3) * 4 {
            return Err(D::Error::custom("encoded payload exceeds limit"));
        }
        STANDARD.decode(value).map_err(D::Error::custom)
    }
}

#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "macos")]
pub(crate) use macos::api_worker;
#[cfg(target_os = "macos")]
pub use macos::{bundled_grant, bundled_tool, run, worker};
#[cfg(not(target_os = "macos"))]
pub(crate) fn api_worker() -> Result<PathBuf, Error> {
    Err(Error::MissingPackage)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AppApiRequest {
    pub(crate) host: String,
    pub(crate) endpoint: String,
    pub(crate) token: String,
    pub(crate) generation: u64,
    pub(crate) body: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AppApiJob {
    pub(crate) github_app_api: AppApiRequest,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn app_http_command(tool: &std::path::Path) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(tool);
    cmd.env_clear().args([
        "-q",
        "--silent",
        "--include",
        "--fail-with-body",
        "--proto",
        "=https",
        "--no-location",
        "--noproxy",
        "*",
        "--max-time",
        "20",
        "--user-agent",
        "mesh-transfer",
        "--header",
        "@-",
        "--header",
        "Accept: application/vnd.github+json",
        "--header",
        "Content-Type: application/json",
    ]);
    cmd
}

#[cfg(any(target_os = "macos", test))]
impl AppApiRequest {
    fn allowed(&self, parent: Parent) -> bool {
        use meshed_core::backup::transport::remote_component as component;

        if self.generation == 0
            || !meshed_protocol::backup::github_host(&self.host)
            || !(1..=8192).contains(&self.token.len())
            || !self.token.bytes().all(|b| b.is_ascii_graphic())
            || self.endpoint.len() > 1024
        {
            return false;
        }
        let (path, query) = self
            .endpoint
            .split_once('?')
            .unwrap_or((&self.endpoint, ""));
        let parts: Vec<_> = path.split('/').collect();
        if let Some(body) = &self.body {
            if !query.is_empty() || body.len() > 4096 {
                return false;
            }
            let Ok(value) = serde_json::from_str::<meshed_protocol::StrictValue>(body) else {
                return false;
            };
            let Some(fields) = value.0.as_object() else {
                return false;
            };
            return match parts.as_slice() {
                ["", "app", "installations", id, "access_tokens"] if installation_id(id) => {
                    let Some(permissions) = fields.get("permissions").and_then(|v| v.as_object())
                    else {
                        return false;
                    };
                    if permissions.len() != 1 {
                        return false;
                    }
                    let is = |name, access| permissions.get(name).is_some_and(|v| v == access);
                    match fields.get("repository_ids") {
                        Some(repos) => {
                            matches!(parent, Parent::Daemon)
                                && fields.len() == 2
                                && is("contents", "write")
                                && repos.as_array().is_some_and(|ids| {
                                    ids.len() == 1 && ids[0].as_u64().is_some_and(|id| id != 0)
                                })
                        }
                        None => {
                            fields.len() == 1
                                && (is("metadata", "read")
                                    || is("members", "read")
                                    || (matches!(parent, Parent::Daemon)
                                        && is("administration", "write")))
                        }
                    }
                }
                ["", "orgs", owner, "repos"] if component(owner) => {
                    matches!(parent, Parent::Daemon)
                        && fields.len() == 3
                        && fields
                            .get("name")
                            .and_then(|v| v.as_str())
                            .is_some_and(component)
                        && value.0["private"] == true
                        && value.0["auto_init"] == false
                }
                _ => false,
            };
        }
        match parts.as_slice() {
            ["", "app", "installations", id] => query.is_empty() && installation_id(id),
            ["", "orgs", owner] => query.is_empty() && component(owner),
            ["", "orgs", owner, "members"] => {
                query == "role=admin&per_page=100" && component(owner)
            }
            ["", "repos", owner, repo] => query.is_empty() && component(owner) && component(repo),
            ["", "repos", owner, repo, "collaborators"] => {
                component(owner)
                    && component(repo)
                    && matches!(query, "per_page=100" | "affiliation=outside&per_page=100")
            }
            ["", "repos", owner, repo, "teams"] => {
                component(owner) && component(repo) && query == "per_page=100"
            }
            _ => false,
        }
    }
}

#[cfg(any(target_os = "macos", test))]
fn installation_id(id: &str) -> bool {
    !id.starts_with('0') && id.bytes().all(|b| b.is_ascii_digit()) && id.parse::<u64>().is_ok()
}

#[cfg(any(target_os = "macos", test))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApiRequest {
    host: String,
    endpoint: String,
    token: String,
    generation: u64,
    body: Option<String>,
}
#[cfg(any(target_os = "macos", test))]
impl ApiRequest {
    fn allowed(&self, parent: Parent) -> bool {
        let path = self.endpoint.split('?').next().unwrap_or_default();
        if self.generation == 0
            || !meshed_protocol::backup::github_host(&self.host)
            || !(1..=8192).contains(&self.token.len())
            || !self.token.bytes().all(|b| b.is_ascii_graphic())
            || self.endpoint.len() > 4096
            || !self.endpoint.bytes().all(|b| b.is_ascii_graphic())
            || path.contains("..")
            || path.contains("//")
            || path.contains('\\')
        {
            return false;
        }
        if let Some(body) = &self.body {
            return matches!(parent, Parent::Daemon)
                && (path == "/user/repos"
                    || matches!(path.split('/').collect::<Vec<_>>().as_slice(),["","orgs",owner,"repos"] if !owner.is_empty()))
                && serde_json::from_str::<serde_json::Value>(body)
                    .is_ok_and(|j| j["private"] == true);
        }
        path == "/user"
            || path.starts_with("/orgs/")
            || matches!(parent, Parent::Daemon)
                && (path.starts_with("/repos/")
                    || path.starts_with("/users/")
                    || path.starts_with("/user/"))
    }
}

#[cfg(not(target_os = "macos"))]
pub fn bundled_tool(_: &str) -> Result<PathBuf, Error> {
    Err(Error::MissingPackage)
}

#[cfg(not(target_os = "macos"))]
pub async fn run(job: Job) -> Result<Reply, Error> {
    job.validate()?;
    Err(Error::MissingPackage)
}

/// Pin local private Git operations before the daemon opens its state.
pub fn configure_local_git() -> Result<(), Error> {
    match bundled_tool("git") {
        Ok(git) => meshed_core::git::configure_private_git(git).map_err(|_| Error::Invalid),
        Err(Error::MissingPackage) => Ok(()),
        Err(error) => Err(error),
    }
}

/// Check the remote advertisement Git used to build the actual receive-pack
/// request. A normal push then requires the server to compare its old ref.
pub fn check_push_advertisement(input: &str, reference: &str, old: &str, new: &str) -> bool {
    let Some(line) = input.strip_suffix('\n') else {
        return false;
    };
    let mut fields = line.split(' ');
    fields.next() == Some(new)
        && fields.next() == Some(new)
        && fields.next() == Some(reference)
        && fields.next() == Some(old)
        && fields.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_api_accepts_exact_installation_and_metadata_requests_for_the_identity_helper() {
        let mut req = AppApiRequest {
            host: "team-one.ghe.com".into(),
            endpoint: "/app/installations/9007199254740993".into(),
            token: "fixture".into(),
            generation: 1,
            body: None,
        };
        assert!(req.allowed(Parent::Daemon));
        assert!(req.allowed(Parent::Identity));
        req.endpoint.push_str("/access_tokens");
        req.body = Some(r#"{"permissions":{"metadata":"read"}}"#.into());
        assert!(req.allowed(Parent::Identity));
        req.body = Some(
            r#"{"permissions":{"contents":"write"},"repository_ids":[9007199254740995]}"#.into(),
        );
        assert!(!req.allowed(Parent::Identity));
        assert!(req.allowed(Parent::Daemon));
        req.body = Some(r#"{"permissions":{"contents":"write"},"repository_ids":[1,2]}"#.into());
        assert!(!req.allowed(Parent::Daemon));
        req.endpoint = "/orgs/example/repos".into();
        req.body = Some(r#"{"name":"new","private":true,"auto_init":false}"#.into());
        assert!(req.allowed(Parent::Daemon));
        assert!(!req.allowed(Parent::Identity));
        req.body = Some(r#"{"name":"new","private":false,"auto_init":false}"#.into());
        assert!(!req.allowed(Parent::Daemon));
        req.body = None;
        for endpoint in [
            "https://api.evil.example/repos/o/r",
            "/repos/o/%2e%2e",
            "/repos/o/r/contents",
            "/repos/o/r/teams?per_page=100&redirect=other",
            "/repos/o/r#fragment",
        ] {
            req.endpoint = endpoint.into();
            assert!(!req.allowed(Parent::Daemon), "{endpoint}");
        }
        req.endpoint = "/repos/o/r/collaborators?affiliation=outside&per_page=100".into();
        assert!(req.allowed(Parent::Identity));
        req.host = "evil.example".into();
        assert!(!req.allowed(Parent::Daemon));
    }

    #[test]
    fn private_api_binds_host_and_separates_read_from_creation() {
        let mut req = ApiRequest {
            host: "github.com".into(),
            endpoint: "/user".into(),
            token: "test".into(),
            generation: 1,
            body: None,
        };
        assert!(req.allowed(Parent::Identity));
        req.endpoint = "/repos/o/r".into();
        assert!(req.allowed(Parent::Daemon));
        assert!(!req.allowed(Parent::Identity));
        req.endpoint = "/orgs/o/repos".into();
        req.body = Some(r#"{"private":true}"#.into());
        assert!(!req.allowed(Parent::Identity));
        assert!(req.allowed(Parent::Daemon));
        req.host = "unknown.example".into();
        assert!(!req.allowed(Parent::Daemon));
    }

    fn job(url: &str) -> Job {
        Job {
            binding: Binding {
                source_revision: Some(10),
                repository_id: 1,
                generation: 1,
                url: url.into(),
                target_ref: "refs/heads/main".into(),
            },
            operation: Operation::Probe,
            credential: Credential::None,
        }
    }

    #[test]
    fn rejects_external_programs_local_paths_and_credential_redirects() {
        for url in [
            "ext::curl https://example.com/o/r",
            "/tmp/checkout",
            "https://evil@example.com/o/r",
            "https://example.com/o/../r",
            "https://example.com/o/r?redirect=https://evil.example",
        ] {
            assert_eq!(job(url).validate(), Err(Error::Invalid), "{url}");
        }
        assert_eq!(job("https://example.com/o/r.git").validate(), Ok(()));
        let mut j = job("https://example.com/o/r");
        j.credential = Credential::Https {
            authorization: "Bearer token\r\nX-Header: value".into(),
        };
        assert_eq!(j.validate(), Err(Error::Invalid));
    }

    #[test]
    fn rejects_a_reply_for_the_wrong_source_revision_generation_or_pack() {
        let j = job("https://example.com/o/r");
        let mut reply = Reply {
            binding: j.binding.clone(),
            tip: Some("a".repeat(40)),
            pack: Vec::new(),
        };
        assert_eq!(j.check_reply(&reply), Ok(()));
        reply.binding.source_revision = Some(11);
        assert_eq!(j.check_reply(&reply), Err(Error::Invalid));
        reply.binding = j.binding.clone();
        reply.binding.generation += 1;
        assert_eq!(j.check_reply(&reply), Err(Error::Invalid));
        reply.binding = j.binding.clone();
        reply.pack = vec![0; 32];
        assert_eq!(j.check_reply(&reply), Err(Error::Invalid));
        assert_eq!(validate_pack(&reply.pack), Err(Error::Invalid));
    }

    #[test]
    fn identity_parent_can_only_probe_an_identified_ssh_repository() {
        let mut job = job("git@github.com:owner/repo.git");
        assert_eq!(Parent::Identity.authorize(&job), Err(Error::Denied));
        job.credential = Credential::Ssh {
            key: vec![1],
            known_hosts: vec![2],
        };
        assert_eq!(Parent::Identity.authorize(&job), Err(Error::Denied));
        job.binding.source_revision = None;
        assert_eq!(job.validate(), Ok(()));
        assert_eq!(Parent::Identity.authorize(&job), Ok(()));
        for operation in [
            Operation::CheckEmpty,
            Operation::Fetch {
                expected_tip: "a".repeat(40),
            },
            Operation::Push {
                previous_tip: None,
                tip: "b".repeat(40),
                pack: Vec::new(),
            },
        ] {
            job.operation = operation;
            assert_eq!(Parent::Identity.authorize(&job), Err(Error::Denied));
            assert_eq!(Parent::Daemon.authorize(&job), Ok(()));
        }
        job.operation = Operation::Probe;
        job.binding.repository_id = 0;
        assert_eq!(Parent::Identity.authorize(&job), Err(Error::Denied));
    }

    #[test]
    fn source_less_jobs_can_read_but_cannot_prepare_or_publish() {
        let mut job = job("https://example.com/o/r");
        job.binding.source_revision = None;
        assert_eq!(job.validate(), Ok(()));
        job.operation = Operation::Fetch {
            expected_tip: "a".repeat(40),
        };
        assert_eq!(job.validate(), Ok(()));
        job.operation = Operation::CheckEmpty;
        assert_eq!(job.validate(), Err(Error::Invalid));
        job.binding.source_revision = Some(0);
        assert_eq!(job.validate(), Err(Error::Invalid));
        job.binding.source_revision = Some(13);
        assert_eq!(job.validate(), Ok(()));
        let mut pack = vec![0; 32];
        pack[..12].copy_from_slice(b"PACK\x00\x00\x00\x02\x00\x00\x00\x01");
        job.operation = Operation::Push {
            previous_tip: None,
            tip: "a".repeat(40),
            pack,
        };
        assert_eq!(job.validate(), Ok(()));
        job.binding.source_revision = None;
        assert_eq!(job.validate(), Err(Error::Invalid));
    }

    #[test]
    fn bounds_pack_object_count_before_git_receives_it() {
        let mut pack = vec![0; 32];
        pack[..8].copy_from_slice(b"PACK\x00\x00\x00\x02");
        pack[8..12].copy_from_slice(&MAX_OBJECTS.to_be_bytes());
        assert_eq!(validate_pack(&pack), Ok(()));
        pack[8..12].copy_from_slice(&(MAX_OBJECTS + 1).to_be_bytes());
        assert_eq!(validate_pack(&pack), Err(Error::HistoryCapacity));
    }

    #[test]
    fn a_reviewed_push_accepts_only_one_matching_advertisement() {
        let tip = "a".repeat(40);
        let old = "b".repeat(40);
        let target = "refs/heads/main";
        let line = format!("{tip} {tip} {target} {old}\n");
        assert!(check_push_advertisement(&line, target, &old, &tip));
        assert!(!check_push_advertisement(
            &line,
            target,
            &"c".repeat(40),
            &tip
        ));
        assert!(!check_push_advertisement(
            &line.repeat(2),
            target,
            &old,
            &tip
        ));
    }
}
