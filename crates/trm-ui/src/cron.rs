//! Text handling of the scheduled-jobs panel: the one-line creation form and the way times and
//! runs are shown. Pure, so it is covered by unit tests.

use trm_proto::{AgentKind, CronMode, CronRunInfo, CronRunStatus};

/// What a scheduled job runs: a raw shell command, or a coding agent with a prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CronRunner {
    Shell,
    Agent(AgentKind),
}

/// Execution mode granted to an agent scheduled job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CronPermission {
    Standard,
    Auto,
}

impl CronPermission {
    pub fn label(self, agent: AgentKind) -> &'static str {
        match (agent, self) {
            (_, Self::Standard) => "Standard",
            (AgentKind::Claude, Self::Auto) => "Accept edits",
            (AgentKind::Agy, Self::Auto) => "Auto",
        }
    }
}

/// Effort levels accepted by `claude --effort`. (`agy` encodes effort in the model id.)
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
    pub full_access: bool,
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
pub fn compose_command(spec: &ParsedCommand, mode: CronMode) -> String {
    let trimmed = spec.text.trim();
    match spec.runner {
        CronRunner::Shell => {
            if spec.sudo && !trimmed.is_empty() {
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
            // Never wrap `agy`/`claude` in `sudo`: both live under `~/.local/bin` (not in
            // root's `secure_path`) and `sudo` resets `$HOME`, breaking auth/config and
            // interactive pane detection.
            let mut parts = Vec::new();
            parts.push(kind.name().to_owned());
            if let Some(m) = spec.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                parts.push("--model".to_owned());
                parts.push(shell_quote(m));
            }
            if let Some(e) = spec.effort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                parts.push("--effort".to_owned());
                parts.push(shell_quote(e));
            }
            match (kind, spec.permission) {
                (_, CronPermission::Standard) => {}
                (AgentKind::Claude, CronPermission::Auto) => {
                    parts.push("--permission-mode".to_owned());
                    parts.push("acceptEdits".to_owned());
                }
                (AgentKind::Agy, CronPermission::Auto) => {
                    parts.push("--mode".to_owned());
                    parts.push("auto".to_owned());
                }
            }
            if spec.full_access {
                parts.push("--dangerously-skip-permissions".to_owned());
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
        full_access: false,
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
    let mut full_access = false;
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
                    "bypassPermissions" => full_access = true,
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
                full_access = true;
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
        full_access,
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

/// One line describing a run, for the history list.
pub fn run_line(run: &CronRunInfo, zone_name: &str) -> String {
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
    // Hide legacy daemon summaries for persistent-pane runs already stored in SQLite.
    let first = if run.pane.is_some() && first.starts_with("started in pane ") {
        ""
    } else {
        first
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
            summary: "started in pane 12".to_owned(),
            pane: Some(trm_proto::SessionId(12)),
            ..run
        };
        assert_eq!(run_line(&pane_run, "UTC"), "ok · 2025-12-22 13:00:05");
    }

    #[test]
    fn compose_and_parse_agent_commands_round_trip() {
        let cmd = compose_command(
            &ParsedCommand {
                runner: CronRunner::Agent(AgentKind::Agy),
                model: Some("gemini-4-neon-high".to_owned()),
                effort: Some("high".to_owned()),
                permission: CronPermission::Auto,
                full_access: true,
                sudo: true, // sudo is ignored for agent runners
                text: "Review PRs & summarize 'todos'".to_owned(),
            },
            CronMode::Background,
        );
        assert_eq!(
            cmd,
            "agy --model gemini-4-neon-high --effort high --mode auto --dangerously-skip-permissions -p 'Review PRs & summarize '\\''todos'\\'''"
        );
        assert_eq!(
            parse_command(&cmd),
            ParsedCommand {
                runner: CronRunner::Agent(AgentKind::Agy),
                model: Some("gemini-4-neon-high".to_owned()),
                effort: Some("high".to_owned()),
                permission: CronPermission::Auto,
                full_access: true,
                sudo: false,
                text: "Review PRs & summarize 'todos'".to_owned(),
            }
        );

        let claude_cmd = compose_command(
            &ParsedCommand {
                runner: CronRunner::Agent(AgentKind::Claude),
                model: Some("sonnet".to_owned()),
                effort: None,
                permission: CronPermission::Auto,
                full_access: true,
                sudo: false,
                text: "run tests".to_owned(),
            },
            CronMode::PersistentPane,
        );
        assert_eq!(
            claude_cmd,
            "claude --model sonnet --permission-mode acceptEdits --dangerously-skip-permissions 'run tests'"
        );
        let parsed_claude = parse_command(&claude_cmd);
        assert_eq!(parsed_claude.runner, CronRunner::Agent(AgentKind::Claude));
        assert_eq!(parsed_claude.permission, CronPermission::Auto);
        assert!(parsed_claude.full_access);
        assert_eq!(parsed_claude.text, "run tests");

        let agy_pane_cmd = compose_command(
            &ParsedCommand {
                runner: CronRunner::Agent(AgentKind::Agy),
                model: Some("gemini-4-neon-high".to_owned()),
                effort: None,
                permission: CronPermission::Auto,
                full_access: false,
                sudo: false,
                text: "check status".to_owned(),
            },
            CronMode::PersistentPane,
        );
        assert_eq!(
            agy_pane_cmd,
            "agy --model gemini-4-neon-high --mode auto --prompt-interactive 'check status'"
        );
        assert_eq!(parse_command(&agy_pane_cmd).runner, CronRunner::Agent(AgentKind::Agy));
        assert!(!parse_command(&agy_pane_cmd).full_access);
        assert_eq!(parse_command(&agy_pane_cmd).text, "check status");
        // Legacy `-p` commands still parse back to the agent runner.
        assert_eq!(
            parse_command("claude --model sonnet -p 'legacy'").text,
            "legacy"
        );
        // Legacy `bypassPermissions` maps to `full_access`.
        let legacy_bypass = parse_command("claude --permission-mode bypassPermissions -p 'go'");
        assert!(legacy_bypass.full_access);
        assert_eq!(legacy_bypass.permission, CronPermission::Standard);
        // Legacy `sudo agy` parses back to the agent with sudo flagged so re-saving removes it.
        let legacy_sudo = parse_command("sudo -n agy --mode auto -p 'fix'");
        assert_eq!(legacy_sudo.runner, CronRunner::Agent(AgentKind::Agy));
        assert!(legacy_sudo.sudo);
        assert_eq!(legacy_sudo.permission, CronPermission::Auto);
    }

    #[test]
    fn shell_commands_with_and_without_sudo_round_trip() {
        let spec = ParsedCommand {
            runner: CronRunner::Shell,
            model: None,
            effort: None,
            permission: CronPermission::Standard,
            full_access: false,
            sudo: true,
            text: "apt update && apt list --upgradable".to_owned(),
        };
        let cmd = compose_command(&spec, CronMode::Background);
        assert_eq!(cmd, "sudo -n apt update && apt list --upgradable");
        assert_eq!(parse_command(&cmd), spec);
        assert_eq!(parse_command("echo hi").runner, CronRunner::Shell);
        assert!(!parse_command("echo hi").sudo);
    }
}
