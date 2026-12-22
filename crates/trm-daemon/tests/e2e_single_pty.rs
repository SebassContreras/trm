//! Slice 1 E2E: a real shell on a real PTY, driven through the real `trm-daemon connect`
//! stdio bridge and Unix socket. Nothing in the daemon is mocked.

use std::{
    error::Error,
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use tempfile::TempDir;
use trm_proto::{
    ClientMessage, FrameError, MAX_PTY_CHUNK, PROTOCOL_VERSION, Placement, ProtocolError,
    ServerMessage, SessionId, TabId, read_frame, write_frame,
};

type TestResult = Result<(), Box<dyn Error>>;

const TIMEOUT: Duration = Duration::from_secs(15);
const BIN: &str = env!("CARGO_BIN_EXE_trm-daemon");

/// Owns the temp dir and kills the daemon (and with it every shell) even when a test fails.
struct Fixture {
    socket: std::path::PathBuf,
    daemon_pid: Option<u32>,
    dir: TempDir,
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        Ok(Self {
            socket: dir.path().join("state/daemon.sock"),
            daemon_pid: None,
            dir,
        })
    }

    fn client(&mut self) -> Result<Client, Box<dyn Error>> {
        self.client_with_shell(Some("/bin/sh"))
    }

    /// `shell: None` leaves `SHELL` unset, like `wsl.exe -e` does.
    fn client_with_shell(&mut self, shell: Option<&str>) -> Result<Client, Box<dyn Error>> {
        let mut client = Client::spawn(&self.socket, self.dir.path(), shell)?;
        client.send(&ClientMessage::Hello {
            version: PROTOCOL_VERSION,
        })?;
        match client.next_message()? {
            ServerMessage::Hello { daemon_pid, .. } => self.daemon_pid = Some(daemon_pid),
            other => return Err(format!("expected Hello, got {other:?}").into()),
        }
        Ok(client)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(pid) = self.daemon_pid.and_then(to_pid) {
            // Already gone is fine; killing the daemon closes every PTY master, which hangs
            // up the shells.
            let _ = kill_process(pid, Signal::KILL);
        }
    }
}

struct Client {
    child: Child,
    stdin: ChildStdin,
    frames: Receiver<Result<Option<ServerMessage>, FrameError>>,
    /// Everything received as `PtyOutput` so far and not yet consumed by `wait_for`.
    output: Vec<u8>,
    exited: Option<Option<i32>>,
}

impl Client {
    fn spawn(socket: &Path, home: &Path, shell: Option<&str>) -> Result<Self, Box<dyn Error>> {
        let mut command = Command::new(BIN);
        command
            .args(["connect", "--socket"])
            .arg(socket)
            // Deterministic profile: no user dotfiles are read from the temp HOME.
            .env("HOME", home)
            .env_remove("LANG")
            .env_remove("LC_ALL");
        match shell {
            Some(shell) => command.env("SHELL", shell),
            None => command.env_remove("SHELL"),
        };
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let stdin = child.stdin.take().ok_or("stdin was not piped")?;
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
            output: Vec::new(),
            exited: None,
        })
    }

    fn send(&mut self, message: &ClientMessage) -> Result<(), Box<dyn Error>> {
        write_frame(&mut self.stdin, message)?;
        Ok(())
    }

    fn next_message(&mut self) -> Result<ServerMessage, Box<dyn Error>> {
        match self.frames.recv_timeout(TIMEOUT)? {
            Ok(Some(message)) => Ok(message),
            Ok(None) => Err("connection closed".into()),
            Err(e) => Err(e.into()),
        }
    }

    fn ensure_tab(&mut self) -> Result<TabId, Box<dyn Error>> {
        self.send(&ClientMessage::ListTabs)?;
        let tabs = loop {
            match self.next_message()? {
                ServerMessage::Tabs { tabs } => break tabs,
                ServerMessage::PtyOutput { .. } => {}
                other => return Err(format!("expected Tabs, got {other:?}").into()),
            }
        };
        if let Some(tab) = tabs.first() {
            return Ok(tab.id);
        }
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
        match self.next_message()? {
            ServerMessage::TabCreated { tab } => Ok(tab.id),
            other => Err(format!("expected TabCreated, got {other:?}").into()),
        }
    }

    fn create_session(&mut self, cols: u16, rows: u16) -> Result<SessionId, Box<dyn Error>> {
        let tab = self.ensure_tab()?;
        self.send(&ClientMessage::CreatePane {
            tab,
            name: None,
            cols,
            rows,
            placement: Placement::Beside,
            command: None,
            cwd: None,
        })?;
        match self.next_message()? {
            ServerMessage::PaneCreated { pane, .. } => Ok(pane.id),
            other => Err(format!("expected PaneCreated, got {other:?}").into()),
        }
    }

    fn type_line(&mut self, session: SessionId, line: &str) -> Result<(), Box<dyn Error>> {
        self.send(&ClientMessage::PtyInput {
            session,
            data: format!("{line}\n").into_bytes(),
        })
    }

    /// Reads server messages until the accumulated output satisfies `found`, then returns
    /// the output up to and including the match and keeps the rest for later waits.
    fn wait_for(
        &mut self,
        what: &str,
        found: impl Fn(&str) -> Option<usize>,
    ) -> Result<String, Box<dyn Error>> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let text = String::from_utf8_lossy(&self.output).into_owned();
            if let Some(end) = found(&text) {
                let consumed = text[..end].to_owned();
                self.output.drain(..consumed.len());
                return Ok(consumed);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.frames.recv_timeout(remaining) {
                Ok(Ok(Some(ServerMessage::PtyOutput { data, .. }))) => self.output.extend(data),
                Ok(Ok(Some(ServerMessage::SessionExited { exit_code, .. }))) => {
                    self.exited = Some(exit_code);
                }
                Ok(Ok(Some(_))) => {}
                Ok(Ok(None)) => {
                    return Err(format!("connection closed while waiting for {what}").into());
                }
                Ok(Err(e)) => return Err(e.into()),
                Err(RecvTimeoutError::Timeout) => {
                    return Err(
                        format!("timed out waiting for {what}; output so far: {text:?}").into(),
                    );
                }
                Err(RecvTimeoutError::Disconnected) => return Err("reader thread ended".into()),
            }
        }
    }

    /// Waits until `needle` appears and returns the output up to its end.
    fn wait_for_text(&mut self, needle: &str) -> Result<String, Box<dyn Error>> {
        self.wait_for(needle, |text| text.find(needle).map(|i| i + needle.len()))
    }

    fn wait_for_exit(&mut self) -> Result<Option<i32>, Box<dyn Error>> {
        let deadline = Instant::now() + TIMEOUT;
        while self.exited.is_none() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.frames.recv_timeout(remaining)? {
                Ok(Some(ServerMessage::PtyOutput { data, .. })) => self.output.extend(data),
                Ok(Some(ServerMessage::SessionExited { exit_code, .. })) => {
                    self.exited = Some(exit_code);
                }
                Ok(Some(_)) => {}
                Ok(None) => return Err("connection closed before SessionExited".into()),
                Err(e) => return Err(e.into()),
            }
        }
        self.exited.ok_or_else(|| "no exit recorded".into())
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

/// Asks the shell for its own pid. The tag is part of the output only (the echoed command
/// line contains the literal `$$`), so the echo cannot be mistaken for the answer.
fn shell_pid_of(client: &mut Client, session: SessionId, tag: &str) -> Result<u32, Box<dyn Error>> {
    client.type_line(session, &format!("echo {tag}:$$:"))?;
    let prefix = format!("\r\n{tag}:");
    let consumed = client.wait_for("the shell pid", |text| {
        let at = text.find(&prefix)? + prefix.len();
        let len = text[at..].find(':')?;
        let all_digits = text[at..at + len].bytes().all(|b| b.is_ascii_digit());
        (len > 0 && all_digits).then_some(at + len + 1)
    })?;
    let at = consumed.rfind(&prefix).ok_or("prefix missing")? + prefix.len();
    Ok(consumed[at..].trim_end_matches(':').parse()?)
}

#[test]
fn first_prompt_is_delivered_without_any_input() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut client = fx.client()?;
    client.create_session(80, 24)?;
    // Nothing was typed: this only arrives if the client was subscribed before the shell ran.
    client.wait_for_text("$ ")?;
    Ok(())
}

#[test]
fn echo_roundtrip_and_resize_reach_the_real_pty() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut client = fx.client()?;
    let session = client.create_session(80, 24)?;
    client.wait_for_text("$ ")?;

    client.type_line(session, "echo trm-slice1-ok")?;
    client.wait_for_text("\r\ntrm-slice1-ok\r\n")?;

    client.type_line(session, "stty size")?;
    client.wait_for_text("\r\n24 80\r\n")?;

    client.send(&ClientMessage::Resize {
        session,
        cols: 100,
        rows: 30,
    })?;
    client.type_line(session, "stty size")?;
    client.wait_for_text("\r\n30 100\r\n")?;
    Ok(())
}

#[test]
fn a_cursor_position_query_gets_exactly_one_reply() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut client = fx.client()?;
    let session = client.create_session(80, 24)?;
    client.wait_for_text("$ ")?;

    // The shell asks the terminal where the cursor is, then dumps whatever arrived on its
    // stdin as hex. The markers are computed (`$((7*6))`) so the echoed command line cannot
    // be mistaken for the output.
    client.type_line(
        session,
        "stty raw -echo; echo QQ$((7*6)); printf '\\033[6n'; sleep 0.5; \
         dd bs=256 count=1 iflag=nonblock 2>/dev/null | od -An -tx1; echo ZZ$((7*6)); stty sane",
    )?;
    let dump = client.wait_for_text("ZZ42")?;
    let between = dump.split("QQ42").nth(1).ok_or("start marker missing")?;
    let hex = between.split("ZZ42").next().ok_or("end marker missing")?;
    // The query itself is echoed back as output (`ESC [ 6 n`) ahead of the hex dump.
    let hex = hex.replace("\u{1b}[6n", "");
    let bytes: Vec<&str> = hex.split_whitespace().collect();

    assert!(
        bytes.starts_with(&["1b", "5b"]),
        "reply should start with ESC [: {bytes:?}"
    );
    assert_eq!(
        bytes.iter().filter(|b| **b == "52").count(),
        1,
        "one cursor report expected: {bytes:?}"
    );
    assert_eq!(
        bytes.last(),
        Some(&"52"),
        "nothing may follow the reply: {bytes:?}"
    );
    Ok(())
}

#[test]
fn the_shell_exit_code_is_reported() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut client = fx.client()?;
    let session = client.create_session(80, 24)?;
    client.wait_for_text("$ ")?;

    client.type_line(session, "exit 3")?;
    assert_eq!(client.wait_for_exit()?, Some(3));

    // The session is gone from the daemon once its shell has exited.
    client.send(&ClientMessage::Attach { session })?;
    loop {
        match client.next_message()? {
            ServerMessage::Error(ProtocolError::UnknownSession { session: s }) if s == session => {
                return Ok(());
            }
            ServerMessage::PtyOutput { .. } => {}
            other => return Err(format!("expected UnknownSession, got {other:?}").into()),
        }
    }
}

#[test]
fn the_shell_survives_its_client_and_can_be_reattached() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut first = fx.client()?;
    let session = first.create_session(80, 24)?;
    first.wait_for_text("$ ")?;
    let shell_pid = shell_pid_of(&mut first, session, "P1")?;
    drop(first);
    thread::sleep(Duration::from_millis(300));
    assert!(is_alive(shell_pid), "the shell died with its first client");

    let mut second = fx.client()?;
    second.send(&ClientMessage::Attach { session })?;
    match second.next_message()? {
        ServerMessage::Attached { session: s } if s == session => {}
        other => return Err(format!("expected Attached, got {other:?}").into()),
    }
    assert_eq!(
        shell_pid_of(&mut second, session, "P2")?,
        shell_pid,
        "same shell expected"
    );
    Ok(())
}

#[test]
fn invalid_requests_get_typed_errors_and_keep_the_connection_usable() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut client = fx.client()?;

    client.send(&ClientMessage::PtyInput {
        session: SessionId(999),
        data: b"x".to_vec(),
    })?;
    assert_eq!(
        client.next_message()?,
        ServerMessage::Error(ProtocolError::UnknownSession {
            session: SessionId(999)
        })
    );

    let tab = client.ensure_tab()?;
    client.send(&ClientMessage::CreatePane {
        tab,
        name: None,
        cols: 0,
        rows: 24,
        placement: Placement::Beside,
        command: None,
        cwd: None,
    })?;
    assert_eq!(
        client.next_message()?,
        ServerMessage::Error(ProtocolError::InvalidSize { cols: 0, rows: 24 })
    );

    let session = client.create_session(80, 24)?;
    client.send(&ClientMessage::PtyInput {
        session,
        data: vec![b'a'; MAX_PTY_CHUNK + 1],
    })?;
    loop {
        match client.next_message()? {
            ServerMessage::Error(ProtocolError::PayloadTooLarge { len }) => {
                assert_eq!(len, (MAX_PTY_CHUNK + 1) as u64);
                break;
            }
            ServerMessage::PtyOutput { .. } => {}
            other => return Err(format!("expected PayloadTooLarge, got {other:?}").into()),
        }
    }

    client.send(&ClientMessage::Ping { seq: 5 })?;
    loop {
        match client.next_message()? {
            ServerMessage::Pong { seq: 5 } => return Ok(()),
            ServerMessage::PtyOutput { .. } => {}
            other => return Err(format!("expected Pong, got {other:?}").into()),
        }
    }
}

#[test]
fn without_shell_in_the_environment_the_passwd_shell_starts_with_a_utf8_locale() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut client = fx.client_with_shell(None)?;
    let session = client.create_session(80, 24)?;

    // Whatever the user's login shell is (sh, bash, zsh), a working one must come up.
    client.type_line(session, "echo ok-$((20+22))")?;
    client.wait_for_text("ok-42")?;
    client.type_line(session, "echo lang-$LANG-end")?;
    client.wait_for_text("lang-C.UTF-8-end")?;
    Ok(())
}
