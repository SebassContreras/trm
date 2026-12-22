//! Slice 2 E2E: sessions outlive their clients, a reattaching client gets the exact terminal
//! state from a daemon-side `Snapshot`, and a client that stops reading is resynchronized
//! without slowing the shell or the other clients. Real daemon, real PTY, real stdio bridge.

use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

use alacritty_terminal::{
    event::VoidListener,
    grid::Dimensions,
    index::{Column, Line},
    term::{Config, Term, TermMode, cell::Flags},
    vte::ansi::Processor,
};
use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use tempfile::TempDir;
use trm_proto::{
    ClientMessage, FrameError, PROTOCOL_VERSION, Placement, ServerMessage, SessionId, read_frame,
    write_frame,
};

type TestResult = Result<(), Box<dyn Error>>;

const TIMEOUT: Duration = Duration::from_secs(30);
const QUIET: Duration = Duration::from_millis(600);
const BIN: &str = env!("CARGO_BIN_EXE_trm-daemon");
const COLS: u16 = 80;
const ROWS: u16 = 24;
const SCROLLBACK: usize = 10_000;

struct Fixture {
    socket: PathBuf,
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
        let mut client = Client::spawn(&self.socket, self.dir.path())?;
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
            // Killing the daemon closes every PTY master, which hangs up the shells.
            let _ = kill_process(pid, Signal::KILL);
        }
    }
}

/// What a terminal shows, comparable across emulators: one trimmed string per line of
/// scrollback and screen, plus the cursor and the modes a snapshot must carry.
#[derive(Debug, PartialEq, Eq)]
struct State {
    history: usize,
    lines: Vec<String>,
    cursor: (i32, usize),
    alt_screen: bool,
    show_cursor: bool,
    app_cursor: bool,
    bracketed_paste: bool,
}

/// The client side of the protocol: an emulator fed like `trm-ui` feeds its own.
struct Mirror {
    term: Term<VoidListener>,
    processor: Processor,
    /// Last output batch applied, to check that batches arrive in order and without gaps.
    seq: Option<u64>,
    snapshots: usize,
}

struct Size(usize, usize);

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.1
    }
    fn screen_lines(&self) -> usize {
        self.1
    }
    fn columns(&self) -> usize {
        self.0
    }
}

impl Mirror {
    fn new() -> Self {
        Self {
            term: Term::new(
                Config::default(),
                &Size(usize::from(COLS), usize::from(ROWS)),
                VoidListener,
            ),
            processor: Processor::default(),
            seq: None,
            snapshots: 0,
        }
    }

    /// Applies a server message the way a client must. Returns whether it touched the screen.
    fn apply(&mut self, message: &ServerMessage) -> Result<bool, Box<dyn Error>> {
        match message {
            ServerMessage::PtyOutput { seq, data, .. } => {
                if let Some(last) = self.seq
                    && *seq != last + 1
                {
                    return Err(format!("output batch {seq} followed batch {last}").into());
                }
                self.seq = Some(*seq);
                self.processor.advance(&mut self.term, data);
                Ok(true)
            }
            ServerMessage::Snapshot {
                seq,
                cols,
                rows,
                data,
                ..
            } => {
                self.term
                    .resize(Size(usize::from(*cols), usize::from(*rows)));
                self.processor.advance(&mut self.term, data);
                self.seq = Some(*seq);
                self.snapshots += 1;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn state(&self) -> State {
        let grid = self.term.grid();
        let first = -i32::try_from(grid.history_size()).unwrap_or(0);
        let last = i32::try_from(grid.screen_lines()).unwrap_or(0);
        let lines = (first..last)
            .map(|line| {
                let row = &grid[Line(line)];
                let mut text = String::new();
                for column in 0..grid.columns() {
                    let cell = &row[Column(column)];
                    if !cell
                        .flags
                        .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                    {
                        text.push(cell.c);
                    }
                }
                text.trim_end().to_owned()
            })
            .collect();
        let mode = self.term.mode();
        State {
            history: grid.history_size(),
            lines,
            cursor: (grid.cursor.point.line.0, grid.cursor.point.column.0),
            alt_screen: mode.contains(TermMode::ALT_SCREEN),
            show_cursor: mode.contains(TermMode::SHOW_CURSOR),
            app_cursor: mode.contains(TermMode::APP_CURSOR),
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
        }
    }

    fn screen_text(&self) -> String {
        self.state().lines.join("\n")
    }
}

struct Client {
    child: Child,
    stdin: ChildStdin,
    frames: Receiver<Result<Option<ServerMessage>, FrameError>>,
    mirror: Mirror,
}

impl Client {
    fn spawn(socket: &Path, home: &Path) -> Result<Self, Box<dyn Error>> {
        let mut child = Command::new(BIN)
            .args(["connect", "--socket"])
            .arg(socket)
            // Deterministic profile: no user dotfiles are read from the temp HOME.
            .env("HOME", home)
            .env("SHELL", "/bin/sh")
            .env("PS1", "$ ")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let stdin = child.stdin.take().ok_or("stdin was not piped")?;
        let mut stdout = child.stdout.take().ok_or("stdout was not piped")?;
        // Bounded on purpose: a client that does not call `next_message` must stop reading the
        // bridge's pipe, which is how the stalled-client test makes a client stall.
        let (tx, frames) = mpsc::sync_channel(4);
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
            mirror: Mirror::new(),
        })
    }

    fn send(&mut self, message: &ClientMessage) -> Result<(), Box<dyn Error>> {
        write_frame(&mut self.stdin, message)?;
        Ok(())
    }

    fn next_message(&mut self) -> Result<ServerMessage, Box<dyn Error>> {
        self.next_within(TIMEOUT)?
            .ok_or_else(|| "timed out waiting for a message".into())
    }

    /// The next message, applied to the mirror; `None` if nothing arrived within `wait`.
    fn next_within(&mut self, wait: Duration) -> Result<Option<ServerMessage>, Box<dyn Error>> {
        match self.frames.recv_timeout(wait) {
            Ok(Ok(Some(message))) => {
                self.mirror.apply(&message)?;
                Ok(Some(message))
            }
            Ok(Ok(None)) => Err("connection closed".into()),
            Ok(Err(e)) => Err(e.into()),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err("reader thread ended".into()),
        }
    }

    /// Reads until the mirror's screen text contains `needle`.
    fn wait_for_screen(&mut self, needle: &str) -> Result<(), Box<dyn Error>> {
        let deadline = Instant::now() + TIMEOUT;
        while !self.mirror.screen_text().contains(needle) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if self.next_within(remaining)?.is_none() {
                return Err(format!(
                    "timed out waiting for {needle:?}; screen:\n{}",
                    self.mirror.screen_text()
                )
                .into());
            }
        }
        Ok(())
    }

    /// Reads until the last non-empty screen line is a bare `$` prompt (the state trims the
    /// trailing space).
    fn wait_for_prompt(&mut self) -> Result<(), Box<dyn Error>> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let lines = self.mirror.state().lines;
            if lines
                .iter()
                .rev()
                .find(|l| !l.is_empty())
                .is_some_and(|l| l == "$")
            {
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if self.next_within(remaining)?.is_none() {
                return Err(format!("no prompt; screen:\n{}", lines.join("\n")).into());
            }
        }
    }

    /// Reads until the session has been silent for [`QUIET`].
    fn settle(&mut self) -> Result<(), Box<dyn Error>> {
        let deadline = Instant::now() + TIMEOUT;
        while self.next_within(QUIET)?.is_some() {
            if Instant::now() > deadline {
                return Err("the session never went quiet".into());
            }
        }
        Ok(())
    }

    fn create_session(&mut self) -> Result<SessionId, Box<dyn Error>> {
        self.send(&ClientMessage::ListTabs)?;
        let tabs = loop {
            match self.next_message()? {
                ServerMessage::Tabs { tabs } => break tabs,
                ServerMessage::PtyOutput { .. } => {}
                other => return Err(format!("expected Tabs, got {other:?}").into()),
            }
        };
        let tab = if let Some(tab) = tabs.first() {
            tab.id
        } else {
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
                ServerMessage::TabCreated { tab } => tab.id,
                other => return Err(format!("expected TabCreated, got {other:?}").into()),
            }
        };
        self.send(&ClientMessage::CreatePane {
            tab,
            name: None,
            cols: COLS,
            rows: ROWS,
            placement: Placement::Beside,
            command: None,
            cwd: None,
        })?;
        match self.next_message()? {
            ServerMessage::PaneCreated { pane, .. } => Ok(pane.id),
            other => Err(format!("expected PaneCreated, got {other:?}").into()),
        }
    }

    /// Attaches and consumes `Attached` and the first `Snapshot`.
    fn attach(&mut self, session: SessionId) -> Result<(), Box<dyn Error>> {
        self.send(&ClientMessage::Attach { session })?;
        match self.next_message()? {
            ServerMessage::Attached { session: s } if s == session => {}
            other => return Err(format!("expected Attached, got {other:?}").into()),
        }
        match self.next_message()? {
            ServerMessage::Snapshot { session: s, .. } if s == session => Ok(()),
            other => Err(format!("expected Snapshot, got {other:?}").into()),
        }
    }

    fn type_line(&mut self, session: SessionId, line: &str) -> Result<(), Box<dyn Error>> {
        self.send(&ClientMessage::PtyInput {
            session,
            data: format!("{line}\n").into_bytes(),
        })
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

/// Resident memory of a process in KiB, from `/proc`.
fn rss_kib(pid: u32) -> Result<u64, Box<dyn Error>> {
    let status = fs::read_to_string(format!("/proc/{pid}/status"))?;
    let line = status
        .lines()
        .find(|l| l.starts_with("VmRSS:"))
        .ok_or("no VmRSS line")?;
    Ok(line
        .split_whitespace()
        .nth(1)
        .ok_or("malformed VmRSS line")?
        .parse()?)
}

fn assert_same_state(actual: &State, expected: &State) {
    assert_eq!(actual.history, expected.history, "scrollback length");
    assert_eq!(actual.cursor, expected.cursor, "cursor position");
    assert_eq!(
        (
            actual.alt_screen,
            actual.show_cursor,
            actual.app_cursor,
            actual.bracketed_paste
        ),
        (
            expected.alt_screen,
            expected.show_cursor,
            expected.app_cursor,
            expected.bracketed_paste
        ),
        "terminal modes"
    );
    // Report the first differing line instead of dumping 10,000 of them.
    assert_eq!(actual.lines.len(), expected.lines.len(), "line count");
    if let Some(at) = (0..actual.lines.len()).find(|&i| actual.lines[i] != expected.lines[i]) {
        panic!(
            "line {at} differs: {:?} vs {:?}",
            actual.lines[at], expected.lines[at]
        );
    }
}

/// Asks the shell for its own pid; the tag only appears in the output, not in the echo.
fn shell_pid_of(client: &mut Client, session: SessionId, tag: &str) -> Result<u32, Box<dyn Error>> {
    client.type_line(session, &format!("echo {tag}$((40+2)):$$:"))?;
    let prefix = format!("{tag}42:");
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let screen = client.mirror.screen_text();
        for line in screen.lines() {
            if let Some(rest) = line.strip_prefix(&prefix)
                && let Some(pid) = rest.strip_suffix(':')
                && let Ok(pid) = pid.parse()
            {
                return Ok(pid);
            }
        }
        if client
            .next_within(deadline.saturating_duration_since(Instant::now()))?
            .is_none()
        {
            return Err(format!("no shell pid; screen:\n{screen}").into());
        }
    }
}

#[test]
fn reattach_restores_the_exact_screen_and_scrollback_of_a_live_shell() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut first = fx.client()?;
    let session = first.create_session()?;
    first.wait_for_prompt()?;
    let shell_pid = shell_pid_of(&mut first, session, "P")?;

    // Far more than the scrollback holds, plus a colored line and a non-ASCII one.
    first.type_line(
        session,
        "seq 1 50000; printf '\\033[1;31mred-bold\\033[0m \\033[48;2;1;2;3mrgb-bg\\033[0m caf\\303\\251 \\344\\275\\240\\345\\245\\275\\n'; echo END$((40+2))",
    )?;
    first.wait_for_screen("END42")?;
    first.settle()?;
    let before = first.mirror.state();
    assert_eq!(
        before.history, SCROLLBACK,
        "the burst should fill the scrollback"
    );
    assert!(
        before
            .lines
            .iter()
            .any(|l| l.contains("red-bold rgb-bg café 你好")),
        "formatted line missing"
    );
    drop(first);

    thread::sleep(Duration::from_millis(300));
    assert!(is_alive(shell_pid), "the shell died with its client");

    let mut second = fx.client()?;
    second.attach(session)?;
    assert_same_state(&second.mirror.state(), &before);

    // The reattached client is live: it sees new output and the shell is the same process.
    assert_eq!(shell_pid_of(&mut second, session, "Q")?, shell_pid);
    Ok(())
}

#[test]
fn reattach_restores_an_alternate_screen_program_and_its_modes() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut first = fx.client()?;
    let session = first.create_session()?;
    first.wait_for_prompt()?;

    // A minimal full-screen program: the primary screen has a line, then the program enters
    // the alternate screen, draws, hides the cursor and turns on app-cursor and paste modes.
    first.type_line(
        session,
        "echo primary-$((40+2)); sleep 1; \
         printf '\\033[?1049h\\033[2J\\033[5;10Halt-screen-text\\033[?1h\\033[?2004h\\033[?25l\\033[7;3H'; \
         sleep 5; printf '\\033[?25h\\033[?1l\\033[?2004l\\033[?1049l'; echo back-$((40+2))",
    )?;
    first.wait_for_screen("alt-screen-text")?;
    first.settle()?;
    let before = first.mirror.state();
    assert!(
        before.alt_screen,
        "the program should be on the alternate screen"
    );
    assert!(!before.show_cursor && before.app_cursor && before.bracketed_paste);
    drop(first);

    let mut second = fx.client()?;
    second.attach(session)?;
    assert_same_state(&second.mirror.state(), &before);

    // When the program leaves the alternate screen the primary screen must be intact.
    second.wait_for_screen("back-42")?;
    let after = second.mirror.state();
    assert!(!after.alt_screen);
    assert!(
        after.lines.iter().any(|l| l == "primary-42"),
        "primary screen content lost: {:?}",
        after.lines
    );
    assert!(!after.lines.iter().any(|l| l.contains("alt-screen-text")));
    assert!(after.show_cursor && !after.app_cursor && !after.bracketed_paste);
    Ok(())
}

#[test]
fn detach_stops_output_without_stopping_the_shell() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut client = fx.client()?;
    let session = client.create_session()?;
    client.wait_for_prompt()?;

    client.send(&ClientMessage::Detach { session })?;
    client.send(&ClientMessage::Ping { seq: 1 })?;
    loop {
        if let ServerMessage::Pong { seq: 1 } = client.next_message()? {
            break;
        }
    }
    let silent = client.mirror.seq;

    let mut other = fx.client()?;
    other.attach(session)?;
    other.type_line(session, "echo while-detached-$((40+2))")?;
    other.wait_for_screen("while-detached-42")?;

    // Nothing for the detached connection, even after it asked again: still no output.
    client.send(&ClientMessage::Ping { seq: 2 })?;
    loop {
        match client.next_message()? {
            ServerMessage::Pong { seq: 2 } => break,
            ServerMessage::PtyOutput { .. } => return Err("output after Detach".into()),
            _ => {}
        }
    }
    assert_eq!(client.mirror.seq, silent);
    Ok(())
}

#[test]
fn a_stalled_client_is_resynced_and_never_slows_the_shell_or_other_clients() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut fast = fx.client()?;
    let session = fast.create_session()?;
    fast.wait_for_prompt()?;

    // The slow client attaches, then stops reading altogether.
    let mut slow = fx.client()?;
    slow.attach(session)?;
    let slow_snapshots_before = slow.mirror.snapshots;

    // ~7 MB of output: far more than the pipe, the socket and the bounded queue can hold.
    let started = Instant::now();
    fast.type_line(session, "seq 1 1000000; echo DONE$((40+2))")?;
    fast.wait_for_screen("DONE42")?;
    let burst = started.elapsed();
    assert!(
        burst < Duration::from_secs(25),
        "the burst took {burst:?}; the stalled client held the shell back"
    );

    // Another connection is served promptly while the stalled client still has not read.
    let pinged = Instant::now();
    fast.send(&ClientMessage::Ping { seq: 9 })?;
    loop {
        if let ServerMessage::Pong { seq: 9 } = fast.next_message()? {
            break;
        }
    }
    assert!(pinged.elapsed() < Duration::from_secs(2), "ping was slow");

    let daemon_pid = fx.daemon_pid.ok_or("daemon pid unknown")?;
    let rss = rss_kib(daemon_pid)?;
    assert!(rss < 256 * 1024, "daemon uses {rss} KiB after the burst");

    // The slow client wakes up: it must converge to the exact live state through a Snapshot.
    fast.settle()?;
    slow.settle()?;
    assert!(
        slow.mirror.snapshots > slow_snapshots_before,
        "the stalled client was never resynchronized"
    );
    assert_same_state(&slow.mirror.state(), &fast.mirror.state());
    Ok(())
}

#[test]
fn list_panes_reports_only_live_panes_in_order() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut client = fx.client()?;
    let list = |client: &mut Client| -> Result<Vec<SessionId>, Box<dyn Error>> {
        client.send(&ClientMessage::ListPanes)?;
        loop {
            if let ServerMessage::Panes { panes } = client.next_message()? {
                return Ok(panes
                    .into_iter()
                    .filter(|p| p.running)
                    .map(|p| p.id)
                    .collect());
            }
        }
    };
    assert_eq!(list(&mut client)?, vec![]);

    // One client per session: a mirror follows a single session's output.
    let first = client.create_session()?;
    let mut other = fx.client()?;
    let second = other.create_session()?;
    assert_eq!(list(&mut client)?, vec![first, second]);

    // A client that created nothing finds them too: that is the reattach path.
    let mut third = fx.client()?;
    assert_eq!(list(&mut third)?, vec![first, second]);

    client.wait_for_prompt()?;
    client.type_line(first, "exit")?;
    let deadline = Instant::now() + TIMEOUT;
    while list(&mut third)? != vec![second] {
        if Instant::now() > deadline {
            return Err("the exited session is still listed".into());
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}
