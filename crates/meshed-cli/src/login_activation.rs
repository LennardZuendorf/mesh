//! Immediate startup is a separate approval from publishing the login job.
use super::private;
use crate::{
    daemon,
    handoff::{
        self, Paths,
        launch::{JobPin, Launchctl, Registration, Scheduler},
    },
    output::{Failure, Record},
    runtime::{SESSION_PEER, SessionOwner},
    skills::{self, Pin, Profile},
};
use meshed_core::ownership::{MANAGED_START_FILE, ManagedStart, managed_start};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    ffi::{CStr, CString},
    fs::{self, File},
    io::{self, BufRead, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Duration,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

#[derive(Debug, PartialEq, Eq)]
struct Plan {
    package: handoff::Package,
    base: Vec<Pin>,
    runtime: Vec<Pin>,
    state: Vec<Pin>,
    agents: Vec<Pin>,
    job: JobPin,
    registry: (String, u64),
    registered: Option<Registration>,
    owner: Option<Owner>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Attempt {
    daemon: PathBuf,
    approved_at: String,
    #[serde(default)]
    registered: Option<Registration>,
    #[serde(default)]
    owner: Option<Owner>,
    #[serde(default)]
    sequence: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Owner {
    pid: u32,
    endpoint: [u64; 4],
}

fn io_error() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn error() -> Failure {
    Failure::new(
        3,
        "activation_preview_changed",
        "Immediate startup could not be approved because the reviewed job or runtime changed.",
        "Run the installed package's absolute mesh install command to inspect its login job.",
    )
}

fn receipt(daemon: &Path) -> io::Result<CString> {
    let digest: String = Sha256::digest(daemon.as_os_str().as_encoded_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    CString::new(format!("start-{digest}.json")).map_err(|_| io_error())
}

fn attempt(base: &File, name: &CStr) -> io::Result<Option<Attempt>> {
    skills::entry_bytes(base, name, true)?
        .map(|bytes| serde_json::from_slice(&bytes).map_err(io::Error::other))
        .transpose()
}

fn approval(
    daemon: &Path,
    registered: Option<Registration>,
    owner: Option<Owner>,
    sequence: Option<u64>,
) -> io::Result<Attempt> {
    Ok(Attempt {
        daemon: daemon.into(),
        approved_at: OffsetDateTime::now_utc()
            .format(&Rfc3339)
            .map_err(io::Error::other)?,
        registered,
        owner,
        sequence,
    })
}

fn first_receipt_second(approved_at: OffsetDateTime) -> io::Result<OffsetDateTime> {
    OffsetDateTime::from_unix_timestamp(approved_at.unix_timestamp() + 1).map_err(io::Error::other)
}

fn reserve(
    base: &File,
    name: &CStr,
    paths: &Paths,
    mut lock_runtime: impl FnMut() -> io::Result<()>,
    approval: &Attempt,
    reservation: &ManagedStart,
) -> io::Result<()> {
    lock_runtime()?;
    skills::save_json(base, name, approval)?;
    skills::save_json(base, &CString::new(MANAGED_START_FILE)?, reservation)?;
    if managed_start(&paths.base)?.as_ref() != Some(reservation) {
        return Err(io_error());
    }
    Ok(())
}

pub(super) fn clear_owned_reservation(
    base: &Path,
    dir: &File,
    job: &Path,
    daemon: &Path,
) -> io::Result<()> {
    if let Some(reservation) = managed_start(base)? {
        if reservation.daemon != daemon || reservation.job != job {
            return Err(io_error());
        }
        skills::unlink_at(dir, &CString::new(MANAGED_START_FILE)?)?;
    }
    Ok(())
}

pub(super) fn owned_attempt(base: &File, daemon: &Path) -> io::Result<Option<String>> {
    let name = receipt(daemon)?;
    let Some(bytes) = skills::entry_bytes(base, &name, true)? else {
        return Ok(None);
    };
    let attempt: Attempt = serde_json::from_slice(&bytes)?;
    if attempt.daemon != daemon {
        return Err(io_error());
    }
    Ok(Some(
        Sha256::digest(&bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    ))
}

pub(super) fn clear_owned_attempt(
    base: &File,
    daemon: &Path,
    approved_digest: Option<&str>,
) -> io::Result<()> {
    if let Some(current) = owned_attempt(base, daemon)? {
        if approved_digest != Some(current.as_str()) {
            return Err(io_error());
        }
        skills::unlink_at(base, &receipt(daemon)?)?;
    }
    Ok(())
}

pub(crate) fn pending(home: &Path, daemon: &Path) -> bool {
    receipt(daemon).ok().is_some_and(|name| {
        Paths::new(home)
            .base
            .join(name.to_str().unwrap_or_default())
            .exists()
    })
}

async fn plan(profile: &Profile, paths: &Paths, expected: &Path) -> io::Result<Plan> {
    if meshed_core::ownership::existing_owner(&profile.home).is_some()
        || handoff::pending_at(&paths.base)?
        || handoff::installed_package(profile)? != expected
    {
        return Err(io_error());
    }
    let package = handoff::package(expected)?;
    let (base, base_file) = handoff::opened(profile, &paths.base)?;
    let (runtime, _) = handoff::opened(profile, &paths.runtime)?;
    let (state, _) = handoff::opened(profile, &paths.state)?;
    let (agents, _) = handoff::opened(profile, &paths.agents)?;
    let registry = handoff::registry_snapshot(&base_file)?;
    let registered = Launchctl.inspect(&profile.home, &[expected])?;
    let owner = match socket_endpoint(&paths.runtime)? {
        Some(endpoint) => {
            let pid = registered
                .as_ref()
                .and_then(Registration::pid)
                .ok_or_else(io_error)?;
            let peer = tokio::time::timeout(
                Duration::from_secs(5),
                daemon::session_peer(&paths.runtime, SessionOwner::Existing(endpoint)),
            )
            .await
            .map_err(io::Error::other)?
            .map_err(|_| io_error())?;
            if peer.pid != pid {
                return Err(io_error());
            }
            Some(Owner { pid, endpoint })
        }
        None => None,
    };
    Ok(Plan {
        package,
        base,
        runtime,
        state,
        agents,
        job: JobPin::read(&profile.home, expected)?,
        registry,
        registered,
        owner,
    })
}

fn socket_endpoint(runtime: &Path) -> io::Result<Option<[u64; 4]>> {
    let socket = match fs::symlink_metadata(runtime.join("daemon.sock")) {
        Ok(socket) => socket,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let directory = crate::runtime::session_directory(runtime).map_err(|_| io_error())?;
    Ok(Some([
        directory[0],
        directory[1],
        socket.dev(),
        socket.ino(),
    ]))
}

async fn ready(
    home: &Path,
    runtime: &Path,
    expected: &Path,
    expected_pid: Option<u32>,
    expected_owner: Option<Owner>,
) -> Option<(Owner, Record)> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    tokio::time::timeout_at(deadline, async {
        loop {
            if let Some(endpoint) = socket_endpoint(runtime).ok()? {
                if expected_owner.is_some_and(|owner| owner.endpoint != endpoint) {
                    return None;
                }
                let peer = daemon::session_peer(runtime, SessionOwner::Existing(endpoint))
                    .await
                    .ok()?;
                if expected_pid.is_some_and(|pid| peer.pid != pid)
                    || Launchctl::pid(home, expected).ok().flatten() != Some(peer.pid)
                    || !crate::runtime::matches_daemon(peer.pid, expected, true)
                {
                    return None;
                }
                let status = SESSION_PEER
                    .scope(peer, daemon::inventory_status(runtime))
                    .await
                    .ok()?;
                return Some((
                    Owner {
                        pid: peer.pid,
                        endpoint,
                    },
                    status,
                ));
            }
            if expected_owner.is_some() {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .ok()
    .flatten()
}

fn same_owner_status(expected: Owner, observed: Option<(Owner, Record)>) -> Option<Record> {
    let (owner, status) = observed?;
    (owner == expected).then_some(status)
}

fn sequence(status: &Value) -> Option<u64> {
    status["sequence"].as_str()?.parse().ok()
}

fn verified_since(
    status: &Value,
    since: OffsetDateTime,
    baseline: Option<u64>,
    revision: u64,
) -> bool {
    if status["connected"] != true
        || status["stale"] != false
        || status["aggregate"] != "synchronized"
        || status["any_paused"] != false
        || status["registry_revision"]
            .as_str()
            .and_then(|value| value.parse::<u64>().ok())
            != Some(revision)
        || baseline.is_some_and(|before| sequence(status).is_none_or(|after| after <= before))
    {
        return false;
    }
    status["repositories"].as_array().is_some_and(|sources| {
        !sources.is_empty()
            && sources.iter().all(|source| {
                source["stale"] == false
                    && source["destinations"]
                        .as_array()
                        .is_some_and(|destinations| {
                            let mut enabled = destinations
                                .iter()
                                .filter(|target| target["enabled"] == true)
                                .peekable();
                            enabled.peek().is_some()
                                && enabled.all(|target| {
                                    target["latest_result"] == "delivered"
                                        && target["stale"] == false
                                        && target["last_verified_at"]
                                            .as_str()
                                            .and_then(|value| {
                                                OffsetDateTime::parse(value, &Rfc3339).ok()
                                            })
                                            .is_some_and(|observed| observed >= since)
                                })
                        })
            })
    })
}

pub(crate) async fn wizard(home: &Path, expected: &Path) -> Result<Option<Record>, Failure> {
    if !cfg!(target_os = "macos") || !expected.ends_with("Mesh.app/Contents/MacOS/meshed-daemon") {
        return Ok(None);
    }
    Ok(activation_review(home, expected, Profile::current()).await)
}

async fn activation_review(
    home: &Path,
    expected: &Path,
    profile: io::Result<Profile>,
) -> Option<Record> {
    let Some(profile) = profile.ok().filter(|p| p.home == home) else {
        return Some(recovery_record(&Paths::new(home), expected, None, None));
    };
    if handoff::installed_package(&profile).ok().as_deref() != Some(expected) {
        return Some(unconfirmed(&profile, &Paths::new(home), expected));
    }
    after_publication(
        &profile,
        expected,
        start_reviewed(home, expected, &profile).await,
    )
}

fn after_publication(
    profile: &Profile,
    expected: &Path,
    result: Result<Option<Record>, Failure>,
) -> Option<Record> {
    let paths = Paths::new(&profile.home);
    match result {
        Ok(None) if login_enablement(profile, &paths, expected) != Some(true) => {
            Some(unconfirmed(profile, &paths, expected))
        }
        Ok(record) => record,
        Err(_) => Some(unconfirmed(profile, &paths, expected)),
    }
}

async fn start_reviewed(
    home: &Path,
    expected: &Path,
    profile: &Profile,
) -> Result<Option<Record>, Failure> {
    let paths = Paths::new(home);
    let name = receipt(expected).map_err(|_| error())?;
    let (_, base) = handoff::opened(profile, &paths.base).map_err(|_| error())?;
    let retained = attempt(&base, &name).map_err(|_| error())?;
    if retained
        .as_ref()
        .is_some_and(|prior| prior.daemon != expected)
    {
        return Err(error());
    }
    let reviewed = plan(profile, &paths, expected).await.map_err(|_| error())?;
    if reviewed.package.start_reservation != Some(true) {
        eprintln!("This installed package supports startup at the next login.");
        return Ok(None);
    }
    let reviewed_reservation = managed_start(&paths.base).map_err(|_| error())?;
    let job = paths.agents.join("mesh.backup.local.plist");
    if reviewed_reservation
        .as_ref()
        .is_some_and(|visit| visit.daemon != expected || visit.job != job)
    {
        return Err(error());
    }
    if retained.is_some() {
        eprintln!(
            "An immediate startup attempt was interrupted. The managed job remains enabled at login."
        );
    }
    eprintln!(
        "Enabled at login through {}\nWriter {}",
        paths.agents.join("mesh.backup.local.plist").display(),
        expected.display()
    );
    if let Some(pid) = reviewed.registered.as_ref().and_then(Registration::pid) {
        eprintln!("Current managed process PID {pid}");
    }
    let question = if retained.is_some() || reviewed.registered.is_some() {
        "Approve recovery of immediate startup for this managed job?"
    } else {
        "Start automatic sync now for this managed job?"
    };
    if !crate::setup::confirm(question)? {
        return Ok(None);
    }
    let storage = profile
        .storage(true)
        .map_err(|_| error())?
        .ok_or_else(error)?;
    let _exclusion = skills::lock(&storage).map_err(|_| error())?;
    let (_, current_base) = handoff::opened(profile, &paths.base).map_err(|_| error())?;
    if plan(profile, &paths, expected).await.map_err(|_| error())? != reviewed
        || attempt(&current_base, &name).map_err(|_| error())? != retained
        || managed_start(&paths.base).map_err(|_| error())? != reviewed_reservation
    {
        return Err(error());
    }
    let reviewed_pid = reviewed.registered.as_ref().and_then(Registration::pid);
    let baseline = if let Some(owner) = reviewed.owner {
        let (_, status) = ready(home, &paths.runtime, expected, Some(owner.pid), Some(owner))
            .await
            .ok_or_else(error)?;
        Some(sequence(&status.data).ok_or_else(error)?)
    } else {
        None
    };
    let approval = approval(
        expected,
        reviewed.registered.clone(),
        reviewed.owner,
        baseline,
    )
    .map_err(|_| error())?;
    let approved_at =
        OffsetDateTime::parse(&approval.approved_at, &Rfc3339).map_err(|_| error())?;
    // Delivery receipts carry whole seconds. A new job can deliver as soon
    // as it starts, so dispatch only after the ambiguous second has passed.
    let evidence_after = if reviewed_pid.is_none() {
        let boundary = first_receipt_second(approved_at).map_err(|_| error())?;
        let delay = boundary - OffsetDateTime::now_utc();
        if delay > time::Duration::SECOND {
            return Ok(Some(unconfirmed(profile, &paths, expected)));
        }
        if let Ok(delay) = Duration::try_from(delay) {
            tokio::time::sleep(delay).await;
        }
        if OffsetDateTime::now_utc() < boundary {
            return Ok(Some(unconfirmed(profile, &paths, expected)));
        }
        boundary
    } else {
        approved_at
    };
    if reviewed_pid.is_none() {
        let (_, runtime) = handoff::opened(profile, &paths.runtime).map_err(|_| error())?;
        runtime.try_lock().map_err(|_| error())?;
        if !matches!(
            paths.runtime.join("daemon.sock").symlink_metadata(),
            Err(err) if err.kind() == io::ErrorKind::NotFound
        ) || !private(&paths.runtime.join("daemon.lock"), false)
        {
            return Err(error());
        }
        let daemon =
            skills::open_at(&runtime, c"daemon.lock", libc::O_RDONLY, 0).map_err(|_| error())?;
        daemon.try_lock().map_err(|_| error())?;
        let _runner = meshed_core::acquire_lock(&paths.state.join("runner.lock"))
            .map_err(|_| error())?
            .ok_or_else(error)?;
        if plan(profile, &paths, expected).await.map_err(|_| error())? != reviewed
            || attempt(&current_base, &name).map_err(|_| error())? != retained
            || managed_start(&paths.base).map_err(|_| error())? != reviewed_reservation
        {
            return Ok(Some(unconfirmed(profile, &paths, expected)));
        }
        let directory = runtime.metadata().map_err(|_| error())?;
        let binary = expected.symlink_metadata().map_err(|_| error())?;
        let reservation = ManagedStart {
            daemon: expected.into(),
            job: job.clone(),
            runtime_identity: [directory.dev(), directory.ino()],
            daemon_identity: [binary.dev(), binary.ino()],
            registry_sha256: reviewed.registry.0.clone(),
        };
        reserve(
            &current_base,
            &name,
            &paths,
            || {
                if _runner.owns_path(&paths.state.join("runner.lock")) {
                    Ok(())
                } else {
                    Err(io_error())
                }
            },
            &approval,
            &reservation,
        )
        .map_err(|_| error())?;
    } else {
        skills::save_json(&current_base, &name, &approval).map_err(|_| error())?;
    }
    let outcome = Launchctl::start(home, expected, reviewed.registered.as_ref(), &reviewed.job);
    let observation = if outcome.is_ok()
        || Launchctl::pid(home, expected).is_ok_and(|pid| pid.is_some() && pid == reviewed_pid)
    {
        ready(home, &paths.runtime, expected, reviewed_pid, reviewed.owner).await
    } else {
        None
    };
    if let Some((owner, mut status)) = observation {
        let pid = owner.pid;
        let Some(registration) = Launchctl
            .inspect(home, &[expected])
            .ok()
            .flatten()
            .filter(|registration| registration.pid() == Some(pid))
        else {
            return Ok(Some(unconfirmed(profile, &paths, expected)));
        };
        let verified = |status: &Value| {
            verified_since(
                status,
                evidence_after,
                approval.sequence,
                reviewed.registry.1,
            )
        };
        drop(_exclusion);
        let mut interrupted = false;
        while !verified(&status.data) {
            eprintln!(
                "The installed daemon is running as PID {pid}.
{}",
                status.human
            );
            let mut terminal = io::stderr().lock();
            let response = write!(
                terminal,
                "Refresh delivery status for the installed daemon? [y/N] "
            )
            .and_then(|_| terminal.flush())
            .ok()
            .and_then(|()| read_refresh(io::stdin().lock()));
            drop(terminal);
            match response {
                Some(true) => {}
                Some(false) => break,
                None => {
                    interrupted = true;
                    break;
                }
            }

            let Some((_, current_status)) =
                ready(home, &paths.runtime, expected, Some(pid), Some(owner)).await
            else {
                return Ok(Some(unconfirmed(profile, &paths, expected)));
            };
            status = current_status;
        }
        let verified = verified(&status.data);
        let review = DeliveryReview {
            profile,
            paths: &paths,
            expected,
            storage: &storage,
            job: &reviewed.job,
            base: &reviewed.base,
            agents: &reviewed.agents,
            owner,
            registration: &registration,
            approval: &approval,
        };
        return Ok(Some(
            review
                .finish(
                    status,
                    interrupted,
                    verified,
                    ready(home, &paths.runtime, expected, Some(pid), Some(owner)),
                    || Launchctl.inspect(home, &[expected]),
                )
                .await,
        ));
    }
    Ok(Some(unconfirmed(profile, &paths, expected)))
}

struct DeliveryReview<'a> {
    profile: &'a Profile,
    paths: &'a Paths,
    expected: &'a Path,
    storage: &'a File,
    job: &'a JobPin,
    base: &'a [Pin],
    agents: &'a [Pin],
    owner: Owner,
    registration: &'a Registration,
    approval: &'a Attempt,
}

impl DeliveryReview<'_> {
    async fn finish(
        &self,
        mut status: Record,
        interrupted: bool,
        verified: bool,
        authenticate: impl Future<Output = Option<(Owner, Record)>>,
        inspect: impl Fn() -> io::Result<Option<Registration>>,
    ) -> Record {
        let completed = async {
            let _exclusion = skills::lock(self.storage)?;
            let (base_pins, base) = handoff::opened(self.profile, &self.paths.base)?;
            let (agents, _) = handoff::opened(self.profile, &self.paths.agents)?;
            // EOF can arrive long after the previous observation. Authenticate
            // the same socket peer and registration while the binding lock is held.
            if interrupted {
                let Some(fresh) = same_owner_status(self.owner, authenticate.await) else {
                    return Ok::<_, io::Error>(None);
                };
                status = fresh;
            }
            let name = receipt(self.expected)?;
            if base_pins != self.base
                || agents != self.agents
                || handoff::pending_at(&self.paths.base)?
                || handoff::installed_package(self.profile)? != self.expected
                || JobPin::read(&self.profile.home, self.expected)? != *self.job
                || attempt(&base, &name)?.as_ref() != Some(self.approval)
                || socket_endpoint(&self.paths.runtime)? != Some(self.owner.endpoint)
                || inspect()?.as_ref() != Some(self.registration)
                || managed_start(&self.paths.base)?.is_some()
            {
                return Ok(None);
            }
            if !interrupted {
                skills::unlink_at(&base, &name)?;
            }
            Ok(Some(status))
        }
        .await;
        match completed {
            Ok(Some(status)) => started(
                self.paths,
                self.expected,
                self.owner.pid,
                status,
                !interrupted && verified,
                interrupted,
            ),
            _ => unconfirmed_record(
                self.profile,
                self.paths,
                self.expected,
                inspect().ok().map(|job| job.is_some()),
            ),
        }
    }
}

fn read_refresh(input: impl BufRead) -> Option<bool> {
    let mut line = String::new();
    if input.take(4097).read_line(&mut line).ok()? == 0
        || line.len() > 4096
        || line.trim().chars().any(char::is_control)
    {
        return None;
    }
    Some(line.trim().eq_ignore_ascii_case("y"))
}

fn started(
    paths: &Paths,
    expected: &Path,
    pid: u32,
    status: Record,
    verified: bool,
    review_interrupted: bool,
) -> Record {
    let command = expected.with_file_name("mesh");
    let absolute = skills::quote(&command.to_string_lossy());
    let delivery = if review_interrupted {
        format!("Delivery review ended before verification. Run {absolute} install to resume.")
    } else if verified {
        "Required deliveries are verified.".to_owned()
    } else {
        format!("Check fresh delivery with {absolute} status --json --require-healthy.")
    };
    Record {
        kind: "service_started",
        exit: 0,
        data: json!({"runtime":paths.runtime,"starts_at_login":true,"started":true,"pid":pid,"verified_delivery":verified,"status":status.data,"status_argv":[command,"status","--json","--require-healthy"],"review_interrupted":review_interrupted,"resume_argv":review_interrupted.then(|| json!([command,"install"]))}),
        human: format!(
            "Login startup is enabled. The installed daemon is running as PID {pid}. {delivery}\n{}",
            status.human
        ),
    }
}

fn login_enablement(profile: &Profile, paths: &Paths, expected: &Path) -> Option<bool> {
    let (_, agents) = profile.walk(&paths.agents, false).ok()?;
    let Some(agents) = agents else {
        return Some(false);
    };
    match skills::open_at(&agents, c"mesh.backup.local.plist", libc::O_RDONLY, 0) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Some(false),
        Ok(_)
            if handoff::pending_at(&paths.base).ok() == Some(false)
                && handoff::installed_package(profile).ok().as_deref() == Some(expected)
                && JobPin::read(&profile.home, expected).is_ok() =>
        {
            Some(true)
        }
        _ => None,
    }
}

fn unconfirmed(profile: &Profile, paths: &Paths, expected: &Path) -> Record {
    let loaded = Launchctl
        .inspect(&profile.home, &[expected])
        .ok()
        .map(|job| job.is_some());
    unconfirmed_record(profile, paths, expected, loaded)
}

fn unconfirmed_record(
    profile: &Profile,
    paths: &Paths,
    expected: &Path,
    loaded: Option<bool>,
) -> Record {
    recovery_record(
        paths,
        expected,
        loaded,
        login_enablement(profile, paths, expected),
    )
}

fn recovery_record(
    paths: &Paths,
    expected: &Path,
    loaded: Option<bool>,
    starts_at_login: Option<bool>,
) -> Record {
    let command = expected.with_file_name("mesh");
    let absolute = skills::quote(&command.to_string_lossy());
    let configuration = match starts_at_login {
        Some(true) => "The reviewed job remains enabled at login.",
        Some(false) => "The login job is absent.",
        None => "Login startup could not be verified.",
    };
    Record {
        kind: "service_activation_pending",
        exit: 3,
        data: json!({"runtime":paths.runtime,"starts_at_login":starts_at_login,"started":null,"loaded":loaded,"verified_delivery":false,"resume_argv":[command,"install"]}),
        human: format!(
            "{configuration} Immediate startup could not be authenticated. Run {absolute} install to inspect the current setup."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unknown_or_mismatched_home_cannot_confirm_login_publication() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let expected = dir.path().join("Mesh.app/Contents/MacOS/meshed-daemon");
        for profile in [
            Err(io_error()),
            Profile::new(other.path().canonicalize().unwrap()),
        ] {
            let report = activation_review(dir.path(), &expected, profile)
                .await
                .unwrap();
            assert_eq!(report.exit, 3);
            for field in ["starts_at_login", "started", "loaded"] {
                assert!(report.data[field].is_null());
            }
            assert_eq!(
                report.data["resume_argv"],
                json!([expected.with_file_name("mesh"), "install"])
            );
        }
    }

    #[tokio::test]
    async fn delivery_refresh_eof_rechecks_owned_job_and_retains_attempt() {
        use std::{
            cell::Cell,
            os::unix::{fs::PermissionsExt, net::UnixListener},
        };

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Change {
            None,
            Exit,
            ReplaceOwner,
            ReplaceRegistration,
            RemoveJob,
            ReplaceJob,
        }

        for change in [
            Change::None,
            Change::Exit,
            Change::ReplaceOwner,
            Change::ReplaceRegistration,
            Change::RemoveJob,
            Change::ReplaceJob,
        ] {
            let fixture = tempfile::tempdir_in("/tmp").unwrap();
            let home = fixture.path().canonicalize().unwrap();
            let profile = Profile::new(home.clone()).unwrap();
            let paths = Paths::new(&home);
            for directory in [&paths.agents, &paths.runtime] {
                fs::create_dir_all(directory).unwrap();
            }
            fs::set_permissions(&paths.runtime, fs::Permissions::from_mode(0o700)).unwrap();
            let socket = paths.runtime.join("daemon.sock");
            let _listener = UnixListener::bind(&socket).unwrap();
            let owner = Owner {
                pid: 42,
                endpoint: socket_endpoint(&paths.runtime).unwrap().unwrap(),
            };
            let expected = home.join("Mesh.app/Contents/MacOS/meshed-daemon");
            let path = paths.agents.join("mesh.backup.local.plist");
            let plist = crate::install::managed_job(&home, &expected);
            fs::write(&path, &plist).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            let digest: String = Sha256::digest(plist.as_bytes())
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            let login_receipt = paths.base.join(format!("login-{digest}.path"));
            fs::write(&login_receipt, expected.as_os_str().as_encoded_bytes()).unwrap();
            fs::set_permissions(&login_receipt, fs::Permissions::from_mode(0o600)).unwrap();

            let registration = handoff::launch::test_registration(&expected, Some(owner.pid));
            let approval =
                approval(&expected, Some(registration.clone()), Some(owner), Some(10)).unwrap();
            let name = receipt(&expected).unwrap();
            let (base, dir) = handoff::opened(&profile, &paths.base).unwrap();
            skills::save_json(&dir, &name, &approval).unwrap();
            let storage = profile.storage(true).unwrap().unwrap();
            let job = JobPin::read(&home, &expected).unwrap();
            let (agents, _) = handoff::opened(&profile, &paths.agents).unwrap();
            let review = DeliveryReview {
                profile: &profile,
                paths: &paths,
                expected: &expected,
                storage: &storage,
                job: &job,
                base: &base,
                agents: &agents,
                owner,
                registration: &registration,
                approval: &approval,
            };
            // Changes here land after the first authenticated observation while
            // delivery review waits for a response.
            match change {
                Change::Exit => fs::remove_file(&socket).unwrap(),
                Change::RemoveJob => fs::remove_file(&path).unwrap(),
                Change::ReplaceJob => fs::write(&path, b"unreviewed job").unwrap(),
                _ => {}
            }
            let declined = after_publication(&profile, &expected, Ok(None));
            match change {
                Change::RemoveJob => assert_eq!(declined.unwrap().data["starts_at_login"], false),
                Change::ReplaceJob => assert!(declined.unwrap().data["starts_at_login"].is_null()),
                _ => assert!(declined.is_none()),
            }
            let held = skills::lock(&storage).unwrap();
            let busy = skills::lock(&storage).map(|_| None).map_err(|_| error());
            let failure = after_publication(&profile, &expected, busy).unwrap();
            drop(held);
            assert_eq!(failure.exit, 3);
            assert_eq!(failure.data["started"], Value::Null);
            assert_eq!(
                failure.data["resume_argv"],
                json!([expected.with_file_name("mesh"), "install"])
            );
            assert_eq!(
                failure.data["starts_at_login"],
                match change {
                    Change::RemoveJob => json!(false),
                    Change::ReplaceJob => Value::Null,
                    _ => json!(true),
                }
            );
            let authenticated = Cell::new(false);
            let inspected = Cell::new(false);
            let status = |observation| Record {
                kind: "status",
                data: json!({"observation":observation}),
                human: String::new(),
                exit: 0,
            };
            let eof = read_refresh(io::empty()).is_none();
            assert!(eof);
            let report = review
                .finish(
                    status("before EOF"),
                    eof,
                    false,
                    async {
                        assert!(skills::lock(&storage).is_err());
                        authenticated.set(true);
                        match change {
                            Change::Exit => None,
                            Change::ReplaceOwner => {
                                Some((Owner { pid: 43, ..owner }, status("replacement")))
                            }
                            _ => Some((owner, status("after EOF"))),
                        }
                    },
                    || {
                        inspected.set(true);
                        Ok(match change {
                            Change::Exit => None,
                            Change::ReplaceRegistration => {
                                Some(handoff::launch::test_registration(&expected, Some(43)))
                            }
                            _ => Some(registration.clone()),
                        })
                    },
                )
                .await;
            assert!(authenticated.get());
            assert!(inspected.get());
            if change == Change::None {
                assert_eq!(report.kind, "service_started");
                assert_eq!(report.data["started"], true);
                assert_eq!(report.data["pid"], 42);
                assert_eq!(report.data["status"]["observation"], "after EOF");
            } else {
                assert_eq!(report.kind, "service_activation_pending");
                assert_eq!(report.data["started"], Value::Null);
            }
            let enabled = match change {
                Change::RemoveJob => json!(false),
                Change::ReplaceJob => Value::Null,
                _ => json!(true),
            };
            assert_eq!(report.data["starts_at_login"], enabled);
            assert_eq!(report.data["verified_delivery"], false);
            assert_eq!(
                report.data["resume_argv"],
                json!([expected.with_file_name("mesh"), "install"])
            );
            assert_eq!(attempt(&dir, &name).unwrap(), Some(approval));
        }
    }

    #[test]
    fn failed_start_keeps_the_approved_reservation_and_attempt() {
        let sandbox = tempfile::tempdir().unwrap();
        let paths = Paths::new(sandbox.path());
        fs::create_dir_all(&paths.base).unwrap();
        let base = File::open(&paths.base).unwrap();
        let daemon = sandbox.path().join("installed/meshed-daemon");
        let name = receipt(&daemon).unwrap();
        assert!(attempt(&base, &name).unwrap().is_none());
        let owner = Owner {
            pid: 123,
            endpoint: [1, 2, 3, 4],
        };
        let approved = approval(&daemon, None, Some(owner), Some(9)).unwrap();
        let reservation = ManagedStart {
            daemon: daemon.clone(),
            job: paths.agents.join("mesh.backup.local.plist"),
            runtime_identity: [1, 2],
            daemon_identity: [3, 4],
            registry_sha256: "a".repeat(64),
        };
        assert!(
            reserve(
                &base,
                &name,
                &paths,
                || Err(io_error()),
                &approved,
                &reservation
            )
            .is_err()
        );
        assert!(managed_start(&paths.base).unwrap().is_none());
        reserve(&base, &name, &paths, || Ok(()), &approved, &reservation).unwrap();
        assert_eq!(
            managed_start(&paths.base).unwrap(),
            Some(reservation.clone())
        );
        let retained = attempt(&base, &name).unwrap().unwrap();
        assert_eq!(retained.daemon, daemon);
        assert_eq!(retained.owner, Some(owner));
        assert_eq!(retained.sequence, Some(9));
        clear_owned_reservation(&paths.base, &base, &reservation.job, &daemon).unwrap();
        assert!(managed_start(&paths.base).unwrap().is_none());
    }

    #[test]
    fn verified_delivery_requires_a_fresh_readback_for_each_enabled_copy() {
        let approved_at = OffsetDateTime::parse("2026-01-01T00:00:00.5Z", &Rfc3339).unwrap();
        let since = first_receipt_second(approved_at).unwrap();
        assert_eq!(
            since,
            OffsetDateTime::parse("2026-01-01T00:00:01Z", &Rfc3339).unwrap()
        );
        let mut status = json!({
            "connected":true,"stale":false,"aggregate":"synchronized","any_paused":false,
            "sequence":"18","registry_revision":"7",
            "repositories":[{"stale":false,"destinations":[
                {"enabled":true,"stale":false,"latest_result":"delivered","last_verified_at":"2026-01-01T00:00:00Z"},
                {"enabled":true,"stale":false,"latest_result":"delivered","last_verified_at":"2025-12-31T23:59:59Z"},
                {"enabled":false}
            ]}]
        });
        assert!(!verified_since(&status, since, Some(17), 7));
        status["repositories"][0]["destinations"][0]["last_verified_at"] =
            json!("2026-01-01T00:00:01Z");
        status["repositories"][0]["destinations"][1]["last_verified_at"] =
            json!("2026-01-01T00:00:01Z");
        assert!(verified_since(&status, since, Some(17), 7));
        assert!(!verified_since(&status, since, Some(18), 7));
        assert!(!verified_since(&status, since, Some(17), 8));
        status["repositories"][0]["destinations"][1]["latest_result"] = json!("failed");
        assert!(!verified_since(&status, since, Some(17), 7));
    }
}
