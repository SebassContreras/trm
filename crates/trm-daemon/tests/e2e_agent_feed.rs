//! MOB-S1 E2E: daemon-wide agent feed without Attach, stopped panes staying stopped,
//! safe SendPrompt (bracketed paste + dialog/draft guards), and structured Claude/agy launch/stop.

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
    AgentKind, AgentStatus, ClientMessage, CronPermission, PROTOCOL_VERSION, Placement, ProjectId,
    ProtocolError, ServerMessage, SessionId, read_frame, write_frame,
};

type TestResult = Result<(), Box<dyn Error>>;

const TIMEOUT: Duration = Duration::from_secs(20);
const BIN: &str = env!("CARGO_BIN_EXE_trm-daemon");

/// Steps through Working -> WaitingShells (with a real background shell) -> WaitingApproval -> Idle.
const FEED_AGENT_SCRIPT: &str = r#"#!/bin/sh
stty -echo
draw() {
  printf '\033[2J\033[H%b────────\n❯\n────────\n  ⏵⏵ auto mode on%s\n' "$1" "$2"
}
draw '✻ Hyperspacing… (0s · thinking)\n' ' · esc to interrupt'
read step
sleep 30 &
bg=$!
draw '● Running tests in background.\n\n' ' · 1 shell · ↓ to manage'
read step
kill "$bg" 2>/dev/null
wait "$bg" 2>/dev/null
printf '\033[2J\033[HDo you want to proceed?\n> 1. Yes\n  2. No\n'
read step
draw '● All done.\n\n' ''
read step
"#;

/// Interactive script with bracketed paste enabled (`?2004h`) that captures raw input bytes
/// in hex for each stage: idle DIM placeholder, half-typed draft, forced send, and open dialog.
const PROMPT_GUARD_SCRIPT: &str = r#"#!/bin/sh
stty -echo -icanon -icrnl
printf '\033[?2004h'
rule='────────────────────────────────────────'

# Stage 1: idle prompt with DIM placeholder at col 2 (row 3, col 3 in 1-based ANSI).
printf '\033[2J\033[H\r\n%s\r\n\033[39m❯ \033[2mTry "write a test"\033[22m\r\n%s\r\n\033[3;3H' "$rule" "$rule"
python3 -c '
import sys, os
buf = bytearray()
while True:
    b = os.read(0, 1)
    if not b:
        break
    buf.extend(b)
    if buf.endswith(b"\x1b[201~\r"):
        break
print("\r\nSTAGE1_HEX:" + buf.hex(), flush=True)
'

# Stage 2: half-typed user draft inside the input box (non-DIM default fg).
printf '\033[2J\033[H\r\n%s\r\n❯ half typed draft\r\n%s\r\n\033[3;19H' "$rule" "$rule"
python3 -c '
import sys, os
buf = bytearray()
while True:
    b = os.read(0, 1)
    if not b:
        break
    buf.extend(b)
    if buf.endswith(b"\x1b[201~\r"):
        break
print("\r\nSTAGE2_HEX:" + buf.hex(), flush=True)
'

# Stage 3: open approval dialog (must refuse even with force=true).
printf '\033[2J\033[HDo you want to proceed?\r\n> 1. Yes\r\n  2. No\r\n'
sleep 30
"#;

/// Echoes its invocation args and stays alive until interrupted with SIGINT.
const LAUNCH_AGENT_SCRIPT: &str = r#"#!/bin/sh
trap 'echo GOT_SIGINT; exit 0' INT
echo 'ARGV_START'
for a in "$@"; do
  printf 'ARG:%s\n' "$a"
done
echo 'ARGV_END'
echo '* Thinking... (esc to interrupt)'
while true; do
  sleep 1
done
"#;

struct Daemon {
    child: Child,
    socket: PathBuf,
    dir: TempDir,
    bin_dir: PathBuf,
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
        let child = Self::spawn(&dir, &bin_dir, &socket)?;
        Ok(Self {
            child,
            socket,
            dir,
            bin_dir,
        })
    }

    fn spawn(dir: &TempDir, bin_dir: &Path, socket: &Path) -> Result<Child, Box<dyn Error>> {
        let mut command = Command::new(BIN);
        command
            .args(["serve", "--socket"])
            .arg(socket)
            .env("HOME", dir.path())
            .env("SHELL", "/bin/sh")
            .env(
                "PATH",
                format!("{}:{}", bin_dir.display(), std::env::var("PATH")?),
            )
            .stdin(Stdio::null());
        Ok(command.spawn()?)
    }

    fn restart(&mut self) -> Result<(), Box<dyn Error>> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.socket);
        self.child = Self::spawn(&self.dir, &self.bin_dir, &self.socket)?;
        Ok(())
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
        client.wait_for(|m| matches!(m, ServerMessage::Hello { .. }))?;
        Ok(client)
    }

    fn send(&mut self, message: &ClientMessage) -> Result<(), Box<dyn Error>> {
        write_frame(&mut self.writer, message)?;
        Ok(())
    }

    fn wait_for(
        &self,
        mut matches: impl FnMut(&ServerMessage) -> bool,
    ) -> Result<ServerMessage, Box<dyn Error>> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("timed out waiting for server message".into());
            }
            match self.messages.recv_timeout(left) {
                Ok(msg) if matches(&msg) => return Ok(msg),
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => {
                    return Err("timed out waiting for server message".into());
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("daemon closed the connection".into());
                }
            }
        }
    }

    fn wait_screen_contains(
        &mut self,
        session: SessionId,
        needle: &str,
    ) -> Result<String, Box<dyn Error>> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            self.send(&ClientMessage::ReadScreen {
                session,
                history: 100,
            })?;
            let msg = self.wait_for(|m| matches!(m, ServerMessage::ScreenText { session: s, .. } if *s == session))?;
            if let ServerMessage::ScreenText { lines, .. } = msg {
                let text = lines.join("\n");
                if text.contains(needle) {
                    return Ok(text);
                }
            }
            if Instant::now() >= deadline {
                return Err(format!("timed out waiting for screen to contain {needle:?}").into());
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

fn create_project_and_tab(
    client: &mut Client,
    root: &std::path::Path,
) -> Result<(ProjectId, trm_proto::TabId), Box<dyn Error>> {
    client.send(&ClientMessage::CreateProject {
        name: "proj".to_owned(),
        root: root.to_string_lossy().into_owned(),
    })?;
    let project = match client.wait_for(|m| matches!(m, ServerMessage::ProjectCreated { .. }))? {
        ServerMessage::ProjectCreated { project } => project.id,
        other => return Err(format!("unexpected: {other:?}").into()),
    };
    client.send(&ClientMessage::CreateTab {
        project,
        title: "main".to_owned(),
    })?;
    let tab = match client.wait_for(|m| matches!(m, ServerMessage::TabCreated { .. }))? {
        ServerMessage::TabCreated { tab } => tab.id,
        other => return Err(format!("unexpected: {other:?}").into()),
    };
    Ok((project, tab))
}

#[test]
fn agent_feed_streams_live_transitions_including_waiting_shells_without_attach_or_resize()
-> TestResult {
    let daemon = Daemon::start(FEED_AGENT_SCRIPT, FEED_AGENT_SCRIPT)?;
    let mut ctrl = daemon.client()?;
    let (project, _) = create_project_and_tab(&mut ctrl, daemon.dir.path())?;

    // Separate feed client: NEVER calls Attach or Resize.
    let mut feed = daemon.client()?;
    feed.send(&ClientMessage::SubscribeAgentFeed)?;
    let initial = feed.wait_for(|m| matches!(m, ServerMessage::AgentFeedSubscribed { .. }))?;
    assert!(matches!(
        initial,
        ServerMessage::AgentFeedSubscribed { states } if states.is_empty()
    ));

    // Launch claude detached via LaunchAgent so nobody is attached to the pane.
    ctrl.send(&ClientMessage::LaunchAgent {
        project,
        tab: None,
        name: Some("feed-agent".to_owned()),
        agent: AgentKind::Claude,
        prompt: None,
        model: None,
        effort: None,
        permission: CronPermission::Standard,
        cwd: None,
    })?;
    let pane = match ctrl.wait_for(|m| matches!(m, ServerMessage::AgentLaunched { .. }))? {
        ServerMessage::AgentLaunched { pane, .. } => pane.id,
        other => return Err(format!("unexpected: {other:?}").into()),
    };

    // Confirm zero attached subscribers on the pane while the feed still receives every transition.
    ctrl.send(&ClientMessage::ListProcesses)?;
    let procs = match ctrl.wait_for(|m| matches!(m, ServerMessage::Processes { .. }))? {
        ServerMessage::Processes { processes } => processes,
        other => return Err(format!("unexpected: {other:?}").into()),
    };
    let entry = procs
        .iter()
        .find(|p| p.session == pane)
        .ok_or("pane missing from ListProcesses")?;
    assert_eq!(entry.subscribers, 0, "feed must not attach to the pane");

    let wait_status = |feed: &Client, expected: AgentStatus| -> TestResult {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match feed.messages.recv_timeout(left) {
                Ok(ServerMessage::PtyOutput { .. } | ServerMessage::Snapshot { .. }) => {
                    return Err("feed client received raw PTY traffic without Attach".into());
                }
                Ok(ServerMessage::AgentStatus {
                    session,
                    agent,
                    status,
                }) if session == pane && agent == AgentKind::Claude && status == expected => {
                    return Ok(());
                }
                Ok(_) => {}
                Err(e) => return Err(format!("waiting for {expected:?}: {e}").into()),
            }
        }
    };

    wait_status(&feed, AgentStatus::Working)?;

    ctrl.send(&ClientMessage::PtyInput {
        session: pane,
        data: b"\n".to_vec(),
    })?;
    wait_status(&feed, AgentStatus::WaitingShells)?;

    ctrl.send(&ClientMessage::PtyInput {
        session: pane,
        data: b"\n".to_vec(),
    })?;
    wait_status(&feed, AgentStatus::WaitingApproval)?;

    ctrl.send(&ClientMessage::PtyInput {
        session: pane,
        data: b"\n".to_vec(),
    })?;
    wait_status(&feed, AgentStatus::Idle)?;

    // Second subscriber joining mid-session receives the current live state in AgentFeedSubscribed.
    let mut late = daemon.client()?;
    late.send(&ClientMessage::SubscribeAgentFeed)?;
    match late.wait_for(|m| matches!(m, ServerMessage::AgentFeedSubscribed { .. }))? {
        ServerMessage::AgentFeedSubscribed { states } => {
            assert_eq!(states.len(), 1);
            assert_eq!(states[0].session, pane);
            assert_eq!(states[0].agent, AgentKind::Claude);
            assert_eq!(states[0].status, AgentStatus::Idle);
        }
        other => return Err(format!("unexpected: {other:?}").into()),
    }

    // End the agent script -> feed receives Done + SessionExited.
    ctrl.send(&ClientMessage::PtyInput {
        session: pane,
        data: b"\n".to_vec(),
    })?;
    wait_status(&feed, AgentStatus::Done)?;
    feed.wait_for(|m| matches!(m, ServerMessage::SessionExited { session, .. } if *session == pane))?;

    feed.send(&ClientMessage::UnsubscribeAgentFeed)?;
    feed.wait_for(|m| matches!(m, ServerMessage::AgentFeedUnsubscribed))?;
    Ok(())
}

#[test]
fn stopped_pane_stays_stopped_across_feed_send_prompt_and_stop_agent() -> TestResult {
    let mut daemon = Daemon::start(FEED_AGENT_SCRIPT, FEED_AGENT_SCRIPT)?;
    let mut client = daemon.client()?;
    let (_, tab) = create_project_and_tab(&mut client, daemon.dir.path())?;
    client.send(&ClientMessage::CreatePane {
        tab,
        name: Some("sleeper".to_owned()),
        cols: 80,
        rows: 24,
        placement: Placement::ColumnsEqual,
        command: None,
        cwd: None,
    })?;
    let pane = match client.wait_for(|m| matches!(m, ServerMessage::PaneCreated { .. }))? {
        ServerMessage::PaneCreated { pane, .. } => pane.id,
        other => return Err(format!("unexpected: {other:?}").into()),
    };
    drop(client);

    daemon.restart()?;
    let mut client = daemon.client()?;

    // Subscribing to the feed must not wake the stopped pane.
    client.send(&ClientMessage::SubscribeAgentFeed)?;
    match client.wait_for(|m| matches!(m, ServerMessage::AgentFeedSubscribed { .. }))? {
        ServerMessage::AgentFeedSubscribed { states } => assert!(states.is_empty()),
        other => return Err(format!("unexpected: {other:?}").into()),
    }

    // SendPrompt and StopAgent on a stopped pane must return SessionClosed and keep it stopped.
    client.send(&ClientMessage::SendPrompt {
        session: pane,
        text: "hello".to_owned(),
        force: true,
    })?;
    match client.wait_for(|m| matches!(m, ServerMessage::Error(_)))? {
        ServerMessage::Error(ProtocolError::SessionClosed { session }) => assert_eq!(session, pane),
        other => return Err(format!("expected SessionClosed, got {other:?}").into()),
    }

    client.send(&ClientMessage::StopAgent {
        session: pane,
        force: false,
    })?;
    match client.wait_for(|m| matches!(m, ServerMessage::Error(_)))? {
        ServerMessage::Error(ProtocolError::SessionClosed { session }) => assert_eq!(session, pane),
        other => return Err(format!("expected SessionClosed, got {other:?}").into()),
    }

    client.send(&ClientMessage::ListPanes)?;
    match client.wait_for(|m| matches!(m, ServerMessage::Panes { .. }))? {
        ServerMessage::Panes { panes } => {
            let p = panes
                .iter()
                .find(|p| p.id == pane)
                .ok_or("stopped pane vanished")?;
            assert!(!p.running, "stopped pane must remain stopped");
        }
        other => return Err(format!("unexpected: {other:?}").into()),
    }
    Ok(())
}

#[test]
fn send_prompt_wraps_multiline_bracketed_paste_and_enforces_draft_and_dialog_guards() -> TestResult {
    let daemon = Daemon::start(PROMPT_GUARD_SCRIPT, PROMPT_GUARD_SCRIPT)?;
    let mut client = daemon.client()?;
    let (project, _) = create_project_and_tab(&mut client, daemon.dir.path())?;

    client.send(&ClientMessage::LaunchAgent {
        project,
        tab: None,
        name: Some("guarded".to_owned()),
        agent: AgentKind::Claude,
        prompt: None,
        model: None,
        effort: None,
        permission: CronPermission::Standard,
        cwd: None,
    })?;
    let pane = match client.wait_for(|m| matches!(m, ServerMessage::AgentLaunched { .. }))? {
        ServerMessage::AgentLaunched { pane, .. } => pane.id,
        other => return Err(format!("unexpected: {other:?}").into()),
    };

    // Stage 1: idle DIM placeholder must NOT be flagged as a draft; multi-line text with embedded
    // paste-end marker is sanitized and wrapped in bracketed paste + CR.
    client.wait_screen_contains(pane, "Try \"write a test\"")?;
    client.send(&ClientMessage::SendPrompt {
        session: pane,
        text: "l1\nl2\x1b[201~ok".to_owned(),
        force: false,
    })?;
    client.wait_for(|m| matches!(m, ServerMessage::PromptSent { session } if *session == pane))?;

    let expected_stage1 = hex_encode(b"\x1b[200~l1\rl2ok\x1b[201~\r");
    client.wait_screen_contains(pane, &format!("STAGE1_HEX:{expected_stage1}"))?;

    // Stage 2: half-typed draft is refused when force=false, accepted when force=true.
    client.wait_screen_contains(pane, "half typed draft")?;
    client.send(&ClientMessage::SendPrompt {
        session: pane,
        text: "new prompt".to_owned(),
        force: false,
    })?;
    match client.wait_for(|m| matches!(m, ServerMessage::Error(_)))? {
        ServerMessage::Error(ProtocolError::DraftDetected { session, preview }) => {
            assert_eq!(session, pane);
            assert_eq!(preview, "half typed draft");
        }
        other => return Err(format!("expected DraftDetected, got {other:?}").into()),
    }

    client.send(&ClientMessage::SendPrompt {
        session: pane,
        text: "forced".to_owned(),
        force: true,
    })?;
    client.wait_for(|m| matches!(m, ServerMessage::PromptSent { session } if *session == pane))?;
    let expected_stage2 = hex_encode(b"\x1b[200~forced\x1b[201~\r");
    client.wait_screen_contains(pane, &format!("STAGE2_HEX:{expected_stage2}"))?;

    // Stage 3: open approval dialog is ALWAYS refused, even when force=true.
    client.wait_screen_contains(pane, "Do you want to proceed?")?;
    for force in [false, true] {
        client.send(&ClientMessage::SendPrompt {
            session: pane,
            text: "should not pass".to_owned(),
            force,
        })?;
        match client.wait_for(|m| matches!(m, ServerMessage::Error(_)))? {
            ServerMessage::Error(ProtocolError::PromptDialogOpen { session }) => {
                assert_eq!(session, pane);
            }
            other => {
                return Err(
                    format!("expected PromptDialogOpen (force={force}), got {other:?}").into(),
                );
            }
        }
    }
    Ok(())
}

#[test]
fn launch_agent_starts_claude_and_agy_in_existing_project_and_stop_agent_stops_them() -> TestResult {
    let daemon = Daemon::start(LAUNCH_AGENT_SCRIPT, LAUNCH_AGENT_SCRIPT)?;
    let mut client = daemon.client()?;
    let (project, existing_tab) = create_project_and_tab(&mut client, daemon.dir.path())?;

    // Launching in a non-existent project is refused.
    client.send(&ClientMessage::LaunchAgent {
        project: ProjectId(999),
        tab: None,
        name: None,
        agent: AgentKind::Claude,
        prompt: None,
        model: None,
        effort: None,
        permission: CronPermission::Standard,
        cwd: None,
    })?;
    assert!(matches!(
        client.wait_for(|m| matches!(m, ServerMessage::Error(_)))?,
        ServerMessage::Error(ProtocolError::UnknownProject {
            project: ProjectId(999)
        })
    ));

    // Flag-like model values and unknown efforts are rejected before launching.
    for (model, effort) in [
        (Some("--dangerously-skip-permissions"), None),
        (None, Some("--bad-effort")),
    ] {
        client.send(&ClientMessage::LaunchAgent {
            project,
            tab: None,
            name: None,
            agent: AgentKind::Claude,
            prompt: None,
            model: model.map(str::to_owned),
            effort: effort.map(str::to_owned),
            permission: CronPermission::Standard,
            cwd: None,
        })?;
        assert!(matches!(
            client.wait_for(|m| matches!(m, ServerMessage::Error(_)))?,
            ServerMessage::Error(ProtocolError::InvalidCommand { .. })
        ));
    }

    // Launch Claude in a new tab of the existing project.
    client.send(&ClientMessage::LaunchAgent {
        project,
        tab: None,
        name: Some("c-worker".to_owned()),
        agent: AgentKind::Claude,
        prompt: Some("fix build".to_owned()),
        model: Some("sonnet".to_owned()),
        effort: Some("medium".to_owned()),
        permission: CronPermission::AcceptEdits,
        cwd: None,
    })?;
    let (claude_pane, claude_tab) =
        match client.wait_for(|m| matches!(m, ServerMessage::AgentLaunched { .. }))? {
            ServerMessage::AgentLaunched { pane, tab } => (pane, tab),
            other => return Err(format!("unexpected: {other:?}").into()),
        };
    assert_eq!(claude_tab.project, project);
    assert_ne!(claude_tab.id, existing_tab);
    assert_eq!(claude_pane.name, "c-worker");

    let claude_screen = client.wait_screen_contains(claude_pane.id, "ARGV_END")?;
    assert!(claude_screen.contains("ARG:--model\nARG:sonnet"), "{claude_screen}");
    assert!(claude_screen.contains("ARG:--effort\nARG:medium"), "{claude_screen}");
    assert!(
        claude_screen.contains("ARG:--permission-mode\nARG:acceptEdits"),
        "{claude_screen}"
    );
    assert!(claude_screen.contains("ARG:fix build"), "{claude_screen}");

    // Launch agy into the existing tab.
    client.send(&ClientMessage::LaunchAgent {
        project,
        tab: Some(existing_tab),
        name: Some("a-worker".to_owned()),
        agent: AgentKind::Agy,
        prompt: Some("check logs".to_owned()),
        model: Some("gemini-4-neon-high".to_owned()),
        effort: None,
        permission: CronPermission::Plan,
        cwd: None,
    })?;
    let (agy_pane, agy_tab) =
        match client.wait_for(|m| matches!(m, ServerMessage::AgentLaunched { .. }))? {
            ServerMessage::AgentLaunched { pane, tab } => (pane, tab),
            other => return Err(format!("unexpected: {other:?}").into()),
        };
    assert_eq!(agy_tab.id, existing_tab);

    let agy_screen = client.wait_screen_contains(agy_pane.id, "ARGV_END")?;
    assert!(
        agy_screen.contains("ARG:--model\nARG:gemini-4-neon-high"),
        "{agy_screen}"
    );
    assert!(agy_screen.contains("ARG:--mode\nARG:plan"), "{agy_screen}");
    assert!(
        agy_screen.contains("ARG:--prompt-interactive\nARG:check logs"),
        "{agy_screen}"
    );

    // Graceful stop sends SIGINT so the trapped script prints GOT_SIGINT and exits cleanly (0).
    let mut feed = daemon.client()?;
    feed.send(&ClientMessage::SubscribeAgentFeed)?;
    feed.wait_for(|m| matches!(m, ServerMessage::AgentFeedSubscribed { .. }))?;

    client.send(&ClientMessage::StopAgent {
        session: claude_pane.id,
        force: false,
    })?;
    client.wait_for(|m| {
        matches!(
            m,
            ServerMessage::AgentStopped { session, forced: false } if *session == claude_pane.id
        )
    })?;
    match feed.wait_for(
        |m| matches!(m, ServerMessage::SessionExited { session, .. } if *session == claude_pane.id),
    )? {
        ServerMessage::SessionExited { exit_code, .. } => {
            assert_eq!(exit_code, Some(0), "trapped SIGINT must exit 0");
        }
        other => return Err(format!("unexpected: {other:?}").into()),
    }

    // Forced stop kills the agy pane and removes it.
    client.send(&ClientMessage::StopAgent {
        session: agy_pane.id,
        force: true,
    })?;
    client.wait_for(|m| {
        matches!(
            m,
            ServerMessage::AgentStopped { session, forced: true } if *session == agy_pane.id
        )
    })?;
    client.send(&ClientMessage::ListPanes)?;
    match client.wait_for(|m| matches!(m, ServerMessage::Panes { .. }))? {
        ServerMessage::Panes { panes } => {
            assert!(
                !panes.iter().any(|p| p.id == agy_pane.id),
                "force-stopped pane should be removed"
            );
        }
        other => return Err(format!("unexpected: {other:?}").into()),
    }
    Ok(())
}

fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}
