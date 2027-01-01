//! Prepare a fresh local folder runtime. Service activation is a separate decision.
use crate::output::{Failure, Record, write_record};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::OsString,
    fs::{self, DirBuilder, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::Path,
    process::Command,
};

const HELP: &str = "mesh init [--json]\nmesh service preview [--json]\nmesh service install|uninstall|rollback --preview ID --approve [--json] (macOS, starts at login)\nInitialize private folder storage once, then inspect the foreground launch command. Preview does not install or start sync.";
const STORAGE: &str = "Expected private canonical Mesh storage owned by this account.";
const DAEMON: &str = "Install the matching meshed-daemon beside mesh.";
const INSPECT: &str =
    "Inspect ~/.local/share/mesh before retrying. Keep any existing runtime and history.";

pub(crate) fn entry(args: &[OsString]) -> Result<u8, String> {
    let json_mode = args.iter().any(|a| a == "--json");
    let usage = || {
        Failure::input(
            "Use mesh init, mesh service preview or mesh service install|uninstall|rollback --preview ID --approve.",
        )
    };
    let mut args = args
        .iter()
        .map(|s| s.to_str().unwrap_or(""))
        .collect::<Vec<_>>();
    if args.last() == Some(&"--json") {
        args.pop();
    }
    let result = match args.as_slice() {
        ["init" | "service", "--help" | "-h"]
        | [
            "service",
            "preview" | "install" | "uninstall" | "rollback",
            "--help" | "-h",
        ] if !json_mode => {
            println!("{HELP}");
            return Ok(0);
        }
        ["init"] => prepare(true, None),
        ["service", "preview"] => prepare(false, None),
        [
            "service",
            action @ ("install" | "uninstall" | "rollback"),
            "--preview",
            id,
            "--approve",
        ] => prepare(false, Some((action, id))),
        _ => Err(usage()),
    };
    match result {
        Ok(record) => {
            write_record(&mut io::stdout().lock(), record, json_mode).map_err(|e| e.to_string())
        }
        Err(error) => Ok(error.report(json_mode)),
    }
}

pub(super) fn private(path: &Path, directory: bool) -> bool {
    path.symlink_metadata().is_ok_and(|m| {
        // SAFETY: geteuid has no preconditions.
        m.uid() == unsafe { libc::geteuid() }
            && if directory {
                m.is_dir() && m.mode() & 0o777 == 0o700
            } else {
                m.is_file() && m.nlink() == 1 && m.mode() & 0o777 == 0o600
            }
    })
}

pub(crate) fn prepare(init: bool, approval: Option<(&str, &str)>) -> Result<Record, Failure> {
    prepare_bound(init, approval, None)
}

fn daemon_error() -> Failure {
    Failure::new(
        3,
        "daemon_unavailable",
        DAEMON,
        "Check mesh --version and meshed-daemon --version.",
    )
}
pub(crate) fn verified_daemon(daemon: &Path) -> Result<fs::File, Failure> {
    let uid = unsafe { libc::geteuid() };
    let file = meshed_core::config::open_regular(daemon).map_err(|_| daemon_error())?;
    let binary = file.metadata().map_err(|_| daemon_error())?;
    if ![0, uid].contains(&binary.uid())
        || binary.mode() & 0o022 != 0
        || binary.mode() & 0o111 == 0
        || daemon.canonicalize().ok().as_deref() != Some(daemon)
    {
        return Err(daemon_error());
    }
    let version = Command::new(daemon)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .arg("--version")
        .output()
        .map_err(|_| daemon_error())?;
    let current = daemon.symlink_metadata().map_err(|_| daemon_error())?;
    if !version.status.success()
        || version.stdout != concat!("meshed-daemon ", env!("CARGO_PKG_VERSION"), "\n").as_bytes()
        || (
            binary.dev(),
            binary.ino(),
            binary.ctime(),
            binary.ctime_nsec(),
        ) != (
            current.dev(),
            current.ino(),
            current.ctime(),
            current.ctime_nsec(),
        )
    {
        return Err(daemon_error());
    }
    Ok(file)
}

pub(crate) fn prepare_bound(
    init: bool,
    approval: Option<(&str, &str)>,
    receipt: Option<&str>,
) -> Result<Record, Failure> {
    let storage = || Failure::new(3, "unsafe_storage", STORAGE, INSPECT);
    let home = env::var("HOME").map_err(|_| storage())?;
    let home = Path::new(&home);
    if !home.is_absolute() || home.canonicalize().ok().as_deref() != Some(home) {
        return Err(storage());
    }
    let base = home.join(".local/share/mesh");
    let runtime = base.join("runtime");

    let daemon = env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|_| daemon_error())?
        .with_file_name("meshed-daemon");
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    for p in [&daemon, &base] {
        if p.to_str().is_none_or(|s| s.chars().any(char::is_control)) {
            return Err(storage());
        }
    }
    if runtime.join("daemon.sock").as_os_str().len() >= 104 {
        return Err(Failure::input(
            "Mesh runtime path is too long for a local socket.",
        ));
    }
    if init {
        verified_daemon(&daemon)?;
    }
    let mut dir = DirBuilder::new();
    dir.mode(0o700);
    for parent in [
        home.to_path_buf(),
        home.join(".local"),
        home.join(".local/share"),
    ] {
        if init
            && let Err(e) = dir.create(&parent)
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(storage());
        }
        let meta = parent.symlink_metadata().map_err(|_| storage())?;
        if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o022 != 0 {
            return Err(storage());
        }
    }
    // Build the complete private layout beside its final path. A failed
    // initializer never publishes a partially populated runtime.
    let refused = || {
        Failure::new(
            3,
            "init_refused",
            "A fresh Mesh directory is required.",
            INSPECT,
        )
    };
    let init_unowned = || {
        meshed_core::ownership::existing_owner(home).is_none()
            && matches!(home.join("Library/LaunchAgents/mesh.backup.local.plist").symlink_metadata(), Err(err) if err.kind() == io::ErrorKind::NotFound)
            && crate::handoff::loaded() == Some(false)
    };
    let _init_parent = if init {
        let init_parent = fs::File::open(base.parent().expect("share")).map_err(|_| storage())?;
        init_parent.try_lock().map_err(|_| refused())?;
        Some(init_parent)
    } else {
        None
    };
    let staging = if init {
        if !init_unowned() {
            return Err(refused());
        }
        if !matches!(base.symlink_metadata(),Err(e) if e.kind()==io::ErrorKind::NotFound) {
            return Err(refused());
        }
        Some(
            tempfile::Builder::new()
                .prefix(".mesh-init-")
                .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
                .tempdir_in(base.parent().expect("share"))
                .map_err(|_| storage())?,
        )
    } else {
        None
    };
    let root = staging.as_ref().map_or(base.as_path(), |s| s.path());
    let runtime = root.join("runtime");
    let registry = root.join("registry.json");
    let state = root.join("state");
    let logs = root.join("logs");
    if init {
        for path in [&state, &logs] {
            dir.create(path).map_err(|_| storage())?;
        }
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&registry)
            .map_err(|_| storage())?;
        f.write_all(b"{\"version\":2,\"revision\":1,\"repositories\":{}}\n")
            .and_then(|_| f.sync_all())
            .map_err(|_| storage())?;
        let result = Command::new(&daemon)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .arg("--runtime")
            .arg(&runtime)
            .arg("--registry")
            .arg(&registry)
            .arg("--init")
            .output()
            .map_err(|_| daemon_error())?;
        if !result.status.success() {
            return Err(Failure::new(
                3,
                "init_failed",
                "The daemon could not initialize private state.",
                INSPECT,
            ));
        }
    }
    if (init && !private(&runtime.join("observer.credential"), false))
        || ![root, &runtime, &state, &logs]
            .iter()
            .all(|p| private(p, true))
        || (init && !private(&registry, false))
        || ![
            "admin.credential",
            "auth.json",
            "daemon.lock",
            "operations.json",
            "status.json",
        ]
        .iter()
        .all(|name| private(&runtime.join(name), false))
    {
        return Err(storage());
    }
    if let Some(staging) = staging {
        if let Some(value) = receipt {
            let mut f = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(staging.path().join("init.receipt"))
                .map_err(|_| storage())?;
            f.write_all(value.as_bytes())
                .and_then(|_| f.sync_all())
                .map_err(|_| storage())?;
        }
        if !init_unowned() {
            return Err(refused());
        }
        move_exclusive(staging.path(), &base).map_err(|_| refused())?;
        let _ = staging.keep();
        let runtime = base.join("runtime");
        return Ok(Record {
            kind: "init",
            exit: 0,
            data: json!({"runtime":runtime,"started":false,"next_step":"mesh service preview"}),
            human: format!(
                "Initialized {}. No sync started. Run mesh service preview.",
                runtime.display()
            ),
        });
    }
    let argv = [
        daemon.as_path(),
        Path::new("--runtime"),
        &runtime,
        Path::new("--registry"),
        &registry,
        Path::new("--writer-state"),
        &state,
        Path::new("--writer-logs"),
        &logs,
        Path::new("--interval-seconds"),
        Path::new("300"),
        Path::new("--no-v1"),
    ];
    let job = home.join("Library/LaunchAgents/mesh.backup.local.plist");
    let conflict = || {
        Failure::new(
            3,
            "service_conflict",
            "The runtime is busy or a Mesh job exists.",
            "Inspect current writers and jobs before installing.",
        )
    };
    let guard = fs::File::open(&runtime).map_err(|_| storage())?;
    guard.try_lock().map_err(|_| conflict())?;
    let missing =
        |p: &Path| matches!(p.symlink_metadata(),Err(e) if e.kind()==io::ErrorKind::NotFound);
    if !missing(&runtime.join("daemon.sock")) || crate::handoff::pending_at(&base).unwrap_or(true) {
        return Err(conflict());
    }
    // Bind each approved launch definition to its original executable. A
    // package manager can remove that executable before we archive the job.
    let mut xml = launch_agent(&argv);
    let mut managed = daemon.clone();
    let removing = !missing(&job);
    if !removing && crate::handoff::loaded() != Some(false) {
        return Err(conflict());
    }
    let receipt_path = |bytes: &[u8]| {
        let digest: String = Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        base.join(format!("login-{digest}.path"))
    };
    if removing {
        if !private(&job, false) {
            return Err(conflict());
        }
        let bytes =
            meshed_core::config::read_regular_bounded(&job, 64 * 1024).map_err(|_| conflict())?;
        let receipt = receipt_path(&bytes);
        if !private(&receipt, false) {
            return Err(conflict());
        }
        let original =
            meshed_core::config::read_regular_bounded(&receipt, 4096).map_err(|_| conflict())?;
        managed = String::from_utf8(original).map_err(|_| conflict())?.into();
        let mut previous = argv;
        previous[0] = &managed;
        xml = launch_agent(&previous);
        if bytes != xml.as_bytes() {
            return Err(conflict());
        }
    } else {
        // Recompute ownership for every preview and approval, including rollback.
        use meshed_core::ownership::{ExistingOwner, existing_owner};
        match existing_owner(home) {
            Some(ExistingOwner::PreviousRuntime) => {
                return Err(Failure::new(
                    3,
                    "ambiguous_runtime",
                    "Both default Mesh runtime locations contain state.",
                    "Inspect ~/.local/state/meshed and ~/.local/share/mesh/runtime explicitly before starting a writer.",
                ));
            }
            Some(ExistingOwner::LegacyJob) => {
                return Err(Failure::new(
                    3,
                    "legacy_owner",
                    "A repository sync configuration or job may exist.",
                    "Review ownership and shared writer state with --v1-config before starting the daemon.",
                ));
            }
            None => {}
        }
    }
    let receipt = receipt_path(xml.as_bytes());
    let archive = receipt.with_extension("plist.disabled");
    let matches_job = |p: &Path| {
        private(p, false)
            && meshed_core::config::read_regular_bounded(p, xml.len())
                .is_ok_and(|bytes| bytes == xml.as_bytes())
    };
    let matches_receipt = || {
        private(&receipt, false)
            && meshed_core::config::read_regular_bounded(&receipt, 4096)
                .is_ok_and(|bytes| bytes == managed.as_os_str().as_encoded_bytes())
    };
    let action = match (removing, missing(&archive)) {
        (false, true) if missing(&receipt) || matches_receipt() => "install",
        (true, true) => "uninstall",
        (false, false) if matches_job(&archive) && matches_receipt() => "rollback",
        _ => return Err(conflict()),
    };
    // A draining writer can outlive its socket. Hold exclusion through
    // publication so login cannot inherit an unfinished operation.
    let _runner = if approval.is_none() || removing {
        None
    } else {
        Some(
            meshed_core::acquire_lock(&state.join("runner.lock"))
                .map_err(|_| conflict())?
                .ok_or_else(conflict)?,
        )
    };
    let mut hash = Sha256::new();
    hash.update(action);
    hash.update(xml.as_bytes());
    // Archiving a verified job needs neither the daemon nor a readable registry.
    let count = if removing {
        None
    } else {
        if !private(&registry, false) {
            return Err(storage());
        }
        let mut binary = verified_daemon(&daemon)?;
        let mut buf = vec![0; 65536];
        loop {
            let n = binary.read(&mut buf).map_err(|_| daemon_error())?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
        }
        let registry_bytes = meshed_core::config::read_regular_bounded(&registry, 16 * 1024 * 1024)
            .map_err(|_| storage())?;
        let config: serde_json::Value =
            serde_json::from_slice(&registry_bytes).map_err(|_| storage())?;
        let count = config["repositories"]
            .as_object()
            .ok_or_else(storage)?
            .len()
            + config["sources"].as_object().map_or(0, |s| s.len());
        hash.update(Sha256::digest(&registry_bytes));
        Some(count)
    };
    let id: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if let Some((requested, reviewed)) = approval {
        if !cfg!(target_os = "macos") {
            return Err(Failure::input(
                "Automatic installation is available on macOS only.",
            ));
        }
        if reviewed != id || requested != action {
            return Err(Failure::new(
                3,
                "stale_preview",
                "The reviewed service plan does not match.",
                "Review mesh service preview again.",
            ));
        }
        let agents = job.parent().expect("LaunchAgents");
        for parent in [home.join("Library"), agents.to_owned()] {
            if let Err(e) = dir.create(&parent)
                && e.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(storage());
            }
            let meta = parent.symlink_metadata().map_err(|_| storage())?;
            if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o022 != 0 {
                return Err(storage());
            }
        }
        if action != "install" {
            let (src, dst) = if action == "uninstall" {
                (&job, &archive)
            } else {
                (&archive, &job)
            };
            if !matches_job(src)
                || !matches_receipt()
                || (action == "rollback" && crate::handoff::loaded() != Some(false))
            {
                return Err(conflict());
            }
            move_exclusive(src, dst).map_err(|_| conflict())?;
            return Ok(Record {
                kind: if action == "uninstall" {
                    "service_uninstalled"
                } else {
                    "service_restored"
                },
                exit: 0,
                data: json!({"job":job,"archive":archive,"runtime":runtime,"started":false,"starts_at_login":action=="rollback"}),
                human: format!(
                    "Moved login job to {}. No loaded service or history was changed.",
                    dst.display()
                ),
            });
        }
        // A crash before publication may leave a private scratch file. A
        // retry uses a fresh name, and a published file always has one link.
        let publish = |parent: &Path, dst: &Path, bytes: &[u8]| {
            let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|_| storage())?;
            file.write_all(bytes)
                .and_then(|_| file.as_file().sync_all())
                .map_err(|_| storage())?;
            move_exclusive(file.path(), dst).map_err(|_| conflict())?;
            file.disable_cleanup(true);
            Ok::<(), Failure>(())
        };
        if missing(&receipt) {
            publish(&base, &receipt, managed.as_os_str().as_encoded_bytes())?;
        }
        if !matches_receipt() {
            return Err(conflict());
        }
        if crate::handoff::loaded() != Some(false) {
            return Err(conflict());
        }
        publish(&base, &job, xml.as_bytes())?;
        return Ok(Record {
            kind: "service_installed",
            exit: 0,
            data: json!({"job":job,"runtime":runtime,"started":false,"starts_at_login":true}),
            human: format!(
                "Installed {}. The daemon starts at next login. No service was loaded now.",
                job.display()
            ),
        });
    }
    let Some(count) = count else {
        return Ok(Record {
            kind: "service_preview",
            exit: 0,
            data: json!({"runtime":runtime,"managed_daemon":managed,"action":action,"started":false,"requires_no_v1":false,"preview_id":id,"sources":null,"login_job":job,"archive":archive}),
            human: format!(
                "Archive {} for {}. Loaded jobs are unaffected.\nmesh service uninstall --preview {id} --approve",
                job.display(),
                managed.display()
            ),
        });
    };
    let shell = argv
        .iter()
        .map(|p| format!("'{}'", p.display().to_string().replace('\'', "'\"'\"'")))
        .collect::<Vec<_>>()
        .join(" ");
    let offer = if cfg!(target_os = "macos") {
        format!(
            "\nStart this writer at next login. {}\nmesh service {action} --preview {id} --approve",
            job.display()
        )
    } else {
        String::new()
    };
    Ok(Record {
        kind: "service_preview",
        exit: 0,
        data: json!({"runtime":runtime,"argv":argv,"action":action,"started":false,"requires_no_v1":true,"preview_id":id,"sources":count,"login_job":cfg!(target_os="macos").then_some(&job)}),
        human: format!(
            "Preview only. Check for custom jobs and version 1 writers first. Never start a second writer. Command for {count} enrolled sources:\n{shell}{offer}"
        ),
    })
}

pub(super) fn managed_job(home: &Path, daemon: &Path) -> String {
    let base = home.join(".local/share/mesh");
    launch_agent(&[
        daemon,
        Path::new("--runtime"),
        &base.join("runtime"),
        Path::new("--registry"),
        &base.join("registry.json"),
        Path::new("--writer-state"),
        &base.join("state"),
        Path::new("--writer-logs"),
        &base.join("logs"),
        Path::new("--interval-seconds"),
        Path::new("300"),
        Path::new("--no-v1"),
    ])
}

fn launch_agent(argv: &[&Path]) -> String {
    let args = argv
        .iter()
        .map(|arg| {
            let text = arg
                .to_string_lossy()
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            format!("<string>{text}</string>")
        })
        .collect::<String>();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>mesh.backup.local</string>
<key>ProgramArguments</key><array>{args}</array>
<key>Umask</key><integer>63</integer>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
<key>ProcessType</key><string>Background</string>
</dict></plist>
"#
    )
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn move_exclusive(src: &Path, dst: &Path) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let from = CString::new(src.as_os_str().as_bytes())?;
    let to = CString::new(dst.as_os_str().as_bytes())?;
    // SAFETY: both paths are NUL-terminated and valid throughout the call.
    #[cfg(target_os = "macos")]
    let result = unsafe {
        libc::renameatx_np(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    #[cfg(target_os = "linux")]
    // SAFETY: both paths are NUL-terminated and valid throughout the call.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn move_exclusive(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}
