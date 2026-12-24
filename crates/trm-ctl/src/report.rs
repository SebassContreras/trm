//! What an agent reports about its own pane: `trm hook` and `trm statusline`.

use std::{io::Read, path::PathBuf, sync::mpsc::sync_channel, thread, time::Duration};

use serde_json::Value;
use trm_proto::{ClientMessage, SessionId};

use crate::{Conn, client::socket_path};

/// The permission mode in the Claude hook payload on stdin, if it has one.
pub fn permission_mode_from_stdin() -> Option<String> {
    let mut raw = Vec::new();
    std::io::stdin().read_to_end(&mut raw).ok()?;
    parse_permission_mode(&raw)
}

/// Skips payloads with an `agent_id`: a subagent's mode is not the mode of the pane.
fn parse_permission_mode(raw: &[u8]) -> Option<String> {
    let payload: Value = serde_json::from_slice(raw).ok()?;
    if payload.get("agent_id").is_some_and(|id| !id.is_null()) {
        return None;
    }
    Some(payload.get("permission_mode")?.as_str()?.to_owned())
}

/// Sends what `build` makes of the pane's id and token. The agent waits for this command, so it
/// takes 800 ms at most and never fails; outside a trm pane it does nothing.
pub fn send(socket: Option<PathBuf>, build: impl FnOnce(SessionId, String) -> ClientMessage) {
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

#[cfg(test)]
mod tests {
    use super::parse_permission_mode;

    #[test]
    fn reads_the_mode_of_the_pane_but_not_of_a_subagent() {
        let parse = |raw: &str| parse_permission_mode(raw.as_bytes());
        assert_eq!(
            parse(r#"{"permission_mode":"plan"}"#).as_deref(),
            Some("plan")
        );
        assert_eq!(parse(r#"{"permission_mode":"plan","agent_id":"a1"}"#), None);
        assert_eq!(parse(r#"{"prompt":"hi"}"#), None);
        assert_eq!(parse("not json"), None);
    }
}
