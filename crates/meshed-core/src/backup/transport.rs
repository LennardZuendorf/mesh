//! Single-ref Git operations with no implicit refs, merges or remote configuration.
mod guard;
mod ssh;
use crate::{
    GitRunner, OperationContext, OperationId, ProcessGitRunner, legacy::exact_advertised_oid,
    targets::validate_target_fields,
};
pub use guard::ExpectedRef;
pub use ssh::{pinned_bytes, run_transport};
use std::{
    ffi::OsString,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportError {
    HistoryCapacity,
    Unavailable,
    Denied,
    Invalid,
    Changed,
}

/// The network adapter is given object bytes and a reviewed ref, never a
/// path to the device store. A routed operation may not retry on the host.
pub enum Exchange {
    Read,
    Fetch(String),
    Publish {
        old: Option<String>,
        tip: String,
        pack: Vec<u8>,
    },
}
pub struct Received {
    pub tip: Option<String>,
    pub pack: Vec<u8>,
}
pub type ExchangeResult<'a> = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<Received, TransportError>> + Send + 'a>,
>;
pub trait NetworkPort: Send + Sync {
    fn exchange<'a>(&'a self, url: &'a str, reference: &'a str, op: Exchange)
    -> ExchangeResult<'a>;
}

#[derive(Clone)]
pub struct TransportTarget {
    pub network: Option<std::sync::Arc<dyn NetworkPort>>,
    pub url: String,
    pub device_ref: String,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
    pub identity: Option<(u64, u64)>,
}

pub struct Transport {
    path: PathBuf,
    context: OperationContext,
}

pub fn remote_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && !value.starts_with(['.', '-'])
        && !value.ends_with('.')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// Validate the complete authority. Return only the DNS name for host policy.
/// The original authority, including any explicit port, pins the destination.
pub fn remote_hostname(authority: &str) -> Option<&str> {
    let host = if let Some((host, port)) = authority.split_once(':') {
        if port.starts_with('0') || !port.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        port.parse::<u16>().ok()?;
        host
    } else {
        authority
    };
    (host.len() <= 253
        && host.split('.').all(|part| {
            remote_component(part)
                && part.len() <= 63
                && !part.ends_with('-')
                && !part.contains('_')
        }))
    .then_some(host)
}

/// Inspect the literal spelling before any URL normalization. Git receives the
/// original URL, including its SSH path semantics and optional .git suffix.
pub struct RemoteLocation<'a> {
    pub ssh_login: Option<&'a str>,
    pub host: &'a str,
    pub path: &'a str,
}

pub fn parse_remote_location(url: &str) -> Option<RemoteLocation<'_>> {
    if url.len() > 4096 {
        return None;
    }
    let (ssh_login, host, path) = if let Some(rest) = url.strip_prefix("https://") {
        let (host, path) = rest.split_once('/')?;
        (None, host, path)
    } else {
        let (authority, path) = match url.strip_prefix("ssh://") {
            Some(rest) => rest.split_once('/')?,
            None => url.split_once(':')?,
        };
        let (login, host) = authority.split_once('@')?;
        if !remote_component(login) {
            return None;
        }
        (Some(login), host, path)
    };
    let path = path.strip_suffix(".git").unwrap_or(path);
    remote_hostname(host)?;
    // In scp syntax a single initial slash anchors the path at the server
    // root. Keep it in the returned path and in the URL passed to Git.
    let components = if ssh_login.is_some() && !url.starts_with("ssh://") {
        path.strip_prefix('/').unwrap_or(path)
    } else {
        path
    };
    if path.ends_with(".git") || !components.split('/').all(remote_component) {
        return None;
    }
    Some(RemoteLocation {
        ssh_login,
        host,
        path,
    })
}

fn oid(id: &str) -> bool {
    matches!(id.len(), 40 | 64)
        && id.bytes().all(|b| b.is_ascii_hexdigit())
        && id.bytes().any(|b| b != b'0')
}

pub fn parse_device(data: &[u8], device: &str) -> Result<Option<String>, TransportError> {
    if data.is_empty() {
        return Ok(None);
    }
    let sha = exact_advertised_oid(data, device).map_err(|_| TransportError::Invalid)?;
    if !oid(&sha) || data != format!("{sha}\t{device}\n").as_bytes() {
        return Err(TransportError::Invalid);
    }
    Ok(Some(sha))
}

/// Interpret only stable authentication failures. Provider text never leaves this layer.
pub fn failure(stderr: &[u8]) -> TransportError {
    let text = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    if [
        "permission denied",
        "authentication failed",
        "could not read username",
        "could not read password",
        "credential helper quit",
        "repository not found",
        "access denied",
        "host key verification failed",
        "returned error: 403",
        "returned error: 401",
    ]
    .iter()
    .any(|s| text.contains(s))
    {
        TransportError::Denied
    } else {
        TransportError::Unavailable
    }
}

/// Missing storage is retryable. Every new attempt still checks the pinned identity.
pub fn local_directory_error(error: std::io::Error) -> TransportError {
    if error.kind() == std::io::ErrorKind::NotFound
        || matches!(
            error.raw_os_error(),
            Some(
                libc::EIO
                    | libc::ENODEV
                    | libc::ENXIO
                    | libc::ESTALE
                    | libc::ETIMEDOUT
                    | libc::ENOTCONN
            )
        )
    {
        TransportError::Unavailable
    } else {
        TransportError::Changed
    }
}

impl TransportTarget {
    fn check(&self) -> Result<(), TransportError> {
        validate_target_fields("device", &self.url, &self.device_ref)
            .map_err(|_| TransportError::Invalid)?;
        if let Some(identity) = self.identity {
            let path = Path::new(&self.url);
            // Inspect the entries before resolving them so a dangling symlink
            // is a replacement, not a temporarily disconnected disk.
            for dir in [path.parent().ok_or(TransportError::Invalid)?, path] {
                let m = fs::symlink_metadata(dir).map_err(local_directory_error)?;
                if !m.is_dir()
                    || m.uid() != unsafe { libc::geteuid() }
                    || m.mode() & 0o077 != 0
                    || (dir == path && (m.dev(), m.ino()) != identity)
                {
                    return Err(TransportError::Changed);
                }
            }
            if path.canonicalize().map_err(local_directory_error)? != path {
                return Err(TransportError::Changed);
            }
        } else if self.url.starts_with('/') {
            return Err(TransportError::Invalid);
        }
        Ok(())
    }
}

impl Transport {
    pub fn new(path: &Path) -> Self {
        Self {
            path: path.to_owned(),
            context: OperationContext {
                operation_id: OperationId("delivery".into()),
                cancellation: Default::default(),
            },
        }
    }

    async fn run(&self, t: &TransportTarget, tail: &[&str]) -> Result<Vec<u8>, TransportError> {
        t.check()?;
        if t.network.is_some() {
            return Err(TransportError::Denied);
        }
        let mut args = t.args.clone();
        args.extend(tail.iter().map(OsString::from));
        let mut env = t.env.clone();
        env.push(("GIT_NO_LAZY_FETCH".into(), "1".into()));
        let out = run_transport(
            &self.path,
            &args,
            Duration::from_secs(120),
            &env,
            &self.context,
        )
        .await;
        t.check()?;
        let out = out.map_err(|_| TransportError::Unavailable)?;
        if !out.status.success() {
            return Err(failure(&out.stderr));
        }
        Ok(out.stdout)
    }

    pub async fn read_device(&self, t: &TransportTarget) -> Result<Option<String>, TransportError> {
        if let Some(port) = &t.network {
            t.check()?;
            let reply = port.exchange(&t.url, &t.device_ref, Exchange::Read).await?;
            if !reply.pack.is_empty() || reply.tip.as_deref().is_some_and(|s| !oid(s)) {
                return Err(TransportError::Invalid);
            }
            return Ok(reply.tip);
        }
        let out = self
            .run(
                t,
                &[
                    "ls-remote",
                    "--symref",
                    "--refs",
                    "--",
                    &t.url,
                    &t.device_ref,
                ],
            )
            .await?;
        parse_device(&out, &t.device_ref)
    }

    pub async fn push(&self, t: &TransportTarget, commit: &str) -> Result<(), TransportError> {
        if !oid(commit) {
            return Err(TransportError::Invalid);
        }
        self.run(
            t,
            &[
                "push",
                "--porcelain",
                "--no-follow-tags",
                "--recurse-submodules=no",
                "--",
                &t.url,
                &format!("{commit}:{}", t.device_ref),
            ],
        )
        .await?;
        Ok(())
    }

    /// Fetch into an already initialized private quarantine. Never update a ref
    /// or FETCH_HEAD. Recheck the advertisement and the fetched object's type.
    pub async fn fetch(&self, t: &TransportTarget, expected: &str) -> Result<(), TransportError> {
        if !oid(expected) || self.read_device(t).await?.as_deref() != Some(expected) {
            return Err(TransportError::Changed);
        }
        if let Some(port) = &t.network {
            let reply = port
                .exchange(&t.url, &t.device_ref, Exchange::Fetch(expected.into()))
                .await?;
            if reply.tip.as_deref() != Some(expected) || reply.pack.is_empty() {
                return Err(TransportError::Changed);
            }
            self.private_input(&["index-pack", "--strict", "--stdin"], Some(&reply.pack))
                .await?;
        } else {
            self.run(
                t,
                &[
                    "-c",
                    "fetch.fsckObjects=true",
                    "fetch",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--no-recurse-submodules",
                    "--no-auto-maintenance",
                    "--",
                    &t.url,
                    expected,
                ],
            )
            .await?;
        }
        if self.private_git(&["cat-file", "-t", expected]).await? != b"commit\n"
            || self.read_device(t).await?.as_deref() != Some(expected)
        {
            return Err(TransportError::Changed);
        }
        Ok(())
    }
}
