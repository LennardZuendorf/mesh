//! The dashboard only consumes the authenticated status feed. No Git or control requests.
mod view;

use crate::{brand, output::Failure, watch};
use crossterm::{
    cursor::Show,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    style::{Attribute, SetAttribute},
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{Terminal, backend::CrosstermBackend};
use std::{
    ffi::CStr,
    fs::{File, OpenOptions},
    io::{self, BufWriter, IsTerminal, Write},
    os::fd::{AsFd, AsRawFd},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use time::OffsetDateTime;
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::mpsc,
    time::interval,
};

pub(crate) async fn run(path: &Path) -> u8 {
    if !io::stdin().is_terminal()
        || !io::stdout().is_terminal()
        || std::env::var_os("TERM").is_some_and(|s| s == "dumb")
    {
        return Failure::input("An interactive terminal is required. For plain output use mesh status watch --runtime DIR.").report(false);
    }
    match session(path).await {
        Ok(code) => code,
        Err(err) if io::stderr().is_terminal() => {
            // stderr can be the same stalled PTY as stdout.
            if let Ok(mut stderr) = Output::open(io::stderr()) {
                let _ = writeln!(stderr, "mesh: {} {}", err.message, err.next);
            }
            err.exit
        }
        Err(err) => err.report(false),
    }
}

fn terminal_error(_: io::Error) -> Failure {
    Failure::new(
        1,
        "terminal_io",
        "Cannot use the terminal.",
        "Check the terminal or use mesh status watch --runtime DIR.",
    )
}

// Reopen the output device independently: changing O_NONBLOCK on a duplicate
// would also affect the caller's shell. Bound writes even if the PTY stops draining.
struct Output(File);

impl Output {
    fn open(tty: impl AsFd) -> io::Result<Self> {
        let mut name = [0; 1024];
        // SAFETY: name points to a writable buffer of the supplied size.
        let error = unsafe {
            libc::ttyname_r(
                tty.as_fd().as_raw_fd(),
                name.as_mut_ptr().cast(),
                name.len(),
            )
        };
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error));
        }
        let name = CStr::from_bytes_until_nul(&name).map_err(io::Error::other)?;
        let file = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_NOFOLLOW)
            .open(std::ffi::OsStr::from_bytes(name.to_bytes()))?;
        let original = File::from(tty.as_fd().try_clone_to_owned()?);
        if !file.is_terminal() || file.metadata()?.rdev() != original.metadata()?.rdev() {
            return Err(io::Error::other("terminal changed"));
        }
        Ok(Self(file))
    }
}
impl Write for Output {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let start = Instant::now();
        loop {
            match self.0.write(data) {
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        && start.elapsed() < Duration::from_millis(200) =>
                {
                    std::thread::sleep(Duration::from_millis(5))
                }
                result => return result,
            }
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

struct Screen(Output);
impl Screen {
    fn enter() -> io::Result<Self> {
        let output = Output::open(io::stdout())?;
        terminal::enable_raw_mode()?;
        let mut guard = Self(output);
        execute!(guard.0, EnterAlternateScreen)?;
        Ok(guard)
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
        let _ = execute!(
            self.0,
            SetAttribute(Attribute::Reset),
            Show,
            LeaveAlternateScreen
        );
    }
}

// Crossterm can wait for the rest of a partial escape sequence even after
// poll reports readiness. Isolate that blocking read from the signal handler
// and heartbeat. A single input thread lives for the CLI process, across stops.
fn keyboard() -> io::Result<mpsc::Receiver<io::Result<Event>>> {
    let (tx, rx) = mpsc::channel(32);
    std::thread::Builder::new()
        .name("mesh-input".into())
        .spawn(move || {
            loop {
                let input = event::read();
                let failed = input.is_err();
                if tx.blocking_send(input).is_err() || failed {
                    break;
                }
            }
        })?;
    Ok(rx)
}

fn hung_up() -> bool {
    let mut fd = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: 0,
        revents: 0,
    };
    // SAFETY: fd is an initialized pollfd and the timeout is zero.
    unsafe { libc::poll(&mut fd, 1, 0) > 0 && fd.revents & (libc::POLLHUP | libc::POLLERR) != 0 }
}

async fn session(path: &Path) -> Result<u8, Failure> {
    let mut interrupt = signal(SignalKind::interrupt()).map_err(terminal_error)?;
    let mut terminate = signal(SignalKind::terminate()).map_err(terminal_error)?;
    let mut quit = signal(SignalKind::quit()).map_err(terminal_error)?;
    let mut hangup = signal(SignalKind::hangup()).map_err(terminal_error)?;
    let mut suspend = signal(SignalKind::from_raw(libc::SIGTSTP)).map_err(terminal_error)?;
    let mut view = view::View::new(brand::color(), brand::unicode());
    let mut screen = Screen::enter().map_err(terminal_error)?;
    let mut keys = keyboard().map_err(terminal_error)?;
    // Preserve the selected role across suspend/resume and network reconnects.
    let role = meshed_client::StatusRole::for_explicit_runtime(path);
    loop {
        let backend = CrosstermBackend::new(BufWriter::new(&mut screen.0));
        let mut terminal = Terminal::new(backend).map_err(terminal_error)?;
        let (tx, mut rx) = mpsc::channel(8);
        let feed = watch::feed(path, role, tx);
        tokio::pin!(feed);
        let mut generation: Option<Arc<watch::Generation>> = None;
        let mut tick = interval(Duration::from_millis(40));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut dirty = true;
        let mut last_draw = Instant::now();
        'events: loop {
            tokio::select! {
                biased;
                _ = interrupt.recv() => return Ok(130),
                _ = terminate.recv() => return Ok(143),
                _ = quit.recv() => return Ok(131),
                _ = hangup.recv() => return Ok(129),
                _ = suspend.recv() => break,
                _ = tick.tick() => {
                    if hung_up() { return Ok(129); }
                    // Bound input bursts so a paste cannot starve the daemon or signals.
                    for _ in 0..32 {
                        let event = match keys.try_recv() {
                            Ok(result) => result.map_err(terminal_error)?,
                            Err(mpsc::error::TryRecvError::Empty) => break,
                            Err(_) => return Err(terminal_error(io::Error::other("keyboard stopped"))),
                        };
                        match event {
                            Event::Key(key) if key.kind != KeyEventKind::Release => {
                                match (key.code, key.modifiers.contains(KeyModifiers::CONTROL)) {
                                    (KeyCode::Char('q'), false) => return Ok(0),
                                    (KeyCode::Char('c'), true) => return Ok(130),
                                    (KeyCode::Char('z'), true) => {
                                        break 'events;
                                    }
                                    _ => view.key(key.code),
                                }
                                dirty = true;
                            }
                            Event::Resize(_, _) => dirty = true,
                            _ => (),
                        }
                    }
                    if generation.as_ref().is_some_and(|g| !g.current()) {
                        generation = None;
                        view.stale();
                        dirty = true;
                    }
                    if dirty || last_draw.elapsed() >= Duration::from_secs(1) {
                        terminal.draw(|frame| view.draw(frame, OffsetDateTime::now_utc())).map_err(terminal_error)?;
                        last_draw = Instant::now();
                        dirty = false;
                    }
                }
                result = &mut feed => return result.map(|()| 0),
                Some(update) = rx.recv() => {
                    if update.generation.as_ref().is_none_or(|g| g.current()) {
                        generation = update.generation;
                        // A fresh feed after suspension has no cache of its own.
                        // Retain the selected row until an authoritative snapshot arrives.
                        if generation.is_none() && update.record.data["sequence"].is_null() {
                            view.stale();
                        } else {
                            view.update(update.record.data);
                        }
                        dirty = true;
                    }
                }
            }
        }
        drop(terminal);
        drop(screen);
        view.stale();
        // Suspend only this client, with the original tty already restored.
        // SAFETY: raise targets this process, SIGSTOP is uncatchable.
        if unsafe { libc::raise(libc::SIGSTOP) } != 0 {
            return Err(terminal_error(io::Error::last_os_error()));
        }
        screen = Screen::enter().map_err(terminal_error)?;
    }
}
