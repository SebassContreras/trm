//! Follows `claude`, `agy` and `opencode` running inside a pane.
//!
//! The daemon finds the agent through the pane's foreground process (the process group that
//! owns the PTY) and reads its state from the pane's headless screen. Both are heuristics: the
//! agents have no stable machine interface for this yet, so the markers below are the text
//! their terminal UIs print. They live in one place so they are cheap to adjust, and
//! [`classify`] is covered by unit tests.

use std::{
    fs::File,
    io::{Read as _, Seek as _, SeekFrom},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime},
};

use trm_proto::{AgentKind, AgentModelInfo, AgentStatus, AgentStatusLine};

use crate::opencode;

/// How long the screen heuristic must contradict a hook state before correcting it.
const HOOK_STALE_CORRECTION: Duration = Duration::from_secs(5);

/// Minimum interval between read-only disk metadata polls for the same foreground agent PID.
const NATIVE_META_POLL: Duration = Duration::from_secs(2);

/// Maximum tail slice read from a Claude session JSONL transcript on each change.
const CLAUDE_JSONL_TAIL_BYTES: u64 = 128 * 1024;

/// Programs that run an agent script, as in `node /usr/lib/claude`.
const LAUNCHERS: &[&str] = &[
    "node", "bun", "deno", "python", "python3", "sh", "bash", "zsh", "dash",
];

/// Which agent a process is, from the NUL-separated contents of `/proc/<pid>/cmdline`.
pub fn detect(cmdline: &[u8]) -> Option<AgentKind> {
    let mut args = cmdline
        .split(|b| *b == 0)
        .filter(|arg| !arg.is_empty())
        .map(|arg| String::from_utf8_lossy(arg).into_owned());
    let program = args.next()?;
    let kind_of = |path: &str| match basename(path) {
        "claude" => Some(AgentKind::Claude),
        "agy" => Some(AgentKind::Agy),
        "opencode" => Some(AgentKind::Opencode),
        _ => None,
    };
    if let Some(kind) = kind_of(&program) {
        return Some(kind);
    }
    if LAUNCHERS.contains(&basename(&program)) {
        // Skip interpreter flags such as `node --no-warnings /path/claude`.
        return args
            .find(|arg| !arg.starts_with('-'))
            .as_deref()
            .and_then(kind_of);
    }
    None
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The state of the agent `kind` from the text on its screen.
pub fn screen_status(kind: AgentKind, screen: &[String]) -> AgentStatus {
    match kind {
        AgentKind::Claude | AgentKind::Agy => classify(screen),
        AgentKind::Opencode => opencode::classify(screen),
    }
}

/// The state of `claude` or `agy` from the text on its screen.
pub fn classify(screen: &[String]) -> AgentStatus {
    let bottom: Vec<String> = screen
        .iter()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(12)
        .map(|l| l.to_lowercase())
        .collect();
    if bottom.is_empty() {
        return AgentStatus::Idle;
    }
    let asks_permission = bottom.iter().any(|l| {
        let t = l.trim();
        t.contains("do you want to")
            || t.contains("allow this")
            || t.contains("would you like to")
            || t.contains("requesting permission")
            || t.contains("run this command?")
            || t.ends_with("(y/n)")
            || t.ends_with("[y/n]")
            || t.ends_with("(y/n)?")
            || t.ends_with("[y/n]?")
    });
    let offers_yes = bottom.iter().any(|l| {
        let t = l.trim();
        t.starts_with("1. yes")
            || t.starts_with("❯ 1. yes")
            || t.starts_with("> 1. yes")
            || t.ends_with("(y/n)")
            || t.ends_with("[y/n]")
            || t.ends_with("(y/n)?")
            || t.ends_with("[y/n]?")
    });
    if asks_permission && offers_yes {
        return AgentStatus::WaitingApproval;
    }
    let spinner_active = has_active_spinner(screen);
    if has_interactive_choice_prompt(&bottom, spinner_active) {
        return AgentStatus::WaitingApproval;
    }
    let working_text = bottom
        .iter()
        .take(8)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    if working_text.contains("esc to interrupt")
        || working_text.contains("esc to cancel")
        || spinner_active
        || has_active_tasks_footer(&bottom)
    {
        return AgentStatus::Working;
    }
    if is_rate_limited(&bottom) {
        return AgentStatus::RateLimited;
    }
    AgentStatus::Idle
}

/// Returns whether the bottom lines of an agent's screen show a quota or rate-limit error.
/// Callers check this only when the agent is not actively working, so prose or tool output
/// mentioning limits while a turn is running does not trigger a false positive.
pub(crate) fn is_rate_limited(bottom: &[String]) -> bool {
    bottom.iter().any(|l| {
        l.contains("hit your limit")
            || l.contains("usage limit reached")
            || l.contains("daily limit reached")
            || l.contains("session limit reached")
            || l.contains("weekly limit reached")
            || l.contains("rate limit reached")
            || l.contains("rate limit exceeded")
            || l.contains("rate_limit_error")
            || l.contains("quota exceeded")
            || l.contains("quota reached")
            || l.contains("insufficient quota")
            || l.contains("resource_exhausted")
            || l.contains("resource exhausted")
            || l.contains("too many requests")
            || l.contains("out of credits")
            || l.contains("credit balance is too low")
    })
}

/// Detects an interactive option picker or question prompt near the bottom of the screen
/// (e.g. Claude Code's `AskUserQuestion` or `agy`'s `ask_question` UI), where the agent
/// is blocked waiting for the user to choose an option or submit an answer.
fn has_interactive_choice_prompt(bottom: &[String], spinner_active: bool) -> bool {
    if bottom.is_empty() {
        return false;
    }
    // Interactive footer hints live in the bottom few non-empty lines; ignore prose scrolled
    // higher up above an active spinner or chat reply.
    let footer_hint = bottom.iter().take(3).any(|l| {
        l.contains("enter to select")
            || l.contains("enter select")
            || l.contains("enter to confirm")
            || l.contains("enter to submit")
            || l.contains("space to select")
            || l.contains("space to toggle")
            || l.contains("↑/↓ to navigate")
            || l.contains("↑/↓ navigate")
            || l.contains("up/down to navigate")
            || l.contains("arrow keys to navigate")
            || l.contains("tab/arrow keys")
            || l.contains("submit answers")
            || (l.contains("esc skip") && l.contains("navigate"))
            || (l.contains('⚑') && l.contains("needs you"))
    });
    if footer_hint {
        return true;
    }
    if spinner_active {
        return false;
    }
    let has_numbered_cursor = bottom.iter().any(|l| {
        let t = l.trim_start();
        (t.starts_with("❯ ") || t.starts_with("> "))
            && t.chars().nth(2).is_some_and(|c| c.is_ascii_digit())
    });
    let has_nav_or_cancel = bottom.iter().any(|l| {
        l.contains("to navigate")
            || l.contains("↑/↓ navigate")
            || l.contains("esc to cancel")
            || l.contains("esc skip")
            || l.contains("select an option")
            || l.contains("choose an option")
            || l.contains("write-in")
            || (l.contains("other") && l.contains("type"))
    });
    has_numbered_cursor && has_nav_or_cancel
}

/// Detects a live built-in footer indicator for running background tasks/shells:
/// - `agy`: `accept-edits · Gemini Neon · high · 1 task(s) · /tasks`
/// - `claude`: `⏵⏵ auto mode on · 1 shell · ← 1 agent · ↓ to manage`
fn has_active_tasks_footer(bottom: &[String]) -> bool {
    bottom.iter().take(3).any(|line| {
        let agy_tasks = line.contains("task(s)")
            && line.contains("/tasks")
            && line
                .split_whitespace()
                .zip(line.split_whitespace().skip(1))
                .any(|(count, word)| {
                    word.starts_with("task(s)") && count.parse::<u32>().is_ok_and(|n| n > 0)
                });
        let claude_bg_tasks = line.contains("↓ to manage")
            && line.contains('·')
            && (line.contains("shell")
                || line.contains("task")
                || line.contains("local agent")
                || line.contains("background"));
        agy_tasks || claude_bg_tasks
    })
}

/// Detects an active Braille spinner line (used by `agy` while thinking/running tools)
/// near the bottom of the screen, above the input box.
fn has_active_spinner(screen: &[String]) -> bool {
    screen
        .iter()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(16)
        .any(|line| {
            let mut chars = line.trim_start().chars();
            matches!(chars.next(), Some(c) if ('\u{2801}'..='\u{28FF}').contains(&c))
                && chars.next() == Some(' ')
        })
}

/// Normalizes a reasoning effort string to its canonical lowercase token.
fn normalize_effort(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "low" => Some("low"),
        "medium" | "med" => Some("medium"),
        "high" => Some("high"),
        "xhigh" | "extra high" | "extra-high" => Some("xhigh"),
        "max" => Some("max"),
        _ => None,
    }
}

/// Strips a trailing ` (Low|Medium|High|XHigh|Max)` suffix from a model display name.
fn strip_effort_suffix(model: &str) -> Option<(&str, &'static str)> {
    let trimmed = model.trim();
    let open = trimmed.rfind(" (")?;
    let rest = trimmed.get(open + 2..)?;
    let inner = rest.strip_suffix(')')?;
    let effort = normalize_effort(inner)?;
    let name = trimmed[..open].trim();
    (!name.is_empty()).then_some((name, effort))
}

fn strip_leading_block_glyphs(line: &str) -> &str {
    line.trim_start_matches(|c: char| c.is_whitespace() || ('\u{2580}'..='\u{259F}').contains(&c))
        .trim_end()
}

/// Formats a raw Claude model identifier (e.g. `claude-opus-5-6`, `claude-haiku-4-5-20251001`)
/// into a concise human-readable display name (`Opus 5.6`, `Haiku 4.5`).
pub fn format_claude_model_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let (core, bracket_suffix) = match trimmed.find('[') {
        Some(idx) if trimmed.ends_with(']') => (trimmed[..idx].trim_end_matches('-'), Some(&trimmed[idx..])),
        _ => (trimmed, None),
    };

    let lower = core.to_ascii_lowercase();
    let alias = match lower.as_str() {
        "opus" => Some("Opus"),
        "sonnet" => Some("Sonnet"),
        "haiku" => Some("Haiku"),
        _ => None,
    };
    if let Some(name) = alias {
        return match bracket_suffix {
            Some(s) => format!("{name} {s}"),
            None => name.to_owned(),
        };
    }

    let Some(rest) = lower.strip_prefix("claude-") else {
        return trimmed.to_owned();
    };
    let mut parts: Vec<&str> = rest.split('-').filter(|p| !p.is_empty()).collect();
    if parts
        .last()
        .is_some_and(|p| p.len() == 8 && p.bytes().all(|b| b.is_ascii_digit()))
    {
        parts.pop();
    }

    let family_title = |s: &str| -> Option<&'static str> {
        match s {
            "opus" => Some("Opus"),
            "sonnet" => Some("Sonnet"),
            "haiku" => Some("Haiku"),
            _ => None,
        }
    };

    let formatted = match parts.as_slice() {
        // claude-opus-5-6, claude-sonnet-4-6, claude-haiku-4-5
        [fam, major, minor]
            if family_title(fam).is_some()
                && major.bytes().all(|b| b.is_ascii_digit())
                && minor.bytes().all(|b| b.is_ascii_digit()) =>
        {
            format!("{} {major}.{minor}", family_title(fam).unwrap_or(fam))
        }
        // claude-opus-4
        [fam, major]
            if family_title(fam).is_some() && major.bytes().all(|b| b.is_ascii_digit()) =>
        {
            format!("{} {major}", family_title(fam).unwrap_or(fam))
        }
        // claude-3-5-sonnet, claude-3-7-sonnet
        [major, minor, fam]
            if family_title(fam).is_some()
                && major.bytes().all(|b| b.is_ascii_digit())
                && minor.bytes().all(|b| b.is_ascii_digit()) =>
        {
            format!("{} {major}.{minor}", family_title(fam).unwrap_or(fam))
        }
        // claude-3-opus
        [major, fam]
            if family_title(fam).is_some() && major.bytes().all(|b| b.is_ascii_digit()) =>
        {
            format!("{} {major}", family_title(fam).unwrap_or(fam))
        }
        _ => return trimmed.to_owned(),
    };

    match bracket_suffix {
        Some(s) => format!("{formatted} {s}"),
        None => formatted,
    }
}

/// Passively parses an agent's native terminal UI (startup banner, native footer, mode line)
/// without requiring any custom `statusLine` configuration.
pub fn parse_native_screen(kind: AgentKind, screen: &[String]) -> Option<AgentStatusLine> {
    match kind {
        AgentKind::Claude => parse_claude_native_screen(screen),
        AgentKind::Agy => parse_agy_native_screen(screen),
        AgentKind::Opencode => opencode::parse_screen(screen),
    }
}

fn parse_claude_native_screen(screen: &[String]) -> Option<AgentStatusLine> {
    let mut info = AgentStatusLine::default();

    // 1. Startup banner: `▝▜██████▀  Opus 5.6 with medium effort · Claude Team`
    for line in screen {
        let stripped = strip_leading_block_glyphs(line);
        let Some((left, right)) = stripped.split_once('·') else {
            continue;
        };
        let left = left.trim();
        let right_lower = right.to_ascii_lowercase();
        if !(right_lower.contains("claude")
            || right_lower.contains("api")
            || right_lower.contains("bedrock")
            || right_lower.contains("vertex")
            || right_lower.contains("foundry"))
        {
            continue;
        }
        if let Some((model_part, effort_part)) = parse_model_with_effort(left) {
            info.model = Some(model_part.to_owned());
            info.effort = Some(effort_part.to_owned());
            break;
        }
        if is_claude_model_prefix(left) {
            info.model = Some(left.to_owned());
            break;
        }
    }

    // 2. Native bottom mode line.
    info.cycle_mode = claude_footer_mode(screen).map(str::to_owned);

    has_any_telemetry(&info).then_some(info)
}

/// The mode in Claude's footer (`⏵⏵ auto mode on (shift+tab to cycle)`), or `None` while
/// something such as a permission prompt hides it. The line has to start with the mode, so
/// output that only mentions one does not count.
pub fn claude_footer_mode(screen: &[String]) -> Option<&'static str> {
    screen
        .iter()
        .rev()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .take(12)
        .find_map(|line| {
            // Vim mode puts its own indicator first: `-- INSERT -- ⏵⏵ auto mode on`.
            let line = match line.strip_prefix("-- ") {
                Some(vim) => vim.split_once(" -- ")?.1.trim_start(),
                None => line,
            };
            let label = line
                .strip_prefix("⏵⏵")
                .or_else(|| line.strip_prefix('⏸'))?
                .trim_start();
            [
                ("manual mode on", "manual"),
                ("accept edits on", "accept-edits"),
                ("plan mode on", "plan"),
                ("auto mode on", "auto"),
                ("don't ask on", "dont-ask"),
                ("bypass permissions on", "bypass"),
            ]
            .into_iter()
            .find_map(|(text, mode)| label.starts_with(text).then_some(mode))
        })
}

/// The `cycle_mode` for a `permission_mode` from a Claude hook payload.
pub fn claude_hook_mode(permission_mode: &str) -> Option<&'static str> {
    match permission_mode {
        "default" => Some("manual"),
        "acceptEdits" => Some("accept-edits"),
        "plan" => Some("plan"),
        "auto" => Some("auto"),
        "dontAsk" => Some("dont-ask"),
        "bypassPermissions" => Some("bypass"),
        _ => None,
    }
}

fn parse_model_with_effort(s: &str) -> Option<(&str, &'static str)> {
    let lower = s.to_ascii_lowercase();
    let idx = lower.rfind(" with ")?;
    let after = s[idx + " with ".len()..].trim();
    let effort_raw = after
        .strip_suffix(" effort")
        .or_else(|| after.strip_suffix(" Effort"))?
        .trim();
    let effort = normalize_effort(effort_raw)?;
    let model = s[..idx].trim();
    (!model.is_empty()).then_some((model, effort))
}

fn is_claude_model_prefix(s: &str) -> bool {
    let first = s.split_whitespace().next().unwrap_or("");
    matches!(
        first.to_ascii_lowercase().as_str(),
        "opus" | "sonnet" | "haiku" | "claude"
    )
}

fn parse_agy_native_screen(screen: &[String]) -> Option<AgentStatusLine> {
    let mut info = AgentStatusLine::default();

    // 1. Native live bottom footer:
    //    `? for shortcuts                                accept-edits · Gemini Neon · high`
    for line in screen
        .iter()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(6)
    {
        if !line.contains('·') {
            continue;
        }
        let candidate = line
            .rsplit("  ")
            .find(|seg| seg.contains('·'))
            .unwrap_or(line)
            .trim();
        let parts: Vec<&str> = candidate
            .split('·')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let Some((effort_idx, effort)) = parts
            .iter()
            .enumerate()
            .skip(1)
            .find_map(|(idx, part)| normalize_effort(part).map(|e| (idx, e)))
        else {
            continue;
        };
        let raw_model = parts[effort_idx - 1];
        let model = strip_effort_suffix(raw_model)
            .map(|(m, _)| m)
            .unwrap_or(raw_model);
        if model.is_empty() {
            continue;
        }
        info.model = Some(model.to_owned());
        info.effort = Some(effort.to_owned());
        if effort_idx >= 2 && !parts[effort_idx - 2].contains("shortcuts") {
            info.cycle_mode = Some(parts[effort_idx - 2].to_owned());
        }
        return Some(info);
    }

    // 2. Native startup banner (shown even if `--settings` hides the footer):
    //    `Antigravity CLI 1.6.2` followed within a few lines by `Gemini Hydrogen (Medium)`.
    if let Some(banner_idx) = screen.iter().position(|l| l.contains("Antigravity CLI")) {
        for line in screen.iter().skip(banner_idx + 1).take(5) {
            let stripped = strip_leading_block_glyphs(line);
            if let Some((model, effort)) = strip_effort_suffix(stripped) {
                info.model = Some(model.to_owned());
                info.effort = Some(effort.to_owned());
                break;
            }
        }
    }

    has_any_telemetry(&info).then_some(info)
}

fn has_any_telemetry(info: &AgentStatusLine) -> bool {
    info.model.is_some() || info.effort.is_some() || info.cycle_mode.is_some()
}

/// Cached read-only metadata observed from agent state files on disk, avoiding repeated I/O.
#[derive(Debug, Default)]
pub struct NativeMetaCache {
    last_pid: Option<i32>,
    last_checked: Option<Instant>,
    jsonl_path: Option<PathBuf>,
    jsonl_len: u64,
    jsonl_modified: Option<SystemTime>,
    jsonl_meta: Option<(Option<String>, Option<String>)>,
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
        AgentKind::Claude => read_claude_native_meta(home, pid, cmdline, cache),
        AgentKind::Agy => read_agy_native_meta(home, cmdline),
        AgentKind::Opencode => None,
    };
    cache.last_result = result.clone();
    result
}

fn encode_claude_project_dir(cwd: &str) -> String {
    cwd.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

fn read_claude_native_meta(
    home: Option<&Path>,
    pid: i32,
    cmdline: &[u8],
    cache: &mut NativeMetaCache,
) -> Option<NativeDiskMeta> {
    let mut info = AgentStatusLine::default();
    let mut from_live_session = false;

    // 1. Live per-PID session transcript (`~/.claude/sessions/<pid>.json` -> `.jsonl`).
    if let Some(home) = home
        && let Some((model, effort)) = read_claude_session_jsonl(home, pid, cache)
        && (model.is_some() || effort.is_some())
    {
        info.model = model;
        info.effort = effort;
        from_live_session = true;
    }

    // 2. CLI flags (`--model`, `--effort`) for anything still missing.
    let (flag_model, flag_effort) = parse_cmdline_model_effort(cmdline);
    if info.model.is_none()
        && let Some(raw) = flag_model
    {
        let formatted = format_claude_model_id(&raw);
        if !formatted.is_empty() {
            info.model = Some(formatted);
        }
    }
    if info.effort.is_none() {
        info.effort = flag_effort;
    }

    // 3. Read-only `~/.claude/settings.json` fallback (`model`, `effortLevel`).
    if (info.model.is_none() || info.effort.is_none())
        && let Some(home) = home
        && let Ok(raw) = std::fs::read_to_string(home.join(".claude/settings.json"))
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
    {
        if info.model.is_none()
            && let Some(m) = val.get("model").and_then(serde_json::Value::as_str)
        {
            let formatted = format_claude_model_id(m);
            if !formatted.is_empty() {
                info.model = Some(formatted);
            }
        }
        if info.effort.is_none()
            && let Some(e) = val
                .get("effortLevel")
                .and_then(serde_json::Value::as_str)
                .and_then(normalize_effort)
        {
            info.effort = Some(e.to_owned());
        }
    }

    has_any_telemetry(&info).then_some(NativeDiskMeta {
        info,
        from_live_session,
    })
}

/// Reads a live Claude Code session ID from `~/.claude/sessions/{pid}.json`, returning it
/// only when its transcript JSONL exists on disk (so unsaved empty sessions are not stored)
/// and the ID passes [`trm_proto::is_valid_agent_session_id`].
pub fn read_claude_live_session_id(home: &Path, pid: i32) -> Option<String> {
    let (session_id, jsonl_path) = claude_session_jsonl_path(home, pid)?;
    trm_proto::is_valid_agent_session_id(&session_id).then_some(())?;
    jsonl_path.is_file().then_some(session_id)
}

fn claude_session_jsonl_path(home: &Path, pid: i32) -> Option<(String, PathBuf)> {
    let session_file = home.join(format!(".claude/sessions/{pid}.json"));
    let raw = std::fs::read_to_string(&session_file).ok()?;
    let session_val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let session_id = session_val.get("sessionId")?.as_str()?;
    let cwd = session_val.get("cwd")?.as_str()?;
    if session_id.is_empty() || cwd.is_empty() {
        return None;
    }

    let encoded = encode_claude_project_dir(cwd);
    let jsonl_path = home
        .join(".claude/projects")
        .join(encoded)
        .join(format!("{session_id}.jsonl"));
    Some((session_id.to_owned(), jsonl_path))
}

fn read_claude_session_jsonl(
    home: &Path,
    pid: i32,
    cache: &mut NativeMetaCache,
) -> Option<(Option<String>, Option<String>)> {
    let (_, jsonl_path) = claude_session_jsonl_path(home, pid)?;
    let meta = std::fs::metadata(&jsonl_path).ok()?;
    let len = meta.len();
    let modified = meta.modified().ok();

    if cache.jsonl_path.as_ref() == Some(&jsonl_path)
        && cache.jsonl_len == len
        && cache.jsonl_modified == modified
    {
        return cache.jsonl_meta.clone();
    }

    let parsed = parse_claude_jsonl_tail(&jsonl_path, len);
    cache.jsonl_path = Some(jsonl_path);
    cache.jsonl_len = len;
    cache.jsonl_modified = modified;
    cache.jsonl_meta = parsed.clone();
    parsed
}

fn parse_claude_jsonl_tail(path: &Path, len: u64) -> Option<(Option<String>, Option<String>)> {
    let mut file = File::open(path).ok()?;
    let start = len.saturating_sub(CLAUDE_JSONL_TAIL_BYTES);
    if start > 0 {
        file.seek(SeekFrom::Start(start)).ok()?;
    }
    let mut buf = Vec::with_capacity((len - start) as usize);
    file.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);

    let mut model: Option<String> = None;
    let mut effort: Option<String> = None;

    for line in text.lines().rev() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        if model.is_none() {
            let raw_model = val
                .get("message")
                .and_then(|m| m.get("model"))
                .and_then(serde_json::Value::as_str)
                .or_else(|| val.get("requestedModel").and_then(serde_json::Value::as_str));
            if let Some(m) = raw_model {
                let formatted = format_claude_model_id(m);
                if !formatted.is_empty() {
                    model = Some(formatted);
                }
            }
        }
        if effort.is_none() {
            let raw_effort = val
                .get("perTurnEffort")
                .and_then(serde_json::Value::as_str)
                .or_else(|| val.get("effort").and_then(serde_json::Value::as_str))
                .or_else(|| {
                    val.get("output_config")
                        .and_then(|c| c.get("effort"))
                        .and_then(serde_json::Value::as_str)
                })
                .or_else(|| {
                    val.get("message")
                        .and_then(|m| m.get("output_config"))
                        .and_then(|c| c.get("effort"))
                        .and_then(serde_json::Value::as_str)
                });
            if let Some(e) = raw_effort.and_then(normalize_effort) {
                effort = Some(e.to_owned());
            }
        }
        if model.is_some() && effort.is_some() {
            break;
        }
    }

    (model.is_some() || effort.is_some()).then_some((model, effort))
}

fn read_agy_native_meta(home: Option<&Path>, cmdline: &[u8]) -> Option<NativeDiskMeta> {
    let mut info = AgentStatusLine::default();
    let (flag_model, flag_effort) = parse_cmdline_model_effort(cmdline);
    if let Some(raw) = flag_model {
        apply_agy_model_string(&mut info, &raw);
    }
    if info.effort.is_none() {
        info.effort = flag_effort;
    }

    if (info.model.is_none() || info.effort.is_none())
        && let Some(home) = home
        && let Ok(raw) = std::fs::read_to_string(home.join(".gemini/antigravity-cli/settings.json"))
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
        && let Some(m) = val.get("model").and_then(serde_json::Value::as_str)
    {
        apply_agy_model_string(&mut info, m);
    }

    has_any_telemetry(&info).then_some(NativeDiskMeta {
        info,
        from_live_session: false,
    })
}

fn apply_agy_model_string(info: &mut AgentStatusLine, raw: &str) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Some((model, effort)) = strip_effort_suffix(trimmed) {
        if info.model.is_none() {
            info.model = Some(model.to_owned());
        }
        if info.effort.is_none() {
            info.effort = Some(effort.to_owned());
        }
    } else if info.model.is_none() {
        info.model = Some(trimmed.to_owned());
    }
}

fn parse_cmdline_model_effort(cmdline: &[u8]) -> (Option<String>, Option<String>) {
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

/// Maps an agent lifecycle hook event name (Claude Code hooks, `agy` status-line state or the
/// OpenCode plugin) to an agent kind and status.
pub fn hook_status(event: &str) -> Option<(AgentKind, AgentStatus)> {
    match event {
        "UserPromptSubmit" | "PostToolUse" | "PostToolUseFailure" | "PermissionDenied" => {
            Some((AgentKind::Claude, AgentStatus::Working))
        }
        "PermissionRequest" | "AskUserQuestion" => {
            Some((AgentKind::Claude, AgentStatus::WaitingApproval))
        }
        "Stop" | "StopFailure" => Some((AgentKind::Claude, AgentStatus::Idle)),
        "agy:working" | "agy:tool_use" => Some((AgentKind::Agy, AgentStatus::Working)),
        "agy:waiting_approval" => Some((AgentKind::Agy, AgentStatus::WaitingApproval)),
        "agy:idle" => Some((AgentKind::Agy, AgentStatus::Idle)),
        "opencode:working" => Some((AgentKind::Opencode, AgentStatus::Working)),
        "opencode:waiting_approval" => {
            Some((AgentKind::Opencode, AgentStatus::WaitingApproval))
        }
        "opencode:idle" => Some((AgentKind::Opencode, AgentStatus::Idle)),
        _ => None,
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

fn statusline_command(trm_exe: &Path, agent: &str, existing_statusline: Option<&str>) -> String {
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

fn shell_quote(s: &str) -> String {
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

/// Inline `--settings` JSON instructing Claude Code to report lifecycle hooks and status line
/// telemetry to `trm`, while preserving any existing `statusLine.command` via `--wrap`.
pub fn claude_hooks_settings(trm_exe: &Path, existing_statusline: Option<&str>) -> String {
    let trm = json_escape(&shell_quote(&trm_exe.to_string_lossy()));
    let entry = |event: &str| {
        format!(r#"[{{"hooks":[{{"type":"command","command":"{trm} hook {event} --stdin"}}]}}]"#)
    };
    let matched_entry = |matcher: &str, event: &str| {
        let matcher = json_escape(matcher);
        format!(
            r#"[{{"matcher":"{matcher}","hooks":[{{"type":"command","command":"{trm} hook {event} --stdin"}}]}}]"#
        )
    };
    let sl = json_escape(&statusline_command(trm_exe, "claude", existing_statusline));
    format!(
        r#"{{"hooks":{{"UserPromptSubmit":{},"PreToolUse":{},"PostToolUse":{},"PostToolUseFailure":{},"PermissionRequest":{},"PermissionDenied":{},"Notification":{},"Stop":{},"StopFailure":{}}},"statusLine":{{"type":"command","command":"{sl}"}}}}"#,
        entry("UserPromptSubmit"),
        matched_entry("AskUserQuestion", "AskUserQuestion"),
        entry("PostToolUse"),
        entry("PostToolUseFailure"),
        entry("PermissionRequest"),
        entry("PermissionDenied"),
        matched_entry("permission_prompt|elicitation_dialog", "PermissionRequest"),
        entry("Stop"),
        entry("StopFailure"),
    )
}

/// Inline `--settings` JSON instructing `agy` to report status line telemetry to `trm`,
/// while preserving any existing `statusLine.command` via `--wrap` (or keeping `agy`'s
/// built-in footer visible via `stack_with_default` when no custom status line is set).
pub fn agy_statusline_settings(trm_exe: &Path, existing_statusline: Option<&str>) -> String {
    let sl = json_escape(&statusline_command(trm_exe, "agy", existing_statusline));
    if existing_statusline
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
    {
        format!(r#"{{"statusLine":{{"type":"command","command":"{sl}"}}}}"#)
    } else {
        format!(
            r#"{{"statusLine":{{"type":"command","command":"{sl}","stack_with_default":true}}}}"#
        )
    }
}

fn json_escape(s: &str) -> String {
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

/// Authoritative lifecycle state last reported by an agent hook or status-line callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HookState {
    kind: AgentKind,
    status: AgentStatus,
}

/// Turns what is observed on each poll into the events to announce.
#[derive(Debug, Default)]
pub struct Tracker {
    current: Option<(AgentKind, AgentStatus)>,
    hook: Option<HookState>,
    contradicted_since: Option<Instant>,
}

impl Tracker {
    pub fn current(&self) -> Option<(AgentKind, AgentStatus)> {
        self.current
    }

    /// Applies an authoritative lifecycle hook event.
    pub fn apply_hook(&mut self, event: &str) -> Option<(AgentKind, AgentStatus)> {
        let (kind, status) = hook_status(event)?;
        let prev_hook = self.hook;
        self.hook = Some(HookState { kind, status });
        self.contradicted_since = None;

        // `agy` reports `tool_use` without `tool_confirmation_pending` while `ask_question`
        // is open on screen. When repeated `agy:tool_use`/`agy:working` updates arrive while
        // the screen has promoted the pane to `WaitingApproval`, keep `WaitingApproval` until
        // the hook itself transitions or the screen clears the prompt.
        if kind == AgentKind::Agy
            && prev_hook == Some(HookState { kind, status })
            && self.current == Some((AgentKind::Agy, AgentStatus::WaitingApproval))
        {
            return None;
        }

        let state = (kind, status);
        if self.current == Some(state) {
            None
        } else {
            self.current = Some(state);
            Some(state)
        }
    }

    /// `None` means no agent is running in the pane. Returns the event to announce, if the
    /// state changed.
    pub fn observe(
        &mut self,
        seen: Option<(AgentKind, AgentStatus)>,
    ) -> Option<(AgentKind, AgentStatus)> {
        let Some(next) = seen else {
            self.hook = None;
            self.contradicted_since = None;
            if let Some((kind, _)) = self.current.take() {
                return Some((kind, AgentStatus::Done));
            }
            return None;
        };

        if let Some(hook) = self.hook
            && hook.kind == next.0
        {
            return match hook.kind {
                AgentKind::Claude => self.observe_claude_with_hook(hook.status, next.1),
                AgentKind::Agy => self.observe_agy_with_hook(hook.status, next.1),
                // The plugin reads OpenCode's own state, so the screen never overrules it.
                AgentKind::Opencode => self.transition((AgentKind::Opencode, hook.status)),
            };
        }

        if self.current == Some(next) {
            None
        } else {
            self.current = Some(next);
            Some(next)
        }
    }

    fn observe_claude_with_hook(
        &mut self,
        hook_status: AgentStatus,
        screen_status: AgentStatus,
    ) -> Option<(AgentKind, AgentStatus)> {
        // Interactive prompts on screen (e.g. `AskUserQuestion`, trust dialog, or MCP
        // elicitation when no hook fired) promote immediately instead of waiting 5 seconds.
        if screen_status == AgentStatus::WaitingApproval && hook_status != AgentStatus::WaitingApproval
        {
            self.contradicted_since = None;
            return self.transition((AgentKind::Claude, AgentStatus::WaitingApproval));
        }

        // Quota/rate-limit banners on screen promote immediately (e.g. after `StopFailure`).
        if screen_status == AgentStatus::RateLimited && hook_status != AgentStatus::RateLimited {
            self.contradicted_since = None;
            return self.transition((AgentKind::Claude, AgentStatus::RateLimited));
        }

        // If the screen had promoted to `WaitingApproval` and the prompt just closed while
        // the hook state is still `Working`/`Idle`, reconcile back immediately.
        if screen_status == hook_status {
            self.contradicted_since = None;
            return self.transition((AgentKind::Claude, hook_status));
        }

        let next = (AgentKind::Claude, screen_status);
        if self.current == Some(next) {
            self.contradicted_since = None;
            return None;
        }
        let since = *self.contradicted_since.get_or_insert_with(Instant::now);
        if since.elapsed() < HOOK_STALE_CORRECTION {
            return None;
        }
        self.hook = None;
        self.contradicted_since = None;
        self.current = Some(next);
        Some(next)
    }

    fn observe_agy_with_hook(
        &mut self,
        hook_status: AgentStatus,
        screen_status: AgentStatus,
    ) -> Option<(AgentKind, AgentStatus)> {
        // Explicit `tool_confirmation_pending` / `reviewing` is authoritative.
        if hook_status == AgentStatus::WaitingApproval {
            self.contradicted_since = None;
            return self.transition((AgentKind::Agy, AgentStatus::WaitingApproval));
        }

        // Interactive screen prompts (e.g. `ask_question`, where `agy` emits `tool_use`
        // without `tool_confirmation_pending`) promote immediately to `WaitingApproval`.
        if screen_status == AgentStatus::WaitingApproval {
            self.contradicted_since = None;
            return self.transition((AgentKind::Agy, AgentStatus::WaitingApproval));
        }

        // Quota/rate-limit banners on screen promote immediately.
        if screen_status == AgentStatus::RateLimited {
            self.contradicted_since = None;
            return self.transition((AgentKind::Agy, AgentStatus::RateLimited));
        }

        // Authoritative `Working` (including background commands with `task_count > 0` or
        // running subagents, where no spinner is shown on screen) must never be downgraded
        // to `Idle` by screen polling.
        if hook_status == AgentStatus::Working {
            self.contradicted_since = None;
            return self.transition((AgentKind::Agy, AgentStatus::Working));
        }

        // Hook says `Idle`. If screen agrees, reconcile cleanly. If screen shows `Working`
        // continuously for `HOOK_STALE_CORRECTION` (e.g. user ran `/statusline off`), drop
        // the stale hook and fall back to screen classification.
        if screen_status == AgentStatus::Working {
            let since = *self.contradicted_since.get_or_insert_with(Instant::now);
            if since.elapsed() < HOOK_STALE_CORRECTION {
                return self.transition((AgentKind::Agy, AgentStatus::Idle));
            }
            self.hook = None;
            self.contradicted_since = None;
            return self.transition((AgentKind::Agy, AgentStatus::Working));
        }

        self.contradicted_since = None;
        self.transition((AgentKind::Agy, AgentStatus::Idle))
    }

    fn transition(&mut self, next: (AgentKind, AgentStatus)) -> Option<(AgentKind, AgentStatus)> {
        if self.current == Some(next) {
            None
        } else {
            self.current = Some(next);
            Some(next)
        }
    }
}

/// Discovers the models available to `kind` on the daemon host.
///
/// For `agy`, runs `agy models` and parses `<id>\t<label>` lines. For `claude`, returns the
/// canonical CLI aliases plus any models configured in `~/.claude/settings.json`. For
/// `opencode`, runs `opencode models`.
pub fn list_agent_models(kind: AgentKind) -> Vec<AgentModelInfo> {
    match kind {
        AgentKind::Agy => detect_agy_models(),
        AgentKind::Claude => detect_claude_models(),
        AgentKind::Opencode => opencode::detect_models(),
    }
}

fn detect_agy_models() -> Vec<AgentModelInfo> {
    let output = Command::new("agy")
        .arg("models")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match output {
        Ok(out) if out.status.success() => parse_agy_models(&String::from_utf8_lossy(&out.stdout)),
        _ => Vec::new(),
    }
}

/// Parses `agy models` stdout (`<id>\t<label>` per line, ignoring status lines).
pub fn parse_agy_models(stdout: &str) -> Vec<AgentModelInfo> {
    let mut models = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        let Some((id, label)) = trimmed.split_once('\t') else {
            continue;
        };
        let id = id.trim();
        let label = label.trim();
        if id.is_empty() || id.contains(' ') {
            continue;
        }
        models.push(AgentModelInfo {
            id: id.to_owned(),
            label: if label.is_empty() {
                id.to_owned()
            } else {
                label.to_owned()
            },
        });
    }
    models
}

fn detect_claude_models() -> Vec<AgentModelInfo> {
    let mut models = vec![
        AgentModelInfo {
            id: "sonnet".to_owned(),
            label: "Sonnet".to_owned(),
        },
        AgentModelInfo {
            id: "opus".to_owned(),
            label: "Opus".to_owned(),
        },
        AgentModelInfo {
            id: "haiku".to_owned(),
            label: "Haiku".to_owned(),
        },
    ];
    if let Ok(home) = std::env::var("HOME") {
        let path = PathBuf::from(home).join(".claude").join("settings.json");
        if let Ok(text) = std::fs::read_to_string(path) {
            merge_claude_settings_models(&text, &mut models);
        }
    }
    models
}

fn merge_claude_settings_models(json: &str, out: &mut Vec<AgentModelInfo>) {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return;
    };
    let mut push_unique = |id: &str| {
        let id = id.trim();
        if id.is_empty() || out.iter().any(|m| m.id == id) {
            return;
        }
        out.push(AgentModelInfo {
            id: id.to_owned(),
            label: id.to_owned(),
        });
    };
    if let Some(model) = value.get("model").and_then(|v| v.as_str()) {
        push_unique(model);
    }
    if let Some(list) = value.get("availableModels").and_then(|v| v.as_array()) {
        for item in list.iter().filter_map(|v| v.as_str()) {
            push_unique(item);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_agy_models_skips_status_lines_and_keeps_id_and_label() {
        let out = "Fetching available models...\n\ngemini-4-neon-high\tGemini Neon (High)\nclaude-sonnet-5-5-medium\tClaude Sonnet 5.5 (Medium)\n";
        let models = parse_agy_models(out);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gemini-4-neon-high");
        assert_eq!(models[0].label, "Gemini Neon (High)");
        assert_eq!(models[1].id, "claude-sonnet-5-5-medium");
    }

    #[test]
    fn merge_claude_settings_models_adds_unique_configured_models() {
        let mut models = vec![AgentModelInfo {
            id: "sonnet".to_owned(),
            label: "Sonnet".to_owned(),
        }];
        merge_claude_settings_models(
            r#"{"model": "claude-opus-4-6", "availableModels": ["sonnet", "claude-sonnet-4-6"]}"#,
            &mut models,
        );
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["sonnet", "claude-opus-4-6", "claude-sonnet-4-6"]);
    }

    fn screen(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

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
    fn classifies_the_screen() {
        assert_eq!(classify(&screen("> hello")), AgentStatus::Idle);
        assert_eq!(
            classify(&screen("✻ Thinking… (12s · esc to interrupt)")),
            AgentStatus::Working
        );
        assert_eq!(
            classify(&screen(
                "● Ran 2 commands\n⣻ Running command...\n────────\n>\n────────"
            )),
            AgentStatus::Working
        );
        assert_eq!(
            classify(&screen(
                "● Explored 1 file\n⣷ Reading file...\n────────\n>\n────────\n? for shortcuts   accept-edits · Gemini Hydrogen · high"
            )),
            AgentStatus::Working
        );
        assert_eq!(
            classify(&screen("● Done.\n────────\n>\n────────")),
            AgentStatus::Idle
        );
        assert_eq!(
            classify(&screen(
                "Do you want to proceed?\n❯ 1. Yes\n  2. No\nesc to interrupt"
            )),
            AgentStatus::WaitingApproval
        );
        assert_eq!(
            classify(&screen("Run rm -rf build? (y/n)")),
            AgentStatus::WaitingApproval
        );
        // Asking something without offering a yes/no is just text.
        assert_eq!(
            classify(&screen("Do you want to know more?")),
            AgentStatus::Idle
        );
        // Interactive option picker (e.g. Claude AskUserQuestion / agy ask_question).
        assert_eq!(
            classify(&screen(
                "Which approach do you prefer?\n❯ 1. Keep current protocol\n  2. Add new enum variant\n  3. Type something.\nEnter to select · ↑/↓ to navigate · Esc to cancel"
            )),
            AgentStatus::WaitingApproval
        );
        assert_eq!(
            classify(&screen(
                "Select features to enable:\n> [x] Caching\n  [ ] Logging\nSpace to toggle · Enter to confirm"
            )),
            AgentStatus::WaitingApproval
        );
        assert_eq!(
            classify(&screen(
                "Pick a target:\n> 1. Debug\n  2. Release\nEsc to cancel"
            )),
            AgentStatus::WaitingApproval
        );
        // Numbered cursor menu with a custom "Other (type ...)" option and no footer.
        assert_eq!(
            classify(&screen(
                "Choose a branch strategy:\n❯ 1. Direct to main\n  2. Feature branch\n  3. Other (type your own)"
            )),
            AgentStatus::WaitingApproval
        );
        // Ready-to-submit multi-question summary.
        assert_eq!(
            classify(&screen(
                "Ready to submit your answers?\n❯ 1. Submit answers\n  2. Cancel"
            )),
            AgentStatus::WaitingApproval
        );
        // Real agy `ask_question` UI captured via `trm read`.
        assert_eq!(
            classify(&screen(
                "Question\n────────────────────────────────────────\n\nQuestion 1/1: Pick an option:\n\n> 1. (Recommended) First option\n  2. Second option\n  3. Third option\n  4. Write-in...\n\n  ↑/↓ Navigate · enter Select · esc Skip"
            )),
            AgentStatus::WaitingApproval
        );
        // Mentioning "esc to cancel" earlier in prose must not keep the pane Working.
        assert_eq!(
            classify(&screen(
                "The heuristic checks for esc to cancel in the footer.\nline 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\n● Done.\n────────\n>\n────────"
            )),
            AgentStatus::Idle
        );
        // Mentioning permission text earlier in scrollback while actively working must stay Working.
        assert_eq!(
            classify(&screen(
                "Earlier I mentioned do you want to approve (y/n) and 1. yes.\nline 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8\n⣻ Working...\n────────\n>\n────────"
            )),
            AgentStatus::Working
        );
        // Mentioning interactive footer hints above an active spinner must stay Working.
        assert_eq!(
            classify(&screen(
                "Hint matched: ↑/↓ Navigate · enter Select · esc Skip\n> follow-up message\n⣻ Working...\n└ Tip: Start your message with ! to run a shell command.\n────────\n>\n────────"
            )),
            AgentStatus::Working
        );
        // Prose discussing permission markers inline right above an idle prompt must stay Idle.
        assert_eq!(
            classify(&screen(
                "The old binary scans for approve / do you want to + (y/n) / 1. yes in scrollback.\n────────\n>\n────────"
            )),
            AgentStatus::Idle
        );
        // Real agy background task footer (`1 task(s) · /tasks`) without a spinner must be Working.
        assert_eq!(
            classify(&screen(
                "● [13:10:03] cargo test running\n────────\n>\n────────\n? for shortcuts   accept-edits · Gemini Neon · high · 1 task(s) · /tasks"
            )),
            AgentStatus::Working
        );
        // Real Claude Code background shell footer (`· 1 shell · ← 1 agent · ↓ to manage`) must be Working.
        assert_eq!(
            classify(&screen(
                "────────\n❯\n────────\n  ⏵⏵ auto mode on · 1 shell · ← 1 agent · ↓ to manage"
            )),
            AgentStatus::Working
        );
        // Idle Claude Code footer (`· ← 1 agent`, no `↓ to manage`) must stay Idle.
        assert_eq!(
            classify(&screen(
                "────────\n❯\n────────\n  ⏸ manual mode on · ? for shortcuts · ← 1 agent"
            )),
            AgentStatus::Idle
        );
        // Real agy command permission dialog (`Requesting permission for:` / `Run this command?`).
        assert_eq!(
            classify(&screen(
                "Command\n────────\nRequesting permission for:\necho hi\nRun this command?\n> 1. Yes, run command\n  2. No, cancel"
            )),
            AgentStatus::WaitingApproval
        );
        // Real agy footer needs-you badge (`⚑ 1 needs you`).
        assert_eq!(
            classify(&screen(
                "────────\n>\n────────\naccept-edits · Gemini Neon · high · ⚑ 1 needs you · alt+[ agents"
            )),
            AgentStatus::WaitingApproval
        );
        // Active spinner pushed above the bottom 8 lines by a multi-line prompt/tip must stay Working.
        assert_eq!(
            classify(&screen(
                "⣷ Running command... 4s\n└ Tip: Press ctrl+o to expand.\n────────\n> line 1\n  line 2\n  line 3\n  line 4\n  line 5\n  line 6\n────────\n? for shortcuts   accept-edits · Gemini Neon · high"
            )),
            AgentStatus::Working
        );
    }

    #[test]
    fn tracker_agy_hooks_preserve_working_across_idle_screen_and_promote_ask_question() {
        let mut tracker = Tracker::default();

        // Startup idle hook.
        assert_eq!(
            tracker.apply_hook("agy:idle"),
            Some((AgentKind::Agy, AgentStatus::Idle))
        );
        // Agent starts working (e.g. running a background command with no spinner on screen).
        assert_eq!(
            tracker.apply_hook("agy:working"),
            Some((AgentKind::Agy, AgentStatus::Working))
        );
        // Polling an idle-looking screen must NOT downgrade authoritative Agy Working to Idle.
        assert_eq!(tracker.observe(Some((AgentKind::Agy, AgentStatus::Idle))), None);
        assert_eq!(tracker.current(), Some((AgentKind::Agy, AgentStatus::Working)));

        // `ask_question` reports `agy:tool_use` while screen shows interactive picker.
        assert_eq!(tracker.apply_hook("agy:tool_use"), None);
        assert_eq!(
            tracker.observe(Some((AgentKind::Agy, AgentStatus::WaitingApproval))),
            Some((AgentKind::Agy, AgentStatus::WaitingApproval))
        );
        // Repeated `agy:tool_use` updates while navigating the picker must NOT flicker back.
        assert_eq!(tracker.apply_hook("agy:tool_use"), None);
        assert_eq!(
            tracker.current(),
            Some((AgentKind::Agy, AgentStatus::WaitingApproval))
        );
        // Once the picker closes, screen observation reconciles back to Working.
        assert_eq!(
            tracker.observe(Some((AgentKind::Agy, AgentStatus::Working))),
            Some((AgentKind::Agy, AgentStatus::Working))
        );

        // Explicit `tool_confirmation_pending` stays WaitingApproval even on an idle screen.
        assert_eq!(
            tracker.apply_hook("agy:waiting_approval"),
            Some((AgentKind::Agy, AgentStatus::WaitingApproval))
        );
        assert_eq!(tracker.observe(Some((AgentKind::Agy, AgentStatus::Idle))), None);

        // Turn completes cleanly to Idle, then Done on exit.
        assert_eq!(
            tracker.apply_hook("agy:idle"),
            Some((AgentKind::Agy, AgentStatus::Idle))
        );
        assert_eq!(tracker.observe(None), Some((AgentKind::Agy, AgentStatus::Done)));
    }

    #[test]
    fn tracker_claude_hooks_cover_failures_and_promote_ask_question_immediately() {
        let mut tracker = Tracker::default();
        assert_eq!(
            tracker.apply_hook("UserPromptSubmit"),
            Some((AgentKind::Claude, AgentStatus::Working))
        );
        assert_eq!(
            tracker.apply_hook("PermissionRequest"),
            Some((AgentKind::Claude, AgentStatus::WaitingApproval))
        );
        // Failed tool or denied permission clears WaitingApproval back to Working.
        assert_eq!(
            tracker.apply_hook("PostToolUseFailure"),
            Some((AgentKind::Claude, AgentStatus::Working))
        );
        // Interactive screen prompt promotes immediately without waiting for stale timeout.
        assert_eq!(
            tracker.observe(Some((AgentKind::Claude, AgentStatus::WaitingApproval))),
            Some((AgentKind::Claude, AgentStatus::WaitingApproval))
        );
        // Once the screen prompt closes, reconciles back to Working immediately.
        assert_eq!(
            tracker.observe(Some((AgentKind::Claude, AgentStatus::Working))),
            Some((AgentKind::Claude, AgentStatus::Working))
        );
        // API error ending the turn via StopFailure transitions cleanly to Idle.
        assert_eq!(
            tracker.apply_hook("StopFailure"),
            Some((AgentKind::Claude, AgentStatus::Idle))
        );
    }

    #[test]
    fn claude_hooks_settings_includes_failure_and_ask_hooks() -> Result<(), serde_json::Error> {
        let json = claude_hooks_settings(Path::new("/usr/local/bin/trm"), None);
        let val: serde_json::Value = serde_json::from_str(&json)?;
        let hooks = &val["hooks"];
        for key in [
            "UserPromptSubmit",
            "PreToolUse",
            "PostToolUse",
            "PostToolUseFailure",
            "PermissionRequest",
            "PermissionDenied",
            "Notification",
            "Stop",
            "StopFailure",
        ] {
            assert!(hooks.get(key).is_some(), "missing hook {key}");
        }
        Ok(())
    }

    #[test]
    fn agy_statusline_settings_stacks_default_only_when_unwrapped() {
        let trm = Path::new("/usr/local/bin/trm");
        let unwrapped = agy_statusline_settings(trm, None);
        assert!(unwrapped.contains(r#""stack_with_default":true"#));
        let wrapped = agy_statusline_settings(trm, Some("~/.gemini/antigravity-cli/sl.sh"));
        assert!(!wrapped.contains("stack_with_default"));
        assert!(wrapped.contains("--wrap"));
    }

    #[test]
    fn tracker_reports_only_changes_and_ends_with_done() {
        let mut tracker = Tracker::default();
        let working = Some((AgentKind::Claude, AgentStatus::Working));
        assert_eq!(tracker.observe(None), None);
        assert_eq!(tracker.observe(working), working);
        assert_eq!(tracker.observe(working), None);
        let waiting = Some((AgentKind::Claude, AgentStatus::WaitingApproval));
        assert_eq!(tracker.observe(waiting), waiting);
        assert_eq!(
            tracker.observe(None),
            Some((AgentKind::Claude, AgentStatus::Done))
        );
        assert_eq!(tracker.observe(None), None);
        assert_eq!(tracker.current(), None);
    }

    #[test]
    fn formats_claude_model_ids() {
        assert_eq!(format_claude_model_id("claude-opus-5-6"), "Opus 5.6");
        assert_eq!(format_claude_model_id("claude-sonnet-4-6"), "Sonnet 4.6");
        assert_eq!(
            format_claude_model_id("claude-haiku-4-5-20251001"),
            "Haiku 4.5"
        );
        assert_eq!(
            format_claude_model_id("claude-3-5-sonnet-20241022"),
            "Sonnet 3.5"
        );
        assert_eq!(
            format_claude_model_id("claude-opus-4-6[1m]"),
            "Opus 4.6 [1m]"
        );
        assert_eq!(format_claude_model_id("opus"), "Opus");
    }

    #[test]
    fn parses_claude_native_banner_and_mode_without_statusline() -> Result<(), String> {
        let lines = screen(
            " ▐▛███▛█   Claude Code v2.1.355\n\
             ▝▜██████▀  Opus 5.6 with medium effort · Claude Team\n\
             \x20▝▝   ▝▝   ~/code/trm\n\
             ❯ Try \"write a test\"\n\
             \x20 ⏵⏵ auto mode on (shift+tab to cycle)",
        );
        let parsed = parse_native_screen(AgentKind::Claude, &lines)
            .ok_or("should parse Claude banner")?;
        assert_eq!(parsed.model.as_deref(), Some("Opus 5.6"));
        assert_eq!(parsed.effort.as_deref(), Some("medium"));
        assert_eq!(parsed.cycle_mode.as_deref(), Some("auto"));
        Ok(())
    }

    #[test]
    fn parses_agy_native_footer_and_banner_without_statusline() -> Result<(), String> {
        let footer_lines = screen(
            "────────────────────────────────────────\n\
             > Accept-edits mode: file edits auto-approved\n\
             ────────────────────────────────────────\n\
             ? for shortcuts                                accept-edits · Gemini Neon · high",
        );
        let parsed = parse_native_screen(AgentKind::Agy, &footer_lines)
            .ok_or("should parse AGY footer")?;
        assert_eq!(parsed.model.as_deref(), Some("Gemini Neon"));
        assert_eq!(parsed.effort.as_deref(), Some("high"));
        assert_eq!(parsed.cycle_mode.as_deref(), Some("accept-edits"));

        let footer_with_tasks = screen(
            "? for shortcuts   accept-edits · Gemini Neon · high · 1 task(s) · /tasks",
        );
        let parsed = parse_native_screen(AgentKind::Agy, &footer_with_tasks)
            .ok_or("should parse AGY footer with task indicator")?;
        assert_eq!(parsed.model.as_deref(), Some("Gemini Neon"));
        assert_eq!(parsed.effort.as_deref(), Some("high"));
        assert_eq!(parsed.cycle_mode.as_deref(), Some("accept-edits"));

        let banner_only = screen(
            "      ▄▀▀▄        Antigravity CLI 1.6.2\n\
             \x20    ▀▀▀▀▀▀       user@example.com (Google AI Pro)\n\
             \x20    ▀▀▀▀▀▀▀▀      Gemini Hydrogen (Medium)\n\
             \x20  ▄▀▀    ▀▀▄     ~/code/trm",
        );
        let parsed = parse_native_screen(AgentKind::Agy, &banner_only)
            .ok_or("should parse AGY banner")?;
        assert_eq!(parsed.model.as_deref(), Some("Gemini Hydrogen"));
        assert_eq!(parsed.effort.as_deref(), Some("medium"));
        Ok(())
    }

    #[test]
    fn reads_claude_live_session_jsonl_and_updates_on_model_switch()
    -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let pid = 42424;
        let cwd = "/home/user/code/trm";
        let session_id = "sess-1234";

        let sessions_dir = home.path().join(".claude/sessions");
        std::fs::create_dir_all(&sessions_dir)?;
        std::fs::write(
            sessions_dir.join(format!("{pid}.json")),
            format!(r#"{{"pid":{pid},"sessionId":"{session_id}","cwd":"{cwd}"}}"#),
        )?;

        let proj_dir = home.path().join(".claude/projects/-home-user-code-trm");
        std::fs::create_dir_all(&proj_dir)?;
        // Before the transcript JSONL exists on disk, live session ID is not reported yet.
        assert_eq!(read_claude_live_session_id(home.path(), pid), None);

        let jsonl = proj_dir.join(format!("{session_id}.jsonl"));
        std::fs::write(
            &jsonl,
            r#"{"type":"assistant","effort":"medium","message":{"model":"claude-opus-5-6"}}"#,
        )?;
        assert_eq!(
            read_claude_live_session_id(home.path(), pid).as_deref(),
            Some(session_id)
        );

        let mut cache = NativeMetaCache::default();
        let first = read_native_meta(
            AgentKind::Claude,
            pid,
            b"claude\0",
            Some(home.path()),
            &mut cache,
        )
        .ok_or("first read")?;
        assert!(first.from_live_session);
        assert_eq!(first.info.model.as_deref(), Some("Opus 5.6"));
        assert_eq!(first.info.effort.as_deref(), Some("medium"));

        // Append a turn with a new model and effort, and force a fresh check by clearing timer.
        std::fs::write(
            &jsonl,
            concat!(
                r#"{"type":"assistant","effort":"medium","message":{"model":"claude-opus-5-6"}}"#,
                "\n",
                r#"{"type":"api-request-blob","requestedModel":"claude-sonnet-4-6","output_config":{"effort":"high"}}"#,
                "\n"
            ),
        )?;
        cache.last_checked = None;

        let second = read_native_meta(
            AgentKind::Claude,
            pid,
            b"claude\0",
            Some(home.path()),
            &mut cache,
        )
        .ok_or("second read")?;
        assert!(second.from_live_session);
        assert_eq!(second.info.model.as_deref(), Some("Sonnet 4.6"));
        assert_eq!(second.info.effort.as_deref(), Some("high"));
        Ok(())
    }

    #[test]
    fn reads_agy_settings_fallback_and_cmdline_flags() -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let agy_dir = home.path().join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&agy_dir)?;
        std::fs::write(
            agy_dir.join("settings.json"),
            r#"{"model":"Gemini Neon (High)"}"#,
        )?;

        let mut cache = NativeMetaCache::default();
        let meta = read_native_meta(
            AgentKind::Agy,
            100,
            b"agy\0",
            Some(home.path()),
            &mut cache,
        )
        .ok_or("agy settings fallback")?;
        assert!(!meta.from_live_session);
        assert_eq!(meta.info.model.as_deref(), Some("Gemini Neon"));
        assert_eq!(meta.info.effort.as_deref(), Some("high"));

        let mut cache2 = NativeMetaCache::default();
        let flag_meta = read_native_meta(
            AgentKind::Agy,
            101,
            b"agy\0--model\0Gemini Hydrogen (Low)\0",
            Some(home.path()),
            &mut cache2,
        )
        .ok_or("agy flag override")?;
        assert_eq!(flag_meta.info.model.as_deref(), Some("Gemini Hydrogen"));
        assert_eq!(flag_meta.info.effort.as_deref(), Some("low"));
        Ok(())
    }

    #[test]
    fn reads_every_claude_footer_mode_and_ignores_mentions() {
        let mode = |text: &str| {
            let lines: Vec<String> = text.lines().map(str::to_owned).collect();
            claude_footer_mode(&lines)
        };
        assert_eq!(mode("❯\n  ⏸ manual mode on"), Some("manual"));
        assert_eq!(mode("  ⏵⏵ accept edits on (shift+tab to cycle)"), Some("accept-edits"));
        assert_eq!(mode("  ⏸ plan mode on (shift+tab to cycle)"), Some("plan"));
        assert_eq!(mode("  ⏵⏵ don't ask on"), Some("dont-ask"));
        assert_eq!(mode("  ⏵⏵ bypass permissions on"), Some("bypass"));
        assert_eq!(mode("  -- INSERT -- ⏵⏵ auto mode on"), Some("auto"));
        // Subagents are listed under the footer.
        assert_eq!(
            mode("  ⏵⏵ auto mode on · ↓ to manage\n\n  ● main\n  ◯ explorer  Reading"),
            Some("auto")
        );
        assert_eq!(mode("⏺ The footer shows ⏵⏵ auto mode on\n❯"), None);
        assert_eq!(mode("⏺ Turn plan mode on first\n❯"), None);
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

        // Banner beats generic settings fallback.
        let initial = merge_native_status_line(None, Some(banner), Some(settings_fallback.clone()))
            .ok_or("initial")?;
        assert_eq!(initial.model.as_deref(), Some("Opus 5.6"));
        assert_eq!(initial.effort.as_deref(), Some("medium"));

        // After scrolling banner off screen, existing model+effort stay intact.
        let scrolled =
            merge_native_status_line(Some(&initial), None, Some(settings_fallback))
                .ok_or("keep")?;
        assert_eq!(scrolled.model.as_deref(), Some("Opus 5.6"));
        assert_eq!(scrolled.effort.as_deref(), Some("medium"));

        // Live session JSONL supersedes the old banner.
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

    #[test]
    fn classifies_rate_limit_banners_only_when_not_working() {
        let limited = [
            "You've hit your limit · resets 5pm".to_owned(),
            ">".to_owned(),
        ];
        assert_eq!(classify(&limited), AgentStatus::RateLimited);

        let quota = ["Error: RESOURCE_EXHAUSTED: quota exceeded".to_owned()];
        assert_eq!(classify(&quota), AgentStatus::RateLimited);

        let working_mentions_limit = [
            "Fixing rate limit exceeded handling".to_owned(),
            "esc to interrupt".to_owned(),
        ];
        assert_eq!(classify(&working_mentions_limit), AgentStatus::Working);
    }

    #[test]
    fn claude_and_agy_hooks_promote_rate_limited_from_screen() {
        let mut claude = Tracker::default();
        assert_eq!(
            claude.apply_hook("StopFailure"),
            Some((AgentKind::Claude, AgentStatus::Idle))
        );
        assert_eq!(
            claude.observe(Some((AgentKind::Claude, AgentStatus::RateLimited))),
            Some((AgentKind::Claude, AgentStatus::RateLimited))
        );
        assert_eq!(
            claude.observe(Some((AgentKind::Claude, AgentStatus::Idle))),
            Some((AgentKind::Claude, AgentStatus::Idle))
        );

        let mut agy = Tracker::default();
        assert_eq!(
            agy.apply_hook("agy:working"),
            Some((AgentKind::Agy, AgentStatus::Working))
        );
        assert_eq!(
            agy.observe(Some((AgentKind::Agy, AgentStatus::RateLimited))),
            Some((AgentKind::Agy, AgentStatus::RateLimited))
        );
        assert_eq!(
            agy.observe(Some((AgentKind::Agy, AgentStatus::Idle))),
            Some((AgentKind::Agy, AgentStatus::Working))
        );
    }
}
