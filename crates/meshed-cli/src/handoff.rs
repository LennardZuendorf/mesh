//! Side-by-side replacement of an unloaded, receipt-owned empty trial job.
use crate::{
    install,
    skills::{self, Pin, Profile},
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
};

const JOURNAL: &CStr = c"managed-handoff.json";
const STAGE: &CStr = c"managed-handoff.stage";
const JOB: &CStr = c"mesh.backup.local.plist";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Package {
    daemon: PathBuf,
    version: String,
    team: String,
    code_hash: String,
    daemon_sha256: String,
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
}

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Journal {
    pending: Option<Change>,
    prior: Option<Change>,
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn error() -> String {
    "The stopped managed-job handoff is blocked. It requires two verified side-by-side versions, an unloaded job, an empty trial runtime and no active launcher or skill binding.".to_owned()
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

fn package(daemon: &Path) -> io::Result<Package> {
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
    let dir = app.parent().ok_or_else(bad)?;
    let version = dir
        .file_name()
        .and_then(|p| p.to_str())
        .ok_or_else(bad)?
        .to_owned();
    if version.is_empty()
        || !version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    {
        return Err(bad());
    }
    let info = Command::new("/usr/libexec/PlistBuddy")
        .env_clear()
        .args(["-c", "Print :CFBundleShortVersionString"])
        .arg(app.join("Contents/Info.plist"))
        .output()?;
    if !info.status.success() || info.stdout.strip_suffix(b"\n") != Some(version.as_bytes()) {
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
    if !help.status.success()
        || !String::from_utf8_lossy(&help.stdout)
            .lines()
            .any(|line| line == meshed_core::ownership::MANAGED_HANDOFF_SUPPORT)
    {
        return Err(bad());
    }
    let daemon_sha256 = crate::inventory::fingerprint(daemon).ok_or_else(bad)?;
    Ok(Package {
        daemon: daemon.into(),
        version,
        team,
        code_hash,
        daemon_sha256,
    })
}

pub(crate) fn loaded() -> Option<bool> {
    if !cfg!(target_os = "macos") {
        return Some(false);
    }
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    loaded_domains(["gui", "user"].map(|domain| {
        Command::new("/bin/launchctl")
            .env_clear()
            .args(["print", &format!("{domain}/{uid}/mesh.backup.local")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .ok()
            .and_then(|code| code.code())
    }))
}

fn loaded_domains(codes: [Option<i32>; 2]) -> Option<bool> {
    if codes.contains(&Some(0)) {
        Some(true)
    } else if codes == [Some(113), Some(113)] {
        Some(false)
    } else {
        None
    }
}

fn unloaded() -> io::Result<()> {
    if loaded() == Some(false) {
        Ok(())
    } else {
        Err(invalid())
    }
}

struct Paths {
    base: PathBuf,
    runtime: PathBuf,
    state: PathBuf,
    agents: PathBuf,
}

impl Paths {
    fn new(home: &Path) -> Self {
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

fn registry(base: &File) -> io::Result<String> {
    let bytes = skills::entry_bytes(base, c"registry.json", true)?.ok_or_else(invalid)?;
    let registry: serde_json::Value = serde_json::from_slice(&bytes)?;
    if registry["version"] != 2
        || registry["revision"].as_u64().is_none()
        || registry["repositories"]
            .as_object()
            .is_none_or(|entries| !entries.is_empty())
        || registry.as_object().is_none_or(|fields| {
            fields.iter().any(|(key, value)| {
                !matches!(key.as_str(), "version" | "revision" | "repositories")
                    && (!matches!(
                        key.as_str(),
                        "profiles" | "sources" | "bindings" | "sync_order"
                    ) || value.as_object().is_none_or(|map| !map.is_empty()))
            })
        })
    {
        return Err(invalid());
    }
    Ok(digest(&bytes))
}

fn no_bindings(store: Option<&File>) -> io::Result<()> {
    let Some(store) = store else { return Ok(()) };
    for (name, field) in [(c"launcher.json", "active"), (c"state.json", "owned")] {
        if let Some(bytes) = skills::entry_bytes(store, name, true)? {
            let item: serde_json::Value = serde_json::from_slice(&bytes)?;
            let empty = if field == "active" {
                item.get(field).is_some_and(serde_json::Value::is_null)
            } else {
                item[field]
                    .as_object()
                    .is_some_and(|owned| owned.is_empty())
            };
            if !empty || !item.get("pending").is_some_and(serde_json::Value::is_null) {
                return Err(invalid());
            }
        }
    }
    Ok(())
}

fn available(
    profile: &Profile,
    paths: &Paths,
    unloaded: impl Fn() -> io::Result<()>,
) -> io::Result<()> {
    if meshed_core::ownership::existing_owner(&profile.home).is_some()
        || !missing(&paths.runtime.join("daemon.sock"))
    {
        return Err(invalid());
    }
    unloaded()?;
    no_bindings(profile.storage(false)?.as_ref())
}

fn opened(profile: &Profile, path: &Path) -> io::Result<(Vec<Pin>, File)> {
    let (pins, file) = profile.walk(path, false)?;
    Ok((pins, file.ok_or_else(invalid)?))
}

fn release_line(version: &str) -> Option<(&str, &str)> {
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
    Some((major, minor))
}

fn common(root: &Package, next: &Package) -> bool {
    let line = release_line(&root.version);
    line.is_some()
        && line == release_line(&next.version)
        && root.team == next.team
        && root.version != next.version
        && root.daemon.ancestors().nth(5) == next.daemon.ancestors().nth(5)
}

fn empty_writer_state(path: &Path) -> io::Result<()> {
    for entry in std::fs::read_dir(path)? {
        if entry?.file_name() != "runner.lock" {
            return Err(invalid());
        }
    }
    Ok(())
}

fn review(
    profile: &Profile,
    paths: &Paths,
    verify: impl Fn(&Path) -> io::Result<Package>,
    unloaded: impl Fn() -> io::Result<()>,
    candidate: Option<&Path>,
) -> io::Result<Change> {
    available(profile, paths, unloaded)?;
    let (base, base_file) = opened(profile, &paths.base)?;
    let (runtime, _) = opened(profile, &paths.runtime)?;
    let (state, _) = opened(profile, &paths.state)?;
    empty_writer_state(&paths.state)?;
    let (agents, agents_file) = opened(profile, &paths.agents)?;
    let history = journal(&base_file)?;
    if let Some(change) = history.pending {
        if change.rollback != candidate.is_none()
            || candidate.is_some_and(|path| path != change.new.daemon)
            || (base, runtime, state, agents)
                != (
                    change.base.clone(),
                    change.runtime.clone(),
                    change.state.clone(),
                    change.agents.clone(),
                )
            || registry(&base_file)? != change.registry
            || verify(&change.old.daemon)? != change.old
            || verify(&change.new.daemon)? != change.new
            || !common(&change.old, &change.new)
        {
            return Err(invalid());
        }
        let current = skills::entry_bytes(&agents_file, JOB, true)?.ok_or_else(invalid)?;
        let current = owner(&profile.home, &base_file, &current)?;
        if current != change.old.daemon && current != change.new.daemon {
            return Err(invalid());
        }
        return Ok(change);
    }
    let plist = skills::entry_bytes(&agents_file, JOB, true)?.ok_or_else(invalid)?;
    let old = verify(&owner(&profile.home, &base_file, &plist)?)?;
    let registry = registry(&base_file)?;
    let new = match candidate {
        Some(daemon) => verify(daemon)?,
        None => {
            let prior = history.prior.ok_or_else(invalid)?;
            if old != prior.new || prior.registry != registry {
                return Err(invalid());
            }
            verify(&prior.old.daemon).and_then(|prior_binary| {
                if prior_binary == prior.old {
                    Ok(prior_binary)
                } else {
                    Err(invalid())
                }
            })?
        }
    };
    if !common(&old, &new) {
        return Err(invalid());
    }
    Ok(Change {
        rollback: candidate.is_none(),
        old,
        new,
        base,
        runtime,
        state,
        agents,
        registry,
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
    change: Change,
    verify: impl Fn(&Path) -> io::Result<Package>,
    unloaded: impl Fn() -> io::Result<()>,
) -> io::Result<()> {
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
    {
        return Err(invalid());
    }
    runtime.try_lock()?;
    if !install::private(&paths.runtime.join("daemon.lock"), false) {
        return Err(invalid());
    }
    let daemon = skills::open_at(&runtime, c"daemon.lock", libc::O_RDONLY, 0)?;
    daemon.try_lock()?;
    let _runner = meshed_core::acquire_lock(&paths.state.join("runner.lock"))
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::other("runner exclusion is retained or busy"))?;
    let bindings = profile.storage(true)?.ok_or_else(invalid)?;
    let _bindings = skills::lock(&bindings)?;
    available(profile, paths, &unloaded)?;
    empty_writer_state(&paths.state)?;
    if !common(&change.old, &change.new)
        || registry(&base)? != change.registry
        || verify(&change.old.daemon)? != change.old
        || verify(&change.new.daemon)? != change.new
    {
        return Err(invalid());
    }
    let old = install::managed_job(&profile.home, &change.old.daemon).into_bytes();
    let new = install::managed_job(&profile.home, &change.new.daemon).into_bytes();
    let mut history = journal(&base)?;
    let job = skills::entry_bytes(&agents, JOB, true)?.ok_or_else(invalid)?;
    if history
        .pending
        .as_ref()
        .is_some_and(|pending| *pending != change)
        || (history.pending.is_none() && job != old)
        || owner(&profile.home, &base, &job)?.as_path()
            != if job == new {
                &change.new.daemon
            } else {
                &change.old.daemon
            }
    {
        return Err(invalid());
    }
    if history.pending.is_none() {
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
        unloaded()?;
        if opened(profile, &paths.agents)?.0 != change.agents
            || opened(profile, &paths.base)?.0 != change.base
        {
            return Err(invalid());
        }
        swap(&base, &agents)?;
        if skills::entry_bytes(&base, STAGE, true)?.as_deref() != Some(&old) {
            let _ = swap(&base, &agents);
            return Err(invalid());
        }
    } else if job != new {
        return Err(invalid());
    }
    unloaded()?;
    if skills::entry_bytes(&agents, JOB, true)?.as_deref() != Some(&new) {
        return Err(invalid());
    }
    if let Some(found) = skills::entry_bytes(&base, STAGE, true)? {
        if found != old {
            return Err(invalid());
        }
        skills::unlink_at(&base, STAGE)?;
    }
    history.prior = Some(change);
    history.pending = None;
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
            return review(&profile, &paths, package, unloaded, candidate).map(|_| ());
        }
        review(&profile, &paths, package, unloaded, Some(&current))
            .or_else(|_| review(&profile, &paths, package, unloaded, None))
            .map(|_| ())
    };
    check().is_ok()
}

pub(crate) fn wizard() -> Result<(), String> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Ok(());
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
    print!("Stopped managed job [upgrade/rollback/skip] (skip): ");
    io::stdout().flush().map_err(|e| e.to_string())?;
    let mut line = String::new();
    io::stdin()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    let candidate = match line.trim() {
        "upgrade" => Some(next.as_path()),
        "rollback" => None,
        _ => return Ok(()),
    };
    let change = review(&profile, &paths, package, unloaded, candidate).map_err(|_| error())?;
    println!("Current definition: {}", change.old.daemon.display());
    println!("Approved replacement: {}", change.new.daemon.display());
    println!("Publishing this definition authorizes startup at next login.");
    print!("Apply this stopped-job handoff? [y/N] ");
    io::stdout().flush().map_err(|e| e.to_string())?;
    line.clear();
    io::stdin()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    if line.trim().eq_ignore_ascii_case("y") {
        apply(&profile, &paths, change, package, unloaded).map_err(|_| error())?;
        println!("Published the reviewed login job. It can start at next login.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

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
            version,
            team: "A1B2C3D4E5".into(),
            code_hash: "a".repeat(40),
            daemon_sha256: digest(path.as_os_str().as_encoded_bytes()),
        })
    }

    fn fixture() -> (tempfile::TempDir, Profile, Paths, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let profile = Profile::new(home.clone()).unwrap();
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
    fn stopped_owned_job_upgrades_and_rolls_back_using_separate_reviewed_actions() {
        let (_dir, profile, paths, old, new) = fixture();
        let noop = || Ok(());
        let change = review(&profile, &paths, fixture_version, noop, Some(&new)).unwrap();
        let job = paths.agents.join("mesh.backup.local.plist");
        assert_eq!(
            fs::read_to_string(&job).unwrap(),
            install::managed_job(&profile.home, &old)
        );
        apply(&profile, &paths, change, fixture_version, noop).unwrap();
        assert_eq!(
            fs::read_to_string(&job).unwrap(),
            install::managed_job(&profile.home, &new)
        );
        let rollback = review(&profile, &paths, fixture_version, noop, None).unwrap();
        apply(&profile, &paths, rollback, fixture_version, noop).unwrap();
        assert_eq!(
            fs::read_to_string(job).unwrap(),
            install::managed_job(&profile.home, &old)
        );
    }

    #[test]
    fn interruption_after_exchange_recovers_exact_stored_handoff_without_switching_twice() {
        let (_dir, profile, paths, old, new) = fixture();
        let noop = || Ok(());
        let change = review(&profile, &paths, fixture_version, noop, Some(&new)).unwrap();
        let (_, base) = opened(&profile, &paths.base).unwrap();
        let (_, agents) = opened(&profile, &paths.agents).unwrap();
        let plist = install::managed_job(&profile.home, &new);
        skills::save_json(
            &base,
            JOURNAL,
            &Journal {
                pending: Some(change.clone()),
                prior: None,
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
        assert_eq!(
            skills::entry_bytes(&base, STAGE, true).unwrap().unwrap(),
            install::managed_job(&profile.home, &old).into_bytes()
        );
        assert!(review(&profile, &paths, fixture_version, noop, None).is_err());
        assert!(review(&profile, &paths, fixture_version, noop, Some(&old)).is_err());
        let retained = review(&profile, &paths, fixture_version, noop, Some(&new)).unwrap();
        assert_eq!(retained, change);
        apply(&profile, &paths, retained, fixture_version, noop).unwrap();
        assert_eq!(
            skills::entry_bytes(&agents, JOB, true).unwrap().unwrap(),
            plist.into_bytes()
        );
        assert!(!pending_at(&paths.base).unwrap());
    }

    #[test]
    fn changed_launch_definition_or_runtime_data_blocks_handoff() {
        let (_dir, profile, paths, _old, new) = fixture();
        let noop = || Ok(());
        let change = review(&profile, &paths, fixture_version, noop, Some(&new)).unwrap();
        let job = paths.agents.join("mesh.backup.local.plist");
        let current = fs::read(&job).unwrap();
        assert!(
            apply(&profile, &paths, change.clone(), fixture_version, || Err(
                invalid()
            ))
            .is_err()
        );
        fs::write(
            paths.base.join("registry.json"),
            br#"{"version":2,"revision":2,"repositories":{"existing":{}}}"#,
        )
        .unwrap();
        assert!(apply(&profile, &paths, change, fixture_version, noop).is_err());
        assert_eq!(fs::read(job).unwrap(), current);
    }
}

#[cfg(test)]
mod blockers {
    use super::*;
    use std::fs;

    #[test]
    fn loaded_job_in_either_domain_blocks_even_when_the_other_probe_is_uncertain() {
        assert_eq!(loaded_domains([Some(113), Some(113)]), Some(false));
        assert_eq!(loaded_domains([Some(113), Some(0)]), Some(true));
        assert_eq!(loaded_domains([Some(0), None]), Some(true));
        assert_eq!(loaded_domains([Some(113), None]), None);
        assert_eq!(loaded_domains([Some(113), Some(1)]), None);
    }

    #[test]
    fn launcher_and_skill_receipts_block_owned_handoff() {
        let home = tempfile::tempdir().unwrap();
        let profile = Profile::new(home.path().canonicalize().unwrap()).unwrap();
        let store = profile.storage(true).unwrap().unwrap();
        skills::save_json(
            &store,
            c"launcher.json",
            &serde_json::json!({"active":{"owned":true},"pending":null}),
        )
        .unwrap();
        assert!(no_bindings(Some(&store)).is_err());
        skills::save_json(
            &store,
            c"launcher.json",
            &serde_json::json!({"active":null,"pending":null}),
        )
        .unwrap();
        skills::save_json(
            &store,
            c"state.json",
            &serde_json::json!({"owned":{"mesh":{}},"pending":null}),
        )
        .unwrap();
        assert!(no_bindings(Some(&store)).is_err());
        skills::save_json(
            &store,
            c"state.json",
            &serde_json::json!({"owned":{},"pending":null}),
        )
        .unwrap();
        no_bindings(Some(&store)).unwrap();
        let state = profile.home.join("state");
        fs::create_dir(&state).unwrap();
        fs::write(state.join("backup-claims.required"), b"retained").unwrap();
        assert!(empty_writer_state(&state).is_err());
    }
}
