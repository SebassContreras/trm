//! Structured output parser for `Background` agent cron jobs (`--output-format json|stream-json`
//! and OpenCode `--format json`).
//!
//! Turns raw JSON/NDJSON agent tails into a concise human-readable run summary, promotes
//! structured `is_error: true` results to [`CronRunStatus::Failed`], and tags rate-limit errors
//! consistently with interactive pane detection via [`crate::agents::is_rate_limit_error`].

use serde_json::Value;
use trm_proto::{AgentKind, CronCommand, CronRunStatus};

use crate::agents::is_rate_limit_error;

/// Refines `(status, summary)` for a completed background cron run when the job ran an agent
/// with structured JSON output (`json` or `stream-json`). Plain-text and shell runs are returned
/// unchanged.
pub(crate) fn refine_background_run(
    command: &CronCommand,
    status: CronRunStatus,
    raw_tail: &str,
    max_bytes: usize,
) -> (CronRunStatus, String) {
    let CronCommand::Agent(spec) = command else {
        return (status, raw_tail.to_owned());
    };
    let is_json = matches!(
        spec.output_format.as_deref().map(str::trim),
        Some("json" | "stream-json")
    );
    if !is_json {
        return (status, raw_tail.to_owned());
    }
    let Some(parsed) = parse_agent_output(spec.agent, raw_tail) else {
        return (status, raw_tail.to_owned());
    };
    let next_status = if parsed.is_error {
        CronRunStatus::Failed
    } else {
        status
    };
    let formatted = if parsed.rate_limited && !parsed.text.starts_with("[rate limited]") {
        format!("[rate limited] {}", parsed.text)
    } else {
        parsed.text
    };
    (next_status, truncate_utf8(&formatted, max_bytes))
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedOutput {
    text: String,
    is_error: bool,
    rate_limited: bool,
}

fn parse_agent_output(agent: AgentKind, raw: &str) -> Option<ParsedOutput> {
    match agent {
        AgentKind::Claude | AgentKind::Agy => parse_claude_or_agy_json(raw),
        AgentKind::Opencode => parse_opencode_json(raw),
    }
}

fn parse_claude_or_agy_json(raw: &str) -> Option<ParsedOutput> {
    // 1. Try whole output as a single JSON object (standard `--output-format json`).
    if let Ok(val) = serde_json::from_str::<Value>(raw.trim())
        && let Some(parsed) = extract_result_object(&val)
    {
        return Some(parsed);
    }
    // 2. Scan NDJSON lines from the end (`--output-format stream-json` or profile noise before JSON).
    for line in raw.lines().rev() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<Value>(trimmed)
            && let Some(parsed) = extract_result_object(&val)
        {
            return Some(parsed);
        }
    }
    None
}

fn extract_result_object(val: &Value) -> Option<ParsedOutput> {
    let obj = val.as_object()?;
    let ty = obj.get("type").and_then(Value::as_str);
    let subtype = obj.get("subtype").and_then(Value::as_str);
    let has_result = obj.contains_key("result");
    let has_error = obj.contains_key("error") || obj.get("is_error").and_then(Value::as_bool) == Some(true);
    if ty != Some("result") && ty != Some("error") && !has_result && !has_error {
        return None;
    }

    let error_text = extract_error_string(obj.get("error"));
    let result_text = obj
        .get("result")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let message_text = obj
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let is_error = obj.get("is_error").and_then(Value::as_bool) == Some(true)
        || ty == Some("error")
        || subtype.is_some_and(|s| s.to_ascii_lowercase().contains("error"))
        || error_text.is_some();

    let text = result_text.or(error_text).or(message_text)?;
    let rate_limited = is_rate_limit_error(&text)
        || subtype.is_some_and(is_rate_limit_error)
        || obj
            .get("error")
            .and_then(|e| e.get("type"))
            .and_then(Value::as_str)
            .is_some_and(is_rate_limit_error);

    Some(ParsedOutput {
        text,
        is_error,
        rate_limited,
    })
}

fn parse_opencode_json(raw: &str) -> Option<ParsedOutput> {
    let mut parts: Vec<String> = Vec::new();
    let mut error_msg: Option<String> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        match val.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(t) = val
                    .get("part")
                    .and_then(|p| p.get("text"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    parts.push(t.to_owned());
                }
            }
            Some("error") => {
                if let Some(err) = extract_error_string(val.get("error"))
                    .or_else(|| val.get("message").and_then(Value::as_str).map(str::to_owned))
                {
                    error_msg = Some(err);
                }
            }
            _ => {}
        }
    }

    if let Some(err) = error_msg {
        let rate_limited = is_rate_limit_error(&err);
        return Some(ParsedOutput {
            text: err,
            is_error: true,
            rate_limited,
        });
    }
    if !parts.is_empty() {
        return Some(ParsedOutput {
            text: parts.join("\n"),
            is_error: false,
            rate_limited: false,
        });
    }
    None
}

fn extract_error_string(val: Option<&Value>) -> Option<String> {
    let v = val?;
    if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        return Some(s.to_owned());
    }
    let obj = v.as_object()?;
    let ty = obj
        .get("type")
        .or_else(|| obj.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let msg = obj
        .get("message")
        .or_else(|| obj.get("data").and_then(|d| d.get("message")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match (ty, msg) {
        (Some(t), Some(m)) => Some(format!("{t}: {m}")),
        (Some(s), None) | (None, Some(s)) => Some(s.to_owned()),
        (None, None) => None,
    }
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

#[cfg(test)]
mod tests {
    use trm_proto::AgentCronCommand;

    use super::*;

    fn agent_cmd(agent: AgentKind, fmt: Option<&str>) -> CronCommand {
        let mut spec = AgentCronCommand::new(agent, "check status");
        spec.output_format = fmt.map(str::to_owned);
        CronCommand::Agent(Box::new(spec))
    }

    #[test]
    fn extracts_claude_json_result_and_flags_rate_limit_errors() {
        let cmd = agent_cmd(AgentKind::Claude, Some("json"));
        let ok_raw = r#"{"type":"result","subtype":"success","is_error":false,"result":"All 42 tests passed."}"#;
        assert_eq!(
            refine_background_run(&cmd, CronRunStatus::Succeeded, ok_raw, 4096),
            (CronRunStatus::Succeeded, "All 42 tests passed.".to_owned())
        );

        let err_raw = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"You've hit your limit · resets 5pm"}"#;
        assert_eq!(
            refine_background_run(&cmd, CronRunStatus::Succeeded, err_raw, 4096),
            (
                CronRunStatus::Failed,
                "[rate limited] You've hit your limit · resets 5pm".to_owned()
            )
        );
    }

    #[test]
    fn extracts_stream_json_and_opencode_ndjson_summaries() {
        let stream_cmd = agent_cmd(AgentKind::Agy, Some("stream-json"));
        let stream = concat!(
            "{\"type\":\"assistant\",\"message\":\"working...\"}\n",
            "{\"type\":\"result\",\"is_error\":false,\"result\":\"Backup completed.\"}\n"
        );
        assert_eq!(
            refine_background_run(&stream_cmd, CronRunStatus::Succeeded, stream, 4096),
            (CronRunStatus::Succeeded, "Backup completed.".to_owned())
        );

        let oc_cmd = agent_cmd(AgentKind::Opencode, Some("json"));
        let oc_ok = concat!(
            "{\"type\":\"step_start\"}\n",
            "{\"type\":\"text\",\"part\":{\"text\":\"Checked 3 repos.\"}}\n"
        );
        assert_eq!(
            refine_background_run(&oc_cmd, CronRunStatus::Succeeded, oc_ok, 4096),
            (CronRunStatus::Succeeded, "Checked 3 repos.".to_owned())
        );

        let oc_err = "{\"type\":\"error\",\"error\":{\"name\":\"APIError\",\"message\":\"Too many requests (quota exceeded)\"}}\n";
        assert_eq!(
            refine_background_run(&oc_cmd, CronRunStatus::Succeeded, oc_err, 4096),
            (
                CronRunStatus::Failed,
                "[rate limited] APIError: Too many requests (quota exceeded)".to_owned()
            )
        );
    }

    #[test]
    fn leaves_plain_text_and_shell_runs_untouched() {
        let plain = agent_cmd(AgentKind::Claude, None);
        assert_eq!(
            refine_background_run(&plain, CronRunStatus::Succeeded, "plain output", 4096),
            (CronRunStatus::Succeeded, "plain output".to_owned())
        );
        let shell = CronCommand::shell("echo ok");
        assert_eq!(
            refine_background_run(&shell, CronRunStatus::Succeeded, r#"{"result":"x"}"#, 4096),
            (CronRunStatus::Succeeded, r#"{"result":"x"}"#.to_owned())
        );
    }
}
