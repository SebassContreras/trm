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
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Component, Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use rustix::process::{Pid, Signal, kill_process_group};
use trm_proto::{
    CronArtifactInfo, CronJobId, CronJobInfo, CronMode, CronRunId, CronRunStatus, DEFAULT_TIMEZONE,
    MAX_FS_READ, Placement, ProjectId, ProtocolError, SessionId,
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

/// Number of background run workspace directories kept per job (older ones are pruned).
const MAX_RUN_DIRS_PER_JOB: usize = 20;

/// Maximum number of artifact entries returned by `ListCronRunArtifacts`.
const MAX_ARTIFACTS_LISTED: usize = 200;

/// Environment variables exported to background cron runs.
pub const ENV_JOB_ID: &str = "TRM_CRON_JOB_ID";
pub const ENV_RUN_ID: &str = "TRM_CRON_RUN_ID";
pub const ENV_RUN_DIR: &str = "TRM_CRON_RUN_DIR";
pub const ENV_ARTIFACTS_DIR: &str = "TRM_CRON_ARTIFACTS_DIR";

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

/// Tracks active background cron runs and allows manual triggers and force-kills.
#[derive(Default)]
pub struct CronRegistry {
    runs: Mutex<HashMap<CronRunId, RunningCron>>,
    scheduler: OnceLock<Arc<Scheduler>>,
    runs_root: OnceLock<PathBuf>,
}

impl CronRegistry {
    /// Removes the on-disk workspace directory for `job` (`<runs_root>/<job_id>/`).
    /// Errors are logged and ignored so deleting a job never fails on missing files.
    pub fn remove_job_dir(&self, job: CronJobId) {
        let Some(root) = self.runs_root.get() else {
            return;
        };
        let dir = root.join(job.0.to_string());
        if let Err(e) = fs::remove_dir_all(&dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!(
                "trm-daemon: cannot remove cron workspace {}: {e}",
                dir.display()
            );
        }
    }

    /// Immediately fires `job` without modifying its `enabled` flag or `next_run` schedule.
    pub fn run_now(&self, job: CronJobId) -> Result<(CronRunId, Option<SessionId>), ProtocolError> {
        let Some(scheduler) = self.scheduler.get() else {
            return Err(ProtocolError::ProcessLookupFailed {
                reason: "cron scheduler is not running".to_owned(),
            });
        };
        let info = scheduler
            .sessions
            .store()
            .cron_job(job)?
            .ok_or(ProtocolError::UnknownCronJob { job })?;
        Ok(scheduler.fire(&info, unix_now(), false)?)
    }

    fn run_dir(&self, run: CronRunId) -> Result<PathBuf, ProtocolError> {
        let Some(scheduler) = self.scheduler.get() else {
            return Err(ProtocolError::ProcessLookupFailed {
                reason: "cron scheduler is not running".to_owned(),
            });
        };
        let info = scheduler
            .sessions
            .store()
            .cron_run(run)?
            .ok_or(ProtocolError::FsNotFound {
                path: format!("cron run {}", run.0),
            })?;
        let Some(dir) = info.run_dir else {
            return Err(ProtocolError::FsNotFound {
                path: format!("cron run {} has no workspace directory", run.0),
            });
        };
        Ok(PathBuf::from(dir))
    }

    /// Lists regular files under `<run_dir>/artifacts/` (skipping symlinks, sorted by path).
    pub fn list_run_artifacts(&self, run: CronRunId) -> Result<Vec<CronArtifactInfo>, ProtocolError> {
        let artifacts_dir = self.run_dir(run)?.join("artifacts");
        if !artifacts_dir.is_dir() {
            return Ok(Vec::new());
        }
        Ok(list_artifacts(&artifacts_dir))
    }

    /// Reads up to `max_bytes` (capped at `MAX_FS_READ`) of `<run_dir>/output.log` from `offset`.
    /// Returns `(content, total_size)`.
    pub fn read_run_log(
        &self,
        run: CronRunId,
        offset: u64,
        max_bytes: u32,
    ) -> Result<(String, u64), ProtocolError> {
        let log_path = self.run_dir(run)?.join("output.log");
        read_log_slice(&log_path, offset, max_bytes)
    }

    /// Validates `rel_path` strictly inside `<run_dir>/artifacts/` (no `..`, absolute paths,
    /// or symlink escapes) and returns its canonical Linux path. Empty `rel_path` resolves
    /// to `<run_dir>/artifacts/` itself.
    pub fn resolve_artifact_path(
        &self,
        run: CronRunId,
        rel_path: &str,
    ) -> Result<PathBuf, ProtocolError> {
        let artifacts_dir = self.run_dir(run)?.join("artifacts");
        resolve_confined_artifact(&artifacts_dir, rel_path)
    }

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
/// `runs_root` is the parent directory for per-run workspaces (`<runs_root>/<job>/<run>/`).
pub fn start(sessions: &Arc<Sessions>, runs_root: PathBuf) -> Result<Arc<CronRegistry>, StoreError> {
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
    let _ = registry.runs_root.set(runs_root.clone());
    let scheduler = Arc::new(Scheduler {
        sessions: Arc::clone(sessions),
        running: Mutex::new(HashSet::new()),
        registry: Arc::clone(&registry),
        runs_root,
    });
    let _ = registry.scheduler.set(Arc::clone(&scheduler));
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
    runs_root: PathBuf,
}

impl Scheduler {
    fn run(self: Arc<Self>) -> ! {
        loop {
            thread::sleep(TICK);
            let now = unix_now();
            match self.sessions.store().due_cron_jobs(now) {
                Ok(due) => {
                    for job in due {
                        if let Err(e) = self.fire(&job, now, true) {
                            eprintln!("trm-daemon: cron job {:?} could not start: {e}", job.id);
                        }
                    }
                }
                Err(e) => eprintln!("trm-daemon: cannot read the cron jobs: {e}"),
            }
        }
    }

    fn fire(
        self: &Arc<Self>,
        job: &CronJobInfo,
        now: u64,
        reschedule: bool,
    ) -> Result<(CronRunId, Option<SessionId>), StoreError> {
        let store = self.sessions.store();
        if reschedule {
            advance(&self.sessions, job, now)?;
        }
        match job.mode {
            CronMode::Background => {
                if !lock(&self.running).insert(job.id) {
                    let run = store.start_cron_run(
                        job.id,
                        now,
                        CronRunStatus::Skipped,
                        "skipped: the previous run is still going",
                    )?;
                    return Ok((run, None));
                }
                let run = store.start_cron_run(job.id, now, CronRunStatus::Running, "")?;
                let this = Arc::clone(self);
                let job = job.clone();
                thread::spawn(move || {
                    this.run_background(&job, run);
                    lock(&this.running).remove(&job.id);
                });
                Ok((run, None))
            }
            CronMode::PersistentPane => {
                if !self.make_room(job)? {
                    let run = store.start_cron_run(
                        job.id,
                        now,
                        CronRunStatus::Skipped,
                        &format!("skipped: {MAX_JOB_TABS} tabs of this job are still busy"),
                    )?;
                    return Ok((run, None));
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
                store.finish_cron_run(run, unix_now(), status, None, &summary, pane, 0)?;
                Ok((run, pane))
            }
        }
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

    /// A new tab named after the job.
    ///
    /// Direct `claude`/`agy` commands are launched interactively as the pane's own process
    /// (preserving all flags and getting trm's inline `--settings` hooks/statusline).
    /// Print-mode flags (`-p`, `--print`, `--prompt`) are converted to interactive form
    /// (positional prompt for `claude`, `--prompt-interactive` for `agy`).
    /// Shell commands and compound pipelines open a login shell and type the command in.
    fn open_pane(&self, job: &CronJobInfo) -> Result<SessionId, ProtocolError> {
        let project = job.project.ok_or(ProtocolError::GlobalCronCannotUsePane)?;
        let store = self.sessions.store();
        let tab = store.create_tab(project, &job.name)?;
        if let Some(argv) = interactive_agent_argv(&job.command) {
            let (_session, pane) = self.sessions.spawn_detached_pane(NewPane {
                tab: tab.id,
                name: Some(&job.name),
                cols: PANE_COLS,
                rows: PANE_ROWS,
                placement: Placement::Beside,
                command: Some(&argv),
                cwd: None,
            })?;
            Ok(pane.id)
        } else {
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
    }

    fn run_background(&self, job: &CronJobInfo, run: CronRunId) {
        let root = self.job_root(job);
        let workspace = prepare_run_workspace(&self.runs_root, job.id, run);
        let workspace = match workspace {
            Ok(ws) => {
                if let Err(e) = self
                    .sessions
                    .store()
                    .set_cron_run_dir(run, &ws.run_dir.to_string_lossy())
                {
                    eprintln!("trm-daemon: cannot record run_dir for cron run {run:?}: {e}");
                }
                Some(ws)
            }
            Err(e) => {
                eprintln!(
                    "trm-daemon: cannot create workspace for cron run {run:?}: {e}"
                );
                None
            }
        };
        let result = execute(
            &job.command,
            root.as_deref(),
            Some((run, job.project, &self.registry)),
            workspace.as_ref().map(|ws| (job.id, run, ws)),
        );
        let artifact_count = workspace
            .as_ref()
            .map_or(0, |ws| count_artifacts(&ws.artifacts_dir));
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
            artifact_count,
        ) {
            eprintln!("trm-daemon: cannot record the result of cron run {run:?}: {e}");
        }
        if let Ok(expired) = self
            .sessions
            .store()
            .take_expired_cron_run_dirs(job.id, MAX_RUN_DIRS_PER_JOB)
        {
            for dir in expired {
                if let Err(e) = fs::remove_dir_all(&dir)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    eprintln!("trm-daemon: cannot prune old cron workspace {dir}: {e}");
                }
            }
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

struct RunWorkspace {
    run_dir: PathBuf,
    artifacts_dir: PathBuf,
    log_path: PathBuf,
}

fn ensure_private_dir(path: &Path) -> std::io::Result<()> {
    fs::create_dir_all(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn prepare_run_workspace(
    runs_root: &Path,
    job: CronJobId,
    run: CronRunId,
) -> std::io::Result<RunWorkspace> {
    let run_dir = runs_root.join(job.0.to_string()).join(run.0.to_string());
    let artifacts_dir = run_dir.join("artifacts");
    let log_path = run_dir.join("output.log");
    ensure_private_dir(runs_root)?;
    ensure_private_dir(&runs_root.join(job.0.to_string()))?;
    ensure_private_dir(&run_dir)?;
    ensure_private_dir(&artifacts_dir)?;
    let log = File::create(&log_path)?;
    log.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(RunWorkspace {
        run_dir,
        artifacts_dir,
        log_path,
    })
}

/// Counts regular files under `dir` recursively without following symlinks.
fn count_artifacts(dir: &Path) -> u32 {
    fn walk(path: &Path, count: &mut u32) {
        let Ok(entries) = fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            let ty = meta.file_type();
            if ty.is_symlink() {
                continue;
            }
            if ty.is_file() {
                *count = count.saturating_add(1);
            } else if ty.is_dir() {
                walk(&entry.path(), count);
            }
        }
    }
    let mut count = 0u32;
    walk(dir, &mut count);
    count
}

fn list_artifacts(root: &Path) -> Vec<CronArtifactInfo> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<CronArtifactInfo>) {
        if out.len() >= MAX_ARTIFACTS_LISTED {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if out.len() >= MAX_ARTIFACTS_LISTED {
                break;
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let ty = meta.file_type();
            if ty.is_symlink() {
                continue;
            }
            if ty.is_file() {
                if let Ok(rel) = path.strip_prefix(root) {
                    let rel_str = rel
                        .components()
                        .map(|c| c.as_os_str().to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join("/");
                    out.push(CronArtifactInfo {
                        path: rel_str,
                        size: meta.len(),
                    });
                }
            } else if ty.is_dir() {
                walk(root, &path, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

fn read_log_slice(path: &Path, offset: u64, max_bytes: u32) -> Result<(String, u64), ProtocolError> {
    let mut file = File::open(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ProtocolError::FsNotFound {
                path: path.to_string_lossy().into_owned(),
            }
        } else {
            ProtocolError::FsFailed {
                path: path.to_string_lossy().into_owned(),
                reason: e.to_string(),
            }
        }
    })?;
    let total_size = file
        .metadata()
        .map_err(|e| ProtocolError::FsFailed {
            path: path.to_string_lossy().into_owned(),
            reason: e.to_string(),
        })?
        .len();
    let start = offset.min(total_size);
    file.seek(SeekFrom::Start(start))
        .map_err(|e| ProtocolError::FsFailed {
            path: path.to_string_lossy().into_owned(),
            reason: e.to_string(),
        })?;
    let cap = u64::from(max_bytes.min(MAX_FS_READ));
    let mut buf = Vec::new();
    file.take(cap)
        .read_to_end(&mut buf)
        .map_err(|e| ProtocolError::FsFailed {
            path: path.to_string_lossy().into_owned(),
            reason: e.to_string(),
        })?;
    Ok((String::from_utf8_lossy(&buf).into_owned(), total_size))
}

fn resolve_confined_artifact(artifacts_dir: &Path, rel_path: &str) -> Result<PathBuf, ProtocolError> {
    let canonical_root = artifacts_dir
        .canonicalize()
        .map_err(|_| ProtocolError::FsNotFound {
            path: artifacts_dir.to_string_lossy().into_owned(),
        })?;
    if rel_path.is_empty() {
        return Ok(canonical_root);
    }
    let rel = Path::new(rel_path);
    if rel.is_absolute() {
        return Err(ProtocolError::PathOutsideProject {
            path: rel_path.to_owned(),
        });
    }
    for comp in rel.components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ProtocolError::PathOutsideProject {
                    path: rel_path.to_owned(),
                });
            }
        }
    }
    let candidate = canonical_root.join(rel);
    let canonical = candidate
        .canonicalize()
        .map_err(|_| ProtocolError::FsNotFound {
            path: rel_path.to_owned(),
        })?;
    if !canonical.starts_with(&canonical_root) {
        return Err(ProtocolError::PathOutsideProject {
            path: rel_path.to_owned(),
        });
    }
    Ok(canonical)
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
    workspace: Option<(CronJobId, CronRunId, &RunWorkspace)>,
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
    let log_file = if let Some((job_id, run_id, ws)) = workspace {
        shell
            .env(ENV_JOB_ID, job_id.0.to_string())
            .env(ENV_RUN_ID, run_id.0.to_string())
            .env(ENV_RUN_DIR, &ws.run_dir)
            .env(ENV_ARTIFACTS_DIR, &ws.artifacts_dir);
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&ws.log_path)
            .ok()
    } else {
        None
    };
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
        thread::spawn(move || keep_tail(stdout, &tail, log_file))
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

/// Reads `source` to its end, streaming everything to `log` (if present) and keeping only
/// the last [`SUMMARY_BYTES`] bytes in `tail`.
fn keep_tail(mut source: impl Read, tail: &Mutex<Vec<u8>>, mut log: Option<File>) {
    let mut chunk = [0u8; 4096];
    loop {
        match source.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if let Some(file) = log.as_mut()
                    && let Err(e) = file.write_all(&chunk[..n])
                {
                    eprintln!("trm-daemon: writing a cron job's output log failed: {e}");
                    log = None;
                }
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

/// Splits a simple POSIX-quoted command into words. Returns `None` on unbalanced quotes
/// or unquoted shell control operators (`&&`, `||`, `;`, `|`, `<`, `>`, `$`, `` ` ``).
fn split_simple_command(input: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\n' if in_word => {
                words.push(std::mem::take(&mut current));
                in_word = false;
            }
            ' ' | '\t' | '\n' => {}
            ';' | '|' | '&' | '<' | '>' | '$' | '`' => return None,
            '\'' => {
                in_word = true;
                let mut closed = false;
                for ch in chars.by_ref() {
                    if ch == '\'' {
                        closed = true;
                        break;
                    }
                    current.push(ch);
                }
                if !closed {
                    return None;
                }
            }
            '"' => {
                in_word = true;
                let mut closed = false;
                while let Some(ch) = chars.next() {
                    match ch {
                        '"' => {
                            closed = true;
                            break;
                        }
                        '\\' => {
                            if let Some(escaped) = chars.next() {
                                current.push(escaped);
                            }
                        }
                        other => current.push(other),
                    }
                }
                if !closed {
                    return None;
                }
            }
            '\\' => {
                in_word = true;
                if let Some(escaped) = chars.next() {
                    current.push(escaped);
                }
            }
            other => {
                in_word = true;
                current.push(other);
            }
        }
    }
    if in_word {
        words.push(current);
    }
    Some(words)
}

/// If `command` directly invokes `claude` or `agy`, returns argv suited for an interactive
/// persistent pane (preserving all flags and converting print-mode `-p`/`--print`/`--prompt`
/// into positional prompt for `claude` or `--prompt-interactive` for `agy`).
fn interactive_agent_argv(command: &str) -> Option<Vec<String>> {
    let words = split_simple_command(command.trim())?;
    let program = words.first()?.rsplit('/').next().unwrap_or(&words[0]);
    let is_claude = program == "claude";
    let is_agy = program == "agy";
    if !is_claude && !is_agy {
        return None;
    }

    let mut out = vec![words[0].clone()];
    let mut prompt = None;
    let mut i = 1;
    while i < words.len() {
        let token = &words[i];
        if matches!(token.as_str(), "-p" | "--print" | "--prompt") && i + 1 < words.len() {
            if is_claude {
                prompt = Some(words[i + 1].clone());
            } else {
                out.push("--prompt-interactive".to_owned());
                out.push(words[i + 1].clone());
            }
            i += 2;
        } else {
            out.push(token.clone());
            i += 1;
        }
    }
    if let Some(p) = prompt {
        out.push(p);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interactive_agent_argv_preserves_flags_and_switches_print_to_interactive() {
        assert_eq!(
            interactive_agent_argv(
                "claude --model sonnet --effort high --permission-mode acceptEdits -p 'review PRs'"
            ),
            Some(vec![
                "claude".to_owned(),
                "--model".to_owned(),
                "sonnet".to_owned(),
                "--effort".to_owned(),
                "high".to_owned(),
                "--permission-mode".to_owned(),
                "acceptEdits".to_owned(),
                "review PRs".to_owned(),
            ])
        );
        assert_eq!(
            interactive_agent_argv(
                "agy --model gemini-4-neon-high --dangerously-skip-permissions -p 'check logs'"
            ),
            Some(vec![
                "agy".to_owned(),
                "--model".to_owned(),
                "gemini-4-neon-high".to_owned(),
                "--dangerously-skip-permissions".to_owned(),
                "--prompt-interactive".to_owned(),
                "check logs".to_owned(),
            ])
        );
        assert_eq!(interactive_agent_argv("echo hi"), None);
        assert_eq!(interactive_agent_argv("sudo agy -p hi"), None);
        assert_eq!(interactive_agent_argv("claude -p hi && echo done"), None);
    }

    #[test]
    fn a_background_run_captures_both_streams_and_the_exit_code() -> std::io::Result<()> {
        let done = execute("echo out; echo err >&2; exit 3", None, None, None)?;
        assert_eq!(done.status, CronRunStatus::Failed);
        assert_eq!(done.exit_code, Some(3));
        assert!(done.summary.contains("out") && done.summary.contains("err"));
        let ok = execute("true", None, None, None)?;
        assert_eq!(
            (ok.status, ok.exit_code),
            (CronRunStatus::Succeeded, Some(0))
        );
        Ok(())
    }

    #[test]
    fn only_the_tail_of_long_output_is_kept() -> std::io::Result<()> {
        let done = execute("seq 1 5000", None, None, None)?;
        assert!(done.summary.len() <= SUMMARY_BYTES);
        assert!(done.summary.trim_end().ends_with("5000"));
        Ok(())
    }

    #[test]
    fn workspace_streams_full_log_exports_env_and_counts_only_real_artifacts()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let ws = prepare_run_workspace(tmp.path(), CronJobId(7), CronRunId(11))?;
        let done = execute(
            "seq 1 2000; echo '<h1>ok</h1>' > \"$TRM_CRON_ARTIFACTS_DIR/report.html\"; mkdir -p \"$TRM_CRON_ARTIFACTS_DIR/sub\"; echo data > \"$TRM_CRON_ARTIFACTS_DIR/sub/data.json\"; ln -s /etc/hosts \"$TRM_CRON_ARTIFACTS_DIR/escape\"",
            None,
            None,
            Some((CronJobId(7), CronRunId(11), &ws)),
        )?;
        assert_eq!(done.status, CronRunStatus::Succeeded);
        let full_log = fs::read_to_string(&ws.log_path)?;
        assert!(full_log.starts_with("1\n"));
        assert!(full_log.trim_end().ends_with("2000"));
        assert!(done.summary.len() <= SUMMARY_BYTES);
        // report.html + sub/data.json; the symlink must not be counted.
        assert_eq!(count_artifacts(&ws.artifacts_dir), 2);
        let listed = list_artifacts(&ws.artifacts_dir);
        assert_eq!(
            listed.iter().map(|a| a.path.as_str()).collect::<Vec<_>>(),
            vec!["report.html", "sub/data.json"]
        );
        // Log slice reading works with offsets and returns total size.
        let (head, total) = read_log_slice(&ws.log_path, 0, 4)?;
        assert_eq!(head, "1\n2\n");
        assert!(total > 4000);
        // Confinement blocks traversal and symlink escapes.
        assert!(matches!(
            resolve_confined_artifact(&ws.artifacts_dir, "../output.log"),
            Err(ProtocolError::PathOutsideProject { .. })
        ));
        assert!(matches!(
            resolve_confined_artifact(&ws.artifacts_dir, "escape"),
            Err(ProtocolError::PathOutsideProject { .. })
        ));
        assert!(resolve_confined_artifact(&ws.artifacts_dir, "report.html").is_ok());
        assert!(resolve_confined_artifact(&ws.artifacts_dir, "").is_ok());
        Ok(())
    }
}
