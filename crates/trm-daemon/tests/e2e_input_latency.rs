//! Real E2E tests for interactive PTY input latency, adaptive burst coalescing,
//! and non-blocking `PtyInput` alongside slow background RPCs (`GitStatus`, `ListProcesses`).

use std::{
    error::Error,
    io::BufReader,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};

use rustix::process::{Pid, Signal, kill_process};
use tempfile::TempDir;
use trm_proto::{
    ClientMessage, PROTOCOL_VERSION, Placement, ServerMessage, SessionId, read_frame, write_frame,
};

type TestResult = Result<(), Box<dyn Error>>;

const BIN: &str = env!("CARGO_BIN_EXE_trm-daemon");

struct BridgeClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    daemon_pid: u32,
    _dir: TempDir,
}

impl BridgeClient {
    fn spawn() -> Result<Self, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let socket = dir.path().join("state/daemon.sock");
        let mut child = Command::new(BIN)
            .args(["connect", "--socket"])
            .arg(&socket)
            .env("HOME", dir.path())
            .env("SHELL", "/bin/sh")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let mut stdin = child.stdin.take().ok_or("stdin not piped")?;
        let mut stdout = BufReader::new(child.stdout.take().ok_or("stdout not piped")?);
        write_frame(
            &mut stdin,
            &ClientMessage::Hello {
                version: PROTOCOL_VERSION,
            },
        )?;
        let daemon_pid = match read_frame::<ServerMessage, _>(&mut stdout)? {
            Some(ServerMessage::Hello { daemon_pid, .. }) => daemon_pid,
            other => return Err(format!("expected Hello, got {other:?}").into()),
        };
        Ok(Self {
            child,
            stdin,
            stdout,
            daemon_pid,
            _dir: dir,
        })
    }

    fn send(&mut self, msg: &ClientMessage) -> TestResult {
        write_frame(&mut self.stdin, msg)?;
        Ok(())
    }

    fn next_message(&mut self) -> Result<ServerMessage, Box<dyn Error>> {
        read_frame::<ServerMessage, _>(&mut self.stdout)?
            .ok_or_else(|| "bridge closed unexpectedly".into())
    }

    fn create_session(&mut self) -> Result<SessionId, Box<dyn Error>> {
        self.send(&ClientMessage::CreateProject {
            name: "test".to_owned(),
            root: "/tmp".to_owned(),
        })?;
        let project = match self.next_message()? {
            ServerMessage::ProjectCreated { project } => project.id,
            other => return Err(format!("expected ProjectCreated, got {other:?}").into()),
        };
        self.send(&ClientMessage::CreateTab {
            project,
            title: "main".to_owned(),
        })?;
        let tab = match self.next_message()? {
            ServerMessage::TabCreated { tab } => tab.id,
            other => return Err(format!("expected TabCreated, got {other:?}").into()),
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
        loop {
            match self.next_message()? {
                ServerMessage::PaneCreated { pane, .. } => return Ok(pane.id),
                ServerMessage::PtyOutput { .. } | ServerMessage::AgentStatus { .. } => continue,
                other => return Err(format!("expected PaneCreated, got {other:?}").into()),
            }
        }
    }

    fn wait_for_output(&mut self, session: SessionId, needle: &[u8]) -> Result<usize, Box<dyn Error>> {
        let mut acc = Vec::new();
        let mut frames = 0usize;
        loop {
            match self.next_message()? {
                ServerMessage::PtyOutput {
                    session: id, data, ..
                } if id == session => {
                    frames += 1;
                    acc.extend_from_slice(&data);
                    if acc.windows(needle.len()).any(|w| w == needle) {
                        return Ok(frames);
                    }
                }
                _ => continue,
            }
        }
    }
}

impl Drop for BridgeClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(pid) = i32::try_from(self.daemon_pid).ok().and_then(Pid::from_raw) {
            let _ = kill_process(pid, Signal::KILL);
        }
    }
}

#[test]
fn interactive_keystrokes_flush_without_waiting_full_batch_window() -> TestResult {
    let mut client = BridgeClient::spawn()?;
    let session = client.create_session()?;

    // Put the PTY into raw no-echo cat so each byte is echoed immediately by cat.
    client.send(&ClientMessage::PtyInput {
        session,
        data: b"stty raw -echo; printf '__READY__'; exec cat\r".to_vec(),
    })?;
    client.wait_for_output(session, b"__READY__")?;

    // Wait past INTERACTIVE_IDLE so each single keystroke exercises the interactive path.
    let mut samples = Vec::new();
    for i in 0..15u8 {
        std::thread::sleep(Duration::from_millis(20));
        let ch = b'a' + (i % 26);
        let t0 = Instant::now();
        client.send(&ClientMessage::PtyInput {
            session,
            data: vec![ch],
        })?;
        client.wait_for_output(session, &[ch])?;
        samples.push(t0.elapsed());
    }
    samples.sort();
    let median = samples[samples.len() / 2];
    // Previously this was always >= 4.3 ms due to unconditionally sleeping BATCH_WINDOW.
    // Adaptive batching flushes immediately, so median stays well under 3 ms even in debug.
    assert!(
        median < Duration::from_millis(3),
        "interactive echo median was {:?} (samples={samples:?})",
        median
    );
    Ok(())
}

#[test]
fn sustained_burst_still_coalesces_into_batched_frames() -> TestResult {
    let mut client = BridgeClient::spawn()?;
    let session = client.create_session()?;

    client.send(&ClientMessage::PtyInput {
        session,
        data: b"seq 1 5000; echo __BURST_DONE__\r".to_vec(),
    })?;
    let frames = client.wait_for_output(session, b"__BURST_DONE__")?;
    // 5000 lines (~24 KiB) must coalesce into a handful of frames, never one frame per line.
    assert!(
        frames < 50,
        "expected burst coalescing (<50 frames), got {frames} frames"
    );
    Ok(())
}

#[test]
fn slow_rpcs_do_not_head_of_line_block_pty_input() -> TestResult {
    let mut client = BridgeClient::spawn()?;
    let session = client.create_session()?;
    client.send(&ClientMessage::PtyInput {
        session,
        data: b"stty raw -echo; printf '__READY__'; exec cat\r".to_vec(),
    })?;
    client.wait_for_output(session, b"__READY__")?;

    // Find the default project id created with the session.
    client.send(&ClientMessage::ListProjects)?;
    let project = loop {
        match client.next_message()? {
            ServerMessage::Projects { projects } => {
                break projects.first().ok_or("no project")?.id;
            }
            _ => continue,
        }
    };

    std::thread::sleep(Duration::from_millis(20));
    // Queue slow RPCs (ListProcesses + GitStatus) right before an interactive PtyInput.
    client.send(&ClientMessage::ListProcesses)?;
    client.send(&ClientMessage::GitStatus {
        project,
        session: None,
    })?;
    let t0 = Instant::now();
    client.send(&ClientMessage::PtyInput {
        session,
        data: b"Z".to_vec(),
    })?;

    let mut saw_echo_at = None;
    let mut saw_processes = false;
    let mut saw_git = false;
    while saw_echo_at.is_none() || !saw_processes || !saw_git {
        match client.next_message()? {
            ServerMessage::PtyOutput { data, .. } if data.contains(&b'Z') => {
                saw_echo_at.get_or_insert_with(|| t0.elapsed());
            }
            ServerMessage::Processes { .. } => saw_processes = true,
            ServerMessage::GitStatus { .. }
            | ServerMessage::Error(trm_proto::ProtocolError::NotAGitRepository { .. }) => {
                saw_git = true;
            }
            _ => {}
        }
    }
    let echo = saw_echo_at.ok_or("missing echo")?;
    assert!(
        echo < Duration::from_millis(15),
        "PtyInput echo was delayed by slow RPCs: {echo:?}"
    );
    Ok(())
}
