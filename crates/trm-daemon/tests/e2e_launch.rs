//! UX-S5 E2E: launching commands in a shared bottom row, login-shell PATH, argv safety,
//! fast-failure reporting, and daemon-restart command policy.

use std::{
    error::Error,
    fs,
    os::unix::fs::PermissionsExt,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;
use trm_proto::{
    ClientMessage, Layout, PROTOCOL_VERSION, PaneInfo, Placement, ProjectId, ProtocolError,
    ServerMessage, SessionId, SplitAxis, TabId, TabInfo, read_frame, write_frame,
};

type TestResult = Result<(), Box<dyn Error>>;

const TIMEOUT: Duration = Duration::from_secs(20);
const BIN: &str = env!("CARGO_BIN_EXE_trm-daemon");

struct Daemon {
    child: std::process::Child,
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
    fn start_in(dir: TempDir, extra_path: Option<&Path>) -> Result<Self, Box<dyn Error>> {
        let socket = dir.path().join("state/daemon.sock");
        let mut cmd = Command::new(BIN);
        cmd.args(["serve", "--socket"])
            .arg(&socket)
            .env("HOME", dir.path())
            .env("SHELL", "/bin/bash")
            .stdin(Stdio::null());
        if let Some(bin_dir) = extra_path {
            // Login bash reads ~/.bash_profile / ~/.profile, which we write in the test.
            let profile = dir.path().join(".profile");
            fs::write(&profile, format!("export PATH=\"{}:$PATH\"\n", bin_dir.display()))?;
            let bash_profile = dir.path().join(".bash_profile");
            fs::write(
                &bash_profile,
                format!("export PATH=\"{}:$PATH\"\n", bin_dir.display()),
            )?;
        }
        let child = cmd.spawn()?;
        let daemon = Self { child, socket, dir };
        eventually("the daemon socket", || {
            Ok(UnixStream::connect(&daemon.socket).ok())
        })?;
        Ok(daemon)
    }

    fn start() -> Result<Self, Box<dyn Error>> {
        Self::start_in(tempfile::tempdir()?, None)
    }

    fn client(&self) -> Result<Client, Box<dyn Error>> {
        let stream = UnixStream::connect(&self.socket)?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        let mut client = Client { stream };
        match client.call(&ClientMessage::Hello {
            version: PROTOCOL_VERSION,
        })? {
            ServerMessage::Hello { .. } => Ok(client),
            other => Err(format!("expected Hello, got {other:?}").into()),
        }
    }
}

struct Client {
    stream: UnixStream,
}

impl Client {
    fn call(&mut self, msg: &ClientMessage) -> Result<ServerMessage, Box<dyn Error>> {
        write_frame(&mut self.stream, msg)?;
        loop {
            let Some(reply) = read_frame::<ServerMessage, _>(&mut self.stream)? else {
                return Err("daemon closed the connection".into());
            };
            match reply {
                ServerMessage::PtyOutput { .. }
                | ServerMessage::Snapshot { .. }
                | ServerMessage::AgentStatus { .. }
                | ServerMessage::SessionExited { .. }
                | ServerMessage::LaunchFailed { .. } => continue,
                other => return Ok(other),
            }
        }
    }

    fn read_until(
        &mut self,
        mut pred: impl FnMut(&ServerMessage) -> bool,
    ) -> Result<ServerMessage, Box<dyn Error>> {
        loop {
            let Some(msg) = read_frame::<ServerMessage, _>(&mut self.stream)? else {
                return Err("daemon closed the connection".into());
            };
            if pred(&msg) {
                return Ok(msg);
            }
        }
    }

    fn create_project(&mut self, name: &str, root: &Path) -> Result<ProjectId, Box<dyn Error>> {
        match self.call(&ClientMessage::CreateProject {
            name: name.to_owned(),
            root: root.to_string_lossy().into_owned(),
        })? {
            ServerMessage::ProjectCreated { project } => Ok(project.id),
            other => Err(format!("expected ProjectCreated, got {other:?}").into()),
        }
    }

    fn create_tab(&mut self, project: ProjectId, title: &str) -> Result<TabId, Box<dyn Error>> {
        match self.call(&ClientMessage::CreateTab {
            project,
            title: title.to_owned(),
        })? {
            ServerMessage::TabCreated { tab } => Ok(tab.id),
            other => Err(format!("expected TabCreated, got {other:?}").into()),
        }
    }

    fn create_pane(
        &mut self,
        tab: TabId,
        placement: Placement,
        command: Option<Vec<String>>,
    ) -> Result<(PaneInfo, TabInfo), Box<dyn Error>> {
        match self.call(&ClientMessage::CreatePane {
            tab,
            name: None,
            cols: 80,
            rows: 24,
            placement,
            command,
            cwd: None,
        })? {
            ServerMessage::PaneCreated { pane, tab } => Ok((pane, tab)),
            other => Err(format!("expected PaneCreated, got {other:?}").into()),
        }
    }

    fn read_screen(&mut self, session: SessionId) -> Result<Vec<String>, Box<dyn Error>> {
        match self.call(&ClientMessage::ReadScreen {
            session,
            history: 0,
        })? {
            ServerMessage::ScreenText { lines, .. } => Ok(lines),
            other => Err(format!("expected ScreenText, got {other:?}").into()),
        }
    }
}

fn eventually<T>(
    what: &str,
    mut check: impl FnMut() -> Result<Option<T>, Box<dyn Error>>,
) -> Result<T, Box<dyn Error>> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(value) = check()? {
            return Ok(value);
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for {what}").into());
        }
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn equal_column_launches_preserve_argv_and_remove_pane_on_exit() -> TestResult {
    let daemon = Daemon::start()?;
    let mut client = daemon.client()?;
    let root = daemon.dir.path().join("proj");
    fs::create_dir_all(&root)?;
    let proj = client.create_project("proj", &root)?;
    let tab = client.create_tab(proj, "main")?;

    let (first, _) = client.create_pane(tab, Placement::ColumnsEqual, None)?;
    let (second, tab_info) = client.create_pane(
        tab,
        Placement::ColumnsEqual,
        Some(vec![
            "sh".to_owned(),
            "-c".to_owned(),
            "printf '%s\\n' \"$1\"; sleep 60".to_owned(),
            "arg0".to_owned(),
            "hello \"world\" $(uname)".to_owned(),
        ]),
    )?;
    assert_eq!(
        tab_info.layout,
        Some(Layout::Split {
            axis: SplitAxis::Horizontal,
            ratio: 500,
            first: Box::new(Layout::Pane(first.id)),
            second: Box::new(Layout::Pane(second.id)),
        })
    );

    eventually("argv output on screen", || {
        let lines = client.read_screen(second.id)?;
        Ok(lines
            .iter()
            .any(|l| l.contains("hello \"world\" $(uname)"))
            .then_some(()))
    })?;

    let (third, tab_info) = client.create_pane(
        tab,
        Placement::ColumnsEqual,
        Some(vec!["sh".to_owned(), "-c".to_owned(), "exit 0".to_owned()]),
    )?;
    assert_eq!(
        tab_info.layout,
        Some(Layout::Split {
            axis: SplitAxis::Horizontal,
            ratio: 333,
            first: Box::new(Layout::Pane(first.id)),
            second: Box::new(Layout::Split {
                axis: SplitAxis::Horizontal,
                ratio: 500,
                first: Box::new(Layout::Pane(second.id)),
                second: Box::new(Layout::Pane(third.id)),
            }),
        })
    );

    // Exiting the command removes its pane automatically.
    eventually("third pane removed after exit", || {
        match client.call(&ClientMessage::ListPanes)? {
            ServerMessage::Panes { panes } => {
                Ok(panes.iter().all(|p| p.id != third.id).then_some(()))
            }
            _ => Ok(None),
        }
    })?;

    // Invalid argv is a typed error.
    let err = client.call(&ClientMessage::CreatePane {
        tab,
        name: None,
        cols: 80,
        rows: 24,
        placement: Placement::ColumnsEqual,
        command: Some(Vec::new()),
        cwd: None,
    })?;
    assert!(matches!(
        err,
        ServerMessage::Error(ProtocolError::InvalidCommand { .. })
    ));
    Ok(())
}

#[test]
fn unknown_command_emits_launch_failed_and_login_path_works() -> TestResult {
    let dir = tempfile::tempdir()?;
    let bin_dir = dir.path().join("custom_bin");
    fs::create_dir_all(&bin_dir)?;
    let tool = bin_dir.join("my-login-tool");
    fs::write(&tool, "#!/bin/sh\necho LOGIN_PATH_OK\nsleep 60\n")?;
    let mut perms = fs::metadata(&tool)?.permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&tool, perms)?;

    let daemon = Daemon::start_in(dir, Some(&bin_dir))?;
    let mut client = daemon.client()?;
    let root = daemon.dir.path().join("proj");
    fs::create_dir_all(&root)?;
    let proj = client.create_project("proj", &root)?;
    let tab = client.create_tab(proj, "main")?;

    let (ok_pane, _) = client.create_pane(
        tab,
        Placement::ColumnsEqual,
        Some(vec!["my-login-tool".to_owned()]),
    )?;
    eventually("login PATH tool output", || {
        let lines = client.read_screen(ok_pane.id)?;
        Ok(lines.iter().any(|l| l.contains("LOGIN_PATH_OK")).then_some(()))
    })?;

    let (bad_pane, _) = client.create_pane(
        tab,
        Placement::ColumnsEqual,
        Some(vec!["definitely_no_such_trm_program_12345".to_owned()]),
    )?;
    let failed = client.read_until(|m| {
        matches!(m, ServerMessage::LaunchFailed { session, .. } if *session == bad_pane.id)
    })?;
    match failed {
        ServerMessage::LaunchFailed {
            exit_code, tail, ..
        } => {
            assert_ne!(exit_code, Some(0));
            assert!(!tail.is_empty(), "expected non-empty failure tail");
        }
        _ => unreachable!(),
    }
    Ok(())
}

#[test]
fn killing_a_fresh_command_session_does_not_emit_launch_failed() -> TestResult {
    let daemon = Daemon::start()?;
    let mut client = daemon.client()?;
    let root = daemon.dir.path().join("proj");
    fs::create_dir_all(&root)?;
    let proj = client.create_project("proj", &root)?;
    let tab = client.create_tab(proj, "main")?;

    let (pane, _) = client.create_pane(
        tab,
        Placement::ColumnsEqual,
        Some(vec!["sleep".to_owned(), "60".to_owned()]),
    )?;

    write_frame(
        &mut client.stream,
        &ClientMessage::KillSession { session: pane.id },
    )?;

    let mut saw_killed = false;
    let mut saw_exited = false;
    while !(saw_killed && saw_exited) {
        let Some(msg) = read_frame::<ServerMessage, _>(&mut client.stream)? else {
            return Err("daemon closed the connection".into());
        };
        match msg {
            ServerMessage::LaunchFailed { session, .. } if session == pane.id => {
                return Err("KillSession must not emit LaunchFailed".into());
            }
            ServerMessage::SessionKilled { session } if session == pane.id => {
                saw_killed = true;
            }
            ServerMessage::SessionExited { session, .. } if session == pane.id => {
                saw_exited = true;
            }
            _ => {}
        }
    }
    Ok(())
}

#[test]
fn a_program_that_ignores_its_input_never_freezes_the_connection() -> TestResult {
    let daemon = Daemon::start()?;
    let mut client = daemon.client()?;
    client.stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    client.stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let root = daemon.dir.path().join("proj");
    fs::create_dir_all(&root)?;
    let project = client.create_project("proj", &root)?;
    let tab = client.create_tab(project, "main")?;
    let tasks = format!("/proc/{}/task", daemon.child.id());
    let threads = || Ok::<_, std::io::Error>(fs::read_dir(&tasks)?.count());
    let threads_before = threads()?;
    let (pane, _) = client.create_pane(
        tab,
        Placement::ColumnsEqual,
        Some(vec![
            "sh".to_owned(),
            "-c".to_owned(),
            "stty raw -echo; echo READY; sleep 300".to_owned(),
        ]),
    )?;
    eventually("the program", || {
        let screen = client.read_screen(pane.id)?;
        Ok(screen.iter().any(|l| l.contains("READY")).then_some(()))
    })?;

    // Far more than the terminal's own input buffer holds.
    for _ in 0..16 {
        write_frame(
            &mut client.stream,
            &ClientMessage::PtyInput {
                session: pane.id,
                data: vec![b'x'; 32 * 1024],
            },
        )?;
    }
    // The rest of the connection, the pane's size and its screen are still served.
    write_frame(
        &mut client.stream,
        &ClientMessage::Resize {
            session: pane.id,
            cols: 100,
            rows: 30,
        },
    )?;
    assert_eq!(
        client.call(&ClientMessage::Ping { seq: 7 })?,
        ServerMessage::Pong { seq: 7 }
    );
    assert_eq!(client.read_screen(pane.id)?.len(), 30);

    // Waiting for the program costs no CPU: well under half of this window, in 10 ms ticks.
    let ticks = || -> Result<u64, Box<dyn Error>> {
        let stat = fs::read_to_string(format!("/proc/{}/stat", daemon.child.id()))?;
        let after_name = stat.rsplit(')').next().unwrap_or_default();
        let mut fields = after_name.split_whitespace().skip(11);
        let mut next = || fields.next().unwrap_or_default().parse::<u64>();
        Ok(next()? + next()?)
    };
    let ticks_before = ticks()?;
    thread::sleep(Duration::from_secs(1));
    let used = ticks()? - ticks_before;
    assert!(used < 50, "the daemon used {used} ticks of CPU in one second");

    // Closing the pane releases the thread that was blocked writing to it.
    client.call(&ClientMessage::ClosePane { session: pane.id })?;
    eventually("the threads of the closed pane to end", || {
        Ok((threads()? <= threads_before).then_some(()))
    })
}

#[test]
fn a_launched_program_counts_as_work_that_closing_would_end() -> TestResult {
    let daemon = Daemon::start()?;
    let mut client = daemon.client()?;
    let root = daemon.dir.path().join("proj");
    fs::create_dir_all(&root)?;
    let project = client.create_project("proj", &root)?;
    let tab = client.create_tab(project, "main")?;
    let (pane, _) = client.create_pane(
        tab,
        Placement::ColumnsEqual,
        Some(vec!["sleep".to_owned(), "300".to_owned()]),
    )?;
    let (shell, _) = client.create_pane(tab, Placement::ColumnsEqual, None)?;
    let mut in_pane = |session| match client.call(&ClientMessage::InspectPane { session })? {
        ServerMessage::PaneActivity { processes, .. } => Ok::<_, Box<dyn Error>>(processes),
        other => Err(format!("expected PaneActivity, got {other:?}").into()),
    };
    eventually("the launched program in InspectPane", || {
        Ok((in_pane(pane.id)? == ["sleep"]).then_some(()))
    })?;
    // Only an idle shell; its login files may run something for a moment.
    eventually("an idle shell in InspectPane", || {
        Ok(in_pane(shell.id)?.is_empty().then_some(()))
    })?;
    eventually("the launched program in InspectTab", || {
        match client.call(&ClientMessage::InspectTab { tab })? {
            ServerMessage::TabActivity { processes, .. } => {
                Ok((processes == ["sleep"]).then_some(()))
            }
            other => Err(format!("expected TabActivity, got {other:?}").into()),
        }
    })
}
