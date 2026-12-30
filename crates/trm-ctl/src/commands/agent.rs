//! `trm usage`, and how the states of an agent are called.

use clap::Args;
use serde_json::json;
use trm_proto::{AgentStatus, ClientMessage, ServerMessage, UsageWindowKind};

use crate::{Conn, CtlError, answer, output};

#[derive(Args)]
pub struct Usage {
    /// Print JSON instead of text.
    #[arg(long)]
    json: bool,
}

pub fn status_name(status: AgentStatus) -> &'static str {
    match status {
        AgentStatus::Idle => "idle",
        AgentStatus::WaitingSubagents => "waiting-subagents",
        AgentStatus::WaitingShells => "waiting-shells",
        AgentStatus::Working => "working",
        AgentStatus::WaitingApproval => "waiting-approval",
        AgentStatus::RateLimited => "rate-limited",
        AgentStatus::Done => "done",
    }
}

pub fn usage(conn: &mut Conn, args: Usage) -> Result<(), CtlError> {
    // The daemon answers with what it knows, and only then asks the agents if it is time to.
    let usage = conn.request(
        &ClientMessage::GetAgentUsage,
        answer!(ServerMessage::AgentUsage { usage } => usage),
    )?;
    let rows: Vec<_> = usage
        .iter()
        .flat_map(|agent| agent.groups.iter().map(move |group| (agent, group)))
        .flat_map(|(agent, group)| group.windows.iter().map(move |w| (agent, group, w)))
        .collect();
    let window = |kind| match kind {
        UsageWindowKind::Session => "session",
        UsageWindowKind::Week => "week",
    };
    if args.json {
        return output::json(
            &rows
                .iter()
                .map(|(agent, group, w)| {
                    json!({
                        "agent": agent.agent.name(),
                        "models": group.name,
                        "window": window(w.kind),
                        "remaining_percent": w.remaining_percent,
                        "resets_at": w.resets_at,
                        "read_at": agent.read_at,
                    })
                })
                .collect(),
        );
    }
    if rows.is_empty() {
        eprintln!("trm: no reading yet; the daemon is asking, try again in a few seconds");
    }
    let zone = conn.timezone()?;
    output::table(
        ["AGENT", "MODELS", "WINDOW", "LEFT", "RESETS", "READ"],
        &rows
            .iter()
            .map(|(agent, group, w)| {
                [
                    agent.agent.name().to_owned(),
                    if group.name.is_empty() {
                        "all"
                    } else {
                        &group.name
                    }
                    .to_owned(),
                    window(w.kind).to_owned(),
                    format!("{}%", w.remaining_percent),
                    w.resets_at
                        .map_or_else(|| "-".to_owned(), |at| output::time(at, &zone)),
                    output::time(agent.read_at, &zone),
                ]
            })
            .collect::<Vec<_>>(),
    )
}
