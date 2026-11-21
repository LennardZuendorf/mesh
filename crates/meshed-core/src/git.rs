use crate::OperationId;
use std::{
    ffi::OsString,
    fmt,
    future::Future,
    path::Path,
    process::{ExitStatus, Stdio},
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
pub struct ProcessGitRunner {
    ssh_auth_sock: Option<String>,
}
impl ProcessGitRunner {
    pub fn new(sock: Option<&str>) -> Self {
        Self {
            ssh_auth_sock: sock.map(str::to_owned),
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
        if context.cancellation.is_cancelled() {
            return Err(GitError("Git cancelled".into()));
        }
        let mut cmd = Command::new("/usr/bin/git");
        cmd.kill_on_drop(true);
        cmd.current_dir(repo)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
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
        cmd.env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "Never")
            .env("SSH_ASKPASS_REQUIRE", "never");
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
        cmd.envs(env.iter().map(|(k, v)| (k, v)));
        if args.first().is_none_or(|v| v != "check-ignore") {
            cmd.arg("--literal-pathspecs");
        }
        cmd.args(args);
        let mut child = cmd
            .spawn()
            .map_err(|e| GitError(format!("Git spawn: {e}")))?;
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
            const LIMIT: usize = 16 * 1024 * 1024;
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
                        if n == 0 { od = true; } else {
                            if n > LIMIT - out.len() - err.len() { return Err(GitError("Git output exceeded 16 MiB".into())); }
                            out.extend_from_slice(&ob[..n]);
                        }
                    }
                    r = stderr.read(&mut eb), if !ed => {
                        let n = r.map_err(|e| GitError(e.to_string()))?;
                        if n == 0 { ed = true; } else {
                            if n > LIMIT - out.len() - err.len() { return Err(GitError("Git output exceeded 16 MiB".into())); }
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
        let outcome = tokio::select! { r=async { let (stdout,stderr)=io.await?; let status=child.wait().await.map_err(|e|GitError(e.to_string()))?; Ok(GitOutput {status,stdout,stderr}) }=>r, _=tokio::time::sleep(timeout)=>Err(GitError(format!("Git {} timed out after {}s", args.first().map(|v|v.to_string_lossy()).unwrap_or_default(), timeout.as_secs()))), _=context.cancellation.cancelled()=>Err(GitError("Git cancelled".into())) };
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
