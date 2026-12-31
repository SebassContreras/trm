//! Unified observation, telemetry, and launch layer for `claude`, `agy`, and `opencode`.
//!
//! Each agent lives in its own submodule (`claude`, `agy`, `opencode`) behind one shared facade:
//! - Structured hooks / statusline / plugin reports are authoritative (`tracker`).
//! - Passive screen & disk heuristics (`screen`, `claude`, `agy`, `opencode`) serve only as a
//!   strict fallback when structured telemetry is absent.
//! - Pane launch and daemon-restart command preparation live in one `AgentKind`-driven adapter
//!   (`launch`), shared by `trm open`, persistent-pane crons, and session restarts.

pub mod agy;
pub mod approval;
pub mod claude;
pub mod launch;
pub mod opencode;
pub mod prompt;
pub mod transcript;
mod screen;
mod shells;
mod tracker;

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use trm_proto::{AgentKind, AgentModelInfo, AgentStatus, AgentStatusLine, agent::normalize_effort};

pub use agy::{
    parse_models as parse_agy_models, statusline_settings as agy_statusline_settings,
};
pub use claude::{
    footer_mode as claude_footer_mode, format_model_id as format_claude_model_id,
    hook_mode as claude_hook_mode, hooks_settings as claude_hooks_settings,
    read_live_session_id as read_claude_live_session_id,
    read_settings_effort as read_claude_settings_effort,
};
pub use screen::{classify, is_rate_limit_error, screen_status};
pub use tracker::{Tracker, agy_waiting_shells_count, hook_status};

/// Minimum interval between read-only disk metadata polls for the same foreground agent PID.
const NATIVE_META_POLL: Duration = Duration::from_secs(2);

/// Programs that run an agent script, as in `node /usr/lib/claude`.
const LAUNCHERS: &[&str] = &[
    "node", "bun", "deno", "python", "python3", "sh", "bash", "zsh", "dash",
];

/// Which agent a process is, from the NUL-separated contents of `/proc/<pid>/cmdline`.
pub fn detect(cmdline: &[u8]) -> Option<AgentKind> {
    let args: Vec<String> = cmdline
        .split(|b| *b == 0)
        .filter(|arg| !arg.is_empty())
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect();
    detect_argv(&args)
}

/// Which agent an argv slice launches, skipping common script interpreters like `node`.
pub fn detect_argv(argv: &[String]) -> Option<AgentKind> {
    let mut args = argv.iter();
    let program = args.next()?;
    if let Some(kind) = AgentKind::from_name(basename(program)) {
        return Some(kind);
    }
    if LAUNCHERS.contains(&basename(program)) {
        // Skip interpreter flags such as `node --no-warnings /path/claude`.
        return args
            .find(|arg| !arg.starts_with('-'))
            .and_then(|p| AgentKind::from_name(basename(p)));
    }
    None
}

pub(crate) fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

pub(crate) fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

pub(super) fn is_horizontal_rule(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.starts_with("────────")
        || trimmed.starts_with("━━━━━━━━")
        || (trimmed.chars().count() >= 8 && trimmed.chars().all(|c| matches!(c, '─' | '━')))
}

/// The state of the agent `kind` with process `pid` from its screen and the shells it runs.
pub fn observed_status(kind: AgentKind, pid: i32, screen: &[String]) -> AgentStatus {
    match screen::screen_status(kind, screen) {
        AgentStatus::WaitingShells
            if matches!(kind, AgentKind::Claude | AgentKind::Agy)
                && !waits_for_shells(kind, pid, screen) =>
        {
            AgentStatus::Idle
        }
        status => status,
    }
}

/// Whether `kind` has commands in the background that will end, and not just servers.
pub fn waits_for_shells(kind: AgentKind, pid: i32, screen: &[String]) -> bool {
    let running = match kind {
        AgentKind::Claude => screen::background_shells(screen),
        AgentKind::Agy => screen::agy_background_tasks(screen),
        AgentKind::Opencode => return false,
    };
    has_finite_shells(pid, running)
}

/// Whether at least one of the `running` background tasks under `pid` is not a listening server.
pub fn has_finite_shells(pid: i32, running: usize) -> bool {
    running > 0 && running > shells::serving(pid)
}

/// Passively parses an agent's native terminal UI (startup banner, native footer, mode line)
/// without requiring any custom `statusLine` configuration.
pub fn parse_native_screen(kind: AgentKind, screen: &[String]) -> Option<AgentStatusLine> {
    match kind {
        AgentKind::Claude => claude::parse_native_screen(screen),
        AgentKind::Agy => agy::parse_native_screen(screen),
        AgentKind::Opencode => opencode::parse_screen(screen),
    }
}

/// Cached read-only metadata observed from agent state files on disk, avoiding repeated I/O.
#[derive(Debug, Default)]
pub struct NativeMetaCache {
    last_pid: Option<i32>,
    last_checked: Option<Instant>,
    pub(crate) jsonl_path: Option<PathBuf>,
    pub(crate) jsonl_len: u64,
    pub(crate) jsonl_modified: Option<SystemTime>,
    pub(crate) jsonl_meta: Option<(Option<String>, Option<String>)>,
    last_result: Option<NativeDiskMeta>,
}

/// Result of a read-only disk/cmdline metadata check for a running agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeDiskMeta {
    pub info: AgentStatusLine,
    /// True when `info` came from a live per-session transcript (e.g. Claude JSONL), which
    /// should supersede an older startup banner after a mid-session `/model` or `/effort` change.
    pub from_live_session: bool,
}

impl NativeMetaCache {
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Reads agent model/effort metadata directly from read-only local state files and `/proc`
/// cmdline flags, throttled per PID so PTY polling never stalls on disk I/O.
pub fn read_native_meta(
    kind: AgentKind,
    pid: i32,
    cmdline: &[u8],
    home: Option<&Path>,
    cache: &mut NativeMetaCache,
) -> Option<NativeDiskMeta> {
    let same_pid = cache.last_pid == Some(pid);
    if same_pid
        && cache
            .last_checked
            .is_some_and(|t| t.elapsed() < NATIVE_META_POLL)
    {
        return cache.last_result.clone();
    }
    if !same_pid {
        cache.reset();
        cache.last_pid = Some(pid);
    }
    cache.last_checked = Some(Instant::now());

    let result = match kind {
        AgentKind::Claude => claude::read_native_meta(home, pid, cmdline, cache),
        AgentKind::Agy => agy::read_native_meta(home, cmdline),
        AgentKind::Opencode => None,
    };
    cache.last_result = result.clone();
    result
}

/// Combines passive screen telemetry, read-only disk/cmdline metadata, and previously known
/// state so scrolling a startup banner off screen never wipes out model or effort, while
/// live session updates (e.g. Claude JSONL or AGY native footer) supersede older readings.
pub fn merge_native_status_line(
    existing: Option<&AgentStatusLine>,
    screen: Option<AgentStatusLine>,
    disk: Option<NativeDiskMeta>,
) -> Option<AgentStatusLine> {
    let (disk_info, disk_live) = match disk {
        Some(d) => (Some(d.info), d.from_live_session),
        None => (None, false),
    };
    let screen_ref = screen.as_ref();
    let disk_ref = disk_info.as_ref();

    let pick = |get: fn(&AgentStatusLine) -> Option<&String>| -> Option<String> {
        if disk_live {
            disk_ref
                .and_then(get)
                .or_else(|| screen_ref.and_then(get))
                .or_else(|| existing.and_then(get))
                .cloned()
        } else {
            screen_ref
                .and_then(get)
                .or_else(|| existing.and_then(get))
                .or_else(|| disk_ref.and_then(get))
                .cloned()
        }
    };

    let merged = AgentStatusLine {
        model: pick(|s| s.model.as_ref()),
        effort: pick(|s| s.effort.as_ref()),
        cycle_mode: screen_ref
            .and_then(|s| s.cycle_mode.as_ref())
            .or_else(|| existing.and_then(|s| s.cycle_mode.as_ref()))
            .cloned(),
    };

    has_any_telemetry(&merged).then_some(merged)
}

/// Discovers the models available to `kind` on the daemon host.
pub fn list_agent_models(kind: AgentKind) -> Vec<AgentModelInfo> {
    match kind {
        AgentKind::Agy => agy::detect_models(),
        AgentKind::Claude => claude::detect_models(),
        AgentKind::Opencode => opencode::detect_models(),
    }
}

/// Reads `statusLine.command` from an agent's JSON settings file, if configured.
pub fn read_statusline_command(settings_path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(settings_path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    value
        .get("statusLine")?
        .get("command")?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub(crate) fn statusline_command(
    trm_exe: &Path,
    agent: &str,
    existing_statusline: Option<&str>,
) -> String {
    let mut cmd = format!(
        "{} statusline --agent {}",
        shell_quote(&trm_exe.to_string_lossy()),
        agent
    );
    if let Some(orig) = existing_statusline.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.push_str(" --wrap ");
        cmd.push_str(&shell_quote(orig));
    }
    cmd
}

pub(crate) fn shell_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

pub(crate) fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

pub(crate) fn strip_leading_block_glyphs(line: &str) -> &str {
    line.trim_start_matches(|c: char| c.is_whitespace() || ('\u{2580}'..='\u{259F}').contains(&c))
        .trim_end()
}

pub(crate) fn has_any_telemetry(info: &AgentStatusLine) -> bool {
    info.model.is_some() || info.effort.is_some() || info.cycle_mode.is_some()
}

pub(crate) fn parse_cmdline_model_effort(cmdline: &[u8]) -> (Option<String>, Option<String>) {
    let args: Vec<String> = cmdline
        .split(|b| *b == 0)
        .filter(|a| !a.is_empty())
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    let mut model = None;
    let mut effort = None;
    let mut i = 1;
    while i < args.len() {
        let arg = &args[i];
        if let Some(val) = arg.strip_prefix("--model=") {
            if !val.trim().is_empty() {
                model = Some(val.trim().to_owned());
            }
        } else if (arg == "--model" || arg == "-m") && i + 1 < args.len() {
            i += 1;
            if !args[i].trim().is_empty() {
                model = Some(args[i].trim().to_owned());
            }
        } else if let Some(val) = arg.strip_prefix("--effort=") {
            if let Some(e) = normalize_effort(val) {
                effort = Some(e.to_owned());
            }
        } else if arg == "--effort" && i + 1 < args.len() {
            i += 1;
            if let Some(e) = normalize_effort(&args[i]) {
                effort = Some(e.to_owned());
            }
        }
        i += 1;
    }
    (model, effort)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_agents_by_program_or_launcher_script() {
        assert_eq!(detect(b"claude\0--resume\0"), Some(AgentKind::Claude));
        assert_eq!(
            detect(b"/home/u/.local/bin/claude\0"),
            Some(AgentKind::Claude)
        );
        assert_eq!(
            detect(b"node\0--no-warnings\0/usr/lib/claude\0"),
            Some(AgentKind::Claude)
        );
        assert_eq!(detect(b"/bin/sh\0/tmp/bin/agy\0"), Some(AgentKind::Agy));
        assert_eq!(
            detect(b"/home/u/.local/bin/opencode\0--standalone\0"),
            Some(AgentKind::Opencode)
        );
    }

    #[test]
    fn ignores_programs_that_merely_mention_an_agent() {
        assert_eq!(detect(b"vim\0claude\0"), None);
        assert_eq!(detect(b"grep\0agy\0file\0"), None);
        assert_eq!(detect(b"-bash\0"), None);
        assert_eq!(detect(b""), None);
    }

    #[test]
    fn merge_preserves_banner_across_scroll_and_prefers_live_session() -> Result<(), String> {
        let banner = AgentStatusLine {
            model: Some("Opus 5.6".to_owned()),
            effort: Some("medium".to_owned()),
            ..AgentStatusLine::default()
        };
        let settings_fallback = NativeDiskMeta {
            info: AgentStatusLine {
                model: Some("Opus".to_owned()),
                ..AgentStatusLine::default()
            },
            from_live_session: false,
        };

        let initial = merge_native_status_line(None, Some(banner), Some(settings_fallback.clone()))
            .ok_or("initial")?;
        assert_eq!(initial.model.as_deref(), Some("Opus 5.6"));
        assert_eq!(initial.effort.as_deref(), Some("medium"));

        let scrolled = merge_native_status_line(Some(&initial), None, Some(settings_fallback))
            .ok_or("keep")?;
        assert_eq!(scrolled.model.as_deref(), Some("Opus 5.6"));
        assert_eq!(scrolled.effort.as_deref(), Some("medium"));

        let live = NativeDiskMeta {
            info: AgentStatusLine {
                model: Some("Sonnet 4.6".to_owned()),
                effort: Some("high".to_owned()),
                ..AgentStatusLine::default()
            },
            from_live_session: true,
        };
        let updated = merge_native_status_line(Some(&scrolled), None, Some(live))
            .ok_or("live")?;
        assert_eq!(updated.model.as_deref(), Some("Sonnet 4.6"));
        assert_eq!(updated.effort.as_deref(), Some("high"));
        Ok(())
    }
}
