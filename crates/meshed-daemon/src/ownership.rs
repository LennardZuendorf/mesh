//! folder-backup/3. The runner lease precedes every source permit. The held
//! descriptors pin the things inspected, even if a path is replaced later.
mod grant;

use meshed_core::{
    LockGuard,
    config::read_regular_bounded,
    ownership::{Claim, Claims, common_dir, git_location, load_claims, overlaps, publish_claims},
    validate_config,
};
use meshed_protocol::backup::BackupError;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[derive(Clone)]
pub struct Ownership {
    pub state: PathBuf,
    pub registry: PathBuf,
    private: Vec<PathBuf>,
    v1: Option<PathBuf>,
    halted: Arc<AtomicBool>,
}

pub struct SourcePermit {
    pub root: File,
    _common: Option<File>,
    git: Option<meshed_core::source::GitLocation>,
    metadata: Vec<(PathBuf, File)>,
    owner: Ownership,
    epoch: Option<WorkerEpoch>,
    routes: Vec<(String, String)>,
    claim: Claim,
    grant: Option<grant::GrantLease>,
}

#[derive(PartialEq, Eq)]
struct WorkerEpoch {
    revision: Option<u64>,
    v1: Option<[u8; 32]>,
}

fn blocked() -> io::Error {
    io::Error::other("source ownership could not be verified")
}
// Resolve the home from the reviewed job paths, independent of launchd's environment.
fn check_managed_owner(state: &Path, v1: Option<&Path>) -> io::Result<()> {
    if v1.is_none() && state.ends_with(".local/share/mesh/state") {
        let home = state.ancestors().nth(4).ok_or_else(blocked)?;
        if meshed_core::ownership::existing_owner(home).is_some() {
            return Err(blocked());
        }
    }
    Ok(())
}
fn held_dir(path: &Path) -> io::Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(path)?;
    f.try_lock().map_err(io::Error::from)?;
    Ok(f)
}

fn entry(dir: &Path, name: &str) -> io::Result<Option<fs::FileType>> {
    match fs::symlink_metadata(dir.join(name)) {
        Ok(meta) => Ok(Some(meta.file_type())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

// Bare repositories and separate Git storage need not be named .git.
fn git_metadata(dir: &Path) -> io::Result<bool> {
    if dir
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case(".git") || name.eq_ignore_ascii_case("git~1"))
    {
        return Ok(true);
    }
    let storage = |kind: fs::FileType| kind.is_dir() || kind.is_symlink();
    Ok(entry(dir, "HEAD")?.is_some()
        && (entry(dir, "commondir")?.is_some()
            || (entry(dir, "objects")?.is_some_and(storage)
                && entry(dir, "refs")?.is_some_and(storage))))
}

// Ignore rules and staged-file checks start at the selected working tree root.
// A nested working tree has its own guards. An ordinary subfolder does not.
fn check_source_root(root: &Path, working_tree: bool) -> io::Result<()> {
    for dir in root.ancestors() {
        if git_metadata(dir)? || (!working_tree && dir != root && entry(dir, ".git")?.is_some()) {
            return Err(blocked());
        }
    }
    Ok(())
}

pub fn identify(id: &str, path: &Path) -> io::Result<Claim> {
    let root = path.canonicalize()?;
    if root != path || !path.is_absolute() {
        return Err(blocked());
    }
    let meta = fs::symlink_metadata(&root)?;
    if !meta.is_dir() {
        return Err(blocked());
    }
    let common_dir = common_dir(&root)?;
    check_source_root(&root, common_dir.is_some())?;
    Ok(Claim {
        source_id: id.into(),
        root,
        dev: meta.dev(),
        ino: meta.ino(),
        common_dir,
    })
}

impl SourcePermit {
    pub fn common(&self) -> Option<&File> {
        self._common.as_ref()
    }
    pub fn recheck(&self) -> io::Result<()> {
        if let Some(grant) = &self.grant {
            grant.recheck(&self.owner.state, &self.claim.root)?;
        }
        self.owner.check_paths(
            &self.claim.root,
            self.claim.common_dir.as_deref(),
            false,
            &self.routes,
        )?;
        if let Some(epoch) = &self.epoch
            && self.owner.worker_epoch(&self.claim)? != *epoch
        {
            return Err(blocked());
        }
        let now = identify(&self.claim.source_id, &self.claim.root)?;
        if self.git != git_location(&now.root)? {
            return Err(blocked());
        }
        for (path, pin) in &self.metadata {
            let actual = fs::symlink_metadata(path)?;
            let expected = pin.metadata()?;
            if !actual.is_dir() || (actual.dev(), actual.ino()) != (expected.dev(), expected.ino())
            {
                return Err(blocked());
            }
        }
        let m = self.root.metadata()?;
        if (m.dev(), m.ino()) != (now.dev, now.ino) || now.common_dir != self.claim.common_dir {
            return Err(blocked());
        }
        if let (Some(pin), Some(path)) = (&self._common, &now.common_dir) {
            let actual = fs::metadata(path)?;
            let expected = pin.metadata()?;
            if (actual.dev(), actual.ino()) != (expected.dev(), expected.ino()) {
                return Err(blocked());
            }
        }
        Ok(())
    }
}

// Resolve aliases up to the nearest existing component. A disconnected
// drive may have no mount point. A dangling symlink is still an error.
fn destination_path(path: &Path) -> io::Result<PathBuf> {
    if path
        .components()
        .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(blocked());
    }
    for parent in path.ancestors() {
        match fs::symlink_metadata(parent) {
            Ok(_) => {
                let base = parent.canonicalize()?;
                return Ok(base.join(path.strip_prefix(parent).map_err(|_| blocked())?));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        }
    }
    Err(blocked())
}

fn route_key(url: &str) -> io::Result<String> {
    let path = Path::new(url);
    if path.is_absolute() {
        return destination_path(path)?
            .into_os_string()
            .into_string()
            .map_err(|_| blocked());
    }
    Ok(crate::backup::storage_key(url))
}

// Only an enrolled writer reserves a route. A paused migration preview in
// repositories must never take authority away from the original scheduler.
fn routes(
    registry: &crate::registry::Registry,
    claim: &Claim,
) -> io::Result<Vec<(String, String)>> {
    if !registry
        .sources
        .get(&claim.source_id)
        .is_some_and(|s| s.claim() == *claim)
    {
        return Err(blocked());
    }
    let sources = registry.normalized_sources().map_err(|_| blocked())?;
    let source = sources.get(&claim.source_id).ok_or_else(blocked)?;
    source
        .bindings
        .iter()
        .filter(|b| b.enabled)
        .map(|b| Ok((route_key(&b.url)?, b.target_ref.clone())))
        .collect()
}

impl Ownership {
    pub fn protected(&self, path: &Path) -> bool {
        self.private.iter().any(|p| overlaps(p, path))
    }
    pub fn new(
        state: PathBuf,
        registry: PathBuf,
        runtime: PathBuf,
        logs: PathBuf,
        v1: Option<PathBuf>,
    ) -> io::Result<Self> {
        check_managed_owner(&state, v1.as_deref())?;
        let mut private = vec![state.clone(), runtime, logs, registry.clone()];
        if let Some(path) = &v1 {
            private.push(path.clone());
        }
        for path in &private {
            if !path.is_absolute()
                || path
                    .parent()
                    .is_none_or(|p| p.canonicalize().ok().as_deref() != Some(p))
            {
                return Err(blocked());
            }
            match path.canonicalize() {
                Ok(actual) if actual == *path => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                _ => return Err(blocked()),
            }
        }
        Ok(Self {
            state,
            registry,
            private,
            v1,
            halted: Default::default(),
        })
    }

    pub fn check_startup(&self) -> io::Result<()> {
        let _runner =
            meshed_core::acquire_lock(&self.state.join("runner.lock"))?.ok_or_else(blocked)?;
        check_managed_owner(&self.state, self.v1.as_deref())?;
        if let Some(path) = &self.v1 {
            let bytes = read_regular_bounded(path, 1024 * 1024)?;
            let value: meshed_protocol::StrictValue =
                serde_json::from_slice(&bytes).map_err(|_| blocked())?;
            validate_config(value.0).map_err(|_| blocked())?;
        }
        if let Some(stored) = load_claims(&self.state)?
            && (stored.registry != self.registry || stored.private_paths != self.private)
        {
            return Err(blocked());
        }
        Ok(())
    }

    pub(crate) async fn runner(&self) -> Result<LockGuard, BackupError> {
        let path = self.state.join("runner.lock");
        for _ in 0..200 {
            if let Some(guard) = meshed_core::acquire_lock(&path).map_err(|_| BackupError::Io)? {
                return Ok(guard);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Err(BackupError::Unavailable)
    }

    /// Retrying a busy descriptor is safe. Ownership errors must fail immediately.
    pub(crate) async fn wait_for_source(&self, claim: &Claim) -> Result<SourcePermit, BackupError> {
        let mut attempts = 0;
        loop {
            match self.inspect(claim) {
                Ok(permit) => return Ok(permit),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && attempts < 20 => {
                    attempts += 1;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(_) => return Err(BackupError::Conflict),
            }
        }
    }

    // Called before releasing the runner on an uncertain write. Already queued
    // captures and deliveries must wait for startup recovery too.
    pub(crate) fn halt_writes(&self) {
        self.halted.store(true, Ordering::Release);
    }

    fn check_runner(&self, runner: &LockGuard) -> io::Result<()> {
        if self.halted.load(Ordering::Acquire) || !runner.owns_path(&self.state.join("runner.lock"))
        {
            return Err(blocked());
        }
        Ok(())
    }

    pub(crate) fn check_legacy(&self, claim: &Claim) -> io::Result<()> {
        self.check_paths(&claim.root, claim.common_dir.as_deref(), false, &[])
    }

    pub(crate) fn check_output_path(&self, path: &Path) -> io::Result<()> {
        self.check_paths(path, None, true, &[])
    }

    fn check_paths(
        &self,
        root: &Path,
        common: Option<&Path>,
        include_destinations: bool,
        routes: &[(String, String)],
    ) -> io::Result<()> {
        let conflicts =
            |path: &Path| overlaps(root, path) || common.is_some_and(|c| overlaps(c, path));
        check_managed_owner(&self.state, self.v1.as_deref())?;
        if self.private.iter().any(|p| conflicts(p)) {
            return Err(blocked());
        }
        if let Some(path) = &self.v1 {
            let bytes = read_regular_bounded(path, 1024 * 1024)?;
            let value: meshed_protocol::StrictValue =
                serde_json::from_slice(&bytes).map_err(|_| blocked())?;
            let config = validate_config(value.0).map_err(|_| blocked())?;
            for repo in config.repos {
                let active = repo.path.canonicalize()?;
                if active != repo.path
                    || conflicts(&active)
                    || common_dir(&active)?.as_deref().is_some_and(conflicts)
                {
                    return Err(blocked());
                }
                if !routes.is_empty() {
                    let source =
                        meshed_core::source::Source::from_v1(&repo).map_err(|_| blocked())?;
                    for target in source.bindings {
                        let pair = (route_key(&target.url)?, target.target_ref);
                        if routes.contains(&pair) {
                            return Err(blocked());
                        }
                    }
                }
                // A disconnected destination cannot be checked for extraction,
                // but must not prevent ordinary offline capture.
                if include_destinations {
                    for remote in repo.remotes {
                        let path = Path::new(&remote.url);
                        if path.is_absolute()
                            && (conflicts(path) || conflicts(&destination_path(path)?))
                        {
                            return Err(blocked());
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub fn admit(&self, runner: &LockGuard, claim: &Claim) -> io::Result<SourcePermit> {
        self.check_runner(runner)?;
        let mut permit = self.inspect(claim)?;
        permit.epoch = Some(self.worker_epoch(claim)?);
        if self.v1.is_some() && self.registry.try_exists()? {
            let registry = crate::registry::RegistryStore::new(self.registry.clone())
                .load()
                .map_err(|_| blocked())?;
            permit.routes = routes(&registry, claim)?;
        }
        if !crate::registry::safe_id(&claim.source_id) {
            return Err(blocked());
        }
        let history = self.state.join(format!("history-{}", claim.source_id));
        match fs::symlink_metadata(&history) {
            Ok(_) => permit.metadata.push((history.clone(), held_dir(&history)?)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
        permit.recheck()?;
        Ok(permit)
    }

    // Only the activation transaction may span a claims change. It checks the
    // exact before/reserved/after images while retaining the runner.
    pub(crate) fn admit_transition(
        &self,
        runner: &LockGuard,
        claim: &Claim,
        after: &crate::registry::Registry,
    ) -> io::Result<SourcePermit> {
        self.check_runner(runner)?;
        let mut permit = self.inspect(claim)?;
        if self.v1.is_some() {
            permit.routes = routes(after, claim)?;
            permit.recheck()?;
        }
        Ok(permit)
    }

    fn worker_epoch(&self, claim: &Claim) -> io::Result<WorkerEpoch> {
        if self.halted.load(Ordering::Acquire) {
            return Err(blocked());
        }
        let revision = match load_claims(&self.state)? {
            None => None,
            Some(stored)
                if stored.registry == self.registry
                    && stored.private_paths == self.private
                    && stored.claims.contains(claim) =>
            {
                Some(stored.revision)
            }
            _ => return Err(blocked()),
        };
        let v1 = self
            .v1
            .as_ref()
            .map(|path| read_regular_bounded(path, 1024 * 1024))
            .transpose()?
            .map(|bytes| Sha256::digest(bytes).into());
        Ok(WorkerEpoch { revision, v1 })
    }

    pub(crate) fn inspect(&self, claim: &Claim) -> io::Result<SourcePermit> {
        self.check_legacy(claim)?;
        let grant = if self.v1.is_none() && claim.common_dir.is_none() {
            grant::reopen(&self.state, &claim.root)?
        } else {
            None
        };
        let (root, grant) = match grant {
            Some((root, lease)) => {
                root.try_lock().map_err(io::Error::from)?;
                (root, Some(lease))
            }
            None => (held_dir(&claim.root)?, None),
        };
        let m = root.metadata()?;
        if (m.dev(), m.ino()) != (claim.dev, claim.ino) {
            return Err(blocked());
        }
        let common = claim.common_dir.as_deref().map(held_dir).transpose()?;
        let git = git_location(&claim.root)?;
        let mut metadata = vec![];
        if let Some(location) = &git {
            for path in [&location.git_dir, &location.objects] {
                if path != &location.common_dir {
                    metadata.push((path.clone(), held_dir(path)?));
                }
            }
        }
        let permit = SourcePermit {
            root,
            _common: common,
            git,
            metadata,
            owner: self.clone(),
            epoch: None,
            routes: Vec::new(),
            claim: claim.clone(),
            grant,
        };
        permit.recheck()?;
        Ok(permit)
    }

    pub fn claims(&self, revision: u64, claims: Vec<Claim>) -> Claims {
        Claims {
            registry: self.registry.clone(),
            revision,
            private_paths: self.private.clone(),
            claims,
        }
    }
    pub fn publish(&self, runner: &LockGuard, revision: u64, claims: Vec<Claim>) -> io::Result<()> {
        self.check_runner(runner)?;
        publish_claims(&self.state, runner, &self.claims(revision, claims))
    }
    pub fn verify(&self, runner: &LockGuard, claims: Vec<Claim>) -> io::Result<()> {
        self.check_runner(runner)?;
        match load_claims(&self.state)? {
            None if claims.is_empty() => Ok(()),
            Some(stored) if stored == self.claims(stored.revision, claims) => Ok(()),
            _ => Err(blocked()),
        }
    }
}

impl crate::backup::SourceRecord {
    pub fn claim(&self) -> Claim {
        Claim {
            source_id: self.source_id.0.clone(),
            root: self.path.clone().into(),
            dev: self.dev,
            ino: self.ino,
            common_dir: self.common_dir.as_ref().map(PathBuf::from),
        }
    }
}

impl crate::registry::Registry {
    pub fn source_claims(&self) -> Vec<Claim> {
        self.sources
            .values()
            .map(crate::backup::SourceRecord::claim)
            .collect()
    }
}
