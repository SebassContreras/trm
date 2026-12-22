//! Persistence of scheduled jobs and their run history.

use rusqlite::{OptionalExtension, params, types::FromSqlError};
use trm_proto::{
    CronCommand, CronJobId, CronJobInfo, CronMode, CronRunId, CronRunInfo, CronRunStatus,
    ProjectId, SessionId, TabId,
};

use crate::{
    error::StoreError,
    storage::{Store, row_id, sql, uid},
};

const JOB_COLUMNS: &str = "id, project_id, name, schedule, command, mode, enabled, next_run";
const RUN_COLUMNS: &str =
    "id, job_id, started, finished, status, exit_code, summary, pane_id, run_dir, artifact_count";

fn mode_code(mode: CronMode) -> i64 {
    match mode {
        CronMode::Background => 0,
        CronMode::PersistentPane => 1,
    }
}

fn mode_of(code: i64) -> CronMode {
    if code == 1 {
        CronMode::PersistentPane
    } else {
        CronMode::Background
    }
}

fn status_code(status: CronRunStatus) -> i64 {
    match status {
        CronRunStatus::Running => 0,
        CronRunStatus::Succeeded => 1,
        CronRunStatus::Failed => 2,
        CronRunStatus::Skipped => 3,
    }
}

fn status_of(code: i64) -> CronRunStatus {
    match code {
        0 => CronRunStatus::Running,
        1 => CronRunStatus::Succeeded,
        3 => CronRunStatus::Skipped,
        _ => CronRunStatus::Failed,
    }
}

fn job_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CronJobInfo> {
    let raw_command: Vec<u8> = row.get(4)?;
    let command: CronCommand = postcard::from_bytes(&raw_command)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Blob, Box::new(FromSqlError::Other(Box::new(e)))))?;
    Ok(CronJobInfo {
        id: CronJobId(uid(row, 0)?),
        project: row.get::<_, Option<i64>>(1)?.map(|id| ProjectId(row_id(id))),
        name: row.get(2)?,
        schedule: row.get(3)?,
        command,
        mode: mode_of(row.get(5)?),
        enabled: row.get::<_, i64>(6)? != 0,
        next_run: row.get::<_, Option<i64>>(7)?.map(row_id),
    })
}

fn run_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CronRunInfo> {
    Ok(CronRunInfo {
        id: CronRunId(uid(row, 0)?),
        job: CronJobId(uid(row, 1)?),
        started: uid(row, 2)?,
        finished: row.get::<_, Option<i64>>(3)?.map(row_id),
        status: status_of(row.get(4)?),
        exit_code: row.get(5)?,
        summary: row.get(6)?,
        pane: row
            .get::<_, Option<i64>>(7)?
            .map(|id| SessionId(row_id(id))),
        run_dir: row.get(8)?,
        artifact_count: u32::try_from(row.get::<_, i64>(9)?.max(0)).unwrap_or(u32::MAX),
    })
}

/// A job to store.
pub struct NewJob<'a> {
    pub project: Option<ProjectId>,
    pub name: &'a str,
    pub schedule: &'a str,
    pub command: &'a CronCommand,
    pub mode: CronMode,
    pub next_run: u64,
}

/// Final outcome recorded for a finished cron run.
pub struct FinishRun<'a> {
    pub run: CronRunId,
    pub finished: u64,
    pub status: CronRunStatus,
    pub exit_code: Option<i32>,
    pub summary: &'a str,
    pub pane: Option<SessionId>,
    pub artifact_count: u32,
}

impl Store {
    pub fn create_cron_job(&self, job: &NewJob<'_>) -> Result<CronJobInfo, StoreError> {
        if job.project.is_none() && job.mode == CronMode::PersistentPane {
            return Err(StoreError::GlobalCronCannotUsePane);
        }
        if let Some(project) = job.project
            && !self.projects()?.iter().any(|p| p.id == project)
        {
            return Err(StoreError::UnknownProject(project));
        }
        let encoded_command = postcard::to_allocvec(job.command)?;
        let conn = self.conn();
        conn.execute(
            "INSERT INTO cron_jobs (project_id, name, schedule, command, mode, enabled, next_run)
             VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6)",
            params![
                job.project.map(|p| sql(p.0)),
                job.name,
                job.schedule,
                encoded_command,
                mode_code(job.mode),
                sql(job.next_run)
            ],
        )?;
        Ok(CronJobInfo {
            id: CronJobId(row_id(conn.last_insert_rowid())),
            project: job.project,
            name: job.name.to_owned(),
            schedule: job.schedule.to_owned(),
            command: job.command.clone(),
            mode: job.mode,
            enabled: true,
            next_run: Some(job.next_run),
        })
    }

    pub fn update_cron_job(
        &self,
        id: CronJobId,
        name: &str,
        schedule: &str,
        command: &CronCommand,
        mode: CronMode,
        next_run: u64,
    ) -> Result<CronJobInfo, StoreError> {
        let existing = self.cron_job(id)?.ok_or(StoreError::UnknownCronJob(id))?;
        if existing.project.is_none() && mode == CronMode::PersistentPane {
            return Err(StoreError::GlobalCronCannotUsePane);
        }
        let encoded_command = postcard::to_allocvec(command)?;
        let next_run_sql = existing.enabled.then_some(sql(next_run));
        self.conn().execute(
            "UPDATE cron_jobs
             SET name = ?1, schedule = ?2, command = ?3, mode = ?4, next_run = ?5
             WHERE id = ?6",
            params![
                name,
                schedule,
                encoded_command,
                mode_code(mode),
                next_run_sql,
                sql(id.0)
            ],
        )?;
        self.cron_job(id)?.ok_or(StoreError::UnknownCronJob(id))
    }

    pub fn cron_jobs(&self) -> Result<Vec<CronJobInfo>, StoreError> {
        let conn = self.conn();
        let mut statement =
            conn.prepare(&format!("SELECT {JOB_COLUMNS} FROM cron_jobs ORDER BY id"))?;
        let rows = statement.query_map([], job_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn cron_job(&self, id: CronJobId) -> Result<Option<CronJobInfo>, StoreError> {
        Ok(self
            .conn()
            .query_row(
                &format!("SELECT {JOB_COLUMNS} FROM cron_jobs WHERE id = ?1"),
                [sql(id.0)],
                job_row,
            )
            .optional()?)
    }

    pub fn cron_run(&self, id: CronRunId) -> Result<Option<CronRunInfo>, StoreError> {
        Ok(self
            .conn()
            .query_row(
                &format!("SELECT {RUN_COLUMNS} FROM cron_runs WHERE id = ?1"),
                [sql(id.0)],
                run_row,
            )
            .optional()?)
    }

    /// Enables a job with its next run, or disables it (`next_run` of `None`).
    pub fn set_cron_enabled(
        &self,
        id: CronJobId,
        next_run: Option<u64>,
    ) -> Result<CronJobInfo, StoreError> {
        let changed = self.conn().execute(
            "UPDATE cron_jobs SET enabled = ?1, next_run = ?2 WHERE id = ?3",
            params![i64::from(next_run.is_some()), next_run.map(sql), sql(id.0)],
        )?;
        if changed == 0 {
            return Err(StoreError::UnknownCronJob(id));
        }
        self.cron_job(id)?.ok_or(StoreError::UnknownCronJob(id))
    }

    pub fn delete_cron_job(&self, id: CronJobId) -> Result<(), StoreError> {
        let changed = self
            .conn()
            .execute("DELETE FROM cron_jobs WHERE id = ?1", [sql(id.0)])?;
        if changed == 0 {
            return Err(StoreError::UnknownCronJob(id));
        }
        Ok(())
    }

    /// Moves a job's next run without touching whether it is enabled.
    pub fn set_next_run(&self, id: CronJobId, next_run: u64) -> Result<(), StoreError> {
        self.conn().execute(
            "UPDATE cron_jobs SET next_run = ?1 WHERE id = ?2 AND enabled = 1",
            params![sql(next_run), sql(id.0)],
        )?;
        Ok(())
    }

    /// Enabled jobs whose next run is at or before `now`.
    pub fn due_cron_jobs(&self, now: u64) -> Result<Vec<CronJobInfo>, StoreError> {
        let conn = self.conn();
        let mut statement = conn.prepare(&format!(
            "SELECT {JOB_COLUMNS} FROM cron_jobs
             WHERE enabled = 1 AND next_run IS NOT NULL AND next_run <= ?1
               AND (project_id IS NULL OR EXISTS (SELECT 1 FROM projects WHERE projects.id = cron_jobs.project_id AND projects.closed = 0))
             ORDER BY next_run, id"
        ))?;
        let rows = statement.query_map([sql(now)], job_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Records a run. A `Skipped` run is finished at once.
    pub fn start_cron_run(
        &self,
        job: CronJobId,
        started: u64,
        status: CronRunStatus,
        summary: &str,
    ) -> Result<CronRunId, StoreError> {
        let finished = (status != CronRunStatus::Running).then_some(started);
        let conn = self.conn();
        conn.execute(
            "INSERT INTO cron_runs (job_id, started, finished, status, summary)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                sql(job.0),
                sql(started),
                finished.map(sql),
                status_code(status),
                summary
            ],
        )?;
        Ok(CronRunId(row_id(conn.last_insert_rowid())))
    }

    pub fn finish_cron_run(&self, outcome: FinishRun<'_>) -> Result<(), StoreError> {
        self.conn().execute(
            "UPDATE cron_runs
             SET finished = ?1, status = ?2, exit_code = ?3, summary = ?4, pane_id = ?5, artifact_count = ?6
             WHERE id = ?7",
            params![
                sql(outcome.finished),
                status_code(outcome.status),
                outcome.exit_code,
                outcome.summary,
                outcome.pane.map(|p| sql(p.0)),
                i64::from(outcome.artifact_count),
                sql(outcome.run.0)
            ],
        )?;
        Ok(())
    }

    /// Stores the run workspace directory created for a background execution.
    pub fn set_cron_run_dir(&self, run: CronRunId, run_dir: &str) -> Result<(), StoreError> {
        self.conn().execute(
            "UPDATE cron_runs SET run_dir = ?1 WHERE id = ?2",
            params![run_dir, sql(run.0)],
        )?;
        Ok(())
    }

    /// Clears `run_dir` on runs older than the newest `keep` runs that still have a workspace
    /// directory for `job`, returning those directory paths so the caller can remove them.
    pub fn take_expired_cron_run_dirs(
        &self,
        job: CronJobId,
        keep: usize,
    ) -> Result<Vec<String>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, run_dir FROM cron_runs
             WHERE job_id = ?1 AND run_dir IS NOT NULL
             ORDER BY id DESC",
        )?;
        let rows: Vec<(i64, String)> = stmt
            .query_map([sql(job.0)], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        drop(stmt);
        let mut expired = Vec::new();
        for (id, dir) in rows.into_iter().skip(keep) {
            conn.execute("UPDATE cron_runs SET run_dir = NULL WHERE id = ?1", [id])?;
            expired.push(dir);
        }
        Ok(expired)
    }

    /// The tabs a `persistent_pane` job opened that still hold only its own pane, oldest
    /// first. A tab the user added panes to is theirs and not listed.
    pub fn cron_job_tabs(&self, job: CronJobId) -> Result<Vec<(TabId, SessionId)>, StoreError> {
        let conn = self.conn();
        let mut statement = conn.prepare(
            "SELECT DISTINCT panes.tab_id, panes.id
             FROM cron_runs JOIN panes ON panes.id = cron_runs.pane_id
             WHERE cron_runs.job_id = ?1
               AND (SELECT COUNT(*) FROM panes AS p WHERE p.tab_id = panes.tab_id) = 1
             ORDER BY panes.id",
        )?;
        let rows = statement.query_map([sql(job.0)], |row| {
            Ok((TabId(uid(row, 0)?), SessionId(uid(row, 1)?)))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The latest runs, newest first.
    pub fn cron_runs(
        &self,
        job: Option<CronJobId>,
        limit: u32,
    ) -> Result<Vec<CronRunInfo>, StoreError> {
        let conn = self.conn();
        let mut statement = conn.prepare(&format!(
            "SELECT {RUN_COLUMNS} FROM cron_runs
             WHERE (?1 IS NULL OR job_id = ?1) ORDER BY id DESC LIMIT ?2"
        ))?;
        let rows =
            statement.query_map(params![job.map(|j| sql(j.0)), i64::from(limit)], run_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Marks runs that were still going when the daemon stopped as failed, and returns how
    /// many there were.
    pub fn fail_interrupted_cron_runs(&self, now: u64) -> Result<usize, StoreError> {
        Ok(self.conn().execute(
            "UPDATE cron_runs
             SET status = ?1, finished = ?2, summary = 'interrupted: the daemon stopped'
             WHERE status = ?3",
            params![
                status_code(CronRunStatus::Failed),
                sql(now),
                status_code(CronRunStatus::Running)
            ],
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn job(store: &Store, next_run: u64) -> Result<CronJobInfo, StoreError> {
        let project = store.create_project("p", "/tmp")?;
        let command = CronCommand::shell("true");
        store.create_cron_job(&NewJob {
            project: Some(project.id),
            name: "nightly",
            schedule: "every 1h",
            command: &command,
            mode: CronMode::Background,
            next_run,
        })
    }

    #[test]
    fn jobs_are_due_only_while_enabled_and_past_their_time() -> TestResult {
        let store = Store::in_memory()?;
        let job = job(&store, 100)?;
        assert!(store.due_cron_jobs(99)?.is_empty());
        assert_eq!(store.due_cron_jobs(100)?.len(), 1);
        store.set_next_run(job.id, 500)?;
        assert!(store.due_cron_jobs(100)?.is_empty());
        let disabled = store.set_cron_enabled(job.id, None)?;
        assert_eq!((disabled.enabled, disabled.next_run), (false, None));
        assert!(store.due_cron_jobs(10_000)?.is_empty());
        let enabled = store.set_cron_enabled(job.id, Some(20_000))?;
        assert_eq!((enabled.enabled, enabled.next_run), (true, Some(20_000)));
        Ok(())
    }

    #[test]
    fn runs_keep_history_newest_first_and_die_with_their_job() -> TestResult {
        let store = Store::in_memory()?;
        let job = job(&store, 0)?;
        let first = store.start_cron_run(job.id, 10, CronRunStatus::Running, "")?;
        store.finish_cron_run(FinishRun {
            run: first,
            finished: 12,
            status: CronRunStatus::Succeeded,
            exit_code: Some(0),
            summary: "ok",
            pane: None,
            artifact_count: 0,
        })?;
        store.start_cron_run(job.id, 20, CronRunStatus::Skipped, "missed")?;
        let runs = store.cron_runs(Some(job.id), 10)?;
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].status, CronRunStatus::Skipped);
        assert_eq!(runs[0].finished, Some(20));
        assert_eq!(runs[1].exit_code, Some(0));
        assert_eq!(store.cron_runs(None, 1)?.len(), 1);
        store.delete_cron_job(job.id)?;
        assert!(store.cron_runs(None, 10)?.is_empty());
        assert!(matches!(
            store.delete_cron_job(job.id),
            Err(StoreError::UnknownCronJob(_))
        ));
        Ok(())
    }

    #[test]
    fn interrupted_runs_are_failed_on_startup() -> TestResult {
        let store = Store::in_memory()?;
        let job = job(&store, 0)?;
        store.start_cron_run(job.id, 10, CronRunStatus::Running, "")?;
        assert_eq!(store.fail_interrupted_cron_runs(50)?, 1);
        let runs = store.cron_runs(None, 10)?;
        assert_eq!(runs[0].status, CronRunStatus::Failed);
        assert_eq!(store.fail_interrupted_cron_runs(60)?, 0);
        Ok(())
    }
}
