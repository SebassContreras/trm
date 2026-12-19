use std::{
    fs,
    io::{self, BufReader},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::Path,
    thread,
};

use trm_proto::{
    ClientMessage, PROTOCOL_VERSION, ProtocolError, ServerMessage, read_frame, write_frame,
};

use crate::{
    error::{ConnectionError, ServeError},
    paths::ensure_private_parent,
};

/// Binds the daemon socket and serves clients until the process is killed.
/// With `detach`, first leaves the caller's session so the daemon outlives it.
pub fn serve(socket: &Path, detach: bool) -> Result<(), ServeError> {
    if detach {
        rustix::process::setsid().map_err(ServeError::Detach)?;
    }
    let listener = bind(socket)?;
    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                thread::spawn(move || {
                    if let Err(e) = handle_connection(stream) {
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

fn handle_connection(stream: UnixStream) -> Result<(), ConnectionError> {
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);

    match read_frame::<ClientMessage, _>(&mut reader)? {
        None => return Ok(()),
        Some(ClientMessage::Hello { version }) if version == PROTOCOL_VERSION => {
            write_frame(
                &mut writer,
                &ServerMessage::Hello {
                    version: PROTOCOL_VERSION,
                    daemon_pid: std::process::id(),
                },
            )?;
        }
        Some(ClientMessage::Hello { version }) => {
            let error = ProtocolError::VersionMismatch {
                server: PROTOCOL_VERSION,
                client: version,
            };
            write_frame(&mut writer, &ServerMessage::Error(error))?;
            return Ok(());
        }
        Some(_) => {
            write_frame(
                &mut writer,
                &ServerMessage::Error(ProtocolError::HandshakeRequired),
            )?;
            return Ok(());
        }
    }

    while let Some(message) = read_frame::<ClientMessage, _>(&mut reader)? {
        let reply = match message {
            ClientMessage::Ping { seq } => ServerMessage::Pong { seq },
            ClientMessage::Hello { .. } => ServerMessage::Error(ProtocolError::UnexpectedMessage),
        };
        write_frame(&mut writer, &reply)?;
    }
    Ok(())
}
