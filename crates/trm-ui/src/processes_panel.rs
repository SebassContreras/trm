//! Pure state, filtering, sorting and formatting for the process control panel.
//!
//! Kept independent of any dock or window layout so wrapping it in a `DockArea` `Panel` later
//! requires only a thin adapter.

use std::collections::{HashMap, HashSet};

use trm_proto::{
    AgentKind, AgentStatus, CronJobId, CronJobInfo, CronRunId, CronRunInfo, CronRunStatus,
    ProcessInfo, ProcessState, ProjectInfo, SessionId,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Target {
    Session(SessionId),
    CronRun(CronRunId),
    CronJob(CronJobId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowKind {
    Session {
        info: ProcessInfo,
    },
    CronRun {
        run: CronRunInfo,
        job_name: String,
    },
    CronJob {
        job: CronJobInfo,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessRow {
    pub target: Target,
    pub project: String,
    /// Unix seconds used for age sorting (`0` when not started yet, e.g. an idle cron job).
    pub started: u64,
    pub kind: RowKind,
}

impl ProcessRow {
    pub fn is_stuck(&self) -> bool {
        matches!(
            &self.kind,
            RowKind::Session { info } if info.state == ProcessState::Closing
        )
    }

    pub fn action_label(&self) -> &'static str {
        match &self.kind {
            RowKind::Session { info } if info.state == ProcessState::Closing => "Force kill",
            RowKind::Session { .. } | RowKind::CronRun { .. } => "Kill",
            RowKind::CronJob { .. } => "Delete",
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct ProcessesState {
    /// `None` shows all projects; `Some(name)` filters to that project name.
    pub project_filter: Option<String>,
    /// `false` = newest first; `true` = oldest first.
    pub oldest_first: bool,
    pub selected: HashSet<Target>,
    pub confirming_bulk: bool,
}

impl ProcessesState {
    pub fn toggle_select(&mut self, target: Target) {
        if !self.selected.remove(&target) {
            self.selected.insert(target);
        }
        self.confirming_bulk = false;
    }

    pub fn toggle_sort(&mut self) {
        self.oldest_first = !self.oldest_first;
    }

    pub fn cycle_project_filter(&mut self, projects: &[String]) {
        self.project_filter = match &self.project_filter {
            None => projects.first().cloned(),
            Some(current) => {
                let pos = projects.iter().position(|p| p == current);
                pos.and_then(|i| projects.get(i + 1)).cloned()
            }
        };
        self.confirming_bulk = false;
    }
}

/// Collects every live session, running cron run, and configured cron job, filtered and sorted.
pub fn build_rows(
    processes: &[ProcessInfo],
    cron_jobs: &[CronJobInfo],
    cron_runs: &[CronRunInfo],
    projects: &[ProjectInfo],
    project_filter: Option<&str>,
    oldest_first: bool,
) -> Vec<ProcessRow> {
    let project_names: HashMap<_, _> = projects
        .iter()
        .map(|p| (p.id, p.name.clone()))
        .collect();
    let job_meta: HashMap<_, _> = cron_jobs
        .iter()
        .map(|j| {
            let proj = j
                .project
                .and_then(|id| project_names.get(&id).cloned())
                .unwrap_or_else(|| "Global".to_owned());
            (j.id, (j.name.clone(), proj))
        })
        .collect();

    let mut rows = Vec::new();
    for info in processes {
        rows.push(ProcessRow {
            target: Target::Session(info.session),
            project: info.project.clone(),
            started: info.started,
            kind: RowKind::Session { info: info.clone() },
        });
    }
    for run in cron_runs {
        if run.status != CronRunStatus::Running {
            continue;
        }
        let (job_name, project) = job_meta
            .get(&run.job)
            .cloned()
            .unwrap_or_else(|| (format!("job #{}", run.job.0), String::new()));
        rows.push(ProcessRow {
            target: Target::CronRun(run.id),
            project,
            started: run.started,
            kind: RowKind::CronRun {
                run: run.clone(),
                job_name,
            },
        });
    }
    for job in cron_jobs {
        let project = job
            .project
            .and_then(|id| project_names.get(&id).cloned())
            .unwrap_or_else(|| "Global".to_owned());
        rows.push(ProcessRow {
            target: Target::CronJob(job.id),
            project,
            started: 0,
            kind: RowKind::CronJob { job: job.clone() },
        });
    }

    if let Some(filter) = project_filter {
        rows.retain(|r| r.project == filter);
    }

    rows.sort_by(|a, b| {
        let age_cmp = if oldest_first {
            a.started.cmp(&b.started)
        } else {
            b.started.cmp(&a.started)
        };
        age_cmp.then_with(|| a.project.cmp(&b.project))
    });
    rows
}

/// Distinct sorted project names present across sessions and cron jobs.
pub fn project_names(
    processes: &[ProcessInfo],
    cron_jobs: &[CronJobInfo],
    projects: &[ProjectInfo],
) -> Vec<String> {
    let mut names: HashSet<String> = processes
        .iter()
        .map(|p| p.project.clone())
        .filter(|n| !n.is_empty())
        .collect();
    let by_id: HashMap<_, _> = projects.iter().map(|p| (p.id, p.name.as_str())).collect();
    for job in cron_jobs {
        if let Some(pid) = job.project
            && let Some(name) = by_id.get(&pid)
            && !name.is_empty()
        {
            names.insert((*name).to_owned());
        }
    }
    let mut list: Vec<String> = names.into_iter().collect();
    list.sort();
    list
}

/// Confirmation text naming the count and kinds of the selected items.
pub fn bulk_confirm_message(selected: &HashSet<Target>, rows: &[ProcessRow]) -> Option<String> {
    if selected.is_empty() {
        return None;
    }
    let mut terminals = 0usize;
    let mut agents = 0usize;
    let mut runs = 0usize;
    let mut jobs = 0usize;
    for row in rows {
        if !selected.contains(&row.target) {
            continue;
        }
        match &row.kind {
            RowKind::Session { info } if info.agent.is_some() => agents += 1,
            RowKind::Session { .. } => terminals += 1,
            RowKind::CronRun { .. } => runs += 1,
            RowKind::CronJob { .. } => jobs += 1,
        }
    }
    let mut parts = Vec::new();
    if terminals > 0 {
        parts.push(plural(terminals, "terminal", "terminals"));
    }
    if agents > 0 {
        parts.push(plural(agents, "agent", "agents"));
    }
    if runs > 0 {
        parts.push(plural(runs, "cron run", "cron runs"));
    }
    if jobs > 0 {
        parts.push(plural(jobs, "cron job", "cron jobs"));
    }
    if parts.is_empty() {
        return None;
    }
    Some(format!("Kill/delete {}?", join_list(&parts)))
}

pub fn agent_label((kind, status): (AgentKind, AgentStatus)) -> String {
    let state = match status {
        AgentStatus::Idle => "idle",
        AgentStatus::WaitingSubagents => "subagent",
        AgentStatus::WaitingShells => "shell",
        AgentStatus::Working => "working",
        AgentStatus::WaitingApproval => "waiting",
        AgentStatus::RateLimited => "rate limited",
        AgentStatus::Done => "done",
    };
    format!("{} ({state})", kind.name())
}

pub fn age_label(started: u64, now: u64) -> String {
    if started == 0 {
        return "-".to_owned();
    }
    let secs = now.saturating_sub(started);
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86_400),
    }
}

fn plural(n: usize, singular: &str, plural: &str) -> String {
    if n == 1 {
        format!("1 {singular}")
    } else {
        format!("{n} {plural}")
    }
}

fn join_list(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [only] => only.clone(),
        [first, second] => format!("{first} and {second}"),
        [head @ .., last] => format!("{}, and {last}", head.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use trm_proto::{CronMode, ProjectId};

    use super::*;

    fn session(id: u64, project: &str, started: u64, agent: Option<(AgentKind, AgentStatus)>, state: ProcessState) -> ProcessInfo {
        ProcessInfo {
            session: SessionId(id),
            pid: 1000 + id as u32,
            project: project.to_owned(),
            tab: "main".to_owned(),
            pane_name: format!("pane-{id}"),
            started,
            agent,
            foreground_cmd: Some("bash".to_owned()),
            subscribers: 1,
            state,
        }
    }

    #[test]
    fn rows_sort_by_age_and_filter_by_project() {
        let processes = vec![
            session(1, "alpha", 100, None, ProcessState::Running),
            session(2, "beta", 200, Some((AgentKind::Claude, AgentStatus::Working)), ProcessState::Running),
            session(3, "alpha", 300, None, ProcessState::Closing),
        ];
        let newest = build_rows(&processes, &[], &[], &[], None, false);
        assert_eq!(
            newest.iter().map(|r| r.target).collect::<Vec<_>>(),
            vec![
                Target::Session(SessionId(3)),
                Target::Session(SessionId(2)),
                Target::Session(SessionId(1)),
            ]
        );
        assert!(newest[0].is_stuck());
        assert_eq!(newest[0].action_label(), "Force kill");

        let filtered = build_rows(&processes, &[], &[], &[], Some("alpha"), true);
        assert_eq!(
            filtered.iter().map(|r| r.target).collect::<Vec<_>>(),
            vec![Target::Session(SessionId(1)), Target::Session(SessionId(3))]
        );
    }

    #[test]
    fn bulk_confirm_names_counts_and_kinds() {
        let projects = vec![ProjectInfo {
            id: ProjectId(1),
            name: "alpha".to_owned(),
            root: "/tmp/alpha".to_owned(),
        }];
        let processes = vec![
            session(1, "alpha", 100, None, ProcessState::Running),
            session(2, "alpha", 200, Some((AgentKind::Agy, AgentStatus::Idle)), ProcessState::Running),
        ];
        let runs = vec![CronRunInfo {
            id: CronRunId(9),
            job: CronJobId(5),
            started: 250,
            finished: None,
            status: CronRunStatus::Running,
            exit_code: None,
            summary: String::new(),
            pane: None,
            run_dir: None,
            artifact_count: 0,
        }];
        let jobs = vec![CronJobInfo {
            id: CronJobId(5),
            project: Some(ProjectId(1)),
            name: "nightly".to_owned(),
            schedule: "every 1h".to_owned(),
            command: trm_proto::CronCommand::shell("true"),
            mode: CronMode::Background,
            enabled: true,
            next_run: Some(999),
        }];
        let rows = build_rows(&processes, &jobs, &runs, &projects, None, false);
        let mut selected = HashSet::new();
        selected.insert(Target::Session(SessionId(1)));
        selected.insert(Target::Session(SessionId(2)));
        selected.insert(Target::CronRun(CronRunId(9)));
        assert_eq!(
            bulk_confirm_message(&selected, &rows).as_deref(),
            Some("Kill/delete 1 terminal, 1 agent, and 1 cron run?")
        );
    }
}
