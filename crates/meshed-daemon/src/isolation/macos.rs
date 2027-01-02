use super::*;
use meshed_core::{
    OperationId,
    backup::transport::{TransportError, failure, parse_device},
    git::{OperationContext, run_pack_worker},
};
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

const OUTER_TOOLS: &str = "Contents/Helpers/MeshTools";
const TRANSFER_APP: &str = "Contents/Helpers/MeshTransfer.app";
const WORKER: &str = "Contents/MacOS/mesh-transfer";

mod package;

fn context() -> OperationContext {
    OperationContext {
        operation_id: OperationId("packaged-transfer".into()),
        cancellation: Default::default(),
    }
}

fn inside(path: PathBuf) -> Result<PathBuf, Error> {
    if path.canonicalize().map_err(|_| Error::Invalid)? != path || !path.is_file() {
        return Err(Error::Invalid);
    }
    Ok(path)
}

fn package() -> Result<PathBuf, Error> {
    let path = std::env::current_exe().map_err(|_| Error::MissingPackage)?;
    let dir = path.parent().ok_or(Error::MissingPackage)?;
    let Some(app) = dir.parent().and_then(Path::parent) else {
        return Err(Error::MissingPackage);
    };
    if dir.file_name().and_then(|v| v.to_str()) != Some("MacOS")
        || dir
            .parent()
            .and_then(Path::file_name)
            .and_then(|v| v.to_str())
            != Some("Contents")
        || app.extension().and_then(|v| v.to_str()) != Some("app")
    {
        return Err(Error::MissingPackage);
    }
    package::verify(app)?;
    Ok(app.to_path_buf())
}

pub fn bundled_grant() -> Result<PathBuf, Error> {
    inside(package()?.join("Contents/Helpers/MeshGrant.app/Contents/MacOS/mesh-grant"))
}

pub fn bundled_tool(name: &str) -> Result<PathBuf, Error> {
    if !package::TOOLS.contains(&name) {
        return Err(Error::Invalid);
    }
    inside(package()?.join(OUTER_TOOLS).join(name))
}

pub(crate) fn api_worker() -> Result<PathBuf, Error> {
    inside(package()?.join(TRANSFER_APP).join(WORKER))
}

async fn github_app_api(parent: Parent, program: &Path, data: &[u8]) -> Result<(), Error> {
    let request = serde_json::from_slice::<AppApiJob>(data)
        .map_err(|_| Error::Invalid)?
        .github_app_api;
    if !request.allowed(parent) {
        return Err(Error::Denied);
    }
    let tool = inside(
        program
            .ancestors()
            .nth(2)
            .ok_or(Error::Invalid)?
            .join("Helpers/MeshTools/curl"),
    )?;
    let work = scratch()?;
    let response = app_http(&tool, work.path(), &request).await?;
    serde_json::to_writer(std::io::stdout().lock(), &response).map_err(|_| Error::Unavailable)
}

async fn app_http(
    tool: &Path,
    work: &Path,
    request: &AppApiRequest,
) -> Result<Result<Option<serde_json::Value>, meshed_protocol::backup::BackupError>, Error> {
    let mut cmd = super::app_http_command(tool);
    cmd.current_dir(work);
    if let Some(body) = &request.body {
        private_file(&work.join("body.json"), body.as_bytes())?;
        cmd.args(["--data-binary", "@body.json"]);
    }
    cmd.arg(format!("https://api.{}{}", request.host, request.endpoint));
    let auth = format!("Authorization: Bearer {}\n", request.token);
    let output = meshed_core::git::run_bounded(
        cmd,
        Duration::from_secs(25),
        Some(auth.as_bytes()),
        &context(),
    )
    .await
    .map_err(|_| Error::Unavailable)?;
    Ok(crate::provider::Provider::decode_response(
        &output,
        request.body.is_some(),
    ))
}

async fn github_api(parent: Parent, program: &Path, data: &[u8]) -> Result<(), Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        github_api: ApiRequest,
    }
    let request = serde_json::from_slice::<Request>(data)
        .map_err(|_| Error::Invalid)?
        .github_api;
    if !request.allowed(parent) {
        return Err(Error::Denied);
    }
    let tool = inside(
        program
            .ancestors()
            .nth(2)
            .ok_or(Error::Invalid)?
            .join("Helpers/MeshTools/gh"),
    )?;
    let work = scratch()?;
    let mut cmd = crate::provider::private_gh::command(&tool, work.path(), &request.token);
    let post = request.body.is_some();
    cmd.args([
        "api",
        "--hostname",
        &request.host,
        "--method",
        if post { "POST" } else { "GET" },
        "--include",
        &request.endpoint,
    ]);
    if post {
        cmd.args(["--input", "-"]);
    }
    let output = meshed_core::git::run_bounded(
        cmd,
        Duration::from_secs(25),
        request.body.as_deref().map(str::as_bytes),
        &context(),
    )
    .await
    .map_err(|_| Error::Unavailable)?;
    let response = crate::provider::Provider::decode_response(&output, post);
    serde_json::to_writer(std::io::stdout().lock(), &response).map_err(|_| Error::Unavailable)
}

pub async fn run(job: Job) -> Result<Reply, Error> {
    job.validate()?;
    let app = package()?;
    let program = inside(app.join(TRANSFER_APP).join(WORKER))?;
    let mut cmd = Command::new(program);
    cmd.env_clear().current_dir("/");
    let mut data = serde_json::to_vec(&job).map_err(|_| Error::Invalid)?;
    data.push(b'\n');
    if let Operation::Push { pack, .. } = &job.operation {
        data.extend_from_slice(pack);
    }
    if data.len() as u64 > MAX_MESSAGE {
        return Err(Error::Invalid);
    }
    let result = run_pack_worker(cmd, Duration::from_secs(120), &data, &context())
        .await
        .map_err(|_| Error::Unavailable)?;
    if !result.status.success() || result.stdout.len() as u64 > MAX_MESSAGE {
        return Err(Error::Unavailable);
    }
    let (header, bytes) = frame(&result.stdout)?;
    let reply: Result<Reply, Error> = serde_json::from_slice(header).map_err(|_| Error::Invalid)?;
    let mut reply = reply?;
    reply.pack = bytes.to_vec();
    job.check_reply(&reply)?;
    Ok(reply)
}

unsafe extern "C" {
    fn proc_pidpath(pid: libc::pid_t, buffer: *mut libc::c_void, size: u32) -> libc::c_int;
    fn csops(
        pid: libc::pid_t,
        operation: libc::c_uint,
        address: *mut libc::c_void,
        size: usize,
    ) -> libc::c_int;
}

fn authenticate_parent(program: &Path) -> Result<Parent, Error> {
    let app = program.ancestors().nth(6).ok_or(Error::Denied)?;
    if program != app.join(TRANSFER_APP).join(WORKER) {
        return Err(Error::Denied);
    }
    let parent = unsafe { libc::getppid() };
    let mut path = vec![0u8; 4096];
    // proc_pidpath reports the executable of the live parent, independently
    // of argv, environment or a path sent over the job pipe.
    let length = unsafe { proc_pidpath(parent, path.as_mut_ptr().cast(), path.len() as u32) };
    if length <= 0 || parent != unsafe { libc::getppid() } {
        return Err(Error::Denied);
    }
    let path = path.split(|byte| *byte == 0).next().ok_or(Error::Denied)?;
    let executables = app.join("Contents/MacOS");
    let (role, resource) = if path == executables.join("meshed-daemon").as_os_str().as_bytes() {
        (Parent::Daemon, "daemon-cdhash")
    } else if path == executables.join("mesh-identity").as_os_str().as_bytes() {
        (Parent::Identity, "identity-cdhash")
    } else {
        return Err(Error::Denied);
    };
    // CS_OPS_CDHASH resolves the code loaded by the kernel for this live PID.
    // The deployable worker seals the expected hash of its signed sibling.
    const CS_OPS_CDHASH: libc::c_uint = 5;
    let mut hash = [0u8; 20];
    if unsafe { csops(parent, CS_OPS_CDHASH, hash.as_mut_ptr().cast(), hash.len()) } != 0
        || parent != unsafe { libc::getppid() }
    {
        return Err(Error::Denied);
    }
    let contents = program.ancestors().nth(2).ok_or(Error::Denied)?;
    let pin = std::fs::read_to_string(contents.join("Resources").join(resource))
        .map_err(|_| Error::Denied)?;
    let actual = hash
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    if pin.strip_suffix('\n') != Some(&actual) {
        return Err(Error::Denied);
    }
    Ok(role)
}

// A bounded JSON header and raw pack avoid base64 expansion of large objects.
fn frame(data: &[u8]) -> Result<(&[u8], &[u8]), Error> {
    let n = data
        .iter()
        .take(MAX_HEADER)
        .position(|b| *b == b'\n')
        .ok_or(Error::Invalid)?;
    let pack = &data[n + 1..];
    if pack.len() > MAX_PACK {
        return Err(Error::Invalid);
    }
    Ok((&data[..n], pack))
}

pub async fn worker() -> Result<(), Error> {
    let program = std::env::current_exe().map_err(|_| Error::Unavailable)?;
    let parent = authenticate_parent(&program)?;
    let limit = match parent {
        Parent::Daemon => MAX_MESSAGE,
        Parent::Identity => MAX_HEADER as u64,
    };
    let mut data = Vec::new();
    std::io::stdin()
        .take(limit + 1)
        .read_to_end(&mut data)
        .map_err(|_| Error::Invalid)?;
    if data.len() as u64 > limit {
        return Err(Error::Invalid);
    }
    if data.len() <= MAX_HEADER && data.starts_with(b"{\"github_app_api\":") {
        return github_app_api(parent, &program, &data).await;
    }
    if data.len() <= MAX_HEADER && data.starts_with(b"{\"github_api\":") {
        return github_api(parent, &program, &data).await;
    }
    let (header, pack) = frame(&data)?;
    let mut job: Job = serde_json::from_slice(header).map_err(|_| Error::Invalid)?;
    match &mut job.operation {
        Operation::Push { pack: incoming, .. } => *incoming = pack.to_vec(),
        _ if !pack.is_empty() => return Err(Error::Invalid),
        _ => (),
    }
    drop(data);
    job.validate()?;
    parent.authorize(&job)?;
    let result = match tokio::time::timeout(Duration::from_secs(110), execute(&job, &program)).await
    {
        Ok(result) => result,
        Err(_) => {
            // The daemon launches each job as the group leader. This also
            // terminates its children if the daemon itself has disappeared.
            if unsafe { libc::getpgrp() == libc::getpid() } {
                unsafe { libc::kill(0, libc::SIGKILL) };
            }
            Err(Error::Unavailable)
        }
    };
    let mut out = std::io::stdout().lock();
    serde_json::to_writer(&mut out, &result).map_err(|_| Error::Unavailable)?;
    out.write_all(b"\n").map_err(|_| Error::Unavailable)?;
    if let Ok(reply) = result {
        out.write_all(&reply.pack).map_err(|_| Error::Unavailable)?;
    }
    Ok(())
}

fn private_file(path: &Path, data: &[u8]) -> Result<(), Error> {
    use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt};
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| file.write_all(data))
        .map_err(|_| Error::Unavailable)
}

fn check_push_hook(tools: &Path) -> Result<(), Error> {
    let path = inside(tools.join("pre-push"))?;
    let executable =
        std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| Error::Invalid)?;
    if unsafe { libc::access(executable.as_ptr(), libc::X_OK) } != 0 {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn shell_quote(path: &Path) -> Result<String, Error> {
    let path = path.to_str().ok_or(Error::Invalid)?;
    Ok(format!("'{}'", path.replace('\'', "'\\''")))
}

fn scratch() -> Result<tempfile::TempDir, Error> {
    // App Sandbox maps this operating-system location to the app container.
    // Never use a location supplied by the daemon or its environment.
    let mut bytes = vec![0u8; 4096];
    const DARWIN_USER_TEMP_DIR: libc::c_int = 65_537;
    let size =
        unsafe { libc::confstr(DARWIN_USER_TEMP_DIR, bytes.as_mut_ptr().cast(), bytes.len()) };
    if size == 0 || size > bytes.len() {
        return Err(Error::Unavailable);
    }
    let path = Path::new(std::ffi::OsStr::from_bytes(&bytes[..size - 1]));
    tempfile::Builder::new()
        .prefix("mesh-transfer-")
        .tempdir_in(path)
        .map_err(|_| Error::Unavailable)
}

struct Git<'a> {
    tools: PathBuf,
    work: &'a Path,
    binding: &'a Binding,
    credential: &'a Credential,
    ssh_command: Option<String>,
}

impl<'a> Git<'a> {
    fn new(tools: PathBuf, work: &'a Path, job: &'a Job) -> Result<Self, Error> {
        let ssh_command = match &job.credential {
            Credential::Ssh { key, known_hosts } => {
                let key_path = work.join("identity");
                let hosts_path = work.join("known_hosts");
                private_file(&key_path, key)?;
                private_file(&hosts_path, known_hosts)?;
                Some(format!(
                    "{} -F /dev/null -o BatchMode=yes -o IdentitiesOnly=yes -o IdentityAgent=none -o AddKeysToAgent=no -o StrictHostKeyChecking=yes -o UpdateHostKeys=no -o GlobalKnownHostsFile=/dev/null -o UserKnownHostsFile={} -i {}",
                    shell_quote(&tools.join("ssh"))?,
                    shell_quote(&hosts_path)?,
                    shell_quote(&key_path)?,
                ))
            }
            _ => None,
        };
        Ok(Self {
            tools,
            work,
            binding: &job.binding,
            credential: &job.credential,
            ssh_command,
        })
    }

    async fn call(
        &self,
        args: &[&str],
        input: &[u8],
        push_guard: Option<(&str, &str)>,
    ) -> Result<Vec<u8>, Error> {
        self.command(args, input, push_guard, PackOutput::Command)
            .await
    }

    async fn history_pack(&self, dir: &str, tip: &str, send: bool) -> Result<Vec<u8>, Error> {
        // Use the same packing options before publication and after fetching.
        // Reusing a quarantine's existing deltas can depend on its prior tips.
        self.command(
            &[
                dir,
                "pack-objects",
                "--stdout",
                "--revs",
                "--no-reuse-object",
                "--no-reuse-delta",
                "--threads=1",
            ],
            format!("{tip}\n").as_bytes(),
            None,
            if send {
                PackOutput::Return
            } else {
                PackOutput::Check
            },
        )
        .await
    }

    async fn command(
        &self,
        args: &[&str],
        input: &[u8],
        push_guard: Option<(&str, &str)>,
        output_mode: PackOutput,
    ) -> Result<Vec<u8>, Error> {
        let mut cmd = Command::new(self.tools.join("git"));
        cmd.current_dir(self.work)
            .env_clear()
            .env("HOME", self.work)
            .env("TMPDIR", self.work)
            .env("XDG_CONFIG_HOME", self.work)
            .env("PATH", &self.tools)
            .env("GIT_EXEC_PATH", &self.tools)
            .env(
                "GIT_CEILING_DIRECTORIES",
                self.work.parent().ok_or(Error::Invalid)?,
            )
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_TEMPLATE_DIR", "")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("LC_ALL", "C");
        let push_receipt = push_guard.map(|_| self.work.join("push-accepted"));
        let hooks = if let (Some((old, new)), Some(receipt)) = (push_guard, &push_receipt) {
            // Git can skip a hook without failing the push when it cannot execute it.
            check_push_hook(&self.tools)?;
            cmd.env("MESH_OLD_TIP", old)
                .env("MESH_NEW_TIP", new)
                .env("MESH_TARGET_REF", &self.binding.target_ref)
                .env("MESH_PUSH_ACCEPTED", receipt);
            self.tools.as_path()
        } else {
            Path::new("/dev/null")
        };
        let mut mode = std::ffi::OsString::from("core.hooksPath=");
        mode.push(hooks);
        cmd.arg("-c").arg(mode);
        for setting in [
            "http.followRedirects=false",
            "http.sslVerify=true",
            "credential.helper=",
            "core.fsmonitor=false",
            "gc.auto=0",
            "maintenance.auto=false",
            "fetch.unpackLimit=1",
            "fetch.fsckObjects=true",
            "transfer.fsckObjects=true",
        ] {
            cmd.arg("-c").arg(setting);
        }
        if let Some(ssh) = &self.ssh_command {
            cmd.env("GIT_ALLOW_PROTOCOL", "ssh")
                .env("GIT_SSH_VARIANT", "ssh")
                .env("GIT_SSH_COMMAND", ssh);
        } else {
            cmd.env("GIT_ALLOW_PROTOCOL", "https");
        }
        if let Credential::Https { authorization } = self.credential {
            cmd.env(
                "MESH_AUTH_HEADER",
                format!("Authorization: {authorization}"),
            )
            .arg("--config-env=http.extraHeader=MESH_AUTH_HEADER");
        }
        cmd.args(args);
        // Keep this process in the worker's group so the daemon can kill
        // Git and descendants together on timeout, cancellation or bad output.
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        unsafe {
            cmd.pre_exec(|| {
                let limit = libc::rlimit {
                    rlim_cur: MAX_PACK as libc::rlim_t,
                    rlim_max: MAX_PACK as libc::rlim_t,
                };
                if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = cmd.spawn().map_err(|_| Error::Unavailable)?;
        let mut stdin = child.stdin.take().ok_or(Error::Unavailable)?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or(Error::Unavailable)?
            .take(MAX_PACK as u64 + 1);
        let mut stderr = child.stderr.take().ok_or(Error::Unavailable)?.take(65_537);
        let mut diagnostic = Vec::new();
        let (_, output, _) = tokio::try_join!(
            async move {
                match stdin.write_all(input).await {
                    Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
                    result => result.map_err(|_| Error::Unavailable),
                }
            },
            async {
                match output_mode {
                    PackOutput::Command => {
                        let mut output = Vec::new();
                        stdout
                            .read_to_end(&mut output)
                            .await
                            .map_err(|_| Error::Unavailable)?;
                        if output.len() > MAX_PACK {
                            return Err(Error::Invalid);
                        }
                        Ok(output)
                    }
                    PackOutput::Return | PackOutput::Check => {
                        read_pack(
                            &mut stdout,
                            MAX_PACK,
                            matches!(output_mode, PackOutput::Return),
                        )
                        .await
                    }
                }
            },
            async {
                stderr
                    .read_to_end(&mut diagnostic)
                    .await
                    .map_err(|_| Error::Unavailable)?;
                if diagnostic.len() > 65_536 {
                    return Err(Error::Invalid);
                }
                Ok(())
            }
        )?;
        let status = child.wait().await.map_err(|_| Error::Unavailable)?;
        if status.success() {
            if push_receipt.is_some_and(|path| !path.is_file()) {
                return Err(Error::Changed);
            }
            Ok(output)
        } else if diagnostic
            .windows(b"File too large".len())
            .any(|s| s == b"File too large")
        {
            Err(Error::HistoryCapacity)
        } else {
            Err(transport_error(failure(&diagnostic)))
        }
    }

    async fn tip(&self) -> Result<Option<String>, Error> {
        let output = self
            .call(
                &[
                    "ls-remote",
                    "--symref",
                    "--refs",
                    "--",
                    &self.binding.url,
                    &self.binding.target_ref,
                ],
                &[],
                None,
            )
            .await?;
        parse_device(&output, &self.binding.target_ref).map_err(transport_error)
    }

    async fn ensure_commit(&self, git_dir: &str, tip: &str) -> Result<(), Error> {
        if self
            .call(&[git_dir, "cat-file", "-t", tip], &[], None)
            .await?
            != b"commit\n"
        {
            return Err(Error::Invalid);
        }
        self.call(
            &[git_dir, "fsck", "--strict", "--no-reflogs", tip],
            &[],
            None,
        )
        .await?;
        Ok(())
    }
}

enum PackOutput {
    Command,
    Return,
    Check,
}

async fn read_pack(
    input: &mut (impl tokio::io::AsyncRead + Unpin),
    limit: usize,
    collect: bool,
) -> Result<Vec<u8>, Error> {
    let mut header = [0; 12];
    input
        .read_exact(&mut header)
        .await
        .map_err(|_| Error::Invalid)?;
    validate_pack_header(&header)?;
    let mut output = if collect { header.to_vec() } else { Vec::new() };
    let mut bytes = header.len();
    let mut buffer = vec![0; 8192];
    loop {
        let read = input
            .read(&mut buffer)
            .await
            .map_err(|_| Error::Unavailable)?;
        if read == 0 {
            break;
        }
        bytes += read;
        if bytes > limit {
            return Err(Error::HistoryCapacity);
        }
        if collect {
            output.extend_from_slice(&buffer[..read]);
        }
    }
    if bytes < 32 {
        return Err(Error::Invalid);
    }
    Ok(output)
}

fn transport_error(error: TransportError) -> Error {
    match error {
        TransportError::HistoryCapacity => Error::HistoryCapacity,
        TransportError::Changed => Error::Changed,
        TransportError::Denied => Error::Denied,
        TransportError::Invalid => Error::Invalid,
        TransportError::Unavailable => Error::Unavailable,
    }
}

async fn execute(job: &Job, program: &Path) -> Result<Reply, Error> {
    let contents = program.ancestors().nth(2).ok_or(Error::Invalid)?;
    let tools = contents.join("Helpers/MeshTools");
    let scratch = scratch()?;
    let git = Git::new(tools, scratch.path(), job)?;
    if matches!(job.operation, Operation::CheckEmpty) {
        let listing = git
            .call(&["ls-remote", "--", &job.binding.url], &[], None)
            .await?;
        if !listing.is_empty() {
            return Err(Error::Changed);
        }
        return Ok(Reply {
            binding: job.binding.clone(),
            tip: None,
            pack: Vec::new(),
        });
    }
    let mut reply = Reply {
        binding: job.binding.clone(),
        tip: git.tip().await?,
        pack: Vec::new(),
    };
    let tip = match &job.operation {
        Operation::Probe => return Ok(reply),
        Operation::Fetch { expected_tip } if reply.tip.as_ref() == Some(expected_tip) => {
            expected_tip
        }
        Operation::Push {
            previous_tip, tip, ..
        } if &reply.tip == previous_tip => tip,
        _ => return Err(Error::Changed),
    };
    let format = if tip.len() == 40 {
        "--object-format=sha1"
    } else {
        "--object-format=sha256"
    };
    git.call(&["init", "--bare", format, "transfer.git"], &[], None)
        .await?;
    let dir = "--git-dir=transfer.git";
    match &job.operation {
        Operation::Fetch { .. } => {
            git.call(
                &[
                    dir,
                    "fetch",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--no-recurse-submodules",
                    "--no-auto-maintenance",
                    "--",
                    &job.binding.url,
                    tip,
                ],
                &[],
                None,
            )
            .await?;
            git.ensure_commit(dir, tip).await?;
            reply.pack = git.history_pack(dir, tip, true).await?;
        }
        Operation::Push {
            previous_tip, pack, ..
        } => {
            // An incremental pack can reference only the reviewed predecessor.
            // Fetch it into this fresh store before checking connectivity.
            if let Some(old) = previous_tip {
                git.call(
                    &[
                        dir,
                        "fetch",
                        "--no-tags",
                        "--no-write-fetch-head",
                        "--no-recurse-submodules",
                        "--no-auto-maintenance",
                        "--",
                        &job.binding.url,
                        old,
                    ],
                    &[],
                    None,
                )
                .await?;
                git.ensure_commit(dir, old).await?;
            }
            git.call(&[dir, "index-pack", "--stdin", "--strict"], pack, None)
                .await?;
            git.ensure_commit(dir, tip).await?;
            if previous_tip.as_ref() != Some(tip) {
                // Refuse to publish a history this worker would be unable to
                // fetch, even when the incremental publication pack fits.
                git.history_pack(dir, tip, false).await?;
                let absent = "0".repeat(tip.len());
                git.call(
                    &[
                        dir,
                        "push",
                        "--porcelain",
                        "--no-follow-tags",
                        "--recurse-submodules=no",
                        "--",
                        &job.binding.url,
                        &format!("{tip}:{}", job.binding.target_ref),
                    ],
                    &[],
                    Some((previous_tip.as_deref().unwrap_or(&absent), tip)),
                )
                .await?;
            }
        }
        Operation::Probe | Operation::CheckEmpty => unreachable!(),
    }
    reply.tip = git.tip().await?;
    if reply.tip.as_ref() != Some(tip) {
        return Err(Error::Changed);
    }
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn app_transport_passes_bearer_only_on_stdin_and_rejects_redirects() {
        use meshed_protocol::backup::BackupError;
        use std::{fs, os::unix::fs::PermissionsExt};

        let directory = tempfile::tempdir().unwrap();
        let work = directory.path();
        let tool = work.join("curl");
        fs::write(
            &tool,
            br#"#!/bin/sh
set -eu
test "$1" = "-q"
redirects=1
for arg in "$@"; do
    test "$arg" != "fixture-token"
    if test "$arg" = "--no-location"; then redirects=0; fi
done
test "$redirects" = "0"
read -r auth
test "$auth" = 'Authorization: Bearer fixture-token'
test -z "$(/usr/bin/printenv GH_TOKEN || true)"
if test -f body.json; then
    test "$(cat body.json)" = '{"permissions":{"metadata":"read"}}'
    printf 'HTTP/2 201 Created\r\n\r\n{"token":"fixture-result"}'
else
    printf 'HTTP/2 302 Found\r\nLocation: https://example.invalid/\r\n\r\n{}'
fi
"#,
        )
        .unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
        let mut req = AppApiRequest {
            host: "team-one.ghe.com".into(),
            endpoint: "/app/installations/12".into(),
            token: "fixture-token".into(),
            generation: 1,
            body: None,
        };
        assert_eq!(
            app_http(&tool, work, &req).await.unwrap(),
            Err(BackupError::Unverified)
        );
        req.endpoint.push_str("/access_tokens");
        req.body = Some(r#"{"permissions":{"metadata":"read"}}"#.into());
        assert_eq!(
            app_http(&tool, work, &req).await.unwrap(),
            Ok(Some(serde_json::json!({"token":"fixture-result"})))
        );
        assert_eq!(
            fs::metadata(work.join("body.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[tokio::test]
    async fn guarded_push_requires_an_executable_hook_and_its_receipt() {
        use std::{fs, os::unix::fs::PermissionsExt};

        let scratch = tempfile::tempdir().unwrap();
        let work = scratch.path().canonicalize().unwrap();
        let tools = work.join("tools");
        fs::create_dir(&tools).unwrap();
        let binary = tools.join("git");
        fs::write(&binary, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(binary, fs::Permissions::from_mode(0o700)).unwrap();
        let hook = tools.join("pre-push");
        private_file(&hook, b"fixture hook").unwrap();
        let binding = Binding {
            source_revision: Some(1),
            repository_id: 1,
            generation: 1,
            url: "https://example.test/owner/repo".into(),
            target_ref: "refs/heads/main".into(),
        };
        let git = Git {
            tools,
            work: &work,
            binding: &binding,
            credential: &Credential::None,
            ssh_command: None,
        };
        let guard = Some(("old", "new"));
        assert_eq!(git.call(&["push"], &[], guard).await, Err(Error::Invalid));
        fs::set_permissions(hook, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(git.call(&["push"], &[], guard).await, Err(Error::Changed));
    }

    #[tokio::test]
    async fn complete_pack_check_enforces_byte_and_object_limits_without_collecting() {
        let mut pack = [0u8; 64];
        pack[..12].copy_from_slice(b"PACK\x00\x00\x00\x02\x00\x00\x00\x01");
        assert_eq!(
            read_pack(&mut pack.as_slice(), pack.len(), false).await,
            Ok(Vec::new())
        );
        assert_eq!(
            read_pack(&mut pack.as_slice(), pack.len(), true).await,
            Ok(pack.to_vec())
        );
        assert_eq!(
            read_pack(&mut pack.as_slice(), pack.len() - 1, false).await,
            Err(Error::HistoryCapacity)
        );
        pack[8..12].copy_from_slice(&(MAX_OBJECTS + 1).to_be_bytes());
        assert_eq!(
            read_pack(&mut pack.as_slice(), pack.len(), false).await,
            Err(Error::HistoryCapacity)
        );
    }
}
