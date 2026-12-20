use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use crate::{
    error::ConnectError,
    paths::{ensure_private_parent, lock_path, log_path},
    session::leave_pane,
};

const START_TIMEOUT: Duration = Duration::from_secs(5);
const START_POLL: Duration = Duration::from_millis(20);
const CHUNK: usize = 64 * 1024;

/// Bridges stdin/stdout to the daemon socket, starting the daemon first if nobody listens.
/// stdout carries protocol frames only; everything else goes to stderr.
pub fn connect(socket: &Path, daemon_exe: &Path) -> Result<(), ConnectError> {
    let stream = connect_or_start(socket, daemon_exe)?;
    bridge(stream)
}

fn connect_or_start(socket: &Path, daemon_exe: &Path) -> Result<UnixStream, ConnectError> {
    match try_connect(socket)? {
        Some(stream) => return Ok(stream),
        None => ensure_private_parent(socket).map(drop)?,
    }

    // Serialize starters: concurrent clients must never launch two daemons.
    let lock_file = lock_path(socket);
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_file)
        .map_err(|source| ConnectError::Lock {
            path: lock_file.clone(),
            source,
        })?;
    lock.lock().map_err(|source| ConnectError::Lock {
        path: lock_file,
        source,
    })?;

    if let Some(stream) = try_connect(socket)? {
        return Ok(stream);
    }
    start_daemon(socket, daemon_exe)
}

/// `Ok(None)` means "nobody is listening"; any other failure is reported.
fn try_connect(socket: &Path) -> Result<Option<UnixStream>, ConnectError> {
    match UnixStream::connect(socket) {
        Ok(stream) => Ok(Some(stream)),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(None)
        }
        Err(source) => Err(ConnectError::Socket {
            path: socket.to_path_buf(),
            source,
        }),
    }
}

fn start_daemon(socket: &Path, daemon_exe: &Path) -> Result<UnixStream, ConnectError> {
    let log = open_log(socket)?;
    let mut command = Command::new(daemon_exe);
    leave_pane(&mut command);
    let mut child = command
        .arg("serve")
        .arg("--socket")
        .arg(socket)
        .arg("--detach")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log))
        .spawn()
        .map_err(|source| ConnectError::Spawn {
            exe: daemon_exe.to_path_buf(),
            source,
        })?;

    let deadline = Instant::now() + START_TIMEOUT;
    while Instant::now() < deadline {
        if let Some(stream) = try_connect(socket)? {
            return Ok(stream);
        }
        if let Some(status) = child.try_wait().map_err(ConnectError::Bridge)? {
            return Err(ConnectError::DaemonExited(status));
        }
        thread::sleep(START_POLL);
    }
    Err(ConnectError::StartTimeout(socket.to_path_buf()))
}

fn open_log(socket: &Path) -> Result<File, ConnectError> {
    let path: PathBuf = log_path(socket);
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|source| ConnectError::Socket { path, source })
}

fn bridge(stream: UnixStream) -> Result<(), ConnectError> {
    let mut to_daemon = stream.try_clone()?;
    let stdin_pump = thread::spawn(move || -> io::Result<()> {
        io::copy(&mut io::stdin().lock(), &mut to_daemon)?;
        // Tell the daemon this client is done; it closes its side and ends our other loop.
        to_daemon.shutdown(Shutdown::Write)
    });

    // Rust's stdout is line-buffered, so flush after every chunk or partial frames would stall.
    let mut from_daemon = stream;
    let mut stdout = io::stdout().lock();
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = match from_daemon.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        stdout.write_all(&buf[..n])?;
        stdout.flush()?;
    }

    // The daemon closed first. Only join the stdin thread if it already finished;
    // otherwise it is blocked reading stdin and the process exit will end it.
    if stdin_pump.is_finished() {
        stdin_pump.join().map_err(|_| ConnectError::BridgePanic)??;
    }
    Ok(())
}
