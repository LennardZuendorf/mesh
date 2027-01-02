use crate::{
    args::{Action, DaemonArgs},
    operations,
    output::{Failure, Record, write_record},
    preview,
    runtime::{self, RuntimeError},
    status, watch,
};
use meshed_client::{ClientError, DaemonClient, RequestError};
use meshed_protocol::{
    ApiErrorV1, ClientFrameV1, CommandResultV1, CommandV1, FrameError, IdempotencyKey,
    MAX_FRAME_SIZE, RequestId, RequestV1, VERSION,
};
use std::{
    io,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use tokio::{
    signal::unix::{SignalKind, signal},
    time::{Instant, timeout_at},
};

pub fn api_error(error: ApiErrorV1) -> Failure {
    use ApiErrorV1::*;
    match error {
        Unauthorized => Failure::new(
            4,
            "unauthorized",
            "Daemon access denied.",
            "Verify the runtime and credential. Pause and previews require admin or writer mode.",
        ),
        UnsupportedVersion | UnsupportedCommand => Failure::protocol(),
        IdempotencyConflict => Failure::new(
            5,
            "key_conflict",
            "This key already identifies different work.",
            "Check the original request and receipt. Do not retry with a different payload.",
        ),
        InvalidRequest => Failure::new(
            5,
            "rejected",
            "The daemon rejected the request.",
            "Check the ID, caller access, revision and input. Scheduler receipts are private.",
        ),
        Capacity => Failure::new(
            5,
            "capacity",
            "The daemon has reached capacity.",
            "Inspect daemon state and preserve the receipt store.",
        ),
        Internal => Failure::new(
            5,
            "daemon_error",
            "The daemon could not complete this request.",
            "Inspect daemon health and recovery state before retrying.",
        ),
        InvalidCursor => Failure::protocol(),
    }
}
pub fn client_error(error: ClientError) -> Failure {
    match error {
        ClientError::Api(e) => api_error(e),
        ClientError::UntrustedPeer if runtime::SESSION_PEER.try_with(|_| ()).is_ok() => {
            owner_changed()
        }
        ClientError::UntrustedPeer => unsafe_runtime(),
        ClientError::Connect(_)
        | ClientError::Timeout
        | ClientError::Eof
        | ClientError::Transport(FrameError::Io(_)) => Failure::unavailable(),
        _ => Failure::protocol(),
    }
}
fn unsafe_runtime() -> Failure {
    Failure::new(
        4,
        "unsafe_runtime",
        "Cannot trust this runtime or credential.",
        "Use the canonical private directory (0700) and its owner-only credential (0600).",
    )
}
pub async fn connect(path: &Path) -> Result<DaemonClient, Failure> {
    runtime::connect_runtime(path).await.map_err(runtime_error)
}
pub async fn status_connection(
    path: &Path,
    role: meshed_client::StatusRole,
) -> Result<DaemonClient, Failure> {
    match role {
        meshed_client::StatusRole::Observer => {
            runtime::connect_observer(path).await.map_err(runtime_error)
        }
        meshed_client::StatusRole::LegacyAdmin => connect(path).await,
    }
}
fn runtime_error(e: RuntimeError) -> Failure {
    match e {
        RuntimeError::Unavailable => Failure::unavailable(),
        RuntimeError::Unsafe => unsafe_runtime(),
        RuntimeError::Client(e) => client_error(e),
        RuntimeError::OwnerChanged => owner_changed(),
    }
}

fn owner_changed() -> Failure {
    Failure::new(
        3,
        "stale_preview",
        "The reviewed daemon or its runtime changed.",
        "Review a new installation preview before continuing.",
    )
}

pub(crate) async fn session_peer(
    path: &Path,
    owner: runtime::SessionOwner,
) -> Result<meshed_client::DaemonPeer, Failure> {
    runtime::session_peer(path, owner)
        .await
        .map_err(runtime_error)
}

pub fn request(command: CommandV1, key: Option<&str>) -> RequestV1 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    RequestV1 {
        version: VERSION,
        request_id: RequestId(format!(
            "cli-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )),
        command,
        idempotency_key: key.map(|k| IdempotencyKey(k.into())),
    }
}

fn input_error(message: &'static str) -> Failure {
    if message.starts_with("Cannot read ") {
        Failure::new(
            1,
            "input_io",
            message,
            "Verify that the input is a readable regular file or use - for stdin.",
        )
    } else {
        Failure::input(message)
    }
}

async fn read(
    path: &Path,
    command: CommandV1,
    selected: Option<&str>,
    seconds: u64,
) -> Result<Record, Failure> {
    read_with_role(path, command, selected, seconds, false).await
}
pub(crate) async fn inventory_status(path: &Path) -> Result<Record, Failure> {
    read_with_role(path, CommandV1::Status, None, 5, true).await
}
async fn read_with_role(
    path: &Path,
    command: CommandV1,
    selected: Option<&str>,
    seconds: u64,
    observer_only: bool,
) -> Result<Record, Failure> {
    let req = request(command.clone(), None);
    let is_preview = matches!(
        command,
        CommandV1::PreviewEnrollment { .. } | CommandV1::PreviewTargets { .. }
    );
    if is_preview
        && serde_json::to_vec(&ClientFrameV1::Request(req.clone()))
            .map_err(|_| Failure::input("Invalid preview."))?
            .len()
            > MAX_FRAME_SIZE
    {
        return Err(Failure::input("Preview request exceeds the frame limit."));
    }
    let client = if matches!(command, CommandV1::Status) {
        let role = if observer_only {
            meshed_client::StatusRole::Observer
        } else {
            meshed_client::StatusRole::for_explicit_runtime(path)
        };
        status_connection(path, role).await?
    } else {
        connect(path).await?
    };
    let result = client
        .request_until(req, Instant::now() + Duration::from_secs(seconds))
        .await
        .map_err(|e| match e {
            RequestError::AfterSend(ClientError::Timeout) if is_preview => Failure::new(
                3,
                "preview_timeout",
                "Preview timed out. No preview ID is available.",
                "Check daemon health before requesting a fresh preview.",
            ),
            RequestError::BeforeSend(err) | RequestError::AfterSend(err) => client_error(err),
        })?
        .result
        .map_err(api_error)?;
    match (&command, result) {
        (CommandV1::Status, CommandResultV1::Status(s)) => {
            status::snapshot(Some(&s), true, selected)
        }
        (CommandV1::ListRepositories, CommandResultV1::Repositories(rows)) => {
            status::list(serde_json::from_value(rows).map_err(|_| Failure::protocol())?)
        }
        (_, response) if is_preview => {
            let data = preview::project(&command, response).map_err(|_| Failure::protocol())?;
            Ok(Record {
                kind: "preview",
                human: preview::human(&data),
                data,
                exit: 0,
            })
        }
        _ => Err(Failure::protocol()),
    }
}

async fn once(
    path: &Path,
    action: &Action,
    known: &mut Option<String>,
    prepared: Option<CommandV1>,
) -> Result<Record, Failure> {
    match action {
        Action::Backup(b) => crate::backup::run(path, b, known, prepared).await,
        Action::Recovery(args) => crate::files::recover(args).await,
        Action::StatusShow => read(path, CommandV1::Status, None, 5).await,
        Action::RepoShow { repo } => read(path, CommandV1::Status, Some(repo), 5).await,
        Action::RepoList => read(path, CommandV1::ListRepositories, None, 5).await,
        Action::EnrollPreview { timeout, .. } | Action::DestinationPreview { timeout, .. } => {
            read(
                path,
                prepared.ok_or_else(Failure::protocol)?,
                None,
                *timeout,
            )
            .await
        }
        Action::StatusWatch => unreachable!("watch is streamed"),
        Action::RepoPause { .. } | Action::OperationShow { .. } | Action::OperationWait { .. } => {
            let seconds = match action {
                Action::RepoPause {
                    wait: true,
                    timeout,
                    ..
                }
                | Action::OperationWait { timeout, .. } => *timeout,
                _ => 5,
            };
            let deadline = Instant::now() + Duration::from_secs(seconds);
            let client = timeout_at(deadline, connect(path)).await.map_err(|_| {
                if matches!(action, Action::OperationWait { .. }) {
                    operations::wait_timeout()
                } else {
                    Failure::unavailable()
                }
            })??;
            operations::run(&client, action, deadline, known).await
        }
    }
}

async fn execute(
    options: &DaemonArgs,
    known: &mut Option<String>,
    prepared: Option<CommandV1>,
) -> Result<u8, Failure> {
    if matches!(options.action, Action::StatusWatch) {
        return watch::run(&options.runtime, options.json).await;
    }
    let record = once(&options.runtime, &options.action, known, prepared).await?;
    write_record(&mut io::stdout().lock(), record, options.json).map_err(|_| {
        Failure::new(
            1,
            "output_io",
            "Could not write output.",
            "Check the output destination.",
        )
    })
}

pub async fn run(options: DaemonArgs) -> u8 {
    // Read bounded input before intercepting signals. A slow stdin must remain
    // interruptible even on a single-threaded executor.
    let prepared = match &options.action {
        Action::EnrollPreview { repo, config, .. } => Some(preview::enrollment(repo, config)),
        Action::DestinationPreview {
            repo,
            revision,
            file,
            ..
        } => Some(preview::destinations(repo, *revision, file)),
        _ => None,
    };
    let prepared = match prepared.transpose() {
        Ok(value) => value,
        Err(message) => return input_error(message).report(options.json),
    };
    let (Ok(mut interrupt), Ok(mut terminate)) = (
        signal(SignalKind::interrupt()),
        signal(SignalKind::terminate()),
    ) else {
        return Failure::new(
            1,
            "signals",
            "Cannot monitor process signals.",
            "Check the local runtime.",
        )
        .report(options.json);
    };
    let mut known = match &options.action {
        Action::OperationShow { id } | Action::OperationWait { id, .. } => Some(id.clone()),
        _ => None,
    };
    let stopped = |exit| {
        Failure::new(
            exit,
            "interrupted",
            "CLI interrupted.",
            "Daemon work may continue. Inspect any known receipt before retrying.",
        )
    };
    // Keep ownership outside select so dropping the setup future cannot
    // orphan the helper. It needs SIGTERM and time to remove its container.
    let mut helper = None;
    let result = tokio::select! {
        _=interrupt.recv()=>Err(stopped(130)),
        _=terminate.recv()=>Err(stopped(143)),
        result=async {
            let prepared = match &options.action {
                Action::Backup(b) => crate::backup::prepare_setup(b, &mut helper).await?,
                _ => prepared,
            };
            execute(&options,&mut known,prepared).await
        }=>result
    };
    // Allow 30s each for Docker create, ownership inspection and removal.
    let result = match helper {
        Some(mut child) => finish_login(&mut child, result, Duration::from_secs(100)).await,
        None => result,
    };
    match result {
        Ok(exit) => exit,
        // A watch may be writing to a pipe that has stopped draining.
        // On signal, exit without competing with its output writer.
        Err(err)
            if matches!(options.action, Action::StatusWatch) && matches!(err.exit, 130 | 143) =>
        {
            err.exit
        }
        Err(mut err) => {
            err.operation_id = known;
            if let Action::RepoPause { key, .. } = &options.action {
                err.key = Some(key.clone());
            } else if let Action::Backup(b) = &options.action {
                err.key = b.key.clone();
            }
            err.report(options.json)
        }
    }
}

/// Keep the reviewed IDs in memory while using the same validation, transport
/// and credential-helper acknowledgement as the standalone commands.
pub(crate) async fn wizard(runtime: &Path, args: &[&str]) -> Result<serde_json::Value, Failure> {
    use crate::args::{Entry, parse_entry};
    let mut argv: Vec<std::ffi::OsString> = vec!["mesh".into()];
    argv.extend(args.iter().map(std::ffi::OsString::from));
    argv.extend(["--runtime".into(), runtime.as_os_str().to_owned()]);
    let Ok(Entry::Daemon(DaemonArgs {
        action: Action::Backup(b),
        ..
    })) = parse_entry(&argv)
    else {
        return Err(Failure::input(
            "Check the selected destination, folder and options.",
        ));
    };
    // Check the pinned peer before invoking a credential helper or prompting.
    connect(runtime).await?;
    let mut helper = None;
    let result = async {
        let prepared = crate::backup::prepare_setup(&b, &mut helper).await?;
        let record = crate::backup::run(runtime, &b, &mut None, prepared).await?;
        let data = record.data.clone();
        let code = write_record(&mut std::io::stdout().lock(), record, false)
            .map_err(|_| Failure::unavailable())?;
        if code != 0 {
            return Err(Failure::unavailable());
        }
        Ok(data)
    }
    .await;
    if let Some(mut child) = helper {
        let status = if result.is_ok() { Ok(0) } else { Ok(1) };
        if finish_login(&mut child, status, Duration::from_secs(100)).await? != 0 && result.is_ok()
        {
            return Err(Failure::unavailable());
        }
    }
    result
}

async fn finish_login(
    child: &mut tokio::process::Child,
    mut result: Result<u8, Failure>,
    grace: Duration,
) -> Result<u8, Failure> {
    use tokio::io::AsyncWriteExt;
    let deadline = Instant::now() + grace;
    if matches!(result, Ok(0)) {
        // execute has validated the preview, saved any requested grant and
        // flushed the output. Only now may the helper release the session.
        if let Some(mut pipe) = child.stdin.take()
            && pipe.write_all(b"1").await.is_ok()
            && matches!(timeout_at(deadline, child.wait()).await, Ok(Ok(status)) if status.success())
        {
            return result;
        }
        // Output was already delivered. Do not write a second JSON record.
        eprintln!(
            "Could not confirm the dedicated login. Run setup again before using this grant."
        );
        result = Ok(5);
    }
    if let Some(pid) = child.id() {
        // The unreaped child still owns this PID.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        if !matches!(timeout_at(deadline, child.wait()).await, Ok(Ok(_))) {
            let _ = child.kill().await;
            if let Err(failure) = &mut result {
                failure.next = "Could not verify login cleanup. Check the local container runtime before retrying.";
            }
        }
    }
    result
}

#[cfg(test)]
#[path = "../tests/wizard/login_timeout.rs"]
mod login_timeout;
