//! Slice 4 E2E: the daemon follows `claude` and `agy` running in a pane and announces
//! `working -> waiting_approval -> done` over the real socket. The agents are small scripts
//! that print what the real terminal UIs print; the daemon, the PTY and the socket are real.

use std::{
    error::Error,
    fs,
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;
use trm_proto::{
    AgentKind, AgentStatus, ClientMessage, PROTOCOL_VERSION, ServerMessage, SessionId, read_frame,
    write_frame,
};

type TestResult = Result<(), Box<dyn Error>>;

const TIMEOUT: Duration = Duration::from_secs(30);
const BIN: &str = env!("CARGO_BIN_EXE_trm-daemon");

/// What an agent prints while it works and when it needs a decision.
const AGENT_SCRIPT: &str = "#!/bin/sh
echo '* Thinking... (esc to interrupt)'
sleep 1.5
printf 'Do you want to proceed?\\n> 1. Yes\\n  2. No\\n'
read answer
echo finished-$answer
";

struct Daemon {
    child: Child,
    socket: PathBuf,
    /// Kept so the directory outlives the daemon.
    _dir: TempDir,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        // Best effort: the daemon is ours and its temp dir goes away next.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    fn start() -> Result<Self, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin)?;
        for name in ["claude", "agy"] {
            let path = bin.join(name);
            fs::write(&path, AGENT_SCRIPT)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        }
        let socket = dir.path().join("state/daemon.sock");
        let mut command = Command::new(BIN);
        command
            .args(["serve", "--socket"])
            .arg(&socket)
            .env("HOME", dir.path())
            .env("SHELL", "/bin/sh")
            .env(
                "PATH",
                format!("{}:{}", bin.display(), std::env::var("PATH")?),
            )
            .stdin(Stdio::null());
        let child = command.spawn()?;
        Ok(Self {
            child,
            socket,
            _dir: dir,
        })
    }

    fn client(&self) -> Result<Client, Box<dyn Error>> {
        let deadline = Instant::now() + TIMEOUT;
        let stream = loop {
            match UnixStream::connect(&self.socket) {
                Ok(stream) => break stream,
                Err(e) if Instant::now() > deadline => return Err(e.into()),
                Err(_) => thread::sleep(Duration::from_millis(50)),
            }
        };
        Client::new(stream)
    }
}

struct Client {
    writer: UnixStream,
    messages: Receiver<ServerMessage>,
}

impl Client {
    fn new(stream: UnixStream) -> Result<Self, Box<dyn Error>> {
        let mut reader = stream.try_clone()?;
        let (tx, messages) = mpsc::channel();
        thread::spawn(move || {
            while let Ok(Some(message)) = read_frame::<ServerMessage, _>(&mut reader) {
                if tx.send(message).is_err() {
                    break;
                }
            }
        });
        let mut client = Self {
            writer: stream,
            messages,
        };
        client.send(&ClientMessage::Hello {
            version: PROTOCOL_VERSION,
        })?;
        Ok(client)
    }

    fn send(&mut self, message: &ClientMessage) -> TestResult {
        write_frame(&mut self.writer, message)?;
        Ok(())
    }

    /// The first message matching `pick`, within the timeout.
    fn wait_for<T>(&self, mut pick: impl FnMut(&ServerMessage) -> Option<T>) -> Result<T, String> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.messages.recv_timeout(left) {
                Ok(message) => {
                    if let Some(found) = pick(&message) {
                        return Ok(found);
                    }
                }
                Err(RecvTimeoutError::Timeout) => return Err("timed out".to_owned()),
                Err(RecvTimeoutError::Disconnected) => return Err("connection closed".to_owned()),
            }
        }
    }

    fn create_session(&mut self) -> Result<SessionId, Box<dyn Error>> {
        self.send(&ClientMessage::CreateSession {
            cols: 100,
            rows: 30,
        })?;
        Ok(self.wait_for(|m| match m {
            ServerMessage::SessionCreated { session } => Some(*session),
            _ => None,
        })?)
    }

    fn type_line(&mut self, session: SessionId, line: &str) -> TestResult {
        self.send(&ClientMessage::PtyInput {
            session,
            data: format!("{line}\n").into_bytes(),
        })
    }

    /// Waits for the next announcement of `status`, ignoring `Idle` blips, which show up
    /// while an agent has started but has not drawn anything yet.
    fn next_status(&self, session: SessionId) -> Result<(AgentKind, AgentStatus), String> {
        self.wait_for(|m| match m {
            ServerMessage::AgentStatus {
                session: s,
                agent,
                status,
            } if *s == session && *status != AgentStatus::Idle => Some((*agent, *status)),
            _ => None,
        })
    }
}

fn follows(binary: &str, kind: AgentKind) -> TestResult {
    let daemon = Daemon::start()?;
    let mut client = daemon.client()?;
    let session = client.create_session()?;

    client.type_line(session, binary)?;
    assert_eq!(client.next_status(session)?, (kind, AgentStatus::Working));
    assert_eq!(
        client.next_status(session)?,
        (kind, AgentStatus::WaitingApproval)
    );

    // A client that attaches while the agent waits is told so right away.
    let mut late = daemon.client()?;
    late.send(&ClientMessage::Attach { session })?;
    assert_eq!(
        late.next_status(session)?,
        (kind, AgentStatus::WaitingApproval)
    );

    client.type_line(session, "1")?;
    assert_eq!(client.next_status(session)?, (kind, AgentStatus::Done));
    Ok(())
}

#[test]
fn claude_is_followed_from_working_to_done() -> TestResult {
    follows("claude", AgentKind::Claude)
}

#[test]
fn agy_is_followed_from_working_to_done() -> TestResult {
    follows("agy", AgentKind::Agy)
}

#[test]
fn ordinary_programs_raise_no_agent_events() -> TestResult {
    let daemon = Daemon::start()?;
    let mut client = daemon.client()?;
    let session = client.create_session()?;

    // Mentioning an agent's name is not running it.
    client.type_line(session, "sleep 1; echo claude agy; echo marker-$((1+2))")?;
    let mut seen = String::new();
    let mut events = Vec::new();
    client.wait_for(|m| {
        match m {
            ServerMessage::PtyOutput { data, .. } => {
                seen.push_str(&String::from_utf8_lossy(data));
            }
            ServerMessage::AgentStatus { .. } => events.push(m.clone()),
            _ => {}
        }
        seen.contains("marker-3").then_some(())
    })?;
    // Leave time for a late poll to misfire.
    thread::sleep(Duration::from_millis(600));
    while let Ok(message) = client.messages.try_recv() {
        if matches!(message, ServerMessage::AgentStatus { .. }) {
            events.push(message);
        }
    }
    assert!(events.is_empty(), "unexpected events: {events:?}");
    Ok(())
}
