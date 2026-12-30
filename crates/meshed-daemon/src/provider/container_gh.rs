//! Dedicated GitHub CLI sessions. Communicate only with the local Docker
//! daemon through its private Unix socket, never through an inherited context.
//! The reviewed image starts its own Secret Service at /run/mesh/bus.
use super::*;
use std::io::{IsTerminal, Write};
use tokio::{io::AsyncReadExt, net::unix::pipe::Receiver};

// Only absence permits trying a second packaged client. Never consult PATH
// or a user's container context. The socket and inspected session stay fixed.
fn docker_binary<'a>(candidates: &[&'a Path]) -> Result<&'a Path, BackupError> {
    for &path in candidates {
        let meta = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(BackupError::Unavailable),
        };
        if !meta.is_file()
            || meta.mode() & 0o022 != 0
            || meta.mode() & 0o111 == 0
            || (meta.uid() != 0 && meta.uid() != unsafe { libc::geteuid() })
        {
            return Err(BackupError::UnsafePath);
        }
        return Ok(path);
    }
    Err(BackupError::Unavailable)
}

fn docker() -> Result<Command, BackupError> {
    let path = if cfg!(target_os = "macos") {
        docker_binary(&[
            Path::new("/Applications/Docker.app/Contents/Resources/bin/docker"),
            Path::new("/Applications/Kiri.app/Contents/Resources/bin/docker"),
        ])?
    } else {
        docker_binary(&[Path::new("/usr/bin/docker")])?
    };
    let mut cmd = credentials::command(path);
    cmd.args([
        "--host",
        "unix:///var/run/docker.sock",
        "--config",
        "/var/empty/mesh-docker",
    ]);
    Ok(cmd)
}

fn pinned(image: &str) -> bool {
    image
        .split_once("@sha256:")
        .is_some_and(|(name, hash)| credentials::digest(hash) && name.split('/').all(component))
}

fn checked_container(
    info: &Value,
    profile: &str,
    generation: u64,
    id: &str,
) -> Result<(), BackupError> {
    let config = &info["Config"];
    let host = &info["HostConfig"];
    let labels = &config["Labels"];
    let expected = generation.to_string();
    if info["Id"] != id
        || info["State"]["Running"] != true
        || !config["Image"].as_str().is_some_and(pinned)
        || config["User"] != "10001:10001"
        || labels["mesh.profile"] != profile
        || labels["mesh.generation"].as_str() != Some(expected.as_str())
        || host["Privileged"] != false
        || host["CapDrop"]
            .as_array()
            .is_none_or(|caps| !caps.iter().any(|s| s == "ALL" || s == "CAP_ALL"))
        || host["SecurityOpt"].as_array().is_none_or(|opts| {
            !opts
                .iter()
                .any(|s| s == "no-new-privileges" || s == "no-new-privileges=true")
        })
        || !host["CapAdd"].is_null()
        || host["ReadonlyRootfs"] != true
        || host["NetworkMode"] != "bridge"
        || host["PidMode"] != ""
        || host["Tmpfs"]["/run/mesh"]
            != "rw,noexec,nosuid,nodev,size=16m,uid=10001,gid=10001,mode=0700"
        || !host["Binds"].is_null()
        || info["Mounts"]
            .as_array()
            .is_none_or(|mounts| mounts.iter().any(|m| m["Type"] != "tmpfs"))
    {
        return Err(BackupError::IdentityMismatch);
    }
    Ok(())
}

async fn inspect(
    cmd: Command,
    ctx: &OperationContext,
    profile: &str,
    generation: u64,
    id: &str,
) -> Result<(), BackupError> {
    if !credentials::digest(id) {
        return Err(BackupError::Invalid);
    }
    let info = container_info(cmd, ctx, id).await?;
    checked_container(&info, profile, generation, id)
}

async fn container_info(
    mut cmd: Command,
    ctx: &OperationContext,
    target: &str,
) -> Result<Value, BackupError> {
    cmd.args(["container", "inspect", target]);
    let data = credentials::invoke(cmd, None, ctx)
        .await
        .map_err(|_| BackupError::Unavailable)?;
    let [info]: [Value; 1] = serde_json::from_slice(&data).map_err(|_| BackupError::Unverified)?;
    Ok(info)
}

async fn remove_container(
    runtime: &impl Fn() -> Result<Command, BackupError>,
    ctx: &OperationContext,
    id: &str,
) -> Result<(), BackupError> {
    if !credentials::digest(id) {
        return Err(BackupError::Invalid);
    }
    let mut cmd = runtime()?;
    cmd.args(["rm", "--force", id]);
    credentials::invoke(cmd, None, ctx)
        .await
        .map_err(|_| BackupError::Unavailable)?;
    Ok(())
}

fn gh(id: &str) -> Result<Command, BackupError> {
    Ok(gh_command(docker()?, id))
}

fn gh_command(mut cmd: Command, id: &str) -> Command {
    cmd.args([
        "exec",
        "-i",
        id,
        "/usr/bin/env",
        "-i",
        "PATH=/usr/bin:/bin",
        "HOME=/run/mesh",
        "GH_CONFIG_DIR=/run/mesh/gh",
        "GH_NO_UPDATE_NOTIFIER=1",
        "GH_NO_EXTENSION_UPDATE_NOTIFIER=1",
        "DBUS_SESSION_BUS_ADDRESS=unix:path=/run/mesh/bus",
        "GH_PAGER=cat",
        "NO_COLOR=1",
        "/usr/bin/gh",
    ]);
    cmd
}

fn keyring_login(data: &Value) -> Result<&str, BackupError> {
    let hosts = data["hosts"].as_object().ok_or(BackupError::Unverified)?;
    let accounts = data["hosts"]["github.com"]
        .as_array()
        .ok_or(BackupError::SignInRequired)?;
    if hosts.len() != 1 || accounts.len() != 1 {
        return Err(BackupError::IdentityMismatch);
    }
    let a = &accounts[0];
    if a["active"] != true
        || a["host"] != "github.com"
        || a["tokenSource"] != "keyring"
        || a["state"] != "success"
        || a["gitProtocol"] != "https"
    {
        return Err(BackupError::SignInRequired);
    }
    a["login"]
        .as_str()
        .filter(|v| component(v))
        .ok_or(BackupError::Unverified)
}

async fn verify(
    ctx: &OperationContext,
    id: &str,
    runtime: &impl Fn() -> Result<Command, BackupError>,
) -> Result<(String, u64), BackupError> {
    let mut status = gh_command(runtime()?, id);
    status.args([
        "auth",
        "status",
        "--hostname",
        "github.com",
        "--json",
        "hosts",
    ]);
    let out = credentials::invoke(status, None, ctx).await?;
    let data: Value = serde_json::from_slice(&out).map_err(|_| BackupError::Unverified)?;
    let login = keyring_login(&data)?;
    let mut user = gh_command(runtime()?, id);
    user.args(["api", "--hostname", "github.com", "/user"]);
    let out = credentials::invoke(user, None, ctx).await?;
    let user: Value = serde_json::from_slice(&out).map_err(|_| BackupError::Unverified)?;
    if user["login"] != login {
        return Err(BackupError::IdentityMismatch);
    }
    Ok((login.to_owned(), numeric_id(&user)?))
}

async fn session<'a>(
    provider: &Provider,
    p: &Profile,
    g: &'a Grant,
) -> Result<&'a str, BackupError> {
    let Some(GithubAuthority::Container {
        account_id,
        ref session_id,
    }) = g.api
    else {
        return Err(BackupError::Invalid);
    };
    let Account::Github { ref login, .. } = p.account else {
        return Err(BackupError::Invalid);
    };
    let ctx = provider.context();
    inspect(docker()?, &ctx, &p.profile_id.0, g.generation, session_id).await?;
    let (actual, id) = verify(&ctx, session_id, &docker).await?;
    if id != account_id || (!login.is_empty() && login != &actual) {
        return Err(BackupError::IdentityMismatch);
    }
    Ok(session_id)
}

pub(super) async fn request(
    provider: &Provider,
    p: &Profile,
    g: &Grant,
    endpoint: &str,
    input: Option<&[u8]>,
) -> Result<Option<Value>, BackupError> {
    if input.is_some() && !g.create {
        return Err(BackupError::AccessDenied);
    }
    let mut cmd = gh(session(provider, p, g).await?)?;
    cmd.args([
        "api",
        "--hostname",
        "github.com",
        "--method",
        if input.is_some() { "POST" } else { "GET" },
        "--include",
        endpoint,
    ]);
    if input.is_some() {
        cmd.args(["--input", "-"]);
    }
    let out = run_bounded(cmd, TIMEOUT, input, &provider.context())
        .await
        .map_err(|_| BackupError::Unavailable)?;
    Provider::decode_response(&out, input.is_some())
}

pub(super) async fn git_token(
    provider: &Provider,
    p: &Profile,
    g: &Grant,
) -> Result<String, BackupError> {
    let mut cmd = gh(session(provider, p, g).await?)?;
    let Account::Github { ref login, .. } = p.account else {
        return Err(BackupError::Invalid);
    };
    cmd.args(["auth", "token", "--hostname", "github.com", "--user", login]);
    credentials::token_line(credentials::invoke(cmd, None, &provider.context()).await?)
}
/// Explicit interactive setup only. A failed login destroys only its own
/// disposable container, including the tmpfs if gh tried plaintext fallback.
pub async fn login(
    profile: &str,
    generation: &str,
    image: &str,
) -> Result<(String, u64), BackupError> {
    interactive_login(profile, generation, image, None).await
}

/// The wizard supplies a private pipe on stdin. Only gh reads the terminal.
pub async fn guided_login(profile: &str, generation: &str, image: &str) -> Result<(), BackupError> {
    use std::os::fd::AsFd;
    let ack = std::io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .and_then(Receiver::from_owned_fd)
        .map_err(|_| BackupError::Invalid)?;
    interactive_login(profile, generation, image, Some(ack))
        .await
        .map(|_| ())
}

async fn interactive_login(
    profile: &str,
    generation: &str,
    image: &str,
    ack: Option<Receiver>,
) -> Result<(String, u64), BackupError> {
    let generation = generation
        .parse::<u64>()
        .map_err(|_| BackupError::Invalid)?;
    if !component(profile)
        || generation == 0
        || !pinned(image)
        || (ack.is_none() && !std::io::stdin().is_terminal())
        || !std::io::stderr().is_terminal()
    {
        return Err(BackupError::Invalid);
    }
    let tty = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .map_err(|_| BackupError::Unavailable)?;
    login_with(profile, generation, image, docker, tty, ack).await
}

const CLEANUP_WARNING: &str =
    "Could not verify login cleanup. Check the local container runtime before retrying.";

async fn login_with(
    profile: &str,
    generation: u64,
    image: &str,
    runtime: impl Fn() -> Result<Command, BackupError>,
    tty: fs::File,
    ack: Option<Receiver>,
) -> Result<(String, u64), BackupError> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut interrupt = signal(SignalKind::interrupt()).map_err(|_| BackupError::Unavailable)?;
    let mut terminate = signal(SignalKind::terminate()).map_err(|_| BackupError::Unavailable)?;
    let deadline = tokio::time::sleep(Duration::from_secs(600));
    let ctx = OperationContext {
        operation_id: OperationId("container-login".into()),
        cancellation: Default::default(),
    };
    // Finish the bounded create even on interruption. No process runs
    // until we hold the full ID, so a failed create cannot strand a login.
    let name = format!("mesh-login-{}", crate::backup::random_id()?);
    let marker = crate::backup::random_id()?;
    let mut cmd = runtime()?;
    cmd.args([
        "create",
        "--name",
        &name,
        "--label",
        &format!("mesh.login={marker}"),
        "--rm",
        "--pull=never",
        "--read-only",
        "--network",
        "bridge",
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--user",
        "10001:10001",
        "--tmpfs",
        "/run/mesh:rw,noexec,nosuid,nodev,size=16m,uid=10001,gid=10001,mode=0700",
        "--label",
        &format!("mesh.profile={profile}"),
        "--label",
        &format!("mesh.generation={generation}"),
        image,
    ]);
    let created = credentials::invoke(cmd, None, &ctx)
        .await
        .and_then(|bytes| {
            let id = std::str::from_utf8(&bytes)
                .map_err(|_| BackupError::Invalid)?
                .trim();
            if !credentials::digest(id) {
                return Err(BackupError::Invalid);
            }
            Ok(id.to_owned())
        });
    let id = match created {
        Ok(id) => id,
        Err(error) => {
            // Docker may have created the object before the client timed out.
            // Discover it by name, but never remove by a reusable name.
            // Share one command budget across discovery attempts, leaving
            // the CLI's remaining cleanup budget for removal by full ID.
            let discover = async {
                let mut delay = Duration::from_millis(100);
                loop {
                    match container_info(runtime()?, &ctx, &name).await {
                        Err(BackupError::Unavailable) => {
                            tokio::time::sleep(delay).await;
                            delay = (delay * 2).min(Duration::from_secs(2));
                        }
                        result => return result,
                    }
                }
            };
            let cleanup = if let Ok(Ok(info)) = tokio::time::timeout(TIMEOUT, discover).await
                && info["Name"] == format!("/{name}")
                && info["Config"]["Labels"]["mesh.login"] == marker
                && let Some(id) = info["Id"].as_str()
            {
                remove_container(&runtime, &ctx, id).await
            } else {
                Err(BackupError::Unverified)
            };
            if cleanup.is_err() {
                eprintln!("{CLEANUP_WARNING}");
            }
            return Err(error);
        }
    };
    let id = id.as_str();
    let guided = ack.is_some();
    let mut ack = ack;
    let mut interactive = None;
    let start = async {
        let mut start = runtime()?;
        start.args(["start", id]);
        credentials::invoke(start, None, &ctx).await?;
        inspect(runtime()?, &ctx, profile, generation, id).await?;
        let mut cmd = gh_command(runtime()?, id);
        cmd.kill_on_drop(true).args([
            "auth",
            "login",
            "--hostname",
            "github.com",
            "--web",
            "--git-protocol",
            "https",
            "--skip-ssh-key",
        ]);
        if guided {
            cmd.stdin(tty.try_clone().map_err(|_| BackupError::Unavailable)?);
        }
        let child = interactive.insert(
            cmd.stdout(tty)
                .spawn()
                .map_err(|_| BackupError::Unavailable)?,
        );
        if !child
            .wait()
            .await
            .map_err(|_| BackupError::Unavailable)?
            .success()
        {
            return Err(BackupError::SignInRequired);
        }
        let (_, account) = verify(&ctx, id, &runtime).await?;
        Ok((id.to_owned(), account))
    };
    let mut outcome = tokio::select! {
        biased;
        _ = interrupt.recv() => Err(BackupError::Unavailable),
        _ = terminate.recv() => Err(BackupError::Unavailable),
        _ = deadline => Err(BackupError::Unavailable),
        // Until verification sends the reference, neither EOF nor a byte
        // is a valid acknowledgement. Cancel before starting any more work.
        _ = async {
            if let Some(pipe) = &mut ack {
                let _ = pipe.read_u8().await;
            } else {
                std::future::pending::<()>().await;
            }
        } => Err(BackupError::Unavailable),
        result = start => result,
    };
    if let (Ok((session_id, account_id)), Some(mut pipe)) = (&outcome, ack) {
        let reference =
            serde_json::json!({"container":{"session_id":session_id,"account_id":account_id}});
        // A missing acknowledgement (including CLI exit) revokes this login.
        let delivered = writeln!(std::io::stdout(), "{reference}").is_ok()
            && tokio::select! {
                biased;
                _ = interrupt.recv() => false,
                _ = terminate.recv() => false,
                // Allow the maximum CLI request timeout plus connection and output time.
                _ = tokio::time::sleep(Duration::from_secs(86_400 + 60)) => false,
                byte = pipe.read_u8() => matches!(byte, Ok(b'1')),
            };
        if !delivered {
            outcome = Err(BackupError::Unavailable);
        }
    }
    if outcome.is_err() {
        if let Some(mut child) = interactive
            && child.id().is_some()
        {
            let _ = child.kill().await;
        }
        // Also remove containers cancelled before 'start' completed.
        if let Err(error) = remove_container(&runtime, &ctx, id).await {
            eprintln!("{CLEANUP_WARNING}");
            return Err(error);
        }
    }
    outcome
}

#[cfg(test)]
#[path = "../../tests/provider/container_gh.rs"]
mod tests;
