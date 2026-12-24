use crate::{
    daemon::{client_error, connect},
    output::{Failure, Record, write_record},
    status,
};
use meshed_client::ClientError;
use meshed_protocol::StatusSnapshotV1;
use std::{
    fs::File,
    io::{self, Write},
    os::fd::AsFd,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, interval, sleep},
};
use tokio_util::sync::CancellationToken;

const TICK: Duration = Duration::from_millis(250);
const MAX_DELAY: Duration = Duration::from_secs(2);

// SIGCONT must invalidate queued output even before the Tokio reactor next
// polls the socket. The handler only sets an atomic flag.
struct ResumeFlag {
    flag: Arc<AtomicBool>,
    registration: signal_hook::SigId,
}

impl ResumeFlag {
    fn listen() -> io::Result<Self> {
        let flag = Arc::new(AtomicBool::new(false));
        let registration = signal_hook::flag::register(libc::SIGCONT, flag.clone())?;
        Ok(Self { flag, registration })
    }
}
impl Drop for ResumeFlag {
    fn drop(&mut self) {
        signal_hook::low_level::unregister(self.registration);
    }
}

// One token per socket. Both the producer and writer check the same local
// heartbeat. On macOS monotonic time alone can miss system sleep.
pub(crate) struct Generation {
    heartbeat: Mutex<(Instant, SystemTime)>,
    invalid: CancellationToken,
    resumed: Arc<AtomicBool>,
}

impl Generation {
    fn new(resumed: Arc<AtomicBool>) -> Self {
        Self {
            resumed,
            heartbeat: Mutex::new((Instant::now(), SystemTime::now())),
            invalid: CancellationToken::new(),
        }
    }

    pub(crate) fn current(&self) -> bool {
        let (tick, wall) = *self.heartbeat.lock().unwrap();
        if self.resumed.load(Ordering::SeqCst)
            || tick.elapsed() > MAX_DELAY
            || !wall.elapsed().is_ok_and(|elapsed| elapsed <= MAX_DELAY)
        {
            self.invalid.cancel();
        }
        !self.invalid.is_cancelled()
    }
}

pub(crate) struct Update {
    pub(crate) generation: Option<Arc<Generation>>,
    pub(crate) record: Record,
}

// The output thread may be blocked by a slow pipe. Invalidate queued snapshots
// on disconnect, but retain the disconnect record itself in stream order.
pub(crate) async fn dashboard(path: &Path, tx: mpsc::Sender<Update>) -> Result<(), Failure> {
    Feed {
        tx,
        last: None,
        offline: false,
        confirmed: true,
    }
    .consume(path)
    .await
}

struct Feed {
    confirmed: bool,
    tx: mpsc::Sender<Update>,
    last: Option<StatusSnapshotV1>,
    offline: bool,
}

fn io_error() -> Failure {
    Failure::new(
        1,
        "watch_io",
        "Cannot stream status.",
        "Check the output pipe and process limits.",
    )
}

fn lost() -> Failure {
    Failure::unavailable()
}

fn stream_error(err: ClientError) -> Failure {
    match err {
        ClientError::ConfirmationUnsupported => Failure::new(
            4,
            "confirmation_unsupported",
            "The daemon rejected confirmed status subscriptions.",
            "Use a compatible daemon or run mesh status watch --runtime DIR.",
        ),
        ClientError::Transport(_)
        | ClientError::UnexpectedFrame
        | ClientError::InvalidEventSequence
        | ClientError::SequenceGap { .. }
        | ClientError::InvalidCursor
        | ClientError::ResyncRequired { .. } => lost(),
        other => client_error(other),
    }
}

impl Feed {
    async fn current(
        &mut self,
        generation: &Arc<Generation>,
        s: StatusSnapshotV1,
    ) -> Result<(), Failure> {
        let record = status::snapshot(Some(&s), true, None)?;
        // Give heartbeat and termination checks a turn during event bursts.
        tokio::task::yield_now().await;
        if !generation.current() {
            return Err(lost());
        }
        // An overloaded queue loses continuity. Drop this stream immediately,
        // then wait for room only for the stale transition.
        self.tx
            .try_send(Update {
                generation: Some(generation.clone()),
                record,
            })
            .map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => lost(),
                mpsc::error::TrySendError::Closed(_) => io_error(),
            })?;
        self.last = Some(s);
        self.offline = false;
        Ok(())
    }
    async fn follow(&mut self, path: &Path, generation: &Arc<Generation>) -> Result<(), Failure> {
        let client = connect(path).await?;
        let (snap, mut stream) = if self.confirmed {
            client
                .snapshot_and_subscribe_confirmed()
                .await
                .map_err(stream_error)?
        } else {
            client
                .snapshot_and_subscribe()
                .await
                .map_err(client_error)?
        };
        self.current(generation, snap).await?;
        loop {
            let event = stream.next().await.map_err(stream_error)?;
            // A malformed event breaks continuity. Only the initial snapshot
            // establishes protocol compatibility. Preserve local I/O failures.
            self.current(generation, event.status)
                .await
                .map_err(|err| if err.code == "protocol" { lost() } else { err })?;
        }
    }
    async fn consume(&mut self, path: &Path) -> Result<(), Failure> {
        let resumed = ResumeFlag::listen().map_err(|_| io_error())?;
        loop {
            // Every older stream has already been permanently cancelled.
            resumed.flag.store(false, Ordering::SeqCst);
            let generation = Arc::new(Generation::new(resumed.flag.clone()));
            let result = {
                let mut heartbeat = interval(TICK);
                let follow = self.follow(path, &generation);
                tokio::pin!(follow);
                loop {
                    tokio::select! {
                        biased;
                        _ = generation.invalid.cancelled() => break Err(lost()),
                        _ = heartbeat.tick() => {
                            let now = (Instant::now(), SystemTime::now());
                            if !generation.current() {
                                break Err(lost());
                            }
                            *generation.heartbeat.lock().unwrap() = now;
                        },
                        result = &mut follow => break result,
                    }
                }
            };
            generation.invalid.cancel();
            if !self.offline {
                let record = status::snapshot(self.last.as_ref(), false, None)?;
                self.tx
                    .send(Update {
                        generation: None,
                        record,
                    })
                    .await
                    .map_err(|_| io_error())?;
                self.offline = true;
            }
            match result {
                Err(e) if e.exit == 3 => sleep(Duration::from_secs(1)).await,
                other => return other,
            }
        }
    }
}

fn closed_pipe() -> bool {
    let mut fd = libc::pollfd {
        fd: libc::STDOUT_FILENO,
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: fd is one initialized pollfd for the duration of the call.
    unsafe { libc::poll(&mut fd, 1, 0) > 0 && fd.revents & (libc::POLLHUP | libc::POLLERR) != 0 }
}

pub async fn run(path: &Path, json: bool) -> Result<u8, Failure> {
    let (tx, mut rx) = mpsc::channel::<Update>(8);
    // A blocked write must not hold Rust's global stdout lock during exit.
    let fd = io::stdout()
        .as_fd()
        .try_clone_to_owned()
        .map_err(|_| io_error())?;
    let mut output = File::from(fd);
    let mut feed = Feed {
        confirmed: false,
        tx,
        last: None,
        offline: false,
    };
    let (done, mut writer) = oneshot::channel();
    std::thread::Builder::new()
        .name("status-output".into())
        .spawn(move || {
            let result = loop {
                let Some(update) = rx.blocking_recv() else {
                    break Ok(());
                };
                // Serialize before checking freshness so a slow render cannot
                // slip an invalidated row into the pipe.
                let mut bytes = Vec::new();
                if write_record(&mut bytes, update.record, json).is_err() {
                    break Err(io_error());
                }
                if update.generation.is_some_and(|g| !g.current()) {
                    continue;
                }
                match output.write_all(&bytes) {
                    Ok(()) => (),
                    Err(e) if e.kind() == io::ErrorKind::BrokenPipe => break Ok(()),
                    Err(_) => break Err(io_error()),
                }
            };
            let _ = done.send(result);
        })
        .map_err(|_| io_error())?;
    let mut check = interval(TICK);
    let result = {
        let read = feed.consume(path);
        tokio::pin!(read);
        loop {
            tokio::select! {
                biased;
                finished = &mut writer => return finished.map_err(|_| io_error())?.map(|_| 0),
                _ = check.tick() => if closed_pipe() { return Ok(0) },
                result = &mut read => break result,
            }
        }
    };
    drop(feed);
    writer.await.map_err(|_| io_error())??;
    result.map(|_| 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missed_heartbeat_or_wall_clock_jump_cancels_the_stream() {
        let delay = MAX_DELAY + Duration::from_secs(1);
        let tick = Instant::now();
        let wall = SystemTime::now();
        for previous in [
            (tick - delay, wall),
            (tick, wall - delay),
            (tick, wall + delay),
        ] {
            let generation = Generation::new(Arc::new(AtomicBool::new(false)));
            assert!(generation.current());
            *generation.heartbeat.lock().unwrap() = previous;
            assert!(!generation.current());
            assert!(generation.invalid.is_cancelled());
            *generation.heartbeat.lock().unwrap() = (Instant::now(), SystemTime::now());
            assert!(!generation.current());
        }
    }

    #[test]
    fn writer_observes_resume_before_the_async_reactor_runs() {
        let resumed = ResumeFlag::listen().unwrap();
        let queued = Generation::new(resumed.flag.clone());
        assert!(queued.current());
        // Raise synchronously on this test thread. No Tokio reactor is running.
        assert_eq!(unsafe { libc::raise(libc::SIGCONT) }, 0);
        assert!(!queued.current(), "discard any buffered current record");
    }
}
