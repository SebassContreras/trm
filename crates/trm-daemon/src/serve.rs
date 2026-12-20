use std::{
    fs,
    io::{self, BufReader},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread,
};

use trm_proto::{
    ClientMessage, FrameError, PROTOCOL_VERSION, ProtocolError, ServerMessage, read_frame,
    write_frame,
};

use crate::{
    error::{ConnectionError, ServeError},
    paths::ensure_private_parent,
    session::{Session, Sessions},
};

/// Messages queued per connection before producers (PTY pumps) must wait for the client.
const OUTBOUND_QUEUE: usize = 64;

static NEXT_CONNECTION: AtomicU64 = AtomicU64::new(1);

/// Binds the daemon socket and serves clients until the process is killed.
/// With `detach`, first leaves the caller's session so the daemon outlives it.
pub fn serve(socket: &Path, detach: bool) -> Result<(), ServeError> {
    if detach {
        rustix::process::setsid().map_err(ServeError::Detach)?;
    }
    let listener = bind(socket)?;
    let sessions = Sessions::new();
    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                let sessions = Arc::clone(&sessions);
                thread::spawn(move || {
                    if let Err(e) = handle_connection(stream, &sessions) {
                        eprintln!("trm-daemon: connection ended with error: {e}");
                    }
                });
            }
            Err(e) => eprintln!("trm-daemon: accept failed: {e}"),
        }
    }
    Ok(())
}

fn bind(socket: &Path) -> Result<UnixListener, ServeError> {
    let io_err = |source| ServeError::Io {
        path: socket.to_path_buf(),
        source,
    };
    ensure_private_parent(socket)?;

    match UnixStream::connect(socket) {
        Ok(_) => return Err(ServeError::AlreadyRunning(socket.to_path_buf())),
        // Nobody is listening: either no socket yet or a stale file from a dead daemon.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
            fs::remove_file(socket).map_err(io_err)?;
        }
        Err(e) => return Err(io_err(e)),
    }

    let listener = UnixListener::bind(socket).map_err(io_err)?;
    fs::set_permissions(socket, fs::Permissions::from_mode(0o600)).map_err(io_err)?;
    Ok(listener)
}

fn handle_connection(stream: UnixStream, sessions: &Arc<Sessions>) -> Result<(), ConnectionError> {
    let connection = NEXT_CONNECTION.fetch_add(1, Ordering::Relaxed);
    let write_half = stream.try_clone()?;
    let (queue, outbound) = sync_channel::<ServerMessage>(OUTBOUND_QUEUE);
    let writer = thread::spawn(move || write_loop(write_half, &outbound));

    let mut attached: Vec<Arc<Session>> = Vec::new();
    let served = serve_requests(
        BufReader::new(stream),
        sessions,
        connection,
        &queue,
        &mut attached,
    );

    // Sessions outlive their clients: just stop delivering to this connection.
    for session in &attached {
        session.detach(connection);
    }
    drop(queue);
    let written = writer.join().map_err(|_| ConnectionError::WriterPanic)?;
    match served {
        Err(ConnectionError::ClientGone) => written,
        other => other.and(written),
    }
}

/// The only place that writes to the socket, so frames from different producers never
/// interleave.
fn write_loop(
    mut stream: UnixStream,
    outbound: &Receiver<ServerMessage>,
) -> Result<(), ConnectionError> {
    for message in outbound {
        match write_frame(&mut stream, &message) {
            Ok(()) => {}
            Err(FrameError::Io(e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
                ) =>
            {
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn send(queue: &SyncSender<ServerMessage>, message: ServerMessage) -> Result<(), ConnectionError> {
    queue.send(message).map_err(|_| ConnectionError::ClientGone)
}

fn serve_requests(
    mut reader: BufReader<UnixStream>,
    sessions: &Arc<Sessions>,
    connection: u64,
    queue: &SyncSender<ServerMessage>,
    attached: &mut Vec<Arc<Session>>,
) -> Result<(), ConnectionError> {
    match read_frame::<ClientMessage, _>(&mut reader)? {
        None => return Ok(()),
        Some(ClientMessage::Hello { version }) if version == PROTOCOL_VERSION => send(
            queue,
            ServerMessage::Hello {
                version: PROTOCOL_VERSION,
                daemon_pid: std::process::id(),
            },
        )?,
        Some(ClientMessage::Hello { version }) => {
            let error = ProtocolError::VersionMismatch {
                server: PROTOCOL_VERSION,
                client: version,
            };
            return send(queue, ServerMessage::Error(error));
        }
        Some(_) => {
            return send(
                queue,
                ServerMessage::Error(ProtocolError::HandshakeRequired),
            );
        }
    }

    while let Some(message) = read_frame::<ClientMessage, _>(&mut reader)? {
        match message {
            ClientMessage::Ping { seq } => send(queue, ServerMessage::Pong { seq })?,
            ClientMessage::Hello { .. } => {
                send(
                    queue,
                    ServerMessage::Error(ProtocolError::UnexpectedMessage),
                )?;
            }
            ClientMessage::ListSessions => send(
                queue,
                ServerMessage::Sessions {
                    sessions: sessions.ids(),
                },
            )?,
            ClientMessage::CreateSession { cols, rows } => {
                match sessions.create(cols, rows, connection, queue.clone()) {
                    Ok((session, pump)) => {
                        let created = send(
                            queue,
                            ServerMessage::SessionCreated {
                                session: session.id(),
                            },
                        );
                        // Start pumping even if the client just vanished: the session is
                        // daemon-owned and stays alive for the next client to attach.
                        pump.spawn();
                        attached.push(session);
                        created?;
                    }
                    Err(e) => send(queue, ServerMessage::Error(e))?,
                }
            }
            ClientMessage::Attach { session } => match sessions.get(session) {
                Ok(found) => {
                    // `Attached` goes first; the session then queues the `Snapshot` after it.
                    send(queue, ServerMessage::Attached { session })?;
                    found.attach(connection, queue.clone());
                    attached.retain(|s| s.id() != session);
                    attached.push(found);
                }
                Err(e) => send(queue, ServerMessage::Error(e))?,
            },
            ClientMessage::Detach { session } => {
                if let Some(index) = attached.iter().position(|s| s.id() == session) {
                    attached.remove(index).detach(connection);
                } else {
                    send(
                        queue,
                        ServerMessage::Error(ProtocolError::UnknownSession { session }),
                    )?;
                }
            }
            ClientMessage::PtyInput { session, data } => {
                if let Err(e) = sessions.get(session).and_then(|s| s.write_input(&data)) {
                    send(queue, ServerMessage::Error(e))?;
                }
            }
            ClientMessage::Resize {
                session,
                cols,
                rows,
            } => {
                if let Err(e) = sessions.get(session).and_then(|s| s.resize(cols, rows)) {
                    send(queue, ServerMessage::Error(e))?;
                }
            }
        }
    }
    Ok(())
}
