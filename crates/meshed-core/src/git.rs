use crate::OperationId;
use std::{
    ffi::OsString,
    fmt,
    future::Future,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::{Mutex, MutexGuard, OnceLock},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};
use tokio_util::sync::CancellationToken;
pub struct OperationContext {
    pub operation_id: OperationId,
    pub cancellation: CancellationToken,
}
pub struct GitOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}
#[derive(Debug)]
pub struct GitError(pub String);
impl fmt::Display for GitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for GitError {}
pub trait GitRunner: Send + Sync {
    fn run(
        &self,
        repo: &Path,
        args: &[OsString],
        timeout: Duration,
        input: Option<&[u8]>,
        env: &[(OsString, OsString)],
        context: &OperationContext,
    ) -> impl Future<Output = Result<GitOutput, GitError>> + Send;
}
static PROCESS_EXEC: Mutex<()> = Mutex::new(());

/// Serialize fork/exec with descriptor reception on systems where recvmsg
/// cannot mark received descriptors close-on-exec atomically.
pub fn process_exec_lock() -> std::io::Result<MutexGuard<'static, ()>> {
    PROCESS_EXEC
        .lock()
        .map_err(|_| std::io::Error::other("process exec lock poisoned"))
}

struct GroupGuard(Option<i32>);
impl Drop for GroupGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.0.take() {
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
}
static VERIFIED_PRIVATE_GIT: OnceLock<PathBuf> = OnceLock::new();

/// The daemon calls this only after verifying the package seal.
pub fn configure_private_git(path: PathBuf) -> Result<(), GitError> {
    if path.canonicalize().ok().as_ref() != Some(&path) || !path.is_file() {
        return Err(GitError("Invalid private Git executable".into()));
    }
    VERIFIED_PRIVATE_GIT
        .set(path)
        .map_err(|_| GitError("Private Git is already configured".into()))
}

fn private_git() -> Command {
    let path = VERIFIED_PRIVATE_GIT.get().map(PathBuf::as_path);
    Command::new(path.unwrap_or_else(|| Path::new("/usr/bin/git")))
}

pub struct ProcessGitRunner {
    ssh_auth_sock: Option<String>,
    isolated: bool,
}
/// Read-only source queries. No transport, helper or caller-supplied command.
pub enum SourceQuery<'a> {
    Remotes,
    Urls { name: &'a str, push: bool },
}
impl ProcessGitRunner {
    pub fn new(sock: Option<&str>) -> Self {
        Self {
            ssh_auth_sock: sock.map(str::to_owned),
            isolated: false,
        }
    }
    /// Private backup storage has its own identity and no ambient transport.
    /// Only daemon-supplied overrides may enable an approved protocol.
    pub fn isolated() -> Self {
        Self {
            ssh_auth_sock: None,
            isolated: true,
        }
    }

    // Only metadata queries on the source need the user's Git configuration.
    // Keep routing overrides, helpers, tracing and all protocols disabled.
    fn source_command() -> Result<Command, GitError> {
        let mut cmd = private_git();
        Self::private_environment(&mut cmd, Path::new("/"));
        Self::private_options(&mut cmd);
        cmd.env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("GIT_CONFIG_NOSYSTEM")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0");
        for key in ["HOME", "XDG_CONFIG_HOME"] {
            if let Some(value) = std::env::var_os(key).filter(|v| !v.is_empty()) {
                if !Path::new(&value).is_absolute() {
                    return Err(GitError("Invalid source configuration directory".into()));
                }
                cmd.env(key, value);
            } else if key == "HOME" {
                return Err(GitError(
                    "Source configuration directory unavailable".into(),
                ));
            }
        }
        Ok(cmd)
    }

    pub async fn source_config(
        root: &Path,
        query: SourceQuery<'_>,
        timeout: Duration,
        context: &OperationContext,
    ) -> Result<GitOutput, GitError> {
        let mut cmd = Self::source_command()?;
        cmd.current_dir(root);
        if let Some(parent) = root.parent() {
            cmd.env("GIT_CEILING_DIRECTORIES", parent);
        }
        match query {
            SourceQuery::Remotes => {
                cmd.args([
                    "config",
                    "--null",
                    "--includes",
                    "--get-regexp",
                    r"^remote\..*\.(url|pushurl)$",
                ]);
            }
            SourceQuery::Urls { name, push } => {
                cmd.args(["remote", "get-url", "--all"]);
                if push {
                    cmd.arg("--push");
                }
                cmd.args(["--", name]);
            }
        }
        run_bounded(cmd, timeout, None, context).await
    }

    pub fn default_excludes_path() -> Option<PathBuf> {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))?;
        config.is_absolute().then(|| config.join("git/ignore"))
    }

    fn source_setting(
        root: &std::fs::File,
        kind: &str,
        name: &str,
    ) -> std::io::Result<Option<Vec<u8>>> {
        use std::{io, os::fd::AsRawFd};
        let error = || io::Error::other("could not verify source exclusions");
        let mut cmd = Self::source_command().map_err(|_| error())?;
        cmd.args(["config", "--includes", "--null", kind, "--get", name]);
        let dir = root.try_clone()?;
        // SAFETY: the command owns the open directory until exec. fchdir is
        // async-signal-safe and avoids reopening a possibly replaced pathname.
        unsafe {
            cmd.pre_exec(move || {
                if libc::fchdir(dir.as_raw_fd()) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let result = std::thread::Builder::new()
            .spawn(move || {
                let context = OperationContext {
                    operation_id: OperationId("source-excludes".into()),
                    cancellation: Default::default(),
                };
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(run_bounded(cmd, Duration::from_secs(10), None, &context))
                    .map_err(|_| error())
            })?
            .join()
            .map_err(|_| error())??;
        if !result.stderr.is_empty() {
            return Err(error());
        }
        if result.status.code() == Some(1) && result.stdout.is_empty() {
            return Ok(None);
        }
        let value = result.stdout.strip_suffix(&[0]).ok_or_else(error)?;
        if !result.status.success() || value.is_empty() || value.contains(&0) {
            return Err(error());
        }
        Ok(Some(value.to_vec()))
    }

    /// Git defaults to case-sensitive matching when the setting is absent.
    pub fn source_ignore_case(root: &std::fs::File) -> std::io::Result<bool> {
        match Self::source_setting(root, "--bool", "core.ignoreCase")?.as_deref() {
            Some(b"true") => Ok(true),
            Some(b"false") | None => Ok(false),
            _ => Err(std::io::Error::other("invalid source case setting")),
        }
    }

    /// Discover a source's ignore policy without opening the configured file.
    /// The scanner decides whether that path can be read safely.
    pub fn source_excludes(root: &std::fs::File) -> std::io::Result<Option<PathBuf>> {
        use std::{io, os::unix::ffi::OsStringExt};
        let Some(path) = Self::source_setting(root, "--path", "core.excludesFile")? else {
            let error = || io::Error::other("could not verify source exclusions");
            let default = Self::default_excludes_path().ok_or_else(error)?;
            return match default.symlink_metadata() {
                Ok(_) => Ok(Some(default)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e),
            };
        };
        Ok(Some(PathBuf::from(OsString::from_vec(path))))
    }

    /// Feed an already-open private snapshot to Git without buffering it in RAM.
    pub(crate) async fn isolated_file(
        repo: &Path,
        args: &[OsString],
        file: std::fs::File,
        env: &[(OsString, OsString)],
        timeout: Duration,
        context: &OperationContext,
    ) -> Result<GitOutput, GitError> {
        let mut cmd = Self::isolated().command(repo, args, env);
        cmd.stdin(file);
        run_child(cmd, timeout, None, context, "private file", Capture::Normal).await
    }

    /// Only private tree listings may spool stdout. Preserve the normal stderr
    /// budget, cancellation, timeout, and process-group cleanup.
    pub(crate) async fn isolated_tree(
        repo: &Path,
        args: &[OsString],
        file: &mut std::fs::File,
        timeout: Duration,
        context: &OperationContext,
    ) -> Result<GitOutput, GitError> {
        let listing = match args.first().and_then(|arg| arg.to_str()) {
            Some("ls-tree") => "ls-tree",
            Some("diff-tree") if args.iter().any(|arg| arg == "--name-only") => "diff-tree",
            _ => return Err(GitError("Expected tree listing".into())),
        };
        let mut cmd = Self::isolated().command(
            repo,
            args,
            &[("GIT_DIR".into(), repo.as_os_str().to_owned())],
        );
        cmd.stdin(Stdio::null());
        run_child(cmd, timeout, None, context, listing, Capture::Spool(file)).await
    }

    fn command(&self, repo: &Path, args: &[OsString], env: &[(OsString, OsString)]) -> Command {
        let mut cmd = if self.isolated {
            private_git()
        } else {
            Command::new("/usr/bin/git")
        };
        cmd.current_dir(repo);
        if self.isolated {
            Self::private_environment(&mut cmd, repo);
            Self::private_options(&mut cmd);
            cmd.arg("-c")
                .arg(if args.first().is_some_and(|v| v == "check-ignore") {
                    "core.excludesFile=.git/info/mesh-excludes"
                } else {
                    "core.excludesFile=/dev/null"
                });
        } else {
            self.legacy_environment(&mut cmd);
        }
        cmd.env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "Never")
            .env("SSH_ASKPASS_REQUIRE", "never");
        cmd.envs(env.iter().map(|(k, v)| (k, v)));
        if args.first().is_none_or(|v| v != "check-ignore") {
            cmd.arg("--literal-pathspecs");
        }
        cmd.args(args);
        cmd
    }

    fn legacy_environment(&self, cmd: &mut Command) {
        for (k, _) in std::env::vars_os() {
            let s = k.to_string_lossy();
            if matches!(
                s.as_ref(),
                "GIT_DIR"
                    | "GIT_WORK_TREE"
                    | "GIT_INDEX_FILE"
                    | "GIT_COMMON_DIR"
                    | "GIT_OBJECT_DIRECTORY"
                    | "GIT_ALTERNATE_OBJECT_DIRECTORIES"
                    | "GIT_NAMESPACE"
                    | "GIT_CEILING_DIRECTORIES"
                    | "GIT_DISCOVERY_ACROSS_FILESYSTEM"
                    | "GIT_IMPLICIT_WORK_TREE"
                    | "GIT_PREFIX"
                    | "GIT_INTERNAL_SUPER_PREFIX"
                    | "GIT_GRAFT_FILE"
                    | "GIT_SHALLOW_FILE"
                    | "GIT_QUARANTINE_PATH"
                    | "GIT_REPLACE_REF_BASE"
                    | "GIT_NO_REPLACE_OBJECTS"
                    | "GIT_CONFIG"
                    | "GIT_CONFIG_PARAMETERS"
                    | "GIT_CONFIG_COUNT"
            ) || s.starts_with("GIT_CONFIG_KEY_")
                || s.starts_with("GIT_CONFIG_VALUE_")
            {
                cmd.env_remove(k);
            }
        }
        let mut ssh = String::from("/usr/bin/ssh -o BatchMode=yes -o ConnectTimeout=10");
        if let Some(sock) = &self.ssh_auth_sock {
            cmd.env("SSH_AUTH_SOCK", sock);
            let option = format!(
                "IdentityAgent=\"{}\"",
                sock.replace('\\', "\\\\").replace('"', "\\\"")
            );
            ssh.push_str(" -o '");
            ssh.push_str(&option.replace('\'', "'\\''"));
            ssh.push('\'');
        }
        cmd.env("GIT_SSH_COMMAND", ssh);
    }

    fn private_environment(cmd: &mut Command, repo: &Path) {
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .env("HOME", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_TEMPLATE_DIR", "");
        if let Some(tools) = VERIFIED_PRIVATE_GIT.get().and_then(|path| path.parent()) {
            cmd.env("GIT_EXEC_PATH", tools);
        }
        if let Some(parent) = repo.parent() {
            cmd.env("GIT_CEILING_DIRECTORIES", parent);
        }
    }

    // Private storage is initialized by Mesh. Reject added configuration before
    // enabling a protocol, including URL rewrites, includes and extra helpers.
    pub(crate) async fn check_transport_config(
        repo: &Path,
        env: &[(OsString, OsString)],
        timeout: Duration,
        context: &OperationContext,
    ) -> Result<(), GitError> {
        let mut cmd = private_git();
        cmd.current_dir(repo);
        Self::private_environment(&mut cmd, repo);
        cmd.envs(
            env.iter()
                .filter(|(k, _)| k == "GIT_DIR")
                .map(|(k, v)| (k, v)),
        );
        cmd.args(["config", "--no-includes", "--null", "--name-only", "--list"]);
        let output = run_bounded(cmd, timeout, None, context).await?;
        if !output.status.success()
            || !output.stdout.split(|b| *b == 0).all(|key| {
                matches!(
                    key,
                    b"" | b"core.repositoryformatversion"
                        | b"core.filemode"
                        | b"core.bare"
                        | b"core.ignorecase"
                        | b"core.precomposeunicode"
                        | b"core.logallrefupdates"
                        | b"extensions.objectformat"
                        | b"extensions.refstorage"
                )
            })
        {
            return Err(GitError(
                "Unexpected configuration in private Git storage".into(),
            ));
        }
        Ok(())
    }

    fn private_options(cmd: &mut Command) {
        // Do not execute user hooks, run maintenance, or convert file bytes.
        for setting in [
            "user.name=Mesh",
            "user.email=mesh@localhost",
            "core.hooksPath=/dev/null",
            "core.attributesFile=/dev/null",
            "core.autocrlf=false",
            "core.fsmonitor=false",
            "commit.gpgSign=false",
            "gc.auto=0",
            "maintenance.auto=false",
            "http.followRedirects=false",
            "credential.helper=",
        ] {
            cmd.arg("-c").arg(setting);
        }
    }
}
impl GitRunner for ProcessGitRunner {
    async fn run(
        &self,
        repo: &Path,
        args: &[OsString],
        timeout: Duration,
        input: Option<&[u8]>,
        env: &[(OsString, OsString)],
        context: &OperationContext,
    ) -> Result<GitOutput, GitError> {
        if self.isolated && env.iter().any(|(k, _)| k == "GIT_ALLOW_PROTOCOL") {
            Self::check_transport_config(repo, env, timeout, context).await?;
        }
        let mut cmd = self.command(repo, args, env);
        let label = args
            .first()
            .map(|v| v.to_string_lossy())
            .unwrap_or_default();
        cmd.stdin(Stdio::piped());
        let capture =
            if self.isolated && label == "pack-objects" && args.iter().any(|a| a == "--stdout") {
                Capture::Pack
            } else {
                Capture::Normal
            };
        run_child(cmd, timeout, input, context, &label, capture).await
    }
}

/// Run a daemon-owned command with the same cancellation, group cleanup and
/// combined 16 MiB output limit as Git. The caller sets its environment and
/// working directory. Arguments are deliberately absent from errors.
pub async fn run_bounded(
    mut cmd: Command,
    timeout: Duration,
    input: Option<&[u8]>,
    context: &OperationContext,
) -> Result<GitOutput, GitError> {
    cmd.stdin(Stdio::piped());
    run_child(cmd, timeout, input, context, "child", Capture::Normal).await
}

pub const PACK_LIMIT: usize = 128 * 1024 * 1024;
enum Capture<'a> {
    Normal,
    Spool(&'a mut std::fs::File),
    Pack,
}

/// Only the single-use worker may return a binary pack with a framed header.
pub async fn run_pack_worker(
    mut cmd: Command,
    timeout: Duration,
    input: &[u8],
    context: &OperationContext,
) -> Result<GitOutput, GitError> {
    cmd.stdin(Stdio::piped());
    run_child(
        cmd,
        timeout,
        Some(input),
        context,
        "transfer",
        Capture::Pack,
    )
    .await
}

async fn run_child(
    mut cmd: Command,
    timeout: Duration,
    input: Option<&[u8]>,
    context: &OperationContext,
    label: &str,
    mut capture: Capture<'_>,
) -> Result<GitOutput, GitError> {
    if context.cancellation.is_cancelled() {
        return Err(GitError("Git cancelled".into()));
    }
    cmd.kill_on_drop(true);
    cmd.process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = {
        let _guard = process_exec_lock().map_err(|e| GitError(e.to_string()))?;
        cmd.spawn()
            .map_err(|e| GitError(format!("Git spawn: {e}")))?
    };
    let pid = child
        .id()
        .ok_or_else(|| GitError("Git missing pid".into()))? as i32;
    let mut group = GroupGuard(Some(pid));
    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let data = input.unwrap_or_default();
    let io = async {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut ob = vec![0u8; 8192];
        let mut eb = vec![0u8; 8192];
        let mut od = false;
        let mut ed = false;
        let mut sent = 0usize;
        let limit = if matches!(capture, Capture::Pack) {
            PACK_LIMIT + 256 * 1024
        } else {
            16 * 1024 * 1024
        };
        let large = matches!(capture, Capture::Pack);
        let limit_error = || {
            GitError(
                if large {
                    "Pack output exceeded limit"
                } else {
                    "Git output exceeded 16 MiB"
                }
                .into(),
            )
        };
        while !od || !ed || stdin.is_some() {
            if sent == data.len() {
                stdin.take();
                if od && ed {
                    break;
                }
            }
            tokio::select! {
                r = stdout.read(&mut ob), if !od => {
                    let n = r.map_err(|e| GitError(e.to_string()))?;
                    if n == 0 { od = true; }
                    else if let Capture::Spool(file) = &mut capture {
                        std::io::Write::write_all(file, &ob[..n]).map_err(|e| GitError(e.to_string()))?;
                    } else {
                        if n > limit - out.len() - err.len() { return Err(limit_error()); }
                        out.extend_from_slice(&ob[..n]);
                    }
                }
                r = stderr.read(&mut eb), if !ed => {
                    let n = r.map_err(|e| GitError(e.to_string()))?;
                    if n == 0 { ed = true; } else {
                        if n > limit - out.len() - err.len() || large && n + err.len() > 65536 { return Err(limit_error()); }
                        err.extend_from_slice(&eb[..n]);
                    }
                }
                r = async { stdin.as_mut().unwrap().write(&data[sent..]).await }, if stdin.is_some() => {
                    match r {
                        Ok(0) => { stdin.take(); }
                        Ok(n) => sent += n,
                        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => { stdin.take(); }
                        Err(e) => return Err(GitError(format!("Git stdin: {e}"))),
                    }
                }
            }
        }
        Ok((out, err))
    };
    let outcome = tokio::select! {
        result = async {
            let (stdout, stderr) = io.await?;
            let status = child.wait().await.map_err(|e| GitError(e.to_string()))?;
            Ok(GitOutput { status, stdout, stderr })
        } => result,
        _ = tokio::time::sleep(timeout) => {
            Err(GitError(format!("Git {label} timed out after {}s", timeout.as_secs())))
        }
        _ = context.cancellation.cancelled() => Err(GitError("Git cancelled".into())),
    };
    match outcome {
        Ok(output) => {
            group.0 = None;
            Ok(output)
        }
        Err(e) => {
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
            let _ = child.wait().await;
            group.0 = None;
            Err(e)
        }
    }
}

pub async fn run_git(
    runner: &impl GitRunner,
    repo: &Path,
    args: &[OsString],
    timeout: Duration,
    input: Option<&[u8]>,
    env: &[(OsString, OsString)],
    context: &OperationContext,
) -> Result<GitOutput, GitError> {
    runner.run(repo, args, timeout, input, env, context).await
}
