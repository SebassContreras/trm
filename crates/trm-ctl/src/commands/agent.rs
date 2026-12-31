//! `trm agent` (feed, launch, stop), `trm usage`, and how the states of an agent are called.

use std::{
    path::PathBuf,
    sync::mpsc::{RecvTimeoutError, sync_channel},
    thread,
    time::{Duration, Instant},
};

use clap::{Args, Subcommand, ValueEnum};
use serde_json::json;
use trm_proto::{
    AgentFeedItem, AgentKind, AgentStatus, ClientMessage, CronCommand, CronMode, ServerMessage,
    UsageWindowKind,
};

use super::{
    absolute,
    launch::{AgentOptions, Program},
    seconds, text_or_stdin,
};
use crate::{Conn, CtlError, answer, confirm::Confirm, output, select::InProject};

#[derive(Subcommand)]
pub enum Agent {
    /// Subscribe to live agent state transitions without attaching or starting stopped panes.
    Feed(Feed),
    /// Launch a coding agent in an existing project without attaching.
    Launch(Launch),
    /// Interrupt or forcefully terminate a running agent session.
    Stop(Stop),
}

#[derive(Args)]
pub struct Feed {
    /// Print one JSON object per event (NDJSON).
    #[arg(long)]
    json: bool,
    /// Print the current snapshot of running agents and exit.
    #[arg(long)]
    once: bool,
    /// Stop after printing this many live events after the initial snapshot.
    #[arg(long, value_name = "N")]
    count: Option<u64>,
    /// Give up after this many seconds (exit code 4).
    #[arg(long, value_name = "SECONDS", value_parser = seconds)]
    timeout: Option<Duration>,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum AgentTarget {
    Claude,
    Agy,
    Opencode,
}

impl AgentTarget {
    fn kind(self) -> AgentKind {
        match self {
            Self::Claude => AgentKind::Claude,
            Self::Agy => AgentKind::Agy,
            Self::Opencode => AgentKind::Opencode,
        }
    }

    fn program(self) -> Program {
        match self {
            Self::Claude => Program::Claude,
            Self::Agy => Program::Agy,
            Self::Opencode => Program::Opencode,
        }
    }
}

#[derive(Args)]
pub struct Launch {
    /// Coding agent to launch.
    agent: AgentTarget,
    /// Optional initial prompt for the agent. `-` reads stdin.
    prompt: Option<String>,
    #[command(flatten)]
    project: InProject,
    /// Existing tab in that project to add the pane to; omit to open a new tab.
    #[arg(long, value_name = "TAB")]
    tab: Option<String>,
    /// Name of the pane, and title of the new tab.
    #[arg(long)]
    name: Option<String>,
    /// Folder to start in: the project's root (the default) or a folder of one of its git worktrees.
    #[arg(long, value_name = "DIR")]
    cwd: Option<PathBuf>,
    #[command(flatten)]
    options: AgentOptions,
}

#[derive(Args)]
pub struct Stop {
    /// Pane whose running agent should be stopped.
    pane: String,
    /// Force-kill the session and its descendants instead of sending SIGINT.
    #[arg(long)]
    force: bool,
    #[command(flatten)]
    confirm: Confirm,
}

#[derive(Args)]
pub struct Usage {
    /// Print JSON instead of text.
    #[arg(long)]
    json: bool,
}

pub fn run(mut conn: Conn, command: Agent) -> Result<(), CtlError> {
    match command {
        Agent::Feed(args) => feed(conn, args),
        Agent::Launch(args) => launch(&mut conn, args),
        Agent::Stop(args) => stop(&mut conn, args),
    }
}

fn emit_feed_item(item: &AgentFeedItem, as_json: bool) -> Result<bool, CtlError> {
    if as_json {
        output::stream_json(&json!({
            "event": "snapshot",
            "session": item.session.0,
            "agent": item.agent.name(),
            "status": status_name(item.status),
            "model": item.status_line.as_ref().and_then(|s| s.model.as_deref()),
            "effort": item.status_line.as_ref().and_then(|s| s.effort.as_deref()),
            "mode": item.status_line.as_ref().and_then(|s| s.cycle_mode.as_deref()),
        }))
    } else {
        output::stream_line(&format!(
            "snapshot\t{}\t{}\t{}\n",
            item.session.0,
            item.agent.name(),
            status_name(item.status)
        ))
    }
}

fn feed(mut conn: Conn, args: Feed) -> Result<(), CtlError> {
    let states = conn.request(
        &ClientMessage::SubscribeAgentFeed,
        answer!(ServerMessage::AgentFeedSubscribed { states } => states),
    )?;
    for item in &states {
        if !emit_feed_item(item, args.json)? {
            return Ok(());
        }
    }
    if args.once || args.count == Some(0) {
        return Ok(());
    }

    let deadline = args.timeout.map(|t| Instant::now() + t);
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

    let mut seen: u64 = 0;
    loop {
        let next = match deadline {
            Some(d) => {
                let left = d.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(CtlError::Timeout);
                }
                match rx.recv_timeout(left) {
                    Ok(msg) => Some(msg),
                    Err(RecvTimeoutError::Timeout) => return Err(CtlError::Timeout),
                    Err(RecvTimeoutError::Disconnected) => None,
                }
            }
            None => rx.recv().ok(),
        };
        let Some(msg) = next else {
            return Ok(());
        };
        match msg? {
            ServerMessage::AgentFeedSubscribed { states } => {
                for item in &states {
                    if !emit_feed_item(item, args.json)? {
                        return Ok(());
                    }
                }
            }
            ServerMessage::AgentStatus {
                session,
                agent,
                status,
            } => {
                let open = if args.json {
                    output::stream_json(&json!({
                        "event": "status",
                        "session": session.0,
                        "agent": agent.name(),
                        "status": status_name(status),
                    }))?
                } else {
                    output::stream_line(&format!(
                        "status\t{}\t{}\t{}\n",
                        session.0,
                        agent.name(),
                        status_name(status)
                    ))?
                };
                if !open {
                    return Ok(());
                }
                seen += 1;
            }
            ServerMessage::AgentStatusLineChanged {
                session,
                status_line,
            } => {
                let open = if args.json {
                    output::stream_json(&json!({
                        "event": "status_line",
                        "session": session.0,
                        "model": status_line.model,
                        "effort": status_line.effort,
                        "mode": status_line.cycle_mode,
                    }))?
                } else {
                    output::stream_line(&format!(
                        "status_line\t{}\t{}\t{}\t{}\n",
                        session.0,
                        status_line.model.as_deref().unwrap_or("-"),
                        status_line.effort.as_deref().unwrap_or("-"),
                        status_line.cycle_mode.as_deref().unwrap_or("-"),
                    ))?
                };
                if !open {
                    return Ok(());
                }
                seen += 1;
            }
            ServerMessage::SessionExited { session, exit_code } => {
                let open = if args.json {
                    output::stream_json(&json!({
                        "event": "exited",
                        "session": session.0,
                        "exit_code": exit_code,
                    }))?
                } else {
                    let code = exit_code.map_or_else(|| "-".to_owned(), |c| c.to_string());
                    output::stream_line(&format!("exited\t{}\t{}\n", session.0, code))?
                };
                if !open {
                    return Ok(());
                }
                seen += 1;
            }
            ServerMessage::Error(e) => return Err(e.into()),
            _ => {}
        }
        if args.count.is_some_and(|limit| seen >= limit) {
            return Ok(());
        }
    }
}

fn launch(conn: &mut Conn, args: Launch) -> Result<(), CtlError> {
    let cwd = args
        .cwd
        .as_deref()
        .map(|dir| absolute("--cwd", dir))
        .transpose()?;
    let prompt_text = args.prompt.map(text_or_stdin).transpose()?;
    let trimmed = prompt_text.as_deref().map(str::trim).unwrap_or_default();
    let mut command = args.agent.program().command(trimmed);
    args.options.apply(&mut command, CronMode::PersistentPane)?;
    if !trimmed.is_empty() {
        command
            .validate(CronMode::PersistentPane)
            .map_err(CtlError::Usage)?;
    }
    let spec = match command {
        CronCommand::Agent(spec) => spec,
        CronCommand::Shell { .. } => {
            return Err(CtlError::Usage("expected an agent command".to_owned()));
        }
    };

    let workspace = conn.workspace()?;
    let project = workspace.project(&args.project.project)?.id;
    let tab = args
        .tab
        .as_deref()
        .map(|selector| workspace.tab(selector).map(|t| t.id))
        .transpose()?;

    let pane = conn.request(
        &ClientMessage::LaunchAgent {
            project,
            tab,
            name: args.name,
            agent: args.agent.kind(),
            prompt: (!trimmed.is_empty()).then(|| trimmed.to_owned()),
            model: spec.model,
            effort: spec.effort,
            permission: spec.permission,
            cwd,
        },
        answer!(ServerMessage::AgentLaunched { pane, .. } => pane.id),
    )?;
    output::text(&format!("{}\n", pane.0))
}

fn stop(conn: &mut Conn, args: Stop) -> Result<(), CtlError> {
    let target = conn.resolve_running(&args.pane)?;
    if args.force {
        args.confirm.ask(&format!(
            "This force-kills pane {} ({}/{}) and every process it started.",
            target.pane.id.0,
            target.project_name(),
            target.pane.name,
        ))?;
    }
    conn.request(
        &ClientMessage::StopAgent {
            session: target.pane.id,
            force: args.force,
        },
        answer!(ServerMessage::AgentStopped { .. } => ()),
    )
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
