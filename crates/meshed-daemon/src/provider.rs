//! Read-only identity and access checks. Only the daemon chooses executable
//! paths, command arguments, helper policy and the private working directory.
use meshed_core::{
    GitRunner, OperationContext, OperationId, ProcessGitRunner,
    backup::transport::{parse_remote_location, remote_component as component, remote_hostname},
    git::run_bounded,
};
use meshed_protocol::{StrictValue, backup::*};
use serde_json::Value;
use std::{
    ffi::OsString,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

mod app;
mod container_gh;
mod credentials;
mod identity_owner;
pub(crate) mod private_gh;
mod ssh_setup;
mod standard_git;
mod transfer;
pub use transfer::ReviewedBranch;
pub(crate) use transfer::Transfer;

pub use container_gh::{guided_login, login};
pub use private_gh::private_gh_setup;
pub use ssh_setup::ssh_setup;
pub use standard_git::credential_operation;

const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Access {
    pub user_id: Option<u64>,
    pub login: String,
    pub owner: String,
    pub owner_id: Option<u64>,
    pub repository_id: Option<u64>,
    pub private: Option<bool>,
    pub readers: Vec<String>,
    pub incomplete: bool,
    pub transport: Transport,
    /// GET returned 404. This never proves creation permission or availability.
    pub missing: bool,
    /// Physical identity of private, explicitly selected local storage.
    pub identity: Option<(u64, u64)>,
}

#[derive(Clone)]
pub struct Provider {
    storage: PathBuf,
    identity_root: PathBuf,
    gh: Option<PathBuf>,
    ssh: PathBuf,
    git_exec_path: Option<PathBuf>,
    #[cfg(test)]
    test_tools: Option<PathBuf>,
    cancellation: CancellationToken,
}

/// Prefix Git arguments and environment for the isolated runner only.
#[derive(Clone)]
pub struct GitPolicy {
    pub network: Option<std::sync::Arc<dyn meshed_core::backup::transport::NetworkPort>>,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
}

fn absolute(path: &str) -> bool {
    path.starts_with('/')
        && path.len() <= 4096
        && !path.chars().any(char::is_control)
        && path[1..].split('/').all(|c| !matches!(c, "" | "." | ".."))
}

/// A label edit or token renewal can reuse the same grant. Changing a
/// principal, session, signer or capability requires a new reviewed generation.
pub(crate) fn replacing_grant(previous: &Profile, next: &Profile) -> Result<bool, BackupError> {
    let Transport::Isolated { grant } = &next.transport else {
        return if matches!(previous.transport, Transport::Isolated { .. }) {
            Err(BackupError::Conflict)
        } else {
            Ok(false)
        };
    };
    if previous.host != next.host
        || previous.owner != next.owner
        || previous.profile_id != next.profile_id
    {
        return Err(BackupError::Conflict);
    }
    match (&previous.account, &next.account) {
        (Account::Github { owner_id: old, .. }, Account::Github { owner_id: new, .. })
            if old == new => {}
        (Account::Generic { .. }, Account::Generic { .. }) => {}
        _ => return Err(BackupError::Conflict),
    }
    match &previous.transport {
        Transport::Local => Err(BackupError::Conflict),
        Transport::Isolated { grant: active }
            if active == grant && previous.account == next.account =>
        {
            Ok(false)
        }
        Transport::Isolated { grant: active } if grant.generation <= active.generation => {
            Err(BackupError::Conflict)
        }
        _ => Ok(true),
    }
}

pub fn validate_profile(p: &Profile) -> Result<(), BackupError> {
    validate_input(p, false)
}

fn validate_input(p: &Profile, discovery: bool) -> Result<(), BackupError> {
    let hostname = remote_hostname(&p.host).ok_or(BackupError::Invalid)?;
    if !component(&p.owner) || p.byte_limit == 0 || p.byte_limit != p.effective_byte_limit() {
        return Err(BackupError::Invalid);
    }
    if let Transport::Isolated { grant } = &p.transport {
        return credentials::validate(p, grant, discovery);
    }
    match &p.transport {
        Transport::Ssh { agent } if !absolute(agent) || agent.contains(['$', '%', '"', '\\']) => {
            return Err(BackupError::Invalid);
        }
        Transport::Local if p.host != "localhost" => return Err(BackupError::Invalid),
        _ => {}
    }
    match &p.account {
        Account::Github {
            user_id,
            owner_id,
            login,
            context,
        } if hostname == p.host
            && (discovery || (*user_id != 0 && *owner_id != 0))
            && (component(login) || (discovery && login.is_empty()))
            && context.as_deref().is_none_or(absolute)
            && matches!(p.transport, Transport::GithubCli | Transport::Ssh { .. }) =>
        {
            Ok(())
        }
        Account::Generic { name }
            if component(name)
                && !hostname.eq_ignore_ascii_case("github.com")
                && p.transport != Transport::GithubCli =>
        {
            Ok(())
        }
        _ => Err(BackupError::Invalid),
    }
}

pub(crate) fn repository_name<'a>(
    p: &Profile,
    location: &'a Location,
) -> Result<&'a str, BackupError> {
    let remote = parse_remote_location(&location.url).ok_or(BackupError::Invalid)?;
    if remote.host != p.host {
        return Err(BackupError::Invalid);
    }
    if matches!(p.account, Account::Github { .. })
        && remote
            .ssh_login
            .is_some_and(|login| login != p.github_ssh_login())
    {
        return Err(BackupError::Invalid);
    }
    match (&p.transport, remote.ssh_login, &p.account) {
        (
            Transport::Isolated {
                grant:
                    Grant {
                        git: GitIdentity::Ssh { .. },
                        ..
                    },
            },
            Some(_),
            Account::Github { .. },
        ) => {}
        (
            Transport::Isolated {
                grant:
                    Grant {
                        git: GitIdentity::GithubHttps | GitIdentity::Https { .. },
                        ..
                    },
            },
            None,
            _,
        )
        | (
            Transport::Isolated {
                grant:
                    Grant {
                        git: GitIdentity::Ssh { .. },
                        ..
                    },
            },
            Some("git"),
            _,
        )
        | (Transport::GithubCli | Transport::Https, None, _)
        | (Transport::Ssh { .. }, Some("git"), _) => {}
        (
            Transport::Ssh { .. }
            | Transport::Isolated {
                grant:
                    Grant {
                        git: GitIdentity::Ssh { .. },
                        ..
                    },
            },
            Some(login),
            Account::Generic { name },
        ) if name == login => {}
        _ => return Err(BackupError::Invalid),
    }
    // Generic Git paths can be filesystem paths. The reviewed binding
    // identifies the owner. GitHub verifies owner/repo.
    if matches!(p.account, Account::Generic { .. }) {
        return Ok(remote.path);
    }
    match remote.path.split_once('/') {
        Some((owner, name)) if owner == p.owner && !name.contains('/') => Ok(name),
        _ => Err(BackupError::Invalid),
    }
}

pub fn validate_location(p: &Profile, location: &Location) -> Result<(), BackupError> {
    validate_profile(p)?;
    if p.transport == Transport::Local {
        if !absolute(&location.url) {
            return Err(BackupError::Invalid);
        }
    } else {
        repository_name(p, location)?;
    }
    Ok(())
}

pub fn local_user() -> Result<String, BackupError> {
    meshed_core::backup::local_user().ok_or(BackupError::Unavailable)
}

// A disconnected disk can return. Retry the original location only,
// checking its reviewed device and inode before any transfer.
fn directory_error(error: std::io::Error) -> BackupError {
    use meshed_core::backup::transport::{TransportError, local_directory_error};
    if local_directory_error(error) == TransportError::Unavailable {
        BackupError::Unavailable
    } else {
        BackupError::UnsafePath
    }
}

fn private_dir(path: &Path) -> Result<fs::Metadata, BackupError> {
    let metadata = fs::symlink_metadata(path).map_err(directory_error)?;
    if !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
        || path.canonicalize().map_err(directory_error)? != path
    {
        return Err(BackupError::UnsafePath);
    }
    Ok(metadata)
}

pub(crate) fn local_repository(path: &Path) -> Result<(u64, u64), BackupError> {
    inspect_local(path, |member| fs::symlink_metadata(member))
}

fn inspect_local(
    path: &Path,
    lookup: impl Fn(&Path) -> std::io::Result<fs::Metadata>,
) -> Result<(u64, u64), BackupError> {
    private_dir(path.parent().ok_or(BackupError::UnsafePath)?)?;
    let info = private_dir(path)?;
    let layout = check_layout(path, lookup);
    // A missing member can mean the entire disk disappeared during the check.
    // Recheck the root before treating a broken layout as a permanent failure.
    let current = private_dir(path)?;
    if (current.dev(), current.ino()) != (info.dev(), info.ino()) {
        return Err(BackupError::IdentityMismatch);
    }
    layout?;
    Ok((info.dev(), info.ino()))
}

// Absence inside a present repository is a layout property. Device errors
// instead mean the layout could not be inspected and must be checked again.
fn layout_member(
    result: std::io::Result<fs::Metadata>,
) -> Result<Option<fs::Metadata>, BackupError> {
    match result {
        Ok(info) => Ok(Some(info)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(directory_error(e)),
    }
}

fn check_layout(
    path: &Path,
    lookup: impl Fn(&Path) -> std::io::Result<fs::Metadata>,
) -> Result<(), BackupError> {
    for (name, dir) in [
        ("HEAD", false),
        ("config", false),
        ("objects", true),
        ("refs", true),
    ] {
        let kind = layout_member(lookup(&path.join(name)))?
            .ok_or(BackupError::UnsafePath)?
            .file_type();
        if (dir && !kind.is_dir()) || (!dir && !kind.is_file()) {
            return Err(BackupError::UnsafePath);
        }
    }
    for name in ["commondir", "objects/info/alternates", "gitdir", ".git"] {
        if layout_member(lookup(&path.join(name)))?.is_some() {
            return Err(BackupError::UnsafePath);
        }
    }
    Ok(())
}

fn recheck_local(path: &Path, identity: (u64, u64)) -> Result<(), BackupError> {
    if local_repository(path)? != identity {
        return Err(BackupError::IdentityMismatch);
    }
    Ok(())
}

async fn probe_local(
    path: &Path,
    identity: (u64, u64),
    runner: &impl GitRunner,
    ctx: &OperationContext,
) -> Result<(), BackupError> {
    let result = runner
        .run(
            path,
            &[
                "rev-parse".into(),
                "--is-bare-repository".into(),
                "--show-object-format=storage".into(),
            ],
            TIMEOUT,
            None,
            &[],
            ctx,
        )
        .await;
    // Even a failed command can have raced a disconnection or replacement.
    recheck_local(path, identity)?;
    let output = result.map_err(|_| BackupError::Unavailable)?;
    if !output.status.success() {
        return Err(BackupError::Unavailable);
    }
    match output.stdout.as_slice() {
        b"true\nsha1\n" => Ok(()),
        b"true\nsha256\n" => Err(BackupError::Unsupported),
        _ => Err(BackupError::UnsafePath),
    }
}

fn shell_quote(path: &Path) -> Result<String, BackupError> {
    if !path.is_absolute() {
        return Err(BackupError::Invalid);
    }
    Ok(format!(
        "'{}'",
        path.to_str()
            .ok_or(BackupError::Invalid)?
            .replace('\'', "'\"'\"'")
    ))
}

fn github_directory(context: Option<&str>) -> Result<PathBuf, BackupError> {
    let dir = context
        .map(PathBuf::from)
        .filter(|d| d.is_absolute())
        .ok_or(BackupError::SignInRequired)?;
    let resolved = dir
        .canonicalize()
        .map_err(|_| BackupError::SignInRequired)?;
    if !resolved.is_dir() || !resolved.to_str().is_some_and(absolute) {
        return Err(BackupError::SignInRequired);
    }
    Ok(resolved)
}

fn github_environment(p: &Profile) -> Result<Vec<(OsString, OsString)>, BackupError> {
    let Account::Github { context, .. } = &p.account else {
        return Err(BackupError::Invalid);
    };
    let dir = github_directory(context.as_deref())?;
    // Discovery stores a canonical path. Never follow a replacement symlink
    // to another account's configuration after review.
    if context.as_deref().is_some_and(|s| Path::new(s) != dir) {
        return Err(BackupError::SignInRequired);
    }
    let env = vec![
        ("GH_CONFIG_DIR".into(), dir.into_os_string()),
        ("GH_PROMPT_DISABLED".into(), "1".into()),
        ("GH_NO_UPDATE_NOTIFIER".into(), "1".into()),
        ("GH_NO_EXTENSION_UPDATE_NOTIFIER".into(), "1".into()),
        ("GH_PAGER".into(), "cat".into()),
        ("NO_COLOR".into(), "1".into()),
    ];
    Ok(env)
}

impl Provider {
    pub fn new(storage: &Path) -> Self {
        Self {
            storage: storage.into(),
            identity_root: storage.into(),
            gh: None,
            ssh: "/usr/bin/ssh".into(),
            git_exec_path: None,
            #[cfg(test)]
            test_tools: None,
            cancellation: CancellationToken::new(),
        }
    }

    pub(crate) fn verified_ssh_ref(
        &self,
        profile: &Profile,
        location: &Location,
        repository_id: Option<u64>,
    ) -> Result<Option<String>, BackupError> {
        let Transport::Isolated { grant } = &profile.transport else {
            return Ok(None);
        };
        if !matches!(grant.git, GitIdentity::Ssh { .. }) {
            return Ok(None);
        }
        let dir = credentials::ssh_directory(&self.identity_root, profile, grant)?;
        ssh_setup::verified_ref(&dir, profile, location, repository_id)
    }

    fn check_ssh_ref(
        &self,
        profile: &Profile,
        location: &Location,
        repository_id: Option<u64>,
        target_ref: &str,
    ) -> Result<(), BackupError> {
        if self
            .verified_ssh_ref(profile, location, repository_id)?
            .is_some_and(|verified| verified != target_ref)
        {
            return Err(BackupError::IdentityMismatch);
        }
        Ok(())
    }

    fn requires_package(&self, p: &Profile) -> Result<bool, BackupError> {
        let Transport::Isolated { grant } = &p.transport else {
            return Ok(false);
        };
        if matches!(grant.api, Some(GithubAuthority::PrivateGh { .. })) {
            return Ok(true);
        }
        if !matches!(grant.git, GitIdentity::Ssh { .. }) {
            return Ok(false);
        }
        match credentials::ssh_directory(&self.identity_root, p, grant) {
            Ok(dir) => Ok(dir.file_name().is_some_and(|name| name == "ssh")),
            Err(BackupError::SignInRequired) => Ok(false),
            Err(error) => Err(error),
        }
    }

    // Keep v1 test adapters scoped to the reserved fixture domain. Neither
    // profile data nor PATH can select an executable or a host login.
    fn authorized(&self, p: &Profile) -> Result<(), BackupError> {
        if self.requires_package(p)? {
            transfer::package_policy(crate::isolation::bundled_tool("git"), true)?;
        }
        if matches!(p.transport, Transport::Local | Transport::Isolated { .. })
            || (self.gh.is_some() && remote_hostname(&p.host) == Some("example.test"))
        {
            return Ok(());
        }
        Err(BackupError::SignInRequired)
    }

    pub(crate) fn can_create(&self, p: &Profile) -> bool {
        self.authorized(p).is_ok()
            && matches!(p.account, Account::Github { .. })
            && match &p.transport {
                Transport::Isolated { grant } => grant.create && grant.api.is_some(),
                _ => self.gh.is_some(),
            }
    }

    pub fn with_tools(storage: &Path, gh: &Path, ssh: &Path) -> Self {
        Self {
            storage: storage.into(),
            identity_root: storage.into(),
            gh: Some(gh.into()),
            ssh: ssh.into(),
            git_exec_path: None,
            #[cfg(test)]
            test_tools: None,
            cancellation: CancellationToken::new(),
        }
    }

    /// Daemon-owned tool selection for disposable remote-helper fixtures.
    /// Never sourced from a profile, recovery record or inherited environment.
    pub fn with_git_exec_path(mut self, path: &Path) -> Self {
        self.git_exec_path = Some(path.to_owned());
        self
    }

    // Recovery may use explicitly selected signer storage. Keep all Git
    // work in the new private session, even on a machine without a registry.
    pub(crate) fn with_identity_root(mut self, root: &Path) -> Result<Self, BackupError> {
        private_dir(root)?;
        self.identity_root = root.to_path_buf();
        Ok(self)
    }

    pub fn with_cancellation(mut self, token: CancellationToken) -> Self {
        self.cancellation = token;
        self
    }

    fn context(&self) -> OperationContext {
        OperationContext {
            operation_id: OperationId("provider".into()),
            cancellation: self.cancellation.clone(),
        }
    }

    pub fn transport(&self, p: &Profile, location: &Location) -> Result<GitPolicy, BackupError> {
        self.authorized(p)?;
        if self.requires_package(p)? {
            return Err(BackupError::Unsupported);
        }
        validate_location(p, location)?;
        let mut args = vec![];
        let mut env = vec![];
        let protocol = match &p.transport {
            Transport::Isolated { grant } => return standard_git::policy(self, p, location, grant),
            Transport::Local => {
                check_local_user(p)?;
                local_repository(Path::new(&location.url))?;
                "file"
            }
            Transport::GithubCli => {
                let Account::Github { login, .. } = &p.account else {
                    return Err(BackupError::Invalid);
                };
                env = github_environment(p)?;
                let gh = shell_quote(self.gh.as_deref().ok_or(BackupError::SignInRequired)?)?;
                args.extend([
                    "-c".into(),
                    format!("credential.https://{}.username={login}", p.host).into(),
                    "-c".into(),
                    format!(
                        "credential.https://{}.helper=!{gh} auth git-credential",
                        p.host
                    )
                    .into(),
                ]);
                "https"
            }
            Transport::Https => {
                let Account::Generic { name } = &p.account else {
                    return Err(BackupError::Invalid);
                };
                let helper = if cfg!(target_os = "macos") {
                    "osxkeychain"
                } else {
                    "libsecret"
                };
                let path = self
                    .git_exec_path
                    .as_ref()
                    .ok_or(BackupError::SignInRequired)?;
                env.push(("GIT_EXEC_PATH".into(), path.into()));
                // Only Git talks to the existing store. Do not write, erase,
                // or let the caller supply a command or a helper name.
                let scope = format!("credential.https://{}", p.host);
                args.extend([
                    "-c".into(),
                    format!("{scope}.username={name}").into(),
                    "-c".into(),
                    format!("{scope}.helper=!f() {{ if test \"$1\" = get; then exec git credential-{helper} get; fi; }}; f").into(),
                ]);
                "https"
            }
            Transport::Ssh { agent } => {
                let ssh = shell_quote(&self.ssh)?;
                let socket = agent.replace('\'', "'\"'\"'");
                let command = format!(
                    "{ssh} -F /dev/null -o BatchMode=yes -o ConnectTimeout=10 -o StrictHostKeyChecking=yes -o UpdateHostKeys=no -o PreferredAuthentications=publickey -o IdentityFile=none -o 'IdentityAgent=\"{socket}\"'"
                );
                env.push(("GIT_SSH_VARIANT".into(), "ssh".into()));
                env.push(("GIT_SSH_COMMAND".into(), command.into()));
                env.push(("SSH_AUTH_SOCK".into(), agent.into()));
                "ssh"
            }
        };
        env.push(("GIT_ALLOW_PROTOCOL".into(), protocol.into()));
        Ok(GitPolicy {
            args,
            env,
            network: None,
        })
    }

    pub(crate) fn bound_policy(
        &self,
        p: &Profile,
        b: &Binding,
        id: Option<u64>,
        source_revision: Option<u64>,
    ) -> Result<GitPolicy, BackupError> {
        self.check_ssh_ref(p, &b.location, id, &b.device_ref)?;
        if transfer::packaged(self, p)? {
            validate_location(p, &b.location)?;
            let mut binding = b.clone();
            binding.remote_id = Some(id.ok_or(BackupError::Unverified)?);
            return Ok(GitPolicy {
                network: Some(std::sync::Arc::new(transfer::Network(
                    self.clone(),
                    p.clone(),
                    binding,
                    source_revision,
                ))),
                args: vec![],
                env: vec![],
            });
        }
        let mut policy = self.transport(p, &b.location)?;
        if let Transport::Isolated {
            grant:
                Grant {
                    git: GitIdentity::GithubHttps,
                    ..
                },
        } = &p.transport
        {
            let id = id.ok_or(BackupError::Unverified)?;
            policy
                .env
                .push(("MESH_REPO_ID".into(), id.to_string().into()));
            policy.env.push((
                "MESH_REVIEW".into(),
                serde_json::to_string(&b.access)
                    .map_err(|_| BackupError::Invalid)?
                    .into(),
            ));
        }
        Ok(policy)
    }

    async fn refs(
        &self,
        p: &Profile,
        location: &Location,
    ) -> Result<(bool, Option<(u64, u64)>), BackupError> {
        private_dir(&self.storage)?;
        let GitPolicy { mut args, env, .. } = self.transport(p, location)?;
        let runner = ProcessGitRunner::isolated();
        let ctx = self.context();
        let path = Path::new(&location.url);
        let identity = if p.transport == Transport::Local {
            let identity = local_repository(path)?;
            probe_local(path, identity, &runner, &ctx).await?;
            Some(identity)
        } else {
            None
        };
        let probe = Transfer::new(&self.storage).await?;
        let query = ["ls-remote".into(), "--".into(), location.url.clone().into()];
        if matches!(
            p.transport,
            Transport::Https
                | Transport::Isolated {
                    grant: Grant {
                        git: GitIdentity::Https { .. },
                        ..
                    }
                }
        ) {
            // A successful anonymous advertisement cannot prove authenticated
            // access. Require a challenge, then repeat with the selected helper.
            let anonymous = runner
                .run(&probe.path, &query, TIMEOUT, None, &env, &ctx)
                .await
                .map_err(|_| BackupError::Unavailable)?;
            if anonymous.status.success() {
                return Err(BackupError::Unverified);
            }
            use meshed_core::backup::transport::{TransportError, failure};
            if failure(&anonymous.stderr) != TransportError::Denied {
                return Err(BackupError::Unavailable);
            }
        }
        args.extend(query);
        let output =
            meshed_core::backup::transport::run_transport(&probe.path, &args, TIMEOUT, &env, &ctx)
                .await;
        if let Some(identity) = identity {
            recheck_local(path, identity)?;
        }
        let output = output.map_err(|_| BackupError::Unavailable)?;
        if !output.status.success() {
            use meshed_core::backup::transport::{TransportError, failure};
            return Err(match failure(&output.stderr) {
                TransportError::Denied => BackupError::AccessDenied,
                _ => BackupError::Unavailable,
            });
        }
        Ok((!output.stdout.is_empty(), identity))
    }

    pub async fn check_empty(
        &self,
        p: &Profile,
        location: &Location,
        target_ref: &str,
        source_revision: u64,
    ) -> Result<(), BackupError> {
        self.check_ssh_ref(p, location, None, target_ref)?;
        if transfer::packaged(self, p)? {
            return transfer::empty(self, p, location, target_ref, source_revision).await;
        }
        if self.refs(p, location).await?.0 {
            return Err(BackupError::NotEmpty);
        }
        Ok(())
    }

    async fn get(&self, p: &Profile, endpoint: &str) -> Result<Option<Value>, BackupError> {
        self.request(p, endpoint, None).await
    }

    /// The caller must have persisted the exact creation intent already.
    pub(crate) async fn create_private(&self, p: &Profile, name: &str) -> Result<u64, BackupError> {
        let Account::Github {
            user_id, owner_id, ..
        } = &p.account
        else {
            return Err(BackupError::Invalid);
        };
        if !self.can_create(p) {
            return Err(BackupError::AccessDenied);
        }
        let endpoint = if matches!(
            p.transport,
            Transport::Isolated {
                grant: Grant {
                    api: Some(GithubAuthority::App { .. }),
                    ..
                }
            }
        ) {
            format!("/orgs/{}/repos", p.owner)
        } else if user_id == owner_id {
            "/user/repos".into()
        } else {
            format!("/orgs/{}/repos", p.owner)
        };
        let body =
            serde_json::to_vec(&serde_json::json!({"name":name,"private":true,"auto_init":false}))
                .map_err(|_| BackupError::Invalid)?;
        let repo = self
            .request(p, &endpoint, Some(&body))
            .await?
            .ok_or(BackupError::Unverified)?;
        numeric_id(&repo)
    }

    async fn request(
        &self,
        p: &Profile,
        endpoint: &str,
        input: Option<&[u8]>,
    ) -> Result<Option<Value>, BackupError> {
        private_dir(&self.storage)?;
        self.authorized(p)?;
        if let Transport::Isolated { grant } = &p.transport {
            return match grant.api.as_ref().ok_or(BackupError::AccessDenied)? {
                GithubAuthority::App { .. } => app::request(self, p, grant, endpoint, input).await,
                GithubAuthority::Container { .. } => {
                    container_gh::request(self, p, grant, endpoint, input).await
                }
                GithubAuthority::PrivateGh { .. } => {
                    private_gh::request(self, p, grant, endpoint, input).await
                }
            };
        }
        let gh = self.gh.as_deref().ok_or(BackupError::SignInRequired)?;
        if !gh.is_absolute() {
            return Err(BackupError::Invalid);
        }
        let mut cmd = Command::new(gh);
        cmd.env_clear()
            .current_dir(&self.storage)
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .envs(github_environment(p)?)
            .args([
                "api",
                "--hostname",
                &p.host,
                "--method",
                if input.is_some() { "POST" } else { "GET" },
                "--include",
                endpoint,
            ]);
        if input.is_some() {
            cmd.args(["--input", "-"]);
        }
        let output = run_bounded(cmd, TIMEOUT, input, &self.context())
            .await
            .map_err(|_| BackupError::Unavailable)?;
        Self::decode_response(&output, input.is_some())
    }

    pub(crate) fn decode_response(
        output: &meshed_core::GitOutput,
        created: bool,
    ) -> Result<Option<Value>, BackupError> {
        let response = std::str::from_utf8(&output.stdout).map_err(|_| BackupError::Unverified)?;
        let (headers, body) = response
            .split_once("\r\n\r\n")
            .or_else(|| response.split_once("\n\n"))
            .ok_or(if output.status.success() {
                BackupError::Unverified
            } else if output
                .stderr
                .windows(b"gh auth login".len())
                .any(|s| s == b"gh auth login")
            {
                BackupError::SignInRequired
            } else {
                BackupError::Unavailable
            })?;
        let mut status = headers
            .lines()
            .next()
            .unwrap_or_default()
            .split_ascii_whitespace();
        if !status.next().is_some_and(|s| s.starts_with("HTTP/"))
            || (!created
                && headers.lines().any(|h| {
                    h.split_once(':')
                        .is_some_and(|(k, _)| k.eq_ignore_ascii_case("location"))
                }))
        {
            return Err(BackupError::Unverified);
        }
        let expected = if created { "201" } else { "200" };
        match status.next() {
            Some(code) if code == expected && output.status.success() => {
                serde_json::from_str::<StrictValue>(body)
                    .map(|v| Some(v.0))
                    .map_err(|_| BackupError::Unverified)
            }
            Some("401") => Err(BackupError::SignInRequired),
            Some("403") => Err(BackupError::AccessDenied),
            Some("404") if !output.status.success() => Ok(None),
            Some(code) if code.starts_with('5') || code == "429" => Err(BackupError::Unavailable),
            _ => Err(BackupError::Unverified),
        }
    }

    /// Fill an unpinned preview from the selected account. A supplied login
    /// or numeric identity is always a constraint, even on first discovery.
    pub async fn discover(&self, p: &Profile) -> Result<Profile, BackupError> {
        validate_input(p, true)?;
        self.authorized(p)?;
        let mut selected = p.clone();
        if !matches!(p.transport, Transport::Isolated { .. })
            && let Account::Github { context, .. } = &mut selected.account
        {
            let dir = github_directory(context.as_deref())?;
            *context = Some(
                dir.into_os_string()
                    .into_string()
                    .map_err(|_| BackupError::Invalid)?,
            );
        }
        self.read_profile(&selected, BackupError::IdentityMismatch)
            .await
            .map(|(profile, _)| profile)
    }

    /// An existing binding may be paused behind a different active login.
    /// Owner or repository drift still requires a storage review.
    pub(crate) async fn recheck_account(&self, p: &Profile) -> Result<(), BackupError> {
        validate_profile(p)?;
        self.read_profile(p, BackupError::SignInRequired)
            .await
            .map(|_| ())
    }

    async fn read_profile(
        &self,
        p: &Profile,
        wrong_login: BackupError,
    ) -> Result<(Profile, Option<Value>), BackupError> {
        self.authorized(p)?;
        if let Transport::Isolated { grant } = &p.transport
            && matches!(grant.api, Some(GithubAuthority::App { .. }))
        {
            return app::discover(self, p, grant).await;
        }
        let mut profile = p.clone();
        let Account::Github {
            user_id,
            owner_id,
            login,
            ..
        } = &mut profile.account
        else {
            if p.transport == Transport::Local {
                check_local_user(p)?;
            }
            return Ok((profile, None));
        };
        let user = self.get(p, "/user").await?.ok_or(BackupError::Unverified)?;
        let id = numeric_id(&user)?;
        if let Transport::Isolated { grant } = &p.transport
            && let Some(
                GithubAuthority::Container { account_id, .. }
                | GithubAuthority::PrivateGh { account_id },
            ) = grant.api
            && id != account_id
        {
            return Err(BackupError::IdentityMismatch);
        }
        let actual = user["login"]
            .as_str()
            .filter(|s| component(s))
            .ok_or(BackupError::Unverified)?;
        if (*user_id != 0 && *user_id != id) || (!login.is_empty() && login != actual) {
            return Err(wrong_login);
        }
        let (owner, organization) = if actual == p.owner {
            (id, None)
        } else {
            let org = self
                .get(p, &format!("/orgs/{}", p.owner))
                .await?
                .ok_or(BackupError::Unverified)?;
            let org_id = numeric_id(&org)?;
            if org_id == id || org["login"] != p.owner {
                return Err(BackupError::IdentityMismatch);
            }
            (org_id, Some(org))
        };
        if *owner_id != 0 && *owner_id != owner {
            return Err(BackupError::IdentityMismatch);
        }
        *user_id = id;
        *owner_id = owner;
        *login = actual.to_owned();
        Ok((profile, organization))
    }

    // At most one page per source of evidence. A full page may have a
    // successor. Unknown or partially disclosed access must stay visible.
    async fn reader_page(
        &self,
        p: &Profile,
        path: &str,
        teams: bool,
        access: &mut Access,
    ) -> Result<(), BackupError> {
        let delimiter = if path.contains('?') { '&' } else { '?' };
        let result = self.get(p, &format!("{path}{delimiter}per_page=100")).await;
        let page = match result {
            Ok(Some(Value::Array(entries))) => entries,
            Err(e @ (BackupError::SignInRequired | BackupError::Unavailable)) => return Err(e),
            _ => {
                access.incomplete = true;
                return Ok(());
            }
        };
        access.incomplete |= page.len() >= 100;
        for entry in page.iter().take(100) {
            let field = if teams { "slug" } else { "login" };
            if let Some(name) = entry[field].as_str().filter(|s| component(s)) {
                access.readers.push(if teams {
                    format!("team {}/{name}", p.owner)
                } else {
                    name.to_owned()
                });
            } else {
                access.incomplete = true;
            }
        }
        access.readers.sort_unstable();
        access.readers.dedup();
        Ok(())
    }

    pub async fn inspect(
        &self,
        p: &Profile,
        location: Option<&Location>,
    ) -> Result<Access, BackupError> {
        self.inspect_access(p, location, None).await
    }

    pub async fn inspect_binding(&self, p: &Profile, b: &Binding) -> Result<Access, BackupError> {
        if b.profile_id != p.profile_id || b.profile_revision != p.revision || b.owner != p.owner {
            return Err(BackupError::IdentityMismatch);
        }
        self.check_ssh_ref(p, &b.location, b.remote_id, &b.device_ref)?;
        let access = self
            .inspect_access(p, Some(&b.location), Some(&b.access))
            .await?;
        self.check_ssh_ref(p, &b.location, access.repository_id, &b.device_ref)?;
        if b.remote_id.is_some() && access.missing {
            return Err(BackupError::AccessDenied);
        }
        if b.remote_id.is_some() && access.repository_id != b.remote_id {
            return Err(BackupError::IdentityMismatch);
        }
        Ok(access)
    }

    async fn inspect_access(
        &self,
        p: &Profile,
        location: Option<&Location>,
        policy: Option<&AccessPolicy>,
    ) -> Result<Access, BackupError> {
        validate_profile(p)?;
        if let Some(l) = location {
            validate_location(p, l)?;
        }
        self.authorized(p)?;
        let mut access = Access {
            user_id: None,
            owner: p.owner.clone(),
            login: String::new(),
            owner_id: None,
            repository_id: None,
            private: None,
            readers: vec![],
            incomplete: true,
            transport: p.transport.clone(),
            missing: false,
            identity: None,
        };
        let (user_id, owner_id, login) = match &p.account {
            Account::Generic { name } => {
                if p.transport == Transport::Local {
                    check_local_user(p)?;
                }
                access.login = name.clone();
                if let Some(location) = location {
                    let policy = policy
                        .filter(|policy| policy.reviewed)
                        .ok_or(BackupError::Unverified)?;
                    access.readers = policy.readers.clone();
                    access.identity = self.refs(p, location).await?.1;
                }
                return Ok(access);
            }
            Account::Github {
                user_id,
                owner_id,
                login,
                ..
            } => (*user_id, *owner_id, login),
        };
        let wrong_login = if policy.is_some() {
            BackupError::SignInRequired
        } else {
            BackupError::IdentityMismatch
        };
        let (_, org) = self.read_profile(p, wrong_login).await?;
        access.user_id = Some(user_id);
        access.login = login.clone();
        access.owner_id = Some(owner_id);
        access.readers.push(p.owner.clone());
        access.incomplete = location.is_none();
        let mut members_have_access = false;
        let organization = org.is_some();
        if let Some(org) = org {
            access.readers.push(login.clone());
            match org["default_repository_permission"].as_str() {
                Some("none") => {}
                Some(role @ ("read" | "write" | "admin")) => {
                    members_have_access = true;
                    access.readers.push(format!("{} members ({role})", p.owner));
                }
                _ => access.incomplete = true,
            }
            self.reader_page(
                p,
                &format!("/orgs/{}/members?role=admin", p.owner),
                false,
                &mut access,
            )
            .await?;
        }
        if let Some(location) = location {
            let name = repository_name(p, location)?;
            let endpoint = format!("/repos/{}/{name}", p.owner);
            let Some(repo) = self.get(p, &endpoint).await? else {
                access.missing = true;
                access.incomplete = true;
                return Ok(access);
            };
            if numeric_id(&repo["owner"])? != owner_id || repo["owner"]["login"] != p.owner {
                return Err(BackupError::IdentityMismatch);
            }
            let field = if matches!(
                p.transport,
                Transport::GithubCli
                    | Transport::Isolated {
                        grant: Grant {
                            git: GitIdentity::GithubHttps,
                            ..
                        }
                    }
            ) {
                "clone_url"
            } else {
                "ssh_url"
            };
            if repo["name"] != name || repo[field] != location.url {
                return Err(BackupError::IdentityMismatch);
            }
            if repo["private"] != true || repo["visibility"] != "private" {
                return Err(BackupError::Unverified);
            }
            access.repository_id = Some(numeric_id(&repo)?);
            access.private = Some(true);
            // GitHub's full list includes inherited readers. When the verified
            // base permission already covers members, ask for outsiders only.
            // A collaborator's role alone cannot establish membership.
            let collaborators = if members_have_access {
                format!("{endpoint}/collaborators?affiliation=outside")
            } else {
                format!("{endpoint}/collaborators")
            };
            self.reader_page(p, &collaborators, false, &mut access)
                .await?;
            if organization {
                self.reader_page(p, &format!("{endpoint}/teams"), true, &mut access)
                    .await?;
            }
        }
        Ok(access)
    }
}

fn check_local_user(p: &Profile) -> Result<(), BackupError> {
    let user = local_user()?;
    if !matches!(&p.account, Account::Generic { name } if *name == user && p.owner == user) {
        return Err(BackupError::IdentityMismatch);
    }
    Ok(())
}
fn numeric_id(value: &Value) -> Result<u64, BackupError> {
    value["id"]
        .as_u64()
        .filter(|id| *id != 0)
        .ok_or(BackupError::Unverified)
}

#[cfg(test)]
#[path = "../tests/provider/device.rs"]
mod device_tests;

#[cfg(test)]
#[path = "../tests/provider/mixed.rs"]
mod mixed;
