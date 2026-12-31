//! MOB-S4 E2E: structured Claude permission & `AskUserQuestion` approval detection over the
//! daemon-wide agent feed, atomic fingerprint-matched PTY keystroke dispatch, first-responder-wins
//! PC vs phone race rejection, duplicate phone tap rejection, and explicit `agy` non-approval.

use std::{
    error::Error,
    fs,
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;
use trm_proto::{
    AgentKind, AgentStatus, ApprovalKind, ClientMessage, CronPermission, PROTOCOL_VERSION,
    PendingApproval, ProjectId, ProtocolError, ServerMessage, SessionId, read_frame, write_frame,
};

type TestResult = Result<(), Box<dyn Error>>;

const TIMEOUT: Duration = Duration::from_secs(20);
const BIN: &str = env!("CARGO_BIN_EXE_trm-daemon");

/// Renders two sequential Claude permission dialogs and records each received byte to disk.
const PERMISSION_RACE_SCRIPT: &str = r#"#!/bin/sh
stty -echo -icanon -icrnl
rule='────────────────────────────────────────'

printf '\033[2J\033[H%s\r\n Bash command\r\n\r\n   cargo test --workspace\r\n   Run tests\r\n\r\n Do you want to proceed?\r\n ❯ 1. Yes\r\n   2. Yes, and do not ask again\r\n   3. No\r\n' "$rule"
python3 -c '
import os
b = os.read(0, 1)
open(os.environ["HOME"] + "/resp1.txt", "wb").write(b)
'

printf '\033[2J\033[H%s\r\n Edit file src/main.rs\r\n\r\n Do you want to make this edit?\r\n ❯ 1. Yes\r\n   2. No\r\n' "$rule"
python3 -c '
import os
b = os.read(0, 1)
open(os.environ["HOME"] + "/resp2.txt", "wb").write(b)
'

printf '\033[2J\033[H● Done.\r\n%s\r\n❯\r\n%s\r\n' "$rule" "$rule"
python3 -c '
import os, select
r, _, _ = select.select([0], [], [], 1.5)
if r:
    extra = os.read(0, 64)
    open(os.environ["HOME"] + "/extra.bin", "wb").write(extra)
'
sleep 30
"#;

/// Renders two sequential Claude `AskUserQuestion` dialogs with bracketed paste enabled:
/// Q1 accepts a standard numbered choice (`2`), Q2 accepts a write-in text answer (`3` + paste).
const QUESTION_WRITEIN_SCRIPT: &str = r#"#!/bin/sh
stty -echo -icanon -icrnl
printf '\033[?2004h'
rule='────────────────────────────────────────'

printf '\033[2J\033[H%s\r\n ☐ Package manager\r\n\r\n Which package manager should we use?\r\n ❯ 1. npm\r\n   2. pnpm\r\n\r\n Enter to select · ↑/↓ to navigate · Esc to cancel\r\n' "$rule"
python3 -c '
import os
open(os.environ["HOME"] + "/choice.txt", "wb").write(os.read(0, 1))
'

printf '\033[2J\033[H%s\r\n ☐ Auth method\r\n\r\n Which authentication method should we use?\r\n ❯ 1. JWT tokens\r\n      Stateless tokens in cookies\r\n   2. Session cookies\r\n      Server-side Redis sessions\r\n   3. Type something.\r\n\r\n Enter to select · ↑/↓ to navigate · Esc to cancel\r\n' "$rule"
python3 -c '
import os
buf = bytearray()
while True:
    b = os.read(0, 1)
    if not b:
        break
    buf.extend(b)
    if buf.endswith(b"\x1b[201~\r"):
        break
open(os.environ["HOME"] + "/answer.bin", "wb").write(buf)
'
printf '\033[2J\033[H● Answer recorded.\r\n%s\r\n❯\r\n%s\r\n' "$rule" "$rule"
sleep 30
"#;

/// Fake `agy` showing a permission-looking screen; must NEVER expose `PendingApproval` or accept
/// remote approval keystrokes.
const AGY_WAITING_SCRIPT: &str = r#"#!/bin/sh
stty -echo -icanon -icrnl
printf '\033[2J\033[HDo you want to proceed?\r\n> 1. Yes\r\n  2. No\r\n'
python3 -c '
import os, select
r, _, _ = select.select([0], [], [], 2.0)
if r:
    open(os.environ["HOME"] + "/agy-got-input.bin", "wb").write(os.read(0, 64))
'
sleep 30
"#;

struct Daemon {
    child: Child,
    socket: PathBuf,
    dir: TempDir,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    fn start(claude_script: &str, agy_script: &str) -> Result<Self, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let bin_dir = dir.path().join("bin");
        fs::create_dir_all(&bin_dir)?;
        for (name, script) in [("claude", claude_script), ("agy", agy_script)] {
            let path = bin_dir.join(name);
            fs::write(&path, script)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        }
        let socket = dir.path().join("state/daemon.sock");
        let child = Command::new(BIN)
            .args(["serve", "--socket"])
            .arg(&socket)
            .env("HOME", dir.path())
            .env("SHELL", "/bin/sh")
            .env(
                "PATH",
                format!("{}:{}", bin_dir.display(), std::env::var("PATH")?),
            )
            .stdin(Stdio::null())
            .spawn()?;
        Ok(Self { child, socket, dir })
    }

    fn client(&self) -> Result<Client, Box<dyn Error>> {
        let deadline = Instant::now() + TIMEOUT;
        let stream = loop {
            match UnixStream::connect(&self.socket) {
                Ok(stream) => break stream,
                Err(e) if Instant::now() > deadline => return Err(e.into()),
                Err(_) => thread::sleep(Duration::from_millis(30)),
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
            while let Ok(Some(msg)) = read_frame::<ServerMessage, _>(&mut reader) {
                if tx.send(msg).is_err() {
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
        match client.recv()? {
            ServerMessage::Hello { .. } => Ok(client),
            other => Err(format!("unexpected handshake reply: {other:?}").into()),
        }
    }

    fn send(&mut self, msg: &ClientMessage) -> Result<(), Box<dyn Error>> {
        write_frame(&mut self.writer, msg)?;
        Ok(())
    }

    fn recv(&mut self) -> Result<ServerMessage, Box<dyn Error>> {
        match self.messages.recv_timeout(TIMEOUT) {
            Ok(msg) => Ok(msg),
            Err(RecvTimeoutError::Timeout) => Err("timed out waiting for server message".into()),
            Err(RecvTimeoutError::Disconnected) => Err("daemon disconnected".into()),
        }
    }

    fn wait_for(
        &mut self,
        mut pred: impl FnMut(&ServerMessage) -> bool,
    ) -> Result<ServerMessage, Box<dyn Error>> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let msg = self
                .messages
                .recv_timeout(left)
                .map_err(|e| format!("timed out waiting for predicate: {e}"))?;
            if pred(&msg) {
                return Ok(msg);
            }
        }
    }
}

fn create_project(client: &mut Client, root: &Path) -> Result<ProjectId, Box<dyn Error>> {
    client.send(&ClientMessage::CreateProject {
        name: "app".to_owned(),
        root: root.to_string_lossy().into_owned(),
    })?;
    match client.wait_for(|m| matches!(m, ServerMessage::ProjectCreated { .. }))? {
        ServerMessage::ProjectCreated { project } => Ok(project.id),
        other => Err(format!("unexpected: {other:?}").into()),
    }
}

fn launch(client: &mut Client, project: ProjectId, agent: AgentKind) -> Result<SessionId, Box<dyn Error>> {
    client.send(&ClientMessage::LaunchAgent {
        project,
        tab: None,
        name: Some(agent.name().to_owned()),
        agent,
        prompt: None,
        model: None,
        effort: None,
        permission: CronPermission::Standard,
        cwd: None,
    })?;
    match client.wait_for(|m| matches!(m, ServerMessage::AgentLaunched { .. }))? {
        ServerMessage::AgentLaunched { pane, .. } => Ok(pane.id),
        other => Err(format!("unexpected: {other:?}").into()),
    }
}

fn wait_for_file(path: &Path) -> Result<Vec<u8>, Box<dyn Error>> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Ok(bytes) = fs::read(path)
            && !bytes.is_empty()
        {
            return Ok(bytes);
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for {}", path.display()).into());
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn wait_for_approval(feed: &mut Client, session: SessionId) -> Result<PendingApproval, Box<dyn Error>> {
    match feed.wait_for(|m| {
        matches!(
            m,
            ServerMessage::ApprovalChanged { session: s, approval: Some(_) } if *s == session
        )
    })? {
        ServerMessage::ApprovalChanged {
            approval: Some(a), ..
        } => Ok(a),
        other => Err(format!("unexpected: {other:?}").into()),
    }
}

#[test]
fn claude_permission_approve_deny_and_stale_duplicate_rejected() -> TestResult {
    let daemon = Daemon::start(PERMISSION_RACE_SCRIPT, AGY_WAITING_SCRIPT)?;
    let mut ctl = daemon.client()?;
    let mut feed = daemon.client()?;
    feed.send(&ClientMessage::SubscribeAgentFeed)?;
    feed.wait_for(|m| matches!(m, ServerMessage::AgentFeedSubscribed { .. }))?;

    let project = create_project(&mut ctl, daemon.dir.path())?;
    let session = launch(&mut ctl, project, AgentKind::Claude)?;

    // 1. Dialog 1 arrives over the live agent feed with structured context and 3 options.
    let first = wait_for_approval(&mut feed, session)?;
    assert_eq!(first.kind, ApprovalKind::Permission);
    assert_eq!(first.title, "Do you want to proceed?");
    assert!(
        first
            .body
            .as_deref()
            .is_some_and(|b| b.contains("cargo test --workspace"))
    );
    assert_eq!(first.options.len(), 3);

    // Approve option 1 from phone.
    ctl.send(&ClientMessage::RespondApproval {
        session,
        fingerprint: first.fingerprint.clone(),
        option_index: 0,
        text: None,
    })?;
    match ctl.recv()? {
        ServerMessage::ApprovalResponded { session: s } => assert_eq!(s, session),
        other => return Err(format!("expected ApprovalResponded, got {other:?}").into()),
    }

    // Immediate duplicate tap with the same fingerprint MUST fail as stale.
    ctl.send(&ClientMessage::RespondApproval {
        session,
        fingerprint: first.fingerprint.clone(),
        option_index: 0,
        text: None,
    })?;
    match ctl.recv()? {
        ServerMessage::Error(ProtocolError::ApprovalStale { session: s }) => {
            assert_eq!(s, session);
        }
        other => return Err(format!("expected ApprovalStale, got {other:?}").into()),
    }

    assert_eq!(wait_for_file(&daemon.dir.path().join("resp1.txt"))?, b"1");

    // 2. Dialog 2 appears with a distinct fingerprint; deny it with option 2 ("No").
    let second = wait_for_approval(&mut feed, session)?;
    assert_ne!(second.fingerprint, first.fingerprint);
    assert_eq!(second.title, "Do you want to make this edit?");
    assert_eq!(second.options.len(), 2);

    ctl.send(&ClientMessage::RespondApproval {
        session,
        fingerprint: second.fingerprint,
        option_index: 1,
        text: None,
    })?;
    match ctl.recv()? {
        ServerMessage::ApprovalResponded { .. } => {}
        other => return Err(format!("expected ApprovalResponded, got {other:?}").into()),
    }

    assert_eq!(wait_for_file(&daemon.dir.path().join("resp2.txt"))?, b"2");

    // Approval clears cleanly once Claude finishes redrawing.
    feed.wait_for(|m| {
        matches!(
            m,
            ServerMessage::ApprovalChanged { session: s, approval: None } if *s == session
        )
    })?;
    Ok(())
}

#[test]
fn pc_terminal_wins_race_and_late_phone_tap_fails_as_stale() -> TestResult {
    let daemon = Daemon::start(PERMISSION_RACE_SCRIPT, AGY_WAITING_SCRIPT)?;
    let mut ctl = daemon.client()?;
    let mut feed = daemon.client()?;
    feed.send(&ClientMessage::SubscribeAgentFeed)?;
    feed.wait_for(|m| matches!(m, ServerMessage::AgentFeedSubscribed { .. }))?;

    let project = create_project(&mut ctl, daemon.dir.path())?;
    let session = launch(&mut ctl, project, AgentKind::Claude)?;

    let first = wait_for_approval(&mut feed, session)?;

    // PC user answers Dialog 1 directly on the terminal (raw PtyInput).
    ctl.send(&ClientMessage::PtyInput {
        session,
        data: b"1".to_vec(),
    })?;
    assert_eq!(wait_for_file(&daemon.dir.path().join("resp1.txt"))?, b"1");

    // Wait for Dialog 2 to appear (or Dialog 1 to clear).
    let second = wait_for_approval(&mut feed, session)?;
    assert_ne!(second.fingerprint, first.fingerprint);

    // Late phone response carrying Dialog 1's fingerprint MUST fail as stale and not answer Dialog 2!
    ctl.send(&ClientMessage::RespondApproval {
        session,
        fingerprint: first.fingerprint,
        option_index: 0,
        text: None,
    })?;
    match ctl.recv()? {
        ServerMessage::Error(ProtocolError::ApprovalStale { session: s }) => {
            assert_eq!(s, session);
        }
        other => return Err(format!("expected ApprovalStale, got {other:?}").into()),
    }
    assert!(
        !daemon.dir.path().join("resp2.txt").exists(),
        "stale phone tap must never inject keystrokes into a subsequent dialog"
    );

    // Now PC answers Dialog 2 -> dialog clears completely -> late phone tap for Dialog 2 also fails.
    ctl.send(&ClientMessage::PtyInput {
        session,
        data: b"2".to_vec(),
    })?;
    assert_eq!(wait_for_file(&daemon.dir.path().join("resp2.txt"))?, b"2");
    feed.wait_for(|m| {
        matches!(
            m,
            ServerMessage::ApprovalChanged { session: s, approval: None } if *s == session
        )
    })?;

    ctl.send(&ClientMessage::RespondApproval {
        session,
        fingerprint: second.fingerprint,
        option_index: 0,
        text: None,
    })?;
    match ctl.recv()? {
        ServerMessage::Error(ProtocolError::ApprovalStale { .. }) => {}
        other => return Err(format!("expected ApprovalStale, got {other:?}").into()),
    }
    assert!(!daemon.dir.path().join("extra.bin").exists());
    Ok(())
}

#[test]
fn claude_ask_user_question_accepts_choice_and_write_in_answer_and_rejects_empty_text()
-> TestResult {
    let daemon = Daemon::start(QUESTION_WRITEIN_SCRIPT, AGY_WAITING_SCRIPT)?;
    let mut ctl = daemon.client()?;
    let mut feed = daemon.client()?;
    feed.send(&ClientMessage::SubscribeAgentFeed)?;
    feed.wait_for(|m| matches!(m, ServerMessage::AgentFeedSubscribed { .. }))?;

    let project = create_project(&mut ctl, daemon.dir.path())?;
    let session = launch(&mut ctl, project, AgentKind::Claude)?;

    // 1. Standard numbered AskUserQuestion choice (`2. pnpm`).
    let q1 = wait_for_approval(&mut feed, session)?;
    assert_eq!(q1.kind, ApprovalKind::Question);
    assert_eq!(q1.title, "Which package manager should we use?");
    assert_eq!(q1.options.len(), 2);
    assert!(!q1.options[1].accepts_text);

    ctl.send(&ClientMessage::RespondApproval {
        session,
        fingerprint: q1.fingerprint,
        option_index: 1,
        text: None,
    })?;
    match ctl.recv()? {
        ServerMessage::ApprovalResponded { .. } => {}
        other => return Err(format!("expected ApprovalResponded, got {other:?}").into()),
    }
    assert_eq!(wait_for_file(&daemon.dir.path().join("choice.txt"))?, b"2");

    // 2. Write-in AskUserQuestion (`3. Type something.`).
    let q2 = wait_for_approval(&mut feed, session)?;
    assert_eq!(q2.kind, ApprovalKind::Question);
    assert_eq!(q2.title, "Which authentication method should we use?");
    assert_eq!(q2.options.len(), 3);
    assert!(q2.options[2].accepts_text);

    // Empty text for a write-in option fails without consuming the approval.
    ctl.send(&ClientMessage::RespondApproval {
        session,
        fingerprint: q2.fingerprint.clone(),
        option_index: 2,
        text: None,
    })?;
    match ctl.recv()? {
        ServerMessage::Error(ProtocolError::InvalidCommand { .. }) => {}
        other => return Err(format!("expected InvalidCommand, got {other:?}").into()),
    }

    // Valid custom text succeeds and arrives bracketed-pasted into the PTY.
    ctl.send(&ClientMessage::RespondApproval {
        session,
        fingerprint: q2.fingerprint,
        option_index: 2,
        text: Some("OAuth2 PKCE".to_owned()),
    })?;
    match ctl.recv()? {
        ServerMessage::ApprovalResponded { .. } => {}
        other => return Err(format!("expected ApprovalResponded, got {other:?}").into()),
    }

    let bytes = wait_for_file(&daemon.dir.path().join("answer.bin"))?;
    assert_eq!(bytes, b"3\x1b[200~OAuth2 PKCE\x1b[201~\r");
    Ok(())
}

#[test]
fn agy_waiting_never_exposes_pending_approval_and_rejects_blind_approve() -> TestResult {
    let daemon = Daemon::start(PERMISSION_RACE_SCRIPT, AGY_WAITING_SCRIPT)?;
    let mut ctl = daemon.client()?;
    let mut feed = daemon.client()?;
    feed.send(&ClientMessage::SubscribeAgentFeed)?;
    feed.wait_for(|m| matches!(m, ServerMessage::AgentFeedSubscribed { .. }))?;

    let project = create_project(&mut ctl, daemon.dir.path())?;
    let session = launch(&mut ctl, project, AgentKind::Agy)?;

    // Wait until agy enters WaitingApproval.
    feed.wait_for(|m| {
        matches!(
            m,
            ServerMessage::AgentStatus {
                session: s,
                agent: AgentKind::Agy,
                status: AgentStatus::WaitingApproval
            } if *s == session
        )
    })?;

    // A fresh feed snapshot MUST show `pending_approval: None` for agy.
    let mut late = daemon.client()?;
    late.send(&ClientMessage::SubscribeAgentFeed)?;
    match late.wait_for(|m| matches!(m, ServerMessage::AgentFeedSubscribed { .. }))? {
        ServerMessage::AgentFeedSubscribed { states } => {
            let item = states
                .iter()
                .find(|s| s.session == session)
                .ok_or("agy session missing from feed snapshot")?;
            assert_eq!(item.status, AgentStatus::WaitingApproval);
            assert!(
                item.pending_approval.is_none(),
                "agy must never expose a blind pending_approval"
            );
        }
        other => return Err(format!("unexpected: {other:?}").into()),
    }

    // Attempting RespondApproval on agy MUST fail with ApprovalUnsupported and send 0 bytes.
    ctl.send(&ClientMessage::RespondApproval {
        session,
        fingerprint: "0000000000000000".to_owned(),
        option_index: 0,
        text: None,
    })?;
    match ctl.recv()? {
        ServerMessage::Error(ProtocolError::ApprovalUnsupported { session: s }) => {
            assert_eq!(s, session);
        }
        other => return Err(format!("expected ApprovalUnsupported, got {other:?}").into()),
    }

    assert!(!daemon.dir.path().join("agy-got-input.bin").exists());
    Ok(())
}
