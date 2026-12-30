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
    AgentKind, AgentStatus, ClientMessage, PROTOCOL_VERSION, Placement, ServerMessage, SessionId,
    read_frame, write_frame,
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

/// Claude Code 2.1.358 while a background subagent runs and after it reports back, drawn without
/// any hook. Each line it reads moves it to the next screen.
const SUBAGENT_SCRIPT: &str = "#!/bin/sh
stty -echo
draw() { printf '\\033[2J\\033[H● waiting\\n\\n✻ Waiting for 1 background agent to finish\\n\\n%b────────\\n❯\\n────────\\n  ⏵⏵ auto mode on%s\\n' \"$1\" \"$2\"; }
draw '' ' · ← for agents · ↓ to manage'
read step
draw '✻ Hyperspacing… (0s · thinking)\\n' ' · esc to interrupt'
read step
draw '● finished\\n\\n' ''
read step
";

/// Claude ends its turn with a command in the background, which then reports back.
const SHELL_SCRIPT: &str = "#!/bin/sh
stty -echo
draw() { printf '\\033[2J\\033[H%b────────\\n❯\\n────────\\n  ⏵⏵ auto mode on%s\\n' \"$1\" \"$2\"; }
draw '✻ Hyperspacing… (0s · thinking)\\n' ' · 1 shell · esc to interrupt · ↓ to manage'
read step
draw '● Te aviso cuando terminen.\\n\\n' ' · 1 shell · ↓ to manage'
read step
draw '✻ Hyperspacing… (0s · thinking)\\n' ' · esc to interrupt'
read step
draw '● finished\\n\\n' ''
read step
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
        Self::start_with(AGENT_SCRIPT)
    }

    fn start_with(script: &str) -> Result<Self, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin)?;
        for name in ["claude", "agy"] {
            let path = bin.join(name);
            fs::write(&path, script)?;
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
        self.send(&ClientMessage::ListTabs)?;
        let tab = if let Some(tab) = self.wait_for(|m| match m {
            ServerMessage::Tabs { tabs } => Some(tabs.first().map(|t| t.id)),
            _ => None,
        })? {
            tab
        } else {
            self.send(&ClientMessage::CreateProject {
                name: "test".to_owned(),
                root: "/tmp".to_owned(),
            })?;
            let project = self.wait_for(|m| match m {
                ServerMessage::ProjectCreated { project } => Some(project.id),
                _ => None,
            })?;
            self.send(&ClientMessage::CreateTab {
                project,
                title: "main".to_owned(),
            })?;
            self.wait_for(|m| match m {
                ServerMessage::TabCreated { tab } => Some(tab.id),
                _ => None,
            })?
        };
        self.send(&ClientMessage::CreatePane {
            tab,
            name: None,
            cols: 100,
            rows: 30,
            placement: Placement::Beside,
            command: None,
            cwd: None,
        })?;
        Ok(self.wait_for(|m| match m {
            ServerMessage::PaneCreated { pane, .. } => Some(pane.id),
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
fn claude_waits_for_its_subagents_until_they_report_back() -> TestResult {
    let daemon = Daemon::start_with(SUBAGENT_SCRIPT)?;
    let mut client = daemon.client()?;
    let session = client.create_session()?;

    client.type_line(session, "claude")?;
    assert_eq!(
        client.next_status(session)?,
        (AgentKind::Claude, AgentStatus::WaitingSubagents)
    );
    client.type_line(session, "")?;
    assert_eq!(
        client.next_status(session)?,
        (AgentKind::Claude, AgentStatus::Working)
    );
    // The line about the wait is still on the screen.
    client.type_line(session, "")?;
    let last = client.wait_for(|m| match m {
        ServerMessage::AgentStatus {
            session: s, status, ..
        } if *s == session => Some(*status),
        _ => None,
    })?;
    assert_eq!(last, AgentStatus::Idle);
    Ok(())
}

/// Without hooks, as when a managed policy blocks them, the screen is all there is.
#[test]
fn claude_waits_for_its_shells_when_its_hooks_never_run() -> TestResult {
    let daemon = Daemon::start_with(SHELL_SCRIPT)?;
    let mut client = daemon.client()?;
    let session = client.create_session()?;
    let next = |client: &Client| {
        client.wait_for(|m| match m {
            ServerMessage::AgentStatus {
                session: s, status, ..
            } if *s == session => Some(*status),
            _ => None,
        })
    };

    client.type_line(session, "claude")?;
    assert_eq!(client.next_status(session)?.1, AgentStatus::Working);
    // An `Idle` in between would look like a finished turn.
    for expected in [
        AgentStatus::WaitingShells,
        AgentStatus::Working,
        AgentStatus::Idle,
    ] {
        client.type_line(session, "")?;
        assert_eq!(next(&client)?, expected);
    }
    Ok(())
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

#[test]
fn claude_native_banner_and_session_jsonl_report_status_line_without_config() -> TestResult {
    let dir = tempfile::tempdir()?;
    let bin = dir.path().join("bin");
    fs::create_dir_all(&bin)?;
    let script = r#"#!/bin/sh
printf ' ▐▛███▛█   Claude Code v2.1.355\n'
printf '▝▜██████▀  Opus 5.6 with medium effort · Claude Team\n'
printf '  ⏵⏵ auto mode on (shift+tab to cycle)\n'
read step
mkdir -p "$HOME/.claude/sessions" "$HOME/.claude/projects/-tmp-demo"
printf '{"pid":%s,"sessionId":"s-1","cwd":"/tmp/demo"}\n' "$$" > "$HOME/.claude/sessions/$$.json"
printf '{"type":"assistant","effort":"high","message":{"model":"claude-sonnet-4-6"}}\n' > "$HOME/.claude/projects/-tmp-demo/s-1.jsonl"
read finish
"#;
    let claude_path = bin.join("claude");
    fs::write(&claude_path, script)?;
    fs::set_permissions(&claude_path, fs::Permissions::from_mode(0o755))?;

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
    let daemon = Daemon {
        child: command.spawn()?,
        socket,
        _dir: dir,
    };

    let mut client = daemon.client()?;
    let session = client.create_session()?;
    client.type_line(session, "claude")?;

    let initial = client.wait_for(|m| match m {
        ServerMessage::AgentStatusLineChanged {
            session: s,
            status_line,
        } if *s == session && status_line.model.as_deref() == Some("Opus 5.6") => {
            Some(status_line.clone())
        }
        _ => None,
    })?;
    assert_eq!(initial.effort.as_deref(), Some("medium"));
    assert_eq!(initial.cycle_mode.as_deref(), Some("auto"));

    // Advance the fake Claude to write a live session JSONL switching model & effort.
    client.type_line(session, "go")?;
    let updated = client.wait_for(|m| match m {
        ServerMessage::AgentStatusLineChanged {
            session: s,
            status_line,
        } if *s == session && status_line.model.as_deref() == Some("Sonnet 4.6") => {
            Some(status_line.clone())
        }
        _ => None,
    })?;
    assert_eq!(updated.effort.as_deref(), Some("high"));

    client.type_line(session, "bye")?;
    Ok(())
}

#[test]
fn agy_native_footer_reports_and_updates_status_line_without_config() -> TestResult {
    let dir = tempfile::tempdir()?;
    let bin = dir.path().join("bin");
    fs::create_dir_all(&bin)?;
    let script = r#"#!/bin/sh
printf '? for shortcuts                                accept-edits · Gemini Neon · high\n'
read step
printf '\033[2J\033[H? for shortcuts                                plan · Gemini Hydrogen · medium\n'
read finish
"#;
    let agy_path = bin.join("agy");
    fs::write(&agy_path, script)?;
    fs::set_permissions(&agy_path, fs::Permissions::from_mode(0o755))?;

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
    let daemon = Daemon {
        child: command.spawn()?,
        socket,
        _dir: dir,
    };

    let mut client = daemon.client()?;
    let session = client.create_session()?;
    client.type_line(session, "agy")?;

    let initial = client.wait_for(|m| match m {
        ServerMessage::AgentStatusLineChanged {
            session: s,
            status_line,
        } if *s == session && status_line.model.as_deref() == Some("Gemini Neon") => {
            Some(status_line.clone())
        }
        _ => None,
    })?;
    assert_eq!(initial.effort.as_deref(), Some("high"));
    assert_eq!(initial.cycle_mode.as_deref(), Some("accept-edits"));

    client.type_line(session, "switch")?;
    let updated = client.wait_for(|m| match m {
        ServerMessage::AgentStatusLineChanged {
            session: s,
            status_line,
        } if *s == session && status_line.model.as_deref() == Some("Gemini Hydrogen") => {
            Some(status_line.clone())
        }
        _ => None,
    })?;
    assert_eq!(updated.effort.as_deref(), Some("medium"));
    assert_eq!(updated.cycle_mode.as_deref(), Some("plan"));

    client.type_line(session, "bye")?;
    Ok(())
}

#[test]
fn late_attach_receives_status_line_and_braille_spinner_reports_working() -> TestResult {
    let dir = tempfile::tempdir()?;
    let bin = dir.path().join("bin");
    fs::create_dir_all(&bin)?;
    let script = r#"#!/bin/sh
printf '\n⢿ Running command... 2s\n'
printf '? for shortcuts                                accept-edits · Gemini Hydrogen · high\n'
read finish
"#;
    let agy_path = bin.join("agy");
    fs::write(&agy_path, script)?;
    fs::set_permissions(&agy_path, fs::Permissions::from_mode(0o755))?;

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
    let daemon = Daemon {
        child: command.spawn()?,
        socket,
        _dir: dir,
    };

    let mut client = daemon.client()?;
    let session = client.create_session()?;
    client.type_line(session, "agy")?;

    assert_eq!(
        client.next_status(session)?,
        (AgentKind::Agy, AgentStatus::Working)
    );
    client.wait_for(|m| match m {
        ServerMessage::AgentStatusLineChanged {
            session: s,
            status_line,
        } if *s == session && status_line.model.as_deref() == Some("Gemini Hydrogen") => Some(()),
        _ => None,
    })?;

    // A second client attaching afterwards receives both status and status_line via resync.
    let mut late = daemon.client()?;
    late.send(&ClientMessage::Attach { session })?;
    assert_eq!(
        late.next_status(session)?,
        (AgentKind::Agy, AgentStatus::Working)
    );
    let sl = late.wait_for(|m| match m {
        ServerMessage::AgentStatusLineChanged {
            session: s,
            status_line,
        } if *s == session => Some(status_line.clone()),
        _ => None,
    })?;
    assert_eq!(sl.model.as_deref(), Some("Gemini Hydrogen"));
    assert_eq!(sl.effort.as_deref(), Some("high"));
    assert_eq!(sl.cycle_mode.as_deref(), Some("accept-edits"));

    client.type_line(session, "bye")?;
    Ok(())
}
