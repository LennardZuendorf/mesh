//! Dedicated GitHub CLI sessions. Communicate only with the local Docker
//! daemon through its private Unix socket, never through an inherited context.
//! The reviewed image starts its own Secret Service at /run/mesh/bus.
use super::*;
use std::io::IsTerminal;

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
    ctx: &OperationContext,
    profile: &str,
    generation: u64,
    id: &str,
) -> Result<(), BackupError> {
    if !credentials::digest(id) {
        return Err(BackupError::Invalid);
    }
    let mut cmd = docker()?;
    cmd.args(["container", "inspect", id]);
    let data = credentials::invoke(cmd, None, ctx)
        .await
        .map_err(|_| BackupError::Unavailable)?;
    let info: Vec<Value> = serde_json::from_slice(&data).map_err(|_| BackupError::Unverified)?;
    if info.len() != 1 {
        return Err(BackupError::Unverified);
    }
    checked_container(&info[0], profile, generation, id)
}

fn gh(id: &str) -> Result<Command, BackupError> {
    let mut cmd = docker()?;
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
    Ok(cmd)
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

async fn verify(ctx: &OperationContext, id: &str) -> Result<(String, u64), BackupError> {
    let mut status = gh(id)?;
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
    let mut user = gh(id)?;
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
    inspect(&ctx, &p.profile_id.0, g.generation, session_id).await?;
    let (actual, id) = verify(&ctx, session_id).await?;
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
    let generation = generation
        .parse::<u64>()
        .map_err(|_| BackupError::Invalid)?;
    if !component(profile)
        || generation == 0
        || !pinned(image)
        || !std::io::stdin().is_terminal()
        || !std::io::stderr().is_terminal()
    {
        return Err(BackupError::Invalid);
    }
    let ctx = OperationContext {
        operation_id: OperationId("container-login".into()),
        cancellation: Default::default(),
    };
    let mut cmd = docker()?;
    cmd.args([
        "run",
        "--detach",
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
    let bytes = credentials::invoke(cmd, None, &ctx).await?;
    let id = std::str::from_utf8(&bytes)
        .map_err(|_| BackupError::Invalid)?
        .trim();
    if !credentials::digest(id) {
        return Err(BackupError::Invalid);
    }
    let start = async {
        inspect(&ctx, profile, generation, id).await?;
        let mut cmd = gh(id)?;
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
        let tty = fs::OpenOptions::new()
            .write(true)
            .open("/dev/tty")
            .map_err(|_| BackupError::Unavailable)?;
        cmd.stdout(tty);
        if !cmd
            .status()
            .await
            .map_err(|_| BackupError::Unavailable)?
            .success()
        {
            return Err(BackupError::SignInRequired);
        }
        let (_, account) = verify(&ctx, id).await?;
        Ok((id.to_owned(), account))
    };
    let outcome = tokio::select! {
        result=start=>result,
        _=tokio::signal::ctrl_c()=>Err(BackupError::Unavailable),
        _=tokio::time::sleep(Duration::from_secs(600))=>Err(BackupError::Unavailable),
    };
    if outcome.is_err()
        && let Ok(mut stop) = docker()
    {
        stop.args(["stop", "--time", "2", id]);
        let _ = credentials::invoke(stop, None, &ctx).await;
    }
    outcome
}

#[cfg(test)]
#[path = "../../tests/provider/container_gh.rs"]
mod tests;
