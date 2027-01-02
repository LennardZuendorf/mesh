//! Capture and reconciliation. Notifications mark a source dirty. They never supply
//! the paths to read, the owner, or proof that a file has been deleted.
use crate::{
    backup::{SourceRecord, write_save},
    enrollment::policy,
    ownership::Ownership,
    registry::RegistryStore,
};
use meshed_core::{
    acquire_lock,
    backup::{
        history::{History, Save},
        scan::scan_with_common,
    },
};
use meshed_protocol::{RootId, backup::BackupError};
use notify::{Config, Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};
use tokio::{
    sync::{Notify, watch},
    time::{Instant, sleep_until},
};

const QUIET: Duration = Duration::from_millis(500);
const MAX_DELAY: Duration = Duration::from_secs(5);
const RECONCILE: Duration = Duration::from_secs(15 * 60);
const POLL: Duration = Duration::from_secs(1);

// On macOS the monotonic clock can stop during sleep. During work compare
// both clocks so that an ordinary long scan cannot trigger another scan.
// Idle waits are bounded by POLL, so any large gap there merits a rescan.
fn woke(previous: (SystemTime, Instant), now: (SystemTime, Instant), idle: bool) -> bool {
    let Ok(elapsed) = now.0.duration_since(previous.0) else {
        return true;
    };
    (idle && elapsed > MAX_DELAY) || elapsed.abs_diff(now.1 - previous.1) > MAX_DELAY
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScanCause {
    Change,
    Startup,
    Resume,
    Wake,
    Overflow,
    WatcherError,
    Periodic,
}

#[derive(Clone, Debug, Default)]
pub struct CaptureStatus {
    pub pending: bool,
    pub running: bool,
    pub error: Option<BackupError>,
    pub tip: Option<String>,
    pub completed_empty: bool,
    pub excluded: Option<u64>,
}

#[derive(Default)]
struct Slot {
    pending: Option<(Instant, Instant)>,
    running: bool,
    error: Option<BackupError>,
    tip: Option<String>,
    completed_empty: bool,
    excluded: Option<u64>,
    restart_watch: bool,
    fallback: Option<Instant>,
}

pub struct CaptureQueue {
    pub(crate) scope: Option<(RootId, u64)>,
    owner: Ownership,
    slots: Mutex<HashMap<RootId, Slot>>,
    delivery: Option<Arc<crate::delivery::Delivery>>,
    wake: Notify,
}

impl CaptureQueue {
    pub fn new(owner: Ownership) -> Self {
        Self {
            owner,
            slots: Mutex::default(),
            scope: None,
            delivery: None,
            wake: Notify::new(),
        }
    }

    pub(crate) fn with_delivery(
        owner: Ownership,
        delivery: Arc<crate::delivery::Delivery>,
    ) -> Self {
        Self {
            delivery: Some(delivery),
            ..Self::new(owner)
        }
    }

    pub fn signal(&self, id: RootId, cause: ScanCause) {
        let now = Instant::now();
        let mut slots = self.slots.lock().unwrap();
        let slot = slots.entry(id).or_default();
        if cause == ScanCause::WatcherError {
            slot.restart_watch = true;
            slot.fallback = Some(now + MAX_DELAY);
        }
        let (first, due) = slot.pending.unwrap_or((now, now + QUIET));
        let next = if cause != ScanCause::Change {
            // Periodic, wake and retry signals can expedite a scan, but must
            // never move an already overdue source behind a slow capture.
            due.min(now)
        } else if due <= now {
            due
        } else {
            (now + QUIET).min(first + MAX_DELAY)
        };
        slot.pending = Some((first, next));
        self.wake.notify_one();
    }

    pub fn status(&self, id: &RootId) -> CaptureStatus {
        let slots = self.slots.lock().unwrap();
        let Some(slot) = slots.get(id) else {
            return CaptureStatus::default();
        };
        CaptureStatus {
            pending: slot.running || slot.pending.is_some(),
            running: slot.running,
            error: slot
                .error
                .or(slot.fallback.map(|_| BackupError::MonitoringUnavailable)),
            tip: slot.tip.clone(),
            completed_empty: slot.completed_empty,
            excluded: slot.excluded,
        }
    }

    pub fn due(&self, id: &RootId) -> Option<Instant> {
        self.slots
            .lock()
            .unwrap()
            .get(id)?
            .pending
            .map(|(_, due)| due)
    }

    fn next_pending(&self, last: Option<&RootId>) -> Option<(Instant, RootId)> {
        self.slots
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(id, slot)| {
                let (_, due) = slot.pending?;
                (!slot.running).then_some((due, id))
            })
            // Rotate equal deadlines instead of relying on hash iteration order.
            .min_by_key(|(due, id)| (*due, last.is_some_and(|prev| id.0 <= prev.0), &id.0))
            .map(|(due, id)| (due, id.clone()))
    }

    pub async fn run_one(&self, id: &RootId) -> Result<Save, BackupError> {
        {
            let mut slots = self.slots.lock().unwrap();
            let slot = slots.entry(id.clone()).or_default();
            if slot.running {
                return Err(BackupError::Conflict);
            }
            slot.running = true;
            // Events after admission belong to the next scan.
            slot.pending = None;
        }
        let result = self.capture(id).await;
        let mut slots = self.slots.lock().unwrap();
        let slot = slots.entry(id.clone()).or_default();
        slot.running = false;
        // A slow capture must not make its own fallback immediately due.
        if slot.fallback.is_some() {
            slot.fallback = Some(Instant::now() + MAX_DELAY);
        }
        slot.error = result.as_ref().err().copied();
        slot.excluded = result.as_ref().ok().map(|(_, n)| *n);
        slot.completed_empty = result
            .as_ref()
            .is_ok_and(|(save, _)| save.commit.is_empty() && save.held.is_empty());
        if let Ok((save, _)) = &result {
            slot.tip = (!save.commit.is_empty()).then(|| save.commit.clone());
        } else if slot.error == Some(BackupError::Conflict) {
            let now = Instant::now();
            slot.pending.get_or_insert((now, now + QUIET));
            self.wake.notify_one();
        }
        result.map(|(save, _)| save)
    }

    async fn capture(&self, id: &RootId) -> Result<(Save, u64), BackupError> {
        let lock = self.owner.state.join("runner.lock");
        let runner = acquire_lock(&lock)
            .map_err(|_| BackupError::Io)?
            .ok_or(BackupError::Conflict)?;
        let registry = RegistryStore::new(self.owner.registry.clone())
            .load()
            .map_err(|_| BackupError::Unavailable)?;
        self.owner
            .verify(&runner, registry.source_claims())
            .map_err(|_| BackupError::Unavailable)?;
        if self
            .scope
            .as_ref()
            .is_some_and(|(selected, rev)| selected != id || *rev != registry.revision)
        {
            return Err(BackupError::Stale);
        }
        let source = registry
            .sources
            .get(&id.0)
            .filter(|s| !s.paused)
            .ok_or(BackupError::Invalid)?;
        let history = History::new(self.owner.state.join(format!("history-{}", id.0)));
        let tip = history.tip().await.map_err(|_| BackupError::Io)?;
        self.slots
            .lock()
            .unwrap()
            .entry(id.clone())
            .or_default()
            .tip = tip;
        let permit = self
            .owner
            .admit(&runner, &source.claim())
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::WouldBlock => BackupError::Conflict,
                _ => BackupError::IdentityMismatch,
            })?;
        if source.mode == meshed_protocol::backup::SourceMode::Sync {
            // Large inventories and journal fsyncs must not stall IPC. Keep the
            // descriptors in the worker until the last write, even on shutdown.
            let delivery = self.delivery.clone().ok_or(BackupError::Unavailable)?;
            let owner = self.owner.clone();
            let id = id.clone();
            return tokio::task::spawn_blocking(move || {
                let cycle = crate::sync_cycle::Cycle {
                    owner: &owner,
                    runner: &runner,
                    permit: &permit,
                    registry: &registry,
                    source: &registry.sources[&id.0],
                    delivery: &delivery,
                    history: &history,
                };
                tokio::runtime::Handle::current().block_on(cycle.run())
            })
            .await
            .map_err(|_| BackupError::Unavailable)?;
        }
        if self.delivery.is_some() {
            return Err(BackupError::AccessDenied);
        }
        let rules = policy(&registry, source)?;
        let (permit, inventory) = tokio::task::spawn_blocking(move || {
            let inventory = scan_with_common(&permit.root, permit.common(), &rules)?;
            Ok::<_, std::io::Error>((permit, inventory))
        })
        .await
        .map_err(|_| BackupError::Unavailable)?
        .map_err(|_| BackupError::UnsafePath)?;
        let recheck = || {
            if !runner.owns_path(&lock) {
                return Err(BackupError::Conflict);
            }
            permit.recheck().map_err(|_| BackupError::IdentityMismatch)
        };
        recheck()?;
        let save = history
            .capture(&permit.root, &inventory)
            .await
            .map_err(|_| BackupError::Io)?;
        recheck()?;
        let state = self.owner.state.clone();
        let id = id.clone();
        tokio::task::spawn_blocking(move || {
            if !runner.owns_path(&lock) {
                return Err(BackupError::Conflict);
            }
            permit
                .recheck()
                .map_err(|_| BackupError::IdentityMismatch)?;
            write_save(&state, &id, &save, &inventory)?;
            Ok((save, inventory.excluded()))
        })
        .await
        .map_err(|_| BackupError::Unavailable)?
    }

    fn subscribe(self: &Arc<Self>, source: &SourceRecord) -> Option<RecommendedWatcher> {
        let permit = self.owner.inspect(&source.claim()).ok()?;
        let queue = Arc::downgrade(self);
        let id = source.source_id.clone();
        let mut watcher = RecommendedWatcher::new(
            move |result: notify::Result<Event>| {
                let cause = match result {
                    Err(_) => ScanCause::WatcherError,
                    Ok(e) if e.need_rescan() => ScanCause::Overflow,
                    Ok(e) if e.kind.is_access() => return,
                    Ok(_) => ScanCause::Change,
                };
                if let Some(q) = queue.upgrade() {
                    q.signal(id.clone(), cause);
                }
            },
            Config::default().with_follow_symlinks(false),
        )
        .ok()?;
        watcher
            .watch(Path::new(&source.path), RecursiveMode::Recursive)
            .ok()?;
        permit.recheck().ok()?;
        Some(watcher)
    }

    /// The daemon starts this only after recovery and IPC readiness. Shutdown
    /// stops new admissions and waits for an in-flight save to finish.
    pub async fn run(self: Arc<Self>, shutdown: watch::Receiver<bool>) {
        self.run_with(shutdown, SystemTime::now, Self::subscribe)
            .await;
    }

    async fn run_with<W>(
        self: Arc<Self>,
        mut shutdown: watch::Receiver<bool>,
        wall: impl Fn() -> SystemTime,
        subscribe: impl Fn(&Arc<Self>, &SourceRecord) -> Option<W>,
    ) {
        let registry = RegistryStore::new(self.owner.registry.clone());
        let mut watchers = HashMap::<RootId, W>::new();
        let mut revision = None;
        let mut poll = Instant::now();
        let mut periodic = poll + RECONCILE;
        let mut last_served = None;
        let mut previous = (wall(), poll);
        let mut check_wake = |idle| {
            let now = (wall(), Instant::now());
            woke(std::mem::replace(&mut previous, now), now, idle)
        };
        let mut wake = false;
        loop {
            if *shutdown.borrow() || shutdown.has_changed().is_err() {
                break;
            }
            let now = Instant::now();
            if now >= poll || wake {
                poll = now + POLL;
                if let Ok(reg) = registry.load() {
                    let cause = if revision.is_none() {
                        Some(ScanCause::Startup)
                    } else if revision != Some(reg.revision) {
                        Some(ScanCause::Resume)
                    } else if wake {
                        Some(ScanCause::Wake)
                    } else if now >= periodic {
                        Some(ScanCause::Periodic)
                    } else {
                        None
                    };
                    let enabled = |s: &SourceRecord| {
                        !s.paused
                            && self
                                .scope
                                .as_ref()
                                .is_none_or(|(id, rev)| *id == s.source_id && *rev == reg.revision)
                            && (self.delivery.is_none()
                                || s.mode == meshed_protocol::backup::SourceMode::Sync)
                    };
                    let active = |id: &RootId| reg.sources.get(&id.0).is_some_and(enabled);
                    watchers.retain(|id, _| active(id));
                    self.slots.lock().unwrap().retain(|id, _| active(id));
                    for source in reg.sources.values().filter(|s| enabled(s)) {
                        let id = &source.source_id;
                        let (restart, fallback) = {
                            let mut slots = self.slots.lock().unwrap();
                            let slot = slots.entry(id.clone()).or_default();
                            (std::mem::take(&mut slot.restart_watch), slot.fallback)
                        };
                        if restart || !watchers.contains_key(id) {
                            watchers.remove(id);
                            if let Some(w) = subscribe(&self, source) {
                                watchers.insert(id.clone(), w);
                                {
                                    let mut slots = self.slots.lock().unwrap();
                                    let slot = slots.entry(id.clone()).or_default();
                                    // The new watcher can fail in its own callback during setup.
                                    if !slot.restart_watch {
                                        slot.fallback = None;
                                    }
                                }
                                self.signal(id.clone(), ScanCause::Resume);
                            } else if let Some(deadline) = fallback.filter(|due| *due > now) {
                                // Keep retrying registration each poll without scanning each poll.
                                poll = poll.min(deadline);
                            } else {
                                self.signal(id.clone(), ScanCause::WatcherError);
                            }
                        }
                        if let Some(reason) = cause {
                            self.signal(id.clone(), reason);
                        }
                    }
                    revision = Some(reg.revision);
                    if now >= periodic {
                        periodic = now + RECONCILE;
                    }
                } else {
                    // A missing registry cannot authorize work. Reconcile all
                    // sources again after authoritative state is available.
                    revision = None;
                    watchers.clear();
                }
                wake = check_wake(false);
                if wake {
                    continue;
                }
            }

            let next = self.next_pending(last_served.as_ref());
            if let Some((due, ref id)) = next
                && due <= Instant::now()
            {
                if *shutdown.borrow() {
                    break;
                }
                let _ = self.run_one(id).await;
                last_served = Some(id.clone());
                wake = check_wake(false);
                continue;
            }
            let deadline = next.map_or(poll, |(due, _)| poll.min(due));
            tokio::select! {
                changed=shutdown.changed()=>if changed.is_err() || *shutdown.borrow(){break;},
                _=self.wake.notified()=>{},
                _=sleep_until(deadline)=>{},
            }
            wake = check_wake(true);
        }
    }
}

#[cfg(test)]
#[path = "../tests/fixtures/backup.rs"]
pub(crate) mod fixture;

#[cfg(test)]
#[path = "../tests/fixtures/branch_watch.rs"]
mod branch_watch;

#[cfg(test)]
mod tests {
    use super::{fixture::Fixture, *};
    use crate::activation::{Activation, Publication};
    use meshed_protocol::backup::Confirmation;
    use std::{cell::Cell, fs};
    use tokio::{task::yield_now, time::timeout};

    #[tokio::test(start_paused = true)]
    async fn identical_deadlines_rotate_past_the_last_source() {
        let f = Fixture::new();
        let q = CaptureQueue::new(f.service.owner.clone());
        let ids = ["a", "b", "c"].map(|s| RootId(s.into()));
        for id in &ids {
            q.signal(id.clone(), ScanCause::Periodic);
        }
        for i in 0..ids.len() {
            let (_, next) = q.next_pending(Some(&ids[i])).unwrap();
            assert_eq!(next, ids[(i + 1) % ids.len()]);
        }
    }

    #[test]
    fn slow_work_alone_does_not_schedule_more_work() {
        let start = (SystemTime::now(), Instant::now());
        let slow = Duration::from_secs(30);
        let end = (start.0 + slow, start.1 + slow);
        assert!(!woke(start, end, false));
        assert!(woke(start, end, true));
        assert!(woke(start, (end.0, start.1), false));
    }

    async fn enable(f: &Fixture, name: &str) -> RootId {
        fs::write(f.path(&format!("{name}/Notes/file")), "initial").unwrap();
        let activation = Activation::new(f.service.owner.clone(), f.service.provider.clone());
        let preview = activation
            .enrollment
            .preview(&f.ctx, f.add(name))
            .await
            .unwrap();
        let confirmation = Confirmation {
            category: Some(meshed_protocol::backup::ConfirmationCategory::Folder),
            preview_id: preview.preview_id,
            expected_revision: preview.revision,
            access: true,
            history: true,
        };
        let review = activation
            .enrollment
            .confirm(&f.ctx, &confirmation)
            .await
            .unwrap();
        let plan = Publication::from_review(&review, confirmation).unwrap();
        let tx = activation.admit(&plan, false).await.unwrap();
        activation.publish(&plan, &tx).await.unwrap();
        preview.sources[0].source_id.clone()
    }

    #[tokio::test]
    async fn restore_waits_for_a_transient_source_lock_after_fetch() {
        use meshed_protocol::{Revision, backup::Selection};

        let f = Fixture::new();
        let source = enable(&f, "a").await;
        let service = Activation::new(f.service.owner.clone(), f.service.provider.clone());
        let save = CaptureQueue::new(f.service.owner.clone())
            .run_one(&source)
            .await
            .unwrap();
        fs::write(f.path("a/Notes/file"), "changed").unwrap();
        let selection = Selection {
            source,
            target: None,
            version: Some(save.commit),
            path: None,
        };
        let preview = service.preview_restore(&f.ctx, selection).await.unwrap();
        let confirmation = Confirmation {
            category: None,
            preview_id: preview["preview_id"].as_str().unwrap().into(),
            expected_revision: Revision(preview["revision"].as_u64().unwrap()),
            history: false,
            access: false,
        };
        let fetched = service.fetch_restore(&f.ctx, &confirmation).await.unwrap();
        let claim = crate::ownership::identify("reader", &f.path("a/Notes")).unwrap();
        let blocker = f.service.owner.wait_for_source(&claim).await.unwrap();
        // Poll admission while the source is busy, then release it without a timer.
        let (result, ()) = tokio::join!(biased; service.admit_restore(fetched), async {
            assert!(f.path("state/runner.lock").exists());
            drop(blocker);
        });
        result.unwrap();
        assert_eq!(fs::read(f.path("a/Notes/file")).unwrap(), b"changed");
    }

    #[tokio::test]
    async fn failed_subscription_scans_without_events_until_monitoring_recovers() {
        let f = Fixture::new();
        let id = enable(&f, "a").await;
        let q = Arc::new(CaptureQueue::new(f.service.owner.clone()));
        let file = f.path("a/Notes/file");
        let registered = Cell::new(false);
        let calls = Cell::new(0);
        let (stop, rx) = watch::channel(false);
        tokio::time::pause();
        let start = Instant::now();
        let wall = SystemTime::now();
        let worker = q.clone().run_with(
            rx,
            || wall + start.elapsed(),
            |_, _| {
                calls.set(calls.get() + 1);
                registered.get().then_some(())
            },
        );
        // Keep virtual time fixed while the real disposable Git children run.
        async fn wait_until(step: &str, done: impl Fn() -> bool) {
            let start = std::time::Instant::now();
            while !done() {
                assert!(start.elapsed() < Duration::from_secs(8), "{step}");
                yield_now().await;
            }
        }
        let exercise = async {
            let idle = || q.status(&id).tip.is_some() && !q.status(&id).pending;
            wait_until("initial scan", idle).await;
            let first = q.status(&id).tip;
            assert_eq!(
                q.status(&id).error,
                Some(BackupError::MonitoringUnavailable)
            );
            fs::write(&file, "without event").unwrap();
            tokio::time::advance(MAX_DELAY - POLL).await;
            wait_until("subscription retry", || calls.get() >= 2).await;
            assert!(!q.status(&id).pending);
            assert_eq!(q.status(&id).tip, first);
            // Tokio rounds sleep deadlines up to the next millisecond.
            tokio::time::advance(POLL + Duration::from_millis(1)).await;
            wait_until("fallback scan", || idle() && q.status(&id).tip != first).await;
            assert_eq!(
                q.status(&id).error,
                Some(BackupError::MonitoringUnavailable)
            );
            let second = q.status(&id).tip;
            fs::write(&file, "before recovery").unwrap();
            registered.set(true);
            tokio::time::advance(POLL + Duration::from_millis(1)).await;
            wait_until("resubscription scan", || {
                idle() && q.status(&id).tip != second
            })
            .await;
            assert_eq!(q.status(&id).error, None);
            let history = f.path(&format!("state/history-{}", id.0));
            assert_eq!(
                fixture::git(&history, &["show", "HEAD~1:file"]),
                "without event"
            );
            assert_eq!(
                fixture::git(&history, &["show", "HEAD:file"]),
                "before recovery"
            );
            stop.send(true).unwrap();
        };
        tokio::join!(worker, exercise);
    }

    #[tokio::test]
    async fn wake_during_capture_rescans_another_source_without_an_event() {
        missed_event(ScanCause::Overflow).await;
    }

    #[tokio::test]
    async fn wake_during_watcher_setup_rescans_another_source_without_an_event() {
        missed_event(ScanCause::WatcherError).await;
    }

    async fn missed_event(trigger: ScanCause) {
        let f = Fixture::new();
        let a = enable(&f, "a").await;
        let b = enable(&f, "b").await;
        let q = Arc::new(CaptureQueue::new(f.service.owner.clone()));
        let offset = Cell::new(Duration::ZERO);
        let sleep = || {
            fs::write(f.path("b/Notes/file"), "missed").unwrap();
            offset.set(Duration::from_secs(60));
        };
        let restart = Cell::new(false);
        let (stop, rx) = watch::channel(false);
        let worker = q.clone().run_with(
            rx,
            || SystemTime::now() + offset.get(),
            |_, source| {
                if source.source_id == a && restart.replace(false) {
                    sleep();
                }
                // No native events. The wake alone must recover the edit.
                Some(())
            },
        );
        let exercise = async {
            while [&a, &b]
                .iter()
                .any(|id| q.status(id).tip.is_none() || q.status(id).pending)
            {
                yield_now().await;
            }
            let initial = q.status(&b).tip;
            restart.set(trigger == ScanCause::WatcherError);
            q.signal(a.clone(), trigger);
            assert!(!q.status(&a).running);
            if trigger == ScanCause::Overflow {
                while !q.status(&a).running {
                    yield_now().await;
                }
                sleep();
            }
            while q.status(&b).tip == initial || q.status(&b).pending {
                yield_now().await;
            }
            let history = f.path(&format!("state/history-{}", b.0));
            assert_eq!(fixture::git(&history, &["show", "HEAD:file"]), "missed");
            stop.send(true).unwrap();
        };
        timeout(Duration::from_secs(8), async {
            tokio::join!(worker, exercise)
        })
        .await
        .expect("second source was never reconciled");
    }
}
