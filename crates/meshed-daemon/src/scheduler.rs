//! Isolated timer. Admission and authorization belong to the target.
use std::{future::Future, io, pin::Pin, sync::Arc, time::Duration};
use tokio::{
    sync::watch,
    time::{Instant, MissedTickBehavior},
};

pub trait SchedulerTarget: Send + Sync + 'static {
    fn tick(&self) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>>;
}

pub struct Scheduler<T> {
    interval: Duration,
    target: Arc<T>,
}
impl<T: SchedulerTarget> Scheduler<T> {
    pub fn new(interval: Duration, target: Arc<T>) -> io::Result<Self> {
        if interval.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "zero scheduler interval",
            ));
        }
        Ok(Self { interval, target })
    }
    pub async fn run(self, mut shutdown: watch::Receiver<bool>) {
        let mut timer = tokio::time::interval_at(Instant::now() + self.interval, self.interval);
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            if *shutdown.borrow() {
                break;
            }
            tokio::select! {
                changed = shutdown.changed() => if changed.is_err() || *shutdown.borrow() { break; },
                _ = timer.tick() => self.target.tick().await,
            }
        }
    }
}

/// Receives only typed phase and outcome evidence, never Git output or remote URLs.
pub trait SyncSink: Send + Sync + 'static {
    fn phase(
        &self,
        _operation_id: &meshed_protocol::OperationId,
        _repo_id: &str,
        _revision: u64,
        _phase: meshed_core::targets::TargetPhase,
    ) {
    }
    fn flush(&self) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>> {
        Box::pin(async { Ok(()) })
    }
    fn completed(
        &self,
        _operation_id: &meshed_protocol::OperationId,
        _repo_id: &str,
        _revision: u64,
        _result: &Result<meshed_core::targets::TargetSyncReport, String>,
    ) {
    }
}

/// A single explicit execution, to be called only after durable operation admission.
pub struct SyncExecutor {
    registry_path: std::path::PathBuf,
    state: std::path::PathBuf,
    logs: std::path::PathBuf,
    queues: Arc<crate::queue::RepositoryQueues>,
    sink: Arc<dyn SyncSink>,
    admission: tokio::sync::Mutex<()>,
}
impl SyncExecutor {
    pub fn new(
        registry: std::path::PathBuf,
        state: std::path::PathBuf,
        logs: std::path::PathBuf,
        queues: Arc<crate::queue::RepositoryQueues>,
        sink: Arc<dyn SyncSink>,
    ) -> io::Result<Self> {
        if !registry.is_absolute()
            || !state.is_absolute()
            || !logs.is_absolute()
            || std::fs::canonicalize(&state)? != state
            || std::fs::canonicalize(&logs)? != logs
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "explicit canonical paths required",
            ));
        }
        use std::os::unix::fs::MetadataExt;
        for path in [&state, &logs] {
            let metadata = std::fs::symlink_metadata(path)?;
            if !metadata.is_dir()
                || metadata.uid() != unsafe { libc::geteuid() }
                || metadata.mode() & 0o077 != 0
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "state and log directories must be private",
                ));
            }
        }
        Ok(Self {
            registry_path: registry,
            state,
            logs,
            queues,
            sink,
            admission: tokio::sync::Mutex::new(()),
        })
    }
    pub async fn run(
        &self,
        operation_id: &meshed_protocol::OperationId,
        id: &str,
        expected_revision: u64,
        expected_repository: &crate::registry::Repository,
    ) -> Result<meshed_core::targets::TargetSyncReport, String> {
        self.run_admitted(operation_id, id, expected_revision, expected_repository)
            .await
    }

    async fn run_admitted(
        &self,
        operation_id: &meshed_protocol::OperationId,
        id: &str,
        expected_revision: u64,
        expected_repository: &crate::registry::Repository,
    ) -> Result<meshed_core::targets::TargetSyncReport, String> {
        use meshed_core::{
            Config, Group, OperationContext, OperationId, Repository,
            targets::{TargetSpec, TargetSyncConfig},
        };
        let _admission = self.admission.lock().await;
        let _lease = meshed_core::acquire_lock(&self.state.join("runner.lock"))
            .map_err(|_| "legacy runner lease failed")?
            .ok_or("legacy runner lease occupied")?;
        let registry = crate::registry::RegistryStore::new(self.registry_path.clone());
        let initial = registry.load().map_err(|_| "registry unavailable")?;
        if initial.revision != expected_revision {
            return Err("registry changed".into());
        }
        let enrolled = initial
            .repositories
            .get(id)
            .ok_or("repository unavailable")?
            .clone();
        if &enrolled != expected_repository {
            return Err("registry changed".into());
        }
        if enrolled.paused {
            return Err("repository paused".into());
        }
        let repo = Repository {
            id: id.into(),
            path: enrolled.source.clone().into(),
            branch: enrolled.branch.clone(),
            commit_message: enrolled.commit_message.clone(),
            remotes: vec![],
            groups: enrolled
                .groups
                .iter()
                .map(|g| Group {
                    path: g.path.clone(),
                    commit_message: g.commit_message.clone(),
                })
                .collect(),
        };
        let admit = || {
            use meshed_core::ownership::{ClaimDecision, load_claims};
            if !_lease.owns_path(&self.state.join("runner.lock")) {
                return Err("legacy runner lease lost");
            }
            if let Some(claims) =
                load_claims(&self.state).map_err(|_| "invalid backup ownership state")?
                && (claims.registry != self.registry_path
                    || !matches!(
                        claims.decision(&self.state, &repo),
                        Ok(ClaimDecision::Allow)
                    ))
            {
                return Err("backup ownership conflict or unknown identity");
            }
            Ok(())
        };
        admit()?;
        let _queue = self
            .queues
            .acquire(std::path::Path::new(&enrolled.common_dir))
            .await
            .map_err(|_| "common directory unavailable")?;
        admit()?;
        let current = registry.load().map_err(|_| "registry unavailable")?;
        if current.revision != expected_revision || current.repositories.get(id) != Some(&enrolled)
        {
            return Err("registry changed".into());
        }
        let config = Config {
            repos: vec![repo.clone()],
            command_timeout_seconds: enrolled.command_timeout_seconds,
            ssh_auth_sock: enrolled.ssh_auth_sock.clone(),
        };
        let context = OperationContext {
            operation_id: OperationId(operation_id.0.clone()),
            cancellation: tokio_util::sync::CancellationToken::new(),
        };
        let enabled: Vec<_> = enrolled.targets.iter().filter(|t| t.enabled).collect();
        let verified = meshed_core::targets::inspect_repository_identity(
            &config,
            &repo,
            &self.state,
            &_lease,
            &context,
        )
        .await
        .map_err(|_| "repository identity unavailable")?;
        if verified.common_dir != std::path::Path::new(&enrolled.common_dir)
            || verified.canonical_root != std::path::Path::new(&enrolled.source)
        {
            return Err("repository identity changed".into());
        }
        let current = registry.load().map_err(|_| "registry unavailable")?;
        if current.revision != expected_revision || current.repositories.get(id) != Some(&enrolled)
        {
            return Err("registry changed".into());
        }
        let targets = enabled
            .iter()
            .map(|t| TargetSpec {
                id: t.id.clone(),
                url: t.url.clone(),
                target_ref: t.target_ref.clone(),
            })
            .collect();
        let mut emit = |_: &str| {};
        let mut phase = |p| self.sink.phase(operation_id, id, expected_revision, p);
        let result = meshed_core::targets::reconcile_targets(TargetSyncConfig {
            lease: &_lease,
            admitted: &verified,
            config: &config,
            repository: &repo,
            state_dir: &self.state,
            log_dir: &self.logs,
            dry_run: false,
            context: &context,
            emit: &mut emit,
            phase: &mut phase,
            targets,
        })
        .await;
        self.sink
            .completed(operation_id, id, expected_revision, &result);
        self.sink.flush().await?;
        result
    }
}
