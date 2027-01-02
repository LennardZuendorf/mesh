use super::*;
use crate::activation::{Activation, Publication};
use meshed_protocol::{IdempotencyKey, backup::*};

fn reply(value: Result<BackupReply, BackupError>) -> CommandResultV1 {
    CommandResultV1::Backup(value.unwrap_or_else(BackupReply::Error))
}

impl Actor {
    pub fn with_backup(mut self, activation: Arc<Activation>) -> Self {
        self.backup = Some(activation);
        self
    }

    pub fn with_identity_owner(mut self, claim: &crate::ipc::WriterClaim) -> Self {
        self.identity_state = Some(claim.state_identity);
        self
    }

    pub async fn recover_backups(&self) -> Result<(), ApiErrorV1> {
        let Some(service) = &self.backup else {
            return Ok(());
        };
        let pending = self.state.lock().await.operations.interrupted_backups();
        for (id, plan) in pending {
            let tx = service
                .admit(&plan, true)
                .await
                .map_err(|_| ApiErrorV1::Internal)?;
            service
                .publish(&plan, &tx)
                .await
                .map_err(|_| ApiErrorV1::Internal)?;
            self.reconcile_registry(&plan.after)
                .await
                .map_err(|_| ApiErrorV1::Internal)?;
            self.state
                .lock()
                .await
                .operations
                .complete_backup(&id, plan.result())?;
        }
        let owner = &service.enrollment.owner;
        owner.check_startup().map_err(|_| ApiErrorV1::Internal)?;
        let runner = meshed_core::acquire_lock(&owner.state.join("runner.lock"))
            .map_err(|_| ApiErrorV1::Internal)?
            .ok_or(ApiErrorV1::Internal)?;
        let reg = service
            .enrollment
            .registry()
            .map_err(|_| ApiErrorV1::Internal)?;
        owner
            .verify(&runner, reg.source_claims())
            .map_err(|_| ApiErrorV1::Internal)?;
        self.state
            .lock()
            .await
            .operations
            .recover_restores(service, &runner, &reg)
            .await
    }

    pub(super) async fn backup_request(
        &self,
        ctx: ActorContext,
        key: Option<IdempotencyKey>,
        command: BackupCommand,
    ) -> Result<CommandResultV1, ApiErrorV1> {
        if ctx.grants != crate::ipc::ClientGrants::NativeAdmin {
            return Err(ApiErrorV1::Unauthorized);
        }
        if matches!(
            command,
            BackupCommand::ListProfiles | BackupCommand::ListSources
        ) {
            let read = self
                .registry_state
                .read()
                .map_err(|_| ApiErrorV1::Internal)?;
            let reg = read.as_ref().ok_or(ApiErrorV1::Internal)?;
            return Ok(reply(Ok(
                if matches!(command, BackupCommand::ListProfiles) {
                    BackupReply::Profiles(reg.profiles.values().cloned().collect())
                } else {
                    BackupReply::Sources(
                        reg.sources
                            .values()
                            .map(|r| {
                                let mut source = r.source.clone();
                                source.paused |= source.mode == SourceMode::Backup;
                                source
                            })
                            .collect(),
                    )
                },
            )));
        }
        let Some(service) = self.backup.clone() else {
            return Ok(reply(Err(BackupError::Unsupported)));
        };
        let e = &service.enrollment;
        match command {
            BackupCommand::Files(command) => match *command {
                FileCommand::PreviewRestore(selection) => Ok(reply(
                    service
                        .preview_restore(&ctx, selection)
                        .await
                        .map(BackupReply::Files),
                )),
                FileCommand::RestorePage { selection, cursor } => Ok(reply(
                    service
                        .restore_page(&ctx, &selection, &cursor)
                        .map(BackupReply::Files),
                )),
                FileCommand::ApplyRestore(c) => {
                    self.confirm_backup(service, ctx, key, c, true).await
                }
                command @ (FileCommand::Export { .. } | FileCommand::Extract { .. }) => {
                    self.write_output(service, ctx, key, command).await
                }
                command => Ok(reply(
                    crate::history::files(&service, command)
                        .await
                        .map(BackupReply::Files),
                )),
            },
            BackupCommand::Sync(command) => {
                let _active = self.lifecycle.admit()?;
                if matches!(&*command, SyncCommand::Decide { .. }) {
                    let key = key.as_ref().ok_or(ApiErrorV1::InvalidRequest)?;
                    let payload = crate::sync_cycle::digest(&*command)
                        .map_err(|_| ApiErrorV1::InvalidRequest)?;
                    self.state.lock().await.operations.reserve_decision(
                        &ctx.client_id,
                        key,
                        payload,
                    )?;
                }
                Ok(reply(
                    crate::sync_cycle::request(&service, &ctx.client_id, key, *command)
                        .await
                        .map(BackupReply::Sync),
                ))
            }
            BackupCommand::Preview(change) => Ok(reply(
                e.preview(&ctx, change)
                    .await
                    .map(|p| BackupReply::Preview(Box::new(p))),
            )),
            BackupCommand::Details { preview_id, cursor } => Ok(reply(
                e.details(&ctx, &preview_id, cursor)
                    .map(BackupReply::Details),
            )),
            BackupCommand::Confirm(c) => self.confirm_backup(service, ctx, key, c, false).await,
            _ => Err(ApiErrorV1::UnsupportedCommand),
        }
    }

    async fn write_output(
        &self,
        service: Arc<Activation>,
        ctx: ActorContext,
        key: Option<IdempotencyKey>,
        command: FileCommand,
    ) -> Result<CommandResultV1, ApiErrorV1> {
        use meshed_protocol::{OperationSnapshot, OperationState};
        fn replay(op: OperationSnapshot) -> Result<CommandResultV1, ApiErrorV1> {
            if let Some(value) = op.result.as_ref().and_then(|v| v.get("output")) {
                let response =
                    serde_json::from_value(value.clone()).map_err(|_| ApiErrorV1::Internal)?;
                return Ok(CommandResultV1::Backup(response));
            }
            Ok(CommandResultV1::Operation(op))
        }
        let key = key.ok_or(ApiErrorV1::InvalidRequest)?;
        let payload = CommandV1::Backup(BackupCommand::Files(Box::new(command.clone())));
        if let Some(op) =
            self.state
                .lock()
                .await
                .operations
                .replay(&ctx.client_id, &key, &payload)?
            && op.state != OperationState::Running
        {
            return replay(op);
        }
        let active = self.lifecycle.admit()?;
        let remote = crate::history::fetch_output(&service, &command).await;
        let actor = self.clone();
        let mut state = self.state.lock().await;
        let job = self.enqueue(&mut state, async move {
            let _active = active;
            if let Some(op) =
                actor
                    .state
                    .lock()
                    .await
                    .operations
                    .replay(&ctx.client_id, &key, &payload)?
            {
                return replay(op);
            }
            let remote = match remote {
                Ok(remote) => remote,
                Err(error) => return Ok(reply(Err(error))),
            };
            let output = match crate::history::Output::prepare(&service, command, remote).await {
                Ok(output) => output,
                Err(error) => return Ok(reply(Err(error))),
            };
            let revision = output.revision;
            let op = actor.state.lock().await.operations.begin_output(
                &ctx.client_id,
                &key,
                &payload,
                revision,
                output.version(),
            )?;
            let id = match op {
                Begin::New(op) => op.operation_id,
                Begin::Existing(op) => return replay(op),
            };
            let (terminal, response) = match output.publish().await {
                Ok(value) => (OperationState::Succeeded, BackupReply::Files(value)),
                Err(error) => (OperationState::Blocked, BackupReply::Error(error)),
            };
            let result = if terminal == OperationState::Succeeded {
                serde_json::json!({"revision":revision,"output":response})
            } else {
                serde_json::json!({"reason":"inspect output","output":response})
            };
            actor
                .state
                .lock()
                .await
                .operations
                .finish(&id, terminal, Some(result))?;
            Ok(CommandResultV1::Backup(response))
        });
        drop(state);
        job.await.map_err(|_| ApiErrorV1::Internal)?
    }

    // Serialize the replay lookup with preview consumption. The worker survives
    // a disconnected client, and a duplicate queued behind it sees its receipt.
    async fn confirm_backup(
        &self,
        service: Arc<Activation>,
        ctx: ActorContext,
        key: Option<IdempotencyKey>,
        c: Confirmation,
        restore: bool,
    ) -> Result<CommandResultV1, ApiErrorV1> {
        let key = key.ok_or(ApiErrorV1::InvalidRequest)?;
        let payload = CommandV1::Backup(if restore {
            BackupCommand::Files(Box::new(FileCommand::ApplyRestore(c.clone())))
        } else {
            BackupCommand::Confirm(c.clone())
        });
        if let Some(op) =
            self.state
                .lock()
                .await
                .operations
                .replay(&ctx.client_id, &key, &payload)?
        {
            return Ok(CommandResultV1::Operation(op));
        }
        let active = self.lifecycle.admit()?;
        // Provider checks and remote history fetches can be slow. Do them
        // before joining the writer queue, then recheck the preview and local
        // pins under exclusion. Even a failed preflight can race a retry.
        enum Checked {
            Restore(Box<crate::restore::FetchedRestore>),
            Enrollment(Box<Publication>),
        }
        let checked = if restore {
            service
                .fetch_restore(&ctx, &c)
                .await
                .map(|input| Checked::Restore(Box::new(input)))
        } else {
            service
                .enrollment
                .confirm(&ctx, &c)
                .await
                .and_then(|r| Publication::from_review(&r, c.clone()))
                .map(|plan| Checked::Enrollment(Box::new(plan)))
        };
        let mut state = self.state.lock().await;
        let actor = self.clone();
        let job = self.enqueue(&mut state, async move {
            let _active = active;
            if let Some(op) =
                actor
                    .state
                    .lock()
                    .await
                    .operations
                    .replay(&ctx.client_id, &key, &payload)?
            {
                return Ok(CommandResultV1::Operation(op));
            }
            let plan = match checked {
                Err(error) => return Ok(reply(Err(error))),
                Ok(Checked::Enrollment(plan)) => plan,
                Ok(Checked::Restore(input)) => {
                    use meshed_protocol::OperationState;
                    let tx = match service.admit_restore(*input).await {
                        Ok(tx) => tx,
                        Err(error) => return Ok(reply(Err(error))),
                    };
                    let id = {
                        let mut state = actor.state.lock().await;
                        let op = match state.operations.begin_restore(&ctx.client_id, &key, &payload, &tx)? {
                            Begin::New(op) => op,
                            Begin::Existing(op) => return Ok(CommandResultV1::Operation(op)),
                        };
                        op.operation_id
                    };
                    let (terminal, value) = match tx.apply(&id).await {
                        Ok(mut value) => {
                            value["revision"] = serde_json::json!(c.expected_revision);
                            (OperationState::Succeeded, value)
                        }
                        Err(error) => (
                            OperationState::Blocked,
                            serde_json::json!({"reason":"interrupted; inspection required","problem":error}),
                        ),
                    };
                    let mut state = actor.state.lock().await;
                    let result = state.operations.finish_restore(&id, terminal, value, &tx);
                    if result.is_err() || state.operations.recovery_required() {
                        service.enrollment.owner.halt_writes();
                        state.publish_backup_blocked(Some(id))?;
                    }
                    return result.map(CommandResultV1::Operation);
                }
            };
            let tx = match service.admit(&plan, false).await {
                Ok(tx) => tx,
                Err(e) => return Ok(reply(Err(e))),
            };
            let op = {
                let mut state = actor.state.lock().await;
                match state.operations.begin_backup(&ctx.client_id, &key, &payload, &plan)? {
                    Begin::New(op) => op,
                    Begin::Existing(op) => return Ok(CommandResultV1::Operation(op)),
                }
            };
            if service.publish(&plan, &tx).await.is_err()
                || actor.reconcile_registry(&plan.after).await.is_err()
            {
                service.enrollment.owner.halt_writes();
                actor.state.lock().await.status_failed = true;
                return Err(ApiErrorV1::Internal);
            }
            actor
                .state
                .lock()
                .await
                .operations
                .complete_backup(&op.operation_id, plan.result())
                .map(CommandResultV1::Operation)
        });
        drop(state);
        job.await.map_err(|_| ApiErrorV1::Internal)?
    }
}

impl State {
    // A restore may already have exchanged a file. The writer is halted for
    // every source, so no backup can continue to report current protection.
    fn publish_backup_blocked(&mut self, operation: Option<OperationId>) -> Result<(), ApiErrorV1> {
        let mut snapshot = self.journal.snapshot();
        let mut event = None;
        for row in &mut snapshot.repositories {
            if let Some(backup) = &mut row.backup {
                backup.problem = Some(BackupError::Conflict);
                backup.pending = true;
                row.phase = meshed_protocol::RepositoryPhaseV1::Idle;
                row.state = meshed_protocol::AggregateStateV1::Blocked;
                for destination in &mut row.destinations {
                    destination.latest_result = meshed_protocol::DeliveryResultV1::Blocked;
                    destination.reason = Some("inspection required".into());
                }
                event = Some(row.repository_id.clone());
            }
        }
        if let Some(id) = event {
            snapshot.aggregate =
                crate::status::aggregate(snapshot.repositories.iter().map(|r| r.state.clone()));
            self.journal.publish(snapshot, id, operation).map_err(|_| {
                self.status_failed = true;
                ApiErrorV1::Internal
            })?;
        }
        Ok(())
    }
}

impl Actor {
    /// Reflect a retained recovery gate before accepting clients on restart.
    pub async fn publish_backup_recovery(&self) -> Result<(), ApiErrorV1> {
        self.state.lock().await.publish_backup_blocked(None)
    }

    async fn publish_backup_rows(
        &self,
        revision: u64,
        rows: Vec<meshed_protocol::RepositoryStatusV1>,
    ) -> Result<(), ApiErrorV1> {
        let mut state = self.state.lock().await;
        let mut snapshot = state.journal.snapshot();
        if snapshot.registry_revision.0 != revision || state.operations.recovery_required() {
            return Ok(());
        }
        let mut event = None;
        for row in rows {
            if let Some(old) = snapshot
                .repositories
                .iter_mut()
                .find(|r| r.repository_id == row.repository_id)
                && *old != row
            {
                event = Some(row.repository_id.clone());
                *old = row;
            }
        }
        if let Some(id) = event {
            snapshot.aggregate =
                crate::status::aggregate(snapshot.repositories.iter().map(|r| r.state.clone()));
            if state.journal.publish(snapshot, id, None).is_err() {
                state.status_failed = true;
                return Err(ApiErrorV1::Internal);
            }
        }
        Ok(())
    }

    /// The registry and local tip are rechecked under exclusion by each
    /// worker. No remote wait holds the capture queue or actor mutex.
    pub async fn run_backups(
        self: Arc<Self>,
        stop: tokio::sync::watch::Receiver<bool>,
    ) -> Result<(), ApiErrorV1> {
        self.run_backups_for(stop, None).await
    }
    pub async fn run_backups_for(
        self: Arc<Self>,
        mut stop: tokio::sync::watch::Receiver<bool>,
        scope: Option<(meshed_protocol::RootId, u64)>,
    ) -> Result<(), ApiErrorV1> {
        use crate::{
            backup::read_save,
            delivery::{Delivery, read_attempt},
            watch::CaptureQueue,
        };
        use meshed_protocol::{AggregateStateV1, RepositoryPhaseV1};
        let Some(service) = &self.backup else {
            return Ok(());
        };
        let e = &service.enrollment;
        let delivery = Arc::new(Delivery::new(
            e.owner.clone(),
            e.provider.clone(),
            service.permits.clone(),
        ));
        let mut queue = CaptureQueue::with_delivery(e.owner.clone(), delivery);
        queue.scope = scope.clone();
        let q = Arc::new(queue);
        let (halt, rx) = tokio::sync::watch::channel(false);
        let scanner = tokio::spawn(q.clone().run(rx));
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(500));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut failed = loop {
            if *stop.borrow() {
                break false;
            }
            tokio::select! { _=stop.changed()=>break false, _=interval.tick()=>() }
            {
                let state = self.state.lock().await;
                if state.status_unavailable() || scanner.is_finished() {
                    break true;
                }
                if state.operations.recovery_required() {
                    break false;
                }
            }
            let Ok(reg) = e.registry() else { break true };
            if scope.as_ref().is_some_and(|(_, rev)| *rev != reg.revision) {
                break true;
            }
            for id in service.refresh.lock().unwrap().drain() {
                if scope.as_ref().is_some_and(|(source, _)| *source != id) {
                    continue;
                }
                q.signal(id, crate::watch::ScanCause::Resume);
            }
            let mut rows = Vec::new();
            for s in reg.sources.values() {
                let id = &s.source_id;
                let status = q.status(id);
                let mut problem = status.error;
                let summary = read_save(&e.owner.state, id).unwrap_or_else(|err| {
                    problem = Some(err);
                    None
                });
                let save = summary.as_ref().map(|s| &s.save);
                let mut attempts = Vec::new();
                let mut unreadable = Vec::new();
                for b in reg.bindings.values().filter(|b| &b.source_id == id) {
                    let key = &b.binding_id;
                    let attempt = match read_attempt(&e.owner.state, key) {
                        Ok(a) => a,
                        Err(_) => {
                            unreadable.push(key.clone());
                            continue;
                        }
                    };
                    attempts.extend(attempt);
                }
                let held = summary.as_ref().map_or(0, |s| s.held);
                let mut row = crate::status::project_backup_counts(
                    &reg,
                    s,
                    save,
                    &attempts,
                    &unreadable,
                    held,
                    |_| status.running,
                );
                if !s.paused && status.running && row.phase == RepositoryPhaseV1::Idle {
                    row.phase = RepositoryPhaseV1::Committing;
                } else if !s.paused && status.pending && row.phase == RepositoryPhaseV1::Idle {
                    row.phase = RepositoryPhaseV1::Queued;
                }
                if let Some(local) = &mut row.backup {
                    local.pending = !s.paused
                        && (status.pending
                            || (status.tip.is_none() && !status.completed_empty)
                            || status.tip != local.commit);
                    local.excluded = summary.as_ref().and_then(|s| s.excluded);
                    if s.mode == SourceMode::Sync {
                        match crate::sync_cycle::status(&e.owner, id, reg.revision) {
                            Ok((sync, pending_save)) => {
                                local.pending |= !s.paused && sync != SyncStatus::Idle;
                                local.sync = Some(sync);
                                local.pending_save = pending_save;
                            }
                            Err(err) => problem = Some(err),
                        }
                    }
                    local.problem = problem;
                    if !s.paused && problem.is_some() {
                        row.state = AggregateStateV1::Blocked;
                    } else if local.pending && row.state == AggregateStateV1::Synchronized {
                        row.state = AggregateStateV1::Pending;
                    }
                }
                if s.mode == SourceMode::Backup
                    || scope.as_ref().is_some_and(|(selected, _)| selected != id)
                {
                    row.state = AggregateStateV1::Paused;
                    if let Some(local) = &mut row.backup {
                        local.pending = false;
                    }
                }
                rows.push(row);
            }
            if self.publish_backup_rows(reg.revision, rows).await.is_err() {
                break true;
            }
        };
        if failed {
            self.state.lock().await.status_failed = true;
        }
        let _ = halt.send(true);
        failed |= scanner.await.is_err();
        if failed {
            self.state.lock().await.status_failed = true;
            return Err(ApiErrorV1::Internal);
        }
        Ok(())
    }
}
