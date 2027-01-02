//! The wizard is a client of existing operations. Inspection never starts a writer.
use crate::{
    daemon, install, inventory,
    output::{Failure, Record, write_record},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    io::{self, BufRead, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

mod staging;

const HELP: &str = "mesh install                         Guided installation on a terminal
mesh install --stage-package         Stage this signed bundle beside the installed version
mesh install --preview [--json]      Inspect without making changes
mesh install --approve --preview ID --revision REV --key KEY [--json]
                                     Initialize private storage only
mesh install --skills-only --help    Manage agent instructions separately
Login startup and managed handoffs require separate approval.";
fn invalid() -> Failure {
    Failure::input("Run mesh install --help for the supported options.")
}
fn blocked() -> Failure {
    Failure::new(
        3,
        "stale_preview",
        "Setup inputs changed or ownership is uncertain.",
        "Inspect mesh doctor --json and review a new installation preview.",
    )
}
fn incompatible_daemon() -> Failure {
    Failure::new(
        3,
        "owner_incompatible",
        "The running daemon does not match this Mesh installation.",
        "Use the existing installation or review a handoff before setup.",
    )
}
fn emit(record: Record, json: bool) -> Result<u8, String> {
    write_record(&mut io::stdout().lock(), record, json).map_err(|e| e.to_string())
}
fn present(path: &Path) -> bool {
    !path
        .symlink_metadata()
        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}
fn home() -> Result<PathBuf, Failure> {
    let p = PathBuf::from(std::env::var_os("HOME").ok_or_else(invalid)?);
    if !p.is_absolute()
        || p.canonicalize().ok().as_ref() != Some(&p)
        || p.to_str().is_none_or(|s| s.chars().any(char::is_control))
    {
        return Err(blocked());
    }
    Ok(p)
}
fn cli() -> Result<PathBuf, Failure> {
    std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(|_| blocked())
}

fn package_available(exe: &Path) -> bool {
    if !exe.ends_with("Mesh.app/Contents/MacOS/mesh") || crate::package::verified_cli().is_err() {
        return false;
    }
    let Some(contents) = exe.ancestors().nth(2) else {
        return false;
    };
    [
        "MacOS/mesh-identity",
        "MacOS/meshed-daemon",
        "MacOS/meshed",
        "Helpers/MeshTools/gh",
        "Helpers/MeshTools/curl",
        "Helpers/MeshTransfer.app/Contents/Helpers/MeshTools/curl",
        "Helpers/MeshTools/git",
        "Helpers/MeshTools/ssh",
        "Helpers/MeshTools/ssh-keygen",
        "Helpers/MeshTransfer.app/Contents/MacOS/mesh-transfer",
        "Helpers/MeshGrant.app/Contents/MacOS/mesh-grant",
        "Resources/mesh-tools.plist",
    ]
    .iter()
    .all(|rel| inventory::fingerprint(&contents.join(rel)).is_some())
}

fn now() -> Result<u64, Failure> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| blocked())
}

// Offline evidence is advisory. A retained receipt cannot prove that
// the remote still has the same branch or that a new local edit is saved.
fn pending_inventory(state: &Path, registry: Option<&Value>) -> Value {
    let Some(bindings) = registry.and_then(|r| r["bindings"].as_object()) else {
        return json!({"evidence":"unavailable"});
    };
    if bindings.len() > 1024 {
        return json!({"evidence":"unavailable","reason":"inventory_limit"});
    }
    let safe = state.canonicalize().ok().as_deref() == Some(state) && install::private(state, true);
    let mut pending = 0;
    let mut unknown = 0;
    let mut verified = 0;
    for id in bindings.keys() {
        let read = || {
            if !safe || id.is_empty() || id.len() > 128 || id.contains('/') {
                return None;
            }
            let file = state.join(format!("attempt-{id}.json"));
            if !install::private(&file, false) {
                return None;
            }
            let bytes = meshed_core::config::read_regular_bounded(&file, 64 * 1024).ok()?;
            let row = serde_json::from_slice::<meshed_protocol::StrictValue>(&bytes)
                .ok()?
                .0;
            (row["target"] == *id).then_some(row)
        };
        let Some(row) = read() else {
            unknown += 1;
            continue;
        };
        match row["phase"].as_str() {
            Some("checking" | "pushing" | "failed") => pending += 1,
            Some("verified")
                if !row["in_flight"].is_null()
                    || !row["fetch_error"].is_null()
                    || row["fetch_failed"] == true =>
            {
                pending += 1
            }
            Some("verified")
                if row["tip"].as_str().is_some_and(|tip| {
                    !tip.is_empty() && row["last"]["commit"] == tip && row["last"]["target"] == *id
                }) =>
            {
                verified += 1
            }
            _ => unknown += 1,
        }
    }
    json!({"evidence":"local_journals","pending":pending,"last_verified":verified,"unknown":unknown})
}

fn local_package(
    launcher: Option<&Path>,
    skill: Option<&Path>,
    default: &Path,
) -> io::Result<Option<PathBuf>> {
    match (launcher, skill) {
        (Some(a), Some(b)) if a != b => Err(io::ErrorKind::InvalidData.into()),
        (Some(cli), _) | (_, Some(cli)) => Ok(Some(cli.with_file_name("meshed-daemon"))),
        (None, None) if present(default) => Ok(Some(default.join("Contents/MacOS/meshed-daemon"))),
        _ => Ok(None),
    }
}

fn local_inventory(home: &Path) -> io::Result<Value> {
    let profile = crate::skills::Profile::current()?;
    if profile.home != home {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let storage = profile.storage(false)?;
    let launcher = crate::launcher::owned_cli(storage.as_ref())?;
    let skill = crate::skills::owned_cli(storage.as_ref())?;
    let Some(daemon) = local_package(
        launcher.as_deref(),
        skill.as_deref(),
        Path::new("/Applications/Mesh.app"),
    )?
    else {
        return Ok(json!({"ownership":"absent"}));
    };
    let package = crate::handoff::package(&daemon)?;
    crate::handoff::check_installed_bindings(&profile, &daemon)?;
    Ok(
        json!({"ownership":"local","bindings":{"state":"verified","launcher_cli":launcher,"skill_cli":skill},"daemon":daemon,"cli":daemon.with_file_name("mesh"),
        "version":package.version,
        "identity":daemon.with_file_name("mesh-identity"),"engine":daemon.with_file_name("meshed")}),
    )
}

// A pending exchange has two reviewed package pins. The ordinary
// installed inventory intentionally recognizes only the current plist.
pub(super) fn handoff_available(
    installed: &Value,
    recovering: bool,
    eligible: impl FnOnce() -> bool,
) -> bool {
    (recovering || installed["ownership"] == "managed") && eligible()
}

fn installed_inventory(home: &Path, login: bool, loaded: Option<bool>) -> Value {
    if !login && loaded == Some(false) {
        if cfg!(target_os = "macos") {
            return local_inventory(home).unwrap_or_else(|_| json!({"ownership":"unavailable"}));
        }
        return json!({"ownership":"absent"});
    }
    let inspect = || {
        let profile = crate::skills::Profile::current().ok()?;
        if profile.home != home || loaded.is_none() {
            return None;
        }
        let daemon = crate::handoff::installed_package(&profile).ok()?;
        let package = crate::handoff::package(&daemon).ok()?;
        use crate::handoff::launch::Scheduler;
        let registration = crate::handoff::launch::Launchctl
            .inspect(home, &[&daemon])
            .ok()?;
        if Some(registration.is_some()) != loaded {
            return None;
        }
        let bindings = || -> io::Result<Value> {
            let storage = profile.storage(false)?;
            let launcher = crate::launcher::owned_cli(storage.as_ref())?;
            let skill = crate::skills::owned_cli(storage.as_ref())?;
            crate::handoff::check_installed_bindings(&profile, &daemon)?;
            Ok(json!({"state":"verified","launcher_cli":launcher,"skill_cli":skill}))
        };
        let routes = bindings().unwrap_or_else(|_| json!({"state":"pending_or_unverified"}));
        Some(
            json!({"ownership":"managed","bindings":routes,"version":package.version,"daemon":daemon,
            "cli":daemon.with_file_name("mesh"),"identity":daemon.with_file_name("mesh-identity"),
            "engine":daemon.with_file_name("meshed"),"pid":registration.and_then(|job|job.pid())}),
        )
    };
    inspect().unwrap_or_else(|| json!({"ownership":"unavailable"}))
}

fn preview(home: &Path) -> Result<Record, Failure> {
    preview_at(home, now()?)
}

fn preview_at(home: &Path, issued: u64) -> Result<Record, Failure> {
    let base = home.join(".local/share/mesh");
    let runtime = base.join("runtime");
    let job = home.join("Library/LaunchAgents/mesh.backup.local.plist");
    let legacy = meshed_core::ownership::existing_owner(home).is_some();
    let socket = present(&runtime.join("daemon.sock"));
    let login = present(&job);
    let loaded = crate::handoff::loaded();
    let exe = cli()?;
    let daemon = exe.with_file_name("meshed-daemon");
    let cli_digest = inventory::fingerprint(&exe);
    let daemon_digest = inventory::fingerprint(&daemon);
    let registry = base.join("registry.json");
    let stored = if registry.canonicalize().ok().as_ref() == Some(&registry) {
        meshed_core::config::read_regular_bounded(&registry, 16 * 1024 * 1024)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    } else {
        None
    };
    let mut revision = stored
        .as_ref()
        .and_then(|r| r["revision"].as_u64())
        .unwrap_or_default();
    let summary = stored.as_ref().map(|r| {
        let count = |k:&str| r[k].as_object().map_or(0, |o| o.len());
        let paused = r["sources"].as_object().map_or(0,|rows|rows.values().filter(|row|row["source"]["paused"]==true).count());
        let active:Vec<_>=r["sources"].as_object().into_iter().flatten().filter(|(_,r)|r["source"]["paused"]==false && r["source"]["mode"]=="sync").map(|(id,r)|json!({"id":id,"folder":r["source"]["path"]})).collect();
        json!({"active":active,"folders":count("sources"),"paused":paused,"repositories":count("repositories"),"profiles":count("profiles"),"destinations":count("bindings")})
    });
    let mut service = Value::Null;
    let pending = crate::handoff::inspected_pending(&base).ok();
    let (stage, next) = if pending.is_none() {
        (
            "handoff_blocked",
            "The managed handoff journal is unreadable or invalid. Keep both packages and the journal in place. Check its ownership and permissions before retrying the preview.",
        )
    } else if legacy || ((login || loaded != Some(false)) && !socket) {
        (
            "review_owner",
            "Inspect existing jobs with mesh doctor --json. Keep the existing writer in place.",
        )
    } else if cli_digest.is_none()
        || daemon_digest.is_none()
        || (socket || !present(&base)) && install::verified_daemon(&daemon).is_err()
    {
        (
            "repair",
            "Install the matching mesh and meshed-daemon together.",
        )
    } else if socket {
        (
            "attach",
            "Authenticate the existing local daemon before continuing.",
        )
    } else if !present(&base) {
        (
            "initialize",
            "Create a private runtime. This does not start synchronization.",
        )
    } else {
        match install::prepare(false, None) {
            Ok(p) if p.data["action"] == "install" => {
                service = p.data;
                let registry = meshed_core::config::read_regular_bounded(
                    &base.join("registry.json"),
                    16 * 1024 * 1024,
                )
                .map_err(|_| blocked())?;
                revision = serde_json::from_slice::<Value>(&registry)
                    .ok()
                    .and_then(|v| v["revision"].as_u64())
                    .ok_or_else(blocked)?;
                (
                    "setup",
                    "Resume setup on a terminal. No background delivery will start automatically.",
                )
            }
            _ => (
                "review_owner",
                "Inspect the existing runtime and any archived jobs before continuing.",
            ),
        }
    };
    let mut data = json!({"stage":stage,"revision":revision.to_string(),"runtime":runtime,"login_job_present":login,"socket_present":socket,"other_owner":legacy,"package_version":env!("CARGO_PKG_VERSION"),"executable":exe,"cli_sha256":cli_digest,"daemon_sha256":daemon_digest,"service":service,"next_step":next,"started":false,"requires_terminal":stage!="initialize"});
    data["inventory"] = json!({"configured":summary, "delivery":"requires_current_status", "status_argv":[exe,"status","--json","--require-healthy"]});
    data["inventory"]["installed"] = installed_inventory(home, login, loaded);
    data["inventory"]["pending_work"] = pending_inventory(&base.join("state"), stored.as_ref());
    let reason = match stage {
        "handoff_blocked" => Some("handoff_journal_unavailable"),
        "repair" => Some("missing_or_unsafe_binary"),
        "review_owner" if legacy => Some("legacy_owner"),
        "review_owner" => Some("inspect_existing_job"),
        "setup" | "attach" => Some("human_action"),
        _ => None,
    };
    data["blocking_code"] = json!(reason);
    let recovering = pending == Some(true);
    data["inventory"]["handoff_pending"] = json!(pending);
    let next = if recovering {
        data["blocking_code"] = json!("handoff_pending");
        let guidance = "Managed handoff is pending. Preserve both packages and resume the original handoff before other changes.";
        data["next_step"] = json!(guidance);
        guidance
    } else {
        next
    };
    let replace_writer = pending.is_some()
        && cfg!(target_os = "macos")
        && login
        && !legacy
        && handoff_available(
            &data["inventory"]["installed"],
            recovering,
            crate::handoff::eligible,
        );
    data["capabilities"] = json!({
        "initialize": !recovering && stage == "initialize", "temporary_session": !recovering && stage == "setup",
        "attach": !recovering && stage == "attach", "login_startup": !recovering && cfg!(target_os="macos") && stage == "setup",
        "replace_writer":replace_writer
    });
    data["resume"] = json!({"argv":[exe,"install"], "requires_terminal":true, "stage":stage,"revision":revision.to_string()});
    data["helpers"] = json!({"identity_sha256":inventory::fingerprint(&exe.with_file_name("mesh-identity")), "engine_sha256": inventory::fingerprint(&exe.with_file_name("meshed"))});
    data["login_job_sha256"] = json!(inventory::fingerprint(&job));
    data["viewer"] = crate::viewer::inspect(home);
    data["job_loaded"] = json!(loaded);
    use std::os::unix::fs::MetadataExt;
    if let Ok(dir) = runtime.symlink_metadata()
        && dir.is_dir()
    {
        data["runtime_directory_identity"] = json!([dir.dev(), dir.ino()]);
        if let Ok(sock) = runtime.join("daemon.sock").symlink_metadata() {
            data["runtime_identity"] = json!([dir.dev(), dir.ino(), sock.dev(), sock.ino()]);
        }
    }
    let packaged = package_available(&exe);
    data["capabilities"]["signed_package"] = json!(packaged);
    data["capabilities"]["identity_methods"] = if packaged && pending == Some(false) {
        json!(["github_app", "private_gh", "dedicated_ssh"])
    } else {
        json!([])
    };
    data["capabilities"]["local_trial"] = json!(pending == Some(false));
    data["skills"] = crate::skills::inventory();
    let harnesses = match data["skills"]["targets"].as_array() {
        Some(targets) => {
            let readers: Vec<_> = targets
                .iter()
                .filter_map(|row| row["target"]["readers"].as_array())
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            if readers.is_empty() {
                "none detected".to_string()
            } else {
                readers.join(", ")
            }
        }
        None => "unavailable".to_string(),
    };
    let diagnostics = format!(
        "CLI {}\nDaemon {}\nSigned isolation package {}\nLogin job on disk {login}, loaded {loaded:?}, runtime socket {socket}\nInstalled writer {}\nLocal delivery journals {}\nConfigured sources {}\nAgent harness inventory {harnesses}",
        exe.display(),
        daemon.display(),
        packaged,
        data["inventory"]["installed"],
        data["inventory"]["pending_work"],
        data["inventory"]["configured"]
    );
    if stage == "initialize" {
        data["expires_at_unix"] = json!(issued.checked_add(900).ok_or_else(blocked)?);
    }
    let digest: String = Sha256::digest(serde_json::to_vec(&data).map_err(|_| blocked())?)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    data["preview_id"] = if stage == "initialize" {
        json!(format!("{issued:016x}{}", &digest[..48]))
    } else {
        json!(digest)
    };
    Ok(Record {
        kind: "install_preview",
        human: format!(
            "Mesh {} · {stage}\nRuntime {}\n{diagnostics}\n{next}",
            env!("CARGO_PKG_VERSION"),
            runtime.display()
        ),
        data,
        exit: 0,
    })
}

fn initialize(home: &Path, id: &str, revision: &str, key: &str) -> Result<Record, Failure> {
    if revision != "0"
        || id.len() != 64
        || !id.bytes().all(|c| c.is_ascii_hexdigit())
        || key.is_empty()
        || key.len() > 128
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(invalid());
    }
    let receipt = format!("mesh-install-v1 {id} {key}");
    let base = home.join(".local/share/mesh");
    let marker = base.join("init.receipt");
    if base.canonicalize().ok().as_deref() == Some(&base)
        && meshed_core::config::read_regular_bounded(&marker, 256)
            .is_ok_and(|v| v == receipt.as_bytes())
    {
        return Ok(Record {
            kind: "init",
            exit: 0,
            human: "Previously initialized. Recheck current status before continuing.".into(),
            data: json!({"replayed":true,"runtime":base.join("runtime"),"started":false}),
        });
    }
    let issued = u64::from_str_radix(&id[..16], 16).map_err(|_| invalid())?;
    if now()?.checked_sub(issued).is_none_or(|age| age >= 900) {
        return Err(blocked());
    }
    let p = preview_at(home, issued)?;
    if p.data["stage"] != "initialize" || p.data["preview_id"] != id {
        return Err(blocked());
    }
    install::prepare_bound(true, None, Some(&receipt))
}
pub(crate) fn ask(prompt: &str) -> Result<String, Failure> {
    eprint!("{prompt} ");
    io::stderr().flush().map_err(|_| invalid())?;
    let mut line = String::new();
    if io::stdin()
        .lock()
        .take(4097)
        .read_line(&mut line)
        .map_err(|_| invalid())?
        == 0
        || line.len() > 4096
        || line.trim().chars().any(char::is_control)
    {
        return Err(Failure::input(
            "Setup cancelled. Run mesh install to resume.",
        ));
    }
    Ok(line.trim().to_owned())
}
pub(crate) fn confirm(prompt: &str) -> Result<bool, Failure> {
    Ok(ask(&format!("{prompt} [y/N]"))?.eq_ignore_ascii_case("y"))
}

async fn review_pages(runtime: &Path, plan: &Value) -> Result<bool, Failure> {
    let id = plan["preview_id"].as_str().ok_or_else(Failure::protocol)?;
    let revision = plan["revision"].as_str().ok_or_else(Failure::protocol)?;
    let mut page = daemon::wizard(runtime, &["sync", "details", "--preview", id]).await?;
    let mut offset = 0;
    while !page["next"].is_null() {
        let next = &page["next"];
        let advance = next["offset"].as_u64().ok_or_else(Failure::protocol)?;
        if next["revision"].as_str() != Some(revision) || advance <= offset {
            return Err(Failure::protocol());
        }
        if !confirm("Read the next page? Declining defers approval.")? {
            return Ok(false);
        }
        offset = advance;
        page = daemon::wizard(
            runtime,
            &[
                "sync",
                "details",
                "--preview",
                id,
                "--revision",
                revision,
                "--offset",
                &offset.to_string(),
            ],
        )
        .await?;
    }
    Ok(true)
}

async fn apply(runtime: &Path, category: &str, action: &str, plan: &Value) -> Result<(), Failure> {
    let id = plan["preview_id"].as_str().ok_or_else(Failure::protocol)?;
    let revision = plan["revision"].as_str().ok_or_else(Failure::protocol)?;
    let key = format!("install-{id}");
    let mut args = vec![
        category,
        action,
        "--preview",
        id,
        "--revision",
        revision,
        "--key",
        &key,
    ];
    if plan["access"] == true {
        args.push("--access");
    }
    if plan["history"] == true {
        if category == "destination"
            && (!review_pages(runtime, plan).await?
                || !confirm("Allow the new destination to read the retained history shown above?")?)
        {
            return Ok(());
        }
        args.push("--history");
    }
    if confirm("Apply this exact preview and the permissions shown above?")? {
        daemon::wizard(runtime, &args).await?;
    }
    Ok(())
}
fn choose_folder(runtime: &Path) -> Result<Option<String>, Failure> {
    use meshed_core::folder_grant;
    let Some(helper) = folder_grant::helper().map_err(|_| blocked())? else {
        return ask("Absolute folder path?").map(Some);
    };
    crate::package::verified_cli().map_err(|_| blocked())?;
    if !confirm("Open the macOS picker for this folder?")? {
        return Ok(None);
    }
    let output = Command::new(helper)
        .arg("pick")
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::inherit())
        .output()
        .map_err(|_| blocked())?;
    if !output.status.success() {
        return Err(Failure::input("Folder selection cancelled or unavailable."));
    }
    let root = folder_grant::selected(&output.stdout).map_err(|_| blocked())?;
    eprintln!("Selected {}", root.display());
    let state = runtime.parent().ok_or_else(blocked)?.join("state");
    let expected = folder_grant::revision(&state, &root).map_err(|_| blocked())?;
    if expected.is_some() {
        eprintln!("This replaces the saved permission for the same path.");
    }
    if !confirm("Allow Mesh to reopen this folder at login?")? {
        return Ok(None);
    }
    folder_grant::store(&state, &output.stdout, expected).map_err(|_| blocked())?;
    eprintln!(
        "Saved permission for {} independently of enrollment. Cancelling later steps keeps it. Use revoke in mesh install with this exact path to withdraw it.",
        root.display()
    );
    if confirm("Withdraw this permission immediately and skip enrollment?")? {
        folder_grant::revoke(&state, &root, Sha256::digest(&output.stdout).into())
            .map_err(|_| blocked())?;
        return Ok(None);
    }
    Ok(Some(root.to_str().ok_or_else(blocked)?.to_owned()))
}

fn revoke(runtime: &Path) -> Result<(), Failure> {
    let path = PathBuf::from(ask("Exact folder path to revoke?")?);
    let state = runtime.parent().ok_or_else(blocked)?.join("state");
    let expected = meshed_core::folder_grant::revision(&state, &path)
        .map_err(|_| blocked())?
        .ok_or_else(blocked)?;
    eprintln!(
        "Stop future Mesh access to {}. Files, history and remote permissions remain unchanged.",
        path.display()
    );
    if confirm("Forget the local grant?")? {
        meshed_core::folder_grant::revoke(&state, &path, expected).map_err(|_| blocked())?;
    }
    Ok(())
}

fn ssh_destination(profile: &Value) -> Result<Vec<String>, Failure> {
    let grant = &profile["transport"]["isolated"]["grant"];
    let ssh = &grant["git"]["ssh"];
    let app = &grant["api"]["app"];
    let generation = grant["generation"]
        .as_u64()
        .ok_or_else(blocked)?
        .to_string();
    let app_id = app["app_id"].as_u64().ok_or_else(blocked)?.to_string();
    let installation = app["installation_id"]
        .as_u64()
        .ok_or_else(blocked)?
        .to_string();
    let mut args = vec![
        "destination",
        "setup",
        profile["profile_id"].as_str().ok_or_else(blocked)?,
        "--method",
        "ssh",
        "--api-method",
        "app",
        "--host",
        profile["host"].as_str().ok_or_else(blocked)?,
        "--owner",
        profile["owner"].as_str().ok_or_else(blocked)?,
        "--generation",
        &generation,
        "--app-id",
        &app_id,
        "--installation-id",
        &installation,
        "--signer-id",
        app["signer_id"].as_str().ok_or_else(blocked)?,
        "--key-id",
        ssh["key_id"].as_str().ok_or_else(blocked)?,
        "--host-key",
        ssh["host_key"].as_str().ok_or_else(blocked)?,
    ];
    if grant["create"].as_bool().ok_or_else(blocked)? {
        args.push("--create");
    }
    Ok(args.into_iter().map(str::to_owned).collect())
}

fn private_gh_destination(profile: &Value) -> Result<Vec<String>, Failure> {
    let grant = &profile["transport"]["isolated"]["grant"];
    let generation = grant["generation"]
        .as_u64()
        .ok_or_else(blocked)?
        .to_string();
    let account = grant["api"]["private_gh"]["account_id"]
        .as_u64()
        .ok_or_else(blocked)?
        .to_string();
    let mut args = vec![
        "destination",
        "setup",
        profile["profile_id"].as_str().ok_or_else(blocked)?,
        "--method",
        "private-gh",
        "--host",
        profile["host"].as_str().ok_or_else(blocked)?,
        "--owner",
        profile["owner"].as_str().ok_or_else(blocked)?,
        "--generation",
        &generation,
        "--account-id",
        &account,
    ];
    if grant["create"].as_bool().ok_or_else(blocked)? {
        args.push("--create");
    }
    Ok(args.into_iter().map(str::to_owned).collect())
}

async fn configure(runtime: &Path) -> Result<(), Failure> {
    let packaged = package_available(&cli()?);
    loop {
        match ask("Choose [local / destination / ssh / gh / folder / status / revoke / done] (Enter to finish)")?
            .as_str()
        {
            "" | "done" => return Ok(()),
            "status" => {
                daemon::wizard(runtime, &["sync", "list"]).await?;
            }
            "revoke" => {
                revoke(runtime)?;
            }
            "ssh" | "gh" | "destination" if !packaged => {
                eprintln!("GitHub setup needs the signed isolation package. Choose local for a trial.");
            }
            "ssh" => {
                let file = PathBuf::from(ask("Absolute path to the public SSH setup JSON?")?);
                if !file.is_absolute() {
                    return Err(invalid());
                }
                let state = runtime.parent().ok_or_else(blocked)?.join("state");
                let resume = confirm("Resume an already prepared key?")?;
                let Some(profile) = crate::identity::guided_ssh(state, file, resume).await? else {
                    continue;
                };
                let args = ssh_destination(&profile)?;
                if !confirm("Review a destination using this verified SSH identity?")? {
                    continue;
                }
                if args.last().is_some_and(|arg| arg == "--create")
                    && !confirm("Allow this identity to create private repositories for the reviewed owner?")? {
                    continue;
                }
                let plan = daemon::wizard(runtime,&args.iter().map(String::as_str).collect::<Vec<_>>()).await?;
                apply(runtime, "destination", "apply", &plan).await?;
            }
            "gh" => {
                let file = PathBuf::from(ask("Absolute path to the public private gh profile JSON?")?);
                if !file.is_absolute() {
                    return Err(invalid());
                }
                let state = runtime.parent().ok_or_else(blocked)?.join("state");
                let Some(profile) = crate::identity::guided_gh(state, file).await? else {
                    continue;
                };
                if !confirm("Review a destination using this verified GitHub identity?")? {
                    continue;
                }
                let args = private_gh_destination(&profile)?;
                if args.last().is_some_and(|arg| arg == "--create")
                    && !confirm("Allow this identity to create private repositories for the reviewed owner?")?
                {
                    continue;
                }
                let plan = daemon::wizard(runtime, &args.iter().map(String::as_str).collect::<Vec<_>>()).await?;
                apply(runtime, "destination", "apply", &plan).await?;
            }
            "local" => {
                let name = ask("Local profile name?")?;
                let plan = daemon::wizard(runtime,&["destination","preview",&name,"--local"]).await?;
                apply(runtime,"destination","apply",&plan).await?;
            }
            "destination" => {
                let name = ask("Profile name?")?;
                let host = ask("GitHub host [github.com]")?;
                let generation =
                    ask("Identity generation [1], increase when rotating credentials")?;
                let generation = if generation.is_empty() {
                    "1"
                } else {
                    generation.as_str()
                };
                let plan = daemon::wizard(
                    runtime,
                    &[
                        "destination",
                        "setup",
                        &name,
                        "--generation",
                        generation,
                        "--host",
                        if host.is_empty() { "github.com" } else { &host },
                    ],
                )
                .await?;
                apply(runtime, "destination", "apply", &plan).await?;
            }
            "folder" => {
                let Some(folder) = choose_folder(runtime)? else {
                    continue;
                };
                if !Path::new(&folder).is_absolute() || folder.contains("://") {
                    return Err(invalid());
                }
                let primary = ask(
                    "Primary (profile=URL, profile=/absolute/path.git, or profile to create a private repository)?",
                )?;
                let mut create = !primary.contains('=');
                let mut args = vec![
                    "sync".to_string(),
                    "preview".into(),
                    folder,
                    "--primary".into(),
                    primary,
                ];
                for (flag, prompt) in [
                    (
                        "--copy",
                        "Additional copy (profile=URL or profile to create), Enter to finish",
                    ),
                    ("--exclude", "Exclude relative path, Enter to finish"),
                ] {
                    loop {
                        let value = ask(prompt)?;
                        if value.is_empty() {
                            break;
                        }
                        create |= flag == "--copy" && !value.contains('=');
                        args.extend([flag.into(), value]);
                    }
                }
                // Propose the reviewed policy. Consent is collected only after
                // displaying every page, before sending the enable request.
                args.push("--reviewed-access".into());
                let plan = daemon::wizard(
                    runtime,
                    &args.iter().map(String::as_str).collect::<Vec<_>>(),
                )
                .await?;
                if review_pages(runtime, &plan).await? {
                    if !confirm("Reviewed repository readers and approved this access preview?")? {
                        continue;
                    }
                    if create && !confirm("Create the private repositories shown in this preview?")? {
                        continue;
                    }
                    eprintln!("Enabling sync can publish files when the writer runs.");
                    apply(runtime, "sync", "enable", &plan).await?;
                }
            }
            _ => eprintln!("Select local, destination, ssh, folder, status, revoke or done."),
        }
    }
}

async fn restore_trial(runtime: &Path) -> Result<(), Failure> {
    daemon::wizard(runtime, &["sync", "list"]).await?;
    let source = ask("Source ID for the restore trial?")?;
    daemon::wizard(runtime, &["sync", "history", &source]).await?;
    let version = ask("Full version to restore?")?;
    daemon::wizard(runtime, &["sync", "compare", &source, "--other", &version]).await?;
    let path = ask("New output directory outside every enrolled folder?")?;
    if !Path::new(&path).is_absolute() || present(Path::new(&path)) {
        return Err(invalid());
    }
    // A fresh user request can reuse a previously removed output path.
    // Reuse the printed key only to retry this particular extraction.
    let id = crate::skills::random_tag().map_err(|_| blocked())?;
    eprintln!("Extract {source} at {version} to {path}. Retry key restore-{id}");
    if confirm("Restore this version to the new directory?")? {
        daemon::wizard(
            runtime,
            &[
                "sync",
                "restore",
                &source,
                "--version",
                &version,
                "--to",
                &path,
                "--key",
                &format!("restore-{id}"),
            ],
        )
        .await?;
        if !Path::new(&path)
            .symlink_metadata()
            .is_ok_and(|m| m.is_dir())
        {
            return Err(blocked());
        }
        eprintln!("Compare the restored files with the originals before relying on this copy.");
    }
    Ok(())
}

fn verify_daemon(plan: &Value, peer: meshed_client::DaemonPeer) -> Result<(), Failure> {
    let executable = plan["executable"].as_str().ok_or_else(blocked)?;
    let expected = Path::new(executable).with_file_name("meshed-daemon");
    let digest = plan["daemon_sha256"]
        .as_str()
        .ok_or_else(incompatible_daemon)?;
    if inventory::fingerprint(&expected).as_deref() != Some(digest)
        || !crate::runtime::matches_daemon(
            peer.pid,
            &expected,
            plan["capabilities"]["signed_package"] == true,
        )
    {
        return Err(incompatible_daemon());
    }
    Ok(())
}

#[derive(PartialEq, Eq)]
enum SessionOutcome {
    Completed,
    Declined,
}

fn paused_session(plan: &Value) -> Record {
    Record {
        kind: "install_preview",
        data: json!({"stage": "session_declined", "resume": plan["resume"]}),
        human: "Installation paused. Run this command again to resume.".into(),
        exit: 0,
    }
}

async fn session(home: &Path, plan: &Value, foreground: bool) -> Result<SessionOutcome, Failure> {
    let runtime = home.join(".local/share/mesh/runtime");
    use crate::runtime::{SESSION_PEER, SessionOwner, session_directory};
    if plan["stage"] == "attach" {
        if plan["capabilities"]["attach"] != true {
            return Err(if plan["blocking_code"] == "owner_incompatible" {
                incompatible_daemon()
            } else {
                blocked()
            });
        }
        let endpoint =
            serde_json::from_value(plan["runtime_identity"].clone()).map_err(|_| blocked())?;
        let peer = daemon::session_peer(&runtime, SessionOwner::Existing(endpoint)).await?;
        if plan["inventory"]["owner_pid"].as_u64() != Some(u64::from(peer.pid)) {
            return Err(blocked());
        }
        verify_daemon(plan, peer)?;
        return SESSION_PEER
            .scope(peer, async {
                daemon::inventory_status(&runtime).await?;
                if !confirm(&format!(
                    "Use authenticated daemon PID {}? Existing schedules continue.",
                    peer.pid
                ))? {
                    return Ok(SessionOutcome::Declined);
                }
                if preview(home)?.data["preview_id"] != plan["preview_id"] {
                    return Err(blocked());
                }
                verify_daemon(plan, peer)?;
                daemon::connect(&runtime).await?;
                configure(&runtime)
                    .await
                    .map(|()| SessionOutcome::Completed)
            })
            .await;
    }
    let directory = serde_json::from_value::<[u64; 2]>(plan["runtime_directory_identity"].clone())
        .map_err(|_| blocked())?;
    let command = plan["service"]["argv"].as_array().ok_or_else(blocked)?;
    let args: Vec<_> = command
        .iter()
        .map(|a| a.as_str().ok_or_else(blocked))
        .collect::<Result<_, _>>()?;
    let revision = plan["revision"].as_str().ok_or_else(blocked)?;
    let selected;
    let options = if foreground {
        let sources = plan["inventory"]["configured"]["active"]
            .as_array()
            .ok_or_else(blocked)?;
        eprintln!(
            "Eligible folders {}",
            plan["inventory"]["configured"]["active"]
        );
        selected = if sources.len() == 1 {
            sources[0]["id"].as_str().ok_or_else(blocked)?.to_owned()
        } else {
            ask("Source ID for this first delivery?")?
        };
        if !sources.iter().any(|s| s["id"] == selected) {
            return Err(invalid());
        }
        eprintln!(
            "Start the writer now for {selected} only at revision {revision}. It can change local files, commit and push. It stops when you finish this session."
        );
        vec![
            "--foreground-revision",
            revision,
            "--foreground-source",
            selected.as_str(),
        ]
    } else {
        vec!["--setup-session"]
    };
    eprintln!("Temporary daemon {args:?} {options:?}");
    let question = if foreground {
        "Approve this foreground writer for the selected folder?"
    } else {
        "Start this local session with the scheduler paused?"
    };
    if !confirm(question)? {
        return Ok(SessionOutcome::Declined);
    }
    if preview(home)?.data["preview_id"] != plan["preview_id"]
        || session_directory(&runtime).map_err(|_| blocked())? != directory
    {
        return Err(blocked());
    }
    let mut child = Command::new(args.first().ok_or_else(blocked)?)
        .args(&args[1..])
        .args(options)
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|_| blocked())?;
    let outcome = async {
        for _ in 0..100 {
            if child.try_wait().map_err(|_| blocked())?.is_some() {
                return Err(blocked());
            }
            let peer = match daemon::session_peer(
                &runtime,
                SessionOwner::Child {
                    pid: child.id(),
                    directory,
                },
            )
            .await
            {
                Ok(peer) => peer,
                Err(error) if error.code == "unavailable" => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
                Err(error) => return Err(error),
            };
            return SESSION_PEER
                .scope(peer, async {
                    let ready = daemon::inventory_status(&runtime).await?;
                    if child.try_wait().map_err(|_| blocked())?.is_some() {
                        return Err(blocked());
                    }
                    if !foreground {
                        return configure(&runtime).await;
                    }
                    let mut report = ready;
                    loop {
                        eprintln!("{}", report.human);
                        match ask("Check each copy [refresh / restore / stop] (Enter to stop)")?
                            .as_str()
                        {
                            "refresh" => {}
                            "restore" => restore_trial(&runtime).await?,
                            _ => return Ok(()),
                        }
                        report = daemon::inventory_status(&runtime).await?;
                    }
                })
                .await;
        }
        Err(blocked())
    }
    .await;
    drop(child.stdin.take());
    for _ in 0..200 {
        if let Some(exit) = child.try_wait().map_err(|_| blocked())? {
            if !exit.success() {
                return Err(blocked());
            }
            return outcome.map(|()| SessionOutcome::Completed);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    eprintln!(
        "Mesh daemon PID {} has not exited. Runtime {}",
        child.id(),
        runtime.display()
    );
    Err(Failure::new(
        3,
        "draining",
        "The temporary daemon may still be completing approved work.",
        "Check mesh status --json and wait for the reported process to exit before retrying mesh install. Leave its locks in place.",
    ))
}

// Live evidence can change while a person reviews an installation. Never
// include the changing event sequence in the mutation approval digest.
async fn inspect(home: &Path) -> Result<Record, Failure> {
    let mut plan = preview(home)?;
    plan.data["resume"]["preview_id"] = plan.data["preview_id"].clone();
    if plan.data["stage"] == "attach"
        || (plan.data["inventory"]["handoff_pending"] == true
            && plan.data["socket_present"] == true)
    {
        use crate::runtime::{SESSION_PEER, SessionOwner};
        let runtime = home.join(".local/share/mesh/runtime");
        let status = async {
            let endpoint = serde_json::from_value(plan.data["runtime_identity"].clone())
                .map_err(|_| blocked())?;
            let peer = daemon::session_peer(&runtime, SessionOwner::Existing(endpoint)).await?;
            plan.data["inventory"]["owner_pid"] = json!(peer.pid);
            verify_daemon(&plan.data, peer)?;
            SESSION_PEER
                .scope(peer, daemon::inventory_status(&runtime))
                .await
        }
        .await;
        match status {
            Ok(report) => {
                plan.data["inventory"]["delivery"] = report.data;
                plan.human.push_str(&format!(
                    "\nAuthenticated PID {}\n{}",
                    plan.data["inventory"]["owner_pid"], report.human
                ));
            }
            Err(error) => {
                plan.data["inventory"]["delivery"] = json!({"unavailable":error.code});
                plan.data["capabilities"]["attach"] = json!(false);
                let reason = if error.code == "owner_incompatible" {
                    "owner_incompatible"
                } else {
                    "owner_unverified"
                };
                plan.data["inventory"]["owner_blocking_code"] = json!(reason);
                if plan.data["inventory"]["handoff_pending"] == false {
                    plan.data["blocking_code"] = json!(reason);
                }
                if error.code == "owner_incompatible" {
                    plan.human.push_str("\nThe running daemon does not match this Mesh installation. Use the existing installation or review a handoff.");
                } else {
                    plan.human.push_str(
                        "\nThe current owner could not be authenticated. Check mesh doctor --json.",
                    );
                }
            }
        }
    }
    Ok(plan)
}

fn require_reviewable(plan: &Record) -> Result<(), Failure> {
    if !plan.data["inventory"]["handoff_pending"].is_boolean() {
        return Err(Failure::new(
            6,
            "handoff_journal_unavailable",
            "Mesh cannot verify the managed handoff journal.",
            "Preserve both packages and the journal. Review ownership and permissions, then rerun the installation preview.",
        ));
    }
    Ok(())
}

async fn refreshed_review(home: &Path) -> Result<Record, Failure> {
    let plan = inspect(home).await?;
    require_reviewable(&plan)?;
    Ok(plan)
}

pub(super) async fn after_session(
    home: &Path,
) -> Result<std::ops::ControlFlow<Record, Record>, Failure> {
    let mut plan = refreshed_review(home).await?;
    if plan.data["inventory"]["handoff_pending"] == true
        || (plan.data["stage"] == "attach" && plan.data["capabilities"]["attach"] != true)
    {
        plan.exit = 3;
        return Ok(std::ops::ControlFlow::Break(plan));
    }
    Ok(std::ops::ControlFlow::Continue(plan))
}

fn can_manage_bindings(plan: &Record) -> bool {
    plan.data["inventory"]["handoff_pending"] == false
        && (plan.data["stage"] == "setup"
            || (plan.data["stage"] == "attach" && plan.data["capabilities"]["attach"] == true))
}

pub(crate) async fn entry(args: &[OsString]) -> Result<u8, String> {
    let json = args.iter().any(|a| a == "--json");
    let flags: Vec<_> = args
        .iter()
        .filter(|a| *a != "--json")
        .map(|a| a.to_str().unwrap_or(""))
        .collect();
    if args.len() != flags.len() + usize::from(json) {
        return Ok(invalid().report(json));
    }
    if matches!(flags.as_slice(), ["--help" | "-h"]) && !json {
        println!("{HELP}");
        return Ok(0);
    }
    let result = async {
        let home = home()?;
        match flags.as_slice() {
            [
                "--approve",
                "--preview",
                id,
                "--revision",
                rev,
                "--key",
                key,
            ] => initialize(&home, id, rev, key),
            ["--preview"] => inspect(&home).await,
            ["--stage-package"]
                if !json
                    && io::stdin().is_terminal()
                    && io::stdout().is_terminal()
                    && io::stderr().is_terminal() =>
            {
                staging::wizard(&home).await
            }
            [] if json
                || !io::stdin().is_terminal()
                || !io::stdout().is_terminal()
                || !io::stderr().is_terminal() =>
            {
                inspect(&home).await
            }
            [] => {
                let mut p = inspect(&home).await?;
                eprintln!("{}", p.human);
                require_reviewable(&p)?;
                if p.data["stage"] == "initialize" && confirm("Initialize private storage?")? {
                    initialize(
                        &home,
                        p.data["preview_id"].as_str().ok_or_else(blocked)?,
                        "0",
                        "interactive",
                    )?;
                    p = refreshed_review(&home).await?;
                }
                let installed_job =
                    p.data["login_job_present"] == true && p.data["other_owner"] == false;
                if cfg!(target_os = "macos") && installed_job {
                    let pending = p.data["inventory"]["handoff_pending"] == true;
                    if pending && p.data["capabilities"]["replace_writer"] != true {
                        return Err(blocked());
                    }
                    if p.data["capabilities"]["replace_writer"] == true
                        && confirm("Review an exclusive managed-job handoff?")?
                    {
                        let replacement = crate::handoff::wizard().map_err(|error| {
                            eprintln!("{error}");
                            blocked()
                        })?;
                        if let Some(daemon) = replacement {
                            if let Some(record) = install::start_now(&home, &daemon).await? {
                                return Ok(record);
                            }
                            return preview(&home);
                        }
                    }
                    if pending {
                        return Ok(p);
                    }
                    let daemon = cli()?.with_file_name("meshed-daemon");
                    if (p.data["stage"] == "review_owner"
                        || install::activation_pending(&home, &daemon))
                        && let Some(record) = install::start_now(&home, &daemon).await?
                    {
                        return Ok(record);
                    }
                }
                if p.data["inventory"]["handoff_pending"] == true {
                    return Ok(p);
                }
                if (p.data["stage"] == "setup"
                    || (p.data["stage"] == "attach" && p.data["capabilities"]["attach"] == true))
                    && p.data["inventory"]["configured"]["folders"]
                        .as_u64()
                        .is_some_and(|n| n > 0)
                    && cfg!(target_os = "macos")
                    && cli()?.ends_with("Mesh.app/Contents/MacOS/mesh")
                    && confirm("Review renewing a saved folder permission before starting?")?
                {
                    choose_folder(&home.join(".local/share/mesh/runtime"))?;
                }
                if matches!(p.data["stage"].as_str(), Some("setup" | "attach")) {
                    let was_setup = p.data["stage"] == "setup";
                    if session(&home, &p.data, false).await? == SessionOutcome::Declined {
                        return Ok(paused_session(&p.data));
                    }
                    p = match after_session(&home).await? {
                        std::ops::ControlFlow::Break(report) => return Ok(report),
                        std::ops::ControlFlow::Continue(report) => report,
                    };
                    if was_setup
                        && p.data["stage"] == "setup"
                        && p.data["inventory"]["handoff_pending"] == false
                        && p.data["inventory"]["configured"]["active"]
                            .as_array()
                            .is_some_and(|s| !s.is_empty())
                    {
                        eprintln!("{}", p.data["service"]);
                        if session(&home, &p.data, true).await? == SessionOutcome::Declined {
                            return Ok(paused_session(&p.data));
                        }
                        p = match after_session(&home).await? {
                            std::ops::ControlFlow::Break(report) => return Ok(report),
                            std::ops::ControlFlow::Continue(report) => report,
                        };
                    }
                }
                if p.data["inventory"]["handoff_pending"] == true {
                    return Ok(p);
                }
                if p.data["stage"] == "review_owner"
                    && p.data["login_job_present"] == true
                    && p.data["other_owner"] == false
                    && crate::skills::Profile::current()
                        .and_then(|profile| crate::handoff::installed_package(&profile))
                        .is_ok_and(|daemon| {
                            cli().is_ok_and(|cli| daemon == cli.with_file_name("meshed-daemon"))
                        })
                {
                    if confirm("Review revoking a local folder permission?")? {
                        revoke(&home.join(".local/share/mesh/runtime"))?;
                    }
                    p = refreshed_review(&home).await?;
                }
                let launcher_allowed = can_manage_bindings(&p)
                    || (p.data["inventory"]["handoff_pending"] == false
                        && p.data["login_job_present"] == true
                        && p.data["other_owner"] == false
                        && p.data["stage"] == "review_owner"
                        && crate::launcher::can_manage_stopped());
                if launcher_allowed && cfg!(target_os = "macos") {
                    if confirm("Review the optional mesh launcher?")? {
                        crate::launcher::wizard().map_err(|error| {
                            eprintln!("{error}");
                            blocked()
                        })?;
                    }
                    p = refreshed_review(&home).await?;
                }
                if can_manage_bindings(&p) {
                    if confirm("Review the Mesh agent skill installation?")?
                        && crate::skills::wizard().map_err(|_| blocked())? != 0
                    {
                        return Err(blocked());
                    }
                    p = refreshed_review(&home).await?;
                }
                if p.data["capabilities"]["login_startup"] == true
                    && p.data["inventory"]["handoff_pending"] == false
                    && confirm("Review optional login startup?")?
                {
                    let job = install::prepare(false, None)?;
                    eprintln!("{}", job.human);
                    if job.data["action"] == "install"
                        && confirm("Enable automatic sync at next login?")?
                    {
                        let published = install::prepare(
                            false,
                            Some((
                                "install",
                                job.data["preview_id"].as_str().ok_or_else(blocked)?,
                            )),
                        )?;
                        eprintln!("{}", published.human);
                        return Ok(install::start_now(
                            &home,
                            &cli()?.with_file_name("meshed-daemon"),
                        )
                        .await?
                        .unwrap_or(published));
                    }
                }
                refreshed_review(&home).await
            }
            _ => Err(invalid()),
        }
    }
    .await;
    match result {
        Ok(record) => emit(record, json),
        Err(e) => Ok(e.report(json)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn ssh_setup_reconstructs_both_creation_scopes_without_changing_pins() {
        use crate::args::{Action, Entry, parse_entry};
        use meshed_protocol::{
            CommandV1,
            backup::{BackupCommand, Change},
        };
        for create in [true, false] {
            let grant = json!({"create": create,"generation":2,
                "api":{"app":{"app_id":17,"installation_id":18,"signer_id":"a".repeat(64)}},
                "git":{"ssh":{"key_id":"b".repeat(64),"host_key":"c".repeat(64)}}});
            let profile = json!({"profile_id":"copy","host":"github.com","owner":"team",
                "transport":{"isolated":{"grant":grant}}});
            let mut args = vec![OsString::from("mesh")];
            args.extend(
                ssh_destination(&profile)
                    .unwrap()
                    .into_iter()
                    .map(OsString::from),
            );
            args.extend(["--runtime".into(), "/tmp/fixture".into()]);
            let Ok(Entry::Daemon(parsed)) = parse_entry(&args) else {
                panic!("expected a setup command")
            };
            let Action::Backup(input) = parsed.action else {
                panic!()
            };
            let Some(CommandV1::Backup(BackupCommand::Preview(Change::Profile(output)))) =
                crate::backup::prepare_setup(&input, &mut None)
                    .await
                    .unwrap()
            else {
                panic!()
            };
            assert_eq!(
                serde_json::to_value(output.transport).unwrap()["isolated"]["grant"],
                grant
            );
        }
    }
    #[tokio::test]
    async fn private_gh_setup_uses_the_reviewed_tenant_account_and_generation() {
        use crate::args::{Action, Entry, parse_entry};
        use meshed_protocol::{
            CommandV1,
            backup::{BackupCommand, Change},
        };
        let grant = json!({"create": true, "generation": 3,
            "api": {"private_gh": {"account_id": 9_007_199_254_740_993_u64}}, "git": "github_https"});
        let profile = json!({"profile_id":"copy","host":"fixture.ghe.com","owner":"team",
            "transport":{"isolated":{"grant":grant}}});
        let mut args = vec![OsString::from("mesh")];
        args.extend(
            private_gh_destination(&profile)
                .unwrap()
                .into_iter()
                .map(OsString::from),
        );
        args.extend(["--runtime".into(), "/tmp/fixture".into()]);
        let Ok(Entry::Daemon(parsed)) = parse_entry(&args) else {
            panic!("expected a setup command")
        };
        let Action::Backup(input) = parsed.action else {
            panic!("expected backup setup")
        };
        let Some(CommandV1::Backup(BackupCommand::Preview(Change::Profile(output)))) =
            crate::backup::prepare_setup(&input, &mut None)
                .await
                .unwrap()
        else {
            panic!("expected a destination preview")
        };
        assert_eq!(output.host, "fixture.ghe.com");
        assert_eq!(output.owner, "team");
        assert_eq!(
            serde_json::to_value(output.transport).unwrap()["isolated"]["grant"],
            grant
        );
    }
}

#[test]
fn passive_pending_work_distinguishes_failure_unknown_and_last_receipt() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().canonicalize().unwrap();
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    let reg = json!({"bindings":{"a":{},"b":{},"c":{},"d":{}}});
    for (id, phase) in [("a", "failed"), ("b", "verified"), ("c", "pushing")] {
        let file = state.join(format!("attempt-{id}.json"));
        let row = json!({"target":id,"phase":phase,"tip":"a".repeat(40),"last":{"commit":"a".repeat(40),"target":id}});
        std::fs::write(&file, row.to_string()).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    assert_eq!(
        pending_inventory(&state, Some(&reg)),
        json!({"evidence":"local_journals","pending":2,"last_verified":1,"unknown":1})
    );
    assert_eq!(pending_inventory(&state, None)["evidence"], "unavailable");
}

#[test]
fn uncertain_handoff_journal_blocks_interactive_install_and_passive_actions() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let base = home.join(".local/share/mesh");
    std::fs::create_dir_all(&base).unwrap();
    let path = base.join(meshed_core::ownership::MANAGED_HANDOFF_JOURNAL);
    for (bytes, mode) in [
        (r#"{"prior":{},"pending":null}"#, 0o600),
        (r#"{"prior":null,"pending":null}"#, 0o644),
    ] {
        std::fs::write(&path, bytes).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        let p = preview(&home).unwrap();
        assert_eq!(p.data["stage"], "handoff_blocked");
        assert!(p.data["inventory"]["handoff_pending"].is_null());
        for key in [
            "temporary_session",
            "login_startup",
            "replace_writer",
            "attach",
            "initialize",
            "local_trial",
        ] {
            assert_eq!(p.data["capabilities"][key], false);
        }
        assert!(require_reviewable(&p).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), bytes);
    }
}
