//! Implements `trm statusline`: parses status-line JSON from `claude`, `agy` or `opencode`,
//! forwards model/effort/cycle-mode telemetry and plan limits to `trm-daemon`, and optionally
//! wraps the user's existing command so their terminal status line remains unchanged.

use std::{
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc::sync_channel,
    thread,
    time::Duration,
};

use serde_json::Value;
use trm_proto::{
    AgentStatusLine, ClientMessage, SessionId, UsageGroup, UsageWindow, UsageWindowKind,
    is_valid_agent_session_id,
};

use crate::{Conn, socket_path};

pub fn run(socket_arg: Option<PathBuf>, agent: Option<String>, wrap: Option<String>) {
    let mut raw = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut raw);
    let input = String::from_utf8_lossy(&raw);
    let value: Value = serde_json::from_str(&input).unwrap_or(Value::Null);

    if agent.as_deref() == Some("agy")
        && let Some(event) = parse_agy_hook_event_value(&value)
    {
        send_hook_event(socket_arg.clone(), event);
    }

    let fallback_effort = match agent.as_deref() {
        Some("claude") => read_claude_effort_fallback(),
        Some("agy") => Some("medium".to_owned()),
        _ => None,
    };

    let info = parse_status_line_value(&value, agent.as_deref(), fallback_effort.as_deref());
    let session_id = parse_session_id_value(&value);
    let usage = match agent.as_deref() {
        Some("agy") => parse_agy_quota(&value),
        _ => Vec::new(),
    };
    if info.is_some() || session_id.is_some() || !usage.is_empty() {
        send_status_line(socket_arg, info, session_id, usage);
    }

    if let Some(cmd) = wrap.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        run_wrapped(cmd, &raw);
    }
}

/// Derives a lifecycle hook event for `agy` from the JSON state payload piped to `statusLine`.
fn parse_agy_hook_event_value(value: &Value) -> Option<&'static str> {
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

fn parse_status_line_value(
    value: &Value,
    agent: Option<&str>,
    fallback_effort: Option<&str>,
) -> Option<AgentStatusLine> {
    let raw_model = str_at(value, &["model", "display_name"]);
    let raw_effort = str_at(value, &["model", "effort"]).or_else(|| str_at(value, &["effort", "level"]));
    let cycle_mode = str_at(value, &["cycle_mode"]).map(str::to_owned);
    if raw_model.is_none() && raw_effort.is_none() && cycle_mode.is_none() {
        return None;
    }

    let default_model = match agent {
        Some("agy") => "AGY",
        Some("opencode") => "OpenCode",
        Some("claude") => "Claude",
        _ => "Agent",
    };

    let mut model = raw_model.unwrap_or(default_model).to_owned();
    let mut effort = raw_effort.map(str::to_owned);

    if let Some((stripped, suffix_effort)) = strip_effort_suffix(&model) {
        model = stripped.to_owned();
        if effort.is_none() {
            effort = Some(suffix_effort.to_owned());
        }
    }
    if effort.is_none() {
        effort = fallback_effort.map(str::to_owned);
    }

    Some(AgentStatusLine {
        model: Some(model),
        effort,
        cycle_mode,
    })
}

/// Extracts a validated agent conversation/session ID from status-line JSON.
/// `claude`, `agy` and `opencode` send `session_id`; `agy` also sends `conversation_id`.
fn parse_session_id_value(value: &Value) -> Option<String> {
    str_at(value, &["session_id"])
        .filter(|id| is_valid_agent_session_id(id))
        .or_else(|| str_at(value, &["conversation_id"]).filter(|id| is_valid_agent_session_id(id)))
        .map(str::to_owned)
}

/// Reads the plan limits in `quota`, an object of buckets named `<models>-5h` or
/// `<models>-weekly`. It is `null` until `agy` has asked its server.
fn parse_agy_quota(value: &Value) -> Vec<UsageGroup> {
    let Some(buckets) = value.get("quota").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut groups: Vec<(&str, Vec<UsageWindow>)> = Vec::new();
    for (kind, suffix) in [
        (UsageWindowKind::Session, "-5h"),
        (UsageWindowKind::Week, "-weekly"),
    ] {
        for (id, bucket) in buckets {
            let Some(models) = id.strip_suffix(suffix) else {
                continue;
            };
            if bucket.get("disabled").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let Some(fraction) = bucket.get("remaining_fraction").and_then(Value::as_f64) else {
                continue;
            };
            let window = UsageWindow {
                kind,
                remaining_percent: (fraction.clamp(0.0, 1.0) * 100.0).round() as u8,
                resets_at: bucket
                    .get("reset_time")
                    .and_then(Value::as_str)
                    .and_then(|time| time.parse::<jiff::Timestamp>().ok())
                    .map(jiff::Timestamp::as_second),
            };
            match groups.iter_mut().find(|(name, _)| *name == models) {
                Some((_, windows)) => windows.push(window),
                None => groups.push((models, vec![window])),
            }
        }
    }
    // agy's own models are the main group.
    groups.sort_by_key(|(models, _)| *models != "gemini");
    groups
        .into_iter()
        .map(|(models, windows)| UsageGroup {
            name: match models {
                "gemini" => "Gemini",
                "3p" => "Claude and GPT",
                other => other,
            }
            .to_owned(),
            windows,
        })
        .collect()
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

fn send_status_line(
    socket_arg: Option<PathBuf>,
    status_line: Option<AgentStatusLine>,
    session_id: Option<String>,
    usage: Vec<UsageGroup>,
) {
    send_daemon_message(socket_arg, move |session, token| {
        ClientMessage::AgentStatusLine {
            session,
            token,
            status_line,
            session_id,
            usage,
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

    fn parse_status_line(
        input: &str,
        agent: Option<&str>,
        fallback_effort: Option<&str>,
    ) -> Option<AgentStatusLine> {
        let value: Value = serde_json::from_str(input).unwrap_or(Value::Null);
        parse_status_line_value(&value, agent, fallback_effort)
    }

    fn parse_agy_hook_event(input: &str) -> Option<&'static str> {
        let value: Value = serde_json::from_str(input).ok()?;
        parse_agy_hook_event_value(&value)
    }

    fn parse_session_id(input: &str) -> Option<String> {
        let value: Value = serde_json::from_str(input).ok()?;
        parse_session_id_value(&value)
    }

    #[test]
    fn parses_claude_status_line_fields() {
        let json = r#"{
            "model": {"display_name": "Opus 4.6"},
            "effort": {"level": "high"}
        }"#;
        let info = parse_status_line(json, Some("claude"), Some("low"));
        assert_eq!(
            info,
            Some(AgentStatusLine {
                model: Some("Opus 4.6".to_owned()),
                effort: Some("high".to_owned()),
                cycle_mode: None,
            })
        );
    }

    #[test]
    fn parses_agy_model_effort_suffix_and_cycle_mode() {
        let json = r#"{
            "model": {"display_name": "Gemini Helium (Medium)"},
            "cycle_mode": "accept-edits"
        }"#;
        let info = parse_status_line(json, Some("agy"), Some("low"));
        assert_eq!(
            info,
            Some(AgentStatusLine {
                model: Some("Gemini Helium".to_owned()),
                effort: Some("medium".to_owned()),
                cycle_mode: Some("accept-edits".to_owned()),
            })
        );
    }

    #[test]
    fn parses_agy_quota_with_its_own_models_first() -> Result<(), Box<dyn std::error::Error>> {
        // As sent by agy 1.6.4.
        let value: Value = serde_json::from_str(
            r#"{"quota":{
                "3p-5h":{"remaining_fraction":1},
                "3p-weekly":{"remaining_fraction":0.2154428,"reset_time":"2026-12-24T10:32:08Z","reset_in_seconds":7264},
                "gemini-5h":{"remaining_fraction":0.9992461,"reset_time":"2026-12-24T12:58:07Z","reset_in_seconds":16023},
                "gemini-weekly":{"remaining_fraction":0.33707732,"reset_time":"2026-12-28T06:48:29Z","reset_in_seconds":339445}
            }}"#,
        )?;
        let window = |kind, remaining_percent, resets_at| UsageWindow {
            kind,
            remaining_percent,
            resets_at,
        };
        assert_eq!(
            parse_agy_quota(&value),
            [
                UsageGroup {
                    name: "Gemini".to_owned(),
                    windows: vec![
                        window(UsageWindowKind::Session, 100, Some(1_798_117_087)),
                        window(UsageWindowKind::Week, 34, Some(1_798_440_509)),
                    ],
                },
                UsageGroup {
                    name: "Claude and GPT".to_owned(),
                    windows: vec![
                        window(UsageWindowKind::Session, 100, None),
                        window(UsageWindowKind::Week, 22, Some(1_798_108_328)),
                    ],
                },
            ]
        );
        Ok(())
    }

    #[test]
    fn an_agy_bucket_without_a_fraction_is_left_out() -> Result<(), Box<dyn std::error::Error>> {
        for quota in [
            "null",
            "{}",
            r#"{"gemini-weekly":{"remaining_amount":3}}"#,
            r#"{"gemini-weekly":{"remaining_fraction":0.5,"disabled":true}}"#,
            r#"{"gemini-monthly":{"remaining_fraction":0.5}}"#,
        ] {
            let value: Value = serde_json::from_str(&format!(r#"{{"quota":{quota}}}"#))?;
            assert_eq!(parse_agy_quota(&value), [], "{quota}");
        }
        Ok(())
    }

    #[test]
    fn session_id_only_payload_does_not_fabricate_status_line() {
        assert_eq!(
            parse_status_line(r#"{"session_id":"ses_123"}"#, Some("opencode"), None),
            None
        );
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

    #[test]
    fn parses_and_validates_session_id_from_status_line_json() {
        assert_eq!(
            parse_session_id(r#"{"session_id":"123e4567-e89b-12d3-a456-426614174000"}"#).as_deref(),
            Some("123e4567-e89b-12d3-a456-426614174000")
        );
        assert_eq!(
            parse_session_id(r#"{"conversation_id":"conv-abc-123"}"#).as_deref(),
            Some("conv-abc-123")
        );
        // Invalid session_id still falls back to a valid conversation_id.
        assert_eq!(
            parse_session_id(r#"{"session_id":"--bad","conversation_id":"conv-ok"}"#).as_deref(),
            Some("conv-ok")
        );
        assert_eq!(parse_session_id(r#"{"session_id":"--evil-flag"}"#), None);
        assert_eq!(parse_session_id(r#"{"session_id":"../escape"}"#), None);
        assert_eq!(parse_session_id(r#"{"session_id":"a/b"}"#), None);
        assert_eq!(parse_session_id(r#"{"session_id":"a\\b"}"#), None);
        assert_eq!(parse_session_id(r#"{"session_id":"bad id"}"#), None);
        assert_eq!(parse_session_id(r#"{"session_id":""}"#), None);
        let too_long = format!(r#"{{"session_id":"{}"}}"#, "a".repeat(200));
        assert_eq!(parse_session_id(&too_long), None);
    }
}
