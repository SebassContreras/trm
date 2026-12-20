//! One shell session: a PTY, its child process, and a headless terminal emulator that is fed
//! every output byte so the daemon always knows the real screen state.
//!
//! Output flows `PTY master -> pump thread -> (emulator, subscribers)`. The pump coalesces
//! output into 4-8 ms batches. Each subscriber has a bounded queue and the pump never waits on
//! it: a client whose queue is full is marked lagging, gets no further output, and is sent a
//! fresh `Snapshot` as soon as its queue has room. Daemon memory therefore stays bounded and a
//! stalled client cannot slow the shell, the emulator or any other client.

use std::{
    collections::HashMap,
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    os::fd::AsFd,
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
        mpsc::{SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

use alacritty_terminal::{
    event::{Event, EventListener},
    grid::Dimensions,
    term::{Config, Term},
    vte::ansi::Processor,
};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    termios::{Winsize, tcsetwinsize},
};
use trm_proto::{
    MAX_PTY_CHUNK, MAX_SNAPSHOT_LEN, MAX_TERMINAL_DIMENSION, ProtocolError, ServerMessage,
    SessionId,
};

use crate::snapshot;

/// Output arriving within this window of the first byte is sent as one batch.
const BATCH_WINDOW: Duration = Duration::from_millis(6);

/// How long the pump sleeps when the shell is silent before it retries lagging clients.
const IDLE_TICK: Duration = Duration::from_millis(100);

/// Scrollback kept by the daemon's emulator, and therefore restored on reattach.
const SCROLLBACK_LINES: usize = 10_000;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panicking pump or handler must not make the whole daemon unusable.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Subscriber {
    connection: u64,
    queue: SyncSender<ServerMessage>,
    /// Output was dropped for this client; it only receives a `Snapshot` until it catches up.
    lagging: bool,
}

/// The emulator, the batch counter and the parser state, always changed together.
struct Emulator {
    term: Term<PtyReplies>,
    processor: Processor,
    /// Number of the last output batch applied to `term`.
    seq: u64,
}

struct TermSize {
    cols: usize,
    rows: usize,
}

impl Dimensions for TermSize {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// Answers the terminal queries the emulator receives (cursor position, device attributes, ...)
/// by writing the reply to the PTY. The daemon is the only place that answers them; clients
/// must discard the replies of their own parsers or the shell would see every reply twice.
///
/// Titles, bells, clipboard and color-change events are presentation concerns and are ignored
/// here. OSC color queries and pixel-size queries are not answered yet.
#[derive(Clone)]
struct PtyReplies {
    writer: Arc<Mutex<File>>,
}

impl EventListener for PtyReplies {
    fn send_event(&self, event: Event) {
        if let Event::PtyWrite(reply) = event
            && let Err(e) = lock(&self.writer).write_all(reply.as_bytes())
        {
            eprintln!("trm-daemon: cannot write a terminal reply to the PTY: {e}");
        }
    }
}

pub struct Session {
    id: SessionId,
    writer: Arc<Mutex<File>>,
    emulator: Mutex<Emulator>,
    subscribers: Mutex<Vec<Subscriber>>,
}

impl Session {
    pub fn id(&self) -> SessionId {
        self.id
    }

    pub fn write_input(&self, data: &[u8]) -> Result<(), ProtocolError> {
        if data.len() > MAX_PTY_CHUNK {
            return Err(ProtocolError::PayloadTooLarge {
                len: data.len() as u64,
            });
        }
        lock(&self.writer)
            .write_all(data)
            .map_err(|_| ProtocolError::SessionClosed { session: self.id })
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), ProtocolError> {
        let winsize = winsize(cols, rows)?;
        tcsetwinsize(&*lock(&self.writer), winsize)
            .map_err(|_| ProtocolError::SessionClosed { session: self.id })?;
        lock(&self.emulator).term.resize(TermSize {
            cols: usize::from(cols),
            rows: usize::from(rows),
        });
        Ok(())
    }

    /// Subscribes `queue` to this session. The caller has already queued `Attached`. The
    /// subscriber starts lagging, so its first message is a `Snapshot` of the current state,
    /// sent now if the queue has room and by the pump otherwise.
    pub fn attach(&self, connection: u64, queue: SyncSender<ServerMessage>) {
        let mut emulator = lock(&self.emulator);
        let mut subscribers = lock(&self.subscribers);
        subscribers.retain(|s| s.connection != connection);
        subscribers.push(Subscriber {
            connection,
            queue,
            lagging: true,
        });
        self.resync_lagging(&mut emulator, &mut subscribers);
    }

    pub fn detach(&self, connection: u64) {
        lock(&self.subscribers).retain(|s| s.connection != connection);
    }

    /// Sends a `Snapshot` to every lagging subscriber whose queue has room. Called with the
    /// emulator locked, so the snapshot and the output that follows it never overlap or leave
    /// a gap.
    fn resync_lagging(&self, emulator: &mut Emulator, subscribers: &mut Vec<Subscriber>) {
        if !subscribers.iter().any(|s| s.lagging) {
            return;
        }
        let (cols, rows) = {
            let term = &emulator.term;
            (term.columns(), term.screen_lines())
        };
        let message = ServerMessage::Snapshot {
            session: self.id,
            seq: emulator.seq,
            cols: u16::try_from(cols).unwrap_or(u16::MAX),
            rows: u16::try_from(rows).unwrap_or(u16::MAX),
            data: snapshot::capture(
                &mut emulator.term,
                &mut emulator.processor,
                MAX_SNAPSHOT_LEN,
            ),
        };
        subscribers.retain_mut(|subscriber| {
            if !subscriber.lagging {
                return true;
            }
            match subscriber.queue.try_send(message.clone()) {
                Ok(()) => {
                    subscriber.lagging = false;
                    true
                }
                Err(TrySendError::Full(_)) => true,
                Err(TrySendError::Disconnected(_)) => false,
            }
        });
    }

    /// Never blocks: a subscriber with a full queue starts lagging instead.
    fn broadcast(subscribers: &mut Vec<Subscriber>, message: &ServerMessage) {
        subscribers.retain_mut(|subscriber| {
            if subscriber.lagging {
                return true;
            }
            match subscriber.queue.try_send(message.clone()) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    subscriber.lagging = true;
                    true
                }
                Err(TrySendError::Disconnected(_)) => false,
            }
        });
    }

    /// Applies one batch to the emulator and fans it out, atomically with respect to `attach`.
    fn apply_output(&self, data: &[u8]) {
        let mut emulator = lock(&self.emulator);
        let Emulator {
            term,
            processor,
            seq,
        } = &mut *emulator;
        processor.advance(term, data);
        *seq += 1;
        let message = ServerMessage::PtyOutput {
            session: self.id,
            seq: *seq,
            data: data.to_vec(),
        };
        let mut subscribers = lock(&self.subscribers);
        Self::broadcast(&mut subscribers, &message);
        self.resync_lagging(&mut emulator, &mut subscribers);
    }

    /// Gives lagging clients their `Snapshot` while the shell is silent.
    fn retry_lagging(&self) {
        let mut emulator = lock(&self.emulator);
        let mut subscribers = lock(&self.subscribers);
        self.resync_lagging(&mut emulator, &mut subscribers);
    }

    /// Final message to every client, delivered even if it has to wait for queue room.
    fn announce_exit(&self, exit_code: Option<i32>) {
        let message = ServerMessage::SessionExited {
            session: self.id,
            exit_code,
        };
        let targets: Vec<SyncSender<ServerMessage>> = lock(&self.subscribers)
            .iter()
            .map(|s| s.queue.clone())
            .collect();
        for queue in targets {
            // A client that is gone just means nobody is left to tell.
            let _ = queue.send(message.clone());
        }
    }
}

pub struct Sessions {
    next_id: AtomicU64,
    map: Mutex<HashMap<SessionId, Arc<Session>>>,
}

impl Sessions {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            next_id: AtomicU64::new(1),
            map: Mutex::new(HashMap::new()),
        })
    }

    pub fn get(&self, id: SessionId) -> Result<Arc<Session>, ProtocolError> {
        lock(&self.map)
            .get(&id)
            .cloned()
            .ok_or(ProtocolError::UnknownSession { session: id })
    }

    /// Ids of the live sessions, ascending.
    pub fn ids(&self) -> Vec<SessionId> {
        let mut ids: Vec<SessionId> = lock(&self.map).values().map(|s| s.id()).collect();
        ids.sort_by_key(|id| id.0);
        ids
    }

    /// Spawns the shell and subscribes the creating connection. The caller must queue
    /// `SessionCreated` and then call [`Pump::spawn`], so the client sees that reply before
    /// any output and misses none of it.
    pub fn create(
        self: &Arc<Self>,
        cols: u16,
        rows: u16,
        connection: u64,
        queue: SyncSender<ServerMessage>,
    ) -> Result<(Arc<Session>, Pump), ProtocolError> {
        let winsize = winsize(cols, rows)?;
        let (child, master) =
            spawn_shell(winsize).map_err(|e| ProtocolError::SessionStartFailed {
                reason: e.to_string(),
            })?;
        let reader = master
            .try_clone()
            .map_err(|e| ProtocolError::SessionStartFailed {
                reason: e.to_string(),
            })?;

        let id = SessionId(self.next_id.fetch_add(1, Ordering::Relaxed));
        let writer = Arc::new(Mutex::new(master));
        let term = Term::new(
            Config {
                scrolling_history: SCROLLBACK_LINES,
                ..Config::default()
            },
            &TermSize {
                cols: usize::from(cols),
                rows: usize::from(rows),
            },
            PtyReplies {
                writer: Arc::clone(&writer),
            },
        );
        let session = Arc::new(Session {
            id,
            writer,
            emulator: Mutex::new(Emulator {
                term,
                processor: Processor::default(),
                seq: 0,
            }),
            subscribers: Mutex::new(vec![Subscriber {
                connection,
                queue,
                lagging: false,
            }]),
        });
        lock(&self.map).insert(id, Arc::clone(&session));

        let pump = Pump {
            session: Arc::clone(&session),
            sessions: Arc::clone(self),
            reader,
            child,
        };
        Ok((session, pump))
    }

    fn remove(&self, id: SessionId) {
        lock(&self.map).remove(&id);
    }
}

/// Reads the PTY until the shell is gone, mirroring every byte into the emulator and the
/// subscribers.
pub struct Pump {
    session: Arc<Session>,
    sessions: Arc<Sessions>,
    reader: File,
    child: Child,
}

impl Pump {
    pub fn spawn(self) {
        thread::spawn(move || self.run());
    }

    fn run(mut self) {
        let id = self.session.id;
        let mut buf = vec![0u8; MAX_PTY_CHUNK];
        loop {
            match self.next_batch(&mut buf) {
                Ok(Batch::Data(len)) => self.session.apply_output(&buf[..len]),
                Ok(Batch::Idle) => self.session.retry_lagging(),
                Ok(Batch::Closed(len)) => {
                    if len > 0 {
                        self.session.apply_output(&buf[..len]);
                    }
                    break;
                }
                Err(e) => {
                    eprintln!("trm-daemon: reading the PTY of session {id:?} failed: {e}");
                    break;
                }
            }
        }

        let exit_code = match self.child.wait() {
            Ok(status) => status.code(),
            Err(e) => {
                eprintln!("trm-daemon: waiting for the shell of session {id:?} failed: {e}");
                None
            }
        };
        self.sessions.remove(id);
        self.session.announce_exit(exit_code);
    }

    /// Waits for output, then keeps reading for [`BATCH_WINDOW`] or until `buf` is full.
    fn next_batch(&mut self, buf: &mut [u8]) -> io::Result<Batch> {
        if !self.wait_readable(IDLE_TICK)? {
            return Ok(Batch::Idle);
        }
        let mut filled = 0;
        let deadline = Instant::now() + BATCH_WINDOW;
        loop {
            match self.reader.read(&mut buf[filled..]) {
                Ok(0) => return Ok(Batch::Closed(filled)),
                Ok(n) => filled += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                // Linux reports "all slave ends closed" (the shell exited) as EIO.
                Err(e) if e.raw_os_error() == Some(rustix::io::Errno::IO.raw_os_error()) => {
                    return Ok(Batch::Closed(filled));
                }
                Err(e) => return Err(e),
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if filled == buf.len() || remaining.is_zero() || !self.wait_readable(remaining)? {
                return Ok(Batch::Data(filled));
            }
        }
    }

    /// `true` if the PTY has data (or hung up) within `timeout`.
    fn wait_readable(&self, timeout: Duration) -> io::Result<bool> {
        let timeout = Timespec {
            tv_sec: i64::try_from(timeout.as_secs()).unwrap_or(i64::MAX),
            tv_nsec: i64::from(timeout.subsec_nanos()),
        };
        loop {
            let fd = self.reader.as_fd();
            let mut fds = [PollFd::new(&fd, PollFlags::IN)];
            match poll(&mut fds, Some(&timeout)) {
                Ok(ready) => return Ok(ready > 0),
                Err(rustix::io::Errno::INTR) => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
}

enum Batch {
    /// Output of this many bytes is ready to apply.
    Data(usize),
    /// Nothing arrived within the idle tick.
    Idle,
    /// The shell is gone; the last `len` bytes were read before it hung up.
    Closed(usize),
}

fn winsize(cols: u16, rows: u16) -> Result<Winsize, ProtocolError> {
    let valid = 1..=MAX_TERMINAL_DIMENSION;
    if !valid.contains(&cols) || !valid.contains(&rows) {
        return Err(ProtocolError::InvalidSize { cols, rows });
    }
    Ok(Winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    })
}

/// Starts `$SHELL -l` (or `/bin/sh -l`) as the leader of a new session whose controlling
/// terminal is a fresh PTY. Returns the child and the PTY master.
fn spawn_shell(winsize: Winsize) -> io::Result<(Child, File)> {
    let pty = rustix_openpty::openpty(None, Some(&winsize))?;
    let mut command = Command::new(login_shell());
    command
        .arg("-l")
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .stdin(Stdio::from(pty.user.try_clone()?))
        .stdout(Stdio::from(pty.user.try_clone()?))
        .stderr(Stdio::from(pty.user));
    // `wsl.exe -e` does not export a locale; without one, UTF-8 output is garbled.
    if std::env::var_os("LANG").is_none() && std::env::var_os("LC_ALL").is_none() {
        command.env("LANG", "C.UTF-8");
    }
    if let Some(home) = std::env::var_os("HOME") {
        command.current_dir(home);
    }
    // SAFETY: the closure only makes the async-signal-safe `setsid` and `ioctl` syscalls
    // between fork and exec, and allocates nothing.
    unsafe {
        command.pre_exec(|| {
            rustix::process::setsid()?;
            rustix::process::ioctl_tiocsctty(rustix::stdio::stdin())?;
            Ok(())
        });
    }
    let child = command.spawn()?;
    // `command` owns the parent's copies of the slave side. They must be closed now, or the
    // master would never report that the shell exited.
    drop(command);
    Ok((child, File::from(pty.controller)))
}

/// `$SHELL`, else the shell recorded for the current user in `/etc/passwd`, else `/bin/sh`.
/// `wsl.exe -e` does not set `SHELL`, so the passwd entry is the normal source here.
fn login_shell() -> OsString {
    if let Some(shell) = std::env::var_os("SHELL").filter(|shell| !shell.is_empty()) {
        return shell;
    }
    match std::fs::read_to_string("/etc/passwd") {
        Ok(passwd) => {
            let uid = rustix::process::getuid().as_raw().to_string();
            passwd_shell(&passwd, &uid).map_or_else(|| "/bin/sh".into(), OsString::from)
        }
        Err(e) => {
            eprintln!("trm-daemon: cannot read /etc/passwd ({e}); using /bin/sh");
            "/bin/sh".into()
        }
    }
}

fn passwd_shell<'a>(passwd: &'a str, uid: &str) -> Option<&'a str> {
    passwd.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        match (fields.get(2), fields.get(6)) {
            (Some(found), Some(shell)) if *found == uid && !shell.is_empty() => Some(*shell),
            _ => None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::passwd_shell;

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/bash\n\
        daemon:x:1:1:daemon:/usr/sbin:/usr/sbin/nologin\n\
        sebac:x:1000:1000:S,,,:/home/sebac:/usr/bin/zsh\n\
        broken:x:2000\n\
        noshell:x:3000:3000::/home/noshell:\n";

    #[test]
    fn finds_the_shell_of_a_uid() {
        assert_eq!(passwd_shell(PASSWD, "0"), Some("/bin/bash"));
        assert_eq!(passwd_shell(PASSWD, "1000"), Some("/usr/bin/zsh"));
    }

    #[test]
    fn ignores_missing_malformed_and_empty_entries() {
        assert_eq!(passwd_shell(PASSWD, "4242"), None);
        assert_eq!(passwd_shell(PASSWD, "2000"), None);
        assert_eq!(passwd_shell(PASSWD, "3000"), None);
    }
}
