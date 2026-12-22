//! Text handling of the scheduled-jobs panel: the one-line creation form and the way times and
//! runs are shown. Pure, so it is covered by unit tests.

use trm_proto::{AgentKind, CronMode, CronRunInfo, CronRunStatus};

/// What a scheduled job runs: a raw shell command, or a coding agent with a prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CronRunner {
    Shell,
    Agent(AgentKind),
}

/// Permission level granted to an agent scheduled job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CronPermission {
    Standard,
    Auto,
    FullAccess,
}

impl CronPermission {
    pub fn label(self, agent: AgentKind) -> &'static str {
        match (agent, self) {
            (_, Self::Standard) => "Standard",
            (AgentKind::Claude, Self::Auto) => "Accept edits",
            (AgentKind::Agy, Self::Auto) => "Auto",
            (_, Self::FullAccess) => "Full access",
        }
    }
}

/// Effort levels accepted by both `claude --effort` and `agy --effort`.
pub const EFFORT_LEVELS: &[Option<&str>] = &[
    None,
    Some("low"),
    Some("medium"),
    Some("high"),
    Some("xhigh"),
    Some("max"),
];

/// Parsed representation of a stored cron `command` string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCommand {
    pub runner: CronRunner,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: CronPermission,
    pub sudo: bool,
    pub text: String,
}

/// POSIX single-quote escaping so prompts with spaces, quotes, or newlines stay intact.
pub fn shell_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_owned();
    }
    if s.bytes().all(|b| {
        matches!(
            b,
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'/' | b':' | b'@'
        )
    }) {
        return s.to_owned();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Builds the concrete shell command string stored in `CronJobInfo.command`.
pub fn compose_command(
    runner: CronRunner,
    model: Option<&str>,
    effort: Option<&str>,
    permission: CronPermission,
    sudo: bool,
    mode: CronMode,
    text: &str,
) -> String {
    let trimmed = text.trim();
    match runner {
        CronRunner::Shell => {
            if sudo && !trimmed.is_empty() {
                let prefix = match mode {
                    CronMode::Background => "sudo -n",
                    CronMode::PersistentPane => "sudo",
                };
                format!("{prefix} {trimmed}")
            } else {
                trimmed.to_owned()
            }
        }
        CronRunner::Agent(kind) => {
            let mut parts = Vec::new();
            if sudo {
                parts.push(match mode {
                    CronMode::Background => "sudo -n".to_owned(),
                    CronMode::PersistentPane => "sudo".to_owned(),
                });
            }
            parts.push(kind.name().to_owned());
            if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
                parts.push("--model".to_owned());
                parts.push(shell_quote(m));
            }
            if let Some(e) = effort.map(str::trim).filter(|s| !s.is_empty()) {
                parts.push("--effort".to_owned());
                parts.push(shell_quote(e));
            }
            match (kind, permission) {
                (_, CronPermission::Standard) => {}
                (AgentKind::Claude, CronPermission::Auto) => {
                    parts.push("--permission-mode".to_owned());
                    parts.push("acceptEdits".to_owned());
                }
                (AgentKind::Agy, CronPermission::Auto) => {
                    parts.push("--mode".to_owned());
                    parts.push("auto".to_owned());
                }
                (_, CronPermission::FullAccess) => {
                    parts.push("--dangerously-skip-permissions".to_owned());
                }
            }
            if !trimmed.is_empty() {
                match (mode, kind) {
                    (CronMode::Background, _) => {
                        parts.push("-p".to_owned());
                    }
                    (CronMode::PersistentPane, AgentKind::Agy) => {
                        parts.push("--prompt-interactive".to_owned());
                    }
                    (CronMode::PersistentPane, AgentKind::Claude) => {}
                }
                parts.push(shell_quote(trimmed));
            }
            parts.join(" ")
        }
    }
}

/// Splits a POSIX-quoted command line into tokens. Returns `None` on unbalanced quotes.
fn split_shell_words(input: &str) -> Option<Vec<String>> {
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

/// Best-effort parser from a stored `command` string back to structured form fields.
/// Unrecognized commands fall back to `CronRunner::Shell` with the original text intact.
pub fn parse_command(command: &str) -> ParsedCommand {
    let trimmed = command.trim();
    let shell_fallback = |sudo: bool, text: &str| ParsedCommand {
        runner: CronRunner::Shell,
        model: None,
        effort: None,
        permission: CronPermission::Standard,
        sudo,
        text: text.to_owned(),
    };

    let Some(words) = split_shell_words(trimmed) else {
        return shell_fallback(false, trimmed);
    };
    let (sudo, rest) = if words.first().map(String::as_str) == Some("sudo") {
        if words.get(1).map(String::as_str) == Some("-n") {
            (true, &words[2..])
        } else {
            (true, &words[1..])
        }
    } else {
        (false, words.as_slice())
    };

    let kind = match rest.first().map(String::as_str) {
        Some("claude") => AgentKind::Claude,
        Some("agy") => AgentKind::Agy,
        _ => {
            if sudo {
                let inner = trimmed
                    .strip_prefix("sudo -n ")
                    .or_else(|| trimmed.strip_prefix("sudo "))
                    .unwrap_or(trimmed);
                return shell_fallback(true, inner.trim());
            }
            return shell_fallback(false, trimmed);
        }
    };

    let mut model = None;
    let mut effort = None;
    let mut permission = CronPermission::Standard;
    let mut prompt = None;
    let mut i = 1;
    while i < rest.len() {
        match rest[i].as_str() {
            "--model" if i + 1 < rest.len() => {
                model = Some(rest[i + 1].clone());
                i += 2;
            }
            "--effort" if i + 1 < rest.len() => {
                effort = Some(rest[i + 1].clone());
                i += 2;
            }
            "--permission-mode" if i + 1 < rest.len() => {
                match rest[i + 1].as_str() {
                    "acceptEdits" => permission = CronPermission::Auto,
                    "bypassPermissions" => permission = CronPermission::FullAccess,
                    _ => return shell_fallback(false, trimmed),
                }
                i += 2;
            }
            "--mode" if i + 1 < rest.len() => {
                match rest[i + 1].as_str() {
                    "auto" => permission = CronPermission::Auto,
                    _ => return shell_fallback(false, trimmed),
                }
                i += 2;
            }
            "--dangerously-skip-permissions" => {
                permission = CronPermission::FullAccess;
                i += 1;
            }
            "-p" | "--print" | "--prompt" | "-i" | "--prompt-interactive"
                if i + 1 < rest.len() && prompt.is_none() =>
            {
                prompt = Some(rest[i + 1].clone());
                i += 2;
            }
            other
                if kind == AgentKind::Claude
                    && prompt.is_none()
                    && !other.starts_with('-')
                    && i + 1 == rest.len() =>
            {
                prompt = Some(other.to_owned());
                i += 1;
            }
            _ => return shell_fallback(false, trimmed),
        }
    }

    let Some(text) = prompt else {
        return shell_fallback(false, trimmed);
    };
    ParsedCommand {
        runner: CronRunner::Agent(kind),
        model,
        effort,
        permission,
        sudo,
        text,
    }
}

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
            run_dir: None,
            artifact_count: 0,
        };
        assert_eq!(
            run_line(&run, 1000),
            "failed (exit 3) · 1m ago · error: boom"
        );
    }

    #[test]
    fn compose_and_parse_agent_commands_round_trip() {
        let cmd = compose_command(
            CronRunner::Agent(AgentKind::Agy),
            Some("gemini-4-neon-high"),
            Some("high"),
            CronPermission::FullAccess,
            true,
            CronMode::Background,
            "Review PRs & summarize 'todos'",
        );
        assert_eq!(
            cmd,
            "sudo -n agy --model gemini-4-neon-high --effort high --dangerously-skip-permissions -p 'Review PRs & summarize '\\''todos'\\'''"
        );
        assert_eq!(
            parse_command(&cmd),
            ParsedCommand {
                runner: CronRunner::Agent(AgentKind::Agy),
                model: Some("gemini-4-neon-high".to_owned()),
                effort: Some("high".to_owned()),
                permission: CronPermission::FullAccess,
                sudo: true,
                text: "Review PRs & summarize 'todos'".to_owned(),
            }
        );

        let claude_cmd = compose_command(
            CronRunner::Agent(AgentKind::Claude),
            Some("sonnet"),
            None,
            CronPermission::Auto,
            false,
            CronMode::PersistentPane,
            "run tests",
        );
        assert_eq!(
            claude_cmd,
            "claude --model sonnet --permission-mode acceptEdits 'run tests'"
        );
        assert_eq!(parse_command(&claude_cmd).runner, CronRunner::Agent(AgentKind::Claude));
        assert_eq!(parse_command(&claude_cmd).permission, CronPermission::Auto);
        assert_eq!(parse_command(&claude_cmd).text, "run tests");

        let agy_pane_cmd = compose_command(
            CronRunner::Agent(AgentKind::Agy),
            Some("gemini-4-neon-high"),
            None,
            CronPermission::Auto,
            false,
            CronMode::PersistentPane,
            "check status",
        );
        assert_eq!(
            agy_pane_cmd,
            "agy --model gemini-4-neon-high --mode auto --prompt-interactive 'check status'"
        );
        assert_eq!(parse_command(&agy_pane_cmd).runner, CronRunner::Agent(AgentKind::Agy));
        assert_eq!(parse_command(&agy_pane_cmd).text, "check status");
        // Legacy `-p` commands still parse back to the agent runner.
        assert_eq!(
            parse_command("claude --model sonnet -p 'legacy'").text,
            "legacy"
        );
    }

    #[test]
    fn shell_commands_with_and_without_sudo_round_trip() {
        let cmd = compose_command(
            CronRunner::Shell,
            None,
            None,
            CronPermission::Standard,
            true,
            CronMode::Background,
            "apt update && apt list --upgradable",
        );
        assert_eq!(cmd, "sudo -n apt update && apt list --upgradable");
        assert_eq!(
            parse_command(&cmd),
            ParsedCommand {
                runner: CronRunner::Shell,
                model: None,
                effort: None,
                permission: CronPermission::Standard,
                sudo: true,
                text: "apt update && apt list --upgradable".to_owned(),
            }
        );
        assert_eq!(
            parse_command("echo hi").runner,
            CronRunner::Shell
        );
        assert!(!parse_command("echo hi").sudo);
    }
}
