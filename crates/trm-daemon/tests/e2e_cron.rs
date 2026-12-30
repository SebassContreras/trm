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
    ClientMessage, CommandRunId, CronCommand, CronJobId, CronJobInfo, CronMode, CronRunInfo, CronRunStatus,
    MAX_CRON_COMMAND_LEN, MAX_CRON_TYPED_LEN, PROTOCOL_VERSION, ProjectId, ProtocolError, ServerMessage, SessionId, read_frame, write_frame,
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

    fn job_opt(
        &mut self,
        project: Option<ProjectId>,
        name: &str,
        schedule: &str,
        command: &str,
        mode: CronMode,
    ) -> Result<ServerMessage, Box<dyn Error>> {
        self.call(&ClientMessage::CreateCronJob {
            project,
            name: name.to_owned(),
            schedule: schedule.to_owned(),
            command: CronCommand::shell(command),
            mode,
        })
    }

    fn job(
        &mut self,
        project: ProjectId,
        name: &str,
        schedule: &str,
        command: &str,
        mode: CronMode,
    ) -> Result<ServerMessage, Box<dyn Error>> {
        self.job_opt(Some(project), name, schedule, command, mode)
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

/// Linux itself sets both limits, so only a real run shows that they are not too high.
#[test]
fn commands_of_the_longest_length_run_whole_in_both_modes() -> TestResult {
    let daemon = Daemon::start()?;
    let mut client = daemon.client()?;
    let project = client.project("p", &daemon.root()?)?;
    for (name, mode, limit) in [
        ("bg", CronMode::Background, MAX_CRON_COMMAND_LEN),
        ("pane", CronMode::PersistentPane, MAX_CRON_TYPED_LEN),
    ] {
        let marker = daemon.dir.path().join(name);
        let end = format!("; echo whole > {}", marker.display());
        let command = format!(": {}{end}", "a".repeat(limit - 2 - end.len()));
        assert_eq!(command.len(), limit);
        let job = client.created(project, name, "daily 03:00", &command, mode)?;
        let started = client.call(&ClientMessage::RunCronJob { job: job.id })?;
        assert!(
            !matches!(started, ServerMessage::Error(_)),
            "{name}: {started:?}"
        );
        eventually(&format!("the end of the {name} command"), || {
            Ok(fs::read_to_string(&marker)
                .is_ok_and(|text| text == "whole\n")
                .then_some(()))
        })?;
    }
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
        ServerMessage::Error(ProtocolError::InvalidCommand { .. })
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

#[test]
fn global_cron_persists_updates_survives_project_removal_and_rejects_pane_mode() -> TestResult {
    let mut daemon = Daemon::start()?;
    let mut client = daemon.client()?;
    let proj_dir = daemon.dir.path().join("proj-a");
    std::fs::create_dir_all(&proj_dir)?;
    let project = client.project("proj-a", &proj_dir.to_string_lossy())?;

    // Global + PersistentPane must be refused.
    let bad = client.job_opt(None, "bad-global", "every 5m", "true", CronMode::PersistentPane)?;
    assert_eq!(bad, ServerMessage::Error(ProtocolError::GlobalCronCannotUsePane));

    // Create a global background job and a project job.
    let global = match client.job_opt(None, "global-clean", "every 10m", "pwd", CronMode::Background)? {
        ServerMessage::CronJobCreated { job } => job,
        other => return Err(format!("expected CronJobCreated, got {other:?}").into()),
    };
    assert_eq!(global.project, None);
    let _proj_job = client.created(project, "proj-job", "every 10m", "true", CronMode::Background)?;

    // Update global job: next_run moves and enabled stays true.
    let updated = match client.call(&ClientMessage::UpdateCronJob {
        job: global.id,
        name: "global-clean-v2".to_owned(),
        schedule: "every 1h".to_owned(),
        command: CronCommand::shell("echo hi"),
        mode: CronMode::Background,
    })? {
        ServerMessage::CronJobUpdated { job } => job,
        other => return Err(format!("expected CronJobUpdated, got {other:?}").into()),
    };
    assert_eq!(updated.name, "global-clean-v2");
    assert!(updated.enabled);
    assert_ne!(updated.next_run, global.next_run);

    // Removing the project deletes only its own job, keeping the global job.
    assert_eq!(
        client.call(&ClientMessage::RemoveProject { project })?,
        ServerMessage::ProjectRemoved { project }
    );

    // Restart daemon and verify the global job survived with updated fields.
    drop(client);
    daemon.stop();
    daemon.launch()?;
    let mut client = daemon.client()?;
    match client.call(&ClientMessage::ListCronJobs)? {
        ServerMessage::CronJobs { jobs } => {
            assert_eq!(jobs.len(), 1);
            assert_eq!(jobs[0].id, global.id);
            assert_eq!(jobs[0].project, None);
            assert_eq!(jobs[0].name, "global-clean-v2");
        }
        other => return Err(format!("expected CronJobs, got {other:?}").into()),
    }

    Ok(())
}

#[test]
fn manual_run_fires_disabled_job_without_changing_schedule() -> TestResult {
    let daemon = Daemon::start()?;
    let mut client = daemon.client()?;
    let project = client.project("p", &daemon.root()?)?;
    let bg = client.created(
        project,
        "manual-bg",
        "daily 03:00",
        "echo manual-ok; echo '<h1>report</h1>' > \"$TRM_CRON_ARTIFACTS_DIR/report.html\"",
        CronMode::Background,
    )?;
    // Disable it first: manual run must still work and leave it disabled.
    match client.call(&ClientMessage::SetCronEnabled {
        job: bg.id,
        enabled: false,
    })? {
        ServerMessage::CronJobUpdated { job } => assert!(!job.enabled && job.next_run.is_none()),
        other => return Err(format!("expected CronJobUpdated, got {other:?}").into()),
    }

    let triggered_run = match client.call(&ClientMessage::RunCronJob { job: bg.id })? {
        ServerMessage::CronJobTriggered { job, run, pane } => {
            assert_eq!(job, bg.id);
            assert!(pane.is_none());
            run
        }
        other => return Err(format!("expected CronJobTriggered, got {other:?}").into()),
    };

    let completed = eventually("manual background run to finish", || {
        Ok(client
            .runs(Some(bg.id))?
            .into_iter()
            .find(|r| r.id == triggered_run && r.status == CronRunStatus::Succeeded))
    })?;
    assert!(
        completed.summary.contains("manual-ok"),
        "summary: {:?}",
        completed.summary
    );
    let run_dir = PathBuf::from(completed.run_dir.ok_or("expected run_dir to be set")?);
    assert_eq!(completed.artifact_count, 1);
    assert!(fs::read_to_string(run_dir.join("output.log"))?.contains("manual-ok"));
    assert!(
        fs::read_to_string(run_dir.join("artifacts/report.html"))?.contains("<h1>report</h1>")
    );

    // List artifacts and read full log over the wire.
    match client.call(&ClientMessage::ListCronRunArtifacts { run: triggered_run })? {
        ServerMessage::CronRunArtifacts { run, artifacts } => {
            assert_eq!(run, triggered_run);
            assert_eq!(artifacts.len(), 1);
            assert_eq!(artifacts[0].path, "report.html");
            assert!(artifacts[0].size > 0);
        }
        other => return Err(format!("expected CronRunArtifacts, got {other:?}").into()),
    }
    match client.call(&ClientMessage::ReadCronRunLog {
        run: triggered_run,
        offset: 0,
        max_bytes: 1024,
    })? {
        ServerMessage::CronRunLog {
            run,
            offset,
            content,
            total_size,
        } => {
            assert_eq!((run, offset), (triggered_run, 0));
            assert!(content.contains("manual-ok"));
            assert!(total_size >= content.len() as u64);
        }
        other => return Err(format!("expected CronRunLog, got {other:?}").into()),
    }
    // Traversal out of artifacts/ must be rejected.
    let escape = client.call(&ClientMessage::ResolveCronArtifactPath {
        run: triggered_run,
        path: "../output.log".to_owned(),
    })?;
    assert!(matches!(
        escape,
        ServerMessage::Error(ProtocolError::PathOutsideProject { .. })
    ));

    match client.call(&ClientMessage::ListCronJobs)? {
        ServerMessage::CronJobs { jobs } => {
            let found = jobs.iter().find(|j| j.id == bg.id).ok_or("job missing")?;
            assert!(!found.enabled && found.next_run.is_none());
        }
        other => return Err(format!("expected CronJobs, got {other:?}").into()),
    }

    // Deleting the job removes its workspace directory on disk.
    let job_dir = run_dir.parent().ok_or("expected job parent dir")?.to_path_buf();
    assert!(job_dir.is_dir());
    assert_eq!(
        client.call(&ClientMessage::DeleteCronJob { job: bg.id })?,
        ServerMessage::CronJobDeleted { job: bg.id }
    );
    assert!(!job_dir.exists(), "job workspace was not cleaned up");

    // Manual trigger on unknown job returns typed error.
    let missing = client.call(&ClientMessage::RunCronJob {
        job: CronJobId(9999),
    })?;
    assert_eq!(
        missing,
        ServerMessage::Error(ProtocolError::UnknownCronJob {
            job: CronJobId(9999)
        })
    );

    Ok(())
}

#[test]
fn a_command_of_a_client_runs_in_the_background_and_tells_how_it_ended() -> TestResult {
    let daemon = Daemon::start()?;
    let mut client = daemon.client()?;
    let root = daemon.root()?;
    let project = client.project("p", &root)?;
    let run = |id: u64, project, command: &str| ClientMessage::RunCommand {
        run: CommandRunId(id),
        project,
        cwd: None,
        command: command.to_owned(),
    };
    let finished = |reply| match reply {
        ServerMessage::CommandFinished {
            run,
            exit_code,
            output,
        } => Ok((run.0, exit_code, output)),
        other => Err(format!("expected CommandFinished, got {other:?}")),
    };

    let done = finished(client.call(&run(1, project, "pwd; echo err >&2; exit 3"))?)?;
    assert_eq!(done, (1, Some(3), format!("{root}\nerr\n")));

    // What cannot start is told the same way, or the client would wait for it forever.
    let (id, code, output) = finished(client.call(&run(2, ProjectId(99), "true"))?)?;
    assert_eq!((id, code), (2, None));
    assert!(output.contains("no such project"), "{output}");

    // One that goes on does not hold up the rest, and another client cannot end it.
    let marker = daemon.dir.path().join("started");
    let long = format!("echo > {}; sleep 300", marker.display());
    write_frame(&mut client.stream, &run(3, project, &long))?;
    eventually("the long command", || Ok(marker.exists().then_some(())))?;
    let kill = ClientMessage::KillCommand {
        run: CommandRunId(3),
    };
    let mut other = daemon.client()?;
    write_frame(&mut other.stream, &kill)?;
    assert!(matches!(
        other.call(&ClientMessage::Ping { seq: 1 })?,
        ServerMessage::Pong { seq: 1 }
    ));
    assert_eq!(finished(client.call(&run(4, project, "true"))?)?.0, 4);

    let (id, code, output) = finished(client.call(&kill)?)?;
    assert_eq!((id, code), (3, None));
    assert!(output.contains("killed by the user"), "{output}");
    // Nothing of this is a job, so it leaves no history.
    assert!(client.runs(None)?.is_empty());
    Ok(())
}

#[test]
fn a_client_that_leaves_is_let_go_while_its_command_goes_on() -> TestResult {
    let daemon = Daemon::start()?;
    let mut client = daemon.client()?;
    let project = client.project("p", &daemon.root()?)?;
    let dir = daemon.dir.path();
    let (started, gone, ended) = (dir.join("started"), dir.join("gone"), dir.join("ended"));
    write_frame(
        &mut client.stream,
        &ClientMessage::RunCommand {
            run: CommandRunId(1),
            project,
            cwd: None,
            command: format!(
                "echo > {}; until [ -e {} ]; do sleep 0.1; done; echo > {}",
                started.display(),
                gone.display(),
                ended.display()
            ),
        },
    )?;
    eventually("the command", || Ok(started.exists().then_some(())))?;

    // The daemon closes its end at once instead of when the command ends.
    client.stream.shutdown(std::net::Shutdown::Write)?;
    client.stream.set_read_timeout(Some(TIMEOUT))?;
    assert!(read_frame::<ServerMessage, _>(&mut client.stream)?.is_none());
    fs::write(&gone, "")?;
    eventually("the end of the command", || Ok(ended.exists().then_some(())))
}
