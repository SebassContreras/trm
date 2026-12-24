//! `trm cron`: scheduled jobs and their runs.

use std::{
    thread,
    time::{Duration, Instant},
};

use clap::{Args, Subcommand, ValueEnum};
use serde_json::json;
use trm_proto::{
    ClientMessage, CronCommand, CronJobId, CronJobInfo, CronMode, CronRunId, CronRunInfo,
    CronRunStatus, MAX_CRON_RUNS, MAX_FS_READ, ServerMessage,
};

use super::{
    launch::{AgentOptions, Program},
    text_or_stdin,
};
use crate::{Conn, CtlError, answer, confirm::Confirm, output, select::InProject};

#[derive(Subcommand)]
pub enum Cron {
    /// List the scheduled jobs.
    Ls {
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Schedule a job and print its id.
    Add(Add),
    /// Change what is given of a job and keep the rest.
    Edit(Edit),
    /// Let a job run at its times again.
    Enable {
        /// Job to enable.
        job: String,
    },
    /// Keep a job without running it.
    Disable {
        /// Job to disable.
        job: String,
    },
    /// Run a job now and print the id of the run.
    Run {
        /// Job to run.
        job: String,
    },
    /// Delete a job with its runs.
    Rm {
        /// Job to delete.
        job: String,
        #[command(flatten)]
        confirm: Confirm,
    },
    /// List the latest runs, of one job or of all, and where the files they left are.
    Runs {
        /// Only the runs of this job.
        job: Option<String>,
        /// At most this many runs (200 is the limit).
        #[arg(long, value_name = "N", default_value_t = 20)]
        limit: u32,
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Print the output of a background run.
    Log {
        /// Id of the run.
        run: u64,
    },
    /// Kill a background run.
    Kill {
        /// Id of the run.
        run: u64,
        #[command(flatten)]
        confirm: Confirm,
    },
    /// Print the time zone of the schedules, or change it to NAME (such as Europe/Madrid).
    Timezone {
        /// The new time zone.
        name: Option<String>,
    },
}

/// How long a killed run may take to end.
const KILL_LIMIT: Duration = Duration::from_secs(10);

const SCHEDULE_HELP: &str = "`every 30m`, `daily 09:30` or `weekly mon,thu 09:30`";

#[derive(Clone, Copy, ValueEnum)]
enum Place {
    Background,
    Pane,
}

impl Place {
    fn mode(self) -> CronMode {
        match self {
            Self::Background => CronMode::Background,
            Self::Pane => CronMode::PersistentPane,
        }
    }
}

#[derive(Args)]
pub struct Add {
    /// Name of the job.
    name: String,
    /// What the job runs.
    program: Program,
    /// Prompt of the agent, or command of the shell. `-` reads stdin.
    text: String,
    #[arg(long, value_name = "WHEN", help = SCHEDULE_HELP)]
    schedule: String,
    #[command(flatten)]
    inside: InProject,
    /// Run it in your home folder, for no project. Only in the background.
    #[arg(long, conflicts_with = "project")]
    global: bool,
    /// Where it runs.
    #[arg(long = "in", value_name = "WHERE", default_value = "background")]
    place: Place,
    #[command(flatten)]
    options: AgentOptions,
}

#[derive(Args)]
pub struct Edit {
    /// Job to change.
    job: String,
    /// Its new name.
    #[arg(long)]
    name: Option<String>,
    #[arg(long, value_name = "WHEN", help = SCHEDULE_HELP)]
    schedule: Option<String>,
    /// Prompt of the agent, or command of the shell. `-` reads stdin.
    #[arg(long)]
    text: Option<String>,
    /// Where it runs.
    #[arg(long = "in", value_name = "WHERE")]
    place: Option<Place>,
    #[command(flatten)]
    options: AgentOptions,
}

pub fn run(conn: &mut Conn, command: Cron) -> Result<(), CtlError> {
    match command {
        Cron::Ls { json } => ls(conn, json),
        Cron::Add(args) => add(conn, args),
        Cron::Edit(args) => edit(conn, args),
        Cron::Enable { job } => set_enabled(conn, &job, true),
        Cron::Disable { job } => set_enabled(conn, &job, false),
        Cron::Run { job } => {
            let job = find(conn, &job)?.id;
            let run = conn.request(
                &ClientMessage::RunCronJob { job },
                answer!(ServerMessage::CronJobTriggered { run, .. } => run),
            )?;
            output::text(&format!("{}\n", run.0))
        }
        Cron::Rm { job, confirm } => {
            let job = find(conn, &job)?;
            confirm.ask(&format!(
                "This deletes the scheduled job {} ({}) with its runs and their files.",
                job.id.0, job.name
            ))?;
            conn.request(
                &ClientMessage::DeleteCronJob { job: job.id },
                answer!(ServerMessage::CronJobDeleted { .. } => ()),
            )
        }
        Cron::Runs { job, limit, json } => runs(conn, job.as_deref(), limit, json),
        Cron::Log { run } => log(conn, CronRunId(run)),
        Cron::Kill { run, confirm } => {
            let run = CronRunId(run);
            if !is_running(conn, run)? {
                return Err(CtlError::Usage(format!("run {} already ended", run.0)));
            }
            confirm.ask(&format!(
                "This kills run {} and everything it started.",
                run.0
            ))?;
            kill(conn, run)
        }
        Cron::Timezone { name } => {
            let request = match name {
                Some(name) => ClientMessage::SetTimezone { name },
                None => ClientMessage::GetTimezone,
            };
            let name = conn.request(&request, answer!(ServerMessage::Timezone { name } => name))?;
            output::text(&format!("{name}\n"))
        }
    }
}

pub fn jobs(conn: &mut Conn) -> Result<Vec<CronJobInfo>, CtlError> {
    conn.request(
        &ClientMessage::ListCronJobs,
        answer!(ServerMessage::CronJobs { jobs } => jobs),
    )
}

fn find(conn: &mut Conn, selector: &str) -> Result<CronJobInfo, CtlError> {
    let workspace = conn.workspace()?;
    workspace.job(&jobs(conn)?, selector).cloned()
}

fn mode_name(mode: CronMode) -> &'static str {
    match mode {
        CronMode::Background => "background",
        CronMode::PersistentPane => "pane",
    }
}

fn program_name(command: &CronCommand) -> &'static str {
    match command {
        CronCommand::Shell { .. } => "shell",
        CronCommand::Agent(spec) => spec.agent.name(),
    }
}

fn ls(conn: &mut Conn, json: bool) -> Result<(), CtlError> {
    let workspace = conn.workspace()?;
    let project = |job: &CronJobInfo| job.project.map(|id| workspace.project_name(id));
    let jobs = jobs(conn)?;
    if json {
        return output::json(
            &jobs
                .iter()
                .map(|job| {
                    json!({
                        "id": job.id.0,
                        "name": job.name,
                        "project": project(job),
                        "schedule": job.schedule,
                        "enabled": job.enabled,
                        "next_run": job.next_run,
                        "runs_in": mode_name(job.mode),
                        "program": program_name(&job.command),
                        "command": job.command.to_shell_line(job.mode),
                    })
                })
                .collect(),
        );
    }
    let zone = conn.timezone()?;
    output::table(
        [
            "ID", "PROJECT", "NAME", "PROGRAM", "RUNS IN", "SCHEDULE", "NEXT RUN",
        ],
        &jobs
            .iter()
            .map(|job| {
                [
                    job.id.0.to_string(),
                    project(job).unwrap_or("(global)").to_owned(),
                    job.name.clone(),
                    program_name(&job.command).to_owned(),
                    mode_name(job.mode).to_owned(),
                    job.schedule.clone(),
                    job.next_run.map_or_else(
                        || "disabled".to_owned(),
                        |at| output::time(at.cast_signed(), &zone),
                    ),
                ]
            })
            .collect::<Vec<_>>(),
    )
}

fn add(conn: &mut Conn, args: Add) -> Result<(), CtlError> {
    let mode = args.place.mode();
    let mut command = args.program.command(&text_or_stdin(args.text)?);
    args.options.apply(&mut command, mode)?;
    let project = if args.global {
        None
    } else {
        Some(conn.workspace()?.project(&args.inside.project)?.id)
    };
    let job = conn.request(
        &ClientMessage::CreateCronJob {
            project,
            name: args.name,
            schedule: args.schedule,
            command,
            mode,
        },
        answer!(ServerMessage::CronJobCreated { job } => job.id),
    )?;
    output::text(&format!("{}\n", job.0))
}

fn edit(conn: &mut Conn, args: Edit) -> Result<(), CtlError> {
    let job = find(conn, &args.job)?;
    let mode = args.place.map_or(job.mode, Place::mode);
    let mut command = job.command;
    if let Some(text) = args.text {
        let text = text_or_stdin(text)?;
        match &mut command {
            CronCommand::Shell { command, .. } => *command = text,
            CronCommand::Agent(spec) => spec.prompt = text,
        }
    }
    args.options.apply(&mut command, mode)?;
    conn.request(
        &ClientMessage::UpdateCronJob {
            job: job.id,
            name: args.name.unwrap_or(job.name),
            schedule: args.schedule.unwrap_or(job.schedule),
            command,
            mode,
        },
        answer!(ServerMessage::CronJobUpdated { .. } => ()),
    )
}

fn set_enabled(conn: &mut Conn, selector: &str, enabled: bool) -> Result<(), CtlError> {
    let job = find(conn, selector)?.id;
    conn.request(
        &ClientMessage::SetCronEnabled { job, enabled },
        answer!(ServerMessage::CronJobUpdated { .. } => ()),
    )
}

fn status_name(status: CronRunStatus) -> &'static str {
    match status {
        CronRunStatus::Running => "running",
        CronRunStatus::Succeeded => "succeeded",
        CronRunStatus::Failed => "failed",
        CronRunStatus::Skipped => "skipped",
    }
}

fn runs(conn: &mut Conn, selector: Option<&str>, limit: u32, json: bool) -> Result<(), CtlError> {
    let workspace = conn.workspace()?;
    let jobs = jobs(conn)?;
    let job = selector
        .map(|selector| workspace.job(&jobs, selector))
        .transpose()?
        .map(|job| job.id);
    let runs = list_runs(conn, job, limit)?;
    let name = |id: CronJobId| {
        jobs.iter()
            .find(|job| job.id == id)
            .map_or("", |job| job.name.as_str())
    };
    if json {
        return output::json(
            &runs
                .iter()
                .map(|run: &CronRunInfo| {
                    json!({
                        "id": run.id.0,
                        "job": run.job.0,
                        "job_name": name(run.job),
                        "status": status_name(run.status),
                        "started": run.started,
                        "finished": run.finished,
                        "exit_code": run.exit_code,
                        "summary": run.summary,
                        "pane": run.pane.map(|id| id.0),
                        "run_dir": run.run_dir,
                        "artifacts": run.artifact_count,
                    })
                })
                .collect(),
        );
    }
    let zone = conn.timezone()?;
    output::table(
        [
            "RUN", "JOB", "STATUS", "STARTED", "SECONDS", "EXIT", "FILES IN",
        ],
        &runs
            .iter()
            .map(|run| {
                let or_dash = |value: Option<String>| value.unwrap_or_else(|| "-".to_owned());
                [
                    run.id.0.to_string(),
                    name(run.job).to_owned(),
                    status_name(run.status).to_owned(),
                    output::time(run.started.cast_signed(), &zone),
                    or_dash(
                        run.finished
                            .map(|end| end.saturating_sub(run.started).to_string()),
                    ),
                    or_dash(run.exit_code.map(|code| code.to_string())),
                    run.run_dir
                        .as_ref()
                        .filter(|_| run.artifact_count > 0)
                        .map_or_else(String::new, |dir| format!("{dir}/artifacts")),
                ]
            })
            .collect::<Vec<_>>(),
    )
}

fn list_runs(
    conn: &mut Conn,
    job: Option<CronJobId>,
    limit: u32,
) -> Result<Vec<CronRunInfo>, CtlError> {
    conn.request(
        &ClientMessage::ListCronRuns { job, limit },
        answer!(ServerMessage::CronRuns { runs } => runs),
    )
}

fn is_running(conn: &mut Conn, run: CronRunId) -> Result<bool, CtlError> {
    list_runs(conn, None, MAX_CRON_RUNS)?
        .iter()
        .find(|known| known.id == run)
        .map(|known| known.status == CronRunStatus::Running)
        .ok_or_else(|| CtlError::NotFound {
            kind: "run",
            selector: run.0.to_string(),
        })
}

/// The daemon answers the same if it knew of no process to kill, as in the first moments of a
/// run, so this insists until the run has ended.
fn kill(conn: &mut Conn, run: CronRunId) -> Result<(), CtlError> {
    let deadline = Instant::now() + KILL_LIMIT;
    loop {
        conn.request(
            &ClientMessage::KillCronRun { run },
            answer!(ServerMessage::CronRunKilled { .. } => ()),
        )?;
        if !is_running(conn, run)? {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(CtlError::Timeout);
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn log(conn: &mut Conn, run: CronRunId) -> Result<(), CtlError> {
    let mut offset = 0;
    loop {
        // The daemon replaces a character cut by the end of a slice; slices are 256 KiB.
        let (content, total) = conn.request(
            &ClientMessage::ReadCronRunLog {
                run,
                offset,
                max_bytes: MAX_FS_READ,
            },
            answer!(ServerMessage::CronRunLog { content, total_size, .. } => (content, total_size)),
        )?;
        output::text(&content)?;
        offset += u64::from(MAX_FS_READ);
        if offset >= total {
            return Ok(());
        }
    }
}
