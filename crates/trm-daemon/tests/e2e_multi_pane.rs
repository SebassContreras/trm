//! Slice 3 E2E: projects, tabs and split panes persisted in SQLite, several shells running
//! in parallel on one connection, and a workspace that survives both a client restart and a
//! daemon restart. Real daemon, real PTYs, real stdio bridge.

use std::{
    collections::HashMap,
    error::Error,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use tempfile::TempDir;
use trm_proto::{
    ClientMessage, FrameError, Layout, PROTOCOL_VERSION, PaneInfo, ProjectId, ProjectInfo,
    ProtocolError, ServerMessage, SessionId, SplitAxis, SplitRequest, TabId, TabInfo, read_frame,
    write_frame,
};

type TestResult = Result<(), Box<dyn Error>>;

const TIMEOUT: Duration = Duration::from_secs(30);
const BIN: &str = env!("CARGO_BIN_EXE_trm-daemon");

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

    /// A directory that can serve as a project root.
    fn project_dir(&self, name: &str) -> Result<PathBuf, Box<dyn Error>> {
        let path = self.dir.path().join(name);
        std::fs::create_dir_all(&path)?;
        Ok(path.canonicalize()?)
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

    /// Kills the daemon the hard way; every shell it owned hangs up with it.
    fn kill_daemon(&mut self) -> TestResult {
        let pid = self.daemon_pid.take().and_then(to_pid).ok_or("no daemon")?;
        kill_process(pid, Signal::KILL)?;
        let deadline = Instant::now() + TIMEOUT;
        while test_kill_process(pid).is_ok() {
            if Instant::now() > deadline {
                return Err("the daemon did not die".into());
            }
            thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(pid) = self.daemon_pid.and_then(to_pid) {
            let _ = kill_process(pid, Signal::KILL);
        }
    }
}

struct Client {
    child: Child,
    stdin: ChildStdin,
    frames: Receiver<Result<Option<ServerMessage>, FrameError>>,
    /// Live output and snapshots seen so far, per pane, as text.
    screens: HashMap<SessionId, String>,
    exited: Vec<SessionId>,
}

impl Client {
    fn spawn(socket: &Path, home: &Path) -> Result<Self, Box<dyn Error>> {
        let mut child = Command::new(BIN)
            .args(["connect", "--socket"])
            .arg(socket)
            .env("HOME", home)
            .env("SHELL", "/bin/sh")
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
            screens: HashMap::new(),
            exited: Vec::new(),
        })
    }

    fn send(&mut self, message: &ClientMessage) -> Result<(), Box<dyn Error>> {
        write_frame(&mut self.stdin, message)?;
        Ok(())
    }

    /// The next message from the daemon within `wait`, with pane output and snapshots
    /// recorded on the way. `None` on timeout.
    fn poll(&mut self, wait: Duration) -> Result<Option<ServerMessage>, Box<dyn Error>> {
        match self.frames.recv_timeout(wait) {
            Ok(Ok(Some(message))) => {
                match &message {
                    ServerMessage::PtyOutput { session, data, .. }
                    | ServerMessage::Snapshot { session, data, .. } => {
                        let text = String::from_utf8_lossy(data);
                        self.screens.entry(*session).or_default().push_str(&text);
                    }
                    ServerMessage::SessionExited { session, .. } => self.exited.push(*session),
                    _ => {}
                }
                Ok(Some(message))
            }
            Ok(Ok(None)) => Err("connection closed".into()),
            Ok(Err(e)) => Err(e.into()),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err("reader thread ended".into()),
        }
    }

    fn next_message(&mut self) -> Result<ServerMessage, Box<dyn Error>> {
        self.poll(TIMEOUT)?
            .ok_or_else(|| "timed out waiting for a message".into())
    }

    /// Sends `request` and returns the first answer that is not pane traffic.
    fn call(&mut self, request: &ClientMessage) -> Result<ServerMessage, Box<dyn Error>> {
        self.send(request)?;
        loop {
            match self.next_message()? {
                ServerMessage::PtyOutput { .. }
                | ServerMessage::Snapshot { .. }
                | ServerMessage::SessionExited { .. } => {}
                answer => return Ok(answer),
            }
        }
    }

    fn project(&mut self, name: &str, root: &Path) -> Result<ProjectInfo, Box<dyn Error>> {
        match self.call(&ClientMessage::CreateProject {
            name: name.to_owned(),
            root: root.to_string_lossy().into_owned(),
        })? {
            ServerMessage::ProjectCreated { project } => Ok(project),
            other => Err(format!("expected ProjectCreated, got {other:?}").into()),
        }
    }

    fn tab(&mut self, project: ProjectId, title: &str) -> Result<TabInfo, Box<dyn Error>> {
        match self.call(&ClientMessage::CreateTab {
            project,
            title: title.to_owned(),
        })? {
            ServerMessage::TabCreated { tab } => Ok(tab),
            other => Err(format!("expected TabCreated, got {other:?}").into()),
        }
    }

    fn pane(
        &mut self,
        tab: TabId,
        name: Option<&str>,
        split: Option<SplitRequest>,
    ) -> Result<(PaneInfo, TabInfo), Box<dyn Error>> {
        let placement = split.map_or(trm_proto::Placement::Beside, trm_proto::Placement::Split);
        match self.call(&ClientMessage::CreatePane {
            tab,
            name: name.map(str::to_owned),
            cols: 80,
            rows: 24,
            placement,
            command: None,
            cwd: None,
        })? {
            ServerMessage::PaneCreated { pane, tab } => Ok((pane, tab)),
            other => Err(format!("expected PaneCreated, got {other:?}").into()),
        }
    }

    fn panes(&mut self) -> Result<Vec<PaneInfo>, Box<dyn Error>> {
        match self.call(&ClientMessage::ListPanes)? {
            ServerMessage::Panes { panes } => Ok(panes),
            other => Err(format!("expected Panes, got {other:?}").into()),
        }
    }

    fn tabs(&mut self) -> Result<Vec<TabInfo>, Box<dyn Error>> {
        match self.call(&ClientMessage::ListTabs)? {
            ServerMessage::Tabs { tabs } => Ok(tabs),
            other => Err(format!("expected Tabs, got {other:?}").into()),
        }
    }

    /// Attaches and waits for the first snapshot of the pane.
    fn attach(&mut self, session: SessionId) -> Result<(), Box<dyn Error>> {
        match self.call(&ClientMessage::Attach { session })? {
            ServerMessage::Attached { session: s } if s == session => {}
            other => return Err(format!("expected Attached, got {other:?}").into()),
        }
        loop {
            if let ServerMessage::Snapshot { session: s, .. } = self.next_message()?
                && s == session
            {
                return Ok(());
            }
        }
    }

    fn type_line(&mut self, session: SessionId, line: &str) -> Result<(), Box<dyn Error>> {
        self.send(&ClientMessage::PtyInput {
            session,
            data: format!("{line}\n").into_bytes(),
        })
    }

    /// Waits until the text seen for `session` contains `needle`. The needle must not occur
    /// in the echoed command line, so write it as an expression (`$((40+2))`).
    fn wait_for(&mut self, session: SessionId, needle: &str) -> Result<(), Box<dyn Error>> {
        let deadline = Instant::now() + TIMEOUT;
        while !self.seen(session).contains(needle) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if self.poll(remaining)?.is_none() {
                return Err(format!(
                    "timed out waiting for {needle:?} in pane {session:?}; saw {:?}",
                    self.seen(session)
                )
                .into());
            }
        }
        Ok(())
    }

    fn seen(&self, session: SessionId) -> &str {
        self.screens.get(&session).map_or("", String::as_str)
    }

    /// Runs `pwd -P` in the pane and returns the directory.
    fn cwd_of(&mut self, session: SessionId, tag: &str) -> Result<String, Box<dyn Error>> {
        self.type_line(session, &format!("echo {tag}$((40+2)):$(pwd -P):"))?;
        let prefix = format!("{tag}42:");
        self.wait_for(session, &format!("{prefix}/"))?;
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let text = self.seen(session).to_owned();
            if let Some(start) = text.rfind(&prefix) {
                let rest = &text[start + prefix.len()..];
                if let Some(end) = rest.find(':') {
                    return Ok(rest[..end].to_owned());
                }
            }
            if self
                .poll(deadline.saturating_duration_since(Instant::now()))?
                .is_none()
            {
                return Err("the directory never arrived".into());
            }
        }
    }

    fn shell_pid_of(&mut self, session: SessionId, tag: &str) -> Result<u32, Box<dyn Error>> {
        self.type_line(session, &format!("echo {tag}$((40+2)):$$:"))?;
        let prefix = format!("{tag}42:");
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let text = self.seen(session).to_owned();
            if let Some(start) = text.rfind(&prefix)
                && let Some(end) = text[start + prefix.len()..].find(':')
                && let Ok(pid) = text[start + prefix.len()..][..end].parse()
            {
                return Ok(pid);
            }
            if self
                .poll(deadline.saturating_duration_since(Instant::now()))?
                .is_none()
            {
                return Err("the shell pid never arrived".into());
            }
        }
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

fn wait_until(what: &str, mut done: impl FnMut() -> bool) -> TestResult {
    let deadline = Instant::now() + TIMEOUT;
    while !done() {
        if Instant::now() > deadline {
            return Err(format!("timed out waiting for {what}").into());
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// Two projects, three panes: `a1` and `a2` split inside project A's tab, `b1` in project B.
struct Workspace {
    tab_a: TabId,
    tab_b: TabId,
    a1: SessionId,
    a2: SessionId,
    b1: SessionId,
}

fn build_workspace(fx: &mut Fixture, client: &mut Client) -> Result<Workspace, Box<dyn Error>> {
    let a = client.project("alpha", &fx.project_dir("alpha")?)?;
    let b = client.project("beta", &fx.project_dir("beta")?)?;
    let tab_a = client.tab(a.id, "work")?.id;
    let tab_b = client.tab(b.id, "work")?.id;

    let (a1, info) = client.pane(tab_a, Some("editor"), None)?;
    assert_eq!(info.layout, Some(Layout::Pane(a1.id)));
    let split = SplitRequest {
        target: a1.id,
        axis: SplitAxis::Horizontal,
    };
    let (a2, info) = client.pane(tab_a, None, Some(split))?;
    assert_eq!(a2.name, format!("pane-{}", a2.id.0), "default pane name");
    assert_eq!(info.layout.map(|l| l.panes()), Some(vec![a1.id, a2.id]));
    let (b1, _) = client.pane(tab_b, Some("server"), None)?;

    Ok(Workspace {
        tab_a,
        tab_b,
        a1: a1.id,
        a2: a2.id,
        b1: b1.id,
    })
}

#[test]
fn three_panes_of_two_projects_run_independently_in_their_project_roots() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut client = fx.client()?;
    let ws = build_workspace(&mut fx, &mut client)?;

    let root_a = fx.project_dir("alpha")?.to_string_lossy().into_owned();
    let root_b = fx.project_dir("beta")?.to_string_lossy().into_owned();
    assert_eq!(client.cwd_of(ws.a1, "A")?, root_a);
    assert_eq!(client.cwd_of(ws.a2, "B")?, root_a);
    assert_eq!(client.cwd_of(ws.b1, "C")?, root_b);

    // Every pane gets only its own output.
    client.type_line(ws.a1, "echo only-a1-$((40+2))")?;
    client.type_line(ws.b1, "echo only-b1-$((40+2))")?;
    client.wait_for(ws.a1, "only-a1-42")?;
    client.wait_for(ws.b1, "only-b1-42")?;
    assert!(!client.seen(ws.a1).contains("only-b1-42"));
    assert!(!client.seen(ws.a2).contains("only-a1-42"));
    assert!(!client.seen(ws.b1).contains("only-a1-42"));

    let shells = [
        client.shell_pid_of(ws.a1, "S1")?,
        client.shell_pid_of(ws.a2, "S2")?,
        client.shell_pid_of(ws.b1, "S3")?,
    ];
    assert!(shells[0] != shells[1] && shells[1] != shells[2] && shells[0] != shells[2]);
    assert!(shells.iter().all(|pid| is_alive(*pid)));
    Ok(())
}

#[test]
fn the_workspace_survives_a_client_restart_with_live_shells_and_screens() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut first = fx.client()?;
    let ws = build_workspace(&mut fx, &mut first)?;
    first.type_line(ws.a2, "echo marker-a2-$((40+2))")?;
    first.wait_for(ws.a2, "marker-a2-42")?;
    let shell = first.shell_pid_of(ws.a2, "S")?;
    let projects = match first.call(&ClientMessage::ListProjects)? {
        ServerMessage::Projects { projects } => projects,
        other => return Err(format!("expected Projects, got {other:?}").into()),
    };
    let (tabs, panes) = (first.tabs()?, first.panes()?);
    drop(first);

    let mut second = fx.client()?;
    assert_eq!(projects.len(), 2);
    assert_eq!(second.tabs()?, tabs);
    assert_eq!(second.panes()?, panes);
    assert!(panes.iter().all(|p| p.running));
    assert_eq!(
        tabs.iter()
            .find(|t| t.id == ws.tab_a)
            .map(|t| t.layout.clone()),
        Some(Some(Layout::Split {
            axis: SplitAxis::Horizontal,
            ratio: 500,
            first: Box::new(Layout::Pane(ws.a1)),
            second: Box::new(Layout::Pane(ws.a2)),
        }))
    );

    second.attach(ws.a2)?;
    assert!(
        second.seen(ws.a2).contains("marker-a2-42"),
        "the snapshot should show what the pane printed before"
    );
    assert_eq!(
        second.shell_pid_of(ws.a2, "T")?,
        shell,
        "same shell expected"
    );
    Ok(())
}

#[test]
fn after_a_daemon_restart_the_layout_returns_and_shells_start_when_attached() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut first = fx.client()?;
    let ws = build_workspace(&mut fx, &mut first)?;
    let (tabs, panes) = (first.tabs()?, first.panes()?);
    drop(first);
    fx.kill_daemon()?;

    let mut second = fx.client()?;
    assert_eq!(second.tabs()?, tabs, "layouts come back from SQLite");
    let restored = second.panes()?;
    assert_eq!(restored.len(), panes.len());
    for (before, after) in panes.iter().zip(&restored) {
        assert_eq!(
            (before.id, &before.name, before.tab),
            (after.id, &after.name, after.tab)
        );
        assert!(!after.running, "no shell runs before a client attaches");
    }

    // Attaching starts the shell again, in the project's directory.
    second.attach(ws.b1)?;
    let root_b = fx.project_dir("beta")?.to_string_lossy().into_owned();
    assert_eq!(second.cwd_of(ws.b1, "R")?, root_b);
    let running: Vec<(SessionId, bool)> =
        second.panes()?.iter().map(|p| (p.id, p.running)).collect();
    assert_eq!(running, vec![(ws.a1, false), (ws.a2, false), (ws.b1, true)]);
    Ok(())
}

#[test]
fn closing_a_pane_kills_its_shell_and_collapses_the_layout() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut client = fx.client()?;
    let ws = build_workspace(&mut fx, &mut client)?;
    let shell = client.shell_pid_of(ws.a2, "S")?;

    match client.call(&ClientMessage::ClosePane { session: ws.a2 })? {
        ServerMessage::PaneClosed { session, tab } => {
            assert_eq!(session, ws.a2);
            assert_eq!(tab.layout, Some(Layout::Pane(ws.a1)));
        }
        other => return Err(format!("expected PaneClosed, got {other:?}").into()),
    }
    wait_until("the shell to die", || !is_alive(shell))?;
    assert!(client.panes()?.iter().all(|p| p.id != ws.a2));

    // A shell that ends by itself leaves the workspace the same way, and a tab ends with its
    // last pane.
    client.type_line(ws.b1, "exit")?;
    wait_until("the pane to disappear", || {
        client.poll(Duration::from_millis(50)).is_err()
            || client
                .panes()
                .is_ok_and(|panes| panes.iter().all(|p| p.id != ws.b1))
    })?;
    let tabs: Vec<TabId> = client.tabs()?.iter().map(|t| t.id).collect();
    assert!(tabs.contains(&ws.tab_a) && !tabs.contains(&ws.tab_b));

    assert_eq!(
        client.call(&ClientMessage::ClosePane { session: ws.a2 })?,
        ServerMessage::Error(ProtocolError::UnknownSession { session: ws.a2 })
    );
    Ok(())
}

#[test]
fn layouts_can_be_replaced_but_only_with_the_tabs_own_panes() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut client = fx.client()?;
    let ws = build_workspace(&mut fx, &mut client)?;

    let resized = Layout::Split {
        axis: SplitAxis::Vertical,
        ratio: 300,
        first: Box::new(Layout::Pane(ws.a2)),
        second: Box::new(Layout::Pane(ws.a1)),
    };
    match client.call(&ClientMessage::SetLayout {
        tab: ws.tab_a,
        layout: resized.clone(),
    })? {
        ServerMessage::TabUpdated { tab } => assert_eq!(tab.layout, Some(resized.clone())),
        other => return Err(format!("expected TabUpdated, got {other:?}").into()),
    }
    let stored = client.tabs()?;
    assert_eq!(
        stored
            .iter()
            .find(|t| t.id == ws.tab_a)
            .map(|t| t.layout.clone()),
        Some(Some(resized))
    );

    let bad = [
        Layout::Pane(ws.a1), // misses a2
        Layout::Pane(ws.b1), // another tab's pane
        Layout::Split {
            axis: SplitAxis::Horizontal,
            ratio: 0,
            first: Box::new(Layout::Pane(ws.a1)),
            second: Box::new(Layout::Pane(ws.a2)),
        },
    ];
    for layout in bad {
        let answer = client.call(&ClientMessage::SetLayout {
            tab: ws.tab_a,
            layout,
        })?;
        assert!(
            matches!(
                answer,
                ServerMessage::Error(ProtocolError::InvalidLayout { .. })
            ),
            "{answer:?}"
        );
    }
    Ok(())
}

#[test]
fn invalid_workspace_requests_get_typed_errors_and_leave_nothing_behind() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut client = fx.client()?;
    let project = client.project("p", &fx.project_dir("p")?)?;
    let tab = client.tab(project.id, "t")?;

    let expect = |client: &mut Client, request: ClientMessage, error: ProtocolError| {
        let answer = client.call(&request)?;
        assert_eq!(answer, ServerMessage::Error(error));
        Ok::<(), Box<dyn Error>>(())
    };
    expect(
        &mut client,
        ClientMessage::CreateTab {
            project: ProjectId(99),
            title: "t".into(),
        },
        ProtocolError::UnknownProject {
            project: ProjectId(99),
        },
    )?;
    expect(
        &mut client,
        ClientMessage::CreatePane {
            tab: TabId(99),
            name: None,
            cols: 80,
            rows: 24,
            placement: trm_proto::Placement::Beside,
            command: None,
            cwd: None,
        },
        ProtocolError::UnknownTab { tab: TabId(99) },
    )?;
    expect(
        &mut client,
        ClientMessage::CreatePane {
            tab: tab.id,
            name: Some(String::new()),
            cols: 80,
            rows: 24,
            placement: trm_proto::Placement::Beside,
            command: None,
            cwd: None,
        },
        ProtocolError::InvalidName,
    )?;
    expect(
        &mut client,
        ClientMessage::CreatePane {
            tab: tab.id,
            name: None,
            cols: 0,
            rows: 24,
            placement: trm_proto::Placement::Beside,
            command: None,
            cwd: None,
        },
        ProtocolError::InvalidSize { cols: 0, rows: 24 },
    )?;
    expect(
        &mut client,
        ClientMessage::CreateProject {
            name: "x".into(),
            root: "relative/dir".into(),
        },
        ProtocolError::InvalidRoot {
            root: "relative/dir".into(),
        },
    )?;
    let missing = ClientMessage::CreatePane {
        tab: tab.id,
        name: None,
        cols: 80,
        rows: 24,
        placement: trm_proto::Placement::Split(SplitRequest {
            target: SessionId(77),
            axis: SplitAxis::Horizontal,
        }),
        command: None,
        cwd: None,
    };
    // A first pane makes the split target meaningful; 77 is not in the tab.
    client.pane(tab.id, None, None)?;
    let answer = client.call(&missing)?;
    assert!(
        matches!(
            answer,
            ServerMessage::Error(ProtocolError::InvalidLayout { .. })
        ),
        "{answer:?}"
    );

    assert_eq!(client.panes()?.len(), 1, "failed requests created no panes");
    Ok(())
}

#[test]
fn a_flooding_pane_does_not_slow_the_other_panes() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut client = fx.client()?;
    let ws = build_workspace(&mut fx, &mut client)?;

    client.type_line(ws.a1, "seq 1 400000; echo flood-done-$((40+2))")?;
    // While a1 floods the connection, another pane must still answer promptly.
    let started = Instant::now();
    client.type_line(ws.b1, "echo quick-$((40+2))")?;
    client.wait_for(ws.b1, "quick-42")?;
    let latency = started.elapsed();
    assert!(
        latency < Duration::from_secs(5),
        "pane b1 needed {latency:?} while a1 was flooding"
    );
    client.wait_for(ws.a1, "flood-done-42")?;
    Ok(())
}

#[test]
fn set_layout_accepts_swapped_and_moved_trees_and_rejects_invalid_ones() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut client = fx.client()?;
    let dir = fx.dir.path().join("swap-move");
    std::fs::create_dir_all(&dir)?;

    let project = match client.call(&ClientMessage::CreateProject {
        name: "swap-move".to_owned(),
        root: dir.to_string_lossy().into_owned(),
    })? {
        ServerMessage::ProjectCreated { project } => project,
        other => return Err(format!("expected ProjectCreated, got {other:?}").into()),
    };
    let tab = match client.call(&ClientMessage::CreateTab {
        project: project.id,
        title: "main".to_owned(),
    })? {
        ServerMessage::TabCreated { tab } => tab,
        other => return Err(format!("expected TabCreated, got {other:?}").into()),
    };

    let p1 = client.pane(tab.id, None, None)?.0.id;
    let p2 = client
        .pane(
            tab.id,
            None,
            Some(SplitRequest {
                target: p1,
                axis: SplitAxis::Horizontal,
            }),
        )?
        .0
        .id;

    let initial = Layout::Split {
        axis: SplitAxis::Horizontal,
        ratio: 500,
        first: Box::new(Layout::Pane(p1)),
        second: Box::new(Layout::Pane(p2)),
    };
    let swapped = initial.swap(p1, p2);
    let reply = client.call(&ClientMessage::SetLayout {
        tab: tab.id,
        layout: swapped.clone(),
    })?;
    assert!(matches!(reply, ServerMessage::TabUpdated { .. }), "{reply:?}");

    let moved = swapped.move_to_edge(p2, trm_proto::MoveEdge::Bottom);
    let reply = client.call(&ClientMessage::SetLayout {
        tab: tab.id,
        layout: moved,
    })?;
    assert!(matches!(reply, ServerMessage::TabUpdated { .. }), "{reply:?}");

    let invalid = Layout::Pane(p1); // missing p2
    let err = client.call(&ClientMessage::SetLayout {
        tab: tab.id,
        layout: invalid,
    })?;
    assert!(
        matches!(err, ServerMessage::Error(ProtocolError::InvalidLayout { .. })),
        "{err:?}"
    );
    Ok(())
}

#[test]
fn pinned_pane_survives_restart_and_refuses_moving_layout_or_double_pin() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut client = fx.client()?;
    let dir = fx.dir.path().join("pin-proj");
    std::fs::create_dir_all(&dir)?;

    let project = match client.call(&ClientMessage::CreateProject {
        name: "pin-proj".to_owned(),
        root: dir.to_string_lossy().into_owned(),
    })? {
        ServerMessage::ProjectCreated { project } => project,
        other => return Err(format!("expected ProjectCreated, got {other:?}").into()),
    };
    let tab = match client.call(&ClientMessage::CreateTab {
        project: project.id,
        title: "main".to_owned(),
    })? {
        ServerMessage::TabCreated { tab } => tab,
        other => return Err(format!("expected TabCreated, got {other:?}").into()),
    };

    let p1 = client.pane(tab.id, None, None)?.0.id;
    let p2 = client
        .pane(
            tab.id,
            None,
            Some(SplitRequest {
                target: p1,
                axis: SplitAxis::Horizontal,
            }),
        )?
        .0
        .id;

    // Pin p1 to 40 cells.
    assert_eq!(
        client.call(&ClientMessage::SetPanePinned {
            session: p1,
            cells: Some(40),
        })?,
        ServerMessage::PanePinned {
            session: p1,
            cells: Some(40),
        }
    );

    // Pinning both children of the same split is refused.
    let double_pin = client.call(&ClientMessage::SetPanePinned {
        session: p2,
        cells: Some(30),
    })?;
    assert!(matches!(
        double_pin,
        ServerMessage::Error(ProtocolError::InvalidPin { .. })
    ));

    // SetLayout that swaps/moves p1 is refused.
    let moved = Layout::Split {
        axis: SplitAxis::Horizontal,
        ratio: 500,
        first: Box::new(Layout::Pane(p2)),
        second: Box::new(Layout::Pane(p1)),
    };
    let err = client.call(&ClientMessage::SetLayout {
        tab: tab.id,
        layout: moved,
    })?;
    assert!(matches!(
        err,
        ServerMessage::Error(ProtocolError::InvalidLayout { .. })
    ));

    // Restart daemon and verify p1's pin survives.
    drop(client);
    fx.kill_daemon()?;
    let mut client = fx.client()?;
    let panes = client.panes()?;
    let found = panes.into_iter().find(|p| p.id == p1).ok_or("missing p1")?;
    assert_eq!(found.pinned_cells, Some(40));

    Ok(())
}
