//! One shell session: a PTY, its child process, and a headless terminal emulator that is fed
//! every output byte so the daemon always knows the real screen state.
//!
//! Output flows `PTY master -> pump thread -> (emulator, subscribers)`. Each subscriber has a
//! bounded queue; a client that stops reading therefore throttles only this session's shell
//! (the PTY fills up) and never grows daemon memory.

use std::{
    collections::HashMap,
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
        mpsc::SyncSender,
    },
    thread,
};

use alacritty_terminal::{
    event::{Event, EventListener},
    grid::Dimensions,
    term::{Config, Term},
    vte::ansi::Processor,
};
use rustix::termios::{Winsize, tcsetwinsize};
use trm_proto::{MAX_PTY_CHUNK, MAX_TERMINAL_DIMENSION, ProtocolError, ServerMessage, SessionId};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panicking pump or handler must not make the whole daemon unusable.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

type Subscriber = (u64, SyncSender<ServerMessage>);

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
    term: Mutex<Term<PtyReplies>>,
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
        lock(&self.term).resize(TermSize {
            cols: usize::from(cols),
            rows: usize::from(rows),
        });
        Ok(())
    }

    /// Starts delivering live output to `queue`. `Attached` is queued before any later output
    /// because the subscriber list is only extended after it is sent, under the same lock the
    /// pump takes to read it. Returns `false` if the connection is already gone.
    pub fn attach(&self, connection: u64, queue: SyncSender<ServerMessage>) -> bool {
        let mut subscribers = lock(&self.subscribers);
        if queue
            .send(ServerMessage::Attached { session: self.id })
            .is_err()
        {
            return false;
        }
        subscribers.retain(|(id, _)| *id != connection);
        subscribers.push((connection, queue));
        true
    }

    pub fn detach(&self, connection: u64) {
        lock(&self.subscribers).retain(|(id, _)| *id != connection);
    }

    /// Only the pump thread calls this. Sending happens outside the lock so a stalled client
    /// cannot block `attach`/`detach` from other connections.
    fn broadcast(&self, message: &ServerMessage) {
        let targets: Vec<Subscriber> = lock(&self.subscribers).clone();
        let dead: Vec<u64> = targets
            .iter()
            .filter(|(_, queue)| queue.send(message.clone()).is_err())
            .map(|(id, _)| *id)
            .collect();
        if !dead.is_empty() {
            lock(&self.subscribers).retain(|(id, _)| !dead.contains(id));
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
            Config::default(),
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
            term: Mutex::new(term),
            subscribers: Mutex::new(vec![(connection, queue)]),
        });
        lock(&self.map).insert(id, Arc::clone(&session));

        let pump = Pump {
            session: Arc::clone(&session),
            sessions: Arc::clone(self),
            reader,
            child,
            processor: Processor::default(),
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
    processor: Processor,
}

impl Pump {
    pub fn spawn(self) {
        thread::spawn(move || self.run());
    }

    fn run(mut self) {
        let id = self.session.id;
        let mut buf = vec![0u8; MAX_PTY_CHUNK];
        loop {
            match self.reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let chunk = &buf[..n];
                    {
                        let mut term = lock(&self.session.term);
                        self.processor.advance(&mut *term, chunk);
                    }
                    self.session.broadcast(&ServerMessage::PtyOutput {
                        session: id,
                        data: chunk.to_vec(),
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                // Linux reports "all slave ends closed" (the shell exited) as EIO.
                Err(e) if e.raw_os_error() == Some(rustix::io::Errno::IO.raw_os_error()) => break,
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
        self.session.broadcast(&ServerMessage::SessionExited {
            session: id,
            exit_code,
        });
    }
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
