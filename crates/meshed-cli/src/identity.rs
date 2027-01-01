use crate::{
    backup::{restore_numeric_ids, revisions},
    output::{Failure, Record, write_record},
};
use clap::{Args, Subcommand};
use meshed_core::{OperationContext, OperationId, config::read_bounded, git::run_bounded};
use meshed_protocol::{StrictValue, backup::BackupError};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{IsTerminal, stdout},
    os::unix::fs::MetadataExt,
    path::PathBuf,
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
        /// Apply the reviewed login preview
        #[arg(long, requires = "import_fd")]
        confirm: Option<String>,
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
        /// Apply the reviewed preparation preview
        #[arg(long)]
        confirm: Option<String>,
        /// Read the selected private key from an open descriptor in a human terminal
        #[arg(long, requires = "confirm")]
        import_fd: Option<i32>,
    },
    /// Show the pending identity's public key and fingerprint
    Public(Input),
    /// Verify the pending identity's access to the exact branch
    Verify(Input),
}

#[derive(Args, Debug, PartialEq, Eq)]
pub(crate) struct Input {
    /// Canonical path to the configured private Mesh writer state directory
    #[arg(long)]
    state: PathBuf,
    /// JSON setup scope with public identity and destination fields
    #[arg(long)]
    file: PathBuf,
    /// Write one JSON response
    #[arg(long)]
    json: bool,
}

#[derive(Deserialize)]
enum Reply {
    #[serde(rename = "ok")]
    Ok(Value),
    #[serde(rename = "error")]
    Error(BackupError),
}

fn blocked(action: &str, error: BackupError) -> Failure {
    if action == GH_LOGIN {
        let (code, message, next) = match error {
            BackupError::Stale => (
                "preview_stale",
                "The private gh sign-in preview expired or changed.",
                "Run mesh identity gh login to review a fresh preview.",
            ),
            BackupError::AccessDenied | BackupError::Unauthorized => (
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
            BackupError::Conflict => (
                "conflict",
                "A different private gh credential already exists for this generation.",
                "Review private gh sign-in with a higher generation.",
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
            "The SSH preparation preview expired or changed.",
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
    let (action, input, confirm, import_fd) = match command {
        Identity::Ssh(Ssh::Prepare {
            input,
            confirm,
            import_fd,
        }) => ("ssh-prepare", input, confirm, import_fd),
        Identity::Ssh(Ssh::Public(input)) => ("ssh-public", input, None, None),
        Identity::Ssh(Ssh::Verify(input)) => ("ssh-verify", input, None, None),
        Identity::Gh(Gh::Login {
            input,
            confirm,
            import_fd,
        }) => (GH_LOGIN, input, confirm, import_fd),
    };
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| blocked(action, BackupError::Unavailable))
        .and_then(|runtime| runtime.block_on(request(action, &input, confirm, import_fd)));
    match result {
        Ok(mut data) => {
            let human = human(&data);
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

fn human(data: &Value) -> String {
    if let Some(login) = data["login"].as_str() {
        let host = data["host"].as_str().unwrap_or_default();
        let owner = data["owner"].as_str().unwrap_or_default();
        return match data["preview"].as_str() {
            Some(preview) => format!(
                "Review private gh sign-in as {login} at {host} for {owner}\nIssue a dedicated token for Mesh with the intended repository scope. To save it, repeat with --confirm {preview} and --import-fd for the selected protected file."
            ),
            None => format!("Saved private gh credential for {login} at {host} for {owner}"),
        };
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
        return format!(
            "Stage a dedicated SSH key for {url} at {branch}\nHost {host} ({fingerprint})\n{registration}\nTo prepare, repeat with --confirm {preview}"
        );
    }
    let identity = &data["identity"];
    let fingerprint = identity["fingerprint"].as_str().unwrap_or_default();
    if let Some(tip) = data["tip"].as_str() {
        let branch = data["branch"].as_str().unwrap_or_default();
        return format!("Read verified for {branch} at {tip}\nKey {fingerprint}\nWrite unverified");
    }
    let key = identity["public_key"].as_str().unwrap_or_default();
    let url = identity["setup"]["location"]["url"]
        .as_str()
        .unwrap_or_default();
    let files = &identity["setup"]["profile"]["transport"]["isolated"]["grant"]["git"]["ssh"];
    let key_id = files["key_id"].as_str().unwrap_or_default();
    let host_key = files["host_key"].as_str().unwrap_or_default();
    format!(
        "Repository {url}\nPublic key {key}\nPublic key fingerprint {fingerprint}\nKey file SHA-256 (--key-id) {key_id}\nKnown hosts file SHA-256 (--host-key) {host_key}\n{registration}"
    )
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
        file,
        json: false,
    };
    let identity = if resume {
        request("ssh-public", &input, None, None).await?
    } else {
        let preview = request("ssh-prepare", &input, None, None).await?;
        eprintln!("{}", human(&preview));
        if !crate::setup::confirm("Generate this dedicated key?")? {
            return Ok(None);
        }
        let id = preview["preview"].as_str().ok_or_else(Failure::protocol)?;
        request("ssh-prepare", &input, Some(id.into()), None).await?
    };
    eprintln!("{}", human(&identity));
    if !crate::setup::confirm(
        "Registered the displayed public key and ready to verify this exact branch?",
    )? {
        return Ok(None);
    }
    let verified = request("ssh-verify", &input, None, None).await?;
    if verified["identity"] != identity["identity"] || verified["tip"].as_str().is_none() {
        return Err(blocked("ssh-verify", BackupError::Stale));
    }
    eprintln!("{}", human(&verified));
    Ok(Some(verified["identity"]["setup"]["profile"].clone()))
}

async fn request(
    action: &str,
    input: &Input,
    approval: Option<String>,
    import_fd: Option<i32>,
) -> Result<Value, Failure> {
    if import_fd.is_some() && (input.json || !std::io::stderr().is_terminal()) {
        let mut failure = Failure::new(
            6,
            "human_action",
            "A protected credential import requires a human terminal.",
            "Reopen the original preview from a terminal with the selected file descriptor.",
        );
        failure.key = approval;
        return Err(failure);
    }
    use std::os::unix::fs::OpenOptionsExt;
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(&input.file)
        .map_err(|_| blocked(action, BackupError::Invalid))?;
    if !file.metadata().is_ok_and(|info| info.is_file()) {
        return Err(blocked(action, BackupError::Invalid));
    }
    let data = read_bounded(file, 64 * 1024).map_err(|_| blocked(action, BackupError::Invalid))?;
    let mut setup: StrictValue =
        serde_json::from_slice(&data).map_err(|_| blocked(action, BackupError::Invalid))?;
    restore_numeric_ids(&mut setup.0);
    let bytes = serde_json::to_vec(
        &json!({"setup": setup.0, "approval": approval, "import_fd": import_fd}),
    )
    .map_err(|_| blocked(action, BackupError::Invalid))?;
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
