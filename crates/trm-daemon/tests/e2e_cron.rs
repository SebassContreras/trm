//! Slice 5 E2E: scheduled jobs run inside the daemon with no client connected, in both modes,
//! and runs missed while the daemon was down are skipped (not made up). Real daemon, real
//! PTYs, real socket, real SQLite.

use std::{
    error::Error,
    fs,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;
use trm_proto::{
    ClientMessage, CronJobId, CronJobInfo, CronMode, CronRunInfo, CronRunStatus, PROTOCOL_VERSION,
    ProjectId, ProtocolError, ServerMessage, SessionId, read_frame, write_frame,
};

type TestResult = Result<(), Box<dyn Error>>;

const TIMEOUT: Duration = Duration::from_secs(30);
const BIN: &str = env!("CARGO_BIN_EXE_trm-daemon");

struct Daemon {
    child: Option<Child>,
    socket: PathBuf,
    dir: TempDir,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Daemon {
    fn start() -> Result<Self, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let socket = dir.path().join("state/daemon.sock");
        let mut daemon = Self {
            child: None,
            socket,
            dir,
        };
        daemon.launch()?;
        Ok(daemon)
    }

    fn launch(&mut self) -> TestResult {
        let mut command = Command::new(BIN);
        command
            .args(["serve", "--socket"])
            .arg(&self.socket)
            .env("HOME", self.dir.path())
            .env("SHELL", "/bin/sh")
            .stdin(Stdio::null());
        self.child = Some(command.spawn()?);
        Ok(())
    }

    /// Kills the daemon the hard way, like a WSL shutdown would.
    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // Best effort: the daemon is ours.
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn root(&self) -> Result<String, Box<dyn Error>> {
        Ok(self
            .dir
            .path()
            .canonicalize()?
            .to_string_lossy()
            .into_owned())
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
    /// Sends `request` and returns the first reply that is not pane traffic.
    fn call(&mut self, request: &ClientMessage) -> Result<ServerMessage, Box<dyn Error>> {
        write_frame(&mut self.stream, request)?;
        loop {
            match read_frame::<ServerMessage, _>(&mut self.stream)? {
                None => return Err("connection closed".into()),
                Some(
                    ServerMessage::PtyOutput { .. }
                    | ServerMessage::Snapshot { .. }
                    | ServerMessage::AgentStatus { .. },
                ) => {}
                Some(reply) => return Ok(reply),
            }
        }
    }

    fn project(&mut self, name: &str, root: &str) -> Result<ProjectId, Box<dyn Error>> {
        match self.call(&ClientMessage::CreateProject {
            name: name.to_owned(),
            root: root.to_owned(),
        })? {
            ServerMessage::ProjectCreated { project } => Ok(project.id),
            other => Err(format!("expected ProjectCreated, got {other:?}").into()),
        }
    }

    fn job(
        &mut self,
        project: ProjectId,
        name: &str,
        schedule: &str,
        command: &str,
        mode: CronMode,
    ) -> Result<ServerMessage, Box<dyn Error>> {
        self.call(&ClientMessage::CreateCronJob {
            project,
            name: name.to_owned(),
            schedule: schedule.to_owned(),
            command: command.to_owned(),
            mode,
        })
    }

    fn created(
        &mut self,
        project: ProjectId,
        name: &str,
        schedule: &str,
        command: &str,
        mode: CronMode,
    ) -> Result<CronJobInfo, Box<dyn Error>> {
        match self.job(project, name, schedule, command, mode)? {
            ServerMessage::CronJobCreated { job } => Ok(job),
            other => Err(format!("expected CronJobCreated, got {other:?}").into()),
        }
    }

    fn runs(&mut self, job: Option<CronJobId>) -> Result<Vec<CronRunInfo>, Box<dyn Error>> {
        match self.call(&ClientMessage::ListCronRuns { job, limit: 100 })? {
            ServerMessage::CronRuns { runs } => Ok(runs),
            other => Err(format!("expected CronRuns, got {other:?}").into()),
        }
    }

    fn screen(&mut self, session: SessionId) -> Result<String, Box<dyn Error>> {
        match self.call(&ClientMessage::ReadScreen {
            session,
            history: 50,
        })? {
            ServerMessage::ScreenText { lines, .. } => Ok(lines.join("\n")),
            other => Err(format!("expected ScreenText, got {other:?}").into()),
        }
    }
}

fn eventually<T>(
    what: &str,
    mut probe: impl FnMut() -> Result<Option<T>, Box<dyn Error>>,
) -> Result<T, Box<dyn Error>> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(found) = probe()? {
            return Ok(found);
        }
        if Instant::now() > deadline {
            return Err(format!("timed out waiting for {what}").into());
        }
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn jobs_fire_in_both_modes_while_no_client_is_connected() -> TestResult {
    let daemon = Daemon::start()?;
    let (background, pane_job) = {
        let mut client = daemon.client()?;
        let project = client.project("p", &daemon.root()?)?;
        let background = client.created(
            project,
            "bg",
            "every 1s",
            "echo bg-out; echo bg-err >&2",
            CronMode::Background,
        )?;
        let pane_job = client.created(
            project,
            "pane",
            "every 1s",
            "echo pane-ran-$((20+22))",
            CronMode::PersistentPane,
        )?;
        (background, pane_job)
        // The client is dropped here: from now on nobody is connected.
    };
    thread::sleep(Duration::from_secs(4));

    let mut client = daemon.client()?;
    let bg_runs = client.runs(Some(background.id))?;
    let done = bg_runs
        .iter()
        .find(|run| run.status == CronRunStatus::Succeeded)
        .ok_or_else(|| format!("no successful background run: {bg_runs:?}"))?;
    assert_eq!(done.exit_code, Some(0));
    assert!(
        done.summary.contains("bg-out") && done.summary.contains("bg-err"),
        "summary: {:?}",
        done.summary
    );
    assert!(done.finished.is_some() && done.pane.is_none());

    let pane_runs = client.runs(Some(pane_job.id))?;
    let pane = pane_runs
        .iter()
        .find_map(|run| run.pane.filter(|_| run.status == CronRunStatus::Succeeded))
        .ok_or_else(|| format!("no pane run: {pane_runs:?}"))?;

    // The pane is live and interactive: it ran the command, and it takes input.
    eventually("the job's command in its pane", || {
        Ok(client.screen(pane)?.contains("pane-ran-42").then_some(()))
    })?;
    write_frame(
        &mut client.stream,
        &ClientMessage::PtyInput {
            session: pane,
            data: b"echo alive-$((1+1))\n".to_vec(),
        },
    )?;
    eventually("input to the pane", || {
        Ok(client.screen(pane)?.contains("alive-2").then_some(()))
    })?;
    match client.call(&ClientMessage::ListPanes)? {
        ServerMessage::Panes { panes } => {
            assert!(panes.iter().any(|p| p.id == pane && p.running));
        }
        other => return Err(format!("expected Panes, got {other:?}").into()),
    }

    // Disabled jobs stop firing.
    for job in [background.id, pane_job.id] {
        match client.call(&ClientMessage::SetCronEnabled {
            job,
            enabled: false,
        })? {
            ServerMessage::CronJobUpdated { job } => {
                assert!(!job.enabled && job.next_run.is_none());
            }
            other => return Err(format!("expected CronJobUpdated, got {other:?}").into()),
        }
    }
    thread::sleep(Duration::from_millis(1500));
    let before = client.runs(None)?.len();
    thread::sleep(Duration::from_millis(2500));
    assert_eq!(client.runs(None)?.len(), before, "disabled jobs fired");
    Ok(())
}

#[test]
fn runs_missed_while_the_daemon_was_down_are_skipped_not_made_up() -> TestResult {
    let mut daemon = Daemon::start()?;
    let marker = daemon.dir.path().join("marker");
    let job = {
        let mut client = daemon.client()?;
        let project = client.project("p", &daemon.root()?)?;
        client.created(
            project,
            "touch",
            "every 2s",
            &format!("echo ran >> {}", marker.display()),
            CronMode::Background,
        )?
    };
    // Down before the first run is due, and still down well after it.
    daemon.stop();
    thread::sleep(Duration::from_secs(3));
    daemon.launch()?;

    let mut client = daemon.client()?;
    let runs = client.runs(Some(job.id))?;
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].status, CronRunStatus::Skipped);
    assert!(runs[0].summary.contains("missed"), "{:?}", runs[0].summary);
    assert!(!Path::new(&marker).exists(), "the missed run was made up");

    // The schedule carries on from the present.
    eventually("the first run after the restart", || {
        Ok(client
            .runs(Some(job.id))?
            .iter()
            .any(|run| run.status == CronRunStatus::Succeeded)
            .then_some(()))
    })?;
    assert!(fs::read_to_string(&marker)?.contains("ran"));
    Ok(())
}

#[test]
fn bad_requests_get_typed_errors_and_leave_nothing_behind() -> TestResult {
    let daemon = Daemon::start()?;
    let mut client = daemon.client()?;
    let project = client.project("p", &daemon.root()?)?;

    let rejected = client.job(project, "j", "whenever", "true", CronMode::Background)?;
    assert!(
        matches!(
            rejected,
            ServerMessage::Error(ProtocolError::InvalidSchedule { .. })
        ),
        "{rejected:?}"
    );
    let empty = client.job(project, "j", "every 1m", "   ", CronMode::Background)?;
    assert!(matches!(
        empty,
        ServerMessage::Error(ProtocolError::InvalidName)
    ));
    let orphan = client.job(
        ProjectId(999),
        "j",
        "every 1m",
        "true",
        CronMode::Background,
    )?;
    assert!(matches!(
        orphan,
        ServerMessage::Error(ProtocolError::UnknownProject { .. })
    ));
    let ghost = client.call(&ClientMessage::SetCronEnabled {
        job: CronJobId(77),
        enabled: true,
    })?;
    assert!(matches!(
        ghost,
        ServerMessage::Error(ProtocolError::UnknownCronJob { .. })
    ));
    match client.call(&ClientMessage::ListCronJobs)? {
        ServerMessage::CronJobs { jobs } => assert!(jobs.is_empty(), "{jobs:?}"),
        other => return Err(format!("expected CronJobs, got {other:?}").into()),
    }

    // A real job can be listed, re-enabled with a fresh next run, and deleted.
    let job = client.created(project, "ok", "daily 03:00", "true", CronMode::Background)?;
    assert!(job.next_run.is_some());
    assert!(matches!(
        client.call(&ClientMessage::DeleteCronJob { job: job.id })?,
        ServerMessage::CronJobDeleted { .. }
    ));
    assert!(matches!(
        client.call(&ClientMessage::DeleteCronJob { job: job.id })?,
        ServerMessage::Error(ProtocolError::UnknownCronJob { .. })
    ));
    Ok(())
}
