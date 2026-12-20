//! Text handling of the scheduled-jobs panel: the one-line creation form and the way times and
//! runs are shown. Pure, so it is covered by unit tests.

use trm_proto::{CronMode, CronRunInfo, CronRunStatus};

/// What a job-creation line asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobForm {
    pub name: String,
    pub schedule: String,
    pub mode: CronMode,
    pub command: String,
}

pub const FORM_HINT: &str = "name :: every 5m | daily 09:30 :: background | pane :: command";

/// Parses `name :: schedule :: mode :: command`. The daemon validates the schedule itself;
/// this only splits the line and understands the mode word.
pub fn parse_form(line: &str) -> Result<JobForm, String> {
    let parts: Vec<&str> = line.splitn(4, "::").map(str::trim).collect();
    let [name, schedule, mode, command] = parts.as_slice() else {
        return Err(format!("use: {FORM_HINT}"));
    };
    if name.is_empty() || schedule.is_empty() || command.is_empty() {
        return Err(format!("no field may be empty: {FORM_HINT}"));
    }
    let mode = match mode.to_lowercase().as_str() {
        "background" | "bg" => CronMode::Background,
        "pane" | "persistent" => CronMode::PersistentPane,
        other => return Err(format!("unknown mode {other:?}: use background or pane")),
    };
    Ok(JobForm {
        name: (*name).to_owned(),
        schedule: (*schedule).to_owned(),
        mode,
        command: (*command).to_owned(),
    })
}

/// "in 5m", "3h ago", "just now": a time relative to `now` (both Unix seconds).
pub fn relative(now: u64, then: u64) -> String {
    let (distance, future) = if then >= now {
        (then - now, true)
    } else {
        (now - then, false)
    };
    let amount = match distance {
        0..=4 => return "just now".to_owned(),
        5..=59 => format!("{distance}s"),
        60..=3599 => format!("{}m", distance / 60),
        3600..=86_399 => format!("{}h", distance / 3600),
        _ => format!("{}d", distance / 86_400),
    };
    if future {
        format!("in {amount}")
    } else {
        format!("{amount} ago")
    }
}

/// One line describing a run, for the history list.
pub fn run_line(run: &CronRunInfo, now: u64) -> String {
    let outcome = match (run.status, run.exit_code) {
        (CronRunStatus::Running, _) => "running".to_owned(),
        (CronRunStatus::Succeeded, Some(code)) => format!("ok (exit {code})"),
        (CronRunStatus::Succeeded, None) => "ok".to_owned(),
        (CronRunStatus::Failed, Some(code)) => format!("failed (exit {code})"),
        (CronRunStatus::Failed, None) => "failed".to_owned(),
        (CronRunStatus::Skipped, _) => "skipped".to_owned(),
    };
    let first = run
        .summary
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let mut line = format!("{outcome} · {}", relative(now, run.started));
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
    fn a_form_line_is_split_into_its_four_fields() {
        let form = parse_form("nightly :: every 1h :: pane :: claude -p \"a :: b\"");
        assert_eq!(
            form,
            Ok(JobForm {
                name: "nightly".to_owned(),
                schedule: "every 1h".to_owned(),
                mode: CronMode::PersistentPane,
                command: "claude -p \"a :: b\"".to_owned(),
            })
        );
        let bg = parse_form("x :: daily 09:30 :: BG :: true");
        assert_eq!(bg.map(|f| f.mode), Ok(CronMode::Background));
    }

    #[test]
    fn bad_form_lines_say_what_is_wrong() {
        assert!(parse_form("only a name").is_err());
        assert!(parse_form("a :: every 1m :: background").is_err());
        assert!(parse_form("a :: :: background :: true").is_err());
        let unknown = parse_form("a :: every 1m :: sometimes :: true");
        assert!(unknown.is_err_and(|e| e.contains("sometimes")));
    }

    #[test]
    fn times_are_shown_relative_to_now() {
        assert_eq!(relative(1000, 1002), "just now");
        assert_eq!(relative(1000, 1030), "in 30s");
        assert_eq!(relative(1000, 1000 + 5 * 60), "in 5m");
        assert_eq!(relative(100_000, 100_000 - 3 * 3600), "3h ago");
        assert_eq!(relative(1_000_000, 1_000_000 - 2 * 86_400), "2d ago");
    }

    #[test]
    fn a_run_line_has_the_outcome_and_the_last_output_line() {
        let run = CronRunInfo {
            id: CronRunId(1),
            job: CronJobId(1),
            started: 940,
            finished: Some(941),
            status: CronRunStatus::Failed,
            exit_code: Some(3),
            summary: "building\nerror: boom\n\n".to_owned(),
            pane: None,
        };
        assert_eq!(
            run_line(&run, 1000),
            "failed (exit 3) · 1m ago · error: boom"
        );
    }
}
