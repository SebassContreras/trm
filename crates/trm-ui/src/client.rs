//! Connection to `trm-daemon` and the UI-side terminal model.
//!
//! One thread reads daemon frames and feeds them into a local `alacritty_terminal`; another
//! writes the user's input. The view only ever reads the shared model.

use std::{
    io::BufReader,
    process::{ChildStdin, ChildStdout},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    },
    thread,
};

use alacritty_terminal::{
    event::{Event, EventListener},
    grid::Dimensions,
    term::{Config, Term},
    vte::ansi::Processor,
};
use trm_proto::{
    ClientMessage, FrameError, PROTOCOL_VERSION, ServerMessage, SessionId, read_frame, write_frame,
};

use crate::transport::{StdioTransport, TransportError};

const INPUT_QUEUE: usize = 1024;

/// Well under the daemon's per-message limit, so a large paste is never rejected.
const PASTE_CHUNK: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Connecting,
    Running(SessionId),
    Exited(Option<i32>),
    Failed(String),
}

/// Terminal replies are the daemon's job. If this parser answered cursor-position or
/// device-attribute queries too, the shell would receive every reply twice. All other
/// events (title, bell, clipboard) are not handled yet.
pub struct Silent;

impl EventListener for Silent {
    fn send_event(&self, _event: Event) {}
}

struct GridSize {
    cols: usize,
    rows: usize,
}

impl Dimensions for GridSize {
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

pub struct Model {
    pub term: Term<Silent>,
    pub status: Status,
    pub cols: u16,
    pub rows: u16,
}

enum Command {
    Input(Vec<u8>),
    Resize { cols: u16, rows: u16 },
}

#[derive(Debug, thiserror::Error)]
enum ClientError {
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error("the daemon refused the request: {0}")]
    Daemon(#[from] trm_proto::ProtocolError),
    #[error("the connection closed unexpectedly")]
    Closed,
    #[error("unexpected message from the daemon: {0:?}")]
    Unexpected(ServerMessage),
}

#[derive(Clone)]
pub struct Handle {
    model: Arc<Mutex<Model>>,
    dirty: Arc<AtomicBool>,
    commands: SyncSender<Command>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Handle {
    /// Connects through `wsl.exe` on a background thread and returns immediately.
    pub fn start(daemon_path: String, cols: u16, rows: u16) -> Self {
        let term = Term::new(
            Config::default(),
            &GridSize {
                cols: usize::from(cols),
                rows: usize::from(rows),
            },
            Silent,
        );
        let model = Arc::new(Mutex::new(Model {
            term,
            status: Status::Connecting,
            cols,
            rows,
        }));
        let dirty = Arc::new(AtomicBool::new(true));
        let (commands, inbox) = sync_channel(INPUT_QUEUE);
        let handle = Self {
            model,
            dirty,
            commands,
        };

        let worker = handle.clone();
        thread::spawn(move || worker.run(&daemon_path, inbox));
        handle
    }

    pub fn read<R>(&self, f: impl FnOnce(&Model) -> R) -> R {
        f(&lock(&self.model))
    }

    /// True once per batch of changes; the view repaints only when it is.
    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }

    pub fn send_input(&self, bytes: Vec<u8>) {
        self.enqueue(Command::Input(bytes));
    }

    /// Sends pasted bytes in chunks the daemon accepts in one `PtyInput`.
    pub fn send_paste(&self, bytes: &[u8]) {
        for chunk in bytes.chunks(PASTE_CHUNK) {
            self.send_input(chunk.to_vec());
        }
    }

    /// Resizes the local terminal and tells the daemon. No-op if the size is unchanged.
    pub fn resize(&self, cols: u16, rows: u16) {
        {
            let mut model = lock(&self.model);
            if (model.cols, model.rows) == (cols, rows) {
                return;
            }
            model.cols = cols;
            model.rows = rows;
            model.term.resize(GridSize {
                cols: usize::from(cols),
                rows: usize::from(rows),
            });
        }
        self.dirty.store(true, Ordering::Release);
        self.enqueue(Command::Resize { cols, rows });
    }

    fn enqueue(&self, command: Command) {
        match self.commands.try_send(command) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.fail("input queue is full: the daemon is not reading".to_owned());
            }
            // The worker already ended and recorded why in the status.
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    fn fail(&self, message: String) {
        lock(&self.model).status = Status::Failed(message);
        self.dirty.store(true, Ordering::Release);
    }

    fn run(&self, daemon_path: &str, inbox: Receiver<Command>) {
        let transport = match StdioTransport::spawn_wsl(daemon_path) {
            Ok(transport) => transport,
            Err(e) => return self.fail(e.to_string()),
        };
        let StdioTransport {
            stdin,
            mut stdout,
            mut guard,
        } = transport;
        if let Err(e) = self.drive(stdin, &mut stdout, inbox) {
            let stderr = guard.stop_and_collect_stderr();
            let message = if stderr.is_empty() {
                e.to_string()
            } else {
                format!("{e} (wsl: {stderr})")
            };
            self.fail(message);
        }
    }

    fn drive(
        &self,
        mut stdin: ChildStdin,
        stdout: &mut ChildStdout,
        inbox: Receiver<Command>,
    ) -> Result<(), ClientError> {
        let mut reader = BufReader::new(stdout);
        let (cols, rows) = self.read(|m| (m.cols, m.rows));

        write_frame(
            &mut stdin,
            &ClientMessage::Hello {
                version: PROTOCOL_VERSION,
            },
        )?;
        match read_message(&mut reader)? {
            ServerMessage::Hello { .. } => {}
            ServerMessage::Error(e) => return Err(e.into()),
            other => return Err(ClientError::Unexpected(other)),
        }
        // Reattach to a session that outlived the previous window; otherwise start a shell.
        write_frame(&mut stdin, &ClientMessage::ListSessions)?;
        let existing = match read_message(&mut reader)? {
            ServerMessage::Sessions { sessions } => sessions.first().copied(),
            ServerMessage::Error(e) => return Err(e.into()),
            other => return Err(ClientError::Unexpected(other)),
        };
        let session = if let Some(session) = existing {
            // Resize first so the `Snapshot` that answers `Attach` already has this window's size.
            write_frame(
                &mut stdin,
                &ClientMessage::Resize {
                    session,
                    cols,
                    rows,
                },
            )?;
            write_frame(&mut stdin, &ClientMessage::Attach { session })?;
            match read_message(&mut reader)? {
                ServerMessage::Attached { session } => session,
                ServerMessage::Error(e) => return Err(e.into()),
                other => return Err(ClientError::Unexpected(other)),
            }
        } else {
            write_frame(&mut stdin, &ClientMessage::CreateSession { cols, rows })?;
            match read_message(&mut reader)? {
                ServerMessage::SessionCreated { session } => session,
                ServerMessage::Error(e) => return Err(e.into()),
                other => return Err(ClientError::Unexpected(other)),
            }
        };
        lock(&self.model).status = Status::Running(session);
        self.dirty.store(true, Ordering::Release);

        thread::spawn(move || write_commands(stdin, session, &inbox));

        let mut processor: Processor = Processor::default();
        loop {
            match read_message(&mut reader)? {
                ServerMessage::PtyOutput { data, .. } => {
                    processor.advance(&mut lock(&self.model).term, &data);
                    self.dirty.store(true, Ordering::Release);
                }
                // A full state transfer: the data starts with a terminal reset.
                ServerMessage::Snapshot {
                    cols, rows, data, ..
                } => {
                    let mut model = lock(&self.model);
                    model.term.resize(GridSize {
                        cols: usize::from(cols),
                        rows: usize::from(rows),
                    });
                    processor.advance(&mut model.term, &data);
                    self.dirty.store(true, Ordering::Release);
                }
                ServerMessage::SessionExited { exit_code, .. } => {
                    lock(&self.model).status = Status::Exited(exit_code);
                    self.dirty.store(true, Ordering::Release);
                    return Ok(());
                }
                ServerMessage::Error(e) => return Err(e.into()),
                _ => {}
            }
        }
    }
}

fn read_message(reader: &mut impl std::io::Read) -> Result<ServerMessage, ClientError> {
    read_frame::<ServerMessage, _>(reader)?.ok_or(ClientError::Closed)
}

/// Sole writer of input frames. Ends when the UI drops its handle or the pipe breaks; the
/// reader thread notices a broken pipe on its own and reports it.
fn write_commands(mut stdin: impl std::io::Write, session: SessionId, inbox: &Receiver<Command>) {
    for command in inbox {
        let message = match command {
            Command::Input(data) => ClientMessage::PtyInput { session, data },
            Command::Resize { cols, rows } => ClientMessage::Resize {
                session,
                cols,
                rows,
            },
        };
        if write_frame(&mut stdin, &message).is_err() {
            return;
        }
    }
}
