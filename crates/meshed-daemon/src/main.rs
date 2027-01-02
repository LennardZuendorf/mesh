//! Explicit daemon bootstrap with opt-in writer and scheduler.
use meshed_daemon::{
    actor::Actor, ipc::Runtime, operations::OperationStore, registry::RegistryStore,
    status::StatusJournal,
};
use meshed_daemon::{
    actor::ExecutorRunner,
    ipc::{ActorContext, ClientGrants, Handler},
    scheduler::{Scheduler, SchedulerTarget, SyncExecutor},
};
use meshed_protocol::{
    ClientId, CommandResultV1, CommandV1, IdempotencyKey, OperationState, RepoId, RequestId,
    RequestV1, VERSION,
};
use std::{path::PathBuf, sync::Arc, time::Duration};

struct TimerTarget {
    actor: Arc<Actor>,
    shutdown: tokio::sync::watch::Receiver<bool>,
}
impl SchedulerTarget for TimerTarget {
    fn tick(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>> {
        let actor = self.actor.clone();
        let shutdown = self.shutdown.clone();
        Box::pin(async move {
            let Ok(repositories) = actor.scheduled_repositories() else {
                return;
            };
            for id in repositories {
                if *shutdown.borrow() {
                    return;
                }
                let mut nonce = [0u8; 16];
                use std::io::Read;
                if std::fs::File::open("/dev/urandom")
                    .and_then(|mut f| f.read_exact(&mut nonce))
                    .is_err()
                {
                    return;
                }
                let key = IdempotencyKey(nonce.iter().map(|b| format!("{b:02x}")).collect());
                let context = ActorContext {
                    client_id: ClientId("daemon-scheduler".into()),
                    grants: ClientGrants::NativeAdmin,
                };
                let Ok(mut op) = actor.submit_sync(context.clone(), key, id).await else {
                    return;
                };
                while matches!(op.state, OperationState::Pending | OperationState::Running) {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    let response = actor
                        .request(
                            context.clone(),
                            RequestV1 {
                                version: VERSION,
                                request_id: RequestId("scheduler-poll".into()),
                                idempotency_key: None,
                                command: CommandV1::GetOperation {
                                    operation_id: op.operation_id.clone(),
                                },
                            },
                        )
                        .await;
                    match response.result {
                        Ok(CommandResultV1::Operation(current)) => op = current,
                        _ => return,
                    }
                }
            }
        })
    }
}

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("meshed-daemon: {error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), String> {
    let mut args = std::env::args_os().skip(1);
    let first = std::env::args_os().nth(1);
    let flag = first.as_deref().and_then(std::ffi::OsStr::to_str);
    if args.len() == 1 && matches!(flag, Some("--help" | "-h")) {
        println!(
            "Usage: meshed-daemon --runtime DIR --registry FILE [MODE]
  --init                      Initialize a new private runtime once and exit
  --admin-state DIR           Admin mode without a writer
  --writer-state DIR --writer-logs DIR --interval-seconds N
                              Start a writer (1 to 86400 seconds)
  --v1-config FILE | --no-v1  Enable folder sync with a writer and explicit ownership policy
  --setup-session             No scheduler. Drain and exit on parent pipe closure
  --github-cli PATH           Trusted absolute gh executable for folder sync
  --version                   Print the daemon version and exit

Without a mode the daemon observes existing state. Use mesh init for a fresh local trial.
Run mesh service preview to review a foreground writer before starting sync.\n{}\n{}",
            meshed_core::ownership::MANAGED_HANDOFF_SUPPORT,
            meshed_core::ownership::MANAGED_START_SUPPORT
        );
        return Ok(());
    }
    if args.len() == 1 && flag == Some("--version") {
        println!("meshed-daemon {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    meshed_daemon::isolation::configure_local_git()
        .map_err(|_| "invalid bundled Git installation")?;
    if flag == Some("--recovery-record") {
        let result = meshed_daemon::recovery_export::standalone(args.skip(1))
            .await
            .map_err(|e| format!("recovery stopped ({e:?})"))?;
        println!("{result}");
        return Ok(());
    }
    let mut runtime = None;
    let mut registry = None;
    let mut state = None;
    let mut admin_state = None;
    let mut logs = None;
    let mut interval = None;
    let mut init = false;
    let mut setup_session = false;
    let mut foreground = None;
    let mut selected = None;
    let mut v1_config = None;
    let mut no_v1 = false;
    let mut github_cli = None;
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("--github-cli") if github_cli.is_none() => github_cli = Some(PathBuf::from(args.next().ok_or("missing gh path")?)),
            Some("--no-v1") if !no_v1 => no_v1 = true,
            Some("--v1-config") if v1_config.is_none() => v1_config = Some(PathBuf::from(args.next().ok_or("missing version 1 path")?)),
            Some("--setup-session") if !setup_session && foreground.is_none() => setup_session = true,
            Some("--foreground-source") if selected.is_none() => selected=Some(args.next().and_then(|v|v.into_string().ok()).ok_or("missing source")?),
            Some("--foreground-revision") if foreground.is_none() && !setup_session => foreground = Some(args.next().and_then(|v| v.to_str()?.parse::<u64>().ok()).ok_or("missing foreground revision")?),
            Some("--init") if !init => init = true,
            Some("--runtime") if runtime.is_none() => runtime = Some(PathBuf::from(args.next().ok_or("missing runtime path")?)),
            Some("--registry") if registry.is_none() => registry = Some(PathBuf::from(args.next().ok_or("missing registry path")?)),
            Some("--admin-state") if admin_state.is_none() => admin_state = Some(PathBuf::from(args.next().ok_or("missing admin state path")?)),
            Some("--writer-state") if state.is_none() => state = Some(PathBuf::from(args.next().ok_or("missing state path")?)),
            Some("--writer-logs") if logs.is_none() => logs = Some(PathBuf::from(args.next().ok_or("missing logs path")?)),
            Some("--interval-seconds") if interval.is_none() => interval = Some(args.next().ok_or("missing interval")?.to_str().ok_or("invalid interval")?.parse::<u64>().map_err(|_| "invalid interval")?),
            _ => return Err("expected explicit runtime and registry paths, with optional writer paths and interval".into()),
        }
    }
    let runtime = runtime.ok_or("explicit runtime path required")?;
    let registry_path = registry.ok_or("explicit registry path required")?;
    if !registry_path.is_absolute() {
        return Err("absolute registry path required".into());
    }
    if init && (state.is_some() || admin_state.is_some() || logs.is_some() || interval.is_some()) {
        return Err("initialization cannot enable writer".into());
    }
    if admin_state.is_some() && (state.is_some() || logs.is_some() || interval.is_some()) {
        return Err("admin state cannot be combined with writer options".into());
    }
    let writer_config = match (state, logs, interval) {
        (None, None, None) => None,
        (Some(state), Some(logs), Some(seconds @ 1..=86400)) => Some((state, logs, seconds)),
        _ => {
            return Err(
                "writer requires explicit state, logs and interval between 1 and 86400 seconds"
                    .into(),
            );
        }
    };
    if no_v1 && v1_config.is_some() {
        return Err("select only one version 1 policy".into());
    }
    if let Some(path) = &github_cli {
        use std::os::unix::fs::MetadataExt;
        if !(no_v1 || v1_config.is_some()) {
            return Err("explicit gh requires backup writer mode".into());
        }
        // Only a daemon launch argument can select an alternate installation.
        // A client, profile, recovery record or PATH cannot choose an executable.
        let invalid = "expected a trusted canonical absolute path to gh";
        if !path.is_absolute()
            || path.file_name() != Some("gh".as_ref())
            || path.canonicalize().map_err(|_| invalid)?.as_os_str() != path.as_os_str()
        {
            return Err(invalid.into());
        }
        for component in path.ancestors() {
            let m = component.symlink_metadata().map_err(|_| invalid)?;
            // SAFETY: geteuid has no preconditions.
            if (m.uid() != 0 && m.uid() != unsafe { libc::geteuid() })
                || (m.mode() & 0o022 != 0 && !(m.is_dir() && m.mode() & 0o1000 != 0))
                || (component == path && (!m.is_file() || m.mode() & 0o111 == 0))
            {
                return Err(invalid.into());
            }
        }
    }
    if (setup_session || foreground.is_some()) && (!no_v1 || writer_config.is_none()) {
        return Err("setup session requires a managed folder runtime".into());
    }
    let backup_owner = if no_v1 || v1_config.is_some() {
        let (state, logs, _) = writer_config
            .as_ref()
            .ok_or("backup policy requires writer mode")?;
        Some(
            meshed_daemon::ownership::Ownership::new(
                state.clone(),
                registry_path.clone(),
                runtime.clone(),
                logs.clone(),
                v1_config,
            )
            .map_err(|_| "invalid backup policy or conflicting writer ownership")?,
        )
    } else {
        None
    };
    let store = RegistryStore::new(registry_path.clone());
    let observation_state = writer_config
        .as_ref()
        .map(|(dir, _, _)| dir.clone())
        .or_else(|| admin_state.clone());
    if init {
        let registry = store.load().map_err(|_| "registry unavailable")?;
        let transport = Runtime::create(&runtime).map_err(|_| "runtime unavailable")?;
        if !transport.fresh_auth() {
            return Err("runtime is not fresh".into());
        }
        StatusJournal::create(
            &runtime.join("status.json"),
            meshed_daemon::actor::initial_snapshot(&registry),
            128,
            16,
        )
        .map_err(|_| "status initialization failed")?;
        OperationStore::create(&runtime.join("operations.json"))
            .map_err(|_| "operation initialization failed")?;
        return Ok(());
    }
    let mut transport = Runtime::open(&runtime).map_err(|_| "runtime unavailable")?;
    // Runtime::open holds the runtime and daemon exclusions used by handoff.
    // Exit successfully while paused so the login job's KeepAlive policy does
    // not repeatedly relaunch either approved bundle during recovery.
    if let Some(base) = runtime.parent()
        && runtime.file_name().is_some_and(|name| name == "runtime")
        && !matches!(
            meshed_core::ownership::managed_handoff_pending(base),
            Ok(false)
        )
    {
        eprintln!("meshed-daemon: startup deferred until managed handoff recovery is complete");
        return Ok(());
    }
    if !matches!(
        meshed_core::ownership::claim_managed_start(
            &runtime,
            &registry_path,
            no_v1 && !setup_session && foreground.is_none(),
        ),
        Ok(true)
    ) {
        eprintln!("meshed-daemon: startup reserved for the approved managed login job");
        return Ok(());
    }
    // Hold through shutdown and detached worker drain, including startup recovery.
    let ownership = observation_state
        .as_deref()
        .map(|dir| transport.claim_writer(&registry_path, dir))
        .transpose()
        .map_err(|_| "registry or writer state unavailable")?;
    let mut registry = store.load().map_err(|_| "registry unavailable")?;
    if foreground.is_some_and(|rev| rev != registry.revision || !registry.repositories.is_empty()) {
        return Err("foreground writer review has changed".into());
    }
    let journal = StatusJournal::open(&runtime.join("status.json"), 128, 16)
        .map_err(|_| "status journal unavailable")?;
    let operations = OperationStore::open(&runtime.join("operations.json"))
        .map_err(|_| "operation store unavailable")?;
    let mut recovery_required = operations.recovery_required();
    let mut actor = Actor::new(journal, operations);
    let backup = backup_owner.map(|owner| {
        use meshed_daemon::provider::Provider;
        let provider = match github_cli {
            Some(gh) => {
                Provider::with_tools(&owner.state, &gh, std::path::Path::new("/usr/bin/ssh"))
            }
            None => Provider::new(&owner.state),
        };
        Arc::new(meshed_daemon::activation::Activation::new(owner, provider))
    });
    if let Some(service) = &backup {
        let claim = ownership.as_ref().ok_or("writer state was not claimed")?;
        actor = actor
            .with_backup(service.clone())
            .with_identity_owner(claim);
        actor
            .recover_backups()
            .await
            .map_err(|_| "backup ownership or recovery unavailable")?;
        registry = store
            .load()
            .map_err(|_| "registry unavailable after backup recovery")?;
    }
    actor
        .reconcile_registry(&registry)
        .await
        .map_err(|_| "registry and status reconciliation failed")?;
    let writer = match writer_config {
        None => None,
        Some((state, logs, seconds)) => {
            let sink = actor.status_sink(registry.clone());
            let queues: Arc<meshed_daemon::queue::RepositoryQueues> = Arc::default();
            let executor = SyncExecutor::new(
                registry_path.clone(),
                state.clone(),
                logs,
                queues.clone(),
                sink,
            )
            .map_err(|_| "writer configuration unavailable")?;
            Some((Arc::new(executor), seconds, state, queues))
        }
    };
    let (actor, seconds) = match writer {
        Some((executor, seconds, state, queues)) => (
            actor
                .with_registry_mutations(registry_path.clone(), state, queues)
                .map_err(|_| "mutation gateway unavailable")?
                .with_authorized_runner(Arc::new(ExecutorRunner(executor)), 1)
                .map_err(|_| "writer unavailable")?,
            Some(seconds),
        ),
        None => {
            if let Some(state) = admin_state {
                use std::os::unix::fs::MetadataExt;
                let metadata =
                    std::fs::symlink_metadata(&state).map_err(|_| "admin state unavailable")?;
                if !state.is_absolute()
                    || std::fs::canonicalize(&state).ok().as_ref() != Some(&state)
                    || !metadata.is_dir()
                    || metadata.uid() != unsafe { libc::geteuid() }
                    || metadata.mode() & 0o077 != 0
                    || metadata.mode() & 0o200 == 0
                {
                    return Err("admin state must be a writable private canonical directory".into());
                }
                let queues = Arc::default();
                (
                    actor
                        .with_registry_mutations(registry_path.clone(), state, queues)
                        .map_err(|_| "mutation gateway unavailable")?,
                    None,
                )
            } else {
                (actor, None)
            }
        }
    };
    if recovery_required && observation_state.is_some() {
        recovery_required = actor
            .recover_registry_publications()
            .await
            .map_err(|_| "registry recovery inspection failed")?;
        registry = RegistryStore::new(registry_path.clone())
            .load()
            .map_err(|_| "registry unavailable after recovery")?;
    }
    if recovery_required {
        actor
            .publish_backup_recovery()
            .await
            .map_err(|_| "recovery status publication failed")?;
    } else if let Some(state) = observation_state {
        let context = ActorContext {
            client_id: ClientId("daemon-startup".into()),
            grants: ClientGrants::NativeAdmin,
        };
        let response = actor
            .request(
                context,
                RequestV1 {
                    version: VERSION,
                    request_id: RequestId("startup-status".into()),
                    idempotency_key: None,
                    command: CommandV1::Status,
                },
            )
            .await;
        if let Ok(CommandResultV1::Status(mut snapshot)) = response.result {
            meshed_daemon::recovery::observe_clean_start(
                &registry_path,
                &registry,
                &state,
                &mut snapshot,
            )
            .await;
            let id = snapshot
                .repositories
                .first()
                .map(|r| r.repository_id.clone())
                .unwrap_or_else(|| RepoId("registry".into()));
            actor
                .publish(snapshot, id, None)
                .await
                .map_err(|_| "startup observation publication failed")?;
        }
    }
    // Recovery may have completed an interrupted enrollment. Never inherit
    // newly active folders from a different revision in a first-copy trial.
    let scope = match (foreground, selected) {
        (None, None) => None,
        (Some(rev), selected)
            if !recovery_required
                && registry.revision == rev
                && registry.repositories.is_empty() =>
        {
            let id = selected.unwrap_or_default();
            if !registry.sources.is_empty()
                && !registry.sources.get(&id).is_some_and(|s| {
                    !s.paused && s.mode == meshed_protocol::backup::SourceMode::Sync
                })
            {
                return Err("select one active source for foreground delivery".into());
            }
            Some((meshed_protocol::RootId(id), rev))
        }
        _ => return Err("foreground review changed during startup".into()),
    };
    let actor = Arc::new(actor);
    let (sender, receiver) = tokio::sync::watch::channel(false);
    let (ready_sender, ready_receiver) = tokio::sync::oneshot::channel();
    let timer = if let Some(scope) = scope {
        transport.restrict_to_foreground(scope.0.clone());
        let worker = actor.clone();
        let stop = receiver.clone();
        let done = sender.clone();
        Some(tokio::spawn(async move {
            if ready_receiver.await.is_ok()
                && worker.run_backups_for(stop, Some(scope)).await.is_err()
            {
                let _ = done.send(true);
                return Err("foreground worker stopped".to_owned());
            }
            Ok(())
        }))
    } else if let Some(seconds) = seconds.filter(|_| !recovery_required && !setup_session) {
        let target = Arc::new(TimerTarget {
            actor: actor.clone(),
            shutdown: receiver.clone(),
        });
        let scheduler =
            Scheduler::new(Duration::from_secs(seconds), target).map_err(|_| "invalid interval")?;
        let scheduler_shutdown = receiver.clone();
        let backup_actor = actor.clone();
        let worker_shutdown = sender.clone();
        Some(tokio::spawn(async move {
            if ready_receiver.await.is_ok() {
                let worker = tokio::spawn(backup_actor.run_backups(scheduler_shutdown.clone()));
                let (_, outcome) = tokio::join!(scheduler.run(scheduler_shutdown), async {
                    if !matches!(worker.await, Ok(Ok(()))) {
                        let _ = worker_shutdown.send(true);
                        return Err("backup worker failed".to_owned());
                    }
                    Ok(())
                });
                return outcome;
            }
            Ok(())
        }))
    } else {
        None
    };
    // A dedicated pipe ties the temporary session to the wizard. EOF also
    // covers a killed parent. A detached thread cannot hold Tokio shutdown.
    if setup_session {
        transport.restrict_to_setup();
    }
    if setup_session || foreground.is_some() {
        let stop = sender.clone();
        std::thread::spawn(move || {
            use std::io::Read;
            let _ = std::io::stdin().read(&mut [0u8; 1]);
            let _ = stop.send(true);
        });
    }
    let signal_sender = sender.clone();
    tokio::spawn(async move {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM handler");
        tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
        let _ = signal_sender.send(true);
    });
    let result = transport
        .serve_borrowed(actor.clone(), receiver, Some(ready_sender))
        .await
        .map_err(|_| "transport failed".to_owned());
    let _ = sender.send(true);
    let scheduled = match timer {
        Some(timer) => timer
            .await
            .unwrap_or_else(|_| Err("scheduler failed".to_owned())),
        None => Ok(()),
    };
    let drained = actor
        .shutdown_and_drain()
        .await
        .map_err(|_| "actor drain failed".to_owned());
    result.and(scheduled).and(drained)
}
