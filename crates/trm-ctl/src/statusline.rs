//! Implements `trm statusline`: parses status-line JSON from `claude`, `agy` or `opencode`,
//! forwards model/effort/cycle-mode telemetry to `trm-daemon`, and optionally wraps the
//! user's existing command so their terminal status line remains unchanged.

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

    let info = parse_status_line(&input, agent.as_deref(), fallback_effort.as_deref());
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
        Some("opencode") => "OpenCode",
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

    let cycle_mode = str_at(&value, &["cycle_mode"]).map(str::to_owned);

    AgentStatusLine {
        model: Some(model),
        effort,
        cycle_mode,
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
            "effort": {"level": "high"}
        }"#;
        let info = parse_status_line(json, Some("claude"), Some("low"));
        assert_eq!(info.model.as_deref(), Some("Opus 4.6"));
        assert_eq!(info.effort.as_deref(), Some("high"));
    }

    #[test]
    fn parses_agy_model_effort_suffix_and_cycle_mode() {
        let json = r#"{
            "model": {"display_name": "Gemini Helium (Medium)"},
            "cycle_mode": "accept-edits"
        }"#;
        let info = parse_status_line(json, Some("agy"), Some("low"));
        assert_eq!(info.model.as_deref(), Some("Gemini Helium"));
        assert_eq!(info.effort.as_deref(), Some("medium"));
        assert_eq!(info.cycle_mode.as_deref(), Some("accept-edits"));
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
