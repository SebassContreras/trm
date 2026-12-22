//! UX-S12 E2E: process listing, force-killing stuck sessions, and killing running cron jobs.
//! Real daemon, real shells, checked against `/proc`.

use std::{
    error::Error,
    fs,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;
use trm_proto::{
    ClientMessage, CronCommand, CronMode, CronRunInfo, CronRunStatus, PROTOCOL_VERSION, PaneInfo,
    ProcessInfo, ProcessState, ProjectId, ServerMessage, SessionId, TabId, read_frame, write_frame,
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

    fn read_pid(&self, name: &str) -> Result<u32, Box<dyn Error>> {
        let path = self.dir.path().join(name);
        eventually(&format!("pid file {}", path.display()), || {
            let Ok(text) = fs::read_to_string(&path) else {
                return Ok(None);
            };
            Ok(text.trim().parse::<u32>().ok())
        })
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
                | ServerMessage::ProcessesSurvived { .. } => continue,
                other => return Ok(other),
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

    fn create_pane(&mut self, tab: TabId, name: &str) -> Result<PaneInfo, Box<dyn Error>> {
        match self.call(&ClientMessage::CreatePane {
            tab,
            name: Some(name.to_owned()),
            cols: 80,
            rows: 24,
            placement: trm_proto::Placement::Beside,
            command: None,
            cwd: None,
        })? {
            ServerMessage::PaneCreated { pane, .. } => Ok(pane),
            other => Err(format!("expected PaneCreated, got {other:?}").into()),
        }
    }

    fn send(&mut self, session: SessionId, line: &str) -> Result<(), Box<dyn Error>> {
        write_frame(
            &mut self.stream,
            &ClientMessage::PtyInput {
                session,
                data: format!("{line}\n").into_bytes(),
            },
        )?;
        Ok(())
    }

    fn list_processes(&mut self) -> Result<Vec<ProcessInfo>, Box<dyn Error>> {
        match self.call(&ClientMessage::ListProcesses)? {
            ServerMessage::Processes { processes } => Ok(processes),
            other => Err(format!("expected Processes, got {other:?}").into()),
        }
    }

    fn kill_session(&mut self, session: SessionId) -> Result<(), Box<dyn Error>> {
        match self.call(&ClientMessage::KillSession { session })? {
            ServerMessage::SessionKilled { .. } => Ok(()),
            other => Err(format!("expected SessionKilled, got {other:?}").into()),
        }
    }

    fn kill_cron_run(&mut self, run: trm_proto::CronRunId) -> Result<(), Box<dyn Error>> {
        match self.call(&ClientMessage::KillCronRun { run })? {
            ServerMessage::CronRunKilled { .. } => Ok(()),
            other => Err(format!("expected CronRunKilled, got {other:?}").into()),
        }
    }

    fn cron_runs(&mut self, job: trm_proto::CronJobId) -> Result<Vec<CronRunInfo>, Box<dyn Error>> {
        match self.call(&ClientMessage::ListCronRuns {
            job: Some(job),
            limit: 10,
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
        if let Some(value) = check()? {
            return Ok(value);
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for {what}").into());
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn is_alive(pid: u32) -> bool {
    let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some((_, tail)) = stat.rsplit_once(')') else {
        return false;
    };
    let state = tail.split_whitespace().next();
    !matches!(state, Some("Z" | "X"))
}

#[test]
fn lists_sessions_across_projects_and_kills_one() -> TestResult {
    let daemon = Daemon::start()?;
    let mut client = daemon.client()?;

    let root_a = daemon.dir.path().join("alpha");
    let root_b = daemon.dir.path().join("beta");
    fs::create_dir_all(&root_a)?;
    fs::create_dir_all(&root_b)?;

    let proj_a = client.create_project("alpha", &root_a)?;
    let proj_b = client.create_project("beta", &root_b)?;
    let tab_a = client.create_tab(proj_a, "tab-a")?;
    let tab_b = client.create_tab(proj_b, "tab-b")?;

    let pane_a = client.create_pane(tab_a, "shell-a")?;
    let pane_b = client.create_pane(tab_b, "shell-b")?;

    let processes = client.list_processes()?;
    let info_a = processes
        .iter()
        .find(|p| p.session == pane_a.id)
        .ok_or("missing session A")?;
    let info_b = processes
        .iter()
        .find(|p| p.session == pane_b.id)
        .ok_or("missing session B")?;

    assert_eq!(info_a.project, "alpha");
    assert_eq!(info_a.tab, "tab-a");
    assert_eq!(info_a.pane_name, "shell-a");
    assert_eq!(info_a.state, ProcessState::Running);
    assert!(is_alive(info_a.pid));

    assert_eq!(info_b.project, "beta");
    assert_eq!(info_b.tab, "tab-b");
    assert_eq!(info_b.pane_name, "shell-b");
    assert_eq!(info_b.state, ProcessState::Running);
    assert!(is_alive(info_b.pid));

    let pid_a = info_a.pid;
    let pid_b = info_b.pid;
    client.kill_session(pane_a.id)?;
    // Stale kill is a success.
    client.kill_session(pane_a.id)?;

    assert!(!is_alive(pid_a), "killed session pid {pid_a} still alive");
    assert!(is_alive(pid_b), "sibling session pid {pid_b} died");

    let remaining = client.list_processes()?;
    assert!(remaining.iter().all(|p| p.session != pane_a.id));
    assert!(remaining.iter().any(|p| p.session == pane_b.id));
    Ok(())
}

#[test]
fn stuck_closing_session_is_flagged_and_force_killed() -> TestResult {
    let daemon = Daemon::start()?;
    let mut client = daemon.client()?;

    let root = daemon.dir.path().join("proj");
    fs::create_dir_all(&root)?;
    let proj = client.create_project("proj", &root)?;
    let tab = client.create_tab(proj, "main")?;
    let pane = client.create_pane(tab, "trapper")?;

    client.send(
        pane.id,
        &format!(
            "trap '' HUP; echo $$ > {}/trapper.pid; sleep 60",
            daemon.dir.path().display()
        ),
    )?;
    let pid = daemon.read_pid("trapper.pid")?;

    match client.call(&ClientMessage::ClosePane { session: pane.id })? {
        ServerMessage::PaneClosed { .. } => {}
        other => return Err(format!("expected PaneClosed, got {other:?}").into()),
    }

    // During the SIGHUP grace period, the trapped shell is still alive and appears as Closing.
    let closing = eventually("session to appear as Closing", || {
        let list = client.list_processes()?;
        Ok(list
            .into_iter()
            .find(|p| p.session == pane.id && p.state == ProcessState::Closing))
    })?;
    assert!(is_alive(pid), "expected pid {pid} to be alive while Closing");
    assert_eq!(closing.project, "proj");

    client.kill_session(pane.id)?;
    assert!(!is_alive(pid), "force-killed pid {pid} still alive");

    let list = client.list_processes()?;
    assert!(list.iter().all(|p| p.session != pane.id));
    Ok(())
}

#[test]
fn killing_a_background_cron_run_stops_detached_children_and_marks_failed() -> TestResult {
    let daemon = Daemon::start()?;
    let mut client = daemon.client()?;

    let root = daemon.dir.path().join("cron-proj");
    fs::create_dir_all(&root)?;
    let proj = client.create_project("cron-proj", &root)?;

    let pid_file = daemon.dir.path().join("cron_setsid.pid");
    let command = format!(
        "setsid sleep 60 >/dev/null 2>&1 & echo $! > {}; wait",
        pid_file.display()
    );
    let job = match client.call(&ClientMessage::CreateCronJob {
        project: Some(proj),
        name: "long-job".to_owned(),
        schedule: "every 1s".to_owned(),
        command: CronCommand::shell(command),
        mode: CronMode::Background,
    })? {
        ServerMessage::CronJobCreated { job } => job,
        other => return Err(format!("expected CronJobCreated, got {other:?}").into()),
    };

    let child_pid = daemon.read_pid("cron_setsid.pid")?;
    assert!(is_alive(child_pid));

    let run = eventually("running cron run", || {
        let runs = client.cron_runs(job.id)?;
        Ok(runs
            .into_iter()
            .find(|r| r.status == CronRunStatus::Running))
    })?;

    client.kill_cron_run(run.id)?;
    // Stale kill is a success.
    client.kill_cron_run(run.id)?;

    assert!(
        !is_alive(child_pid),
        "setsid child {child_pid} of killed cron run still alive"
    );

    let finished = eventually("cron run marked Failed", || {
        let runs = client.cron_runs(job.id)?;
        Ok(runs
            .into_iter()
            .find(|r| r.id == run.id && r.status == CronRunStatus::Failed))
    })?;
    assert!(
        finished.summary.contains("killed by the user"),
        "expected 'killed by the user' in summary, got {:?}",
        finished.summary
    );
    Ok(())
}
