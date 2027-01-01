//! folder-backup/15. A record is a location and proof, never a credential.
//! Standalone recovery only reads explicitly selected local ownership state.
use crate::{
    backup::read_record,
    delivery::{fingerprint, read_attempt},
    ownership::Ownership,
    provider::Provider,
    registry::{Registry, RegistryStore, safe_id, text},
};
use meshed_core::{
    LockGuard,
    backup::read::Version,
    ownership::{load_claims, overlaps},
};
use meshed_protocol::{Revision, RootId, TargetId, backup::*};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
use tokio::time::{Duration, Instant};
type Result<T> = std::result::Result<T, BackupError>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryRecord {
    format: u8,
    label: String,
    pub profile: Profile,
    pub binding: Binding,
    pub version: Option<Version>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_revision: Option<u64>,
}

pub fn record(
    reg: &Registry,
    state: &Path,
    source: &RootId,
    target: &TargetId,
) -> Result<RecoveryRecord> {
    let s = reg.sources.get(&source.0).ok_or(BackupError::Invalid)?;
    let mut binding = reg
        .bindings
        .get(&target.0)
        .filter(|b| b.source_id == *source)
        .ok_or(BackupError::Invalid)?
        .clone();
    let profile = reg
        .profiles
        .get(&binding.profile_id.0)
        .ok_or(BackupError::Invalid)?
        .clone();
    let expected = fingerprint(&profile, &binding);
    // Fingerprints describe the registry binding as it was at delivery.
    // The exported binding also carries any identity learned since enrollment.
    binding.remote_id = crate::provision::checked_provision_id(state, &profile, &binding)?;
    let attempt = read_attempt(state, target)?;
    if attempt
        .as_ref()
        .is_some_and(|a| !a.same_destination(&binding))
    {
        return Err(BackupError::Unverified);
    }
    let version = attempt
        .filter(|a| a.fingerprint == expected)
        .and_then(|a| a.last)
        .filter(|r| r.fingerprint == expected)
        .map(|r| {
            binding.remote_id = r.remote_id.or(binding.remote_id);
            Version {
                commit: r.commit,
                tree: r.tree,
                time: r.verified_at,
            }
        });
    let result = RecoveryRecord {
        format: 1,
        label: s.label.clone(),
        profile,
        binding,
        version,
        source_revision: Some(reg.revision),
    };
    result.validate()?;
    Ok(result)
}

impl RecoveryRecord {
    fn validate(&self) -> Result<()> {
        let p = &self.profile;
        let b = &self.binding;
        let oid = |s: &str| s.len() == 40 && s.bytes().all(|c| c.is_ascii_hexdigit());
        if self.format != 1
            || self.source_revision == Some(0)
            || !text(&self.label, 256)
            || !text(&p.label, 256)
            || !safe_id(&p.profile_id.0)
            || !safe_id(&b.source_id.0)
            || !safe_id(&b.binding_id.0)
            || !matches!(
                b.device_ref.as_str(),
                crate::backup::REMOTE_DEVICE_REF | "refs/heads/main"
            ) && !crate::backup::valid_ssh_branch(p, b)
            || b.revision.0 == 0
            || p.revision.0 == 0
            || p.byte_limit == 0
            || b.profile_id != p.profile_id
            || b.profile_revision != p.revision
            || b.owner != p.owner
            || b.remote_id == Some(0)
            || self
                .version
                .as_ref()
                .is_some_and(|v| !oid(&v.commit) || !oid(&v.tree))
            || match p.account {
                Account::Generic { .. } => !b.access.reviewed || b.remote_id.is_some(),
                Account::Github { .. } => {
                    !b.access.private || (self.version.is_some() && b.remote_id.is_none())
                }
            }
        {
            return Err(BackupError::Invalid);
        }
        crate::provider::validate_location(p, &b.location)?;
        meshed_core::targets::validate_target_fields(
            &b.binding_id.0,
            &b.location.url,
            &b.device_ref,
        )
        .map_err(|_| BackupError::Invalid)
    }
}

pub fn checked_output(owner: &Ownership, reg: &Registry, path: &Path) -> Result<()> {
    require_new(path)?;
    owner
        .check_output_path(path)
        .map_err(|_| BackupError::UnsafePath)?;
    if reg.sources.values().any(|s| {
        overlaps(path, Path::new(&s.path))
            || s.common_dir
                .as_ref()
                .is_some_and(|p| overlaps(path, Path::new(p)))
    }) || reg.repositories.values().any(|s| {
        overlaps(path, Path::new(&s.source))
            || overlaps(path, Path::new(&s.common_dir))
            || s.targets
                .iter()
                .any(|t| t.url.starts_with('/') && overlaps(path, Path::new(&t.url)))
    }) || reg
        .bindings
        .values()
        .any(|b| b.location.url.starts_with('/') && overlaps(path, Path::new(&b.location.url)))
    {
        return Err(BackupError::UnsafePath);
    }
    Ok(())
}
fn require_new(path: &Path) -> Result<()> {
    if !path.is_absolute()
        || path
            .parent()
            .is_none_or(|p| p.canonicalize().ok().as_deref() != Some(p))
        || !matches!(fs::symlink_metadata(path),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
    {
        return Err(BackupError::UnsafePath);
    }
    Ok(())
}
pub fn export(record: &RecoveryRecord, path: &Path) -> Result<()> {
    record.validate()?;
    require_new(path)?;
    let bytes = serde_json::to_vec_pretty(record).map_err(|_| BackupError::Invalid)?;
    meshed_core::backup::restore::write_new_private_file(path, &bytes).map_err(|_| BackupError::Io)
}

// A fresh computer has no registry. A machine with writers must identify
// every custom state directory explicitly. Never infer freshness on error.
struct Extraction<'a> {
    path: &'a Path,
    home: &'a Path,
    states: &'a [PathBuf],
    deadline: Instant,
}

impl Extraction<'_> {
    fn lock(&self) -> Result<Vec<LockGuard>> {
        require_new(self.path)?;
        let mut guards = Vec::new();
        for state in self.states {
            if state.canonicalize().ok().as_ref() != Some(state)
                || !fs::symlink_metadata(state).is_ok_and(|m| {
                    m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0
                })
                || !fs::symlink_metadata(state.join("backup-claims.required"))
                    .is_ok_and(|m| m.is_file())
                || overlaps(state, self.path)
            {
                return Err(BackupError::UnsafePath);
            }
            guards.push(
                meshed_core::acquire_lock(&state.join("runner.lock"))
                    .map_err(|_| BackupError::UnsafePath)?
                    .ok_or(BackupError::Unavailable)?,
            );
        }
        self.check(&guards)?;
        Ok(guards)
    }

    fn check(&self, guards: &[LockGuard]) -> Result<()> {
        let unsafe_path = BackupError::UnsafePath;
        require_new(self.path)?;
        let home = self.home.canonicalize().map_err(|_| unsafe_path)?;
        let default = home.join(".local/state/repo-sync");
        // Even fresh-device mode cannot override known state or extract
        // inside a state directory with an existing (possibly torn) marker.
        let present = |p: &Path| !matches!(fs::symlink_metadata(p), Err(e) if e.kind()==std::io::ErrorKind::NotFound);
        let claims_present = |dir: &Path| {
            present(&dir.join("backup-claims.required")) || present(&dir.join("backup-claims.json"))
        };
        let config = home.join(".config/repo-sync");
        let legacy_config = config.join("repos.json");
        let mut covered = !present(&legacy_config);
        if overlaps(self.path, &default)
            || overlaps(self.path, &config)
            || overlaps(self.path, &home.join("Library/Logs/repo-sync"))
            || self.path.ancestors().skip(1).any(claims_present)
            || (claims_present(&default) && !self.states.contains(&default))
        {
            return Err(unsafe_path);
        }

        for (state, guard) in self.states.iter().zip(guards) {
            if !guard.owns_path(&state.join("runner.lock")) {
                return Err(unsafe_path);
            }
            let claims = load_claims(state)
                .map_err(|_| unsafe_path)?
                .ok_or(unsafe_path)?;
            // Ownership::new stores these in the same fixed order on disk.
            let [root, runtime, logs, registry, legacy @ ..] = claims.private_paths.as_slice()
            else {
                return Err(unsafe_path);
            };
            if root != state || registry != &claims.registry || legacy.len() > 1 {
                return Err(unsafe_path);
            }
            covered |= legacy.first() == Some(&legacy_config);
            let owner = Ownership::new(
                state.clone(),
                registry.clone(),
                runtime.clone(),
                logs.clone(),
                legacy.first().cloned(),
            )
            .map_err(|_| unsafe_path)?;
            let reg = RegistryStore::new(registry.clone())
                .load()
                .map_err(|_| unsafe_path)?;
            if claims.claims != reg.source_claims() {
                return Err(unsafe_path);
            }
            checked_output(&owner, &reg, self.path)?;
            // A source or destination can move while a replacement takes
            // its old path. Compare the original identities on every check.
            let mut protected: std::collections::HashSet<_> =
                claims.claims.iter().map(|c| (c.dev, c.ino)).collect();
            for binding in reg
                .bindings
                .values()
                .filter(|b| b.location.url.starts_with('/'))
            {
                protected.insert(
                    crate::provision::checked_local_identity(state, binding)
                        .map_err(|_| unsafe_path)?,
                );
            }
            for parent in self.path.ancestors().skip(1) {
                let m = fs::metadata(parent).map_err(|_| unsafe_path)?;
                if protected.contains(&(m.dev(), m.ino())) {
                    return Err(unsafe_path);
                }
            }
        }
        if Instant::now() >= self.deadline {
            return Err(BackupError::Unavailable);
        }
        if !covered {
            return Err(unsafe_path);
        }
        Ok(())
    }
}

async fn recover_selected(
    mut r: RecoveryRecord,
    location: Option<&str>,
    extraction: Option<Extraction<'_>>,
    allow_unknown: bool,
    identity_root: Option<&Path>,
) -> Result<Value> {
    r.validate()?;
    let provenance = if r.version.is_some() {
        "recorded"
    } else {
        "unknown"
    };
    let Some(extraction) = extraction else {
        return Ok(
            json!({"label":r.label,"location":r.binding.location,"owner":r.binding.owner,"repository_id":r.binding.remote_id,"branch":r.binding.device_ref,"version":r.version,"provenance":provenance}),
        );
    };
    let output = extraction.path;
    if location != Some(&r.binding.location.url)
        || (r.version.is_none() && !allow_unknown)
        || (r.profile.transport == Transport::Local
            && overlaps(output, Path::new(&r.binding.location.url)))
    {
        return Err(BackupError::Unverified);
    }
    let (base, provider) = private_session(identity_root)?;
    let dir = base.path().canonicalize().map_err(|_| BackupError::Io)?;
    if matches!(r.profile.account, Account::Github { .. }) && r.binding.remote_id.is_none() {
        // Explicit unknown-provenance extraction only. Pin the observed identity
        // for the fetch, without adopting the repository for future writes.
        let access = provider.inspect_binding(&r.profile, &r.binding).await?;
        r.binding.remote_id = Some(access.repository_id.ok_or(BackupError::Unverified)?);
        r.binding.access.readers = access.readers;
        r.binding.access.incomplete = access.incomplete;
    }
    let proof = r
        .version
        .as_ref()
        .map(|v| (v.commit.as_str(), v.tree.as_str()));
    let opened = crate::history::fetch(
        &provider,
        &r.profile,
        &r.binding,
        &dir,
        proof,
        r.source_revision,
    )
    .await?;
    // Fetch without holding a runner lock. Reacquire every writer in
    // canonical order before staging and retain the guards through rename.
    let guards = extraction.lock()?;
    let result = meshed_core::backup::restore::extract_checked(&opened.tree, output, None, || {
        extraction
            .check(&guards)
            .map_err(|_| std::io::Error::other("recovery ownership changed"))
    })
    .await
    .map_err(|_| BackupError::UnsafePath)?;
    Ok(
        json!({"directory":output,"location":r.binding.location,"files":result.files,"version":opened.tree.version(),"provenance":provenance}),
    )
}

fn private_session(identity_root: Option<&Path>) -> Result<(tempfile::TempDir, Provider)> {
    let base = tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir()
        .map_err(|_| BackupError::Io)?;
    let provider = Provider::new(&base.path().canonicalize().map_err(|_| BackupError::Io)?);
    let provider = match identity_root {
        Some(root) => provider.with_identity_root(root)?,
        None => provider,
    };
    Ok((base, provider))
}

/// No registry or saved proof. Only the exact selected device branch can
/// be read and callers must acknowledge unknown provenance before discovery.
async fn without_record(
    branch: String,
    url: &str,
    account: Option<String>,
    profile_id: Option<String>,
    grant: Option<Grant>,
    identity_root: Option<&Path>,
) -> Result<RecoveryRecord> {
    if !matches!(
        branch.as_str(),
        crate::backup::REMOTE_DEVICE_REF | "refs/heads/main"
    ) {
        return Err(BackupError::Invalid);
    }
    // A standalone read creates no binding and has no registry identity.
    let id = "recovery-target";
    meshed_core::targets::validate_target_fields(id, url, &branch)
        .map_err(|_| BackupError::Invalid)?;
    let (host, owner, transport, account) = if url.starts_with('/') {
        if grant.is_some() || profile_id.is_some() || account.is_some() || identity_root.is_some() {
            return Err(BackupError::Invalid);
        }
        let name = crate::provider::local_user()?;
        (
            "localhost".into(),
            name.clone(),
            Transport::Local,
            Account::Generic { name },
        )
    } else {
        let remote = meshed_core::backup::transport::parse_remote_location(url)
            .ok_or(BackupError::Invalid)?;
        let transport = Transport::Isolated {
            grant: grant.ok_or(BackupError::SignInRequired)?,
        };
        // The generic account is only a label for this unverified read.
        // Only GitHub can verify the owner encoded in its repository URL.
        let owner = match &account {
            Some(name) => name.clone(),
            None => remote
                .path
                .split_once('/')
                .ok_or(BackupError::Invalid)?
                .0
                .to_owned(),
        };
        let account = match account {
            Some(name) => Account::Generic { name },
            None => Account::Github {
                user_id: 0,
                owner_id: 0,
                login: String::new(),
                context: None,
            },
        };
        (remote.host.to_owned(), owner, transport, account)
    };
    let p = Profile {
        profile_id: ProfileId(profile_id.unwrap_or_else(|| "recovery".into())),
        revision: Revision(1),
        label: "Recovery".into(),
        host,
        owner,
        account,
        transport,
        byte_limit: GITHUB_FILE_LIMIT,
    };
    let location = Location { url: url.into() };
    if p.transport != Transport::Local {
        crate::provider::repository_name(&p, &location)?;
    }
    let (_base, provider) = private_session(identity_root)?;
    let profile = provider.discover(&p).await?;
    let binding = Binding {
        binding_id: TargetId(id.into()),
        source_id: RootId("recovery-source".into()),
        profile_id: profile.profile_id.clone(),
        profile_revision: profile.revision,
        revision: Revision(1),
        role: Role::Primary,
        location,
        owner: profile.owner.clone(),
        remote_id: None,
        device_ref: branch,
        access: AccessPolicy {
            reviewed: true,
            private: matches!(profile.account, Account::Github { .. }),
            readers: vec![],
            incomplete: true,
        },
    };
    Ok(RecoveryRecord {
        format: 1,
        label: "Recovery".into(),
        profile,
        binding,
        version: None,
        source_revision: None,
    })
}

pub async fn standalone(args: impl Iterator<Item = std::ffi::OsString>) -> Result<Value> {
    use tokio::signal::unix::{SignalKind, signal};
    let home = std::env::home_dir().ok_or(BackupError::UnsafePath)?;
    let mut interrupt = signal(SignalKind::interrupt()).map_err(|_| BackupError::Io)?;
    let mut terminate = signal(SignalKind::terminate()).map_err(|_| BackupError::Io)?;
    let mut hangup = signal(SignalKind::hangup()).map_err(|_| BackupError::Io)?;
    tokio::select! {
        biased;
        _ = interrupt.recv() => Err(BackupError::Unavailable),
        _ = terminate.recv() => Err(BackupError::Unavailable),
        _ = hangup.recv() => Err(BackupError::Unavailable),
        result = standalone_in(args, &home) => result,
    }
}

pub async fn standalone_in(
    args: impl Iterator<Item = std::ffi::OsString>,
    home: &Path,
) -> Result<Value> {
    // Drop the recovery future here so every owned runner lease unwinds.
    // The CLI must never SIGKILL a helper that could hold these leases.
    let deadline = Instant::now() + Duration::from_secs(300);
    tokio::select! {
        biased;
        _ = tokio::time::sleep_until(deadline) => Err(BackupError::Unavailable),
        result = recover_before(args, home, deadline) => result,
    }
}

async fn recover_before(
    mut args: impl Iterator<Item = std::ffi::OsString>,
    home: &Path,
    deadline: Instant,
) -> Result<Value> {
    let record = args.next().ok_or(BackupError::Invalid)?;
    fn next_text(args: &mut impl Iterator<Item = std::ffi::OsString>) -> Result<String> {
        args.next()
            .and_then(|s| s.into_string().ok())
            .ok_or(BackupError::Invalid)
    }
    let branch = if record == "--branch" {
        Some(next_text(&mut args)?)
    } else {
        None
    };
    let (mut path, mut location, mut account) = (None, None, None);
    let (mut identity_root, mut grant_file, mut profile) = (None, None, None);
    let mut confirmed = false;
    let mut states = Vec::new();
    let mut fresh = false;
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("--no-local-writer") if !fresh && states.is_empty() => fresh = true,
            Some("--writer-state") if !fresh => {
                states.push(PathBuf::from(args.next().ok_or(BackupError::Invalid)?))
            }
            Some("--extract") if path.is_none() => {
                path = Some(std::path::PathBuf::from(
                    args.next().ok_or(BackupError::Invalid)?,
                ))
            }
            Some("--location") if location.is_none() => location = Some(next_text(&mut args)?),
            Some("--allow-unknown") if !confirmed => confirmed = true,
            Some("--account") if account.is_none() && branch.is_some() => {
                account = Some(next_text(&mut args)?)
            }
            Some("--identity-root") if identity_root.is_none() => {
                identity_root = Some(PathBuf::from(args.next().ok_or(BackupError::Invalid)?))
            }
            Some("--grant-file") if grant_file.is_none() => {
                grant_file = Some(PathBuf::from(args.next().ok_or(BackupError::Invalid)?))
            }
            Some("--profile") if profile.is_none() && branch.is_some() => {
                profile = Some(next_text(&mut args)?)
            }
            _ => return Err(BackupError::Invalid),
        }
    }
    if path.is_some() != (fresh || !states.is_empty()) {
        return Err(BackupError::Invalid);
    }
    states.sort();
    states.dedup();
    let extraction = path.as_deref().map(|path| Extraction {
        path,
        home,
        states: &states,
        deadline,
    });
    if let Some(output) = &extraction {
        drop(output.lock()?);
    }
    // A record supplies evidence, never authority to access credentials.
    // The operator must explicitly select an isolated grant on this machine.
    let grant = if let Some(file) = grant_file {
        let bytes = meshed_core::config::read_regular_bounded(&file, 16384)
            .map_err(|_| BackupError::Invalid)?;
        let mut grant: Grant = serde_json::from_slice(&bytes).map_err(|_| BackupError::Invalid)?;
        grant.create = false;
        Some(grant)
    } else {
        None
    };
    if path.is_none() && (grant.is_some() || identity_root.is_some()) {
        return Err(BackupError::Invalid);
    }
    if let Some(root) = identity_root.as_deref()
        && (grant.is_none() || path.as_ref().is_some_and(|p| overlaps(p, root)))
    {
        return Err(BackupError::UnsafePath);
    }
    let r = if let Some(branch) = branch {
        if !confirmed || path.is_none() {
            return Err(BackupError::Unverified);
        }
        without_record(
            branch,
            location.as_deref().ok_or(BackupError::Invalid)?,
            account,
            profile,
            grant,
            identity_root.as_deref(),
        )
        .await?
    } else {
        let mut r: RecoveryRecord = read_record(Path::new(&record))?.ok_or(BackupError::Invalid)?;
        r.validate()?;
        if r.profile.transport == Transport::Local {
            if grant.is_some() {
                return Err(BackupError::Invalid);
            }
        } else if path.is_some() {
            // Keep the recorded account, owner, location and remote ID pinned.
            // A new local signer or container session is never an implicit login.
            r.profile.transport = Transport::Isolated {
                grant: grant.ok_or(BackupError::SignInRequired)?,
            };
            if let Account::Github { context, .. } = &mut r.profile.account {
                *context = None;
            }
        }
        r
    };
    recover_selected(
        r,
        location.as_deref(),
        extraction,
        confirmed,
        identity_root.as_deref(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn generic_recovery_without_record_never_treats_the_path_as_owner() {
        for (url, ssh, host) in [
            (
                "ssh://backup@archive.example/notes.git",
                true,
                "archive.example",
            ),
            (
                "backup@archive.example:/srv/repos/notes.git",
                true,
                "archive.example",
            ),
            (
                "backup@archive.example:srv/repos/notes.git",
                true,
                "archive.example",
            ),
            (
                "ssh://backup@archive.example:2222/srv/repos/notes.git",
                true,
                "archive.example:2222",
            ),
            (
                "https://archive.example:8443/srv/repos/notes.git",
                false,
                "archive.example:8443",
            ),
        ] {
            let record = without_record(
                "refs/heads/mesh-device".into(),
                url,
                Some("backup".into()),
                Some("recovery".into()),
                Some(Grant {
                    generation: 1,
                    create: false,
                    api: None,
                    git: if ssh {
                        GitIdentity::Ssh {
                            key_id: "a".repeat(64),
                            host_key: "b".repeat(64),
                        }
                    } else {
                        GitIdentity::Https {
                            credential_id: "test".into(),
                        }
                    },
                }),
                None,
            )
            .await
            .unwrap();
            record.validate().unwrap();
            assert_eq!(record.binding.location.url, url);
            assert_eq!(record.profile.host, host);
            assert_eq!(record.binding.owner, "backup");
            assert!(!record.binding.access.private);
            assert!(record.version.is_none());
            assert!(record.binding.remote_id.is_none());
        }
    }
}
