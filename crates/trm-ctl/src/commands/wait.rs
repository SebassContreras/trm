//! `trm wait`: blocks until a pane is quiet, shows a text or ends, or until its agent stops.

use std::{
    sync::mpsc::{RecvTimeoutError, sync_channel},
    thread,
    time::{Duration, Instant},
};

use clap::Args;
use regex::Regex;
use trm_proto::{AgentStatus, ClientMessage, ServerMessage};

use super::{agent::status_name, seconds};
use crate::{Conn, CtlError, answer, output};

#[derive(Args)]
pub struct Wait {
    /// Pane to wait for.
    pane: String,
    #[command(flatten)]
    until: Until,
    /// Give up after this many seconds (exit code 4).
    #[arg(long, value_name = "SECONDS", value_parser = seconds)]
    timeout: Option<Duration>,
}

#[derive(Args)]
#[group(required = true, multiple = false)]
struct Until {
    /// The pane printed nothing for this many seconds.
    #[arg(long, value_name = "SECONDS", value_parser = seconds)]
    idle: Option<Duration>,
    /// The screen (or its last 1000 scrollback lines) matches this regex.
    #[arg(long = "match", value_name = "REGEX")]
    pattern: Option<String>,
    /// The pane's shell ended.
    #[arg(long)]
    exit: bool,
    /// The agent finished or needs you; prints which: `idle` or `waiting-approval`.
    #[arg(long)]
    agent: bool,
}

/// An agent looks idle for a moment while it starts, before it takes its prompt.
const AGENT_SETTLED: Duration = Duration::from_secs(2);

pub fn run(mut conn: Conn, args: Wait) -> Result<(), CtlError> {
    let Wait {
        pane,
        until,
        timeout,
    } = args;
    let session = match conn.resolve_running(&pane) {
        Ok(target) => target.pane.id,
        Err(CtlError::NotRunning(_)) if until.exit => return Ok(()),
        Err(e) => return Err(e),
    };
    let deadline = timeout.map(|t| Instant::now() + t);
    let expired = || deadline.is_some_and(|d| Instant::now() >= d);

    if let Some(pattern) = &until.pattern {
        let regex = Regex::new(pattern)
            .map_err(|e| CtlError::Usage(format!("bad regex {pattern:?}: {e}")))?;
        loop {
            let lines = conn.request(
                &ClientMessage::ReadScreen {
                    session,
                    history: 1000,
                },
                answer!(ServerMessage::ScreenText { lines, .. } => lines),
            )?;
            if regex.is_match(&lines.join("\n")) {
                return Ok(());
            }
            if expired() {
                return Err(CtlError::Timeout);
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    // `--agent` follows the daemon-wide agent feed without attaching or resizing; `--idle` and
    // `--exit` attach to follow raw PTY output.
    let mut agent: Option<(AgentStatus, Instant)> = None;
    if until.agent {
        let states = conn.request(
            &ClientMessage::SubscribeAgentFeed,
            answer!(ServerMessage::AgentFeedSubscribed { states } => states),
        )?;
        if let Some(item) = states.into_iter().find(|s| s.session == session) {
            agent = match item.status {
                AgentStatus::Done => {
                    return Err(CtlError::Unexpected("the agent ended".to_owned()));
                }
                AgentStatus::Working
                | AgentStatus::WaitingSubagents
                | AgentStatus::WaitingShells => None,
                AgentStatus::Idle | AgentStatus::WaitingApproval | AgentStatus::RateLimited => {
                    Some((item.status, Instant::now()))
                }
            };
        }
    } else {
        conn.request(
            &ClientMessage::Attach { session },
            answer!(ServerMessage::Attached { .. } => ()),
        )?;
    }
    let (tx, rx) = sync_channel::<Result<ServerMessage, CtlError>>(256);
    thread::spawn(move || {
        loop {
            let message = conn.recv();
            let stop = message.is_err();
            if tx.send(message).is_err() || stop {
                break;
            }
        }
    });
    let mut last_output = Instant::now();
    loop {
        let mut slice = Duration::from_millis(50);
        if let Some(d) = deadline {
            slice = slice.min(d.saturating_duration_since(Instant::now()));
        }
        match rx.recv_timeout(slice) {
            Ok(Ok(ServerMessage::PtyOutput { session: s, .. })) if s == session => {
                last_output = Instant::now();
            }
            Ok(Ok(ServerMessage::SessionExited { session: s, .. })) if s == session => {
                return if until.exit {
                    Ok(())
                } else {
                    Err(CtlError::Unexpected("the pane's shell ended".to_owned()))
                };
            }
            Ok(Ok(ServerMessage::AgentStatus {
                session: s, status, ..
            })) if s == session && until.agent => {
                agent = match status {
                    AgentStatus::Done => {
                        return Err(CtlError::Unexpected("the agent ended".to_owned()));
                    }
                    AgentStatus::Working
                    | AgentStatus::WaitingSubagents
                    | AgentStatus::WaitingShells => None,
                    // The daemon repeats the state when this client falls behind.
                    _ if agent.is_some_and(|(known, _)| known == status) => agent,
                    AgentStatus::Idle | AgentStatus::WaitingApproval | AgentStatus::RateLimited => {
                        Some((status, Instant::now()))
                    }
                };
            }
            Ok(Ok(ServerMessage::AgentFeedSubscribed { states })) if until.agent => {
                if let Some(item) = states.into_iter().find(|s| s.session == session) {
                    agent = match item.status {
                        AgentStatus::Done => {
                            return Err(CtlError::Unexpected("the agent ended".to_owned()));
                        }
                        AgentStatus::Working
                        | AgentStatus::WaitingSubagents
                        | AgentStatus::WaitingShells => None,
                        _ if agent.is_some_and(|(known, _)| known == item.status) => agent,
                        AgentStatus::Idle
                        | AgentStatus::WaitingApproval
                        | AgentStatus::RateLimited => Some((item.status, Instant::now())),
                    };
                }
            }
            Ok(Ok(ServerMessage::Error(e))) => return Err(e.into()),
            Ok(Ok(_)) => {}
            Ok(Err(e)) => return Err(e),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(CtlError::Closed),
        }
        if until.idle.is_some_and(|d| last_output.elapsed() >= d) {
            return Ok(());
        }
        if let Some((status, since)) = agent
            && since.elapsed() >= AGENT_SETTLED
        {
            return output::text(&format!("{}\n", status_name(status)));
        }
        if expired() {
            return Err(CtlError::Timeout);
        }
    }
}
