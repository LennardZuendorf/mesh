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
                    BackupReply::Sources(reg.sources.values().map(|r| r.source.clone()).collect())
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
        mut stop: tokio::sync::watch::Receiver<bool>,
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
        let q = Arc::new(CaptureQueue::new(e.owner.clone()));
        let mut jobs = std::collections::HashMap::<
            meshed_protocol::TargetId,
            tokio::task::JoinHandle<()>,
        >::new();
        let delivery = Arc::new(Delivery::new(
            e.owner.clone(),
            e.provider.clone(),
            service.permits.clone(),
        ));
        let (halt, rx) = tokio::sync::watch::channel(false);
        let mut cursor = None;
        let scanner = tokio::spawn(q.clone().run(rx));
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(500));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut failed = 'worker: loop {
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
            for (_, job) in jobs.extract_if(|_, job| job.is_finished()) {
                if job.await.is_err() {
                    break 'worker true;
                }
            }
            let Ok(reg) = e.registry() else { break true };
            let mut rows = Vec::new();
            let mut ready = Vec::new();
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
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();
                    // A scan failure blocks a new save, not delivery of the
                    // last durable tip. Delivery rechecks the owner, active
                    // binding and exact history tree under the runner lock.
                    if !s.paused
                        && !jobs.contains_key(key)
                        && let Some(save) = save
                        && status.tip.as_ref() == Some(&save.commit)
                        && attempt
                            .as_ref()
                            .is_none_or(|a| a.due(&reg.profiles[&b.profile_id.0], b, save, now))
                    {
                        ready.push((key.0.clone(), save.clone()));
                    }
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
                    |key| jobs.get(key).is_some_and(|job| !job.is_finished()),
                );
                if !s.paused && status.running {
                    row.phase = RepositoryPhaseV1::Committing;
                } else if !s.paused && status.pending && row.phase == RepositoryPhaseV1::Idle {
                    row.phase = RepositoryPhaseV1::Queued;
                }
                if let Some(local) = &mut row.backup {
                    local.pending = !s.paused
                        && (status.pending || status.tip.is_none() || status.tip != local.commit);
                    local.excluded = summary.as_ref().and_then(|s| s.excluded);
                    local.problem = problem;
                    if !s.paused && problem.is_some() {
                        row.state = AggregateStateV1::Blocked;
                    } else if local.pending && row.state == AggregateStateV1::Synchronized {
                        row.state = AggregateStateV1::Pending;
                    }
                }
                rows.push(row);
            }
            rotate_ready(&mut ready, &mut cursor, 32 - jobs.len());
            for (id, version) in ready {
                let job = delivery.clone();
                let dest = meshed_protocol::TargetId(id);
                jobs.insert(
                    dest.clone(),
                    tokio::spawn(async move {
                        let _ = job.attempt(&dest, &version).await;
                    }),
                );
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
        for handle in jobs.into_values() {
            failed |= handle.await.is_err();
        }
        if failed {
            self.state.lock().await.status_failed = true;
            return Err(ApiErrorV1::Internal);
        }
        Ok(())
    }
}

// Keep the last dispatched ID even when it is still running or detached.
// Restarting at the first key on each tick would let retries monopolize slots.
fn rotate_ready<T>(ready: &mut Vec<(String, T)>, cursor: &mut Option<String>, slots: usize) {
    ready.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    if let Some(last) = cursor.as_ref() {
        let start = ready.partition_point(|(id, _)| id <= last);
        ready.rotate_left(start);
    }
    ready.truncate(slots);
    if let Some((id, _)) = ready.last() {
        *cursor = Some(id.clone());
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn retries_do_not_starve_later_sources() {
        let mut cursor = None;
        let start = || {
            (0..35)
                .map(|id| (format!("target-{id:02}"), id))
                .collect::<Vec<_>>()
        };
        let mut first = start();
        super::rotate_ready(&mut first, &mut cursor, 32);
        assert_eq!(first.len(), 32);
        assert_eq!(first.last().unwrap().1, 31);
        let mut next = start();
        // Thirty-one earlier jobs are still in flight. One failed job is
        // immediately eligible again. The later sources must run first.
        next.retain(|(_, id)| *id == 0 || *id >= 32);
        super::rotate_ready(&mut next, &mut cursor, 1);
        assert_eq!(next[0].1, 32);
        for id in [33, 34, 0] {
            let mut next = start();
            super::rotate_ready(&mut next, &mut cursor, 1);
            assert_eq!(next[0].1, id);
        }
    }
}
