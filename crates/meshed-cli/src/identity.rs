use crate::runtime::{RuntimeError, SESSION_PEER, credential, matches_daemon, session_error};
use crate::{
    backup::{restore_numeric_ids, revisions},
    output::{Failure, Record, write_record},
};
use clap::{Args, Subcommand};
use meshed_client::{DaemonClient, DaemonPeer};
use meshed_core::{OperationContext, OperationId, config::read_bounded, git::run_bounded};
use meshed_protocol::{StrictValue, backup::BackupError};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{IsTerminal, Write, stdout},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::process::Command;

const GH_LOGIN: &str = "private-gh-login";

#[derive(Debug, Subcommand, PartialEq, Eq)]
pub(crate) enum Identity {
    /// Prepare a dedicated GitHub SSH identity
    #[command(subcommand)]
    Ssh(Ssh),
    /// Use a separate Keychain credential with bundled GitHub CLI
    #[command(subcommand)]
    Gh(Gh),
}

#[derive(Debug, Subcommand, PartialEq, Eq)]
pub(crate) enum Gh {
    /// Preview or import an explicitly scoped token issued for Mesh
    Login {
        #[command(flatten)]
        input: Input,
        #[command(flatten)]
        mutation: Mutation,
        /// Open descriptor for the protected token file selected by the user
        #[arg(long, requires = "confirm")]
        import_fd: Option<i32>,
    },
}

#[derive(Debug, Subcommand, PartialEq, Eq)]
pub(crate) enum Ssh {
    /// Preview or stage a dedicated SSH key without enrolling a destination
    Prepare {
        #[command(flatten)]
        input: Input,
        #[command(flatten)]
        mutation: Mutation,
        /// Read the selected private key from an open descriptor in a human terminal
        #[arg(long, requires = "confirm")]
        import_fd: Option<i32>,
    },
    /// Show the pending identity's public key and fingerprint
    Public(Input),
    /// Preview or verify the pending identity's access to the exact branch
    Verify {
        #[command(flatten)]
        input: Input,
        #[command(flatten)]
        mutation: Mutation,
    },
}

#[derive(Args, Debug, PartialEq, Eq)]
pub(crate) struct Input {
    /// Canonical path to the configured private Mesh writer state directory
    #[arg(long)]
    state: PathBuf,
    /// Canonical path to the compatible runtime (defaults to runtime beside --state)
    #[arg(long)]
    runtime: Option<PathBuf>,
    /// JSON setup scope with public identity and destination fields
    #[arg(long)]
    file: PathBuf,
    /// Write one JSON response
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug, Default, PartialEq, Eq)]
pub(crate) struct Mutation {
    /// Apply the exact reviewed preview
    #[arg(long, requires_all = ["key", "revision"])]
    confirm: Option<String>,
    /// Use the same key and inputs when retrying the approved action
    #[arg(long, requires = "confirm")]
    key: Option<String>,
    /// Registry revision shown in the identity preview
    #[arg(long, requires = "confirm")]
    revision: Option<u64>,
    #[arg(skip)]
    setup: Option<Value>,
}

#[derive(Deserialize)]
enum Reply {
    #[serde(rename = "ok")]
    Ok(Value),
    #[serde(rename = "error")]
    Error(BackupError),
}

fn blocked(action: &str, error: BackupError) -> Failure {
    if error == BackupError::Unauthorized {
        return Failure::new(
            6,
            "owner_required",
            "Identity setup needs the authenticated owner of this writer state.",
            "Use the compatible daemon with --runtime or review a temporary session in mesh install.",
        );
    }
    if error == BackupError::Conflict {
        return Failure::new(
            6,
            "conflict",
            "The retry key or identity generation already belongs to different inputs.",
            "Reuse the original inputs to retry or review a new operation and key.",
        );
    }
    if action == GH_LOGIN {
        let (code, message, next) = match error {
            BackupError::Stale => (
                "preview_stale",
                "The private gh sign-in preview expired or changed.",
                "Run mesh identity gh login to review a fresh preview.",
            ),
            BackupError::AccessDenied => (
                "access_denied",
                "The selected GitHub host denied the private gh request.",
                "Review the dedicated credential's access to the intended GitHub account and owner.",
            ),
            BackupError::IdentityMismatch => (
                "identity_mismatch",
                "The authorized GitHub account or owner differs from the reviewed profile.",
                "Check the GitHub host, account ID and owner ID.",
            ),
            BackupError::SignInRequired => (
                "sign_in_required",
                "The private gh credential is unavailable, expired or could not be saved.",
                "Check the dedicated credential and availability of the login Keychain.",
            ),
            BackupError::UnsafePath => (
                "unsafe_path",
                "The private gh helper, writer state or selected credential file is unsafe.",
                "Check the signed Mesh package and the ownership and permissions of the selected files.",
            ),
            BackupError::Invalid => (
                "invalid_input",
                "The private gh sign-in input is invalid.",
                "Review the selected GitHub host, account, owner and credential generation.",
            ),
            BackupError::Unsupported => (
                "unsupported",
                "Private gh sign-in requires the signed macOS Mesh package.",
                "Use the bundled Mesh command and its bundled GitHub CLI.",
            ),
            _ => (
                "unverified",
                "Mesh could not verify private gh sign-in.",
                "Check the signed Mesh package, the private writer state and access to the selected GitHub host.",
            ),
        };
        return Failure::new(6, code, message, next);
    }

    let (code, message, next) = match error {
        BackupError::Stale => (
            "preview_stale",
            "The SSH identity preview expired or changed.",
            "Review a fresh identity preview.",
        ),
        BackupError::Unsupported => (
            "unsupported",
            "SSH identity setup requires the signed macOS Mesh package.",
            "Run this command from the bundled Mesh command.",
        ),
        BackupError::BranchMissing => (
            "branch_missing",
            "The exact branch does not exist.",
            "Review branch initialization separately.",
        ),
        BackupError::AccessDenied => (
            "access_denied",
            "The SSH or API check denied access.",
            "Review the key registration, host pin and App installation.",
        ),
        BackupError::IdentityMismatch => (
            "identity_mismatch",
            "The reviewed identity or repository changed.",
            "Review the original account, repository and key pins.",
        ),
        BackupError::SignInRequired => (
            "sign_in_required",
            "The reviewed identity is unavailable or has expired.",
            "Check the dedicated credential and App installation.",
        ),
        BackupError::UnsafePath => (
            "unsafe_path",
            "The private identity location, helper or selected key is unsafe.",
            "Check ownership, permissions and the package.",
        ),
        BackupError::Invalid => (
            "invalid_input",
            "The SSH setup input is invalid.",
            "Check the branch, host key, fingerprint and reviewed profile.",
        ),
        _ => (
            "unverified",
            "SSH setup could not be verified.",
            "Check the private state and required destination.",
        ),
    };
    Failure::new(6, code, message, next)
}

pub(crate) fn run(command: Identity) -> u8 {
    let (action, input, mutation, import_fd) = match command {
        Identity::Ssh(Ssh::Prepare {
            input,
            mutation,
            import_fd,
        }) => ("ssh-prepare", input, mutation, import_fd),
        Identity::Ssh(Ssh::Public(input)) => ("ssh-public", input, Mutation::default(), None),
        Identity::Ssh(Ssh::Verify { input, mutation }) => ("ssh-verify", input, mutation, None),
        Identity::Gh(Gh::Login {
            input,
            mutation,
            import_fd,
        }) => (GH_LOGIN, input, mutation, import_fd),
    };
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| blocked(action, BackupError::Unavailable))
        .and_then(|runtime| runtime.block_on(request(action, &input, mutation, import_fd)));
    match result {
        Ok(mut data) => {
            let Ok(human) = human(&data) else {
                return Failure::protocol().report(input.json);
            };
            revisions(&mut data);
            write_record(
                &mut stdout().lock(),
                Record {
                    kind: if action == GH_LOGIN {
                        "github_identity"
                    } else {
                        "ssh_identity"
                    },
                    human,
                    data,
                    exit: 0,
                },
                input.json,
            )
            .unwrap_or(1)
        }
        Err(error) => error.report(input.json),
    }
}

// Render only the public pins required for consent. Never format the raw account object.
fn public_pins(profile: &Value) -> Result<(u64, u64, String), Failure> {
    let meshed_protocol::backup::Account::Github {
        user_id,
        owner_id,
        login,
        ..
    } = serde_json::from_value(profile["account"].clone()).map_err(|_| Failure::protocol())?
    else {
        return Err(Failure::protocol());
    };
    if login.is_empty() || login.chars().any(char::is_control) {
        return Err(Failure::protocol());
    }
    Ok((user_id, owner_id, login))
}

// Consent details belong on the operator's terminal, never the diagnostic stream.
// Refuse to ask for approval if the preview could not be displayed.
fn show_guided(data: &Value) -> Result<(), Failure> {
    display_on_terminal(&mut stdout().lock(), data)
}

fn display_on_terminal(
    terminal: &mut (impl Write + IsTerminal),
    data: &Value,
) -> Result<(), Failure> {
    if !terminal.is_terminal() {
        return Err(Failure::input(
            "Identity setup requires an interactive terminal.",
        ));
    }
    write_preview(terminal, data)
}

fn write_preview(terminal: &mut impl Write, data: &Value) -> Result<(), Failure> {
    writeln!(terminal, "{}", human(data)?)
        .and_then(|_| terminal.flush())
        .map_err(|_| Failure::input("Could not display the identity review."))
}

fn human(data: &Value) -> Result<String, Failure> {
    let revision = data["revision"].as_u64().unwrap_or_default();
    if let Some(login) = data["login"].as_str() {
        let host = data["host"].as_str().unwrap_or_default();
        let owner = data["owner"].as_str().unwrap_or_default();
        return Ok(match data["preview"].as_str() {
            Some(preview) => {
                let profile = &data["setup"];
                let (user_id, owner_id, reviewed_login) = public_pins(profile)?;
                if reviewed_login != login {
                    return Err(Failure::protocol());
                }
                let grant = &profile["transport"]["isolated"]["grant"];
                let profile_id = profile["profile_id"].as_str().unwrap_or_default();
                format!(
                    "Review private gh sign-in as {login} at {host} for {owner}\nProfile {profile_id} · GitHub account ID {} · owner ID {}\nCredential generation {} · repository creation {}\nIssue a dedicated token for Mesh with the intended repository scope. To save it, repeat with --confirm {preview}, --revision {revision}, --key and --import-fd for the selected protected file.",
                    user_id, owner_id, grant["generation"], grant["create"],
                )
            }
            None => format!("Saved private gh credential for {login} at {host} for {owner}"),
        });
    }
    let registration = data["registration"].as_str().unwrap_or_default();
    if let Some(preview) = data["preview"].as_str() {
        let host = data["setup"]["profile"]["host"]
            .as_str()
            .unwrap_or_default();
        let url = data["setup"]["location"]["url"]
            .as_str()
            .unwrap_or_default();
        let branch = data["setup"]["branch"].as_str().unwrap_or_default();
        let fingerprint = data["setup"]["host_fingerprint"]
            .as_str()
            .unwrap_or_default();
        let setup = &data["setup"];
        let profile = &setup["profile"];
        let grant = &profile["transport"]["isolated"]["grant"];
        let app = &grant["api"]["app"];
        let (user_id, owner_id, login) = public_pins(profile)?;
        let scope = format!(
            "Repository ID {} · owner {} (ID {})\nGitHub account {} (ID {}) · generation {}\nGitHub App {} · installation {} · repository creation {}\nSSH scope {}",
            setup["repository_id"],
            profile["owner"],
            owner_id,
            login,
            user_id,
            grant["generation"],
            app["app_id"],
            app["installation_id"],
            grant["create"],
            setup["scope"]
        );
        if data["stage"] == "verify_preview" {
            let key = data["identity"]["fingerprint"].as_str().unwrap_or_default();
            return Ok(format!(
                "Verify SSH read access to {url} at {branch}\nHost {host} ({fingerprint})\n{scope}\nKey {key}\nRun the verification preview with --json and save its data.setup as ssh-verify.json. Use --file ssh-verify.json with --confirm and --revision from that same JSON response and a new --key. This review has preview {preview} and revision {revision}."
            ));
        }
        let (action, _) = ssh_preparation(setup);
        return Ok(format!(
            "{action}\nStage a dedicated SSH key for {url} at {branch}\nHost {host} ({fingerprint})\n{scope}\n{registration}\nRepeat with --confirm {preview}, --revision {revision} and --key to prepare."
        ));
    }
    let identity = &data["identity"];
    let fingerprint = identity["fingerprint"].as_str().unwrap_or_default();
    if let Some(tip) = data["tip"].as_str() {
        let branch = data["branch"].as_str().unwrap_or_default();
        return Ok(format!(
            "Read verified for {branch} at {tip}\nKey {fingerprint}\nWrite unverified"
        ));
    }
    let key = identity["public_key"].as_str().unwrap_or_default();
    let url = identity["setup"]["location"]["url"]
        .as_str()
        .unwrap_or_default();
    let files = &identity["setup"]["profile"]["transport"]["isolated"]["grant"]["git"]["ssh"];
    let key_id = files["key_id"].as_str().unwrap_or_default();
    let host_key = files["host_key"].as_str().unwrap_or_default();
    Ok(format!(
        "Repository {url}\nPublic key {key}\nPublic key fingerprint {fingerprint}\nKey file SHA-256 (--key-id) {key_id}\nKnown hosts file SHA-256 (--host-key) {host_key}\n{registration}"
    ))
}

fn protected_file(action: &str, path: &str) -> Result<File, Failure> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = PathBuf::from(path);
    let invalid = || blocked(action, BackupError::UnsafePath);
    if !path.is_absolute() || path.canonicalize().ok().as_ref() != Some(&path) {
        return Err(invalid());
    }
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|_| invalid())?;
    let info = file.metadata().map_err(|_| invalid())?;
    if !info.is_file() || info.uid() != unsafe { libc::geteuid() } || info.mode() & 0o077 != 0 {
        return Err(invalid());
    }
    Ok(file)
}

fn ssh_preparation(setup: &Value) -> (String, bool) {
    match setup["import_fingerprint"].as_str() {
        Some(pin) => (
            format!(
                "Import the dedicated SSH key with fingerprint {pin}? The original copy will remain usable."
            ),
            true,
        ),
        None => ("Generate this dedicated key?".into(), false),
    }
}

/// Keep the same public setup scope for preparation and verification. The
/// operator registers only the displayed public key with the selected host.
pub(crate) async fn guided_ssh(
    state: PathBuf,
    file: PathBuf,
    resume: bool,
) -> Result<Option<Value>, Failure> {
    let input = Input {
        state,
        runtime: None,
        file,
        json: false,
    };
    let identity = if resume {
        request("ssh-public", &input, Mutation::default(), None).await?
    } else {
        let preview = request("ssh-prepare", &input, Mutation::default(), None).await?;
        show_guided(&preview)?;
        let (question, import) = ssh_preparation(&preview["setup"]);
        if !crate::setup::confirm(&question)? {
            return Ok(None);
        }
        let selected = if import {
            Some(protected_file(
                "ssh-prepare",
                &crate::setup::ask("Absolute path to the dedicated private key file?")?,
            )?)
        } else {
            None
        };
        request(
            "ssh-prepare",
            &input,
            guided_approval(&preview)?,
            selected.as_ref().map(AsRawFd::as_raw_fd),
        )
        .await?
    };
    show_guided(&identity)?;
    let preview = request("ssh-verify", &input, Mutation::default(), None).await?;
    if preview["identity"] != identity["identity"] {
        return Err(blocked("ssh-verify", BackupError::Stale));
    }
    show_guided(&preview)?;
    if !crate::setup::confirm(
        "Registered the displayed public key and ready to verify this exact branch?",
    )? {
        return Ok(None);
    }
    let verified = request("ssh-verify", &input, guided_approval(&preview)?, None).await?;
    if verified["identity"] != identity["identity"] || verified["tip"].as_str().is_none() {
        return Err(blocked("ssh-verify", BackupError::Stale));
    }
    show_guided(&verified)?;
    Ok(Some(verified["identity"]["setup"]["profile"].clone()))
}

pub(crate) async fn guided_gh(state: PathBuf, file: PathBuf) -> Result<Option<Value>, Failure> {
    let input = Input {
        state,
        runtime: None,
        file,
        json: false,
    };
    let preview = request(GH_LOGIN, &input, Mutation::default(), None).await?;
    show_guided(&preview)?;
    if !crate::setup::confirm("Verify and save a dedicated credential for this identity?")? {
        return Ok(None);
    }
    let file = protected_file(
        GH_LOGIN,
        &crate::setup::ask("Absolute path to the protected token file?")?,
    )?;
    let result = request(
        GH_LOGIN,
        &input,
        guided_approval(&preview)?,
        Some(file.as_raw_fd()),
    )
    .await?;
    let profile = result.get("profile").ok_or_else(Failure::protocol)?;
    if profile != &preview["setup"] {
        return Err(blocked(GH_LOGIN, BackupError::Stale));
    }
    show_guided(&result)?;
    Ok(Some(profile.clone()))
}

fn guided_approval(preview: &Value) -> Result<Mutation, Failure> {
    let id = preview["preview"].as_str().ok_or_else(Failure::protocol)?;
    let setup = preview
        .get("setup")
        .cloned()
        .ok_or_else(Failure::protocol)?;
    Ok(Mutation {
        confirm: Some(id.into()),
        key: Some(format!("guided-identity-{id}")),
        revision: Some(preview["revision"].as_u64().ok_or_else(Failure::protocol)?),
        setup: Some(setup),
    })
}

async fn request(
    action: &str,
    input: &Input,
    mutation: Mutation,
    import_fd: Option<i32>,
) -> Result<Value, Failure> {
    let Mutation {
        confirm,
        key,
        revision,
        setup,
    } = mutation;
    if action == GH_LOGIN && confirm.is_some() != import_fd.is_some() {
        return Err(blocked(action, BackupError::Invalid));
    }
    if import_fd.is_some() && (input.json || !std::io::stderr().is_terminal()) {
        let mut failure = Failure::new(
            6,
            "human_action",
            "A protected credential import requires a human terminal.",
            "Reopen the original preview from a terminal with the selected file descriptor.",
        );
        failure.key = key;
        return Err(failure);
    }
    use std::os::unix::fs::OpenOptionsExt;
    let mut setup = match setup {
        Some(reviewed) => reviewed,
        None => {
            let file = File::options()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
                .open(&input.file)
                .map_err(|_| blocked(action, BackupError::Invalid))?;
            if !file.metadata().is_ok_and(|info| info.is_file()) {
                return Err(blocked(action, BackupError::Invalid));
            }
            let data =
                read_bounded(file, 64 * 1024).map_err(|_| blocked(action, BackupError::Invalid))?;
            let setup: StrictValue =
                serde_json::from_slice(&data).map_err(|_| blocked(action, BackupError::Invalid))?;
            setup.0
        }
    };
    restore_numeric_ids(&mut setup);
    let helper = std::env::current_exe()
        .map_err(|_| blocked(action, BackupError::Unavailable))?
        .with_file_name("mesh-identity");
    let info = helper
        .symlink_metadata()
        .map_err(|_| blocked(action, BackupError::Unavailable))?;
    if !info.is_file()
        || info.mode() & 0o022 != 0
        || info.mode() & 0o111 == 0
        || (info.uid() != 0 && info.uid() != unsafe { libc::geteuid() })
    {
        return Err(blocked(action, BackupError::UnsafePath));
    }
    let mut cmd = Command::new(helper);
    cmd.env_clear()
        .current_dir("/")
        .arg(action)
        .arg(&input.state);
    if import_fd.is_some_and(|fd| fd < 3 || unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0) {
        return Err(blocked(action, BackupError::UnsafePath));
    }
    let mut session = Value::Null;
    let socket = if action == "ssh-public" {
        None
    } else {
        let runtime = match &input.runtime {
            Some(path) => path.clone(),
            None => input
                .state
                .parent()
                .ok_or_else(|| blocked(action, BackupError::UnsafePath))?
                .join("runtime"),
        };
        let (socket, peer) = identity_session(&runtime)
            .await
            .map_err(|_| blocked(action, BackupError::Unauthorized))?;
        let fd = socket.as_raw_fd();
        session = json!({"fd": fd, "runtime": runtime, "endpoint": peer.endpoint});
        Some(socket)
    };
    let owner_fd = socket.as_ref().map(AsRawFd::as_raw_fd);
    // Only this child inherits the authenticated connection and selected input.
    unsafe {
        cmd.pre_exec(move || {
            for fd in [owner_fd, import_fd].into_iter().flatten() {
                if libc::fcntl(fd, libc::F_SETFD, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let bytes = serde_json::to_vec(
        &json!({"setup": setup, "approval": confirm, "key": key, "revision": revision, "import_fd": import_fd, "session": session}),
    ).map_err(|_| blocked(action, BackupError::Invalid))?;
    let output = run_bounded(
        cmd,
        Duration::from_secs(300),
        Some(&bytes),
        &OperationContext {
            operation_id: OperationId("ssh-identity".into()),
            cancellation: Default::default(),
        },
    )
    .await
    .map_err(|_| blocked(action, BackupError::Unavailable))?;
    if !output.status.success() {
        return Err(blocked(action, BackupError::Unverified));
    }
    match serde_json::from_slice(&output.stdout)
        .map_err(|_| blocked(action, BackupError::Unverified))?
    {
        Reply::Ok(data) => Ok(data),
        Reply::Error(error) => Err(blocked(action, error)),
    }
}

async fn identity_session(
    path: &Path,
) -> Result<(tokio::net::UnixStream, DaemonPeer), RuntimeError> {
    let (secret, endpoint) = credential(path, c"admin.credential")?;
    let socket = path.join("daemon.sock");
    let pin = SESSION_PEER.try_with(|peer| *peer).ok();
    if pin.is_some_and(|peer| peer.endpoint != endpoint) {
        return Err(RuntimeError::OwnerChanged);
    }
    let probe = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio::net::UnixStream::connect(&socket),
    )
    .await
    .map_err(|_| RuntimeError::Unavailable)??;
    let peer = probe.peer_cred()?;
    let pid = peer
        .pid()
        .and_then(|pid| u32::try_from(pid).ok())
        .ok_or(RuntimeError::OwnerChanged)?;
    let expected = std::env::current_exe()?
        .canonicalize()?
        .with_file_name("meshed-daemon");
    let packaged = expected
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .is_some_and(|app| app.extension().is_some_and(|ext| ext == "app"));
    if peer.uid() != unsafe { libc::geteuid() }
        || pin.is_some_and(|pin| pin.pid != pid)
        || !matches_daemon(pid, &expected, packaged)
    {
        return Err(RuntimeError::OwnerChanged);
    }
    drop(probe);
    let (client, peer) = DaemonClient::connect_pinned(&socket, secret, endpoint, Some(pid))
        .await
        .map_err(session_error)?;
    let stream = client
        .authenticated_connection()
        .await
        .map_err(session_error)?;
    Ok((stream, peer))
}

#[test]
fn ssh_preview_discloses_the_separate_app_and_account_without_private_material() {
    let setup = json!({
        "repository_id": 45, "scope":"deploy_key",
        "profile":{"owner":"acme","account":{"github":{"owner_id":89,"login":"test-user","user_id":123}},
            "transport":{"isolated":{"grant":{"generation":81,"create":false,
                "api":{"app":{"app_id":52,"installation_id":96,"signer_id":"not-for-display"}}}}}}
    });
    for stage in ["preview", "verify_preview"] {
        let rendered = human(&json!({"preview":"abc","setup":setup,"stage":stage})).unwrap();
        for expected in [
            "Repository ID 45",
            "acme",
            "89",
            "test-user",
            "123",
            "generation 81",
            "App 52",
            "installation 96",
            "creation false",
            "deploy_key",
        ] {
            assert!(rendered.contains(expected));
        }
        assert!(!rendered.contains("not-for-display"));
    }
}

#[test]
fn guided_ssh_import_requires_an_explicit_pin_and_protected_selection() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    assert!(!ssh_preparation(&json!({})).1);
    let (question, import) = ssh_preparation(&json!({"import_fingerprint":"SHA256:reviewed"}));
    assert!(import && question.contains("SHA256:reviewed") && question.contains("original"));
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().canonicalize().unwrap();
    let path = dir.join("selected");
    std::fs::write(&path, "fixture").unwrap();
    let select = |p: &std::path::Path| protected_file("ssh-prepare", p.to_str().unwrap());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(select(&path).is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(select(&path).is_ok());
    symlink(&path, dir.join("link")).unwrap();
    assert!(select(&dir.join("link")).is_err());
}

#[test]
fn private_gh_preview_discloses_each_reviewed_scope_field() {
    let profile = json!({
        "profile_id": "copy-a",
        "account": {"github": {"user_id": 9_007_199_254_740_993_u64, "owner_id": 87, "login": "test-user"}},
        "transport": {"isolated": {"grant": {"generation": 3, "create": false}}},
    });
    let preview = json!({"preview": "approved-scope", "revision": 9, "host": "fixture.ghe.com",
        "owner": "team", "login": "test-user", "setup": profile});
    let first = human(&preview).unwrap();
    for (field, changed, expected) in [
        ("/setup/profile_id", json!("copy-b"), "Profile copy-b"),
        ("/setup/account/github/user_id", json!(90), "account ID 90"),
        ("/setup/account/github/owner_id", json!(91), "owner ID 91"),
        (
            "/setup/transport/isolated/grant/generation",
            json!(4),
            "generation 4",
        ),
        (
            "/setup/transport/isolated/grant/create",
            json!(true),
            "repository creation true",
        ),
    ] {
        let mut next = preview.clone();
        *next.pointer_mut(field).unwrap() = changed;
        let rendered = human(&next).unwrap();
        assert!(first != rendered);
        assert!(rendered.contains(expected));
    }
    assert!(first.contains("account ID 9007199254740993"));
}

#[test]
fn preview_rejects_non_numeric_pins_and_control_characters_and_omits_context() {
    let mut preview = json!({"preview":"abc","setup":{"profile":{"account":{"github":{
        "user_id": 42,"owner_id": 12,"login":"example","context":"hidden-context"
    }}}}});
    assert!(!human(&preview).unwrap().contains("hidden-context"));
    let fields = "/setup/profile/account/github";
    preview.pointer_mut(fields).unwrap()["user_id"] = json!({"private":"not for display"});
    assert!(human(&preview).is_err());
    preview.pointer_mut(fields).unwrap()["user_id"] = json!(42);
    preview.pointer_mut(fields).unwrap()["login"] = json!("example\nforged");
    assert!(human(&preview).is_err());
    preview["setup"]["profile"]["account"] = json!({"generic":{"name":"private-name"}});
    assert_eq!(human(&preview).unwrap_err().code, "protocol");
}

#[test]
fn private_gh_preview_rejects_a_login_different_from_the_reviewed_profile() {
    let preview = json!({"preview":"abc","login":"other","setup":{
        "account":{"github":{"user_id":42,"owner_id":12,"login":"reviewed"}}
    }});
    assert_eq!(human(&preview).unwrap_err().code, "protocol");
}

#[test]
fn guided_identity_refuses_redirected_output_before_writing() {
    let mut redirected = tempfile::tempfile().unwrap();
    let preview = json!({"login":"fixture", "owner":"example", "host":"github.com"});
    assert_eq!(
        display_on_terminal(&mut redirected, &preview)
            .unwrap_err()
            .code,
        "invalid_input"
    );
    assert_eq!(redirected.metadata().unwrap().len(), 0);
}

#[test]
fn guided_preview_requires_successful_write_and_flush() {
    #[derive(Default)]
    struct Display {
        bytes: Vec<u8>,
        fail_write: bool,
        fail_flush: bool,
        flushed: bool,
    }
    impl Write for Display {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.fail_write {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            self.bytes.write(buf)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.flushed = true;
            if self.fail_flush {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            Ok(())
        }
    }
    let data = json!({"login":"fixture","owner":"example","host":"github.com"});
    let mut display = Display::default();
    write_preview(&mut display, &data).unwrap();
    assert!(display.flushed);
    assert!(display.bytes.ends_with(b"for example\n"));
    display.fail_flush = true;
    assert!(write_preview(&mut display, &data).is_err());
    display.fail_flush = false;
    display.fail_write = true;
    assert!(write_preview(&mut display, &data).is_err());
}
