//! Claude Code adapter: inline `--settings` hooks, native screen/footer parsing, read-only
//! disk/JSONL session metadata, and model discovery.

use std::{
    fs::File,
    io::{Read as _, Seek as _, SeekFrom},
    path::{Path, PathBuf},
};

use trm_proto::{AgentModelInfo, AgentStatusLine, agent::normalize_effort};

use super::{
    NativeDiskMeta, NativeMetaCache, has_any_telemetry, json_escape, parse_cmdline_model_effort,
    shell_quote, statusline_command, strip_leading_block_glyphs,
};

/// Maximum tail slice read from a Claude session JSONL transcript on each change.
const CLAUDE_JSONL_TAIL_BYTES: u64 = 128 * 1024;

/// Formats a raw Claude model identifier (e.g. `claude-opus-5-6`, `claude-haiku-4-5-20251001`)
/// into a concise human-readable display name (`Opus 5.6`, `Haiku 4.5`).
pub fn format_model_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let (core, bracket_suffix) = match trimmed.find('[') {
        Some(idx) if trimmed.ends_with(']') => {
            (trimmed[..idx].trim_end_matches('-'), Some(&trimmed[idx..]))
        }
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
        [fam, major, minor]
            if family_title(fam).is_some()
                && major.bytes().all(|b| b.is_ascii_digit())
                && minor.bytes().all(|b| b.is_ascii_digit()) =>
        {
            format!("{} {major}.{minor}", family_title(fam).unwrap_or(fam))
        }
        [fam, major]
            if family_title(fam).is_some() && major.bytes().all(|b| b.is_ascii_digit()) =>
        {
            format!("{} {major}", family_title(fam).unwrap_or(fam))
        }
        [major, minor, fam]
            if family_title(fam).is_some()
                && major.bytes().all(|b| b.is_ascii_digit())
                && minor.bytes().all(|b| b.is_ascii_digit()) =>
        {
            format!("{} {major}.{minor}", family_title(fam).unwrap_or(fam))
        }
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

pub(crate) fn parse_native_screen(screen: &[String]) -> Option<AgentStatusLine> {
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
        if is_model_prefix(left) {
            info.model = Some(left.to_owned());
            break;
        }
    }

    // 2. Native bottom mode line.
    info.cycle_mode = footer_mode(screen).map(str::to_owned);

    has_any_telemetry(&info).then_some(info)
}

/// The mode in Claude's footer (`⏵⏵ auto mode on (shift+tab to cycle)`), or `None` while
/// something such as a permission prompt hides it.
pub fn footer_mode(screen: &[String]) -> Option<&'static str> {
    screen
        .iter()
        .rev()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .take(12)
        .find_map(|line| {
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
pub fn hook_mode(permission_mode: &str) -> Option<&'static str> {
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

/// Reads the default `effortLevel` from `~/.claude/settings.json` (read-only).
pub fn read_settings_effort(home: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(home.join(".claude/settings.json")).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    val.get("effortLevel")
        .and_then(serde_json::Value::as_str)
        .and_then(normalize_effort)
        .map(str::to_owned)
}

/// The conversation the live Claude process `pid` has open, from `~/.claude/sessions/{pid}.json`.
///
/// `None` until its transcript exists, because `--resume` fails without one, and when the file is
/// a leftover of an earlier process that had the same pid.
pub fn read_live_session_id(home: &Path, pid: i32) -> Option<String> {
    let session = read_session_file(home, pid)?;
    (session.proc_start? == proc_start(pid)?
        && trm_proto::is_valid_agent_session_id(&session.id)
        && session.transcript.is_file())
    .then_some(session.id)
}

/// Start time of a process in clock ticks since boot, as `/proc/<pid>/stat` prints it.
fn proc_start(pid: i32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name, in parentheses, may contain spaces. The start time is the 20th field after it.
    let (_, fields) = stat.rsplit_once(')')?;
    fields.split_whitespace().nth(19).map(str::to_owned)
}

pub(crate) fn read_native_meta(
    home: Option<&Path>,
    pid: i32,
    cmdline: &[u8],
    cache: &mut NativeMetaCache,
) -> Option<NativeDiskMeta> {
    let mut info = AgentStatusLine::default();
    let mut from_live_session = false;

    if let Some(home) = home
        && let Some((model, effort)) = read_session_jsonl(home, pid, cache)
        && (model.is_some() || effort.is_some())
    {
        info.model = model;
        info.effort = effort;
        from_live_session = true;
    }

    let (flag_model, flag_effort) = parse_cmdline_model_effort(cmdline);
    if info.model.is_none()
        && let Some(raw) = flag_model
    {
        let formatted = format_model_id(&raw);
        if !formatted.is_empty() {
            info.model = Some(formatted);
        }
    }
    if info.effort.is_none() {
        info.effort = flag_effort;
    }

    if (info.model.is_none() || info.effort.is_none())
        && let Some(home) = home
        && let Ok(raw) = std::fs::read_to_string(home.join(".claude/settings.json"))
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
    {
        if info.model.is_none()
            && let Some(m) = val.get("model").and_then(serde_json::Value::as_str)
        {
            let formatted = format_model_id(m);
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

/// Inline `--settings` JSON instructing Claude Code to report lifecycle hooks and status line
/// telemetry to `trm`, while preserving any existing `statusLine.command` via `--wrap`.
pub fn hooks_settings(trm_exe: &Path, existing_statusline: Option<&str>) -> String {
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
        r#"{{"hooks":{{"SessionStart":{},"UserPromptSubmit":{},"PreToolUse":{},"PostToolUse":{},"PostToolUseFailure":{},"PermissionRequest":{},"PermissionDenied":{},"Notification":{},"Stop":{},"StopFailure":{}}},"statusLine":{{"type":"command","command":"{sl}"}}}}"#,
        entry("SessionStart"),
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

pub(crate) fn detect_models() -> Vec<AgentModelInfo> {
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
            merge_settings_models(&text, &mut models);
        }
    }
    models
}

fn merge_settings_models(json: &str, out: &mut Vec<AgentModelInfo>) {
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

fn is_model_prefix(s: &str) -> bool {
    let first = s.split_whitespace().next().unwrap_or("");
    matches!(
        first.to_ascii_lowercase().as_str(),
        "opus" | "sonnet" | "haiku" | "claude"
    )
}

pub(crate) fn transcript_path(home: &Path, cwd: &str, session_id: &str) -> PathBuf {
    home.join(".claude/projects")
        .join(encode_project_dir(cwd))
        .join(format!("{session_id}.jsonl"))
}

pub(crate) fn live_transcript_path(home: &Path, pid: i32) -> Option<PathBuf> {
    let session = read_session_file(home, pid)?;
    (session.proc_start? == proc_start(pid)?
        && trm_proto::is_valid_agent_session_id(&session.id))
    .then_some(session.transcript)
}

fn encode_project_dir(cwd: &str) -> String {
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

/// What Claude writes about a running process in `~/.claude/sessions/{pid}.json`.
struct SessionFile {
    id: String,
    proc_start: Option<String>,
    transcript: PathBuf,
}

/// Maximum byte size accepted when reading `~/.claude/sessions/{pid}.json`.
const MAX_SESSION_FILE_BYTES: u64 = 64 * 1024;

fn read_session_file(home: &Path, pid: i32) -> Option<SessionFile> {
    let sessions_dir = home.join(".claude/sessions");
    let session_file = sessions_dir.join(format!("{pid}.json"));
    let file = super::transcript::open_confined_regular_file(&sessions_dir, &session_file)?;
    let mut buf = Vec::new();
    file.take(MAX_SESSION_FILE_BYTES)
        .read_to_end(&mut buf)
        .ok()?;
    let raw = String::from_utf8(buf).ok()?;
    let session_val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let session_id = session_val.get("sessionId")?.as_str()?;
    let cwd = session_val.get("cwd")?.as_str()?;
    if !trm_proto::is_valid_agent_session_id(session_id) || cwd.is_empty() {
        return None;
    }
    let encoded = encode_project_dir(cwd);
    let transcript = home
        .join(".claude/projects")
        .join(encoded)
        .join(format!("{session_id}.jsonl"));
    Some(SessionFile {
        id: session_id.to_owned(),
        proc_start: session_val
            .get("procStart")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        transcript,
    })
}

fn read_session_jsonl(
    home: &Path,
    pid: i32,
    cache: &mut NativeMetaCache,
) -> Option<(Option<String>, Option<String>)> {
    let jsonl_path = read_session_file(home, pid)?.transcript;
    let meta = std::fs::metadata(&jsonl_path).ok()?;
    let len = meta.len();
    let modified = meta.modified().ok();

    if cache.jsonl_path.as_ref() == Some(&jsonl_path)
        && cache.jsonl_len == len
        && cache.jsonl_modified == modified
    {
        return cache.jsonl_meta.clone();
    }

    let parsed = parse_jsonl_tail(&jsonl_path, len);
    cache.jsonl_path = Some(jsonl_path);
    cache.jsonl_len = len;
    cache.jsonl_modified = modified;
    cache.jsonl_meta = parsed.clone();
    parsed
}

fn parse_jsonl_tail(path: &Path, len: u64) -> Option<(Option<String>, Option<String>)> {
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
                let formatted = format_model_id(m);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{NativeMetaCache, read_native_meta};
    use trm_proto::AgentKind;

    fn screen(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn merge_claude_settings_models_adds_unique_configured_models() {
        let mut models = vec![AgentModelInfo {
            id: "sonnet".to_owned(),
            label: "Sonnet".to_owned(),
        }];
        merge_settings_models(
            r#"{"model": "claude-opus-4-6", "availableModels": ["sonnet", "claude-sonnet-4-6"]}"#,
            &mut models,
        );
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["sonnet", "claude-opus-4-6", "claude-sonnet-4-6"]);
    }

    #[test]
    fn claude_hooks_settings_includes_failure_and_ask_hooks() -> Result<(), serde_json::Error> {
        let json = hooks_settings(Path::new("/usr/local/bin/trm"), None);
        let val: serde_json::Value = serde_json::from_str(&json)?;
        let hooks = &val["hooks"];
        for key in [
            "SessionStart",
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
    fn formats_claude_model_ids() {
        assert_eq!(format_model_id("claude-opus-5-6"), "Opus 5.6");
        assert_eq!(format_model_id("claude-sonnet-4-6"), "Sonnet 4.6");
        assert_eq!(format_model_id("claude-haiku-4-5-20251001"), "Haiku 4.5");
        assert_eq!(format_model_id("claude-3-5-sonnet-20241022"), "Sonnet 3.5");
        assert_eq!(format_model_id("claude-opus-4-6[1m]"), "Opus 4.6 [1m]");
        assert_eq!(format_model_id("opus"), "Opus");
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
        let parsed = parse_native_screen(&lines).ok_or("should parse Claude banner")?;
        assert_eq!(parsed.model.as_deref(), Some("Opus 5.6"));
        assert_eq!(parsed.effort.as_deref(), Some("medium"));
        assert_eq!(parsed.cycle_mode.as_deref(), Some("auto"));
        Ok(())
    }

    #[test]
    fn reads_every_claude_footer_mode_and_ignores_mentions() {
        let mode = |text: &str| {
            let lines: Vec<String> = text.lines().map(str::to_owned).collect();
            footer_mode(&lines)
        };
        assert_eq!(mode("❯\n  ⏸ manual mode on"), Some("manual"));
        assert_eq!(
            mode("  ⏵⏵ accept edits on (shift+tab to cycle)"),
            Some("accept-edits")
        );
        assert_eq!(mode("  ⏸ plan mode on (shift+tab to cycle)"), Some("plan"));
        assert_eq!(mode("  ⏵⏵ don't ask on"), Some("dont-ask"));
        assert_eq!(mode("  ⏵⏵ bypass permissions on"), Some("bypass"));
        assert_eq!(mode("  -- INSERT -- ⏵⏵ auto mode on"), Some("auto"));
        assert_eq!(
            mode("  ⏵⏵ auto mode on · ↓ to manage\n\n  ● main\n  ◯ explorer  Reading"),
            Some("auto")
        );
        assert_eq!(mode("⏺ The footer shows ⏵⏵ auto mode on\n❯"), None);
        assert_eq!(mode("⏺ Turn plan mode on first\n❯"), None);
    }

    #[test]
    fn live_session_id_needs_its_transcript_and_the_same_process()
    -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let pid = i32::try_from(std::process::id())?;
        let start = proc_start(pid).ok_or("own start time")?;
        let sessions_dir = home.path().join(".claude/sessions");
        std::fs::create_dir_all(&sessions_dir)?;
        let write = |start: &str| {
            std::fs::write(
                sessions_dir.join(format!("{pid}.json")),
                format!(r#"{{"sessionId":"sess-1","cwd":"/work/app","procStart":"{start}"}}"#),
            )
        };
        write(&start)?;
        assert_eq!(read_live_session_id(home.path(), pid), None);

        let project = home.path().join(".claude/projects/-work-app");
        std::fs::create_dir_all(&project)?;
        std::fs::write(project.join("sess-1.jsonl"), "{}")?;
        assert_eq!(
            read_live_session_id(home.path(), pid).as_deref(),
            Some("sess-1")
        );

        write("1")?;
        assert_eq!(read_live_session_id(home.path(), pid), None);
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
        let jsonl = proj_dir.join(format!("{session_id}.jsonl"));
        std::fs::write(
            &jsonl,
            r#"{"type":"assistant","effort":"medium","message":{"model":"claude-opus-5-6"}}"#,
        )?;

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

        std::fs::write(
            &jsonl,
            concat!(
                r#"{"type":"assistant","effort":"medium","message":{"model":"claude-opus-5-6"}}"#,
                "\n",
                r#"{"type":"api-request-blob","requestedModel":"claude-sonnet-4-6","output_config":{"effort":"high"}}"#,
                "\n"
            ),
        )?;
        cache.reset();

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
}
