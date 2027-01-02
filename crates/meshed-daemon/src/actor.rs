//! Authenticated request dispatch and serialized status/receipt ownership.
use crate::{
    ipc::{ActorContext, Handler, HandlerFuture},
    operations::{Begin, OperationStore},
    status::{StatusError, StatusJournal, SubscribeError},
};
use meshed_protocol::{
    ApiErrorV1, CommandResultV1, CommandV1, OperationId, RepoId, RequestV1, ResponseV1,
    ServerFrameV1, StatusEventV1, StatusSnapshotV1, VERSION,
};
use std::{future::Future, pin::Pin, sync::Arc};
use tokio::sync::{Mutex, mpsc, oneshot};

pub type SyncFuture = Pin<
    Box<
        dyn Future<Output = (meshed_protocol::OperationState, Option<serde_json::Value>)>
            + Send
            + 'static,
    >,
>;
pub trait SyncRunner: Send + Sync + 'static {
    fn run(
        &self,
        operation_id: OperationId,
        repository_id: String,
        expected_revision: u64,
        expected_repository: crate::registry::Repository,
    ) -> SyncFuture;
}
pub struct ExecutorRunner(pub Arc<crate::scheduler::SyncExecutor>);
impl SyncRunner for ExecutorRunner {
    fn run(
        &self,
        operation_id: OperationId,
        repository_id: String,
        expected_revision: u64,
        expected_repository: crate::registry::Repository,
    ) -> SyncFuture {
        let executor = self.0.clone();
        Box::pin(async move {
            match executor
                .run(
                    &operation_id,
                    &repository_id,
                    expected_revision,
                    &expected_repository,
                )
                .await
            {
                Ok(report) => terminal_sync_result(Some(&report.outcome)),
                Err(_) => terminal_sync_result(None),
            }
        })
    }
}
fn terminal_sync_result(
    outcome: Option<&meshed_core::targets::TargetOutcome>,
) -> (meshed_protocol::OperationState, Option<serde_json::Value>) {
    use meshed_core::targets::TargetOutcome;
    use meshed_protocol::OperationState;
    match outcome {
        Some(TargetOutcome::Published) => (
            OperationState::Succeeded,
            Some(serde_json::json!({"outcome":"published"})),
        ),
        Some(TargetOutcome::Partial) => (
            OperationState::Failed,
            Some(serde_json::json!({"outcome":"partial"})),
        ),
        Some(TargetOutcome::Blocked { .. }) => (
            OperationState::Blocked,
            Some(serde_json::json!({"outcome":"blocked"})),
        ),
        Some(TargetOutcome::DryRun | TargetOutcome::Skipped) => (
            OperationState::Failed,
            Some(serde_json::json!({"outcome":"skipped"})),
        ),
        None => (
            OperationState::Blocked,
            Some(serde_json::json!({"reason":"execution blocked"})),
        ),
    }
}
#[derive(Default)]
struct Lifecycle {
    state: std::sync::Mutex<(bool, usize)>,
    changed: tokio::sync::Notify,
}
struct ActiveWorker(Arc<Lifecycle>);
impl Lifecycle {
    fn admit(self: &Arc<Self>) -> Result<ActiveWorker, ApiErrorV1> {
        let mut state = self.state.lock().map_err(|_| ApiErrorV1::Internal)?;
        if state.0 {
            return Err(ApiErrorV1::Internal);
        }
        state.1 = state.1.checked_add(1).ok_or(ApiErrorV1::Capacity)?;
        Ok(ActiveWorker(self.clone()))
    }
}
impl Drop for ActiveWorker {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.state.lock() {
            state.1 -= 1;
            self.0.changed.notify_one();
        }
    }
}
#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum MutationBlock {
    Busy,
    StaleRevision,
    Unavailable,
}
struct MutationGateway {
    registry_path: std::path::PathBuf,
    state_dir: std::path::PathBuf,
    queues: Arc<crate::queue::RepositoryQueues>,
}
#[derive(Clone)]
enum Preview {
    Targets {
        client: meshed_protocol::ClientId,
        repo: String,
        preview: crate::registry::TargetPreview,
    },
    Enrollment {
        client: meshed_protocol::ClientId,
        preview: crate::registry::EnrollmentPreview,
    },
}
struct State {
    journal: StatusJournal,
    operations: OperationStore,
    status_failed: bool,
    writer_tail: Option<oneshot::Receiver<()>>,
    previews: std::collections::HashMap<String, Preview>,
    preview_order: std::collections::VecDeque<String>,
}
impl State {
    fn status_unavailable(&self) -> bool {
        self.status_failed || self.operations.is_poisoned()
    }

    fn publish_blocked(
        &mut self,
        registry: &crate::registry::Registry,
        repo: String,
        id: OperationId,
    ) -> Result<(), ApiErrorV1> {
        let mut snapshot = self.journal.snapshot();
        if let Some(status) = snapshot
            .repositories
            .iter_mut()
            .find(|r| r.repository_id.0 == repo)
            && let Some(config) = registry.repositories.get(&repo)
        {
            crate::status::project_completion(status, config, None, None);
            snapshot.current_operation = None;
            snapshot.aggregate =
                crate::status::aggregate(snapshot.repositories.iter().map(|r| r.state.clone()));
            self.journal
                .publish(snapshot, RepoId(repo), Some(id))
                .map_err(|_| {
                    self.status_failed = true;
                    ApiErrorV1::Internal
                })?;
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Actor {
    backup: Option<Arc<crate::activation::Activation>>,
    identity_state: Option<[u64; 2]>,
    state: Arc<Mutex<State>>,
    runner: Option<Arc<dyn SyncRunner>>,
    mutations: Option<Arc<MutationGateway>>,
    registry_state: Arc<std::sync::RwLock<Option<crate::registry::Registry>>>,
    lifecycle: Arc<Lifecycle>,
    status_sender: Arc<std::sync::Mutex<Option<std::sync::mpsc::SyncSender<StatusUpdate>>>>,
}
impl Actor {
    pub fn new(journal: StatusJournal, operations: OperationStore) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                journal,
                operations,
                status_failed: false,
                writer_tail: None,
                previews: std::collections::HashMap::new(),
                preview_order: std::collections::VecDeque::new(),
            })),
            backup: None,
            identity_state: None,
            runner: None,
            mutations: None,
            registry_state: Arc::new(std::sync::RwLock::new(None)),
            lifecycle: Arc::new(Lifecycle::default()),
            status_sender: Arc::new(std::sync::Mutex::new(None)),
        }
    }
    // Reserve a position while holding the same mutex that admitted the durable
    // receipt. Spawn order alone does not guarantee FIFO. All mutations share
    // runner.lock, so only one can execute even with a higher runner ceiling.
    // The operation store bounds outstanding receipts and reserves terminal space.
    fn enqueue<T: Send + 'static>(
        &self,
        state: &mut State,
        work: impl Future<Output = Result<T, ApiErrorV1>> + Send + 'static,
    ) -> tokio::task::JoinHandle<Result<T, ApiErrorV1>> {
        let (done, next) = oneshot::channel();
        let previous = state.writer_tail.replace(next);
        let shared = self.state.clone();
        tokio::spawn(async move {
            if let Some(previous) = previous
                && previous.await.is_err()
            {
                shared.lock().await.status_failed = true;
                return Err(ApiErrorV1::Internal);
            }
            {
                let state = shared.lock().await;
                if state.status_failed
                    || state.operations.is_poisoned()
                    || state.operations.recovery_required()
                {
                    return Err(ApiErrorV1::Internal);
                }
            }
            let result = work.await;
            let _ = done.send(());
            result
        })
    }

    /// Installs an explicitly authorized runner; the default actor refuses writes.
    pub fn with_authorized_runner(
        mut self,
        runner: Arc<dyn SyncRunner>,
        max_active: usize,
    ) -> Result<Self, ApiErrorV1> {
        if max_active == 0 {
            return Err(ApiErrorV1::InvalidRequest);
        }
        self.runner = Some(runner);
        Ok(self)
    }
    /// Stop new write admission, await all detached workers and flush status updates.
    pub async fn shutdown_and_drain(&self) -> Result<(), ApiErrorV1> {
        {
            let mut state = self
                .lifecycle
                .state
                .lock()
                .map_err(|_| ApiErrorV1::Internal)?;
            state.0 = true;
        }
        loop {
            let notified = self.lifecycle.changed.notified();
            if self
                .lifecycle
                .state
                .lock()
                .map_err(|_| ApiErrorV1::Internal)?
                .1
                == 0
            {
                break;
            }
            notified.await;
        }
        let sender = self
            .status_sender
            .lock()
            .map_err(|_| ApiErrorV1::Internal)?
            .clone();
        if let Some(sender) = sender {
            let (done, receiver) = tokio::sync::oneshot::channel();
            tokio::task::spawn_blocking(move || sender.send(StatusUpdate::Flush(done)))
                .await
                .map_err(|_| ApiErrorV1::Internal)?
                .map_err(|_| ApiErrorV1::Internal)?;
            receiver.await.map_err(|_| ApiErrorV1::Internal)?;
        }
        let state = self.state.lock().await;
        if state.status_failed || state.operations.is_poisoned() {
            Err(ApiErrorV1::Internal)
        } else {
            Ok(())
        }
    }
    /// Configure an explicit registry and the same queue and runner lock as sync.
    pub fn with_registry_mutations(
        mut self,
        registry_path: std::path::PathBuf,
        state_dir: std::path::PathBuf,
        queues: Arc<crate::queue::RepositoryQueues>,
    ) -> Result<Self, ApiErrorV1> {
        if !registry_path.is_absolute()
            || !state_dir.is_absolute()
            || std::fs::canonicalize(&state_dir).ok().as_ref() != Some(&state_dir)
        {
            return Err(ApiErrorV1::InvalidRequest);
        }
        self.mutations = Some(Arc::new(MutationGateway {
            registry_path,
            state_dir,
            queues,
        }));
        Ok(self)
    }
    /// Reconcile matching registry publication pins under the runner lease and registry lock.
    /// Unmatched or Git operations remain blocked for inspection.
    pub async fn recover_registry_publications(&self) -> Result<bool, ApiErrorV1> {
        let gateway = self.mutations.clone().ok_or(ApiErrorV1::Unauthorized)?;
        let Some(_lease) = meshed_core::acquire_lock(&gateway.state_dir.join("runner.lock"))
            .map_err(|_| ApiErrorV1::Internal)?
        else {
            return Ok(true);
        };
        let store = crate::registry::RegistryStore::new(gateway.registry_path.clone());
        let actor = self.clone();
        store
            .inspect_locked(move |registry| async move {
                let observed = serde_json::to_value(&registry)
                    .map_err(|_| crate::registry::RegistryError::Invalid)?;
                let ids = actor
                    .state
                    .lock()
                    .await
                    .operations
                    .recoverable_registry_publications(&observed)
                    .map_err(|_| crate::registry::RegistryError::Invalid)?;
                if !ids.is_empty() {
                    actor
                        .reconcile_registry(&registry)
                        .await
                        .map_err(|_| crate::registry::RegistryError::Invalid)?;
                    let mut state = actor.state.lock().await;
                    for id in ids {
                        state
                            .operations
                            .recover_registry_publication(&id, &observed)
                            .map_err(|_| crate::registry::RegistryError::Invalid)?;
                    }
                }
                Ok(actor.state.lock().await.operations.recovery_required())
            })
            .await
            .map_err(|_| ApiErrorV1::Internal)
    }
    async fn pin_publication(
        &self,
        id: &OperationId,
        before: crate::registry::Registry,
        after: crate::registry::Registry,
    ) -> Result<(), crate::registry::RegistryError> {
        // A revision number alone cannot identify an externally replaced file.
        // Compare the entire locked before-image before allowing publication.
        if self
            .registry_state
            .read()
            .map_err(|_| crate::registry::RegistryError::Invalid)?
            .as_ref()
            != Some(&before)
        {
            return Err(crate::registry::RegistryError::StaleRevision);
        }
        let before =
            serde_json::to_value(before).map_err(|_| crate::registry::RegistryError::Invalid)?;
        let after =
            serde_json::to_value(after).map_err(|_| crate::registry::RegistryError::Invalid)?;
        self.state
            .lock()
            .await
            .operations
            .pin_registry_publication(id, &before, &after)
            .map_err(|_| crate::registry::RegistryError::Invalid)
    }
    async fn pause_command(
        &self,
        context: ActorContext,
        key: Option<meshed_protocol::IdempotencyKey>,
        command: CommandV1,
        repo_id: RepoId,
        paused: bool,
    ) -> Result<CommandResultV1, ApiErrorV1> {
        let gateway = self.mutations.clone().ok_or(ApiErrorV1::Unauthorized)?;
        let key = key.ok_or(ApiErrorV1::InvalidRequest)?;
        let active = self.lifecycle.admit()?;
        let mut guard = self.state.lock().await;
        if guard.status_failed || guard.operations.is_poisoned() {
            return Err(ApiErrorV1::Internal);
        }
        let operation = match guard.operations.begin(&context.client_id, &key, &command)? {
            Begin::Existing(op) => return Ok(CommandResultV1::Operation(op)),
            Begin::New(op) => op,
        };
        let revision = guard.journal.snapshot().registry_revision.0;
        let actor = self.clone();
        let task = self.enqueue(&mut guard, async move {
            let _active = active;
            let result = async {
                let _lease = meshed_core::acquire_lock(&gateway.state_dir.join("runner.lock"))
                    .map_err(|_| MutationBlock::Unavailable)?
                    .ok_or(MutationBlock::Busy)?;
                let store = crate::registry::RegistryStore::new(gateway.registry_path.clone());
                let before = store.load().map_err(|_| MutationBlock::Unavailable)?;
                if before.revision != revision {
                    return Err(MutationBlock::StaleRevision);
                }
                let repo = before
                    .repositories
                    .get(&repo_id.0)
                    .ok_or(MutationBlock::Unavailable)?
                    .clone();
                let _queue = gateway
                    .queues
                    .acquire(std::path::Path::new(&repo.common_dir))
                    .await
                    .map_err(|_| MutationBlock::Unavailable)?;
                let current = store.load().map_err(|_| MutationBlock::Unavailable)?;
                if current.revision != revision
                    || current.repositories.get(&repo_id.0) != Some(&repo)
                {
                    return Err(MutationBlock::StaleRevision);
                }
                let pin_actor = actor.clone();
                let pin_id = operation.operation_id.clone();
                let result = store
                    .set_paused_pinned(
                        &repo_id.0,
                        revision,
                        paused,
                        move |before, after| async move {
                            pin_actor.pin_publication(&pin_id, before, after).await
                        },
                    )
                    .await;
                match result {
                    Ok(registry) => {
                        if actor.reconcile_registry(&registry).await.is_err() {
                            return Err(MutationBlock::Unavailable);
                        }
                        Ok((registry.revision, _lease, _queue))
                    }
                    Err(crate::registry::RegistryError::PublicationUncertain(_)) => {
                        actor.state.lock().await.status_failed = true;
                        Err(MutationBlock::Unavailable)
                    }
                    Err(crate::registry::RegistryError::StaleRevision) => {
                        Err(MutationBlock::StaleRevision)
                    }
                    Err(crate::registry::RegistryError::Io(error))
                        if error.kind() == std::io::ErrorKind::WouldBlock =>
                    {
                        Err(MutationBlock::Busy)
                    }
                    Err(_) => Err(MutationBlock::Unavailable),
                }
            }
            .await;
            let mut state = actor.state.lock().await;
            if state.status_failed {
                return Err(ApiErrorV1::Internal);
            }
            let (terminal, value, _exclusions) = match result {
                Ok((revision, lease, queue)) => (
                    meshed_protocol::OperationState::Succeeded,
                    Some(serde_json::json!({"revision":revision})),
                    Some((lease, queue)),
                ),
                Err(reason) => (
                    meshed_protocol::OperationState::Blocked,
                    Some(serde_json::json!({"reason":reason})),
                    None,
                ),
            };
            state
                .operations
                .finish(&operation.operation_id, terminal, value)
                .map(CommandResultV1::Operation)
        });
        drop(guard);
        task.await.map_err(|_| ApiErrorV1::Internal)?
    }
    async fn apply_command(
        &self,
        context: ActorContext,
        key: Option<meshed_protocol::IdempotencyKey>,
        command: CommandV1,
    ) -> Result<CommandResultV1, ApiErrorV1> {
        let gateway = self.mutations.clone().ok_or(ApiErrorV1::Unauthorized)?;
        let key = key.ok_or(ApiErrorV1::InvalidRequest)?;
        let active = self.lifecycle.admit()?;
        let (preview_id, expected, target_repo) = match &command {
            CommandV1::ApplyTargets {
                repo_id,
                preview_id,
                expected_revision,
            } => (
                preview_id.clone(),
                expected_revision.0,
                Some(repo_id.0.clone()),
            ),
            CommandV1::ApplyEnrollment {
                preview_id,
                expected_revision,
            } => (preview_id.clone(), expected_revision.0, None),
            _ => return Err(ApiErrorV1::InvalidRequest),
        };
        let mut state = self.state.lock().await;
        if state.status_failed || state.operations.is_poisoned() {
            return Err(ApiErrorV1::Internal);
        }
        let operation = match state.operations.begin(&context.client_id, &key, &command)? {
            Begin::Existing(op) => return Ok(CommandResultV1::Operation(op)),
            Begin::New(op) => op,
        };
        if state.journal.snapshot().registry_revision.0 != expected {
            return state
                .operations
                .finish(
                    &operation.operation_id,
                    meshed_protocol::OperationState::Blocked,
                    Some(serde_json::json!({"reason":MutationBlock::StaleRevision})),
                )
                .map(CommandResultV1::Operation);
        }
        let preview = state.previews.get(&preview_id).cloned();
        let preview = match preview {
            Some(Preview::Targets {
                client,
                repo,
                preview,
            }) if client == context.client_id
                && target_repo.as_deref() == Some(&repo)
                && preview.revision() == expected =>
            {
                Preview::Targets {
                    client,
                    repo,
                    preview,
                }
            }
            Some(Preview::Enrollment { client, preview })
                if client == context.client_id && target_repo.is_none() =>
            {
                Preview::Enrollment { client, preview }
            }
            _ => {
                return state
                    .operations
                    .finish(
                        &operation.operation_id,
                        meshed_protocol::OperationState::Blocked,
                        Some(serde_json::json!({"reason":"preview unavailable"})),
                    )
                    .map(CommandResultV1::Operation);
            }
        };
        if state.journal.snapshot().registry_revision.0 != expected {
            return state
                .operations
                .finish(
                    &operation.operation_id,
                    meshed_protocol::OperationState::Blocked,
                    Some(serde_json::json!({"reason":MutationBlock::StaleRevision})),
                )
                .map(CommandResultV1::Operation);
        }
        let actor = self.clone();
        let task = self.enqueue(&mut state, async move {
            let _active = active;
            let result = async {
                let lease = meshed_core::acquire_lock(&gateway.state_dir.join("runner.lock"))
                    .map_err(|_| MutationBlock::Unavailable)?
                    .ok_or(MutationBlock::Busy)?;
                let store = crate::registry::RegistryStore::new(gateway.registry_path.clone());
                let before = store.load().map_err(|_| MutationBlock::Unavailable)?;
                if before.revision != expected {
                    return Err(MutationBlock::StaleRevision);
                }
                let common = match &preview {
                    Preview::Targets { repo, .. } => before
                        .repositories
                        .get(repo)
                        .ok_or(MutationBlock::Unavailable)?
                        .common_dir
                        .clone(),
                    Preview::Enrollment { preview, .. } => preview.repository().common_dir.clone(),
                };
                let _queue = gateway
                    .queues
                    .acquire(std::path::Path::new(&common))
                    .await
                    .map_err(|_| MutationBlock::Unavailable)?;
                let current = store.load().map_err(|_| MutationBlock::Unavailable)?;
                if current != before {
                    return Err(MutationBlock::StaleRevision);
                }
                let op = meshed_core::OperationContext {
                    operation_id: meshed_core::OperationId("apply".into()),
                    cancellation: tokio_util::sync::CancellationToken::new(),
                };
                let validator = crate::migration::CoreValidator {
                    state_dir: &gateway.state_dir,
                    lease: &lease,
                    context: &op,
                };
                let result = match preview {
                    Preview::Targets { preview, .. } => {
                        let pin_actor = actor.clone();
                        let pin_id = operation.operation_id.clone();
                        store
                            .apply_targets_pinned(
                                preview,
                                &validator,
                                move |before, after| async move {
                                    pin_actor.pin_publication(&pin_id, before, after).await
                                },
                            )
                            .await
                    }
                    Preview::Enrollment { preview, .. } => {
                        let pin_actor = actor.clone();
                        let pin_id = operation.operation_id.clone();
                        store
                            .apply_enrollment_pinned(
                                preview,
                                &validator,
                                move |before, after| async move {
                                    pin_actor.pin_publication(&pin_id, before, after).await
                                },
                            )
                            .await
                    }
                };
                match result {
                    Ok(registry) => {
                        if actor.reconcile_registry(&registry).await.is_err() {
                            return Err(MutationBlock::Unavailable);
                        }
                        Ok((registry.revision, lease, _queue))
                    }
                    Err(crate::registry::RegistryError::PublicationUncertain(_)) => {
                        actor.state.lock().await.status_failed = true;
                        Err(MutationBlock::Unavailable)
                    }
                    Err(crate::registry::RegistryError::StaleRevision) => {
                        Err(MutationBlock::StaleRevision)
                    }
                    Err(crate::registry::RegistryError::Io(error))
                        if error.kind() == std::io::ErrorKind::WouldBlock =>
                    {
                        Err(MutationBlock::Busy)
                    }
                    Err(_) => Err(MutationBlock::Unavailable),
                }
            }
            .await;
            let mut state = actor.state.lock().await;
            if state.status_failed {
                return Err(ApiErrorV1::Internal);
            }
            let (terminal, value, _exclusions) = match result {
                Ok((revision, lease, queue)) => (
                    meshed_protocol::OperationState::Succeeded,
                    Some(serde_json::json!({"revision":revision})),
                    Some((lease, queue)),
                ),
                Err(reason) => (
                    meshed_protocol::OperationState::Blocked,
                    Some(serde_json::json!({"reason":reason})),
                    None,
                ),
            };
            state
                .operations
                .finish(&operation.operation_id, terminal, value)
                .map(CommandResultV1::Operation)
        });
        drop(state);
        task.await.map_err(|_| ApiErrorV1::Internal)?
    }
    async fn preview_command(
        &self,
        context: ActorContext,
        command: CommandV1,
    ) -> Result<CommandResultV1, ApiErrorV1> {
        let gateway = self.mutations.clone().ok_or(ApiErrorV1::Unauthorized)?;
        let lease = meshed_core::acquire_lock(&gateway.state_dir.join("runner.lock"))
            .map_err(|_| ApiErrorV1::Internal)?
            .ok_or(ApiErrorV1::Internal)?;
        let store = crate::registry::RegistryStore::new(gateway.registry_path.clone());
        let registry = store.load().map_err(|_| ApiErrorV1::Internal)?;
        let op = meshed_core::OperationContext {
            operation_id: meshed_core::OperationId("preview".into()),
            cancellation: tokio_util::sync::CancellationToken::new(),
        };
        let validator = crate::migration::CoreValidator {
            state_dir: &gateway.state_dir,
            lease: &lease,
            context: &op,
        };
        let (preview, enrollment, details) = match command {
            CommandV1::PreviewTargets {
                repo_id,
                expected_revision,
                targets,
            } => {
                let targets: Vec<crate::registry::Target> =
                    serde_json::from_value(targets).map_err(|_| ApiErrorV1::InvalidRequest)?;
                let repo = registry
                    .repositories
                    .get(&repo_id.0)
                    .ok_or(ApiErrorV1::InvalidRequest)?;
                let _queue = gateway
                    .queues
                    .acquire(std::path::Path::new(&repo.common_dir))
                    .await
                    .map_err(|_| ApiErrorV1::Internal)?;
                let preview = registry
                    .preview_targets(&repo_id.0, expected_revision.0, targets, &validator)
                    .await
                    .map_err(|_| ApiErrorV1::InvalidRequest)?;
                let details = serde_json::json!({"repository_id":repo_id.0,"targets":preview.targets().iter().map(|t| serde_json::json!({"id":t.id,"url":t.url,"enabled":t.enabled,"ref":t.target_ref,"checkpoint_namespace":t.checkpoint_namespace})).collect::<Vec<_>>(),"effects":["replace_targets"]});
                (
                    Preview::Targets {
                        client: context.client_id,
                        repo: repo_id.0,
                        preview,
                    },
                    false,
                    details,
                )
            }
            CommandV1::PreviewEnrollment { config } => {
                let id = config
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .ok_or(ApiErrorV1::InvalidRequest)?;
                let legacy = config.get("config").ok_or(ApiErrorV1::InvalidRequest)?;
                let bytes = serde_json::to_vec(legacy).map_err(|_| ApiErrorV1::InvalidRequest)?;
                let preview = crate::migration::preview_v1(
                    &bytes,
                    id,
                    &registry,
                    registry.revision,
                    &gateway.state_dir,
                    &lease,
                    &op,
                )
                .await
                .map_err(|_| ApiErrorV1::InvalidRequest)?;
                let details = serde_json::json!({"repository_id":id,"source":preview.enrollment.repository().source,"common_dir":preview.enrollment.repository().common_dir,"targets":preview.enrollment.repository().targets.iter().map(|t| serde_json::json!({"id":t.id,"url":t.url,"enabled":t.enabled,"ref":t.target_ref,"checkpoint_namespace":t.checkpoint_namespace})).collect::<Vec<_>>(),"advertised":preview.advertised.iter().map(|e| serde_json::json!({"target_id":e.id,"sha":e.advertised_sha})).collect::<Vec<_>>(),"effects":["create_paused_repository"],"rollback":"automatic rollback is unavailable"});
                (
                    Preview::Enrollment {
                        client: context.client_id,
                        preview: preview.enrollment,
                    },
                    true,
                    details,
                )
            }
            _ => return Err(ApiErrorV1::InvalidRequest),
        };
        let mut bytes = [0u8; 16];
        use std::io::Read;
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut bytes))
            .map_err(|_| ApiErrorV1::Internal)?;
        let id: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let mut state = self.state.lock().await;
        if state.status_failed || state.journal.snapshot().registry_revision.0 != registry.revision
        {
            return Err(ApiErrorV1::InvalidRequest);
        }
        if state.previews.len() >= 64
            && let Some(oldest) = state.preview_order.pop_front()
        {
            state.previews.remove(&oldest);
        }
        if state.previews.contains_key(&id) {
            return Err(ApiErrorV1::Internal);
        }
        state.previews.insert(id.clone(), preview);
        state.preview_order.push_back(id.clone());
        let value = serde_json::json!({"preview_id":id,"revision":registry.revision,"write_capability_verified":false,"details":details});
        Ok(if enrollment {
            CommandResultV1::Enrollment(value)
        } else {
            CommandResultV1::Targets(value)
        })
    }
    /// Reconcile persisted evidence with the exact current registry before admitting work.
    /// Call after durable registry publication and before replying to a configuration edit.
    pub async fn reconcile_registry(
        &self,
        registry: &crate::registry::Registry,
    ) -> Result<(), StatusError> {
        registry.check().map_err(|_| StatusError::Invalid)?;
        let mut state = self.state.lock().await;
        if state.status_failed {
            return Err(StatusError::Poisoned);
        }
        let previous = state.journal.snapshot();
        if registry.revision < previous.registry_revision.0 {
            return Err(StatusError::Invalid);
        }
        let startup_stale = self
            .registry_state
            .read()
            .map_err(|_| StatusError::Poisoned)?
            .is_none();
        let mut next = initial_snapshot(registry);
        crate::status::reconcile_observations(&previous, &mut next, registry, startup_stale);
        if !startup_stale {
            next.current_operation
                .clone_from(&previous.current_operation);
        }
        let id = next
            .repositories
            .first()
            .map(|r| r.repository_id.clone())
            .unwrap_or_else(|| RepoId("registry".into()));
        match state.journal.publish(next, id, None) {
            Ok(_) => {
                state.previews.clear();
                state.preview_order.clear();
                *self
                    .registry_state
                    .write()
                    .map_err(|_| StatusError::Poisoned)? = Some(registry.clone());
                Ok(())
            }
            Err(e) => {
                state.status_failed = true;
                Err(e)
            }
        }
    }
    /// Schedule from the actor's admitted registry. The executor rechecks disk
    /// under the runner lease, so a missing registry produces a visible failure.
    pub fn scheduled_repositories(&self) -> Result<Vec<RepoId>, ApiErrorV1> {
        let current = self
            .registry_state
            .read()
            .map_err(|_| ApiErrorV1::Internal)?;
        let current = current.as_ref().ok_or(ApiErrorV1::Internal)?;
        Ok(current
            .repositories
            .iter()
            .filter(|(_, repo)| !repo.paused && repo.targets.iter().any(|t| t.enabled))
            .map(|(id, _)| RepoId(id.clone()))
            .collect())
    }

    /// Admit scheduled work through exactly the same durable path as IPC.
    pub async fn submit_sync(
        &self,
        context: ActorContext,
        key: meshed_protocol::IdempotencyKey,
        repository_id: RepoId,
    ) -> Result<meshed_protocol::OperationSnapshot, ApiErrorV1> {
        let response = self
            .request(
                context,
                RequestV1 {
                    version: VERSION,
                    request_id: meshed_protocol::RequestId("scheduler".into()),
                    idempotency_key: Some(key),
                    command: CommandV1::SyncNow {
                        repo_id: repository_id,
                    },
                },
            )
            .await;
        match response.result? {
            CommandResultV1::Operation(op) => Ok(op),
            _ => Err(ApiErrorV1::Internal),
        }
    }
    /// Reserve a durable receipt before admitting side effects.
    pub async fn begin(
        &self,
        context: &ActorContext,
        key: &meshed_protocol::IdempotencyKey,
        command: &CommandV1,
    ) -> Result<Begin, ApiErrorV1> {
        let mut state = self.state.lock().await;
        if state.status_failed {
            return Err(ApiErrorV1::Internal);
        }
        state.operations.begin(&context.client_id, key, command)
    }
    /// Persist the terminal receipt before returning it to a caller.
    pub async fn finish(
        &self,
        id: &OperationId,
        state: meshed_protocol::OperationState,
        result: Option<serde_json::Value>,
    ) -> Result<meshed_protocol::OperationSnapshot, ApiErrorV1> {
        self.state.lock().await.operations.finish(id, state, result)
    }
    /// Publish under the same serialization used for snapshot and subscription handoff.
    pub async fn publish(
        &self,
        snapshot: StatusSnapshotV1,
        repo: RepoId,
        operation: Option<OperationId>,
    ) -> Result<StatusEventV1, StatusError> {
        let mut state = self.state.lock().await;
        let result = state.journal.publish(snapshot, repo, operation);
        if result.is_err() {
            state.status_failed = true;
        }
        result
    }
}
impl Handler for Actor {
    fn request(&self, context: ActorContext, request: RequestV1) -> HandlerFuture<ResponseV1> {
        let actor = self.clone();
        let state = self.state.clone();
        let runner = self.runner.clone();
        let registry_state = self.registry_state.clone();
        Box::pin(async move {
            if request.version == VERSION
                && let CommandV1::Backup(command) = request.command
            {
                let result =
                    Box::pin(actor.backup_request(context, request.idempotency_key, command)).await;
                return ResponseV1 {
                    version: VERSION,
                    request_id: request.request_id,
                    result,
                };
            }
            if request.version == VERSION
                && matches!(
                    &request.command,
                    CommandV1::Pause { .. }
                        | CommandV1::Resume { .. }
                        | CommandV1::SyncNow { .. }
                        | CommandV1::ApplyTargets { .. }
                        | CommandV1::ApplyEnrollment { .. }
                )
                && let Some(key) = &request.idempotency_key
            {
                let replay =
                    state
                        .lock()
                        .await
                        .operations
                        .replay(&context.client_id, key, &request.command);
                match replay {
                    Ok(Some(op)) => {
                        return ResponseV1 {
                            version: VERSION,
                            request_id: request.request_id,
                            result: Ok(CommandResultV1::Operation(op)),
                        };
                    }
                    Err(error) => {
                        return ResponseV1 {
                            version: VERSION,
                            request_id: request.request_id,
                            result: Err(error),
                        };
                    }
                    Ok(None) => {}
                }
            }
            if request.version == VERSION
                && matches!(
                    &request.command,
                    CommandV1::ApplyTargets { .. } | CommandV1::ApplyEnrollment { .. }
                )
            {
                let result = actor
                    .apply_command(context, request.idempotency_key, request.command)
                    .await;
                return ResponseV1 {
                    version: VERSION,
                    request_id: request.request_id,
                    result,
                };
            }
            if request.version == VERSION
                && matches!(
                    &request.command,
                    CommandV1::PreviewTargets { .. } | CommandV1::PreviewEnrollment { .. }
                )
            {
                let result = actor.preview_command(context, request.command).await;
                return ResponseV1 {
                    version: VERSION,
                    request_id: request.request_id,
                    result,
                };
            }
            if request.version == VERSION {
                let pause = match &request.command {
                    CommandV1::Pause { repo_id } => Some((repo_id.clone(), true)),
                    CommandV1::Resume { repo_id } => Some((repo_id.clone(), false)),
                    _ => None,
                };
                if let Some((repo_id, paused)) = pause {
                    let result = actor
                        .pause_command(
                            context,
                            request.idempotency_key,
                            request.command,
                            repo_id,
                            paused,
                        )
                        .await;
                    return ResponseV1 {
                        version: VERSION,
                        request_id: request.request_id,
                        result,
                    };
                }
            }
            let mut guard = state.lock().await;
            let result = if guard.status_unavailable() {
                Err(ApiErrorV1::Internal)
            } else if request.version != VERSION {
                Err(ApiErrorV1::UnsupportedVersion)
            } else {
                match request.command {
                    CommandV1::ListRepositories => {
                        serde_json::to_value(guard.journal.snapshot().repositories)
                            .map(CommandResultV1::Repositories)
                            .map_err(|_| ApiErrorV1::Internal)
                    }
                    CommandV1::SyncNow { ref repo_id } => {
                        if let (Some(runner), Some(key)) =
                            (runner, request.idempotency_key.as_ref())
                        {
                            let active = actor.lifecycle.admit();
                            if let Err(error) = active {
                                return ResponseV1 {
                                    version: VERSION,
                                    request_id: request.request_id,
                                    result: Err(error),
                                };
                            }
                            let active = active.expect("checked admission");
                            let command = CommandV1::SyncNow {
                                repo_id: repo_id.clone(),
                            };
                            match guard.operations.begin(&context.client_id, key, &command) {
                                Err(e) => Err(e),
                                Ok(Begin::Existing(op)) => Ok(CommandResultV1::Operation(op)),
                                Ok(Begin::New(op)) => {
                                    let snapshot = guard.journal.snapshot();
                                    let admitted =
                                        registry_state.read().ok().and_then(|registry| {
                                            registry
                                                .as_ref()
                                                .filter(|r| {
                                                    r.revision == snapshot.registry_revision.0
                                                })
                                                .and_then(|r| r.repositories.get(&repo_id.0))
                                                .filter(|repo| {
                                                    !repo.paused
                                                        && repo
                                                            .targets
                                                            .iter()
                                                            .any(|target| target.enabled)
                                                })
                                                .cloned()
                                        });
                                    if let Some(admitted) = admitted {
                                        let id = op.operation_id.clone();
                                        let repo = repo_id.0.clone();
                                        let revision = snapshot.registry_revision.0;
                                        let actor_state = state.clone();
                                        actor.enqueue(&mut guard, async move {
                                            let _active = active;
                                            actor_state
                                                .lock()
                                                .await
                                                .operations
                                                .mark_running(&id)?;
                                            let (terminal, result) = runner
                                                .run(id.clone(), repo.clone(), revision, admitted)
                                                .await;
                                            let mut state = actor_state.lock().await;
                                            let blocked = terminal
                                                == meshed_protocol::OperationState::Blocked;
                                            if state
                                                .operations
                                                .finish_if_running(&id, terminal, result)?
                                                && blocked
                                            {
                                                // A preflight failure precedes the executor's normal
                                                // completion callback. Invalidate earlier success.
                                                let current = registry_state
                                                    .read()
                                                    .map_err(|_| ApiErrorV1::Internal)?;
                                                if let Some(registry) = current
                                                    .as_ref()
                                                    .filter(|r| r.revision == revision)
                                                {
                                                    state.publish_blocked(registry, repo, id)?;
                                                }
                                            }
                                            Ok(())
                                        });
                                        Ok(CommandResultV1::Operation(op))
                                    } else {
                                        guard.operations.finish(&op.operation_id, meshed_protocol::OperationState::Blocked, Some(serde_json::json!({"reason":"admission unavailable"}))).map(CommandResultV1::Operation)
                                    }
                                }
                            }
                        } else if request.idempotency_key.is_none() {
                            Err(ApiErrorV1::InvalidRequest)
                        } else {
                            Err(ApiErrorV1::Unauthorized)
                        }
                    }
                    CommandV1::Status => Ok(CommandResultV1::Status(guard.journal.snapshot())),
                    CommandV1::IdentityOwner { state }
                        if request.idempotency_key.is_none()
                            && context.grants == crate::ipc::ClientGrants::NativeAdmin
                            && actor.identity_state == Some(state) =>
                    {
                        actor
                            .backup
                            .as_ref()
                            .ok_or(ApiErrorV1::Unauthorized)
                            .and_then(|service| {
                                service
                                    .enrollment
                                    .registry()
                                    .map_err(|_| ApiErrorV1::Internal)
                            })
                            .map(|registry| CommandResultV1::IdentityOwner {
                                client_id: context.client_id,
                                revision: meshed_protocol::Revision(registry.revision),
                            })
                    }
                    CommandV1::IdentityOwner { .. } => Err(ApiErrorV1::Unauthorized),
                    CommandV1::ReserveIdentityOperation {
                        state,
                        revision,
                        payload,
                    } if context.grants == crate::ipc::ClientGrants::NativeAdmin
                        && actor.identity_state == Some(state) =>
                    {
                        actor
                            .backup
                            .as_ref()
                            .ok_or(ApiErrorV1::Unauthorized)
                            .and_then(|service| {
                                let key = request
                                    .idempotency_key
                                    .as_ref()
                                    .ok_or(ApiErrorV1::InvalidRequest)?;
                                let registry = service
                                    .enrollment
                                    .registry()
                                    .map_err(|_| ApiErrorV1::Internal)?;
                                if registry.revision != revision.0 {
                                    return Err(ApiErrorV1::InvalidRequest);
                                }
                                guard
                                    .operations
                                    .reserve_identity(&context.client_id, key, &payload)
                            })
                            .map(|()| CommandResultV1::IdentityOperationReserved)
                    }
                    CommandV1::ReserveIdentityOperation { .. } => Err(ApiErrorV1::Unauthorized),
                    CommandV1::GetOperation { operation_id } => guard
                        .operations
                        .get(&context.client_id, &operation_id)
                        .map(CommandResultV1::Operation)
                        .ok_or(ApiErrorV1::InvalidRequest),
                    _ => Err(ApiErrorV1::UnsupportedCommand),
                }
            };
            ResponseV1 {
                version: VERSION,
                request_id: request.request_id,
                result,
            }
        })
    }
    fn subscribe(
        &self,
        _context: ActorContext,
        after_sequence: Option<u64>,
    ) -> HandlerFuture<Result<mpsc::Receiver<ServerFrameV1>, ApiErrorV1>> {
        self.subscribe_inner(after_sequence, false)
    }
    fn subscribe_confirmed(
        &self,
        _context: ActorContext,
        after_sequence: u64,
    ) -> HandlerFuture<Result<mpsc::Receiver<ServerFrameV1>, ApiErrorV1>> {
        self.subscribe_inner(Some(after_sequence), true)
    }
}

impl Actor {
    fn subscribe_inner(
        &self,
        after_sequence: Option<u64>,
        confirm: bool,
    ) -> HandlerFuture<Result<mpsc::Receiver<ServerFrameV1>, ApiErrorV1>> {
        let state = self.state.clone();
        Box::pin(async move {
            let mut guard = state.lock().await;
            if guard.status_unavailable() {
                return Err(ApiErrorV1::Internal);
            }
            let after = after_sequence.unwrap_or_else(|| guard.journal.snapshot().sequence);
            let subscription = guard.journal.subscribe(after);
            let (sender, receiver) = mpsc::channel(16);
            match subscription {
                Err(SubscribeError::InvalidCursor) => return Err(ApiErrorV1::InvalidCursor),
                Err(SubscribeError::ResyncRequired {
                    oldest_sequence,
                    latest_sequence,
                }) => {
                    sender
                        .try_send(ServerFrameV1::ResyncRequired {
                            oldest_sequence,
                            latest_sequence,
                        })
                        .map_err(|_| ApiErrorV1::Internal)?;
                }
                Ok(mut subscription) => {
                    let actor_state = state.clone();
                    tokio::spawn(async move {
                        for event in subscription.replay {
                            if sender.send(ServerFrameV1::Event(event)).await.is_err() {
                                return;
                            }
                        }
                        let mut confirming = confirm;
                        loop {
                            if confirming {
                                // Catch up under the publisher's lock, but never
                                // hold it while waiting for the client to drain.
                                let Ok(slot) = sender.reserve().await else {
                                    return;
                                };
                                let guard = actor_state.lock().await;
                                if guard.status_unavailable() || subscription.receiver.is_closed() {
                                    break;
                                }
                                if let Ok(event) = subscription.receiver.try_recv() {
                                    slot.send(ServerFrameV1::Event(event));
                                } else {
                                    slot.send(ServerFrameV1::Subscribed(guard.journal.snapshot()));
                                    confirming = false;
                                }
                                continue;
                            }
                            let event = tokio::select! {
                                _ = sender.closed() => return,
                                event = subscription.receiver.recv() => match event {
                                    Some(event) => event,
                                    None => break,
                                },
                            };
                            if sender.send(ServerFrameV1::Event(event)).await.is_err() {
                                return;
                            }
                        }
                        let latest_sequence = actor_state.lock().await.journal.snapshot().sequence;
                        let _ = sender
                            .send(ServerFrameV1::ResyncRequired {
                                oldest_sequence: latest_sequence.saturating_add(1),
                                latest_sequence,
                            })
                            .await;
                    });
                }
            }
            Ok(receiver)
        })
    }
}

/// Construct initial status from a validated registry. Cached success is never assumed.
pub fn initial_snapshot(registry: &crate::registry::Registry) -> StatusSnapshotV1 {
    use meshed_protocol::{
        AggregateStateV1, DeliveryResultV1, DestinationStatusV1, RepositoryPhaseV1,
        RepositoryStatusV1, Revision, TargetId,
    };
    let repositories = registry
        .repositories
        .iter()
        .map(|(id, repo)| RepositoryStatusV1 {
            backup: None,
            repository_id: RepoId(id.clone()),
            phase: RepositoryPhaseV1::Idle,
            state: AggregateStateV1::Unavailable,
            destinations: repo
                .targets
                .iter()
                .map(|target| DestinationStatusV1 {
                    role: None,
                    label: None,
                    target_id: TargetId(target.id.clone()),
                    enabled: target.enabled,
                    latest_result: DeliveryResultV1::NotAttempted,
                    reason: None,
                    last_verified_at: None,
                    last_verified_sha: None,
                    binding: crate::status::target_binding(repo, target),
                })
                .collect(),
        })
        .chain(
            registry
                .sources
                .values()
                .map(|source| crate::status::project_backup(registry, source, None, &[])),
        )
        .collect();
    StatusSnapshotV1 {
        sequence: 0,
        registry_revision: Revision(registry.revision),
        aggregate: AggregateStateV1::Unavailable,
        paused: registry.repositories.values().any(|r| r.paused)
            || registry.sources.values().any(|s| s.paused),
        current_operation: None,
        repositories,
    }
}
enum StatusUpdate {
    Flush(tokio::sync::oneshot::Sender<()>),
    Phase(OperationId, String, u64, meshed_core::targets::TargetPhase),
    Complete(
        OperationId,
        String,
        u64,
        Option<(
            meshed_core::targets::TargetOutcome,
            Vec<meshed_core::targets::TargetResult>,
        )>,
    ),
}
struct ActorSink {
    sender: std::sync::mpsc::SyncSender<StatusUpdate>,
    state: Arc<Mutex<State>>,
}
impl crate::scheduler::SyncSink for ActorSink {
    fn flush(&self) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>> {
        Box::pin(async move {
            let (done, receiver) = tokio::sync::oneshot::channel();
            let sender = self.sender.clone();
            tokio::task::spawn_blocking(move || sender.send(StatusUpdate::Flush(done)))
                .await
                .map_err(|_| "status flush task failed".to_owned())?
                .map_err(|_| "status queue closed".to_owned())?;
            receiver
                .await
                .map_err(|_| "status flush failed".to_owned())?;
            if self.state.lock().await.status_failed {
                return Err("status publication failed".to_owned());
            }
            Ok(())
        })
    }
    fn phase(
        &self,
        operation_id: &OperationId,
        id: &str,
        revision: u64,
        phase: meshed_core::targets::TargetPhase,
    ) {
        let _ = self.sender.send(StatusUpdate::Phase(
            operation_id.clone(),
            id.to_owned(),
            revision,
            phase,
        ));
    }
    fn completed(
        &self,
        operation_id: &OperationId,
        id: &str,
        revision: u64,
        result: &Result<meshed_core::targets::TargetSyncReport, String>,
    ) {
        let report = result
            .as_ref()
            .ok()
            .map(|r| (r.outcome.clone(), r.targets.clone()));
        let _ = self.sender.send(StatusUpdate::Complete(
            operation_id.clone(),
            id.to_owned(),
            revision,
            report,
        ));
    }
}
impl Actor {
    /// A bounded ordered bridge owns status only, so the executor cannot form an actor cycle.
    pub fn status_sink(
        &self,
        registry: crate::registry::Registry,
    ) -> Arc<dyn crate::scheduler::SyncSink> {
        let (sender, receiver) = std::sync::mpsc::sync_channel(64);
        if let Ok(mut slot) = self.status_sender.lock() {
            *slot = Some(sender.clone());
        }
        let state = self.state.clone();
        let registry_state = self.registry_state.clone();
        if let Ok(mut current) = registry_state.write() {
            *current = Some(registry);
        }
        let sink_state = state.clone();
        std::thread::spawn(move || {
            while let Ok(update) = receiver.recv() {
                let update = match update {
                    StatusUpdate::Flush(done) => {
                        let _ = done.send(());
                        continue;
                    }
                    update => update,
                };
                let mut guard = state.blocking_lock();
                if let StatusUpdate::Complete(operation_id, _, _, report) = &update {
                    let (terminal, value) =
                        terminal_sync_result(report.as_ref().map(|(outcome, _)| outcome));
                    if guard
                        .operations
                        .finish_if_running(operation_id, terminal, value)
                        .is_err()
                    {
                        guard.status_failed = true;
                        continue;
                    }
                }
                let mut snapshot = guard.journal.snapshot();
                let (id, revision) = match &update {
                    StatusUpdate::Phase(_, id, revision, _)
                    | StatusUpdate::Complete(_, id, revision, _) => (id.clone(), *revision),
                    StatusUpdate::Flush(_) => unreachable!(),
                };
                if snapshot.registry_revision.0 != revision {
                    continue;
                }
                let registry = match registry_state.read() {
                    Ok(current) => match current.as_ref() {
                        Some(registry) if registry.revision == revision => registry.clone(),
                        _ => continue,
                    },
                    Err(_) => {
                        guard.status_failed = true;
                        continue;
                    }
                };
                let Some(config) = registry.repositories.get(&id) else {
                    continue;
                };
                let Some(repo) = snapshot
                    .repositories
                    .iter_mut()
                    .find(|r| r.repository_id.0 == id)
                else {
                    continue;
                };
                use meshed_protocol::{AggregateStateV1 as S, RepositoryPhaseV1 as P};
                let operation_id = match &update {
                    StatusUpdate::Phase(op, ..) | StatusUpdate::Complete(op, ..) => {
                        Some(op.clone())
                    }
                    StatusUpdate::Flush(_) => None,
                };
                match update {
                    StatusUpdate::Flush(_) => unreachable!(),
                    StatusUpdate::Phase(_, _, _, phase) => {
                        use meshed_core::targets::TargetPhase;
                        repo.phase = match phase {
                            TargetPhase::Fetching => P::Fetching,
                            TargetPhase::Committing => P::Committing,
                            TargetPhase::Integrating => P::Integrating,
                            TargetPhase::Pushing => P::Pushing,
                            TargetPhase::Verifying => P::Verifying,
                        };
                        repo.state = S::Running;
                        snapshot.current_operation = operation_id.clone();
                    }
                    StatusUpdate::Complete(_, _, _, report) => {
                        crate::status::project_completion(
                            repo,
                            config,
                            report
                                .as_ref()
                                .map(|(outcome, results)| (outcome, results.as_slice())),
                            utc_now(),
                        );
                        snapshot.current_operation = None;
                    }
                }
                snapshot.aggregate =
                    crate::status::aggregate(snapshot.repositories.iter().map(|r| r.state.clone()));
                if guard
                    .journal
                    .publish(snapshot, RepoId(id.clone()), operation_id)
                    .is_err()
                {
                    guard.status_failed = true;
                }
            }
        });
        Arc::new(ActorSink {
            sender,
            state: sink_state,
        })
    }
}
fn utc_now() -> Option<String> {
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    if unsafe { libc::gmtime_r(&now, tm.as_mut_ptr()) }.is_null() {
        return None;
    }
    let tm = unsafe { tm.assume_init() };
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    ))
}

#[path = "actor_backup.rs"]
mod actor_backup;
