//! Dedicated Git identities. No user Git configuration, login helper or SSH agent.
use super::*;
use std::io::{IsTerminal, Read, Write};

fn helper(_provider: &Provider) -> Result<PathBuf, BackupError> {
    #[cfg(test)]
    if let Some(dir) = &_provider.test_tools {
        return Ok(dir.join("mesh-identity"));
    }
    let exe = std::env::current_exe().map_err(|_| BackupError::Unavailable)?;
    let helper = exe.with_file_name("mesh-identity");
    let meta = helper
        .symlink_metadata()
        .map_err(|_| BackupError::Unavailable)?;
    if !meta.is_file()
        || meta.mode() & 0o022 != 0
        || meta.mode() & 0o111 == 0
        || (meta.uid() != 0 && meta.uid() != unsafe { libc::geteuid() })
    {
        return Err(BackupError::UnsafePath);
    }
    Ok(helper)
}

pub(super) fn policy(
    provider: &Provider,
    p: &Profile,
    location: &Location,
    grant: &Grant,
) -> Result<GitPolicy, BackupError> {
    let mut args = Vec::new();
    let mut env = Vec::new();
    match &grant.git {
        GitIdentity::Ssh { key_id, host_key } => {
            let dir = credentials::ssh_directory(&provider.identity_root, p, grant)?;
            ssh_setup::check_scope(&dir, p, location, None)?;
            let key = dir.join("ssh.key");
            let hosts = dir.join("known_hosts");
            credentials::pin(&key, key_id)?;
            credentials::pin(&hosts, host_key)?;
            let scope = serde_json::to_string(&(&provider.ssh, dir, key_id, host_key))
                .map_err(|_| BackupError::Invalid)?;
            env.push(("MESH_SSH_FILES".into(), scope.into()));
            env.push(("GIT_SSH_VARIANT".into(), "ssh".into()));
            // The transport adapter replaces this only after verifying both pins.
            env.push(("GIT_SSH_COMMAND".into(), "/usr/bin/false".into()));
            env.push(("GIT_ALLOW_PROTOCOL".into(), "ssh".into()));
        }
        GitIdentity::Https { .. } | GitIdentity::GithubHttps => {
            #[cfg(test)]
            if let Some(dir) = &provider.test_tools {
                env.push(("GIT_EXEC_PATH".into(), dir.into()));
            }
            let exe = shell_quote(&helper(provider)?)?;
            let scope = serde_json::to_string(&(p, location)).map_err(|_| BackupError::Invalid)?;
            env.push(("MESH_GIT_SCOPE".into(), scope.into()));
            env.push((
                "MESH_IDENTITY_ROOT".into(),
                provider.identity_root.as_os_str().to_owned(),
            ));
            env.push(("GIT_ALLOW_PROTOCOL".into(), "https".into()));
            args.extend([
                "-c".into(),
                "credential.useHttpPath=true".into(),
                "-c".into(),
                format!("credential.helper=!{exe}").into(),
            ]);
        }
    }
    Ok(GitPolicy {
        args,
        env,
        network: None,
    })
}

/// Extract credentials only for the already-reviewed worker job. The
/// transfer process sees these through its dedicated input pipe.
pub(super) async fn worker_credential(
    provider: &Provider,
    p: &Profile,
    grant: &Grant,
    location: &Location,
    repository_id: u64,
) -> Result<crate::isolation::Credential, BackupError> {
    use crate::isolation::Credential;
    use base64::{Engine, engine::general_purpose::STANDARD};
    validate_location(p, location)?;
    match &grant.git {
        GitIdentity::Ssh { key_id, host_key } => {
            let dir = credentials::ssh_directory(&provider.identity_root, p, grant)?;
            ssh_setup::check_scope(&dir, p, location, Some(repository_id))?;
            Ok(Credential::Ssh {
                key: credentials::pin(&dir.join("ssh.key"), key_id)?,
                known_hosts: credentials::pin(&dir.join("known_hosts"), host_key)?,
            })
        }
        GitIdentity::GithubHttps if matches!(grant.api, Some(GithubAuthority::App { .. })) => {
            let token = app::git_token(provider, p, grant, repository_id).await?;
            let authorization = STANDARD.encode(format!("x-access-token:{token}"));
            Ok(Credential::Https {
                authorization: format!("Basic {authorization}"),
            })
        }
        GitIdentity::GithubHttps
            if matches!(grant.api, Some(GithubAuthority::PrivateGh { .. })) =>
        {
            let token = private_gh::git_token(provider, p).await?;
            let Account::Github { login, .. } = &p.account else {
                return Err(BackupError::Invalid);
            };
            let authorization = STANDARD.encode(format!("{login}:{token}"));
            Ok(Credential::Https {
                authorization: format!("Basic {authorization}"),
            })
        }
        _ => Err(BackupError::Unsupported),
    }
}

fn exact_request(data: &str, location: &Location) -> Result<(), BackupError> {
    let (host, path) = location
        .url
        .strip_prefix("https://")
        .and_then(|v| v.split_once('/'))
        .ok_or(BackupError::Invalid)?;
    let mut expected =
        std::collections::BTreeMap::from([("protocol", "https"), ("host", host), ("path", path)]);
    for line in data.lines().take_while(|line| !line.is_empty()) {
        let (key, value) = line.split_once('=').ok_or(BackupError::Invalid)?;
        if matches!(key, "capability[]" | "wwwauth[]") {
            continue;
        }
        if expected.remove(key) != Some(value) {
            return Err(BackupError::IdentityMismatch);
        }
    }
    if expected.is_empty() {
        Ok(())
    } else {
        Err(BackupError::IdentityMismatch)
    }
}

fn service(p: &Profile, g: &Grant, location: &Location, id: &str) -> String {
    format!(
        "mesh.git/{}/{}/{}/{}",
        p.profile_id.0, g.generation, id, location.url
    )
}

async fn standard_token(
    provider: &Provider,
    scope: &str,
    name: &str,
) -> Result<String, BackupError> {
    #[cfg(target_os = "macos")]
    let command = {
        let mut cmd = credentials::command(Path::new("/usr/bin/security"));
        cmd.args(["find-generic-password", "-s", scope, "-a", name, "-w"]);
        cmd
    };
    #[cfg(not(target_os = "macos"))]
    let command = {
        let mut cmd = credentials::command(Path::new("/usr/bin/secret-tool"));
        cmd.args(["lookup", "service", scope, "account", name]);
        // A missing user bus disables this binding. Never open a personal Git helper.
        let runtime = PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() }));
        private_dir(&runtime)?;
        cmd.env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}/bus", runtime.display()),
        );
        cmd
    };
    let bytes = credentials::invoke(command, None, &provider.context()).await?;
    credentials::token_line(bytes)
}

// Called by the sibling credential binary. Return nothing for store/erase.
// All arguments and environment fields are nonsecret. Only Git sees the reply.
pub async fn credential_operation() -> Result<(), BackupError> {
    if std::io::stdin().is_terminal() || std::io::stdout().is_terminal() {
        return Err(BackupError::Invalid);
    }
    let mut data = String::new();
    std::io::stdin()
        .take(16385)
        .read_to_string(&mut data)
        .map_err(|_| BackupError::Invalid)?;
    if data.len() > 16384 {
        return Err(BackupError::Invalid);
    }
    let scope = std::env::var("MESH_GIT_SCOPE").map_err(|_| BackupError::Invalid)?;
    let (p, l): (Profile, Location) =
        serde_json::from_str(&scope).map_err(|_| BackupError::Invalid)?;
    validate_location(&p, &l)?;
    exact_request(&data, &l)?;
    let Transport::Isolated { ref grant } = p.transport else {
        return Err(BackupError::Invalid);
    };
    let root = std::env::var_os("MESH_IDENTITY_ROOT").ok_or(BackupError::Invalid)?;
    let provider = Provider::new(Path::new(&root));
    let (login, token) = match (&grant.git, &p.account) {
        (GitIdentity::Https { credential_id }, Account::Generic { name }) => (
            name.as_str(),
            standard_token(&provider, &service(&p, grant, &l, credential_id), name).await?,
        ),
        (GitIdentity::GithubHttps, Account::Github { login, .. }) => {
            let access = provider.inspect(&p, Some(&l)).await?;
            let id = access.repository_id.ok_or(BackupError::Unverified)?;
            if access.private != Some(true) {
                return Err(BackupError::AccessDenied);
            }
            if let Some(expected) = std::env::var_os("MESH_REPO_ID")
                && expected.to_str() != Some(id.to_string().as_str())
            {
                return Err(BackupError::IdentityMismatch);
            }
            if let Ok(data) = std::env::var("MESH_REVIEW") {
                let policy: AccessPolicy =
                    serde_json::from_str(&data).map_err(|_| BackupError::Invalid)?;
                if !policy.private
                    || (access.incomplete && !policy.incomplete)
                    || access.readers.iter().any(|r| !policy.readers.contains(r))
                {
                    return Err(BackupError::AccessDenied);
                }
            }
            match &grant.api {
                Some(GithubAuthority::App { .. }) => (
                    "x-access-token",
                    app::git_token(&provider, &p, grant, id).await?,
                ),
                Some(GithubAuthority::Container { .. }) => (
                    login.as_str(),
                    container_gh::git_token(&provider, &p, grant).await?,
                ),
                Some(GithubAuthority::PrivateGh { .. }) => {
                    (login.as_str(), private_gh::git_token(&provider, &p).await?)
                }
                None => return Err(BackupError::AccessDenied),
            }
        }
        _ => return Err(BackupError::Invalid),
    };
    writeln!(
        std::io::stdout().lock(),
        "username={login}\npassword={token}\n"
    )
    .map_err(|_| BackupError::Io)
}

#[cfg(test)]
#[path = "../../tests/provider/standard_git.rs"]
mod tests;
