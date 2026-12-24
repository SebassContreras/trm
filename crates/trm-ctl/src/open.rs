//! `trm open`: starts an agent or a shell in a new pane, next to an existing one or in a new tab.

use std::path::{Path, PathBuf};

use clap::{Args, ValueEnum};
use trm_ctl::{Conn, CtlError};
use trm_proto::{
    AgentCronCommand, AgentKind, ClientMessage, CronCommand, CronMode, CronPermission, Placement,
    ServerMessage, SessionId, TabId,
};

/// Size until a window shows the pane and resizes it.
const COLS: u16 = 120;
const ROWS: u16 = 30;

#[derive(Args)]
pub struct Open {
    /// What runs in the pane.
    program: Program,
    /// First prompt of the agent, or command typed into the shell. `-` reads stdin.
    text: Option<String>,
    /// Open it in a new tab of the project instead of as a column of the current tab.
    #[arg(long)]
    new_tab: bool,
    /// Pane whose tab and project are used.
    #[arg(long, value_name = "PANE", default_value = "@self")]
    at: String,
    /// Name of the pane, and title of the new tab.
    #[arg(long)]
    name: Option<String>,
    /// Folder to start in: the project's root (the default) or a folder of one of its git worktrees.
    #[arg(long, value_name = "DIR")]
    cwd: Option<PathBuf>,
    /// Model of the agent (claude and agy).
    #[arg(long)]
    model: Option<String>,
    /// Reasoning effort of the agent (claude and agy).
    #[arg(long)]
    effort: Option<Effort>,
    /// Permission mode of the agent (opencode only takes `auto`).
    #[arg(long)]
    mode: Option<Mode>,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Program {
    Claude,
    Agy,
    Opencode,
    Shell,
}

impl Program {
    fn agent(self) -> Option<AgentKind> {
        match self {
            Self::Claude => Some(AgentKind::Claude),
            Self::Agy => Some(AgentKind::Agy),
            Self::Opencode => Some(AgentKind::Opencode),
            Self::Shell => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Effort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl Effort {
    fn name(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Mode {
    Auto,
    AcceptEdits,
    Plan,
}

/// How the daemon has to start the pane.
#[derive(Debug, PartialEq, Eq)]
struct Launch {
    argv: Option<Vec<String>>,
    /// Typed into the shell once it is open.
    typed: Option<String>,
}

/// Opens the pane and prints its id, which every other command takes.
pub fn run(conn: &mut Conn, mut open: Open) -> Result<(), CtlError> {
    if open.text.as_deref() == Some("-") {
        let text = String::from_utf8(crate::read_stdin()?)
            .map_err(|e| CtlError::Usage(format!("stdin is not UTF-8: {e}")))?;
        open.text = Some(text);
    }
    let launch = launch(&open)?;
    let cwd = open.cwd.as_deref().map(absolute).transpose()?;
    let agent = open.program.agent().map(AgentKind::name);
    let name = open.name.as_deref().or(agent);

    let at = conn.resolve(&open.at)?;
    let pane = if open.new_tab {
        let project = at
            .project
            .ok_or_else(|| CtlError::NotFound(open.at.clone()))?;
        let created = conn.call(&ClientMessage::CreateTab {
            project: project.id,
            title: name.unwrap_or("shell").to_owned(),
        })?;
        let ServerMessage::TabCreated { tab } = created else {
            return Err(CtlError::Unexpected(format!("{created:?}")));
        };
        match create_pane(conn, tab.id, name, launch.argv, cwd) {
            Ok(pane) => pane,
            Err(e) => {
                // The pane's error is the one to report; an empty tab is all that could remain.
                let _ = conn.call(&ClientMessage::CloseTab { tab: tab.id });
                return Err(e);
            }
        }
    } else {
        create_pane(conn, at.pane.tab, name, launch.argv, cwd)?
    };
    if let Some(line) = launch.typed {
        // The tty holds the input until the shell is ready to read it.
        conn.send(&ClientMessage::PtyInput {
            session: pane,
            data: format!("{line}\n").into_bytes(),
        })?;
        conn.flush()?;
    }
    println!("{}", pane.0);
    Ok(())
}

fn create_pane(
    conn: &mut Conn,
    tab: TabId,
    name: Option<&str>,
    command: Option<Vec<String>>,
    cwd: Option<String>,
) -> Result<SessionId, CtlError> {
    let answer = conn.call(&ClientMessage::CreatePane {
        tab,
        name: name.map(str::to_owned),
        cols: COLS,
        rows: ROWS,
        placement: Placement::ColumnsEqual,
        command,
        cwd,
    })?;
    match answer {
        ServerMessage::PaneCreated { pane, .. } => Ok(pane.id),
        other => Err(CtlError::Unexpected(format!("{other:?}"))),
    }
}

/// The daemon runs elsewhere, so a relative folder means nothing to it.
fn absolute(dir: &Path) -> Result<String, CtlError> {
    let bad = |reason: String| CtlError::Usage(format!("--cwd {}: {reason}", dir.display()));
    dir.canonicalize()
        .map_err(|e| bad(e.to_string()))?
        .into_os_string()
        .into_string()
        .map_err(|_| bad("the path is not UTF-8".to_owned()))
}

/// Agents get the same command line as the scheduled jobs that open a pane.
fn launch(open: &Open) -> Result<Launch, CtlError> {
    let text = open.text.as_deref().unwrap_or_default().trim();
    let command = match open.program.agent() {
        None if open.model.is_some() || open.effort.is_some() || open.mode.is_some() => {
            return Err(CtlError::Usage(
                "a shell takes no --model, --effort or --mode".to_owned(),
            ));
        }
        None => CronCommand::shell(text),
        Some(AgentKind::Opencode)
            if open.model.is_some()
                || open.effort.is_some()
                || open.mode.is_some_and(|mode| mode != Mode::Auto) =>
        {
            return Err(CtlError::Usage(
                "opencode takes no --model or --effort, and only --mode auto".to_owned(),
            ));
        }
        Some(agent) => {
            let mut spec = AgentCronCommand::new(agent, text);
            spec.model = open.model.clone();
            spec.effort = open.effort.map(|effort| effort.name().to_owned());
            spec.permission = match open.mode {
                None => CronPermission::Standard,
                Some(Mode::Auto) => CronPermission::Auto,
                Some(Mode::AcceptEdits) => CronPermission::AcceptEdits,
                Some(Mode::Plan) => CronPermission::Plan,
            };
            CronCommand::Agent(Box::new(spec))
        }
    };
    // Unlike a scheduled job, a pane may start with nothing to do.
    if !text.is_empty() {
        command
            .validate(CronMode::PersistentPane)
            .map_err(CtlError::Usage)?;
    }
    let argv = command.agent_argv(CronMode::PersistentPane);
    let typed = (argv.is_none() && !text.is_empty())
        .then(|| command.to_shell_line(CronMode::PersistentPane));
    Ok(Launch { argv, typed })
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        open: Open,
    }

    fn launch_of(args: &[&str]) -> Result<Launch, CtlError> {
        let args = std::iter::once("open").chain(args.iter().copied());
        let cli = Cli::try_parse_from(args).map_err(|e| CtlError::Usage(e.to_string()))?;
        launch(&cli.open)
    }

    fn argv(args: &[&str]) -> Result<Vec<String>, CtlError> {
        Ok(launch_of(args)?.argv.unwrap_or_default())
    }

    #[test]
    fn each_agent_gets_its_prompt_and_options() -> Result<(), CtlError> {
        assert_eq!(
            argv(&["claude", "fix it", "--model", "opus", "--mode", "plan"])?,
            [
                "claude",
                "--model",
                "opus",
                "--permission-mode",
                "plan",
                "fix it"
            ]
        );
        assert_eq!(
            argv(&["claude", "fix it", "--effort", "medium"])?,
            ["claude", "--effort", "medium", "fix it"]
        );
        assert_eq!(
            argv(&["agy", "fix it", "--mode", "auto"])?,
            ["agy", "--mode", "auto", "--prompt-interactive", "fix it"]
        );
        assert_eq!(
            argv(&["opencode", "fix it", "--mode", "auto"])?,
            ["opencode", "--standalone", "--auto", "--prompt=fix it"]
        );
        // `trm open claude -- "- a list"`: neither trm nor claude takes it for a flag.
        assert_eq!(
            argv(&["claude", "--", "- a list"])?,
            ["claude", "--", "- a list"]
        );
        Ok(())
    }

    #[test]
    fn agents_start_without_a_prompt() -> Result<(), CtlError> {
        assert_eq!(argv(&["claude"])?, ["claude"]);
        assert_eq!(argv(&["agy"])?, ["agy"]);
        assert_eq!(argv(&["opencode"])?, ["opencode", "--standalone"]);
        Ok(())
    }

    #[test]
    fn a_shell_is_typed_its_command() -> Result<(), CtlError> {
        let shell = |typed: Option<&str>| Launch {
            argv: None,
            typed: typed.map(str::to_owned),
        };
        assert_eq!(launch_of(&["shell"])?, shell(None));
        assert_eq!(launch_of(&["shell", "ls | wc"])?, shell(Some("ls | wc")));
        Ok(())
    }

    #[test]
    fn options_a_program_would_ignore_are_refused() {
        for args in [
            ["shell", "--model", "opus"],
            ["shell", "--effort", "low"],
            ["shell", "--mode", "auto"],
            ["opencode", "--effort", "low"],
            ["opencode", "--model", "opus"],
            ["opencode", "--mode", "plan"],
            ["opencode", "--mode", "accept-edits"],
        ] {
            assert!(
                matches!(launch_of(&args), Err(CtlError::Usage(_))),
                "{args:?}"
            );
        }
    }
}
