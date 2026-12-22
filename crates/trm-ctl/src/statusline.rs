//! Implements `trm statusline`: parses status-line JSON from `claude` or `agy`,
//! enriches it with local git state (matching the original `statusline.sh` scripts),
//! forwards it to `trm-daemon`, and optionally wraps the original command so the
//! terminal's own status line remains unchanged for side-by-side comparison.

use std::{
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc::sync_channel,
    thread,
    time::Duration,
};

use serde_json::Value;
use trm_proto::{AgentStatusLine, ClientMessage, SessionId};

use crate::{Conn, socket_path};

pub fn run(socket_arg: Option<PathBuf>, agent: Option<String>, wrap: Option<String>) {
    let mut raw = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut raw);
    let input = String::from_utf8_lossy(&raw);

    if agent.as_deref() == Some("agy")
        && let Some(event) = parse_agy_hook_event(&input)
    {
        send_hook_event(socket_arg.clone(), event);
    }

    let fallback_effort = match agent.as_deref() {
        Some("claude") => read_claude_effort_fallback(),
        Some("agy") => Some("medium".to_owned()),
        _ => None,
    };

    let mut info = parse_status_line(&input, agent.as_deref(), fallback_effort.as_deref());
    fill_git_info(&mut info);
    send_status_line(socket_arg, info);

    if let Some(cmd) = wrap.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        run_wrapped(cmd, &raw);
    }
}

/// Derives a lifecycle hook event for `agy` from the JSON state payload piped to `statusLine`.
pub fn parse_agy_hook_event(input: &str) -> Option<&'static str> {
    let value: Value = serde_json::from_str(input).ok()?;
    if value
        .get("tool_confirmation_pending")
        .and_then(Value::as_bool)
        == Some(true)
    {
        return Some("agy:waiting_approval");
    }

    let state = value
        .get("agent_state")
        .and_then(Value::as_str)
        .map(str::trim);
    match state {
        Some("reviewing") => return Some("agy:waiting_approval"),
        Some("tool_use") => return Some("agy:tool_use"),
        Some("working" | "thinking") => return Some("agy:working"),
        _ => {}
    }

    let has_running_tasks = value
        .get("task_count")
        .and_then(Value::as_u64)
        .is_some_and(|n| n > 0);
    let has_running_subagents = value
        .get("subagents")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter().any(|s| {
                s.get("status")
                    .and_then(Value::as_str)
                    .is_some_and(|st| st.eq_ignore_ascii_case("running"))
            })
        });
    let has_pending_input = value
        .get("pending_input_count")
        .and_then(Value::as_u64)
        .is_some_and(|n| n > 0);
    if has_running_tasks || has_running_subagents || has_pending_input {
        return Some("agy:working");
    }

    match state {
        Some("idle" | "error" | "authenticating" | "initializing") => Some("agy:idle"),
        _ => None,
    }
}

pub fn parse_status_line(
    input: &str,
    agent: Option<&str>,
    fallback_effort: Option<&str>,
) -> AgentStatusLine {
    let value: Value = serde_json::from_str(input).unwrap_or(Value::Null);
    let default_model = match agent {
        Some("agy") => "AGY",
        Some("claude") => "Claude",
        _ => "Agent",
    };

    let mut model = str_at(&value, &["model", "display_name"])
        .unwrap_or(default_model)
        .to_owned();
    let mut effort = str_at(&value, &["model", "effort"])
        .or_else(|| str_at(&value, &["effort", "level"]))
        .map(str::to_owned);

    if let Some((stripped, suffix_effort)) = strip_effort_suffix(&model) {
        model = stripped.to_owned();
        if effort.is_none() {
            effort = Some(suffix_effort.to_owned());
        }
    }
    if effort.is_none() {
        effort = fallback_effort.map(str::to_owned);
    }

    let context_pct = value
        .pointer("/context_window/used_percentage")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|v| v.floor().clamp(0.0, 100.0) as u8);

    let cycle_mode = str_at(&value, &["cycle_mode"]).map(str::to_owned);
    let cwd = str_at(&value, &["workspace", "current_dir"])
        .or_else(|| str_at(&value, &["cwd"]))
        .map(str::to_owned)
        .or_else(|| std::env::current_dir().ok().map(|p| p.to_string_lossy().into_owned()));

    AgentStatusLine {
        model: Some(model),
        effort,
        context_pct,
        cycle_mode,
        cwd,
        ..AgentStatusLine::default()
    }
}

fn str_at<'a>(value: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut cur = value;
    for key in path {
        cur = cur.get(*key)?;
    }
    cur.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn strip_effort_suffix(model: &str) -> Option<(&str, &'static str)> {
    let trimmed = model.trim_end();
    let open = trimmed.rfind(" (")?;
    let rest = trimmed.get(open + 2..)?;
    let inner = rest.strip_suffix(')')?;
    let normalized = match inner.to_ascii_lowercase().as_str() {
        "low" => "low",
        "medium" => "medium",
        "high" => "high",
        "xhigh" => "xhigh",
        "max" => "max",
        _ => return None,
    };
    Some((trimmed[..open].trim_end(), normalized))
}

fn read_claude_effort_fallback() -> Option<String> {
    let home = std::env::var_os("HOME")?;
    let raw = std::fs::read_to_string(Path::new(&home).join(".claude/settings.json")).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    str_at(&value, &["effortLevel"]).map(str::to_owned)
}

fn git_out(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .arg("--no-optional-locks")
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn path_basename(path: &str) -> Option<String> {
    let trimmed = path.trim_end_matches('/');
    let base = trimmed.rsplit('/').next().unwrap_or(trimmed);
    (!base.is_empty()).then(|| base.to_owned())
}

fn fill_git_info(info: &mut AgentStatusLine) {
    let Some(dir_str) = info.cwd.as_deref() else {
        return;
    };
    let dir = Path::new(dir_str);
    if !dir.is_dir() {
        return;
    }

    let url = git_out(dir, &["remote", "get-url", "origin"]);
    info.repo = if let Some(u) = url {
        let stripped = u.strip_suffix(".git").unwrap_or(&u);
        path_basename(stripped)
    } else {
        git_out(dir, &["rev-parse", "--show-toplevel"])
            .as_deref()
            .and_then(path_basename)
            .or_else(|| path_basename(dir_str))
    };

    let current_branch = git_out(dir, &["branch", "--show-current"]);
    info.branch = match &current_branch {
        Some(name) => Some(name.clone()),
        None => git_out(dir, &["rev-parse", "--short", "HEAD"]).map(|sha| format!("({sha})")),
    };

    info.dirty = git_out(dir, &["status", "--porcelain", "--untracked-files=no"]).is_some();

    if git_out(dir, &["rev-parse", "--abbrev-ref", "@{u}"]).is_some() {
        info.has_upstream = true;
        if let Some(counts) = git_out(dir, &["rev-list", "--left-right", "--count", "HEAD...@{u}"]) {
            let mut parts = counts.split_whitespace();
            info.ahead = parts.next().and_then(|s| s.parse::<u32>().ok()).filter(|&n| n > 0);
            info.behind = parts.next().and_then(|s| s.parse::<u32>().ok()).filter(|&n| n > 0);
        }
    } else {
        info.has_upstream = false;
    }

    info.stash = git_out(dir, &["stash", "list"])
        .map(|s| s.lines().count() as u32)
        .unwrap_or(0);

    let git_dir = git_out(dir, &["rev-parse", "--path-format=absolute", "--git-dir"]);
    let common_dir = git_out(dir, &["rev-parse", "--path-format=absolute", "--git-common-dir"]);
    info.worktree = match (git_dir, common_dir) {
        (Some(gd), Some(gc)) if gd != gc => git_out(dir, &["rev-parse", "--show-toplevel"])
            .as_deref()
            .and_then(path_basename),
        (Some(_), Some(_)) => Some("principal".to_owned()),
        _ => None,
    };
}

fn send_hook_event(socket_arg: Option<PathBuf>, event: &'static str) {
    send_daemon_message(socket_arg, move |session, token| ClientMessage::AgentHook {
        session,
        token,
        event: event.to_owned(),
    });
}

fn send_status_line(socket_arg: Option<PathBuf>, status_line: AgentStatusLine) {
    send_daemon_message(socket_arg, move |session, token| {
        ClientMessage::AgentStatusLine {
            session,
            token,
            status_line,
        }
    });
}

fn send_daemon_message(
    socket_arg: Option<PathBuf>,
    build: impl FnOnce(SessionId, String) -> ClientMessage,
) {
    let Some(pane_id) = std::env::var("TRM_PANE_ID")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
    else {
        return;
    };
    let Some(token) = std::env::var("TRM_SESSION_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
    else {
        return;
    };
    let Ok(socket) = socket_path(socket_arg) else {
        return;
    };
    let message = build(SessionId(pane_id), token);
    let (done_tx, done_rx) = sync_channel(1);
    thread::spawn(move || {
        if let Ok(mut conn) = Conn::open(&socket) {
            let _ = conn.send(&message);
        }
        let _ = done_tx.send(());
    });
    let _ = done_rx.recv_timeout(Duration::from_millis(800));
}

fn run_wrapped(cmd: &str, raw_stdin: &[u8]) {
    let Ok(mut child) = Command::new("sh")
        .args(["-c", cmd])
        .stdin(Stdio::piped())
        .stdout(Stdio::inherit())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(raw_stdin);
    }
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_status_line_fields() {
        let json = r#"{
            "model": {"display_name": "Opus 4.6"},
            "effort": {"level": "high"},
            "context_window": {"used_percentage": 42.9},
            "workspace": {"current_dir": "/tmp/app"}
        }"#;
        let info = parse_status_line(json, Some("claude"), Some("low"));
        assert_eq!(info.model.as_deref(), Some("Opus 4.6"));
        assert_eq!(info.effort.as_deref(), Some("high"));
        assert_eq!(info.context_pct, Some(42));
        assert_eq!(info.cwd.as_deref(), Some("/tmp/app"));
    }

    #[test]
    fn parses_agy_model_effort_suffix_and_cycle_mode() {
        let json = r#"{
            "model": {"display_name": "Gemini Helium (Medium)"},
            "cycle_mode": "accept-edits",
            "cwd": "/tmp/trm"
        }"#;
        let info = parse_status_line(json, Some("agy"), Some("low"));
        assert_eq!(info.model.as_deref(), Some("Gemini Helium"));
        assert_eq!(info.effort.as_deref(), Some("medium"));
        assert_eq!(info.cycle_mode.as_deref(), Some("accept-edits"));
        assert_eq!(info.cwd.as_deref(), Some("/tmp/trm"));
    }

    #[test]
    fn parses_agy_hook_events_across_states_and_background_tasks() {
        assert_eq!(
            parse_agy_hook_event(r#"{"agent_state":"idle"}"#),
            Some("agy:idle")
        );
        assert_eq!(
            parse_agy_hook_event(r#"{"agent_state":"working"}"#),
            Some("agy:working")
        );
        assert_eq!(
            parse_agy_hook_event(r#"{"agent_state":"thinking"}"#),
            Some("agy:working")
        );
        assert_eq!(
            parse_agy_hook_event(r#"{"agent_state":"tool_use"}"#),
            Some("agy:tool_use")
        );
        assert_eq!(
            parse_agy_hook_event(r#"{"agent_state":"reviewing"}"#),
            Some("agy:waiting_approval")
        );
        // Tool confirmation takes precedence over agent_state="tool_use".
        assert_eq!(
            parse_agy_hook_event(r#"{"agent_state":"tool_use","tool_confirmation_pending":true}"#),
            Some("agy:waiting_approval")
        );
        // Background command running after turn ended keeps the agent Working.
        assert_eq!(
            parse_agy_hook_event(r#"{"agent_state":"idle","task_count":1}"#),
            Some("agy:working")
        );
        // Running subagent keeps the agent Working; completed subagents stay Idle.
        assert_eq!(
            parse_agy_hook_event(
                r#"{"agent_state":"idle","subagents":[{"name":"r","role":"r","status":"running"}]}"#
            ),
            Some("agy:working")
        );
        assert_eq!(
            parse_agy_hook_event(
                r#"{"agent_state":"idle","subagents":[{"name":"r","role":"r","status":"completed"}]}"#
            ),
            Some("agy:idle")
        );
        // Startup / error states without active work report Idle.
        assert_eq!(
            parse_agy_hook_event(r#"{"agent_state":"authenticating"}"#),
            Some("agy:idle")
        );
        assert_eq!(parse_agy_hook_event(r#"{}"#), None);
    }
}
