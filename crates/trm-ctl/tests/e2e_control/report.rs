//! What the hidden `trm hook` tells the daemon, seen from the daemon's side of the socket.

use std::{
    io::Write as _,
    os::unix::net::{UnixListener, UnixStream},
    process::{Command, Stdio},
    thread,
};

use trm_proto::{
    ClientMessage, FrameError, PROTOCOL_VERSION, ServerMessage, SessionId, read_frame, write_frame,
};

use crate::fixture::{TIMEOUT, TRM, TestResult};

/// Reads what `trm` sends over its only connection, and confirms it.
fn serve_one(mut stream: UnixStream) -> Result<Vec<ClientMessage>, FrameError> {
    let mut received = Vec::new();
    while let Some(message) = read_frame::<ClientMessage, _>(&mut stream)? {
        match message {
            ClientMessage::Hello { .. } => write_frame(
                &mut stream,
                &ServerMessage::Hello {
                    version: PROTOCOL_VERSION,
                    daemon_pid: 1,
                },
            )?,
            ClientMessage::Ping { seq } => {
                received.push(ClientMessage::Ping { seq });
                // `trm` may have given up waiting already if this machine is very busy.
                let _ = write_frame(&mut stream, &ServerMessage::Pong { seq });
            }
            other => received.push(other),
        }
    }
    Ok(received)
}

/// One connection means one 800 ms limit, and the final `Ping` is what makes `trm` wait until the
/// daemon has saved the conversation.
#[test]
fn hook_reports_everything_over_one_connection_and_asks_for_confirmation() -> TestResult {
    let dir = tempfile::tempdir()?;
    let socket = dir.path().join("daemon.sock");
    let listener = UnixListener::bind(&socket)?;
    let daemon = thread::spawn(move || {
        let (stream, _) = listener.accept()?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        let received = serve_one(stream)?;
        // Whoever else connected is still waiting to be accepted.
        listener.set_nonblocking(true)?;
        Ok::<_, FrameError>((received, listener.accept().is_ok()))
    });

    let mut hook = Command::new(TRM)
        .arg("--socket")
        .arg(&socket)
        .args(["hook", "SessionStart", "--stdin"])
        .env("TRM_PANE_ID", "7")
        .env("TRM_SESSION_TOKEN", "token")
        .stdin(Stdio::piped())
        .spawn()?;
    hook.stdin
        .take()
        .ok_or("no stdin")?
        .write_all(br#"{"session_id":"sess-1","permission_mode":"plan"}"#)?;
    assert!(hook.wait()?.success());

    let (received, came_again) = daemon.join().map_err(|_| "the fake daemon panicked")??;
    assert_eq!(
        received,
        [
            ClientMessage::AgentSession {
                session: SessionId(7),
                token: "token".to_owned(),
                session_id: "sess-1".to_owned(),
            },
            ClientMessage::AgentHook {
                session: SessionId(7),
                token: "token".to_owned(),
                event: "SessionStart".to_owned(),
                permission_mode: Some("plan".to_owned()),
                error: None,
            },
            ClientMessage::Ping { seq: 0 },
        ]
    );
    assert!(!came_again, "trm hook opened a second connection");
    Ok(())
}
