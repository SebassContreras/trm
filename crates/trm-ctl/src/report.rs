//! What an agent reports about its own pane: `trm hook` and `trm statusline`.

use std::{path::PathBuf, sync::mpsc::sync_channel, thread, time::Duration};

use trm_proto::{ClientMessage, SessionId};

use crate::{Conn, client::socket_path};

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
