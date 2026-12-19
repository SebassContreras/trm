//! Slice 0 E2E: real `trm-daemon` binary, real Unix socket, real `connect` stdio bridge.

use std::{
    error::Error,
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use tempfile::TempDir;
use trm_proto::{
    ClientMessage, FrameError, PROTOCOL_VERSION, ProtocolError, ServerMessage, read_frame,
    write_frame,
};

type TestResult = Result<(), Box<dyn Error>>;

const TIMEOUT: Duration = Duration::from_secs(10);
const BIN: &str = env!("CARGO_BIN_EXE_trm-daemon");

/// Owns the temp dir and kills every daemon started through it, even when a test fails.
struct Fixture {
    socket: PathBuf,
    daemon_pids: Vec<u32>,
    dir: TempDir,
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let socket = dir.path().join("state/daemon.sock");
        Ok(Self {
            socket,
            daemon_pids: Vec::new(),
            dir,
        })
    }

    fn client(&self) -> Result<Client, Box<dyn Error>> {
        Client::spawn(&self.socket)
    }

    /// Performs the handshake and records the daemon pid for cleanup.
    fn hello(&mut self, client: &mut Client) -> Result<u32, Box<dyn Error>> {
        client.send(&ClientMessage::Hello {
            version: PROTOCOL_VERSION,
        })?;
        match client.recv()? {
            ServerMessage::Hello {
                version,
                daemon_pid,
            } if version == PROTOCOL_VERSION => {
                self.daemon_pids.push(daemon_pid);
                Ok(daemon_pid)
            }
            other => Err(format!("expected Hello, got {other:?}").into()),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for pid in &self.daemon_pids {
            if let Some(pid) = to_pid(*pid) {
                // The daemon may already be gone (tests that kill it on purpose).
                let _gone_is_fine = kill_process(pid, Signal::KILL);
            }
        }
        let _ = &self.dir;
    }
}

struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    frames: Receiver<Result<Option<ServerMessage>, FrameError>>,
}

impl Client {
    fn spawn(socket: &Path) -> Result<Self, Box<dyn Error>> {
        let mut child = Command::new(BIN)
            .args(["connect", "--socket"])
            .arg(socket)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdin = child.stdin.take();
        let mut stdout = child.stdout.take().ok_or("stdout was not piped")?;
        let (tx, frames) = mpsc::channel();
        thread::spawn(move || {
            loop {
                let frame = read_frame::<ServerMessage, _>(&mut stdout);
                let last = !matches!(frame, Ok(Some(_)));
                if tx.send(frame).is_err() || last {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            stdin,
            frames,
        })
    }

    fn send(&mut self, message: &ClientMessage) -> Result<(), Box<dyn Error>> {
        let stdin = self.stdin.as_mut().ok_or("stdin already closed")?;
        write_frame(stdin, message)?;
        Ok(())
    }

    fn recv(&self) -> Result<ServerMessage, Box<dyn Error>> {
        match self.frames.recv_timeout(TIMEOUT)? {
            Ok(Some(message)) => Ok(message),
            Ok(None) => Err("connection closed before a reply arrived".into()),
            Err(e) => Err(e.into()),
        }
    }

    fn close_stdin(&mut self) {
        self.stdin = None;
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn to_pid(pid: u32) -> Option<Pid> {
    Pid::from_raw(i32::try_from(pid).ok()?)
}

fn is_alive(pid: u32) -> bool {
    to_pid(pid).is_some_and(|p| test_kill_process(p).is_ok())
}

fn wait_until_dead(pid: u32) -> TestResult {
    let deadline = Instant::now() + TIMEOUT;
    while is_alive(pid) {
        if Instant::now() > deadline {
            return Err(format!("daemon {pid} did not exit").into());
        }
        thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

#[test]
fn handshake_and_ping_work_through_the_connect_bridge() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut client = fx.client()?;
    let pid = fx.hello(&mut client)?;
    assert!(is_alive(pid));

    for seq in [1, 2, u64::MAX] {
        client.send(&ClientMessage::Ping { seq })?;
        assert_eq!(client.recv()?, ServerMessage::Pong { seq });
    }
    Ok(())
}

#[test]
fn mismatched_protocol_version_gets_a_typed_error() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut client = fx.client()?;
    let wrong = PROTOCOL_VERSION + 1;
    client.send(&ClientMessage::Hello { version: wrong })?;
    assert_eq!(
        client.recv()?,
        ServerMessage::Error(ProtocolError::VersionMismatch {
            server: PROTOCOL_VERSION,
            client: wrong
        })
    );

    // The daemon must still be usable by a compatible client afterwards.
    let mut good = fx.client()?;
    fx.hello(&mut good)?;
    Ok(())
}

#[test]
fn first_message_must_be_hello() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut client = fx.client()?;
    client.send(&ClientMessage::Ping { seq: 1 })?;
    assert_eq!(
        client.recv()?,
        ServerMessage::Error(ProtocolError::HandshakeRequired)
    );

    let mut good = fx.client()?;
    fx.hello(&mut good)?;
    Ok(())
}

#[test]
fn concurrent_connects_start_exactly_one_daemon() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut clients = (0..16)
        .map(|_| fx.client())
        .collect::<Result<Vec<_>, _>>()?;
    let mut pids = Vec::new();
    for client in &mut clients {
        pids.push(fx.hello(client)?);
    }
    pids.dedup();
    assert_eq!(pids.len(), 1, "expected a single daemon, saw pids {pids:?}");
    Ok(())
}

#[test]
fn daemon_outlives_its_clients() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut first = fx.client()?;
    let pid = fx.hello(&mut first)?;

    first.close_stdin();
    drop(first);
    thread::sleep(Duration::from_millis(200));
    assert!(is_alive(pid), "daemon died with its first client");

    let mut second = fx.client()?;
    assert_eq!(
        fx.hello(&mut second)?,
        pid,
        "a new client must reach the same daemon"
    );
    Ok(())
}

#[test]
fn stale_socket_from_a_dead_daemon_is_replaced() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut first = fx.client()?;
    let old_pid = fx.hello(&mut first)?;
    drop(first);

    let pid = to_pid(old_pid).ok_or("invalid pid")?;
    kill_process(pid, Signal::KILL)?;
    wait_until_dead(old_pid)?;
    assert!(
        fx.socket.exists(),
        "test needs the stale socket file to remain"
    );

    let mut second = fx.client()?;
    let new_pid = fx.hello(&mut second)?;
    assert_ne!(new_pid, old_pid);
    Ok(())
}

#[test]
fn state_directory_and_socket_are_private() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut client = fx.client()?;
    fx.hello(&mut client)?;

    let dir = fx.socket.parent().ok_or("socket has no parent")?;
    assert_eq!(fs::metadata(dir)?.mode() & 0o777, 0o700);
    assert_eq!(fs::metadata(&fx.socket)?.mode() & 0o777, 0o600);
    Ok(())
}

#[test]
fn connect_refuses_a_state_directory_open_to_others() -> TestResult {
    let fx = Fixture::new()?;
    let dir = fx.socket.parent().ok_or("socket has no parent")?;
    fs::create_dir(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o755))?;

    let output = Command::new(BIN)
        .args(["connect", "--socket"])
        .arg(&fx.socket)
        .stdin(Stdio::null())
        .output()?;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty(), "stdout must stay protocol-only");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("must not be accessible by group or others"),
        "{stderr}"
    );
    assert!(!fx.socket.exists());
    Ok(())
}

#[test]
fn concurrent_connects_after_a_daemon_died_start_exactly_one_new_daemon() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut first = fx.client()?;
    let old_pid = fx.hello(&mut first)?;
    drop(first);
    kill_process(to_pid(old_pid).ok_or("invalid pid")?, Signal::KILL)?;
    wait_until_dead(old_pid)?;
    assert!(
        fx.socket.exists(),
        "test needs the stale socket file to remain"
    );

    let mut clients = (0..16)
        .map(|_| fx.client())
        .collect::<Result<Vec<_>, _>>()?;
    let mut pids = Vec::new();
    for client in &mut clients {
        pids.push(fx.hello(client)?);
    }
    pids.dedup();
    assert_eq!(
        pids.len(),
        1,
        "expected a single new daemon, saw pids {pids:?}"
    );
    assert_ne!(pids[0], old_pid);
    Ok(())
}
