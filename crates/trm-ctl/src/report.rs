//! What an agent reports about its own pane: `trm hook` and `trm statusline`.

use std::{io::Read, path::PathBuf, sync::mpsc::sync_channel, thread, time::Duration};

use serde_json::Value;
use trm_proto::{ClientMessage, SessionId, is_valid_agent_session_id};

use crate::{Conn, client::socket_path};

/// Structured metadata extracted from a Claude hook JSON payload on stdin.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct HookPayload {
    pub permission_mode: Option<String>,
    pub error: Option<String>,
    pub session_id: Option<String>,
}

/// Reads the Claude hook JSON payload from stdin, if present.
pub fn hook_payload_from_stdin() -> HookPayload {
    let mut raw = Vec::new();
    if std::io::stdin().read_to_end(&mut raw).is_err() {
        return HookPayload::default();
    }
    parse_hook_payload(&raw)
}

/// Skips payloads with an `agent_id`: a subagent's mode or error is not the pane's.
fn parse_hook_payload(raw: &[u8]) -> HookPayload {
    let Ok(payload) = serde_json::from_slice::<Value>(raw) else {
        return HookPayload::default();
    };
    if payload.get("agent_id").is_some_and(|id| !id.is_null()) {
        return HookPayload::default();
    }
    let permission_mode = payload
        .get("permission_mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let error = extract_error(&payload);
    let session_id = payload
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| is_valid_agent_session_id(id))
        .map(str::to_owned);
    HookPayload {
        permission_mode,
        error,
        session_id,
    }
}

/// Extracts an error code or message from a hook payload (such as Claude `StopFailure`).
fn extract_error(payload: &Value) -> Option<String> {
    let from_str = |v: &Value| {
        v.as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    if let Some(err) = payload.get("error") {
        if let Some(s) = from_str(err) {
            return Some(s);
        }
        if let Some(obj) = err.as_object() {
            let ty = obj.get("type").and_then(from_str);
            let msg = obj.get("message").and_then(from_str);
            match (ty, msg) {
                (Some(t), Some(m)) => return Some(format!("{t}: {m}")),
                (Some(s), None) | (None, Some(s)) => return Some(s),
                (None, None) => {}
            }
        }
    }
    for key in ["error_type", "error_message", "stop_reason", "reason"] {
        if let Some(s) = payload.get(key).and_then(from_str) {
            return Some(s);
        }
    }
    None
}

/// Sends the messages that `build` makes of the pane's id and token, and waits until the daemon has
/// processed them, so that a conversation id is saved before the agent goes on. The agent waits for
/// this, so it takes 800 ms at most and never fails; outside a trm pane it does nothing.
pub fn send(socket: Option<PathBuf>, build: impl FnOnce(SessionId, &str) -> Vec<ClientMessage>) {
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
    let Ok(socket) = socket_path(socket) else {
        return;
    };
    let messages = build(SessionId(pane_id), &token);
    if messages.is_empty() {
        return;
    }
    let (done_tx, done_rx) = sync_channel(1);
    thread::spawn(move || {
        if let Ok(mut conn) = Conn::open(&socket) {
            let _ = messages
                .iter()
                .try_for_each(|message| conn.send(message))
                .and_then(|()| conn.flush());
        }
        let _ = done_tx.send(());
    });
    let _ = done_rx.recv_timeout(Duration::from_millis(800));
}

#[cfg(test)]
mod tests {
    use super::{HookPayload, parse_hook_payload};

    #[test]
    fn reads_the_mode_and_error_of_the_pane_but_not_of_a_subagent() {
        let parse = |raw: &str| parse_hook_payload(raw.as_bytes());
        assert_eq!(
            parse(r#"{"permission_mode":"plan","session_id":"sess-1"}"#),
            HookPayload {
                permission_mode: Some("plan".to_owned()),
                error: None,
                session_id: Some("sess-1".to_owned()),
            }
        );
        assert_eq!(
            parse(r#"{"error":"rate_limit","permission_mode":"auto"}"#),
            HookPayload {
                permission_mode: Some("auto".to_owned()),
                error: Some("rate_limit".to_owned()),
                session_id: None,
            }
        );
        assert_eq!(
            parse(r#"{"error":{"type":"rate_limit_error","message":"limit reached"}}"#),
            HookPayload {
                permission_mode: None,
                error: Some("rate_limit_error: limit reached".to_owned()),
                session_id: None,
            }
        );
        assert_eq!(
            parse(r#"{"permission_mode":"plan","error":"rate_limit","session_id":"sub","agent_id":"a1"}"#),
            HookPayload::default()
        );
        assert_eq!(
            parse(r#"{"session_id":"--evil-flag"}"#),
            HookPayload::default()
        );
        assert_eq!(parse(r#"{"prompt":"hi"}"#), HookPayload::default());
        assert_eq!(parse("not json"), HookPayload::default());
    }
}
