//! Implements `trm statusline`: thin adapter that parses status-line JSON from `claude`, `agy`
//! or `opencode`, forwards structured telemetry and plan limits to `trm-daemon`, and optionally
//! wraps the user's existing command so their terminal status line remains unchanged.

use std::{
    io::{Read as _, Write as _},
    path::PathBuf,
    process::{Command, Stdio},
};

use clap::Args;
use serde_json::Value;
use trm_proto::{
    AgentKind, AgentStatusLine, ClientMessage, SessionId, UsageGroup, UsageWindow, UsageWindowKind,
    agent::{normalize_effort, strip_effort_suffix},
    is_valid_agent_session_id,
};

use crate::report;

#[derive(Args)]
pub struct Statusline {
    /// Agent whose JSON comes on stdin.
    #[arg(long)]
    agent: Option<String>,
    /// Command that prints the status line; it gets the same JSON.
    #[arg(long)]
    wrap: Option<String>,
}

pub fn run(socket: Option<PathBuf>, args: Statusline) {
    let Statusline { agent, wrap } = args;
    let kind = agent.as_deref().and_then(AgentKind::from_name);
    let mut raw = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut raw);
    let input = String::from_utf8_lossy(&raw);
    let value: Value = serde_json::from_str(&input).unwrap_or(Value::Null);

    report::send(socket, |session, token| {
        messages(kind, &value, session, token)
    });

    if let Some(cmd) = wrap.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        run_wrapped(cmd, &raw);
    }
}

/// What the status-line JSON of an agent tells the daemon.
fn messages(
    kind: Option<AgentKind>,
    value: &Value,
    session: SessionId,
    token: &str,
) -> Vec<ClientMessage> {
    let mut messages = Vec::new();
    if kind == Some(AgentKind::Agy)
        && let Some((event, error)) = parse_agy_hook_event_value(value)
    {
        messages.push(ClientMessage::AgentHook {
            session,
            token: token.to_owned(),
            event,
            permission_mode: None,
            error,
        });
    }

    // Claude reports its active session ID through lifecycle hooks (`trm hook`), keeping
    // `statusline` strictly for UI card telemetry; `agy` and `opencode` share this adapter.
    if kind != Some(AgentKind::Claude)
        && let Some(session_id) = parse_session_id_value(value)
    {
        messages.push(ClientMessage::AgentSession {
            session,
            token: token.to_owned(),
            session_id,
        });
    }

    let status_line = parse_status_line_value(value);
    let usage = match kind {
        Some(AgentKind::Agy) => parse_agy_quota(value),
        _ => Vec::new(),
    };
    if status_line.is_some() || !usage.is_empty() {
        messages.push(ClientMessage::AgentStatusLine {
            session,
            token: token.to_owned(),
            agent: kind,
            status_line,
            usage,
        });
    }
    messages
}

/// Derives a lifecycle hook event (and optional error detail) for `agy` from the JSON state
/// payload piped to `statusLine`.
fn parse_agy_hook_event_value(value: &Value) -> Option<(String, Option<String>)> {
    if value
        .get("tool_confirmation_pending")
        .and_then(Value::as_bool)
        == Some(true)
    {
        return Some(("agy:waiting_approval".to_owned(), None));
    }

    let state = value
        .get("agent_state")
        .and_then(Value::as_str)
        .map(str::trim);
    match state {
        Some("reviewing") => return Some(("agy:waiting_approval".to_owned(), None)),
        Some("tool_use") => return Some(("agy:tool_use".to_owned(), None)),
        Some("working" | "thinking") => return Some(("agy:working".to_owned(), None)),
        Some("rate_limited" | "quota_exceeded") => {
            return Some(("agy:rate_limited".to_owned(), None));
        }
        _ => {}
    }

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
    if has_running_subagents {
        return Some(("agy:waiting_subagents".to_owned(), None));
    }
    let running_tasks = value
        .get("task_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let has_pending_input = value
        .get("pending_input_count")
        .and_then(Value::as_u64)
        .is_some_and(|n| n > 0);
    if has_pending_input {
        return Some(("agy:working".to_owned(), None));
    }
    if running_tasks == 1 {
        return Some(("agy:waiting_shells".to_owned(), None));
    }
    if running_tasks > 1 {
        return Some((format!("agy:waiting_shells:{running_tasks}"), None));
    }

    if agy_active_quota_exhausted(value) {
        return Some(("agy:rate_limited".to_owned(), None));
    }

    match state {
        Some("error") => Some(("agy:error".to_owned(), agy_error_detail(value))),
        Some("idle" | "authenticating" | "initializing") => Some(("agy:idle".to_owned(), None)),
        _ => None,
    }
}

/// Returns whether the quota bucket for the active `agy` model is exhausted (`0.0`).
fn agy_active_quota_exhausted(value: &Value) -> bool {
    let Some(buckets) = value.get("quota").and_then(Value::as_object) else {
        return false;
    };
    let Some(model) = str_at(value, &["model", "display_name"]) else {
        return false;
    };
    let lower = model.to_ascii_lowercase();
    let family = if lower.starts_with("gemini") {
        "gemini"
    } else if lower.starts_with("claude")
        || lower.starts_with("opus")
        || lower.starts_with("sonnet")
        || lower.starts_with("haiku")
        || lower.starts_with("gpt")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
    {
        "3p"
    } else {
        return false;
    };
    ["-5h", "-weekly"].into_iter().any(|suffix| {
        let key = format!("{family}{suffix}");
        buckets.get(&key).is_some_and(|bucket| {
            bucket.get("disabled").and_then(Value::as_bool) != Some(true)
                && bucket
                    .get("remaining_fraction")
                    .and_then(Value::as_f64)
                    .is_some_and(|f| f <= 0.0)
        })
    })
}

fn agy_error_detail(value: &Value) -> Option<String> {
    str_at(value, &["error"])
        .or_else(|| str_at(value, &["error", "type"]))
        .or_else(|| str_at(value, &["error", "message"]))
        .or_else(|| str_at(value, &["error_message"]))
        .or_else(|| str_at(value, &["error_type"]))
        .map(str::to_owned)
}

fn parse_status_line_value(value: &Value) -> Option<AgentStatusLine> {
    let raw_model = str_at(value, &["model", "display_name"]);
    let raw_effort = str_at(value, &["model", "effort"])
        .or_else(|| str_at(value, &["effort", "level"]))
        .and_then(normalize_effort);
    let cycle_mode = str_at(value, &["cycle_mode"]).map(str::to_owned);

    let (model, suffix_effort) = match raw_model {
        Some(raw) => match strip_effort_suffix(raw) {
            Some((name, effort)) => (Some(name.to_owned()), Some(effort)),
            None => (Some(raw.to_owned()), None),
        },
        None => (None, None),
    };
    let effort = raw_effort.or(suffix_effort).map(str::to_owned);

    if model.is_none() && effort.is_none() && cycle_mode.is_none() {
        return None;
    }

    Some(AgentStatusLine {
        model,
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

    fn parse_status_line(input: &str) -> Option<AgentStatusLine> {
        let value: Value = serde_json::from_str(input).unwrap_or(Value::Null);
        parse_status_line_value(&value)
    }

    fn parse_agy_hook_event(input: &str) -> Option<(String, Option<String>)> {
        let value: Value = serde_json::from_str(input).ok()?;
        parse_agy_hook_event_value(&value)
    }

    fn parse_session_id(input: &str) -> Option<String> {
        let value: Value = serde_json::from_str(input).ok()?;
        parse_session_id_value(&value)
    }

    #[test]
    fn parses_claude_status_line_fields_without_fabricating_defaults() {
        let json = r#"{
            "model": {"display_name": "Opus 4.6"},
            "effort": {"level": "Extra-High"}
        }"#;
        assert_eq!(
            parse_status_line(json),
            Some(AgentStatusLine {
                model: Some("Opus 4.6".to_owned()),
                effort: Some("xhigh".to_owned()),
                cycle_mode: None,
            })
        );
        // Missing model stays None instead of fabricating a placeholder name.
        assert_eq!(
            parse_status_line(r#"{"cycle_mode":"plan"}"#),
            Some(AgentStatusLine {
                model: None,
                effort: None,
                cycle_mode: Some("plan".to_owned()),
            })
        );
    }

    #[test]
    fn parses_agy_model_effort_suffix_and_cycle_mode() {
        let json = r#"{
            "model": {"display_name": "Gemini Helium (Medium)"},
            "cycle_mode": "accept-edits"
        }"#;
        assert_eq!(
            parse_status_line(json),
            Some(AgentStatusLine {
                model: Some("Gemini Helium".to_owned()),
                effort: Some("medium".to_owned()),
                cycle_mode: Some("accept-edits".to_owned()),
            })
        );
    }

    #[test]
    fn parses_agy_quota_with_its_own_models_first() -> Result<(), Box<dyn std::error::Error>> {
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
        assert_eq!(parse_status_line(r#"{"session_id":"ses_123"}"#), None);
    }

    #[test]
    fn parses_agy_hook_events_across_states_quota_and_background_tasks() {
        let ev = |s: &str| Some((s.to_owned(), None));
        assert_eq!(parse_agy_hook_event(r#"{"agent_state":"idle"}"#), ev("agy:idle"));
        assert_eq!(
            parse_agy_hook_event(r#"{"agent_state":"working"}"#),
            ev("agy:working")
        );
        assert_eq!(
            parse_agy_hook_event(r#"{"agent_state":"thinking"}"#),
            ev("agy:working")
        );
        assert_eq!(
            parse_agy_hook_event(r#"{"agent_state":"tool_use"}"#),
            ev("agy:tool_use")
        );
        assert_eq!(
            parse_agy_hook_event(r#"{"agent_state":"reviewing"}"#),
            ev("agy:waiting_approval")
        );
        assert_eq!(
            parse_agy_hook_event(r#"{"agent_state":"tool_use","tool_confirmation_pending":true}"#),
            ev("agy:waiting_approval")
        );
        assert_eq!(
            parse_agy_hook_event(r#"{"agent_state":"idle","task_count":1}"#),
            ev("agy:waiting_shells")
        );
        assert_eq!(
            parse_agy_hook_event(r#"{"agent_state":"idle","task_count":2}"#),
            ev("agy:waiting_shells:2")
        );
        assert_eq!(
            parse_agy_hook_event(
                r#"{"agent_state":"idle","subagents":[{"name":"r","role":"r","status":"running"}]}"#
            ),
            ev("agy:waiting_subagents")
        );
        assert_eq!(
            parse_agy_hook_event(
                r#"{"agent_state":"idle","subagents":[{"name":"r","role":"r","status":"completed"}]}"#
            ),
            ev("agy:idle")
        );
        assert_eq!(
            parse_agy_hook_event(r#"{"agent_state":"authenticating"}"#),
            ev("agy:idle")
        );
        // Active model's exhausted quota bucket reports agy:rate_limited.
        assert_eq!(
            parse_agy_hook_event(
                r#"{"agent_state":"idle","model":{"display_name":"Gemini Neon (High)"},"quota":{"gemini-5h":{"remaining_fraction":0},"3p-5h":{"remaining_fraction":1}}}"#
            ),
            ev("agy:rate_limited")
        );
        // Exhausting another model family's bucket does NOT mark Gemini rate-limited.
        assert_eq!(
            parse_agy_hook_event(
                r#"{"agent_state":"idle","model":{"display_name":"Gemini Neon (High)"},"quota":{"gemini-5h":{"remaining_fraction":0.8},"3p-5h":{"remaining_fraction":0}}}"#
            ),
            ev("agy:idle")
        );
        // Error state forwards its error detail to the daemon.
        assert_eq!(
            parse_agy_hook_event(r#"{"agent_state":"error","error":"RESOURCE_EXHAUSTED"}"#),
            Some(("agy:error".to_owned(), Some("RESOURCE_EXHAUSTED".to_owned())))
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
