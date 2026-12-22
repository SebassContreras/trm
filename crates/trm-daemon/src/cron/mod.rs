//! The cron scheduler: a daemon thread that fires due jobs, in the background or in a pane.
//!
//! **Missed runs.** If the daemon was not running when a job was due (WSL or Windows was
//! down), that run is *not* made up. At startup each such job gets one `Skipped` entry in its
//! history and its next run is computed from the present. Runs that were still going when the
//! daemon stopped are marked `Failed`.
//!
//! **Time zone.** `daily` schedules are wall-clock times in one daemon-wide IANA zone, stored
//! in `settings` (default Europe/Madrid). Changing it moves every enabled `daily` job.

pub mod schedule;
mod store;

use std::{
    collections::{HashMap, HashSet},
    io::Read,
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use rustix::process::{Pid, Signal, kill_process_group};
use trm_proto::{
    CronJobInfo, CronMode, CronRunId, CronRunStatus, DEFAULT_TIMEZONE, Placement, ProjectId,
    ProtocolError, SessionId,
};

pub use store::NewJob;

use crate::{
    error::StoreError,
    reaper::{self, Marker},
    session::{NewPane, Sessions, leave_pane, login_shell},
    storage::Store,
};

/// The `settings` key holding the IANA name of the schedule time zone.
pub const TIMEZONE_SETTING: &str = "timezone";

/// How often the scheduler looks for due jobs.
const TICK: Duration = Duration::from_secs(1);

/// Bytes of a background run's output kept as its summary (the tail).
const SUMMARY_BYTES: usize = 4096;

/// A background run that takes longer than this is killed.
const RUN_TIMEOUT: Duration = Duration::from_secs(3600);

/// Tabs a `persistent_pane` job may have open at once. The oldest finished one is closed to
/// make room; if all are still busy, the run is skipped.
const MAX_JOB_TABS: usize = 5;

const PANE_COLS: u16 = 120;
const PANE_ROWS: u16 = 30;

/// Seconds since the Unix epoch. A clock set before 1970 reads as 0, which only makes every
/// job look due once.
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct RunningCron {
    project: Option<ProjectId>,
    marker: Marker,
    killed: Arc<AtomicBool>,
}

/// Tracks active background cron runs so the user can force-kill them.
#[derive(Default)]
pub struct CronRegistry {
    runs: Mutex<HashMap<CronRunId, RunningCron>>,
}

impl CronRegistry {
    /// Force-kills a running background cron run and its descendants.
    /// Succeeds if the run has already finished.
    pub fn kill_run(&self, run: CronRunId) -> Result<(), ProtocolError> {
        let marker = {
            let runs = lock(&self.runs);
            let Some(entry) = runs.get(&run) else {
                return Ok(());
            };
            entry.killed.store(true, Ordering::Release);
            entry.marker.clone()
        };
        reaper::terminate_now(&[marker]).map_err(|e| ProtocolError::ProcessLookupFailed {
            reason: e.to_string(),
        })?;
        Ok(())
    }

    /// Force-kills all running background cron runs for `project`.
    pub fn kill_project_runs(&self, project: ProjectId) -> Result<(), ProtocolError> {
        let markers: Vec<Marker> = {
            let runs = lock(&self.runs);
            runs.values()
                .filter(|entry| entry.project == Some(project))
                .map(|entry| {
                    entry.killed.store(true, Ordering::Release);
                    entry.marker.clone()
                })
                .collect()
        };
        if markers.is_empty() {
            return Ok(());
        }
        reaper::terminate_now(&markers).map_err(|e| ProtocolError::ProcessLookupFailed {
            reason: e.to_string(),
        })?;
        Ok(())
    }

    /// Returns whether any background cron run is active for `project`.
    pub fn has_running_for(&self, project: ProjectId) -> bool {
        lock(&self.runs)
            .values()
            .any(|entry| entry.project == Some(project))
    }
}

/// Applies the missed-run policy and starts the scheduler thread.
pub fn start(sessions: &Arc<Sessions>) -> Result<Arc<CronRegistry>, StoreError> {
    let store = sessions.store();
    let now = unix_now();
    store.fail_interrupted_cron_runs(now)?;
    for job in store.due_cron_jobs(now)? {
        store.start_cron_run(
            job.id,
            now,
            CronRunStatus::Skipped,
            "missed: the daemon was not running at the scheduled time",
        )?;
        advance(sessions, &job, now)?;
    }
    // Daily jobs are read in the configured zone; this also fixes any stored before it existed.
    reschedule_daily(sessions)?;
    let registry = Arc::new(CronRegistry::default());
    let scheduler = Scheduler {
        sessions: Arc::clone(sessions),
        running: Mutex::new(HashSet::new()),
        registry: Arc::clone(&registry),
    };
    thread::spawn(move || scheduler.run());
    Ok(registry)
}

/// The time zone `daily` schedules are read in: the stored setting, else the default.
pub fn zone(store: &Store) -> Result<jiff::tz::TimeZone, ProtocolError> {
    let name = store
        .setting(TIMEZONE_SETTING)?
        .unwrap_or_else(|| DEFAULT_TIMEZONE.to_owned());
    schedule::timezone(&name).map_err(|_| ProtocolError::InvalidTimezone { name })
}

/// The first run of `text` after `now`, in the configured zone.
pub fn next_run(store: &Store, text: &str, now: u64) -> Result<u64, ProtocolError> {
    let parsed =
        schedule::parse(text).map_err(|reason| ProtocolError::InvalidSchedule { reason })?;
    parsed
        .next_after(now, &zone(store)?)
        .map_err(|reason| ProtocolError::InvalidSchedule { reason })
}

/// Moves a job's next run past `now`.
fn advance(sessions: &Sessions, job: &CronJobInfo, now: u64) -> Result<(), StoreError> {
    let store = sessions.store();
    match next_run(store, &job.schedule, now) {
        Ok(next) => store.set_next_run(job.id, next),
        // Unreachable for stored jobs (validated on create); disable rather than loop on it.
        Err(reason) => {
            eprintln!(
                "trm-daemon: cron job {:?} cannot be scheduled ({reason}); disabling it",
                job.id
            );
            store.set_cron_enabled(job.id, None).map(|_| ())
        }
    }
}

/// After the time zone changed: `daily` jobs move to the new wall-clock time. Intervals keep
/// their rhythm.
pub fn reschedule_daily(sessions: &Sessions) -> Result<(), StoreError> {
    let now = unix_now();
    for job in sessions.store().cron_jobs()? {
        let daily = matches!(
            schedule::parse(&job.schedule),
            Ok(schedule::Schedule::Daily { .. })
        );
        if job.enabled && daily {
            advance(sessions, &job, now)?;
        }
    }
    Ok(())
}

/// Recomputes `next_run` from `now` for all enabled jobs of a reopened project so they
/// do not fire all at once for time spent closed.
pub fn reschedule_project(sessions: &Sessions, project: ProjectId) -> Result<(), StoreError> {
    let now = unix_now();
    for job in sessions.store().cron_jobs()? {
        if job.project == Some(project) && job.enabled {
            advance(sessions, &job, now)?;
        }
    }
    Ok(())
}

struct Scheduler {
    sessions: Arc<Sessions>,
    /// Jobs with a background run in progress.
    running: Mutex<HashSet<trm_proto::CronJobId>>,
    registry: Arc<CronRegistry>,
}

impl Scheduler {
    fn run(self) -> ! {
        let this = Arc::new(self);
        loop {
            thread::sleep(TICK);
            let now = unix_now();
            match this.sessions.store().due_cron_jobs(now) {
                Ok(due) => {
                    for job in due {
                        if let Err(e) = this.fire(&job, now) {
                            eprintln!("trm-daemon: cron job {:?} could not start: {e}", job.id);
                        }
                    }
                }
                Err(e) => eprintln!("trm-daemon: cannot read the cron jobs: {e}"),
            }
        }
    }

    fn fire(self: &Arc<Self>, job: &CronJobInfo, now: u64) -> Result<(), StoreError> {
        let store = self.sessions.store();
        advance(&self.sessions, job, now)?;
        match job.mode {
            CronMode::Background => {
                if !lock(&self.running).insert(job.id) {
                    store.start_cron_run(
                        job.id,
                        now,
                        CronRunStatus::Skipped,
                        "skipped: the previous run is still going",
                    )?;
                    return Ok(());
                }
                let run = store.start_cron_run(job.id, now, CronRunStatus::Running, "")?;
                let this = Arc::clone(self);
                let job = job.clone();
                thread::spawn(move || {
                    this.run_background(&job, run);
                    lock(&this.running).remove(&job.id);
                });
            }
            CronMode::PersistentPane => {
                if !self.make_room(job)? {
                    store.start_cron_run(
                        job.id,
                        now,
                        CronRunStatus::Skipped,
                        &format!("skipped: {MAX_JOB_TABS} tabs of this job are still busy"),
                    )?;
                    return Ok(());
                }
                let run = store.start_cron_run(job.id, now, CronRunStatus::Running, "")?;
                let outcome = self.open_pane(job);
                let (status, summary, pane) = match outcome {
                    Ok(pane) => (
                        CronRunStatus::Succeeded,
                        format!("started in pane {}", pane.0),
                        Some(pane),
                    ),
                    Err(e) => (
                        CronRunStatus::Failed,
                        format!("could not open a pane: {e}"),
                        None,
                    ),
                };
                store.finish_cron_run(run, unix_now(), status, None, &summary, pane)?;
            }
        }
        Ok(())
    }

    /// Closes the job's oldest finished tabs until a new one fits. `false` if too many are
    /// still running something.
    fn make_room(&self, job: &CronJobInfo) -> Result<bool, StoreError> {
        let tabs = self.sessions.store().cron_job_tabs(job.id)?;
        let mut open = tabs.len();
        for (tab, pane) in tabs {
            if open < MAX_JOB_TABS {
                break;
            }
            let closed = self.sessions.is_idle(pane).and_then(|idle| {
                if idle {
                    // Survivors are already in the daemon's log; there is no client to tell.
                    self.sessions.close_tab(tab, |_| {})?;
                }
                Ok(idle)
            });
            match closed {
                Ok(true) => open -= 1,
                Ok(false) => {}
                Err(e) => eprintln!("trm-daemon: cannot close an old tab of a cron job: {e}"),
            }
        }
        Ok(open < MAX_JOB_TABS)
    }

    /// A new tab named after the job, with one pane that is typed the command.
    fn open_pane(&self, job: &CronJobInfo) -> Result<SessionId, ProtocolError> {
        let project = job.project.ok_or(ProtocolError::GlobalCronCannotUsePane)?;
        let store = self.sessions.store();
        let tab = store.create_tab(project, &job.name)?;
        let (session, pane) = self.sessions.spawn_detached_pane(NewPane {
            tab: tab.id,
            name: Some(&job.name),
            cols: PANE_COLS,
            rows: PANE_ROWS,
            placement: Placement::Beside,
            command: None,
            cwd: None,
        })?;
        // The tty holds the input until the shell is ready to read it.
        session.write_input(format!("{}\n", job.command).as_bytes())?;
        Ok(pane.id)
    }

    fn run_background(&self, job: &CronJobInfo, run: CronRunId) {
        let root = self.job_root(job);
        let result = execute(
            &job.command,
            root.as_deref(),
            Some((run, job.project, &self.registry)),
        );
        let (status, exit_code, summary) = match result {
            Ok(done) => (done.status, done.exit_code, done.summary),
            Err(e) => (CronRunStatus::Failed, None, format!("could not run: {e}")),
        };
        if let Err(e) = self.sessions.store().finish_cron_run(
            run,
            unix_now(),
            status,
            exit_code,
            &summary,
            None,
        ) {
            eprintln!("trm-daemon: cannot record the result of cron run {run:?}: {e}");
        }
    }

    fn job_root(&self, job: &CronJobInfo) -> Option<String> {
        let project_id = job.project?;
        match self.sessions.store().projects() {
            Ok(projects) => projects
                .into_iter()
                .find(|p| p.id == project_id)
                .map(|p| p.root),
            Err(e) => {
                eprintln!(
                    "trm-daemon: cannot look up the project of cron job {:?}: {e}",
                    job.id
                );
                None
            }
        }
    }
}

struct Finished {
    status: CronRunStatus,
    exit_code: Option<i32>,
    summary: String,
}

/// Runs `command` through the login shell with stderr merged into stdout, and waits for it.
fn execute(
    command: &str,
    root: Option<&str>,
    tracked: Option<(CronRunId, Option<ProjectId>, &CronRegistry)>,
) -> std::io::Result<Finished> {
    let token = reaper::new_token()?;
    let mut shell = Command::new(login_shell());
    leave_pane(&mut shell);
    shell
        .env(reaper::TOKEN_VAR, &token)
        .args(["-lc", &format!("exec 2>&1\n{command}")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // Its own process group, so a timeout can stop everything the job started.
        .process_group(0);
    match root.filter(|r| Path::new(r).is_dir()) {
        Some(dir) => {
            shell.current_dir(dir);
        }
        None => {
            if let Some(home) = std::env::var_os("HOME") {
                shell.current_dir(home);
            }
        }
    }
    let mut child = shell.spawn()?;
    let killed = Arc::new(AtomicBool::new(false));
    if let Some((run, project, registry)) = tracked {
        lock(&registry.runs).insert(
            run,
            RunningCron {
                project,
                marker: Marker::new(&token, child.id()),
                killed: Arc::clone(&killed),
            },
        );
    }
    let tail = Arc::new(Mutex::new(Vec::<u8>::new()));
    let reader = child.stdout.take().map(|stdout| {
        let tail = Arc::clone(&tail);
        thread::spawn(move || keep_tail(stdout, &tail))
    });

    let started = std::time::Instant::now();
    let (status, exit_code, note) = loop {
        if killed.load(Ordering::Acquire) {
            let _ = child.wait();
            break (
                CronRunStatus::Failed,
                None,
                Some("killed by the user".to_owned()),
            );
        }
        if let Some(code) = child.try_wait()? {
            if killed.load(Ordering::Acquire) {
                break (
                    CronRunStatus::Failed,
                    None,
                    Some("killed by the user".to_owned()),
                );
            }
            let exit = code.code();
            let status = if exit == Some(0) {
                CronRunStatus::Succeeded
            } else {
                CronRunStatus::Failed
            };
            break (status, exit, None);
        }
        if started.elapsed() > RUN_TIMEOUT {
            stop(&mut child);
            break (
                CronRunStatus::Failed,
                None,
                Some("timed out after 1 hour; killed".to_owned()),
            );
        }
        thread::sleep(Duration::from_millis(100));
    };
    if let Some((run, _, registry)) = tracked {
        lock(&registry.runs).remove(&run);
    }
    // The reader ends when the pipe closes; a job that left a background process holding it
    // open must not hold the run hostage.
    if let Some(reader) = reader {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !reader.is_finished() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
    }
    let output = String::from_utf8_lossy(&lock(&tail)).into_owned();
    let summary = match note {
        Some(note) => format!("{note}\n{output}"),
        None => output,
    };
    Ok(Finished {
        status,
        exit_code,
        summary,
    })
}

/// Kills the job's whole process group and reaps the shell.
fn stop(child: &mut Child) {
    if let Some(group) = i32::try_from(child.id()).ok().and_then(Pid::from_raw)
        && let Err(e) = kill_process_group(group, Signal::KILL)
        && e != rustix::io::Errno::SRCH
    {
        eprintln!("trm-daemon: cannot kill a timed-out cron job: {e}");
    }
    if let Err(e) = child.wait() {
        eprintln!("trm-daemon: cannot reap a timed-out cron job: {e}");
    }
}

/// Reads `source` to its end, keeping only the last [`SUMMARY_BYTES`] bytes.
fn keep_tail(mut source: impl Read, tail: &Mutex<Vec<u8>>) {
    let mut chunk = [0u8; 4096];
    loop {
        match source.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let mut kept = lock(tail);
                kept.extend_from_slice(&chunk[..n]);
                if kept.len() > SUMMARY_BYTES {
                    let excess = kept.len() - SUMMARY_BYTES;
                    kept.drain(..excess);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => {
                eprintln!("trm-daemon: reading a cron job's output failed: {e}");
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_background_run_captures_both_streams_and_the_exit_code() -> std::io::Result<()> {
        let done = execute("echo out; echo err >&2; exit 3", None, None)?;
        assert_eq!(done.status, CronRunStatus::Failed);
        assert_eq!(done.exit_code, Some(3));
        assert!(done.summary.contains("out") && done.summary.contains("err"));
        let ok = execute("true", None, None)?;
        assert_eq!(
            (ok.status, ok.exit_code),
            (CronRunStatus::Succeeded, Some(0))
        );
        Ok(())
    }

    #[test]
    fn only_the_tail_of_long_output_is_kept() -> std::io::Result<()> {
        let done = execute("seq 1 5000", None, None)?;
        assert!(done.summary.len() <= SUMMARY_BYTES);
        assert!(done.summary.trim_end().ends_with("5000"));
        Ok(())
    }
}
