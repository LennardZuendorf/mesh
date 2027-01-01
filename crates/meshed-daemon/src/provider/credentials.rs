//! Validation of reviewed public grant references.
use super::*;

pub(super) fn digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(super) fn validate(p: &Profile, grant: &Grant, discovery: bool) -> Result<(), BackupError> {
    if grant.generation == 0 || !component(&p.profile_id.0) {
        return Err(BackupError::Invalid);
    }
    let github = github_host(&p.host) && matches!(p.account, Account::Github { .. });
    match (&p.account, &grant.api) {
        (Account::Generic { name }, None)
            if component(name)
                && remote_hostname(&p.host)
                    .is_some_and(|h| !h.eq_ignore_ascii_case("github.com"))
                && !grant.create => {}
        (
            Account::Github {
                user_id,
                owner_id,
                login,
                context: None,
            },
            Some(api),
        ) if github => {
            let principal = match api {
                GithubAuthority::App {
                    app_id,
                    installation_id,
                    signer_id,
                } if *app_id > 0 && digest(signer_id) => *installation_id,
                GithubAuthority::Container {
                    account_id,
                    session_id,
                } if p.host == "github.com" && digest(session_id) => *account_id,
                GithubAuthority::PrivateGh { account_id }
                    if matches!(grant.git, GitIdentity::GithubHttps) =>
                {
                    *account_id
                }
                _ => return Err(BackupError::Invalid),
            };
            if principal == 0
                || (*user_id != principal && !(*user_id == 0 && discovery))
                || (*owner_id == 0 && !discovery)
                || !(component(login) || (discovery && login.is_empty()))
            {
                return Err(BackupError::IdentityMismatch);
            }
        }
        _ => return Err(BackupError::Invalid),
    }
    match &grant.git {
        GitIdentity::GithubHttps if github => Ok(()),
        GitIdentity::Ssh { key_id, host_key } if digest(key_id) && digest(host_key) => Ok(()),
        GitIdentity::Https { credential_id } if !github && component(credential_id) => Ok(()),
        _ => Err(BackupError::Invalid),
    }
}

pub(super) fn directory(
    storage: &Path,
    p: &Profile,
    grant: &Grant,
) -> Result<PathBuf, BackupError> {
    if !component(&p.profile_id.0) || grant.generation == 0 {
        return Err(BackupError::Invalid);
    }
    let mut path = storage.to_owned();
    private_dir(storage).map_err(|_| BackupError::SignInRequired)?;
    for piece in ["identities", &p.profile_id.0, &grant.generation.to_string()] {
        path.push(piece);
        private_dir(&path).map_err(|_| BackupError::SignInRequired)?;
    }
    Ok(path)
}

pub(super) fn ssh_directory(
    storage: &Path,
    p: &Profile,
    grant: &Grant,
) -> Result<PathBuf, BackupError> {
    let dir = directory(storage, p, grant)?;
    let installed = dir.join("ssh");
    match installed.symlink_metadata() {
        Ok(_) => {
            private_dir(&installed)?;
            Ok(installed)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(dir),
        Err(_) => Err(BackupError::UnsafePath),
    }
}

pub(super) fn pin(path: &Path, digest: &str) -> Result<Vec<u8>, BackupError> {
    use meshed_core::backup::transport::{TransportError, pinned_bytes};
    pinned_bytes(path, digest).map_err(|e| match e {
        TransportError::Changed => BackupError::IdentityMismatch,
        TransportError::Invalid => BackupError::UnsafePath,
        _ => BackupError::SignInRequired,
    })
}

pub(super) fn command(bin: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.env_clear()
        .current_dir("/")
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/dev/null")
        .env("LC_ALL", "C");
    cmd
}

pub(super) async fn invoke(
    cmd: Command,
    input: Option<&[u8]>,
    ctx: &OperationContext,
) -> Result<Vec<u8>, BackupError> {
    let out = run_bounded(cmd, TIMEOUT, input, ctx)
        .await
        .map_err(|_| BackupError::Unavailable)?;
    if !out.status.success() {
        return Err(BackupError::SignInRequired);
    }
    Ok(out.stdout)
}

pub(super) fn valid_token(s: &str) -> bool {
    !s.is_empty() && s.len() <= 8192 && s.bytes().all(|b| b.is_ascii_graphic())
}

pub(super) fn token_line(bytes: Vec<u8>) -> Result<String, BackupError> {
    let s = String::from_utf8(bytes).map_err(|_| BackupError::Unverified)?;
    let v = s.strip_suffix('\n').unwrap_or(&s);
    if !valid_token(v) {
        return Err(BackupError::SignInRequired);
    }
    Ok(v.into())
}
