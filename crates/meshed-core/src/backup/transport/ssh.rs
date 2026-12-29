//! Feed verified material to OpenSSH, which closes inherited descriptors.
//! The private FIFOs hold no file contents. Their lifetime is bounded by the
//! Git child, even if SSH exits without opening either one.
use super::*;
use crate::{GitError, GitOutput};
use std::{
    ffi::CString,
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::{OpenOptionsExt, PermissionsExt},
    },
};
use tokio::io::AsyncWriteExt;

pub fn pinned_bytes(path: &Path, digest: &str) -> Result<Vec<u8>, TransportError> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| TransportError::Unavailable)?;
    let meta = file.metadata().map_err(|_| TransportError::Unavailable)?;
    if !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o7077 != 0
        || meta.nlink() != 1
        || meta.len() == 0
        || meta.len() > 64 * 1024
    {
        return Err(TransportError::Invalid);
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(64 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| TransportError::Unavailable)?;
    let actual = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    if bytes.len() as u64 != meta.len() || actual != digest {
        return Err(TransportError::Changed);
    }
    Ok(bytes)
}

fn fifo(path: &Path) -> io::Result<()> {
    let name = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: name is a live NUL-terminated path in our private directory.
    if unsafe { libc::mkfifo(name.as_ptr(), 0o600) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

async fn serve(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let next = path.with_extension("next");
    loop {
        let mut writer = match tokio::net::unix::pipe::OpenOptions::new().open_sender(path) {
            Ok(writer) => writer,
            Err(e) if e.raw_os_error() == Some(libc::ENXIO) => {
                tokio::time::sleep(Duration::from_millis(10)).await;
                continue;
            }
            Err(e) => return Err(e),
        };
        // OpenSSH reads an identity more than once. Give the next reader a
        // new pipe before closing this one, so each reader sees exactly one EOF.
        fifo(&next)?;
        fs::rename(&next, path)?;
        if let Err(e) = writer.write_all(bytes).await
            && e.kind() != io::ErrorKind::BrokenPipe
        {
            return Err(e);
        }
    }
}

fn unavailable(_: impl std::fmt::Debug) -> GitError {
    GitError("Dedicated SSH identity unavailable".into())
}

pub async fn run_transport(
    repo: &Path,
    args: &[OsString],
    timeout: Duration,
    env: &[(OsString, OsString)],
    ctx: &OperationContext,
) -> Result<GitOutput, GitError> {
    let runner = ProcessGitRunner::isolated();
    let Some((_, request)) = env.iter().find(|(k, _)| k == "MESH_SSH_FILES") else {
        return runner.run(repo, args, timeout, None, env, ctx).await;
    };
    let (ssh, dir, signer, hosts): (PathBuf, PathBuf, String, String) =
        serde_json::from_slice(request.as_bytes()).map_err(unavailable)?;
    let key = pinned_bytes(&dir.join("ssh.key"), &signer).map_err(unavailable)?;
    let known = pinned_bytes(&dir.join("known_hosts"), &hosts).map_err(unavailable)?;
    let session = tempfile::Builder::new()
        .prefix("mesh-ssh-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .map_err(unavailable)?;
    let identity = session.path().join("key");
    let known_hosts = session.path().join("hosts");
    fifo(&identity).map_err(unavailable)?;
    fifo(&known_hosts).map_err(unavailable)?;
    let ssh = ssh
        .to_str()
        .ok_or_else(|| unavailable(()))?
        .replace('\'', "'\"'\"'");
    let command = format!(
        "'{ssh}' -F /dev/null -o BatchMode=yes -o ConnectTimeout=10 -o StrictHostKeyChecking=yes -o UpdateHostKeys=no -o PreferredAuthentications=publickey -o IdentityAgent=none -o IdentitiesOnly=yes -o IdentityFile=none -o GlobalKnownHostsFile=/dev/null -o UserKnownHostsFile={} -i {}",
        known_hosts.display(),
        identity.display()
    );
    let mut env = env.to_vec();
    env.retain(|(k, _)| k != "MESH_SSH_FILES" && k != "GIT_SSH_COMMAND");
    env.push(("GIT_SSH_COMMAND".into(), command.into()));
    tokio::select! {
        out = runner.run(repo, args, timeout, None, &env, ctx) => out,
        _ = serve(&identity, &key) => Err(unavailable(())),
        _ = serve(&known_hosts, &known) => Err(unavailable(())),
    }
}
