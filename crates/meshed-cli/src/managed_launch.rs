//! Inspect only the managed service label and validate its exact launch definition.
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

const LABEL: &str = "mesh.backup.local";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
enum Domain {
    Gui,
    User,
}

impl Domain {
    fn path(self) -> String {
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        match self {
            Self::Gui => format!("gui/{uid}"),
            Self::User => format!("user/{uid}"),
        }
    }

    fn service(self) -> String {
        format!("{}/{LABEL}", self.path())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Registration {
    domain: Domain,
    daemon: PathBuf,
    #[serde(default)]
    pid: Option<u32>,
}

impl Registration {
    pub(crate) fn daemon(&self) -> &Path {
        &self.daemon
    }

    pub(crate) fn pid(&self) -> Option<u32> {
        self.pid
    }
}

pub(crate) trait Scheduler {
    fn inspect(&self, home: &Path, packages: &[&Path]) -> io::Result<Option<Registration>>;
    fn authenticate(
        &self,
        runtime: &Path,
        registration: &Registration,
        endpoint: [u64; 4],
    ) -> io::Result<()>;
    fn stop(
        &self,
        home: &Path,
        registration: &Registration,
        owner: Option<[u64; 4]>,
    ) -> io::Result<()>;
}

pub(crate) struct Launchctl;

pub(super) fn runtime_owner(
    runtime: &Path,
    registration: Option<&Registration>,
    scheduler: &impl Scheduler,
) -> io::Result<Option<[u64; 4]>> {
    let socket = match runtime.join("daemon.sock").symlink_metadata() {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let running = registration.filter(|service| service.pid().is_some());
    match (running, socket) {
        (None, None) => Ok(None),
        (Some(service), Some(socket)) if socket.file_type().is_socket() => {
            let directory = runtime.symlink_metadata()?;
            if !directory.is_dir() || socket.uid() != directory.uid() {
                return Err(invalid());
            }
            let endpoint = [directory.dev(), directory.ino(), socket.dev(), socket.ino()];
            scheduler.authenticate(runtime, service, endpoint)?;
            let current = runtime.join("daemon.sock").symlink_metadata()?;
            let current_directory = runtime.symlink_metadata()?;
            if !current.file_type().is_socket()
                || !current_directory.is_dir()
                || [
                    current_directory.dev(),
                    current_directory.ino(),
                    current.dev(),
                    current.ino(),
                ] != endpoint
            {
                return Err(invalid());
            }
            Ok(Some(endpoint))
        }
        _ => Err(invalid()),
    }
}

fn command() -> Command {
    let mut launchctl = Command::new("/bin/launchctl");
    launchctl
        .env_clear()
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    launchctl
}

fn print(domain: Domain) -> io::Result<Output> {
    command().args(["print", &domain.service()]).output()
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

pub(crate) fn loaded() -> Option<bool> {
    if !cfg!(target_os = "macos") {
        return Some(false);
    }
    loaded_domains(
        [Domain::Gui, Domain::User]
            .map(|domain| print(domain).ok().and_then(|output| output.status.code())),
    )
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn field<'a>(lines: &'a [&str], label: &str) -> io::Result<&'a str> {
    let mut values = lines
        .iter()
        .filter_map(|line| line.trim().strip_prefix(label));
    let value = values.next().ok_or_else(invalid)?;
    if values.next().is_some() {
        return Err(invalid());
    }
    Ok(value)
}

fn parse(
    home: &Path,
    packages: &[&Path],
    domain: Domain,
    output: &[u8],
) -> io::Result<Registration> {
    let lines: Vec<_> = std::str::from_utf8(output)
        .map_err(|_| invalid())?
        .lines()
        .collect();
    if Path::new(field(&lines, "path = ")?)
        != home.join("Library/LaunchAgents/mesh.backup.local.plist")
    {
        return Err(invalid());
    }
    let program = Path::new(field(&lines, "program = ")?);
    let daemon = packages
        .iter()
        .copied()
        .find(|path| *path == program)
        .ok_or_else(invalid)?;
    let args = lines
        .iter()
        .skip_while(|line| line.trim() != "arguments = {")
        .skip(1)
        .map(|line| line.trim_start_matches('\t'))
        .take_while(|line| line.trim() != "}");
    let expected = crate::install::managed_argv(home, daemon);
    if !args
        .map(Path::new)
        .eq(expected.iter().map(PathBuf::as_path))
    {
        return Err(invalid());
    }
    let mut pids = lines
        .iter()
        .filter_map(|line| line.trim().strip_prefix("pid = "));
    let pid = pids
        .next()
        .map(|pid| pid.parse().map_err(|_| invalid()))
        .transpose()?;
    if pids.next().is_some() || pid == Some(0) {
        return Err(invalid());
    }
    Ok(Registration {
        domain,
        daemon: daemon.into(),
        pid,
    })
}

fn observe(home: &Path, packages: &[&Path]) -> io::Result<Option<Registration>> {
    if !cfg!(target_os = "macos") {
        return Ok(None);
    }
    let mut found = None;
    for domain in [Domain::Gui, Domain::User] {
        let output = print(domain)?;
        match output.status.code() {
            Some(113) => {}
            Some(0) if found.is_none() => {
                let observation = parse(home, packages, domain, &output.stdout)?;
                if observation.pid.is_some_and(|pid| {
                    !crate::runtime::matches_daemon(pid, &observation.daemon, true)
                }) {
                    return Err(invalid());
                }
                found = Some(observation);
            }
            _ => return Err(invalid()),
        }
    }
    Ok(found)
}

impl Scheduler for Launchctl {
    fn inspect(&self, home: &Path, packages: &[&Path]) -> io::Result<Option<Registration>> {
        observe(home, packages)
    }

    fn authenticate(
        &self,
        runtime: &Path,
        registration: &Registration,
        endpoint: [u64; 4],
    ) -> io::Result<()> {
        let pid = registration.pid.ok_or_else(invalid)?;
        if !crate::runtime::matches_daemon(pid, &registration.daemon, true) {
            return Err(invalid());
        }
        let (secret, current) =
            crate::runtime::credential(runtime, c"observer.credential").map_err(|_| invalid())?;
        if current != endpoint {
            return Err(invalid());
        }
        let socket = runtime.join("daemon.sock");
        // Handoff also runs from the synchronous preview path inside Tokio.
        let peer = std::thread::Builder::new()
            .spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(async {
                        meshed_client::DaemonClient::connect_pinned(
                            &socket,
                            secret,
                            endpoint,
                            Some(pid),
                        )
                        .await
                        .map_err(io::Error::other)
                    })
            })?
            .join()
            .map_err(|_| invalid())??
            .1;
        if peer.pid != pid || !crate::runtime::matches_daemon(pid, &registration.daemon, true) {
            return Err(invalid());
        }
        Ok(())
    }

    fn stop(
        &self,
        home: &Path,
        registration: &Registration,
        owner: Option<[u64; 4]>,
    ) -> io::Result<()> {
        let paths = super::Paths::new(home);
        if runtime_owner(&paths.runtime, Some(registration), self)? != owner
            || self.inspect(home, &[&registration.daemon])?.as_ref() != Some(registration)
        {
            return Err(invalid());
        }
        let status = command()
            .args(["bootout", &registration.domain.service()])
            .stdout(Stdio::null())
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(invalid())
        }
    }
}

/// Descriptor and byte identity of the receipt-owned login definition.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct JobPin {
    path: PathBuf,
    dev: u64,
    ino: u64,
    changed: (i64, i64),
}

impl JobPin {
    pub(crate) fn read(home: &Path, daemon: &Path) -> io::Result<Self> {
        let path = home.join("Library/LaunchAgents/mesh.backup.local.plist");
        let expected = crate::install::managed_job(home, daemon);
        if path.canonicalize()? != path {
            return Err(invalid());
        }
        let file = meshed_core::config::open_regular(&path)?;
        let metadata = file.metadata()?;
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        let identity = |metadata: &fs::Metadata| {
            (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            )
        };
        if !metadata.is_file()
            || metadata.uid() != uid
            || metadata.mode() & 0o7777 != 0o600
            || metadata.nlink() != 1
            || meshed_core::config::read_bounded(&file, expected.len())? != expected.as_bytes()
            || identity(&file.metadata()?) != identity(&metadata)
            || identity(&path.symlink_metadata()?) != identity(&metadata)
        {
            return Err(invalid());
        }
        Ok(Self {
            path,
            dev: metadata.dev(),
            ino: metadata.ino(),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }

    fn verify(&self, home: &Path, daemon: &Path) -> io::Result<()> {
        if Self::read(home, daemon)? != *self {
            return Err(invalid());
        }
        Ok(())
    }
}

impl Launchctl {
    pub(crate) fn pid(home: &Path, daemon: &Path) -> io::Result<Option<u32>> {
        Ok(observe(home, &[daemon])?.and_then(|found| found.pid))
    }

    pub(crate) fn start(
        home: &Path,
        daemon: &Path,
        reviewed: Option<&Registration>,
        job: &JobPin,
    ) -> io::Result<()> {
        if !cfg!(target_os = "macos") {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let current = observe(home, &[daemon])?;
        if current.as_ref() != reviewed {
            return Err(invalid());
        }
        job.verify(home, daemon)?;
        let status = match current {
            Some(found) if found.pid.is_some() => return Ok(()),
            Some(found) => command()
                .args(["kickstart", &found.domain.service()])
                .stdout(Stdio::null())
                .status()?,
            None => command()
                .args(["bootstrap", &Domain::Gui.path()])
                .arg(&job.path)
                .stdout(Stdio::null())
                .status()?,
        };
        if status.success() {
            Ok(())
        } else {
            Err(invalid())
        }
    }
}

#[cfg(test)]
pub(crate) fn test_registration(daemon: &Path, pid: Option<u32>) -> Registration {
    Registration {
        domain: Domain::Gui,
        daemon: daemon.into(),
        pid,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loaded_job_in_either_domain_blocks_even_when_the_other_probe_is_uncertain() {
        assert_eq!(loaded_domains([Some(113), Some(113)]), Some(false));
        assert_eq!(loaded_domains([Some(113), Some(0)]), Some(true));
        assert_eq!(loaded_domains([Some(0), None]), Some(true));
        assert_eq!(loaded_domains([Some(113), None]), None);
        assert_eq!(loaded_domains([Some(113), Some(1)]), None);
    }

    #[test]
    fn changed_login_job_between_review_and_dispatch_is_rejected() {
        use std::os::unix::fs::PermissionsExt;

        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path().canonicalize().unwrap();
        let agents = home.join("Library/LaunchAgents");
        fs::create_dir_all(&agents).unwrap();
        let job = agents.join("mesh.backup.local.plist");
        let replacement = agents.join("replacement.plist");
        let daemon = home.join("meshed-daemon");
        let reviewed = crate::install::managed_job(&home, &daemon);
        fs::write(&job, &reviewed).unwrap();
        fs::set_permissions(&job, fs::Permissions::from_mode(0o600)).unwrap();
        let pinned = JobPin::read(&home, &daemon).unwrap();

        // Simulate a replacement while startup waits for its dispatch second.
        fs::write(&replacement, reviewed.replace("--no-v1", "--setup-session")).unwrap();
        fs::set_permissions(&replacement, fs::Permissions::from_mode(0o600)).unwrap();
        fs::rename(&replacement, &job).unwrap();
        assert!(pinned.verify(&home, &daemon).is_err());
        fs::write(&job, &reviewed).unwrap();
        assert!(pinned.verify(&home, &daemon).is_err());
    }

    #[test]
    fn inspection_requires_the_owned_job_path_program_and_all_arguments() {
        let home = Path::new("/Example/Mesh Home");
        let daemon = Path::new("/Example/1.0.0/Mesh.app/Contents/MacOS/meshed-daemon");
        let mut text = format!(
            "gui/123/{LABEL} = {{\n\tpath = {}/Library/LaunchAgents/{LABEL}.plist\n\tprogram = {}\n\targuments = {{\n",
            home.display(),
            daemon.display(),
        );
        for arg in crate::install::managed_argv(home, daemon) {
            text.push_str(&format!("\t\t{}\n", arg.display()));
        }
        text.push_str("\t}\n\tpid = 1234\n}\n");
        assert_eq!(
            parse(home, &[daemon], Domain::Gui, text.as_bytes())
                .unwrap()
                .pid,
            Some(1234)
        );
        for change in [
            text.replace("Library/LaunchAgents", "Library/Foreign"),
            text.replace("--no-v1", "--setup-session"),
            text.replace("program =", "other program ="),
        ] {
            assert!(parse(home, &[daemon], Domain::Gui, change.as_bytes()).is_err());
        }
    }
}
