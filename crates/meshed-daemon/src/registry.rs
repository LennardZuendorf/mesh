use crate::backup::SourceRecord;
use meshed_protocol::backup::{Binding, Profile};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

#[derive(Debug)]
pub enum RegistryError {
    Invalid,
    Capacity,
    StaleRevision,
    Validation,
    Io(std::io::Error),
    PublicationUncertain(std::io::Error),
}
impl From<std::io::Error> for RegistryError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registry {
    pub version: u8,
    pub revision: u64,
    pub repositories: BTreeMap<String, Repository>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<String, Profile>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sources: BTreeMap<String, SourceRecord>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bindings: BTreeMap<String, Binding>,
    /// IDs survive a rebind. A map's lexical keys cannot encode user order.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sync_order: BTreeMap<String, Vec<meshed_protocol::TargetId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v2_sha256: Option<[u8; 32]>,
}
impl Default for Registry {
    fn default() -> Self {
        Self {
            version: 2,
            revision: 0,
            repositories: BTreeMap::new(),
            profiles: BTreeMap::new(),
            sources: BTreeMap::new(),
            bindings: BTreeMap::new(),
            sync_order: BTreeMap::new(),
            v2_sha256: None,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Repository {
    pub source: String,
    pub common_dir: String,
    pub branch: String,
    pub groups: Vec<Group>,
    pub commit_message: String,
    pub command_timeout_seconds: u64,
    pub ssh_auth_sock: Option<String>,
    pub paused: bool,
    #[serde(default = "legacy")]
    pub sync_mode: String,
    pub targets: Vec<Target>,
}
fn legacy() -> String {
    "legacy".into()
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub path: String,
    pub commit_message: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub id: String,
    pub url: String,
    pub enabled: bool,
    pub target_ref: String,
    pub checkpoint_namespace: String,
}
/// Performs read-only Git identity, ancestry, transport and namespace checks.
/// Implementations must not create or delete remote refs.
pub trait TargetValidator {
    fn validate(
        &self,
        repository: &Repository,
        targets: &[Target],
    ) -> impl std::future::Future<Output = Result<(), RegistryError>> + Send;
}
#[derive(Debug, Clone)]
pub struct TargetPreview {
    repository_id: String,
    revision: u64,
    targets: Vec<Target>,
    original: Repository,
}
impl TargetPreview {
    pub fn targets(&self) -> &[Target] {
        &self.targets
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
}
pub(crate) fn safe_id(s: &str) -> bool {
    s.bytes()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && s.len() <= 64
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'_')
}
pub(crate) fn text(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && !s.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r')
}
pub(crate) fn absolute_clean(s: &str) -> bool {
    text(s, 4096)
        && Path::new(s).is_absolute()
        && !Path::new(s).components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
}
fn relative_group(s: &str) -> bool {
    text(s, 4096) && !s.split('/').any(|p| p.is_empty() || p == "." || p == "..")
}
fn reference(s: &str) -> bool {
    text(s, 512)
        && s.starts_with("refs/")
        && !s.contains("..")
        && !s.contains("@{")
        && !s.contains("//")
        && !s.ends_with('/')
        && !s.ends_with('.')
        && !s
            .split('/')
            .any(|p| p.starts_with('.') || p.ends_with(".lock"))
        && !s
            .bytes()
            .any(|b| b <= 32 || b == 127 || b"~^:?*[\\".contains(&b))
}
#[derive(Debug, Clone)]
pub struct EnrollmentPreview {
    id: String,
    revision: u64,
    repository: Repository,
}
impl EnrollmentPreview {
    pub fn repository(&self) -> &Repository {
        &self.repository
    }
    pub fn id(&self) -> &str {
        &self.id
    }
}
impl Registry {
    pub fn parse(bytes: &[u8]) -> Result<Self, RegistryError> {
        if bytes.len() > 1024 * 1024 {
            return Err(RegistryError::Capacity);
        }
        let strict: meshed_protocol::StrictValue =
            serde_json::from_slice(bytes).map_err(|_| RegistryError::Invalid)?;
        if strict.0.get("version").and_then(|v| v.as_u64()) == Some(2)
            && ["profiles", "sources", "bindings", "sync_order", "v2_sha256"]
                .iter()
                .any(|name| strict.0.get(*name).is_some())
        {
            return Err(RegistryError::Invalid);
        }
        let registry: Self =
            serde_json::from_value(strict.0).map_err(|_| RegistryError::Invalid)?;
        registry.check()?;
        Ok(registry)
    }
    pub fn check(&self) -> Result<(), RegistryError> {
        if self.repositories.len() + self.sources.len() > 32 {
            return Err(RegistryError::Capacity);
        }
        let mut common = HashSet::new();
        let mut roots: Vec<&Path> = Vec::new();
        for (id, repo) in &self.repositories {
            if !safe_id(id)
                || !absolute_clean(&repo.source)
                || !absolute_clean(&repo.common_dir)
                || !common.insert(&repo.common_dir)
                || !reference(&format!("refs/heads/{}", repo.branch))
                || !text(&repo.commit_message, 1024)
                || !(1..=300).contains(&repo.command_timeout_seconds)
                || repo.sync_mode != "legacy"
                || repo
                    .ssh_auth_sock
                    .as_ref()
                    .is_some_and(|p| !Path::new(p).is_absolute() || !text(p, 4096))
                || repo.groups.len() > 128
                || repo
                    .groups
                    .iter()
                    .any(|g| !text(&g.commit_message, 1024) || !relative_group(&g.path))
            {
                return Err(RegistryError::Invalid);
            }
            let root = Path::new(&repo.source);
            if roots
                .iter()
                .any(|other| root.starts_with(other) || other.starts_with(root))
            {
                return Err(RegistryError::Invalid);
            }
            roots.push(root);
            Self::check_targets(&repo.targets)?;
        }
        self.check_backups()?;
        for (id, order) in &self.sync_order {
            if !self.valid_order(id, order) {
                return Err(RegistryError::Invalid);
            }
        }
        self.check_status_capacity()?;
        Ok(())
    }
    /// Actor status producers must enforce these field limits before publication.
    pub fn check_status_capacity(&self) -> Result<(), RegistryError> {
        use meshed_protocol::*;
        let repositories = self
            .repositories
            .iter()
            .map(|(id, repo)| RepositoryStatusV1 {
                backup: None,
                repository_id: RepoId(id.clone()),
                phase: RepositoryPhaseV1::Integrating,
                state: AggregateStateV1::Unavailable,
                destinations: repo
                    .targets
                    .iter()
                    .map(|t| DestinationStatusV1 {
                        role: None,
                        label: None,
                        target_id: TargetId(t.id.clone()),
                        enabled: t.enabled,
                        latest_result: DeliveryResultV1::NotAttempted,
                        reason: Some("\0".repeat(256)),
                        last_verified_at: Some("x".repeat(64)),
                        last_verified_sha: Some("x".repeat(64)),
                        binding: TargetBindingV1 {
                            fingerprint: "x".repeat(128),
                        },
                    })
                    .collect(),
            })
            .chain(self.sources.values().map(|source| {
                let mut row = crate::status::project_backup(self, source, None, &[]);
                if let Some(local) = &mut row.backup {
                    local.commit = Some("x".repeat(64));
                    local.saved_at = Some(u64::MAX);
                    local.problem = Some(backup::BackupError::MonitoringUnavailable);
                    local.held = usize::MAX;
                    local.excluded = Some(u64::MAX);
                }
                for d in &mut row.destinations {
                    d.reason = Some("x".repeat(64));
                    d.last_verified_at = Some("x".repeat(64));
                    d.last_verified_sha = Some("x".repeat(64));
                }
                row
            }))
            .collect();
        let snapshot = StatusSnapshotV1 {
            sequence: u64::MAX,
            registry_revision: Revision(u64::MAX),
            aggregate: AggregateStateV1::Unavailable,
            paused: true,
            current_operation: Some(OperationId("x".repeat(64))),
            repositories,
        };
        let event = ServerFrameV1::Event(StatusEventV1 {
            sequence: u64::MAX,
            registry_revision: Revision(u64::MAX),
            repository_id: RepoId("x".repeat(64)),
            operation_id: Some(OperationId("x".repeat(64))),
            status: snapshot,
        });
        if serde_json::to_vec(&event)
            .map_err(|_| RegistryError::Capacity)?
            .len()
            > MAX_FRAME_SIZE / 2
        {
            return Err(RegistryError::Capacity);
        }
        Ok(())
    }
    fn check_targets(targets: &[Target]) -> Result<(), RegistryError> {
        if targets.len() > 32 {
            return Err(RegistryError::Capacity);
        }
        if !targets.iter().any(|t| t.enabled) {
            return Err(RegistryError::Invalid);
        }
        let mut ids = HashSet::new();
        for t in targets {
            if !ids.insert(&t.id)
                || meshed_core::targets::validate_target_fields(&t.id, &t.url, &t.target_ref)
                    .is_err()
                || meshed_core::targets::validate_checkpoint_namespace(&t.checkpoint_namespace)
                    .is_err()
            {
                return Err(RegistryError::Invalid);
            }
        }
        Ok(())
    }
    pub async fn preview_enrollment(
        &self,
        id: &str,
        revision: u64,
        mut repository: Repository,
        validator: &impl TargetValidator,
    ) -> Result<EnrollmentPreview, RegistryError> {
        if self.revision != revision {
            return Err(RegistryError::StaleRevision);
        }
        if self.repositories.contains_key(id) {
            return Err(RegistryError::Invalid);
        }
        repository.paused = true;
        let mut candidate = self.clone();
        candidate
            .repositories
            .insert(id.to_owned(), repository.clone());
        candidate.check()?;
        validator.validate(&repository, &repository.targets).await?;
        Ok(EnrollmentPreview {
            id: id.into(),
            revision,
            repository,
        })
    }
    pub async fn preview_targets(
        &self,
        id: &str,
        revision: u64,
        targets: Vec<Target>,
        validator: &impl TargetValidator,
    ) -> Result<TargetPreview, RegistryError> {
        if revision != self.revision {
            return Err(RegistryError::StaleRevision);
        }
        Self::check_targets(&targets)?;
        let repo = self.repositories.get(id).ok_or(RegistryError::Invalid)?;
        let mut candidate = self.clone();
        candidate
            .repositories
            .get_mut(id)
            .ok_or(RegistryError::Invalid)?
            .targets = targets.clone();
        candidate.check()?;
        validator.validate(repo, &targets).await?;
        Ok(TargetPreview {
            repository_id: id.into(),
            revision,
            targets,
            original: repo.clone(),
        })
    }
    pub async fn apply_targets(
        &mut self,
        preview: TargetPreview,
        validator: &impl TargetValidator,
    ) -> Result<(), RegistryError> {
        if self.revision != preview.revision {
            return Err(RegistryError::StaleRevision);
        }
        let repo = self
            .repositories
            .get(&preview.repository_id)
            .ok_or(RegistryError::Invalid)?;
        if *repo != preview.original {
            return Err(RegistryError::StaleRevision);
        }
        Self::check_targets(&preview.targets)?;
        validator.validate(repo, &preview.targets).await?;
        let mut candidate = self.clone();
        candidate
            .repositories
            .get_mut(&preview.repository_id)
            .ok_or(RegistryError::Invalid)?
            .targets = preview.targets.clone();
        candidate.check()?;
        let next = self
            .revision
            .checked_add(1)
            .ok_or(RegistryError::Capacity)?;
        self.repositories
            .get_mut(&preview.repository_id)
            .ok_or(RegistryError::Invalid)?
            .targets = preview.targets;
        self.revision = next;
        Ok(())
    }
}

/// Registry transactions anchor all file operations to a verified private directory.
pub struct RegistryStore {
    path: std::path::PathBuf,
}
struct Transaction {
    dir: std::fs::File,
    _lock: std::fs::File,
    name: std::ffi::CString,
    original: std::fs::Metadata,
    bytes: Vec<u8>,
    registry: Registry,
}
// A concurrent fork may keep a duplicate descriptor until exec. Closing only
// ours would leave the next transaction blocked by our own lock.
impl Drop for Transaction {
    fn drop(&mut self) {
        let _ = self._lock.unlock();
    }
}
fn open_at(
    dir: &std::fs::File,
    name: &std::ffi::CStr,
    flags: i32,
    mode: libc::mode_t,
) -> Result<std::fs::File, RegistryError> {
    use std::os::fd::{AsRawFd, FromRawFd};
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            mode as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(RegistryError::Io(std::io::Error::last_os_error()));
    }
    Ok(unsafe { std::fs::File::from_raw_fd(fd) })
}
fn private_file(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.is_file()
        && meta.uid() == unsafe { libc::geteuid() }
        && meta.mode() & 0o7777 == 0o600
        && meta.nlink() == 1
}
fn read_registry(
    dir: &std::fs::File,
    name: &std::ffi::CStr,
) -> Result<(std::fs::Metadata, Vec<u8>), RegistryError> {
    use std::io::Read;
    let file = open_at(dir, name, libc::O_RDONLY, 0)?;
    let meta = file.metadata()?;
    if !private_file(&meta) {
        return Err(RegistryError::Invalid);
    }
    let mut bytes = Vec::new();
    file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 1024 * 1024 {
        return Err(RegistryError::Capacity);
    }
    Ok((meta, bytes))
}
impl RegistryStore {
    pub fn new(path: std::path::PathBuf) -> Self {
        Self { path }
    }
    fn directory(&self) -> Result<(std::fs::File, std::ffi::CString), RegistryError> {
        use std::os::unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        };
        let parent = self.path.parent().ok_or(RegistryError::Invalid)?;
        let canonical = std::fs::canonicalize(parent)?;
        let dir = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(canonical)?;
        let meta = dir.metadata()?;
        if !meta.is_dir()
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.mode() & 0o7777 != 0o700
        {
            return Err(RegistryError::Invalid);
        }
        let name = std::ffi::CString::new(
            self.path
                .file_name()
                .ok_or(RegistryError::Invalid)?
                .as_bytes(),
        )
        .map_err(|_| RegistryError::Invalid)?;
        Ok((dir, name))
    }
    fn original_name(name: &std::ffi::CStr) -> Result<std::ffi::CString, RegistryError> {
        let mut bytes = name.to_bytes().to_vec();
        bytes.extend_from_slice(b".v2");
        std::ffi::CString::new(bytes).map_err(|_| RegistryError::Invalid)
    }
    fn verified(
        dir: &std::fs::File,
        name: &std::ffi::CStr,
        bytes: &[u8],
    ) -> Result<Registry, RegistryError> {
        let registry = Registry::parse(bytes)?;
        if let Some(pin) = registry.v2_sha256 {
            let (_, original) = read_registry(dir, &Self::original_name(name)?)?;
            let old = Registry::parse(&original)?;
            if old.revision >= registry.revision || old.upgrade_v2()?.v2_sha256 != Some(pin) {
                return Err(RegistryError::Invalid);
            }
        }
        Ok(registry)
    }
    pub fn load(&self) -> Result<Registry, RegistryError> {
        let (dir, name) = self.directory()?;
        let (_, bytes) = read_registry(&dir, &name)?;
        Self::verified(&dir, &name, &bytes)
    }
    /// Caller holds the runner lease. The registry flock protects comparison,
    /// backup of the original bytes and publication as a single transaction.
    pub fn commit_backups(&self, before: &Registry, after: &Registry) -> Result<(), RegistryError> {
        let tx = self.locked_read()?;
        if &tx.registry != before || before.revision.checked_add(1) != Some(after.revision) {
            return Err(RegistryError::StaleRevision);
        }
        after.check()?;
        let expected = if before.version == 2 {
            before.upgrade_v2()?.v2_sha256
        } else {
            before.v2_sha256
        };
        if after.version != 3
            || after.v2_sha256 != expected
            || before.repositories != after.repositories
        {
            return Err(RegistryError::Invalid);
        }
        if serde_json::to_vec(after)
            .map_err(|_| RegistryError::Invalid)?
            .len()
            > 1024 * 1024
        {
            return Err(RegistryError::Capacity);
        }
        if before.version == 2 {
            let copy = Self::original_name(&tx.name)?;
            match Self::publish_bytes(&tx, &tx.bytes, Some(&copy)) {
                Ok(()) => {}
                Err(RegistryError::Io(error))
                    if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            if read_registry(&tx.dir, &copy)?.1 != tx.bytes {
                return Err(RegistryError::StaleRevision);
            }
            tx.dir.sync_all()?;
        }
        Self::publish(&tx, after)?;
        if self.load().as_ref().ok() != Some(after) {
            return Err(RegistryError::PublicationUncertain(std::io::Error::other(
                "registry verification failed",
            )));
        }
        Ok(())
    }
    fn locked_read(&self) -> Result<Transaction, RegistryError> {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::MetadataExt;
        let (dir, name) = self.directory()?;
        let lock_name = std::ffi::CString::new(format!(".{}.lock", name.to_string_lossy()))
            .map_err(|_| RegistryError::Invalid)?;
        let lock = open_at(&dir, &lock_name, libc::O_RDWR | libc::O_CREAT, 0o600)?;
        let meta = lock.metadata()?;
        if !private_file(&meta) {
            return Err(RegistryError::Invalid);
        }
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(RegistryError::Io(std::io::Error::last_os_error()));
        }
        let check = open_at(&dir, &lock_name, libc::O_RDONLY, 0)?.metadata()?;
        if !private_file(&check) || check.dev() != meta.dev() || check.ino() != meta.ino() {
            return Err(RegistryError::Invalid);
        }
        let (original, bytes) = read_registry(&dir, &name)?;
        let registry = Self::verified(&dir, &name, &bytes)?;
        Ok(Transaction {
            dir,
            _lock: lock,
            name,
            original,
            bytes,
            registry,
        })
    }
    fn publish(tx: &Transaction, registry: &Registry) -> Result<(), RegistryError> {
        let bytes = serde_json::to_vec(registry).map_err(|_| RegistryError::Invalid)?;
        if bytes.len() > 1024 * 1024 {
            return Err(RegistryError::Capacity);
        }
        Self::publish_bytes(tx, &bytes, None)
    }
    // Both publications are anchored in the locked directory. The archive
    // must never replace a file, even if it appeared during preparation.
    fn publish_bytes(
        tx: &Transaction,
        bytes: &[u8],
        archive: Option<&std::ffi::CStr>,
    ) -> Result<(), RegistryError> {
        use std::io::{Read, Write};
        use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
        let mut random = [0u8; 16];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
        let suffix: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let temp_name =
            std::ffi::CString::new(format!(".{}.{suffix}.tmp", tx.name.to_string_lossy()))
                .map_err(|_| RegistryError::Invalid)?;
        let mut temp = open_at(
            &tx.dir,
            &temp_name,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            0o600,
        )?;
        let temp_meta = temp.metadata()?;
        let prepared = (|| -> Result<(), RegistryError> {
            temp.write_all(bytes)?;
            temp.sync_all()?;
            let (current, current_bytes) = read_registry(&tx.dir, &tx.name)?;
            if current.dev() != tx.original.dev()
                || current.ino() != tx.original.ino()
                || current_bytes != tx.bytes
            {
                return Err(RegistryError::StaleRevision);
            }
            let fd = tx.dir.as_raw_fd();
            let from = temp_name.as_ptr();
            // The strings and directory remain live throughout each syscall.
            let result = if let Some(copy) = archive {
                #[cfg(target_os = "macos")]
                unsafe {
                    libc::renameatx_np(fd, from, fd, copy.as_ptr(), libc::RENAME_EXCL)
                }
                #[cfg(target_os = "linux")]
                unsafe {
                    libc::syscall(
                        libc::SYS_renameat2,
                        fd,
                        from,
                        fd,
                        copy.as_ptr(),
                        libc::RENAME_NOREPLACE,
                    ) as i32
                }
                #[cfg(not(any(target_os = "macos", target_os = "linux")))]
                return Err(RegistryError::Io(std::io::ErrorKind::Unsupported.into()));
            } else {
                unsafe { libc::renameat(fd, from, fd, tx.name.as_ptr()) }
            };
            if result != 0 {
                return Err(RegistryError::Io(std::io::Error::last_os_error()));
            }
            Ok(())
        })();
        if let Err(error) = prepared {
            if open_at(&tx.dir, &temp_name, libc::O_RDONLY, 0)
                .and_then(|f| f.metadata().map_err(Into::into))
                .is_ok_and(|m| {
                    m.is_file() && m.dev() == temp_meta.dev() && m.ino() == temp_meta.ino()
                })
            {
                unsafe {
                    libc::unlinkat(tx.dir.as_raw_fd(), temp_name.as_ptr(), 0);
                }
            }
            return Err(error);
        }
        tx.dir
            .sync_all()
            .map_err(RegistryError::PublicationUncertain)
    }
    pub async fn apply_targets(
        &self,
        preview: TargetPreview,
        validator: &impl TargetValidator,
    ) -> Result<Registry, RegistryError> {
        self.apply_targets_pinned(preview, validator, |_, _| async { Ok(()) })
            .await
    }
    pub async fn apply_targets_pinned<F, Fut>(
        &self,
        preview: TargetPreview,
        validator: &impl TargetValidator,
        before_publish: F,
    ) -> Result<Registry, RegistryError>
    where
        F: FnOnce(Registry, Registry) -> Fut,
        Fut: std::future::Future<Output = Result<(), RegistryError>>,
    {
        let tx = self.locked_read()?;
        let mut registry = tx.registry.clone();
        registry.apply_targets(preview, validator).await?;
        before_publish(tx.registry.clone(), registry.clone()).await?;
        Self::publish(&tx, &registry)?;
        Ok(registry)
    }
    pub async fn apply_enrollment(
        &self,
        preview: EnrollmentPreview,
        validator: &impl TargetValidator,
    ) -> Result<Registry, RegistryError> {
        self.apply_enrollment_pinned(preview, validator, |_, _| async { Ok(()) })
            .await
    }
    pub async fn apply_enrollment_pinned<F, Fut>(
        &self,
        preview: EnrollmentPreview,
        validator: &impl TargetValidator,
        before_publish: F,
    ) -> Result<Registry, RegistryError>
    where
        F: FnOnce(Registry, Registry) -> Fut,
        Fut: std::future::Future<Output = Result<(), RegistryError>>,
    {
        let tx = self.locked_read()?;
        let mut registry = tx.registry.clone();
        if registry.revision != preview.revision {
            return Err(RegistryError::StaleRevision);
        }
        if registry.repositories.contains_key(&preview.id) || !preview.repository.paused {
            return Err(RegistryError::Invalid);
        }
        let mut candidate = registry.clone();
        candidate
            .repositories
            .insert(preview.id.clone(), preview.repository.clone());
        candidate.check()?;
        validator
            .validate(&preview.repository, &preview.repository.targets)
            .await?;
        registry.revision = registry
            .revision
            .checked_add(1)
            .ok_or(RegistryError::Capacity)?;
        registry.repositories.insert(preview.id, preview.repository);
        before_publish(tx.registry.clone(), registry.clone()).await?;
        Self::publish(&tx, &registry)?;
        Ok(registry)
    }
    pub async fn set_paused(
        &self,
        id: &str,
        expected_revision: u64,
        paused: bool,
    ) -> Result<Registry, RegistryError> {
        self.set_paused_pinned(id, expected_revision, paused, |_, _| async { Ok(()) })
            .await
    }
    pub async fn set_paused_pinned<F, Fut>(
        &self,
        id: &str,
        expected_revision: u64,
        paused: bool,
        before_publish: F,
    ) -> Result<Registry, RegistryError>
    where
        F: FnOnce(Registry, Registry) -> Fut,
        Fut: std::future::Future<Output = Result<(), RegistryError>>,
    {
        let tx = self.locked_read()?;
        let mut registry = tx.registry.clone();
        if registry.revision != expected_revision {
            return Err(RegistryError::StaleRevision);
        }
        registry
            .repositories
            .get_mut(id)
            .ok_or(RegistryError::Invalid)?
            .paused = paused;
        registry.revision = registry
            .revision
            .checked_add(1)
            .ok_or(RegistryError::Capacity)?;
        before_publish(tx.registry.clone(), registry.clone()).await?;
        Self::publish(&tx, &registry)?;
        Ok(registry)
    }
    /// Call while holding the runner lease. The registry flock remains held throughout inspection.
    pub async fn inspect_locked<F, Fut, T>(&self, inspect: F) -> Result<T, RegistryError>
    where
        F: FnOnce(Registry) -> Fut,
        Fut: std::future::Future<Output = Result<T, RegistryError>>,
    {
        let tx = self.locked_read()?;
        inspect(tx.registry.clone()).await
    }
}

// Keep the durable v2/v3 images and their receipt fingerprints byte compatible.
// The adapter decodes them into one source set without rewriting the store,
// probing a repository or acquiring credentials.
impl Registry {
    fn valid_order(&self, source: &str, order: &[meshed_protocol::TargetId]) -> bool {
        self.sources.contains_key(source)
            && !order.is_empty()
            && order.len()
                == self
                    .bindings
                    .values()
                    .filter(|b| b.source_id.0 == source)
                    .count()
            && order.iter().collect::<HashSet<_>>().len() == order.len()
            && order.iter().all(|id| {
                self.bindings
                    .get(&id.0)
                    .is_some_and(|b| b.source_id.0 == source)
            })
    }

    pub fn set_sync_order(
        &mut self,
        source: &str,
        order: Vec<meshed_protocol::TargetId>,
    ) -> Result<(), meshed_protocol::backup::BackupError> {
        if !self.valid_order(source, &order) {
            return Err(meshed_protocol::backup::BackupError::Invalid);
        }
        self.sync_order.insert(source.into(), order);
        Ok(())
    }

    pub fn normalized_sources(
        &self,
    ) -> Result<BTreeMap<String, meshed_core::source::Source>, RegistryError> {
        use meshed_core::source::{Binding, ProfileRef, Role, Source, Storage};
        use meshed_protocol::backup::{Role as WireRole, SourceMode, Transport};
        use sha2::{Digest, Sha256};
        self.check()?;
        let mut all = BTreeMap::new();
        for (id, repo) in &self.repositories {
            let bindings = repo
                .targets
                .iter()
                .map(|t| Binding {
                    id: meshed_core::TargetId(t.id.clone()),
                    revision: self.revision,
                    profile: None,
                    role: None,
                    enabled: t.enabled,
                    url: t.url.clone(),
                    target_ref: t.target_ref.clone(),
                    checkpoint_namespace: Some(t.checkpoint_namespace.clone()),
                    remote_id: None,
                    byte_limit: None,
                    consent_digest: None,
                })
                .collect();
            all.insert(
                id.clone(),
                Source {
                    id: id.clone(),
                    revision: self.revision,
                    root: repo.source.clone().into(),
                    storage: Storage::Existing {
                        common_dir: Some(repo.common_dir.clone().into()),
                    },
                    branch: repo.branch.clone(),
                    groups: repo
                        .groups
                        .iter()
                        .map(|g| (g.path.clone(), g.commit_message.clone()))
                        .collect(),
                    exclusions: vec![],
                    paused: repo.paused,
                    inbound_reviewed: false,
                    bindings,
                },
            );
        }
        for (id, folder) in &self.sources {
            let mut bindings = Vec::new();
            for b in self
                .bindings
                .values()
                .filter(|b| b.source_id == folder.source_id)
            {
                let profile = self
                    .profiles
                    .get(&b.profile_id.0)
                    .ok_or(RegistryError::Invalid)?;
                let generation = match &profile.transport {
                    Transport::Isolated { grant } => Some(grant.generation),
                    Transport::Local => Some(profile.revision.0),
                    _ => None,
                };
                let bytes = serde_json::to_vec(&(&b.owner, &b.access))
                    .map_err(|_| RegistryError::Invalid)?;
                bindings.push(Binding {
                    id: meshed_core::TargetId(b.binding_id.0.clone()),
                    revision: b.revision.0,
                    profile: Some(ProfileRef {
                        id: b.profile_id.0.clone(),
                        revision: b.profile_revision.0,
                        generation,
                    }),
                    role: Some(match b.role {
                        WireRole::Primary => Role::Primary,
                        WireRole::Copy => Role::Copy,
                    }),
                    enabled: true,
                    url: b.location.url.clone(),
                    target_ref: b.device_ref.clone(),
                    checkpoint_namespace: None,
                    remote_id: b.remote_id,
                    byte_limit: Some(profile.effective_byte_limit()),
                    consent_digest: Some(Sha256::digest(bytes).into()),
                });
            }
            // Earlier images had only the map's deterministic traversal.
            if let Some(order) = self.sync_order.get(id) {
                bindings.sort_by_key(|binding| order.iter().position(|t| t.0 == binding.id.0));
            }
            let source = Source {
                id: id.clone(),
                revision: self.revision,
                root: folder.path.clone().into(),
                storage: Storage::Private {
                    existing_common_dir: folder.common_dir.as_ref().map(Into::into),
                },
                branch: meshed_core::backup::history::DEVICE_REF
                    .trim_start_matches("refs/heads/")
                    .into(),
                groups: vec![],
                exclusions: folder
                    .exclusions
                    .iter()
                    .map(|p| p.decode().map_err(|_| RegistryError::Invalid))
                    .collect::<Result<_, _>>()?,
                paused: folder.paused || folder.mode != SourceMode::Sync,
                inbound_reviewed: folder.mode == SourceMode::Sync,
                bindings,
            };
            if all.insert(id.clone(), source).is_some() {
                return Err(RegistryError::Invalid);
            }
        }
        Ok(all)
    }

    pub fn sync_targets(
        &self,
        id: &meshed_protocol::RootId,
    ) -> Result<Vec<meshed_protocol::TargetId>, RegistryError> {
        let sources = self.normalized_sources()?;
        let source = sources.get(&id.0).ok_or(RegistryError::Invalid)?;
        Ok(source
            .sync_targets()
            .map_err(|_| RegistryError::Validation)?
            .into_iter()
            .map(|t| meshed_protocol::TargetId(t.0))
            .collect())
    }
}

#[cfg(test)]
#[path = "../tests/unit/registry_lock.rs"]
mod lock_tests;
