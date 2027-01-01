use super::*;
use base64::{Engine, engine::general_purpose};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::CString,
    io::Write,
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
        },
    },
    time::{SystemTime, UNIX_EPOCH},
};

const RECEIPT_SECONDS: u64 = 300;
const KEY_LIMIT: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SshSetup {
    pub profile: Profile,
    pub location: Location,
    pub branch: String,
    pub repository_id: u64,
    pub host_public_key: String,
    pub host_fingerprint: String,
    pub import_fingerprint: Option<String>,
    #[serde(default)]
    pub scope: SshKeyScope,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SshKeyScope {
    #[default]
    DeployKey,
    AccountKey,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SshPublic {
    pub setup: SshSetup,
    pub public_key: String,
    pub fingerprint: String,
}

pub(super) fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn public_parts(value: &str) -> Result<(&str, &str, String), BackupError> {
    let (kind, encoded) = value.split_once(' ').ok_or(BackupError::Invalid)?;
    if !matches!(
        kind,
        "ssh-ed25519"
            | "ssh-rsa"
            | "ecdsa-sha2-nistp256"
            | "ecdsa-sha2-nistp384"
            | "ecdsa-sha2-nistp521"
    ) || encoded.len() > 8192
    {
        return Err(BackupError::Invalid);
    }
    let bytes = general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| BackupError::Invalid)?;
    let len = (kind.len() as u32).to_be_bytes();
    if !bytes.starts_with(&len) || bytes.get(4..4 + kind.len()) != Some(kind.as_bytes()) {
        return Err(BackupError::Invalid);
    }
    Ok((
        kind,
        encoded,
        format!(
            "SHA256:{}",
            general_purpose::STANDARD_NO_PAD.encode(Sha256::digest(&bytes))
        ),
    ))
}

fn fingerprint(value: &str) -> bool {
    value.strip_prefix("SHA256:").is_some_and(|digest| {
        general_purpose::STANDARD_NO_PAD
            .decode(digest)
            .is_ok_and(|bytes| bytes.len() == 32)
    })
}

impl SshSetup {
    fn grant(&self) -> Result<&Grant, BackupError> {
        let Transport::Isolated { grant } = &self.profile.transport else {
            return Err(BackupError::Invalid);
        };
        if !matches!(grant.git, GitIdentity::Ssh { .. })
            || !matches!(grant.api, Some(GithubAuthority::App { .. }))
            || self.repository_id == 0
            || self
                .import_fingerprint
                .as_deref()
                .is_some_and(|pin| !fingerprint(pin))
        {
            return Err(BackupError::Invalid);
        }
        validate_location(&self.profile, &self.location)?;
        meshed_core::targets::validate_target_fields("ssh-setup", &self.location.url, &self.branch)
            .map_err(|_| BackupError::Invalid)?;
        Ok(grant)
    }

    fn known_hosts(&self) -> Result<String, BackupError> {
        self.grant()?;
        let (kind, key, fingerprint) = public_parts(&self.host_public_key)?;
        if fingerprint != self.host_fingerprint {
            return Err(BackupError::IdentityMismatch);
        }
        // validate_location binds the entire authority, including any port.
        let authority = match self.profile.host.split_once(':') {
            Some((host, port)) => format!("[{host}]:{port}"),
            None => self.profile.host.clone(),
        };
        Ok(format!("{authority} {kind} {key}\n"))
    }

    fn staged_scope(&self) -> Self {
        let mut scope = self.clone();
        if let Transport::Isolated { grant } = &mut scope.profile.transport {
            grant.git = GitIdentity::Ssh {
                key_id: "0".repeat(64),
                host_key: "0".repeat(64),
            };
        }
        scope
    }
}

pub(super) fn now() -> Result<u64, BackupError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|time| time.as_secs())
        .map_err(|_| BackupError::Unavailable)
}

fn preview_token(state: &Path, setup: &SshSetup, expires: u64) -> Result<String, BackupError> {
    let info = private_dir(state)?;
    let scope = serde_json::to_vec(&(
        "ssh-prepare",
        info.uid(),
        info.dev(),
        info.ino(),
        setup.staged_scope(),
        expires,
    ))
    .map_err(|_| BackupError::Invalid)?;
    Ok(format!("{expires}.{}", sha256(&scope)))
}

fn validate_confirmation(
    state: &Path,
    setup: &SshSetup,
    approval: &str,
) -> Result<(), BackupError> {
    let expires: u64 = approval
        .split_once('.')
        .and_then(|(v, _)| v.parse().ok())
        .ok_or(BackupError::Stale)?;
    let instant = now()?;
    if expires < instant
        || expires > instant + RECEIPT_SECONDS
        || approval != preview_token(state, setup, expires)?
    {
        return Err(BackupError::Stale);
    }
    Ok(())
}

fn private_directory(path: &Path) -> Result<(), BackupError> {
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700);
    match builder.create(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(BackupError::Io),
    }
    private_dir(path).map(|_| ())
}

fn keygen() -> Result<PathBuf, BackupError> {
    crate::isolation::bundled_tool("ssh-keygen").map_err(package_error)
}

fn package_error(error: crate::isolation::Error) -> BackupError {
    match error {
        crate::isolation::Error::MissingPackage => BackupError::Unsupported,
        _ => BackupError::UnsafePath,
    }
}

pub(super) fn protected_input(fd: RawFd) -> Result<Vec<u8>, BackupError> {
    if fd < 3 || unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        return Err(BackupError::Invalid);
    }
    // A caller supplies an already selected file. The helper never resolves
    // an import path, searches ~/.ssh, or reads key bytes from stdin.
    let fd = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if fd < 0 {
        return Err(BackupError::UnsafePath);
    }
    let file = unsafe { fs::File::from_raw_fd(fd) };
    let allowed = |m: &fs::Metadata| {
        m.is_file()
            && m.uid() == unsafe { libc::geteuid() }
            && m.mode() & 0o077 == 0
            && m.nlink() == 1
            && (1..=KEY_LIMIT).contains(&m.len())
    };
    let meta = file.metadata().map_err(|_| BackupError::UnsafePath)?;
    if !allowed(&meta) || unsafe { libc::lseek(file.as_raw_fd(), 0, libc::SEEK_CUR) } != 0 {
        return Err(BackupError::UnsafePath);
    }
    let key = meshed_core::config::read_bounded(&file, KEY_LIMIT as usize)
        .map_err(|_| BackupError::Invalid)?;
    let current = file.metadata().map_err(|_| BackupError::UnsafePath)?;
    if !allowed(&current)
        || meta.len() != current.len()
        || meta.modified().ok() != current.modified().ok()
    {
        return Err(BackupError::IdentityMismatch);
    }
    Ok(key)
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), BackupError> {
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| file.write_all(bytes).and_then(|()| file.sync_all()))
        .map_err(|_| BackupError::Io)
}

async fn public_key(
    keygen: &Path,
    key: &Path,
    ctx: &OperationContext,
) -> Result<(String, String), BackupError> {
    let mut cmd = credentials::command(keygen);
    cmd.args(["-y", "-P", "", "-f"]).arg(key);
    let bytes = credentials::invoke(cmd, None, ctx).await?;
    let value = std::str::from_utf8(&bytes).map_err(|_| BackupError::Unverified)?;
    let value = value.strip_suffix('\n').ok_or(BackupError::Unverified)?;
    if value.contains(['\n', '\r']) {
        return Err(BackupError::Unverified);
    }
    let (kind, key_and_comment) = value.split_once(' ').ok_or(BackupError::Unverified)?;
    let base64 = key_and_comment
        .split(' ')
        .next()
        .ok_or(BackupError::Unverified)?;
    let public = format!("{kind} {base64}");
    let (_, _, fingerprint) = public_parts(&public)?;
    Ok((public, fingerprint))
}

fn identity_path(state: &Path, setup: &SshSetup) -> Result<PathBuf, BackupError> {
    let generation = credentials::directory(state, &setup.profile, setup.grant()?)?;
    let target = generation.join("ssh");
    private_dir(&target)?;
    Ok(target)
}

fn load(state: &Path, setup: &SshSetup) -> Result<SshPublic, BackupError> {
    let dir = identity_path(state, setup)?;
    let saved: SshPublic =
        crate::backup::read_record(&dir.join("ssh-setup.json"))?.ok_or(BackupError::Unverified)?;
    if saved.setup.staged_scope() != setup.staged_scope() {
        return Err(BackupError::IdentityMismatch);
    }
    let reviewed = &setup.grant()?.git;
    let pending = &setup.staged_scope().grant()?.git.clone();
    if reviewed != pending && reviewed != &saved.setup.grant()?.git {
        return Err(BackupError::IdentityMismatch);
    }
    let GitIdentity::Ssh { key_id, host_key } = &saved.setup.grant()?.git else {
        return Err(BackupError::Invalid);
    };
    credentials::pin(&dir.join("ssh.key"), key_id)?;
    let hosts = credentials::pin(&dir.join("known_hosts"), host_key)?;
    if hosts != setup.known_hosts()?.as_bytes()
        || public_parts(&saved.public_key)?.2 != saved.fingerprint
        || setup
            .import_fingerprint
            .as_ref()
            .is_some_and(|pin| pin != &saved.fingerprint)
    {
        return Err(BackupError::IdentityMismatch);
    }
    Ok(saved)
}

fn publish(dir: &fs::File, staging: &Path) -> Result<(), BackupError> {
    let name = staging.file_name().ok_or(BackupError::UnsafePath)?;
    let source = CString::new(name.as_bytes()).map_err(|_| BackupError::UnsafePath)?;
    let fd = dir.as_raw_fd();
    #[cfg(target_os = "macos")]
    let status =
        unsafe { libc::renameatx_np(fd, source.as_ptr(), fd, c"ssh".as_ptr(), libc::RENAME_EXCL) };
    #[cfg(target_os = "linux")]
    let status = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            fd,
            source.as_ptr(),
            fd,
            c"ssh".as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if status != 0 {
        return Err(match std::io::Error::last_os_error().kind() {
            std::io::ErrorKind::AlreadyExists => BackupError::Conflict,
            _ => BackupError::Io,
        });
    }
    dir.sync_all().map_err(|_| BackupError::Io)
}

async fn prepare(
    state: &Path,
    setup: &SshSetup,
    import: Option<RawFd>,
    approval: &str,
    keygen: &Path,
) -> Result<SshPublic, BackupError> {
    let known = setup.known_hosts()?;
    validate_confirmation(state, setup, approval)?;
    if import.is_some() != setup.import_fingerprint.is_some() {
        return Err(BackupError::Invalid);
    }
    let identities = state.join("identities");
    private_directory(&identities)?;
    let parent = identities.join(&setup.profile.profile_id.0);
    private_directory(&parent)?;
    let generation = parent.join(setup.grant()?.generation.to_string());
    private_directory(&generation)?;
    let dest = generation.join("ssh");
    match dest.symlink_metadata() {
        Ok(_) => return load(state, setup),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(BackupError::Io),
    }
    if setup.grant()?.git != setup.staged_scope().grant()?.git {
        return Err(BackupError::IdentityMismatch);
    }

    let scratch = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(&generation)
        .map_err(|_| BackupError::Io)?;
    let key = scratch.path().join("ssh.key");
    let provider = Provider::new(state);
    let ctx = provider.context();
    if let Some(fd) = import {
        if fs::File::open("/dev/tty").is_err() {
            return Err(BackupError::Invalid);
        }
        write_private(&key, &protected_input(fd)?)?;
    } else {
        let mut cmd = credentials::command(keygen);
        cmd.args(["-q", "-t", "ed25519", "-N", "", "-C", "", "-f"])
            .arg(&key);
        credentials::invoke(cmd, None, &ctx).await?;
        fs::remove_file(key.with_extension("key.pub")).map_err(|_| BackupError::Io)?;
    }
    let (public_key, fingerprint) = public_key(keygen, &key, &ctx).await?;
    if setup
        .import_fingerprint
        .as_ref()
        .is_some_and(|pin| pin != &fingerprint)
    {
        return Err(BackupError::IdentityMismatch);
    }
    let file = fs::File::open(&key).map_err(|_| BackupError::Io)?;
    let key_material = meshed_core::config::read_bounded(&file, KEY_LIMIT as usize)
        .map_err(|_| BackupError::Invalid)?;
    let mut setup = setup.clone();
    if let Transport::Isolated { grant } = &mut setup.profile.transport {
        grant.git = GitIdentity::Ssh {
            key_id: sha256(&key_material),
            host_key: sha256(known.as_bytes()),
        };
    }
    file.sync_all().map_err(|_| BackupError::Io)?;
    write_private(&scratch.path().join("known_hosts"), known.as_bytes())?;
    let reply = SshPublic {
        setup,
        public_key,
        fingerprint,
    };
    let data = serde_json::to_vec(&reply).map_err(|_| BackupError::Invalid)?;
    write_private(&scratch.path().join("ssh-setup.json"), &data)?;
    fs::File::open(scratch.path())
        .and_then(|f| f.sync_all())
        .map_err(|_| BackupError::Io)?;

    // Exclusion is scoped to the identity family. A retry reopens the
    // original generation, never writes new material over an existing entry.
    let lock = fs::File::open(&generation).map_err(|_| BackupError::Io)?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(BackupError::Unavailable);
    }
    let held = lock.metadata().map_err(|_| BackupError::Io)?;
    let current = private_dir(&generation)?;
    if (held.dev(), held.ino()) != (current.dev(), current.ino()) {
        return Err(BackupError::IdentityMismatch);
    }
    match dest.symlink_metadata() {
        Ok(_) => return load(state, &reply.setup),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(BackupError::Io),
    }
    for name in ["ssh.key", "known_hosts"] {
        match generation.join(name).symlink_metadata() {
            Ok(_) => return Err(BackupError::Conflict),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(BackupError::UnsafePath),
        }
    }
    publish(&lock, scratch.path())?;
    load(state, &reply.setup)
}

async fn verify(state: &Path, setup: &SshSetup) -> Result<Value, BackupError> {
    crate::isolation::bundled_tool("ssh").map_err(package_error)?;
    let saved = load(state, setup)?;
    let p = &saved.setup.profile;
    let provider = Provider::new(state);
    let access = provider.inspect(p, Some(&setup.location)).await?;
    if access.repository_id != Some(setup.repository_id) || access.private != Some(true) {
        return Err(BackupError::IdentityMismatch);
    }
    let tip = crate::isolation::run(crate::isolation::Job {
        binding: crate::isolation::Binding {
            source_revision: None,
            repository_id: setup.repository_id,
            generation: setup.grant()?.generation,
            url: setup.location.url.clone(),
            target_ref: setup.branch.clone(),
        },
        operation: crate::isolation::Operation::Probe,
        credential: standard_git::worker_credential(
            &provider,
            p,
            saved.setup.grant()?,
            &setup.location,
            setup.repository_id,
        )
        .await?,
    })
    .await
    .map_err(|err| match err {
        crate::isolation::Error::Denied => BackupError::AccessDenied,
        crate::isolation::Error::Changed => BackupError::IdentityMismatch,
        crate::isolation::Error::Invalid => BackupError::Unverified,
        _ => BackupError::Unavailable,
    })?
    .tip
    .ok_or(BackupError::BranchMissing)?;
    // Verify the identity again before producing a certificate of read access.
    let again = provider.inspect(p, Some(&setup.location)).await?;
    if again.repository_id != access.repository_id || again.private != access.private {
        return Err(BackupError::IdentityMismatch);
    }
    record_verification(state, &saved, &tip)?;
    Ok(serde_json::json!({
        "read": "verified",
        "write": "unverified",
        "branch": setup.branch,
        "tip": tip,
        "identity": saved,
    }))
}

pub async fn ssh_setup(action: &str, state: &Path) -> Result<Value, BackupError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        setup: SshSetup,
        approval: Option<String>,
        import_fd: Option<RawFd>,
    }
    let input = meshed_core::config::read_bounded(std::io::stdin().lock(), KEY_LIMIT as usize)
        .map_err(|_| BackupError::Invalid)?;
    let value: StrictValue = serde_json::from_slice(&input).map_err(|_| BackupError::Invalid)?;
    let Request {
        setup,
        approval,
        import_fd,
    } = serde_json::from_value(value.0).map_err(|_| BackupError::Invalid)?;
    setup.known_hosts()?;
    match (action, approval.as_deref(), import_fd) {
        ("ssh-prepare", None, None) => {
            keygen()?;
            let expires = now()? + RECEIPT_SECONDS;
            Ok(serde_json::json!({
                "stage": "preview",
                "preview": preview_token(state, &setup, expires)?,
                "expires_at": expires,
                "setup": setup.staged_scope(),
                "registration": registration(&setup),
            }))
        }
        ("ssh-prepare", Some(approval), fd) => {
            let prepared = prepare(state, &setup, fd, approval, &keygen()?).await?;
            Ok(
                serde_json::json!({"stage": "register_key", "registration": registration(&setup), "identity": prepared}),
            )
        }
        ("ssh-public", None, None) => {
            let public = load(state, &setup)?;
            Ok(
                serde_json::json!({"stage": "register_key", "registration": registration(&setup), "identity": public}),
            )
        }
        ("ssh-verify", None, None) => verify(state, &setup).await,
        _ => Err(BackupError::Invalid),
    }
}

fn registration(setup: &SshSetup) -> &'static str {
    match setup.scope {
        SshKeyScope::DeployKey => {
            "Register the public key as a writable deploy key for this repository. If policy denies deploy keys, stop and review the account-key option separately."
        }
        SshKeyScope::AccountKey => {
            "Register the public key on the reviewed account. It inherits the account's repository access, including repositories outside this setup."
        }
    }
}

fn scoped_identity(
    dir: &Path,
    profile: &Profile,
    location: &Location,
    repository_id: Option<u64>,
) -> Result<Option<SshPublic>, BackupError> {
    if dir.file_name().and_then(|n| n.to_str()) != Some("ssh") {
        return Ok(None);
    }
    let record: SshPublic =
        crate::backup::read_record(&dir.join("ssh-setup.json"))?.ok_or(BackupError::Unverified)?;
    let pinned = &record.setup.profile;
    if repository_id.is_some_and(|id| id != record.setup.repository_id)
        || record.setup.location != *location
        || pinned.profile_id != profile.profile_id
        || pinned.host != profile.host
        || pinned.owner != profile.owner
        || pinned.account != profile.account
        || pinned.transport != profile.transport
    {
        return Err(BackupError::IdentityMismatch);
    }
    Ok(Some(record))
}

pub(super) fn check_scope(
    dir: &Path,
    profile: &Profile,
    location: &Location,
    repository_id: Option<u64>,
) -> Result<(), BackupError> {
    scoped_identity(dir, profile, location, repository_id).map(|_| ())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct VerifiedSsh {
    setup: SshSetup,
    tip: String,
}

fn record_verification(state: &Path, saved: &SshPublic, tip: &str) -> Result<(), BackupError> {
    load(state, &saved.setup)?;
    let marker = VerifiedSsh {
        setup: saved.setup.clone(),
        tip: tip.into(),
    };
    crate::backup::write_record(
        &identity_path(state, &saved.setup)?.join("ssh-verified.json"),
        &marker,
    )
}

pub(super) fn verified_ref(
    dir: &Path,
    profile: &Profile,
    location: &Location,
    repository_id: Option<u64>,
) -> Result<Option<String>, BackupError> {
    let Some(identity) = scoped_identity(dir, profile, location, repository_id)? else {
        return Ok(None);
    };
    let marker: VerifiedSsh = crate::backup::read_record(&dir.join("ssh-verified.json"))?
        .ok_or(BackupError::Unverified)?;
    if marker.setup != identity.setup {
        return Err(BackupError::IdentityMismatch);
    }
    let GitIdentity::Ssh { key_id, host_key } = &marker.setup.grant()?.git else {
        return Err(BackupError::Invalid);
    };
    credentials::pin(&dir.join("ssh.key"), key_id)?;
    credentials::pin(&dir.join("known_hosts"), host_key)?;
    Ok(Some(marker.setup.branch))
}

#[cfg(test)]
#[path = "../../tests/provider/ssh_setup_setup.rs"]
mod tests;
