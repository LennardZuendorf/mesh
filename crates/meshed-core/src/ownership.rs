//! Shared exclusion with the v1 schedulers. All reads used for writes run under
//! runner.lock. The marker is durable first, so an interrupted update blocks
//! both schedulers until the owner retries the exact same publication.
use crate::{
    LockGuard, Repository,
    config::{lexical_normalize_path, read_bounded, read_regular_bounded},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const REQUIRED: &str = "backup-claims.required";
const PAYLOAD: &str = "backup-claims.json";
const LIMIT: usize = 4 * 1024 * 1024;
pub type OwnershipError = io::Error;

pub const MANAGED_HANDOFF_SUPPORT: &str = "Managed handoff journal is enforced at startup.";
pub const MANAGED_HANDOFF_JOURNAL: &str = "managed-handoff.json";

/// Inspect the private handoff journal while holding the runtime exclusion.
pub fn managed_handoff_pending(base: &Path) -> io::Result<bool> {
    let path = base.join(MANAGED_HANDOFF_JOURNAL);
    let file = match crate::config::open_regular(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };
    let meta = file.metadata()?;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    if meta.uid() != uid || meta.mode() & 0o7777 != 0o600 || meta.nlink() != 1 {
        return Err(invalid());
    }
    let bytes = read_bounded(file, 1024 * 1024)?;
    let document: serde_json::Value = serde_json::from_slice(&bytes)?;
    let pending = document.get("pending").ok_or_else(invalid)?;
    let prior = document.get("prior").ok_or_else(invalid)?;
    if !(prior.is_null() || prior.is_object()) || !(pending.is_null() || pending.is_object()) {
        return Err(invalid());
    }
    Ok(!pending.is_null())
}

pub const MANAGED_START_SUPPORT: &str = "Immediate managed startup reservations are enforced.";
pub const MANAGED_START_FILE: &str = "managed-start.json";

/// An installer publishes this reservation while holding runtime, daemon
/// and runner exclusion. Only the exact registered launchd process may
/// claim the runtime and consume the reservation before accepting work.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedStart {
    pub daemon: PathBuf,
    pub job: PathBuf,
    pub runtime_identity: [u64; 2],
    pub daemon_identity: [u64; 2],
    pub registry_sha256: String,
}

pub fn managed_start(base: &Path) -> io::Result<Option<ManagedStart>> {
    let path = base.join(MANAGED_START_FILE);
    let Some(bytes) = read_private(&path)? else {
        return Ok(None);
    };
    if bytes.len() > 4096 || fs::symlink_metadata(path)?.mode() & 0o7777 != 0o600 {
        return Err(invalid());
    }
    let reservation: ManagedStart = serde_json::from_slice(&bytes)?;
    if !clean(&reservation.daemon)
        || !clean(&reservation.job)
        || reservation.registry_sha256.len() != 64
        || !reservation
            .registry_sha256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(invalid());
    }
    Ok(Some(reservation))
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl ManagedStart {
    fn matches(
        &self,
        runtime: &Path,
        daemon: &Path,
        registry: &Path,
        pid: u32,
        registered: impl FnOnce(&Self, u32) -> bool,
    ) -> io::Result<bool> {
        let runtime_metadata = runtime.symlink_metadata()?;
        let binary = daemon.symlink_metadata()?;
        Ok(self.daemon == daemon
            && [runtime_metadata.dev(), runtime_metadata.ino()] == self.runtime_identity
            && [binary.dev(), binary.ino()] == self.daemon_identity
            && binary.is_file()
            && sha256(&read_regular_bounded(registry, 16 * 1024 * 1024)?) == self.registry_sha256
            && registered(self, pid))
    }
}

pub fn managed_login_argv(base: &Path, daemon: &Path) -> Vec<PathBuf> {
    vec![
        daemon.into(),
        "--runtime".into(),
        base.join("runtime"),
        "--registry".into(),
        base.join("registry.json"),
        "--writer-state".into(),
        base.join("state"),
        "--writer-logs".into(),
        base.join("logs"),
        "--interval-seconds".into(),
        "300".into(),
        "--no-v1".into(),
    ]
}

/// Call after taking runtime exclusion and before starting any writer activity.
pub fn claim_managed_start(
    runtime: &Path,
    registry: &Path,
    managed_login_writer: bool,
) -> io::Result<bool> {
    let Some(base) = runtime.parent() else {
        return Ok(true);
    };
    if runtime.file_name() != Some("runtime".as_ref()) {
        return Ok(true);
    }
    let Some(reservation) = managed_start(base)? else {
        return Ok(true);
    };
    if !managed_login_writer || registry != base.join("registry.json") {
        return Ok(false);
    }
    let daemon = std::env::current_exe()?.canonicalize()?;
    if !std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .eq(managed_login_argv(base, &daemon).into_iter().skip(1))
    {
        return Ok(false);
    }
    let matches = reservation.matches(
        runtime,
        &daemon,
        registry,
        std::process::id(),
        managed_registration_matches,
    )?;
    consume_managed_start(base, &reservation, matches)
}

fn consume_managed_start(
    base: &Path,
    reservation: &ManagedStart,
    matches: bool,
) -> io::Result<bool> {
    if !matches {
        return Ok(false);
    }
    if managed_start(base)?.as_ref() != Some(reservation) {
        return Err(invalid());
    }
    fs::remove_file(base.join(MANAGED_START_FILE))?;
    File::open(base)?.sync_all()?;
    Ok(true)
}

fn managed_registration_matches(reservation: &ManagedStart, pid: u32) -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let expected_pid = pid.to_string();
    let mut matched = false;
    for domain in ["gui", "user"] {
        let output = std::process::Command::new("/bin/launchctl")
            .env_clear()
            .args(["print", &format!("{domain}/{uid}/mesh.backup.local")])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output();
        let Ok(output) = output else { return false };
        match output.status.code() {
            Some(113) => {}
            Some(0) if !matched => {
                let Ok(text) = std::str::from_utf8(&output.stdout) else {
                    return false;
                };
                matched = [
                    ("path = ", reservation.job.to_str()),
                    ("program = ", reservation.daemon.to_str()),
                    ("pid = ", Some(expected_pid.as_str())),
                ]
                .into_iter()
                .all(|(field, expected)| {
                    let mut values = text
                        .lines()
                        .filter_map(|line| line.trim().strip_prefix(field));
                    values.next().is_some_and(|value| Some(value) == expected)
                        && values.next().is_none()
                });
                if !matched {
                    return false;
                }
            }
            _ => return false,
        }
    }
    matched
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Claims {
    pub registry: PathBuf,
    pub revision: u64,
    pub private_paths: Vec<PathBuf>,
    pub claims: Vec<Claim>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Claim {
    pub source_id: String,
    pub root: PathBuf,
    #[serde(with = "decimal")]
    pub dev: u64,
    #[serde(with = "decimal")]
    pub ino: u64,
    pub common_dir: Option<PathBuf>,
}

// Filesystem identities can exceed the exact integer range of Node's JSON parser.
mod decimal {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Marker {
    version: u8,
    registry: PathBuf,
    revision: u64,
    sha256: String,
}

#[derive(Debug, Eq, PartialEq)]
pub enum ClaimDecision {
    Allow,
    Overlap,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid backup ownership state")
}

fn clean(path: &Path) -> bool {
    path.is_absolute()
        && path.parent().is_some()
        && path.to_str().is_some_and(|s| !s.contains('\0'))
        && lexical_normalize_path(path).as_os_str() == path.as_os_str()
}

pub fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

impl Claims {
    fn validate(&self) -> io::Result<()> {
        let mut ids = HashSet::new();
        let mut identities = HashSet::new();
        let mut paths = HashSet::new();
        if !clean(&self.registry)
            || self.revision > (1 << 53) - 1
            || self.private_paths.iter().any(|p| !clean(p))
        {
            return Err(invalid());
        }
        for item in &self.claims {
            if item.source_id.is_empty()
                || item.source_id.chars().any(char::is_control)
                || !ids.insert(&item.source_id)
                || !identities.insert((item.dev, item.ino))
                || !clean(&item.root)
                || !paths.insert(&item.root)
                || item
                    .common_dir
                    .as_ref()
                    .is_some_and(|p| !clean(p) || !paths.insert(p))
            {
                return Err(invalid());
            }
        }
        Ok(())
    }

    fn marker(&self, data: &[u8]) -> Marker {
        Marker {
            version: 1,
            registry: self.registry.clone(),
            revision: self.revision,
            sha256: Sha256::digest(data)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
        }
    }

    /// Check both worktree and common directory before the first Git operation.
    pub fn decision(&self, state: &Path, repo: &Repository) -> io::Result<ClaimDecision> {
        let root = repo.path.canonicalize()?;
        let state = state.canonicalize()?;
        let protected = |p: &Path| {
            overlaps(p, &state)
                || overlaps(p, &self.registry)
                || self.private_paths.iter().any(|path| overlaps(p, path))
                || self.claims.iter().any(|item| {
                    overlaps(p, &item.root)
                        || item.common_dir.as_ref().is_some_and(|dir| overlaps(p, dir))
                })
        };
        if protected(&root)
            || protected(&repo.path)
            || fs::symlink_metadata(&repo.path)?.is_symlink()
        {
            return Ok(ClaimDecision::Overlap);
        }
        // A renamed claimed folder may now be a parent of the configured root.
        for ancestor in root.ancestors() {
            let m = fs::metadata(ancestor)?;
            if self
                .claims
                .iter()
                .any(|item| (item.dev, item.ino) == (m.dev(), m.ino()))
            {
                return Ok(ClaimDecision::Overlap);
            }
        }
        let common = common_dir(&root)?.ok_or_else(invalid)?;
        Ok(if protected(&common) {
            ClaimDecision::Overlap
        } else {
            ClaimDecision::Allow
        })
    }
}

fn private(metadata: &fs::Metadata) -> bool {
    metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o077 == 0
}

fn read_private(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let f = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let m = f.metadata()?;
    if !m.is_file() || m.nlink() != 1 || !private(&m) {
        return Err(invalid());
    }
    read_bounded(f, LIMIT).map(Some)
}

fn marker(state: &Path) -> io::Result<Option<Marker>> {
    let Some(data) = read_private(&state.join(REQUIRED))? else {
        return match fs::symlink_metadata(state.join(PAYLOAD)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            _ => Err(invalid()),
        };
    };
    let pin: Marker = serde_json::from_slice(&data)?;
    if !private(&fs::symlink_metadata(state)?) || serde_json::to_vec(&pin)? != data {
        return Err(invalid());
    }
    Ok(Some(pin))
}

/// Neither file present is the only backwards-compatible unconfigured state.
pub fn load_claims(state: &Path) -> io::Result<Option<Claims>> {
    let Some(pin) = marker(state)? else {
        return Ok(None);
    };
    let data = read_private(&state.join(PAYLOAD))?.ok_or_else(invalid)?;
    let claims: Claims = serde_json::from_slice(&data)?;
    claims.validate()?;
    if claims.marker(&data) != pin || serde_json::to_vec(&claims)? != data {
        return Err(invalid());
    }
    Ok(Some(claims))
}

fn publish(state: &Path, runner: &LockGuard, name: &str, data: &[u8]) -> io::Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(state)?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    if !runner.owns_path(&state.join("runner.lock")) {
        return Err(invalid());
    }
    tmp.persist(state.join(name))?;
    File::open(state)?.sync_all()
}

/// The daemon verifies registry authority and any detachments before calling.
pub fn publish_claims(state: &Path, runner: &LockGuard, claims: &Claims) -> io::Result<()> {
    if state.canonicalize()? != state
        || !private(&fs::symlink_metadata(state)?)
        || !runner.owns_path(&state.join("runner.lock"))
    {
        return Err(invalid());
    }
    claims.validate()?;
    let data = serde_json::to_vec(claims)?;
    if data.len() > LIMIT {
        return Err(invalid());
    }
    let next = claims.marker(&data);
    if let Some(before) = marker(state)? {
        if before == next {
            if read_private(&state.join(PAYLOAD))?.as_deref() == Some(&data) {
                return Ok(());
            }
        } else {
            if before.registry != next.registry
                || next.revision <= before.revision
                || load_claims(state)?.is_none()
            {
                return Err(invalid());
            }
            publish(state, runner, REQUIRED, &serde_json::to_vec(&next)?)?;
        }
    } else {
        publish(state, runner, REQUIRED, &serde_json::to_vec(&next)?)?;
    }
    publish(state, runner, PAYLOAD, &data)?;
    if load_claims(state)?.as_ref() != Some(claims) {
        return Err(invalid());
    }
    Ok(())
}

pub fn check_claims(state: &Path, repo: &Repository) -> Result<ClaimDecision, OwnershipError> {
    match load_claims(state)? {
        None => Ok(ClaimDecision::Allow),
        Some(claims) => claims.decision(state, repo),
    }
}

fn git_path(base: &Path, filename: &str, prefix: &str) -> io::Result<PathBuf> {
    let bytes = read_regular_bounded(&base.join(filename), 8192)?;
    let s = std::str::from_utf8(&bytes)
        .map_err(|_| invalid())?
        .trim_end_matches(['\n', '\r'])
        .strip_prefix(prefix)
        .ok_or_else(invalid)?;
    if s.is_empty() || s.contains(['\n', '\r', '\0']) {
        return Err(invalid());
    }
    let path = base.join(s);
    let canonical = path.canonicalize()?;
    if canonical != lexical_normalize_path(&path) || !canonical.is_dir() {
        return Err(invalid());
    }
    Ok(canonical)
}

/// Read Git's local directory indirections without running Git against a
/// potentially claimed root. Only absence of .git denotes an ordinary folder.
pub fn common_dir(root: &Path) -> io::Result<Option<PathBuf>> {
    Ok(git_location(root)?.map(|git| git.common_dir))
}

pub fn git_location(root: &Path) -> io::Result<Option<crate::source::GitLocation>> {
    let root = root.canonicalize()?;
    let dotgit = root.join(".git");
    let git = match fs::symlink_metadata(&dotgit) {
        Ok(m) if m.is_dir() => dotgit,
        Ok(m) if m.is_file() => git_path(&root, ".git", "gitdir: ")?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        _ => return Err(invalid()),
    };
    let common = match fs::symlink_metadata(git.join("commondir")) {
        Ok(m) if m.is_file() => git_path(&git, "commondir", "")?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => git.clone(),
        _ => return Err(invalid()),
    };
    if !fs::symlink_metadata(git.join("HEAD"))?.is_file()
        || !fs::symlink_metadata(common.join("objects"))?.is_dir()
        || !fs::symlink_metadata(common.join("refs"))?.is_dir()
    {
        return Err(invalid());
    }
    Ok(Some(crate::source::GitLocation::new(git, common)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExistingOwner {
    PreviousRuntime,
    LegacyJob,
}

/// An unreadable location cannot establish that the previous owner is absent.
pub fn existing_owner(home: &Path) -> Option<ExistingOwner> {
    let present = |p: &Path| {
        !p.symlink_metadata()
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    };
    let previous = home.join(".local/state/meshed");
    if present(&previous.join("daemon.sock")) || present(&previous.join("admin.credential")) {
        Some(ExistingOwner::PreviousRuntime)
    } else if present(&home.join(".config/repo-sync/repos.json"))
        || present(&home.join("Library/LaunchAgents/com.lennarddib.repo-sync.plist"))
    {
        Some(ExistingOwner::LegacyJob)
    } else {
        None
    }
}

#[cfg(test)]
mod managed_start_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn startup_reservation_excludes_a_contender_and_is_consumed_before_registry_changes() {
        let home = tempfile::tempdir().unwrap();
        let base = home.path().canonicalize().unwrap();
        let runtime = base.join("runtime");
        fs::create_dir(&runtime).unwrap();
        let runtime_meta = runtime.symlink_metadata().unwrap();
        let daemon = base.join("meshed-daemon");
        fs::write(&daemon, b"fixture daemon").unwrap();
        let daemon_meta = daemon.symlink_metadata().unwrap();
        let registry = base.join("registry.json");
        let bytes = b"fixture registry";
        fs::write(&registry, bytes).unwrap();
        let reservation = ManagedStart {
            job: base.join("Library/LaunchAgents/mesh.backup.local.plist"),
            daemon: daemon.clone(),
            runtime_identity: [runtime_meta.dev(), runtime_meta.ino()],
            daemon_identity: [daemon_meta.dev(), daemon_meta.ino()],
            registry_sha256: sha256(bytes),
        };
        let exclusive = File::open(&runtime).unwrap();
        exclusive.try_lock().unwrap();
        let path = base.join(MANAGED_START_FILE);
        fs::write(&path, serde_json::to_vec(&reservation).unwrap()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        // A concurrently spawned child can briefly retain the open file
        // description. Release our exclusion explicitly before the contender.
        exclusive.unlock().unwrap();
        drop(exclusive);
        let foreground = File::open(&runtime).unwrap();
        foreground.try_lock().unwrap();
        assert!(!claim_managed_start(&runtime, &registry, false).unwrap());
        assert_eq!(managed_start(&base).unwrap(), Some(reservation.clone()));
        let registered_pid = 42;
        let registered = |_: &ManagedStart, pid| pid == registered_pid;
        assert!(
            !reservation
                .matches(&runtime, &daemon, &registry, 43, registered)
                .unwrap()
        );
        let attempt = base.join("start-attempt.json");
        fs::write(&attempt, b"installer recovery receipt").unwrap();
        let matches = reservation
            .matches(&runtime, &daemon, &registry, registered_pid, registered)
            .unwrap();
        assert!(consume_managed_start(&base, &reservation, matches).unwrap());
        assert!(managed_start(&base).unwrap().is_none());
        fs::write(&registry, b"updated after the first launch").unwrap();
        assert!(claim_managed_start(&runtime, &registry, true).unwrap());
        assert_eq!(fs::read(attempt).unwrap(), b"installer recovery receipt");
    }
}
