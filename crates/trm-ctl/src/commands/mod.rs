//! Every command of `trm`. A command is a struct with its arguments and a function that runs it
//! on a [`Conn`]; its line in [`Command`] and in [`Command::run`] is all there is to add.

mod agent;
mod cron;
mod launch;
mod open;
mod pane;
mod project;
mod statusline;
mod tab;
mod template;
mod wait;
mod worktree;

use std::{
    io::Read as _,
    path::{Path, PathBuf},
    time::Duration,
};

use clap::Subcommand;
use jiff::tz::TimeZone;
use trm_proto::{ClientMessage, ServerMessage};

use crate::{Conn, CtlError, answer, report};

#[derive(Subcommand)]
pub enum Command {
    #[command(flatten)]
    Control(Control),
    /// Report an agent lifecycle hook event to the daemon (always exits 0).
    #[command(hide = true)]
    Hook {
        /// What happened, such as `Stop` or `agy:working`.
        event: String,
        /// Read the hook's JSON payload from stdin and report its permission mode.
        #[arg(long)]
        stdin: bool,
    },
    /// Report agent status-line telemetry to the daemon and optionally wrap an existing command.
    #[command(hide = true)]
    Statusline(statusline::Statusline),
}

impl Command {
    pub fn run(self, socket: Option<PathBuf>) -> Result<(), CtlError> {
        match self {
            Self::Control(command) => command.run(Conn::connect(socket)?),
            Self::Hook { event, stdin } => {
                let payload = if stdin {
                    report::hook_payload_from_stdin()
                } else {
                    report::HookPayload::default()
                };
                report::send(socket, |session, token| {
                    let conversation =
                        payload
                            .session_id
                            .map(|session_id| ClientMessage::AgentSession {
                                session,
                                token: token.to_owned(),
                                session_id,
                            });
                    let hook = ClientMessage::AgentHook {
                        session,
                        token: token.to_owned(),
                        event,
                        permission_mode: payload.permission_mode,
                        error: payload.error,
                    };
                    conversation.into_iter().chain([hook]).collect()
                });
                Ok(())
            }
            Self::Statusline(args) => {
                statusline::run(socket, args);
                Ok(())
            }
        }
    }
}

/// The commands people and agents use.
#[derive(Subcommand)]
pub enum Control {
    /// List every pane and what runs in it.
    Ls(pane::Ls),
    /// Open a pane with an agent or a shell, and print its id.
    Open(open::Open),
    /// Type text into a pane. TEXT of `-` reads stdin.
    Send(pane::Send),
    /// Print the current screen of a pane as text.
    Read(pane::Read),
    /// Block until a condition holds.
    Wait(wait::Wait),
    /// Close a pane and end what runs in it.
    Close(pane::Close),
    /// List, rename and close tabs. `trm open --new-tab` opens one.
    #[command(subcommand)]
    Tab(tab::Tab),
    /// List, add, close and remove projects.
    #[command(subcommand)]
    Project(project::Project),
    /// Manage scheduled jobs and see their runs.
    #[command(subcommand)]
    Cron(cron::Cron),
    /// Copy the tabs and panes of a project to another one.
    #[command(subcommand)]
    Template(template::Template),
    /// Create git worktrees where trm keeps them.
    #[command(subcommand)]
    Worktree(worktree::Worktree),
    /// Follow, launch and stop coding agents without attaching to panes.
    #[command(subcommand)]
    Agent(agent::Agent),
    /// Show how much is left of the plan limits of the agents.
    Usage(agent::Usage),
}

impl Control {
    fn run(self, mut conn: Conn) -> Result<(), CtlError> {
        let c = &mut conn;
        match self {
            Self::Ls(args) => pane::ls(c, args),
            Self::Open(args) => open::run(c, args),
            Self::Send(args) => pane::send(c, args),
            Self::Read(args) => pane::read(c, args),
            Self::Wait(args) => wait::run(conn, args),
            Self::Close(args) => pane::close(c, args),
            Self::Tab(command) => tab::run(c, command),
            Self::Project(command) => project::run(c, command),
            Self::Cron(command) => cron::run(c, command),
            Self::Template(command) => template::run(c, command),
            Self::Worktree(command) => worktree::run(c, command),
            Self::Agent(command) => agent::run(conn, command),
            Self::Usage(args) => agent::usage(c, args),
        }
    }
}

impl Conn {
    /// The zone the user reads times in; schedules are in it too.
    fn timezone(&mut self) -> Result<TimeZone, CtlError> {
        let name = self.request(
            &ClientMessage::GetTimezone,
            answer!(ServerMessage::Timezone { name } => name),
        )?;
        Ok(TimeZone::get(&name).unwrap_or(TimeZone::UTC))
    }
}

fn text_or_stdin(text: String) -> Result<String, CtlError> {
    if text != "-" {
        return Ok(text);
    }
    String::from_utf8(read_stdin()?)
        .map_err(|e| CtlError::Usage(format!("stdin is not UTF-8: {e}")))
}

fn read_stdin() -> Result<Vec<u8>, CtlError> {
    let mut buf = Vec::new();
    std::io::stdin()
        .read_to_end(&mut buf)
        .map_err(|e| CtlError::Usage(format!("cannot read stdin: {e}")))?;
    Ok(buf)
}

/// Parses a non-negative duration in seconds (for `--timeout` and `--idle`).
fn seconds(text: &str) -> Result<Duration, String> {
    text.parse()
        .ok()
        .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
        .ok_or_else(|| "it must be a number of seconds, such as 30 or 0.5".to_owned())
}

/// The daemon runs elsewhere, so a relative folder means nothing to it.
fn absolute(argument: &str, dir: &Path) -> Result<String, CtlError> {
    let bad = |reason: String| CtlError::Usage(format!("{argument} {}: {reason}", dir.display()));
    dir.canonicalize()
        .map_err(|e| bad(e.to_string()))?
        .into_os_string()
        .into_string()
        .map_err(|_| bad("the path is not UTF-8".to_owned()))
}
