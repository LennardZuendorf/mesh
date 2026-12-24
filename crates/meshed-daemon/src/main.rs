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
    let mut runtime = None;
    let mut registry = None;
    let mut state = None;
    let mut admin_state = None;
    let mut logs = None;
    let mut interval = None;
    let mut init = false;
    while let Some(flag) = args.next() {
        match flag.to_str() {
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
    // Hold through shutdown and detached worker drain, including startup recovery.
    let _ownership = observation_state
        .as_deref()
        .map(|dir| transport.claim_writer(&registry_path, dir))
        .transpose()
        .map_err(|_| "registry or writer state unavailable")?;
    let mut registry = store.load().map_err(|_| "registry unavailable")?;
    let journal = StatusJournal::open(&runtime.join("status.json"), 128, 16)
        .map_err(|_| "status journal unavailable")?;
    let operations = OperationStore::open(&runtime.join("operations.json"))
        .map_err(|_| "operation store unavailable")?;
    let mut recovery_required = operations.recovery_required();
    let actor = Actor::new(journal, operations);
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
    if !recovery_required && let Some(state) = observation_state {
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
    let actor = Arc::new(actor);
    let (sender, receiver) = tokio::sync::watch::channel(false);
    let (ready_sender, ready_receiver) = tokio::sync::oneshot::channel();
    let timer = if let Some(seconds) = seconds.filter(|_| !recovery_required) {
        let target = Arc::new(TimerTarget {
            actor: actor.clone(),
            shutdown: receiver.clone(),
        });
        let scheduler =
            Scheduler::new(Duration::from_secs(seconds), target).map_err(|_| "invalid interval")?;
        let scheduler_shutdown = receiver.clone();
        Some(tokio::spawn(async move {
            if ready_receiver.await.is_ok() {
                scheduler.run(scheduler_shutdown).await;
            }
        }))
    } else {
        None
    };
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
    if let Some(timer) = timer {
        timer.await.map_err(|_| "scheduler failed")?;
    }
    let drained = actor
        .shutdown_and_drain()
        .await
        .map_err(|_| "actor drain failed".to_owned());
    result.and(drained)
}
