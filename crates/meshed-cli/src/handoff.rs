//! Exclusive side-by-side replacement of a receipt-owned managed writer.
use crate::{
    install, launcher,
    skills::{self, Binding, Pin, Profile},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::{CStr, CString},
    fs::File,
    io::{self, IsTerminal, Write},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[path = "managed_launch.rs"]
pub(crate) mod launch;

const JOURNAL: &CStr = c"managed-handoff.json";
const STAGE: &CStr = c"managed-handoff.stage";
const JOB: &CStr = c"mesh.backup.local.plist";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Package {
    pub(super) daemon: PathBuf,
    pub(super) version: String,
    team: String,
    code_hash: String,
    daemon_sha256: String,
    #[serde(default)]
    binding: Option<Binding>,
    #[serde(default)]
    template: Option<String>,
    #[serde(default)]
    pub(super) start_reservation: Option<bool>,
}

impl Package {
    pub(super) fn same_build(&self, other: &Self) -> bool {
        self.team == other.team
            && self.version == other.version
            && self.code_hash == other.code_hash
            && self.daemon_sha256 == other.daemon_sha256
    }

    pub(super) fn compatible_upgrade(&self, next: &Self) -> bool {
        self.team == next.team
            && matches!((release_line(&self.version),release_line(&next.version)),
            (Some((current, old)), Some((candidate, new))) if current == candidate && new > old)
    }

    fn accepts(&self, verified: &Self) -> bool {
        self.daemon == verified.daemon
            && self.version == verified.version
            && self.team == verified.team
            && self.code_hash == verified.code_hash
            && self.daemon_sha256 == verified.daemon_sha256
            && self
                .binding
                .as_ref()
                .is_none_or(|binding| Some(binding) == verified.binding.as_ref())
            && self
                .template
                .as_ref()
                .is_none_or(|template| Some(template) == verified.template.as_ref())
            && self
                .start_reservation
                .is_none_or(|supported| Some(supported) == verified.start_reservation)
    }

    fn binding(&self) -> io::Result<&Binding> {
        self.binding.as_ref().ok_or_else(invalid)
    }

    fn template(&self) -> io::Result<&str> {
        self.template.as_deref().ok_or_else(invalid)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Change {
    rollback: bool,
    old: Package,
    new: Package,
    base: Vec<Pin>,
    runtime: Vec<Pin>,
    state: Vec<Pin>,
    agents: Vec<Pin>,
    registry: String,
    #[serde(default)]
    stopped_registry: Option<String>,
    #[serde(default)]
    registered: Option<launch::Registration>,
    #[serde(default)]
    launcher: launcher::Handoff,
    #[serde(default)]
    skills: skills::Handoff,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Journal {
    pending: Option<Change>,
    prior: Option<Change>,
    #[serde(default)]
    approved_stop: Option<launch::Registration>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Review {
    change: Change,
    registered: Option<launch::Registration>,
    owner: Option<[u64; 4]>,
    registry: String,
    registry_revision: u64,
}

fn hydrate(change: &mut Change, verify: &impl Fn(&Path) -> io::Result<Package>) -> io::Result<()> {
    for pin in [&mut change.old, &mut change.new] {
        let verified = verify(&pin.daemon)?;
        if !pin.accepts(&verified) {
            return Err(invalid());
        }
        *pin = verified;
    }
    Ok(())
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn error() -> String {
    "The managed handoff is blocked. Check the two signed versioned packages, the owned login job and bindings, and any retained writer exclusion. Run mesh install again to inspect a pending handoff.".to_owned()
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn missing(path: &Path) -> bool {
    path.symlink_metadata()
        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

pub(super) fn package(daemon: &Path) -> io::Result<Package> {
    let bad = invalid;
    if !cfg!(target_os = "macos")
        || daemon.canonicalize()? != daemon
        || !daemon.ends_with("Mesh.app/Contents/MacOS/meshed-daemon")
    {
        return Err(bad());
    }
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    for part in daemon.ancestors() {
        let m = part.symlink_metadata()?;
        let system = part == Path::new("/Applications")
            && m.uid() == 0
            && m.gid() == 80
            && m.mode() & 0o7777 == 0o775;
        if ![0, uid].contains(&m.uid())
            || (!system && m.mode() & 0o022 != 0)
            || (part == daemon && (!m.is_file() || m.nlink() != 1 || m.mode() & 0o111 == 0))
            || (part != daemon && !m.is_dir())
        {
            return Err(bad());
        }
    }
    let app = daemon.ancestors().nth(3).ok_or_else(bad)?;
    let info = Command::new("/usr/libexec/PlistBuddy")
        .env_clear()
        .args(["-c", "Print :CFBundleShortVersionString"])
        .arg(app.join("Contents/Info.plist"))
        .output()?;
    if !info.status.success() {
        return Err(bad());
    }
    let version = std::str::from_utf8(
        info.stdout
            .strip_suffix(
                b"
",
            )
            .ok_or_else(bad)?,
    )
    .map_err(|_| bad())?
    .to_owned();
    if release_line(&version).is_none() {
        return Err(bad());
    }
    let verified = Command::new("/usr/bin/codesign")
        .env_clear()
        .args([
            "--verify",
            "--strict",
            "--deep",
            "-R=anchor apple generic and identifier \"com.meshed.status\"",
        ])
        .arg(app)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !verified.success() {
        return Err(bad());
    }
    let output = Command::new("/usr/bin/codesign")
        .env_clear()
        .args(["-dv", "--verbose=4"])
        .arg(app)
        .output()?;
    if !output.status.success() {
        return Err(bad());
    }
    let summary = std::str::from_utf8(&output.stderr).map_err(|_| bad())?;
    let field = |key| {
        summary
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .ok_or_else(bad)
            .map(str::to_owned)
    };
    let team = field("TeamIdentifier=")?;
    let code_hash = field("CDHash=")?;
    if team.len() != 10
        || !team
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        || code_hash.len() != 40
        || !code_hash.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(bad());
    }
    let help = Command::new(daemon).env_clear().arg("--help").output()?;
    let output = String::from_utf8_lossy(&help.stdout);
    if !help.status.success()
        || !output
            .lines()
            .any(|line| line == meshed_core::ownership::MANAGED_HANDOFF_SUPPORT)
    {
        return Err(bad());
    }
    let daemon_sha256 = crate::inventory::fingerprint(daemon).ok_or_else(bad)?;
    let binding = Binding::from_version(daemon.with_file_name("mesh"), &version, Some(&team))?;
    let template = binding.packaged_template()?;
    Ok(Package {
        daemon: daemon.into(),
        version,
        team,
        code_hash,
        daemon_sha256,
        binding: Some(binding),
        template: Some(template),
        start_reservation: Some(
            output
                .lines()
                .any(|line| line == meshed_core::ownership::MANAGED_START_SUPPORT),
        ),
    })
}

pub(crate) use launch::loaded;

fn stopped(runtime: &Path) -> io::Result<()> {
    if missing(&runtime.join("daemon.sock")) {
        Ok(())
    } else {
        Err(invalid())
    }
}

pub(super) struct Paths {
    pub(super) base: PathBuf,
    pub(super) runtime: PathBuf,
    pub(super) state: PathBuf,
    pub(super) agents: PathBuf,
}

impl Paths {
    pub(super) fn new(home: &Path) -> Self {
        let base = home.join(".local/share/mesh");
        Self {
            runtime: base.join("runtime"),
            state: base.join("state"),
            base,
            agents: home.join("Library/LaunchAgents"),
        }
    }
}

fn journal(base: &File) -> io::Result<Journal> {
    skills::entry_bytes(base, JOURNAL, true)?.map_or_else(
        || Ok(Journal::default()),
        |bytes| serde_json::from_slice(&bytes).map_err(io::Error::other),
    )
}

pub(super) fn pending_at(base: &Path) -> io::Result<bool> {
    meshed_core::ownership::managed_handoff_pending(base)
}

pub(super) fn inspected_pending(base: &Path) -> io::Result<bool> {
    let pending = pending_at(base)?;
    let path = base.join(meshed_core::ownership::MANAGED_HANDOFF_JOURNAL);
    if !pending && missing(&path) {
        return Ok(false);
    }
    let bytes = meshed_core::config::read_regular_bounded(&path, 1024 * 1024)?;
    let journal: Journal = serde_json::from_slice(&bytes)?;
    if journal.pending.is_some() != pending {
        return Err(invalid());
    }
    Ok(pending)
}

fn receipt_name(bytes: &[u8]) -> io::Result<CString> {
    CString::new(format!("login-{}.path", digest(bytes))).map_err(|_| invalid())
}

fn owner(home: &Path, base: &File, plist: &[u8]) -> io::Result<PathBuf> {
    let id = receipt_name(plist)?;
    let bytes = skills::entry_bytes(base, &id, true)?.ok_or_else(invalid)?;
    let daemon: PathBuf = String::from_utf8(bytes).map_err(|_| invalid())?.into();
    if install::managed_job(home, &daemon).as_bytes() != plist {
        return Err(invalid());
    }
    Ok(daemon)
}

pub(super) fn installed_package(profile: &Profile) -> io::Result<PathBuf> {
    let paths = Paths::new(&profile.home);
    let (_, base) = opened(profile, &paths.base)?;
    let (_, agents) = opened(profile, &paths.agents)?;
    let plist = skills::entry_bytes(&agents, JOB, true)?.ok_or_else(invalid)?;
    owner(&profile.home, &base, &plist)
}

pub(super) fn check_installed_bindings(profile: &Profile, daemon: &Path) -> io::Result<()> {
    check_installed_bindings_with(profile, daemon, package)
}

fn check_installed_bindings_with(
    profile: &Profile,
    daemon: &Path,
    verify: impl Fn(&Path) -> io::Result<Package>,
) -> io::Result<()> {
    if pending_at(&Paths::new(&profile.home).base)? {
        return Err(invalid());
    }
    let installed = verify(daemon)?;
    let binding = installed.binding()?;
    let storage = profile.storage(false)?;
    launcher::Handoff::review(profile, storage.as_ref(), binding, binding)?;
    skills::Handoff::review(
        profile,
        storage.as_ref(),
        binding,
        binding,
        installed.template()?,
    )?;
    Ok(())
}

pub(super) fn check_binding_route(profile: &Profile, binding: &Binding) -> io::Result<()> {
    check_binding_route_with(profile, binding, &launch::Launchctl)
}

fn check_binding_route_with(
    profile: &Profile,
    binding: &Binding,
    jobs: &impl launch::Scheduler,
) -> io::Result<()> {
    let paths = Paths::new(&profile.home);
    if pending_at(&paths.base)? {
        return Err(invalid());
    }
    let job = paths.agents.join("mesh.backup.local.plist");
    if missing(&job) {
        if jobs.inspect(&profile.home, &[])?.is_some() {
            return Err(invalid());
        }
    } else {
        let expected = binding.cli.with_file_name("meshed-daemon");
        if installed_package(profile)? != expected {
            return Err(invalid());
        }
        jobs.inspect(&profile.home, &[&expected])?;
    }
    Ok(())
}

fn registry(base: &File) -> io::Result<String> {
    Ok(registry_snapshot(base)?.0)
}

pub(super) fn registry_snapshot(base: &File) -> io::Result<(String, u64)> {
    let bytes = skills::entry_bytes_bounded(base, c"registry.json", true, install::REGISTRY_LIMIT)?
        .ok_or_else(invalid)?;
    let strict: meshed_protocol::StrictValue = serde_json::from_slice(&bytes)?;
    let registry = strict.0;
    if !matches!(registry["version"].as_u64(), Some(2 | 3)) || !registry["repositories"].is_object()
    {
        return Err(invalid());
    }
    let revision = registry["revision"].as_u64().ok_or_else(invalid)?;
    Ok((digest(&bytes), revision))
}

pub(super) fn opened(profile: &Profile, path: &Path) -> io::Result<(Vec<Pin>, File)> {
    let (pins, file) = profile.walk(path, false)?;
    Ok((pins, file.ok_or_else(invalid)?))
}

fn release_line(version: &str) -> Option<((&str, &str), u64)> {
    let mut parts = version.split('.');
    let major = parts.next()?;
    let minor = parts.next()?;
    let patch = parts.next()?;
    if parts.next().is_some()
        || [major, minor, patch]
            .into_iter()
            .any(|part| part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }
    Some(((major, minor), patch.parse().ok()?))
}

fn versions_root(package: &Package) -> Option<(&Path, bool)> {
    let bundle_parent = package.daemon.ancestors().nth(4)?;
    if bundle_parent.file_name()? == package.version.as_str() {
        Some((bundle_parent.parent()?, true))
    } else {
        Some((bundle_parent, false))
    }
}

fn common(root: &Package, next: &Package, rollback: bool) -> bool {
    let compatible = if rollback {
        next.compatible_upgrade(root)
    } else {
        root.compatible_upgrade(next)
    };
    compatible
        && matches!(
            (versions_root(root), versions_root(next)),
            (Some((before, old_versioned)), Some((after, new_versioned)))
                if before == after && (if rollback { old_versioned } else { new_versioned })
        )
}

// A concurrent fork may keep a duplicate descriptor until exec. Closing only
// our copy would leave the next review or apply blocked by our own lock.
struct HandoffLock<T: std::borrow::Borrow<File>>(T);

impl<T: std::borrow::Borrow<File>> Drop for HandoffLock<T> {
    fn drop(&mut self) {
        let _ = self.0.borrow().unlock();
    }
}

fn lock_daemon(path: &Path, runtime: &File) -> io::Result<HandoffLock<File>> {
    if !install::private(&path.join("daemon.lock"), false) {
        return Err(invalid());
    }
    let daemon = skills::open_at(runtime, c"daemon.lock", libc::O_RDONLY, 0)?;
    daemon.try_lock()?;
    Ok(HandoffLock(daemon))
}

struct ReviewedOwner<'a> {
    endpoint: Option<[u64; 4]>,
    _runtime_lease: Option<HandoffLock<&'a File>>,
}

fn review_owner<'a>(
    path: &Path,
    runtime: &'a File,
    registered: Option<&launch::Registration>,
    jobs: &impl launch::Scheduler,
) -> io::Result<ReviewedOwner<'a>> {
    let owner = launch::runtime_owner(path, registered, jobs)?;
    if owner.is_some() {
        return Ok(ReviewedOwner {
            endpoint: owner,
            _runtime_lease: None,
        });
    }
    runtime.try_lock()?;
    let lease = HandoffLock(runtime);
    let _daemon = lock_daemon(path, runtime)?;
    stopped(path)?;
    Ok(ReviewedOwner {
        endpoint: None,
        _runtime_lease: Some(lease),
    })
}

fn review(
    profile: &Profile,
    paths: &Paths,
    verify: impl Fn(&Path) -> io::Result<Package>,
    jobs: &impl launch::Scheduler,
    candidate: Option<&Path>,
) -> io::Result<Review> {
    if meshed_core::ownership::existing_owner(&profile.home).is_some()
        || meshed_core::ownership::managed_start(&paths.base)?.is_some()
    {
        return Err(invalid());
    }
    let (base, base_file) = opened(profile, &paths.base)?;
    let (runtime, runtime_file) = opened(profile, &paths.runtime)?;
    let (state, _) = opened(profile, &paths.state)?;
    let (agents, agents_file) = opened(profile, &paths.agents)?;
    let history = journal(&base_file)?;
    let storage = profile.storage(false)?;
    let plist = skills::entry_bytes(&agents_file, JOB, true)?.ok_or_else(invalid)?;
    let current = owner(&profile.home, &base_file, &plist)?;
    let (observed_registry, registry_revision) = registry_snapshot(&base_file)?;
    if let Some(mut change) = history.pending {
        hydrate(&mut change, &verify)?;
        if change.rollback != candidate.is_none()
            || candidate.is_some_and(|path| path != change.new.daemon)
            || (base, runtime, state, agents)
                != (
                    change.base.clone(),
                    change.runtime.clone(),
                    change.state.clone(),
                    change.agents.clone(),
                )
            || !common(&change.old, &change.new, change.rollback)
            || (current != change.old.daemon && current != change.new.daemon)
            || change
                .stopped_registry
                .as_ref()
                .is_some_and(|pin| pin != &observed_registry)
        {
            return Err(invalid());
        }
        let registered = jobs.inspect(&profile.home, &[&change.old.daemon, &change.new.daemon])?;
        let reviewed = review_owner(&paths.runtime, &runtime_file, registered.as_ref(), jobs)?;
        change.launcher.validate(profile, storage.as_ref())?;
        change.skills.validate(profile, storage.as_ref())?;
        return Ok(Review {
            change,
            registered,
            owner: reviewed.endpoint,
            registry: observed_registry,
            registry_revision,
        });
    }
    let old = verify(&current)?;
    let registered = jobs.inspect(&profile.home, &[&old.daemon])?;
    let reviewed = review_owner(&paths.runtime, &runtime_file, registered.as_ref(), jobs)?;
    let new = match candidate {
        Some(daemon) => verify(daemon)?,
        None => {
            let prior = history.prior.ok_or_else(invalid)?;
            if !prior.new.accepts(&old) {
                return Err(invalid());
            }
            verify(&prior.old.daemon).and_then(|prior_binary| {
                if prior.old.accepts(&prior_binary) {
                    Ok(prior_binary)
                } else {
                    Err(invalid())
                }
            })?
        }
    };
    if !common(&old, &new, candidate.is_none()) {
        return Err(invalid());
    }
    let launcher =
        launcher::Handoff::review(profile, storage.as_ref(), old.binding()?, new.binding()?)?;
    let skills = skills::Handoff::review(
        profile,
        storage.as_ref(),
        old.binding()?,
        new.binding()?,
        new.template()?,
    )?;
    let change = Change {
        rollback: candidate.is_none(),
        old,
        new,
        base,
        runtime,
        state,
        agents,
        registry: observed_registry.clone(),
        stopped_registry: None,
        registered: registered.clone(),
        launcher,
        skills,
    };
    Ok(Review {
        change,
        registered,
        owner: reviewed.endpoint,
        registry: observed_registry,
        registry_revision,
    })
}

fn write_private(dir: &File, name: &CStr, bytes: &[u8]) -> io::Result<()> {
    let temp = CString::new(format!("handoff-{}", skills::random_tag()?))?;
    let mut file = skills::open_at(
        dir,
        &temp,
        libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY,
        0o600,
    )?;
    file.write_all(bytes)?;
    file.sync_all()?;
    skills::move_at(dir, &temp, name, false)
}

fn swap(base: &File, agents: &File) -> io::Result<()> {
    // SAFETY: the descriptors and NUL-terminated constant names remain valid.
    #[cfg(target_os = "macos")]
    let status = unsafe {
        libc::renameatx_np(
            base.as_raw_fd(),
            STAGE.as_ptr(),
            agents.as_raw_fd(),
            JOB.as_ptr(),
            libc::RENAME_SWAP,
        )
    };
    // SAFETY: the descriptors and NUL-terminated constant names remain valid.
    #[cfg(target_os = "linux")]
    let status = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            base.as_raw_fd(),
            STAGE.as_ptr(),
            agents.as_raw_fd(),
            JOB.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let status = {
        let _ = (base.as_raw_fd(), agents.as_raw_fd());
        return Err(io::ErrorKind::Unsupported.into());
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    base.sync_all()?;
    agents.sync_all()
}

fn apply(
    profile: &Profile,
    paths: &Paths,
    approved: Review,
    verify: impl Fn(&Path) -> io::Result<Package>,
    jobs: &impl launch::Scheduler,
) -> io::Result<()> {
    // All installer writes share the binding store exclusion. The journal
    // pauses both verified binaries before the managed registration is stopped.
    let Review {
        mut change,
        registered: approved_registration,
        owner: approved_owner,
        registry: approved_registry,
        registry_revision: _,
    } = approved;
    let bindings = profile.storage(true)?.ok_or_else(invalid)?;
    let _bindings = HandoffLock(skills::lock(&bindings)?);
    let binding_store = Pin::from(&bindings.metadata()?);
    let (base_pin, base) = opened(profile, &paths.base)?;
    let (runtime_pin, runtime) = opened(profile, &paths.runtime)?;
    let (state_pin, _) = opened(profile, &paths.state)?;
    let (agents_pin, agents) = opened(profile, &paths.agents)?;
    if (base_pin, runtime_pin, state_pin, agents_pin)
        != (
            change.base.clone(),
            change.runtime.clone(),
            change.state.clone(),
            change.agents.clone(),
        )
        || meshed_core::ownership::existing_owner(&profile.home).is_some()
        || meshed_core::ownership::managed_start(&paths.base)?.is_some()
        || !common(&change.old, &change.new, change.rollback)
        || verify(&change.old.daemon)? != change.old
        || verify(&change.new.daemon)? != change.new
    {
        return Err(invalid());
    }
    let old = install::managed_job(&profile.home, &change.old.daemon).into_bytes();
    let new = install::managed_job(&profile.home, &change.new.daemon).into_bytes();
    let mut history = journal(&base)?;
    if let Some(pending) = &mut history.pending {
        hydrate(pending, &verify)?;
    }
    let job = skills::entry_bytes(&agents, JOB, true)?.ok_or_else(invalid)?;
    if history
        .pending
        .as_ref()
        .is_some_and(|pending| *pending != change)
        || (history.pending.is_none() && job != old)
        || (job != old && job != new)
        || owner(&profile.home, &base, &job)?.as_path()
            != if job == new {
                &change.new.daemon
            } else {
                &change.old.daemon
            }
    {
        return Err(invalid());
    }
    change.launcher.validate(profile, Some(&bindings))?;
    change.skills.validate(profile, Some(&bindings))?;
    let packages = [change.old.daemon.as_path(), change.new.daemon.as_path()];
    let registered = jobs.inspect(&profile.home, &packages)?;
    if registered != approved_registration {
        return Err(invalid());
    }
    let runner = meshed_core::acquire_lock(&paths.state.join("runner.lock"))
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::other("runner exclusion is retained or busy"))?;
    let mut _runtime_lease = None;
    let idle_lease = if approved_owner.is_none() {
        // An idle registration has no process to authenticate. Keep the
        // runtime exclusive while disarming it and publishing the replacement.
        runtime.try_lock()?;
        _runtime_lease = Some(HandoffLock(&runtime));
        Some(lock_daemon(&paths.runtime, &runtime)?)
    } else {
        None
    };
    if registry(&base)? != approved_registry {
        return Err(invalid());
    }
    if history.pending.is_none()
        && (jobs.inspect(&profile.home, &[&change.old.daemon])? != change.registered
            || registered != change.registered
            || change.launcher
                != launcher::Handoff::review(
                    profile,
                    Some(&bindings),
                    change.old.binding()?,
                    change.new.binding()?,
                )?
            || change.skills
                != skills::Handoff::review(
                    profile,
                    Some(&bindings),
                    change.old.binding()?,
                    change.new.binding()?,
                    change.new.template()?,
                )?)
    {
        return Err(invalid());
    }
    if launch::runtime_owner(&paths.runtime, registered.as_ref(), jobs)? != approved_owner
        || jobs.inspect(&profile.home, &packages)? != approved_registration
    {
        return Err(invalid());
    }
    if let Some(registered) = registered {
        if !runner.owns_path(&paths.state.join("runner.lock")) {
            return Err(invalid());
        }
        history.pending = Some(change.clone());
        history.approved_stop = Some(registered.clone());
        skills::save_json(&base, JOURNAL, &history)?;
        jobs.stop(&profile.home, &registered, approved_owner)?;
    }
    if idle_lease.is_none() {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match runtime.try_lock() {
                Ok(()) => {
                    _runtime_lease = Some(HandoffLock(&runtime));
                    break;
                }
                Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
    stopped(&paths.runtime)?;
    let _daemon = match idle_lease {
        Some(daemon) => daemon,
        None => lock_daemon(&paths.runtime, &runtime)?,
    };
    let revalidate = || -> io::Result<()> {
        if meshed_core::ownership::existing_owner(&profile.home).is_some()
            || jobs.inspect(&profile.home, &packages)?.is_some()
            || opened(profile, &paths.agents)?.0 != change.agents
            || opened(profile, &paths.base)?.0 != change.base
            || opened(profile, &paths.runtime)?.0 != change.runtime
            || opened(profile, &paths.state)?.0 != change.state
            || Pin::from(&profile.storage(false)?.ok_or_else(invalid)?.metadata()?) != binding_store
            || !runner.owns_path(&paths.state.join("runner.lock"))
        {
            return Err(invalid());
        }
        stopped(&paths.runtime)
    };
    revalidate()?;
    if verify(&change.old.daemon)? != change.old || verify(&change.new.daemon)? != change.new {
        return Err(invalid());
    }
    let stopped_registry = registry(&base)?;
    if change
        .stopped_registry
        .as_ref()
        .is_some_and(|pin| pin != &stopped_registry)
        || approved_registry != stopped_registry
    {
        return Err(invalid());
    }
    if change.stopped_registry.is_none() {
        change.stopped_registry = Some(stopped_registry);
        history.pending = Some(change.clone());
        skills::save_json(&base, JOURNAL, &history)?;
    }
    let archive = CString::new(format!("handoff-{}.plist", digest(&old)))?;
    match skills::entry_bytes(&base, &archive, true)? {
        None => write_private(&base, &archive, &old)?,
        Some(found) if found == old => {}
        _ => return Err(invalid()),
    }
    let id = receipt_name(&new)?;
    let recorded = change.new.daemon.as_os_str().as_encoded_bytes();
    match skills::entry_bytes(&base, &id, true)? {
        None => write_private(&base, &id, recorded)?,
        Some(found) if found == recorded => {}
        _ => return Err(invalid()),
    }
    if job == old {
        match skills::entry_bytes(&base, STAGE, true)? {
            None => write_private(&base, STAGE, &new)?,
            Some(found) if found == new => {}
            _ => return Err(invalid()),
        }
        revalidate()?;
        swap(&base, &agents)?;
        if skills::entry_bytes(&base, STAGE, true)?.as_deref() != Some(&old) {
            let _ = swap(&base, &agents);
            return Err(invalid());
        }
    } else if job != new {
        return Err(invalid());
    }
    revalidate()?;
    if skills::entry_bytes(&agents, JOB, true)?.as_deref() != Some(&new) {
        return Err(invalid());
    }
    if let Some(found) = skills::entry_bytes(&base, STAGE, true)? {
        if found != old {
            return Err(invalid());
        }
        skills::unlink_at(&base, STAGE)?;
    }
    change.launcher.apply(profile, &bindings)?;
    change.skills.apply(profile, &bindings)?;
    if verify(&change.old.daemon)? != change.old || verify(&change.new.daemon)? != change.new {
        return Err(invalid());
    }
    change.launcher.validate_applied(profile, &bindings)?;
    change.skills.validate_applied(profile, &bindings)?;
    revalidate()?;
    if registry(&base)? != approved_registry
        || meshed_core::ownership::managed_start(&paths.base)?.is_some()
        || skills::entry_bytes(&base, STAGE, true)?.is_some()
    {
        return Err(invalid());
    }
    let published = skills::entry_bytes(&agents, JOB, true)?.ok_or_else(invalid)?;
    if published != new || owner(&profile.home, &base, &published)? != change.new.daemon {
        return Err(invalid());
    }
    history.prior = Some(Change {
        launcher: launcher::Handoff::default(),
        skills: skills::Handoff::default(),
        ..change
    });
    history.pending = None;
    history.approved_stop = None;
    skills::save_json(&base, JOURNAL, &history)
}

pub(crate) fn eligible() -> bool {
    let check = || {
        let profile = Profile::current()?;
        let paths = Paths::new(&profile.home);
        let current = crate::package::verified_cli().map_err(io::Error::other)?;
        let current = current.with_file_name("meshed-daemon");
        let (_, base) = opened(&profile, &paths.base)?;
        let prior = journal(&base)?;
        if let Some(change) = prior.pending {
            let candidate = (!change.rollback).then_some(current.as_path());
            return review(&profile, &paths, package, &launch::Launchctl, candidate).map(|_| ());
        }
        review(
            &profile,
            &paths,
            package,
            &launch::Launchctl,
            Some(&current),
        )
        .or_else(|_| review(&profile, &paths, package, &launch::Launchctl, None))
        .map(|_| ())
    };
    check().is_ok()
}

pub(crate) fn wizard() -> Result<Option<PathBuf>, String> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Ok(None);
    }
    let profile = Profile::current().map_err(|_| error())?;
    let paths = Paths::new(&profile.home);
    let next = crate::package::verified_cli()?.with_file_name("meshed-daemon");
    let (_, base) = opened(&profile, &paths.base).map_err(|_| error())?;
    if let Some(pending) = journal(&base).map_err(|_| error())?.pending {
        let direction = if pending.rollback {
            "rollback"
        } else {
            "upgrade"
        };
        println!(
            "An interrupted {direction} can only resume in its original direction. Choose {direction} or skip."
        );
    }
    print!("Managed job [upgrade/rollback/skip] (skip): ");
    io::stdout().flush().map_err(|e| e.to_string())?;
    let mut line = String::new();
    io::stdin()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    let candidate = match line.trim() {
        "upgrade" => Some(next.as_path()),
        "rollback" => None,
        _ => return Ok(None),
    };
    let approved =
        review(&profile, &paths, package, &launch::Launchctl, candidate).map_err(|_| error())?;
    let change = &approved.change;
    println!("Original definition {}", change.old.daemon.display());
    println!("Reviewed replacement {}", change.new.daemon.display());
    if change.stopped_registry.is_none() && change.registry != approved.registry {
        println!(
            "The registry changed while draining. Review the current configuration before approving recovery."
        );
    }
    println!(
        "Registry revision {} · digest {}",
        approved.registry_revision, approved.registry
    );
    if let Some(registration) = &approved.registered {
        println!(
            "Stop the managed job registered for {}.",
            registration.daemon().display()
        );
    }
    if let Some(path) = change.launcher.path() {
        println!("Switch owned launcher {}", path.display());
    }
    for path in change.skills.paths() {
        println!("Switch owned skill {}", path.display());
    }
    println!(
        "Reuse the existing registry, writer state and pending work. Publishing this definition authorizes startup at next login."
    );
    print!("Apply this managed handoff? [y/N] ");
    io::stdout().flush().map_err(|e| e.to_string())?;
    line.clear();
    io::stdin()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    if line.trim().eq_ignore_ascii_case("y") {
        let activated = change.new.daemon.clone();
        apply(&profile, &paths, approved, package, &launch::Launchctl).map_err(|_| error())?;
        println!("Published the reviewed login job. It can start at next login.");
        return Ok(Some(activated));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::RefCell,
        fs,
        os::unix::{fs::PermissionsExt, net::UnixListener},
    };

    #[derive(Default)]
    struct Jobs {
        registration: RefCell<Option<launch::Registration>>,
        fail: bool,
        mutate_registry_on_stop: bool,
        authenticated_pid: Option<u32>,
    }

    impl launch::Scheduler for Jobs {
        fn inspect(&self, _: &Path, _: &[&Path]) -> io::Result<Option<launch::Registration>> {
            if self.fail {
                return Err(invalid());
            }
            Ok(self.registration.borrow().clone())
        }

        fn authenticate(
            &self,
            _: &Path,
            registration: &launch::Registration,
            _: [u64; 4],
        ) -> io::Result<()> {
            if registration.pid() != self.authenticated_pid {
                return Err(invalid());
            }
            Ok(())
        }

        fn stop(
            &self,
            home: &Path,
            registration: &launch::Registration,
            owner: Option<[u64; 4]>,
        ) -> io::Result<()> {
            let paths = Paths::new(home);
            assert_eq!(
                launch::runtime_owner(&paths.runtime, Some(registration), self)?,
                owner
            );
            assert!(pending_at(&Paths::new(home).base)?);
            assert_eq!(
                self.registration.borrow_mut().take().as_ref(),
                Some(registration)
            );
            if owner.is_some() {
                fs::remove_file(paths.runtime.join("daemon.sock"))?;
            }
            if self.mutate_registry_on_stop {
                fs::write(
                    Paths::new(home).base.join("registry.json"),
                    br#"{"version":3,"revision":88,"repositories":{},"sources":{"a":{}}}"#,
                )?;
            }
            Ok(())
        }
    }

    fn fixture_version(path: &Path) -> io::Result<Package> {
        let version = path
            .ancestors()
            .nth(4)
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        Ok(Package {
            daemon: path.into(),
            binding: Some(Binding {
                cli: path.with_file_name("mesh"),
                sha256: digest(path.as_os_str().as_encoded_bytes()),
                version: version.clone(),
                team: "A1B2C3D4E5".into(),
                // SAFETY: geteuid has no preconditions.
                uid: unsafe { libc::geteuid() },
            }),
            version,
            team: "A1B2C3D4E5".into(),
            code_hash: "a".repeat(40),
            daemon_sha256: digest(path.as_os_str().as_encoded_bytes()),
            template: Some(String::from("{{MESH_VERIFY}}")),
            start_reservation: Some(true),
        })
    }

    fn fixture() -> (tempfile::TempDir, Profile, Paths, PathBuf, PathBuf) {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let home = dir.path().canonicalize().unwrap();
        let mut profile = Profile::new(home.clone()).unwrap();
        profile.command_paths = vec![home.join("bin")];
        let paths = Paths::new(&home);
        for dir in [&paths.runtime, &paths.state, &paths.agents] {
            fs::create_dir_all(dir).unwrap();
        }
        let write_private = |path: &Path, bytes: &[u8]| {
            fs::write(path, bytes).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        };
        write_private(
            &paths.base.join("registry.json"),
            br#"{"version":2,"revision":1,"repositories":{}}"#,
        );
        write_private(&paths.runtime.join("daemon.lock"), b"");
        let binary = |version| {
            home.join("bundles")
                .join(version)
                .join("Mesh.app/Contents/MacOS/meshed-daemon")
        };
        let old = binary("0.3.2");
        let new = binary("0.3.3");
        let plist = install::managed_job(&home, &old);
        write_private(
            &paths.agents.join("mesh.backup.local.plist"),
            plist.as_bytes(),
        );
        let id = receipt_name(plist.as_bytes()).unwrap();
        write_private(
            &paths.base.join(id.to_str().unwrap()),
            old.as_os_str().as_encoded_bytes(),
        );
        (dir, profile, paths, old, new)
    }

    #[test]
    fn late_edits_to_a_skill_job_or_job_receipt_keep_the_handoff_pending() {
        for edit in ["skill", "job", "job receipt"] {
            let (_dir, profile, paths, old, new) = fixture();
            let jobs = Jobs::default();
            let binding = fixture_version(&old).unwrap().binding.unwrap();
            launcher::fixture_owned(&profile, &binding);
            let skill = skills::fixture_owned(&profile, &binding);
            let destination = match edit {
                "skill" => skill.clone(),
                "job" => paths.agents.join("mesh.backup.local.plist"),
                _ => paths.base.join(
                    receipt_name(install::managed_job(&profile.home, &new).as_bytes())
                        .unwrap()
                        .to_str()
                        .unwrap(),
                ),
            };
            let approved = review(&profile, &paths, fixture_version, &jobs, Some(&new)).unwrap();
            let edited = std::cell::Cell::new(false);
            let verify = |daemon: &Path| -> io::Result<Package> {
                if fs::read_to_string(&skill)?.contains("/0.3.3/") && !edited.replace(true) {
                    fs::write(&destination, b"external edit")?;
                }
                fixture_version(daemon)
            };
            assert!(
                apply(&profile, &paths, approved, verify, &jobs).is_err(),
                "{edit}"
            );
            assert!(edited.get(), "the edit must occur after the skill switch");
            assert_eq!(fs::read(destination).unwrap(), b"external edit");
            let (_, base) = opened(&profile, &paths.base).unwrap();
            assert!(journal(&base).unwrap().pending.is_some());
            assert!(journal(&base).unwrap().prior.is_none());
        }
    }

    #[test]
    fn staging_checks_actual_owned_bindings_and_preserves_a_shadow_command() {
        let (_dir, mut profile, paths, old, new) = fixture();
        let binding = fixture_version(&old).unwrap().binding.unwrap();
        launcher::fixture_owned(&profile, &binding);
        let skill = skills::fixture_owned(&profile, &binding);
        check_installed_bindings_with(&profile, &old, fixture_version).unwrap();
        assert!(check_installed_bindings_with(&profile, &new, fixture_version).is_err());

        let original = fs::read(&skill).unwrap();
        fs::write(&skill, b"edited").unwrap();
        assert!(check_installed_bindings_with(&profile, &old, fixture_version).is_err());
        fs::write(skill, original).unwrap();
        let shadow = profile.home.join("earlier");
        fs::create_dir(&shadow).unwrap();
        let file = shadow.join("mesh");
        let contents = b"#!/bin/sh\nexit 1\n";
        fs::write(&file, contents).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
        profile.command_paths.insert(0, shadow);
        assert!(check_installed_bindings_with(&profile, &old, fixture_version).is_err());
        assert_eq!(fs::read(&file).unwrap(), contents);
        fs::remove_file(file).unwrap();

        let approved = review(
            &profile,
            &paths,
            fixture_version,
            &Jobs::default(),
            Some(&new),
        )
        .unwrap();
        let (_, base) = opened(&profile, &paths.base).unwrap();
        skills::save_json(
            &base,
            JOURNAL,
            &Journal {
                pending: Some(approved.change),
                ..Journal::default()
            },
        )
        .unwrap();
        assert!(check_installed_bindings_with(&profile, &old, fixture_version).is_err());
    }

    #[test]
    fn stopped_owned_job_upgrades_and_rolls_back_using_separate_reviewed_actions() {
        let (_dir, profile, paths, old, new) = fixture();
        let jobs = Jobs::default();
        let change = review(&profile, &paths, fixture_version, &jobs, Some(&new)).unwrap();
        let job = paths.agents.join("mesh.backup.local.plist");
        assert_eq!(
            fs::read_to_string(&job).unwrap(),
            install::managed_job(&profile.home, &old)
        );
        apply(&profile, &paths, change, fixture_version, &jobs).unwrap();
        assert_eq!(
            fs::read_to_string(&job).unwrap(),
            install::managed_job(&profile.home, &new)
        );
        let rollback = review(&profile, &paths, fixture_version, &jobs, None).unwrap();
        apply(&profile, &paths, rollback, fixture_version, &jobs).unwrap();
        assert_eq!(
            fs::read_to_string(job).unwrap(),
            install::managed_job(&profile.home, &old)
        );
    }

    #[test]
    fn loaded_populated_handoff_and_rollback_preserve_work_and_owned_bindings() {
        let (_dir, profile, paths, old, new) = fixture();
        let jobs = Jobs {
            registration: RefCell::new(Some(launch::test_registration(&old, None))),
            ..Jobs::default()
        };
        let registry_path = paths.base.join("registry.json");
        let registry =
            br#"{"version":3,"revision":7,"repositories":{},"sources":{"a":{"paused":false}}}"#;
        fs::write(&registry_path, registry).unwrap();
        fs::write(paths.state.join("pending-work"), b"pending").unwrap();
        fs::write(paths.runtime.join("operations.json"), b"receipts").unwrap();
        let binding = fixture_version(&old).unwrap().binding.unwrap();
        let launcher = launcher::fixture_owned(&profile, &binding);
        let skill = skills::fixture_owned(&profile, &binding);
        assert!(
            check_binding_route_with(
                &profile,
                &fixture_version(&new).unwrap().binding.unwrap(),
                &jobs
            )
            .is_err()
        );
        let approved = review(&profile, &paths, fixture_version, &jobs, Some(&new)).unwrap();
        assert_eq!(approved.change.launcher.path().as_ref(), Some(&launcher));
        assert_eq!(
            approved.change.skills.paths().collect::<Vec<_>>(),
            vec![skill.as_path()]
        );
        apply(&profile, &paths, approved, fixture_version, &jobs).unwrap();
        assert!(jobs.registration.borrow().is_none());
        assert_eq!(fs::read(&registry_path).unwrap(), registry);
        assert_eq!(
            fs::read(paths.state.join("pending-work")).unwrap(),
            b"pending"
        );
        assert_eq!(
            fs::read(paths.runtime.join("operations.json")).unwrap(),
            b"receipts"
        );
        assert!(fs::read_to_string(&launcher).unwrap().contains("/0.3.3/"));
        assert!(fs::read_to_string(&skill).unwrap().contains("/0.3.3/"));
        assert!(check_binding_route_with(&profile, &binding, &jobs).is_err());
        let registry =
            br#"{"version":3,"revision":8,"repositories":{},"sources":{"a":{"paused":false}}}"#;
        fs::write(&registry_path, registry).unwrap();
        let rollback = review(&profile, &paths, fixture_version, &jobs, None).unwrap();
        apply(&profile, &paths, rollback, fixture_version, &jobs).unwrap();
        assert_eq!(fs::read(&registry_path).unwrap(), registry);
        assert_eq!(
            fs::read(paths.state.join("pending-work")).unwrap(),
            b"pending"
        );
        assert_eq!(
            fs::read(paths.runtime.join("operations.json")).unwrap(),
            b"receipts"
        );
        assert!(fs::read_to_string(&launcher).unwrap().contains("/0.3.2/"));
        assert!(fs::read_to_string(&skill).unwrap().contains("/0.3.2/"));
        check_binding_route_with(&profile, &binding, &jobs).unwrap();
    }

    #[test]
    fn idle_registration_and_foreground_writer_block_review_and_apply() {
        let (_dir, profile, paths, old, new) = fixture();
        let registration = launch::test_registration(&old, None);
        let jobs = Jobs {
            registration: RefCell::new(Some(registration.clone())),
            ..Jobs::default()
        };
        let approved = review(&profile, &paths, fixture_version, &jobs, Some(&new)).unwrap();
        let socket = paths.runtime.join("daemon.sock");
        let foreground = UnixListener::bind(&socket).unwrap();
        assert!(review(&profile, &paths, fixture_version, &jobs, Some(&new)).is_err());
        assert!(apply(&profile, &paths, approved.clone(), fixture_version, &jobs).is_err());
        drop(foreground);
        fs::remove_file(&socket).unwrap();
        let owner = File::open(paths.runtime.join("daemon.lock")).unwrap();
        owner.try_lock().unwrap();
        assert!(review(&profile, &paths, fixture_version, &jobs, Some(&new)).is_err());
        assert!(apply(&profile, &paths, approved, fixture_version, &jobs).is_err());
        assert_eq!(*jobs.registration.borrow(), Some(registration));
        assert!(!paths.base.join(JOURNAL.to_str().unwrap()).exists());
        assert_eq!(installed_package(&profile).unwrap(), old);
    }

    #[test]
    fn running_handoff_requires_the_reviewed_authenticated_endpoint() {
        let (_dir, profile, paths, old, new) = fixture();
        let registered_pid = 200;
        let mut jobs = Jobs {
            registration: RefCell::new(Some(launch::test_registration(&old, Some(registered_pid)))),
            authenticated_pid: Some(201),
            ..Jobs::default()
        };
        let socket = paths.runtime.join("daemon.sock");
        let _first = UnixListener::bind(&socket).unwrap();
        assert!(review(&profile, &paths, fixture_version, &jobs, Some(&new)).is_err());
        jobs.authenticated_pid = Some(registered_pid);
        let approved = review(&profile, &paths, fixture_version, &jobs, Some(&new)).unwrap();
        fs::rename(&socket, paths.runtime.join("original.sock")).unwrap();
        let _replacement = UnixListener::bind(&socket).unwrap();
        assert!(apply(&profile, &paths, approved, fixture_version, &jobs).is_err());
        assert!(!pending_at(&paths.base).unwrap());
        assert!(jobs.registration.borrow().is_some());
        let fresh = review(&profile, &paths, fixture_version, &jobs, Some(&new)).unwrap();
        apply(&profile, &paths, fresh, fixture_version, &jobs).unwrap();
        assert!(jobs.registration.borrow().is_none());
        assert_eq!(installed_package(&profile).unwrap(), new);
    }

    #[test]
    fn retained_runner_exclusion_keeps_loaded_job_and_journal_intact() {
        let (_dir, profile, paths, old, new) = fixture();
        let jobs = Jobs {
            registration: RefCell::new(Some(launch::test_registration(&old, None))),
            ..Jobs::default()
        };
        let guard = meshed_core::acquire_lock(&paths.state.join("runner.lock"))
            .unwrap()
            .unwrap();
        let approved = review(&profile, &paths, fixture_version, &jobs, Some(&new)).unwrap();
        assert!(apply(&profile, &paths, approved, fixture_version, &jobs).is_err());
        assert_eq!(
            jobs.registration.into_inner(),
            Some(launch::test_registration(&old, None))
        );
        assert!(guard.owns_path(&paths.state.join("runner.lock")));
        assert!(!pending_at(&paths.base).unwrap());
        assert_eq!(installed_package(&profile).unwrap(), old);
    }

    #[test]
    fn registry_changes_while_stopping_require_a_new_recovery_approval() {
        let (_dir, profile, paths, old, new) = fixture();
        let jobs = Jobs {
            registration: RefCell::new(Some(launch::test_registration(&old, None))),
            mutate_registry_on_stop: true,
            ..Jobs::default()
        };
        let approved = review(&profile, &paths, fixture_version, &jobs, Some(&new)).unwrap();
        assert!(apply(&profile, &paths, approved.clone(), fixture_version, &jobs).is_err());
        assert!(jobs.registration.borrow().is_none());
        assert!(pending_at(&paths.base).unwrap());
        assert_eq!(installed_package(&profile).unwrap(), old);
        assert!(apply(&profile, &paths, approved.clone(), fixture_version, &jobs).is_err());
        let recovery = review(&profile, &paths, fixture_version, &jobs, Some(&new)).unwrap();
        assert_ne!(approved.registry, recovery.registry);
        apply(&profile, &paths, recovery, fixture_version, &jobs).unwrap();
        assert_eq!(installed_package(&profile).unwrap(), new);
    }

    #[tokio::test]
    async fn pending_journal_after_a_session_returns_the_recovery_review() {
        let (_dir, profile, paths, _old, new) = fixture();
        let approved = review(
            &profile,
            &paths,
            fixture_version,
            &Jobs::default(),
            Some(&new),
        )
        .unwrap();
        let (_, base) = opened(&profile, &paths.base).unwrap();
        skills::save_json(
            &base,
            JOURNAL,
            &Journal {
                pending: Some(approved.change),
                ..Journal::default()
            },
        )
        .unwrap();
        let socket = paths.runtime.join("daemon.sock");
        let _unavailable = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let std::ops::ControlFlow::Break(report) =
            crate::setup::after_session(&profile.home).await.unwrap()
        else {
            panic!("continued after handoff");
        };
        assert_eq!(
            report.data["inventory"]["owner_blocking_code"],
            "owner_unverified"
        );
        assert_eq!(report.data["blocking_code"], "handoff_pending");
        assert_eq!(report.data["inventory"]["handoff_pending"], true);
        assert!(pending_at(&paths.base).unwrap());
        for key in [
            "temporary_session",
            "attach",
            "login_startup",
            "local_trial",
        ] {
            assert_eq!(report.data["capabilities"][key], false);
        }
    }

    #[test]
    fn handoff_releases_locks_even_if_another_process_inherited_the_descriptors() {
        let (_dir, _profile, paths, _old, _new) = fixture();
        let runtime = File::open(&paths.runtime).unwrap();
        let daemon = lock_daemon(&paths.runtime, &runtime).unwrap();
        let _inherited_daemon = daemon.0.try_clone().unwrap();
        drop(daemon);
        lock_daemon(&paths.runtime, &runtime).unwrap();
        let jobs = Jobs::default();
        let _inherited_runtime = runtime.try_clone().unwrap();
        let lease = review_owner(&paths.runtime, &runtime, None, &jobs).unwrap();
        let next = File::open(&paths.runtime).unwrap();
        assert!(next.try_lock().is_err());
        drop(lease);
        next.try_lock().unwrap();
    }

    #[test]
    fn newly_loaded_registration_requires_new_stop_review_during_recovery() {
        for load_old in [true, false] {
            let (_dir, profile, paths, old, new) = fixture();
            let jobs = Jobs::default();
            let approved = review(&profile, &paths, fixture_version, &jobs, Some(&new)).unwrap();
            let (_, base) = opened(&profile, &paths.base).unwrap();
            skills::save_json(
                &base,
                JOURNAL,
                &Journal {
                    pending: Some(approved.change.clone()),
                    ..Journal::default()
                },
            )
            .unwrap();
            let daemon = if load_old { &old } else { &new };
            *jobs.registration.borrow_mut() = Some(launch::test_registration(daemon, None));
            assert!(apply(&profile, &paths, approved, fixture_version, &jobs).is_err());
            assert!(jobs.registration.borrow().is_some());
            if !load_old {
                let unavailable = serde_json::json!({"ownership":"unavailable"});
                assert!(!crate::setup::handoff_available(
                    &unavailable,
                    false,
                    || true
                ));
                assert!(crate::setup::handoff_available(
                    &unavailable,
                    pending_at(&paths.base).unwrap(),
                    || review(&profile, &paths, fixture_version, &jobs, Some(&new)).is_ok()
                ));
            }
            let recovery = review(&profile, &paths, fixture_version, &jobs, Some(&new)).unwrap();
            assert_eq!(recovery.registered, *jobs.registration.borrow());
            apply(&profile, &paths, recovery, fixture_version, &jobs).unwrap();
            assert!(jobs.registration.borrow().is_none());
        }
    }

    fn legacy_journal(base: &File, field: &str, change: &Change) {
        let mut document = serde_json::json!({"pending":null,"prior":null});
        let mut entry = serde_json::to_value(change).unwrap();
        for package in ["old", "new"] {
            let package = entry[package].as_object_mut().unwrap();
            package.remove("binding");
            package.remove("template");
        }
        let entry_fields = entry.as_object_mut().unwrap();
        for field in ["stopped_registry", "registered", "launcher", "skills"] {
            entry_fields.remove(field);
        }
        document[field] = entry;
        skills::save_json(base, JOURNAL, &document).unwrap();
    }

    #[test]
    fn previous_journal_recovers_pending_and_completed_changes_against_original_pins() {
        let (_dir, profile, paths, old, new) = fixture();
        let jobs = Jobs::default();
        let approved = review(&profile, &paths, fixture_version, &jobs, Some(&new)).unwrap();
        let (_, base) = opened(&profile, &paths.base).unwrap();
        legacy_journal(&base, "pending", &approved.change);
        let resumed = review(&profile, &paths, fixture_version, &jobs, Some(&new)).unwrap();
        assert_eq!(approved, resumed);
        apply(&profile, &paths, resumed, fixture_version, &jobs).unwrap();
        legacy_journal(&base, "prior", &approved.change);
        let rollback = review(&profile, &paths, fixture_version, &jobs, None).unwrap();
        apply(&profile, &paths, rollback, fixture_version, &jobs).unwrap();
        assert_eq!(installed_package(&profile).unwrap(), old);
    }

    #[test]
    fn service_and_handoff_accept_the_same_bounded_registry_input() {
        let (_dir, profile, paths, _old, new) = fixture();
        let jobs = Jobs::default();
        let registry = paths.base.join("registry.json");
        let mut bytes = fs::read(&registry).unwrap();
        bytes.resize(2 * 1024 * 1024, b' ');
        fs::write(&registry, &bytes).unwrap();
        let change = review(&profile, &paths, fixture_version, &jobs, Some(&new)).unwrap();
        apply(&profile, &paths, change, fixture_version, &jobs).unwrap();
        assert_eq!(fs::read(registry).unwrap(), bytes);
    }

    #[test]
    fn only_a_newer_patch_can_be_staged_as_a_forward_upgrade() {
        let (_dir, _, _, old, new) = fixture();
        let mut current = fixture_version(&old).unwrap();
        current.version = "0.3.9".into();
        let mut candidate = fixture_version(&new).unwrap();
        for v in ["0.3.8", "0.3.9", "0.3.09", "0.4.10", "invalid"] {
            candidate.version = v.into();
            assert!(!current.compatible_upgrade(&candidate));
        }
        candidate.version = "0.3.10".into();
        assert!(current.compatible_upgrade(&candidate));
        assert!(!candidate.compatible_upgrade(&current));
    }

    #[test]
    fn standard_installed_bundle_can_switch_to_a_versioned_sibling_and_back() {
        let (_dir, profile, _paths, old, new) = fixture();
        let mut standard = fixture_version(&old).unwrap();
        standard.daemon = profile
            .home
            .join("bundles/Mesh.app/Contents/MacOS/meshed-daemon");
        let next = fixture_version(&new).unwrap();
        assert!(common(&standard, &next, false));
        assert!(common(&next, &standard, true));
        assert!(!common(&next, &standard, false));
    }

    #[test]
    fn interruption_after_exchange_recovers_exact_stored_handoff_without_switching_twice() {
        let (_dir, profile, paths, old, new) = fixture();
        let jobs = Jobs::default();
        let binding = fixture_version(&old).unwrap().binding.unwrap();
        let launcher = launcher::fixture_owned(&profile, &binding);
        let skill = skills::fixture_owned(&profile, &binding);
        let change = review(&profile, &paths, fixture_version, &jobs, Some(&new)).unwrap();
        let (_, base) = opened(&profile, &paths.base).unwrap();
        let (_, agents) = opened(&profile, &paths.agents).unwrap();
        let plist = install::managed_job(&profile.home, &new);
        skills::save_json(
            &base,
            JOURNAL,
            &Journal {
                pending: Some(change.change.clone()),
                ..Journal::default()
            },
        )
        .unwrap();
        write_private(
            &base,
            &receipt_name(plist.as_bytes()).unwrap(),
            new.as_os_str().as_encoded_bytes(),
        )
        .unwrap();
        write_private(&base, STAGE, plist.as_bytes()).unwrap();
        swap(&base, &agents).unwrap();
        let bindings = profile.storage(false).unwrap().unwrap();
        change.change.launcher.apply(&profile, &bindings).unwrap();
        assert!(fs::read_to_string(&launcher).unwrap().contains("/0.3.3/"));
        assert!(fs::read_to_string(&skill).unwrap().contains("/0.3.2/"));
        assert!(check_binding_route_with(&profile, &binding, &jobs).is_err());
        assert_eq!(
            skills::entry_bytes(&base, STAGE, true).unwrap().unwrap(),
            install::managed_job(&profile.home, &old).into_bytes()
        );
        assert!(review(&profile, &paths, fixture_version, &jobs, None).is_err());
        assert!(review(&profile, &paths, fixture_version, &jobs, Some(&old)).is_err());
        let retained = review(&profile, &paths, fixture_version, &jobs, Some(&new)).unwrap();
        assert_eq!(retained, change);
        apply(&profile, &paths, retained, fixture_version, &jobs).unwrap();
        assert_eq!(
            skills::entry_bytes(&agents, JOB, true).unwrap().unwrap(),
            plist.into_bytes()
        );
        assert!(fs::read_to_string(&launcher).unwrap().contains("/0.3.3/"));
        assert!(fs::read_to_string(&skill).unwrap().contains("/0.3.3/"));
        assert!(!pending_at(&paths.base).unwrap());
    }

    #[test]
    fn changed_launch_definition_or_runtime_data_blocks_handoff() {
        let (_dir, profile, paths, _old, new) = fixture();
        let jobs = Jobs::default();
        let change = review(&profile, &paths, fixture_version, &jobs, Some(&new)).unwrap();
        let job = paths.agents.join("mesh.backup.local.plist");
        let current = fs::read(&job).unwrap();
        assert!(
            apply(
                &profile,
                &paths,
                change.clone(),
                fixture_version,
                &Jobs {
                    fail: true,
                    ..Jobs::default()
                }
            )
            .is_err()
        );
        fs::write(
            paths.base.join("registry.json"),
            br#"{"version":2,"revision":2,"repositories":{"existing":{}}}"#,
        )
        .unwrap();
        assert!(apply(&profile, &paths, change, fixture_version, &jobs).is_err());
        assert_eq!(fs::read(job).unwrap(), current);
    }
}
