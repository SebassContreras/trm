//! UX-S1 E2E: closing a tab or pane ends every process started from it, however it tried to
//! detach itself, and nothing else. Real daemon, real shells, checked against `/proc`.

use std::{
    error::Error,
    fs,
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use rustix::process::{Pid, Signal, kill_process};
use tempfile::TempDir;
use trm_proto::{
    AgentCronCommand, AgentKind, ClientMessage, CronCommand, CronMode, CronRunInfo, CronRunStatus, PROTOCOL_VERSION, PaneInfo,
    ProjectId, ProtocolError, ServerMessage, SessionId, TabId, TabInfo, read_frame, write_frame,
};

type TestResult = Result<(), Box<dyn Error>>;

const TIMEOUT: Duration = Duration::from_secs(20);
const BIN: &str = env!("CARGO_BIN_EXE_trm-daemon");

/// Kills a process when the test ends, whatever the outcome.
struct Reap(u32);

impl Drop for Reap {
    fn drop(&mut self) {
        if let Some(pid) = i32::try_from(self.0).ok().and_then(Pid::from_raw) {
            let _ = kill_process(pid, Signal::KILL);
        }
    }
}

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
    fn start() -> Result<Self, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let socket = dir.path().join("state/daemon.sock");
        let child = Command::new(BIN)
            .args(["serve", "--socket"])
            .arg(&socket)
            .env("HOME", dir.path())
            .env("SHELL", "/bin/bash")
            .stdin(Stdio::null())
            .spawn()?;
        let daemon = Self { child, socket, dir };
        eventually("the daemon socket", || {
            Ok(UnixStream::connect(&daemon.socket).ok())
        })?;
        Ok(daemon)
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

    /// The pid a shell wrote to the file `name`.
    fn pid(&self, name: &str) -> Result<u32, Box<dyn Error>> {
        let path = self.dir.path().join(name);
        eventually(&format!("the pid file {name}"), || {
            Ok(fs::read_to_string(&path)
                .ok()
                .filter(|text| text.ends_with('\n'))
                .and_then(|text| text.trim().parse().ok()))
        })
    }
}

struct Client {
    stream: UnixStream,
}

impl Client {
    /// Sends `request` and returns the first answer that is not pane traffic.
    fn call(&mut self, request: &ClientMessage) -> Result<ServerMessage, Box<dyn Error>> {
        write_frame(&mut self.stream, request)?;
        loop {
            match read_frame::<ServerMessage, _>(&mut self.stream)?.ok_or("connection closed")? {
                ServerMessage::PtyOutput { .. }
                | ServerMessage::Snapshot { .. }
                | ServerMessage::AgentStatus { .. }
                | ServerMessage::SessionExited { .. } => {}
                answer => return Ok(answer),
            }
        }
    }

    fn project(&mut self, root: &Path) -> Result<ProjectId, Box<dyn Error>> {
        match self.call(&ClientMessage::CreateProject {
            name: "p".to_owned(),
            root: root.to_string_lossy().into_owned(),
        })? {
            ServerMessage::ProjectCreated { project } => Ok(project.id),
            other => Err(format!("expected ProjectCreated, got {other:?}").into()),
        }
    }

    fn tab(&mut self, project: ProjectId) -> Result<TabId, Box<dyn Error>> {
        match self.call(&ClientMessage::CreateTab {
            project,
            title: "t".to_owned(),
        })? {
            ServerMessage::TabCreated { tab } => Ok(tab.id),
            other => Err(format!("expected TabCreated, got {other:?}").into()),
        }
    }

    fn pane(&mut self, tab: TabId) -> Result<SessionId, Box<dyn Error>> {
        match self.call(&ClientMessage::CreatePane {
            tab,
            name: None,
            cols: 80,
            rows: 24,
            placement: trm_proto::Placement::Beside,
            command: None,
            cwd: None,
        })? {
            ServerMessage::PaneCreated { pane, .. } => Ok(pane.id),
            other => Err(format!("expected PaneCreated, got {other:?}").into()),
        }
    }

    fn type_line(&mut self, session: SessionId, line: &str) -> TestResult {
        write_frame(
            &mut self.stream,
            &ClientMessage::PtyInput {
                session,
                data: format!("{line}\n").into_bytes(),
            },
        )?;
        Ok(())
    }

    fn tabs(&mut self) -> Result<Vec<TabInfo>, Box<dyn Error>> {
        match self.call(&ClientMessage::ListTabs)? {
            ServerMessage::Tabs { tabs } => Ok(tabs),
            other => Err(format!("expected Tabs, got {other:?}").into()),
        }
    }

    fn panes(&mut self) -> Result<Vec<PaneInfo>, Box<dyn Error>> {
        match self.call(&ClientMessage::ListPanes)? {
            ServerMessage::Panes { panes } => Ok(panes),
            other => Err(format!("expected Panes, got {other:?}").into()),
        }
    }

    fn activity(&mut self, tab: TabId) -> Result<(u32, Vec<String>), Box<dyn Error>> {
        match self.call(&ClientMessage::InspectTab { tab })? {
            ServerMessage::TabActivity {
                tab: answered,
                terminals,
                processes,
            } if answered == tab => Ok((terminals, processes)),
            other => Err(format!("expected TabActivity, got {other:?}").into()),
        }
    }

    fn runs(&mut self) -> Result<Vec<CronRunInfo>, Box<dyn Error>> {
        match self.call(&ClientMessage::ListCronRuns {
            job: None,
            limit: 50,
        })? {
            ServerMessage::CronRuns { runs } => Ok(runs),
            other => Err(format!("expected CronRuns, got {other:?}").into()),
        }
    }
}

fn eventually<T>(
    what: &str,
    mut check: impl FnMut() -> Result<Option<T>, Box<dyn Error>>,
) -> Result<T, Box<dyn Error>> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(found) = check()? {
            return Ok(found);
        }
        if Instant::now() > deadline {
            return Err(format!("timed out waiting for {what}").into());
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Running, as opposed to gone or only waiting to be collected.
fn is_alive(pid: u32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit_once(')')
            .is_some_and(|(_, tail)| !tail.trim_start().starts_with(['Z', 'X']))
    })
}

fn wait_gone(name: &str, pid: u32) -> TestResult {
    eventually(&format!("{name} ({pid}) to end"), || {
        Ok((!is_alive(pid)).then_some(()))
    })
}

#[test]
fn closing_a_tab_ends_everything_started_from_it_and_nothing_else() -> TestResult {
    let daemon = Daemon::start()?;
    let mut client = daemon.client()?;
    let project = client.project(daemon.dir.path())?;
    let (doomed, kept) = (client.tab(project)?, client.tab(project)?);
    let (first, second) = (client.pane(doomed)?, client.pane(doomed)?);
    let sibling = client.pane(kept)?;

    client.type_line(
        sibling,
        "echo $$ > sibling; sleep 300 & echo $! > sibling-job",
    )?;
    // Nothing but shells yet, so there is nothing to warn about.
    eventually("two quiet shells", || {
        Ok((client.activity(doomed)? == (2, Vec::new())).then_some(()))
    })?;

    client.type_line(first, "echo $$ > shell; sleep 301 & echo $! > job")?;
    client.type_line(
        first,
        "setsid bash -c 'echo $$ > detached; exec sleep 302' &",
    )?;
    client.type_line(
        first,
        "env -i bash -c 'echo $$ > bare; exec sleep 303' & disown",
    )?;
    // A shell and a foreground program that both ignore SIGHUP.
    client.type_line(second, "trap '' HUP; echo $$ > stubborn")?;
    client.type_line(second, "bash -c 'echo $$ > foreground; exec sleep 304'")?;

    // Another daemon started from inside the pane belongs to the user, not to the pane.
    let other = daemon.dir.path().join("other/daemon.sock");
    client.type_line(
        first,
        &format!(
            "{BIN} connect --socket {} < /dev/null; echo 0 > connected",
            other.display()
        ),
    )?;
    daemon.pid("connected")?;
    let mut stream = UnixStream::connect(&other)?;
    write_frame(
        &mut stream,
        &ClientMessage::Hello {
            version: PROTOCOL_VERSION,
        },
    )?;
    let inner = match read_frame::<ServerMessage, _>(&mut stream)? {
        Some(ServerMessage::Hello { daemon_pid, .. }) => Reap(daemon_pid),
        reply => return Err(format!("expected Hello, got {reply:?}").into()),
    };

    let names = ["shell", "job", "detached", "bare", "stubborn", "foreground"];
    let mut pids = Vec::new();
    for name in names {
        let pid = daemon.pid(name)?;
        assert!(is_alive(pid), "{name} is not running");
        pids.push((name, pid));
    }
    let (sibling_shell, sibling_job) = (daemon.pid("sibling")?, daemon.pid("sibling-job")?);

    let (terminals, processes) = client.activity(doomed)?;
    assert_eq!(terminals, 2);
    assert_eq!(processes, vec!["sleep"; 4], "what the user would be told");

    match client.call(&ClientMessage::CloseTab { tab: doomed })? {
        ServerMessage::TabClosed { tab } => assert_eq!(tab, doomed),
        other => return Err(format!("expected TabClosed, got {other:?}").into()),
    }
    for (name, pid) in pids {
        wait_gone(name, pid)?;
    }

    assert!(is_alive(inner.0), "the user's own daemon was killed");
    assert!(is_alive(sibling_shell) && is_alive(sibling_job));
    assert_eq!(
        client.tabs()?.iter().map(|t| t.id).collect::<Vec<_>>(),
        [kept]
    );
    assert_eq!(
        client.panes()?.iter().map(|p| p.id).collect::<Vec<_>>(),
        [sibling]
    );
    for request in [
        ClientMessage::CloseTab { tab: doomed },
        ClientMessage::InspectTab { tab: doomed },
    ] {
        assert_eq!(
            client.call(&request)?,
            ServerMessage::Error(ProtocolError::UnknownTab { tab: doomed })
        );
    }
    Ok(())
}

#[test]
fn a_closed_pane_never_affects_the_one_opened_after_it() -> TestResult {
    let daemon = Daemon::start()?;
    let mut client = daemon.client()?;
    let project = client.project(daemon.dir.path())?;
    let tab = client.tab(project)?;
    // Keeps the tab open while the other pane is replaced.
    let companion = client.pane(tab)?;
    let old = client.pane(tab)?;
    client.type_line(old, "trap '' HUP; echo $$ > old")?;
    let old_shell = daemon.pid("old")?;

    match client.call(&ClientMessage::ClosePane { session: old })? {
        ServerMessage::PaneClosed { session, .. } => assert_eq!(session, old),
        other => return Err(format!("expected PaneClosed, got {other:?}").into()),
    }
    // Opened while the old shell is still holding out.
    let new = client.pane(tab)?;
    assert_ne!(new, old, "the id of a closed pane was reused");
    client.type_line(new, "echo $$ > new")?;
    let new_shell = daemon.pid("new")?;

    wait_gone("the old shell", old_shell)?;
    thread::sleep(Duration::from_millis(300));
    assert!(is_alive(new_shell));
    assert_eq!(
        client.panes()?.iter().map(|p| p.id).collect::<Vec<_>>(),
        [companion, new]
    );
    Ok(())
}

/// Runs a `persistent_pane` job every second until it has been due more often than it may
/// have tabs, and returns the open tabs and all runs.
fn repeat_job(command: CronCommand) -> Result<(usize, Vec<CronRunInfo>), Box<dyn Error>> {
    let daemon = Daemon::start()?;
    // An agent that shows its prompt on the screen and waits, without any child process.
    let agent = daemon.dir.path().join("claude");
    fs::write(&agent, "#!/bin/bash\necho \"${@: -1}\"\nread -r _\n")?;
    fs::set_permissions(&agent, fs::Permissions::from_mode(0o755))?;
    fs::write(
        daemon.dir.path().join(".bash_profile"),
        format!("export PATH=\"{}:$PATH\"\n", daemon.dir.path().display()),
    )?;
    let mut client = daemon.client()?;
    let project = client.project(daemon.dir.path())?;
    match client.call(&ClientMessage::CreateCronJob {
        project: Some(project),
        name: "often".to_owned(),
        schedule: "every 1s".to_owned(),
        command,
        mode: CronMode::PersistentPane,
    })? {
        ServerMessage::CronJobCreated { .. } => {}
        other => return Err(format!("expected CronJobCreated, got {other:?}").into()),
    }
    let runs = eventually("eight finished runs", || {
        Ok(Some(client.runs()?).filter(|runs| {
            runs.len() >= 8 && runs.iter().all(|r| r.status != CronRunStatus::Running)
        }))
    })?;
    Ok((client.tabs()?.len(), runs))
}

#[test]
fn finished_job_tabs_make_room_for_new_ones() -> TestResult {
    let (tabs, runs) = repeat_job(CronCommand::shell("true"))?;
    assert!(tabs <= 5, "{tabs} tabs are open");
    assert!(
        runs.iter().all(|r| r.status == CronRunStatus::Succeeded),
        "{runs:?}"
    );
    Ok(())
}

#[test]
fn busy_job_tabs_are_kept_and_further_runs_skipped() -> TestResult {
    let (tabs, runs) = repeat_job(CronCommand::shell("sleep 300"))?;
    assert_eq!(tabs, 5);
    assert!(
        runs[0].status == CronRunStatus::Skipped && runs[0].summary.contains("still busy"),
        "{runs:?}"
    );
    Ok(())
}

fn agent_job(screen: &str) -> CronCommand {
    CronCommand::Agent(Box::new(AgentCronCommand::new(AgentKind::Claude, screen)))
}

#[test]
fn tabs_of_working_agents_are_never_closed_to_make_room() -> TestResult {
    let (tabs, runs) = repeat_job(agent_job("Thinking (esc to interrupt)"))?;
    assert_eq!(tabs, 5);
    assert!(
        runs[0].status == CronRunStatus::Skipped && runs[0].summary.contains("still busy"),
        "{runs:?}"
    );
    Ok(())
}

#[test]
fn tabs_of_agents_waiting_at_their_prompt_make_room() -> TestResult {
    let (tabs, runs) = repeat_job(agent_job("ready"))?;
    assert!(tabs <= 5, "{tabs} tabs are open");
    assert!(
        runs.iter().all(|r| r.status == CronRunStatus::Succeeded),
        "{runs:?}"
    );
    Ok(())
}
