//! Pure UI helpers for the scheduled-jobs panel: runner options, labels, and
//! timestamp/run-history formatting.

use trm_proto::{AgentKind, CronMode, CronPermission, CronRunInfo, CronRunStatus};

/// What a scheduled job runs: a raw shell command, or a coding agent with structured options.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum CronRunner {
    #[default]
    Shell,
    Agent(AgentKind),
}

/// Permission modes offered in the UI for `agent` in `mode`.
pub fn permission_options(agent: AgentKind, mode: CronMode) -> &'static [CronPermission] {
    match agent {
        AgentKind::Agy => &[
            CronPermission::Standard,
            CronPermission::Auto,
            CronPermission::AcceptEdits,
            CronPermission::Plan,
        ],
        AgentKind::Claude => &[
            CronPermission::Standard,
            CronPermission::Auto,
            CronPermission::AcceptEdits,
            CronPermission::Plan,
            CronPermission::DontAsk,
        ],
        AgentKind::Opencode => match mode {
            CronMode::Background => &[
                CronPermission::Standard,
                CronPermission::Auto,
                CronPermission::Plan,
            ],
            CronMode::PersistentPane => &[CronPermission::Standard, CronPermission::Auto],
        },
    }
}

/// Human-readable chip label for a [`CronPermission`].
pub fn permission_label(permission: CronPermission) -> &'static str {
    match permission {
        CronPermission::Standard => "Standard",
        CronPermission::Auto => "Auto",
        CronPermission::AcceptEdits => "Accept edits",
        CronPermission::Plan => "Plan",
        CronPermission::DontAsk => "Don't ask",
    }
}

/// Effort levels accepted by `claude --effort`.
pub const EFFORT_LEVELS: &[Option<&str>] = &[
    None,
    Some("low"),
    Some("medium"),
    Some("high"),
    Some("xhigh"),
    Some("max"),
];

/// Output formats `agent` accepts in background jobs.
pub fn output_formats(agent: AgentKind) -> &'static [Option<&'static str>] {
    match agent {
        AgentKind::Claude | AgentKind::Agy => &[None, Some("json"), Some("stream-json")],
        AgentKind::Opencode => &[None, Some("json")],
    }
}

/// Formats a Unix timestamp (seconds) as `YYYY-MM-DD HH:MM:SS` in `zone_name` (falling back to UTC).
pub fn format_datetime(unix_secs: u64, zone_name: &str) -> String {
    let secs = i64::try_from(unix_secs).unwrap_or(0);
    let Ok(ts) = jiff::Timestamp::from_second(secs) else {
        return unix_secs.to_string();
    };
    let tz = jiff::tz::TimeZone::get(zone_name).unwrap_or(jiff::tz::TimeZone::UTC);
    let z = ts.to_zoned(tz);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        z.year(),
        z.month(),
        z.day(),
        z.hour(),
        z.minute(),
        z.second(),
    )
}

/// Returns true when an exit code or output line indicates a missing CLI binary.
pub fn is_cli_missing(exit_code: Option<i32>, line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    exit_code == Some(127)
        || lower.contains("command not found")
        || lower.contains("not found")
}

/// One line describing a run, for the history list.
pub fn run_line(run: &CronRunInfo, zone_name: &str) -> String {
    let first = run
        .summary
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let outcome = match (run.status, run.exit_code) {
        (CronRunStatus::Running, _) => "running".to_owned(),
        (CronRunStatus::Succeeded, Some(code)) => format!("ok (exit {code})"),
        (CronRunStatus::Succeeded, None) => "ok".to_owned(),
        (CronRunStatus::Failed, code) if is_cli_missing(code, first) => match code {
            Some(c) => format!("cli not installed (exit {c})"),
            None => "cli not installed".to_owned(),
        },
        (CronRunStatus::Failed, Some(code)) => format!("failed (exit {code})"),
        (CronRunStatus::Failed, None) => "failed".to_owned(),
        (CronRunStatus::Skipped, _) => "skipped".to_owned(),
    };
    let mut line = format!("{outcome} · {}", format_datetime(run.started, zone_name));
    if !first.is_empty() {
        line.push_str(" · ");
        line.extend(first.chars().take(60));
    }
    line
}

#[cfg(test)]
mod tests {
    use trm_proto::{CronJobId, CronRunId};

    use super::*;

    #[test]
    fn timestamps_are_formatted_as_date_and_time() {
        assert_eq!(format_datetime(0, "UTC"), "1970-01-01 00:00:00");
        assert_eq!(
            format_datetime(1_766_408_405, "UTC"),
            "2025-12-22 13:00:05"
        );
        assert_eq!(
            format_datetime(1_766_408_405, "Europe/Madrid"),
            "2025-12-22 14:00:05"
        );
    }

    #[test]
    fn a_run_line_has_the_outcome_datetime_and_the_last_output_line() {
        let run = CronRunInfo {
            id: CronRunId(1),
            job: CronJobId(1),
            started: 1_766_408_405,
            finished: Some(1_766_408_406),
            status: CronRunStatus::Failed,
            exit_code: Some(3),
            summary: "building\nerror: boom\n\n".to_owned(),
            pane: None,
            run_dir: None,
            artifact_count: 0,
        };
        assert_eq!(
            run_line(&run, "UTC"),
            "failed (exit 3) · 2025-12-22 13:00:05 · error: boom"
        );

        let pane_run = CronRunInfo {
            status: CronRunStatus::Succeeded,
            exit_code: None,
            summary: String::new(),
            pane: Some(trm_proto::SessionId(12)),
            ..run
        };
        assert_eq!(run_line(&pane_run, "UTC"), "ok · 2025-12-22 13:00:05");

        let missing = CronRunInfo {
            id: CronRunId(3),
            job: CronJobId(1),
            started: 0,
            finished: Some(1),
            status: CronRunStatus::Failed,
            exit_code: Some(127),
            summary: "sh: 1: claude: not found\n".to_owned(),
            pane: None,
            run_dir: None,
            artifact_count: 0,
        };
        assert_eq!(
            run_line(&missing, "UTC"),
            "cli not installed (exit 127) · 1970-01-01 00:00:00 · sh: 1: claude: not found"
        );
    }
}
