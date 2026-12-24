//! `trm open`: starts an agent or a shell in a new pane, next to an existing one or in a new tab.

use std::path::PathBuf;

use clap::Args;
use trm_proto::{
    AgentKind, ClientMessage, CronMode, Placement, ProjectId, ServerMessage, SessionId, TabId,
};

use super::{
    absolute,
    launch::{AgentOptions, Program},
    text_or_stdin,
};
use crate::{Conn, CtlError, answer, output, select::SELF};

/// Size until a window shows the pane and resizes it.
const COLS: u16 = 120;
const ROWS: u16 = 30;

#[derive(Args)]
pub struct Open {
    /// What runs in the pane.
    program: Program,
    /// First prompt of the agent, or command typed into the shell. `-` reads stdin.
    text: Option<String>,
    /// Open it as a column of the tab of this pane.
    #[arg(long, value_name = "PANE", default_value = "@self", conflicts_with_all = ["new_tab", "project"])]
    at: String,
    /// Open it in a new tab.
    #[arg(long)]
    new_tab: bool,
    /// Open it in a new tab of this project.
    #[arg(long)]
    project: Option<String>,
    /// Name of the pane, and title of the new tab.
    #[arg(long)]
    name: Option<String>,
    /// Folder to start in: the project's root (the default) or a folder of one of its git worktrees.
    #[arg(long, value_name = "DIR")]
    cwd: Option<PathBuf>,
    #[command(flatten)]
    options: AgentOptions,
}

/// How the daemon has to start the pane.
#[derive(Debug, PartialEq, Eq)]
struct Launch {
    argv: Option<Vec<String>>,
    /// Typed into the shell once it is open.
    typed: Option<String>,
}

/// Opens the pane and prints its id, which every other command takes.
pub fn run(conn: &mut Conn, open: Open) -> Result<(), CtlError> {
    let cwd = open
        .cwd
        .as_deref()
        .map(|dir| absolute("--cwd", dir))
        .transpose()?;
    let agent = open.program.agent().map(AgentKind::name);
    let name = open.name.as_deref().or(agent);
    let text = text_or_stdin(open.text.unwrap_or_default())?;
    let launch = launch(open.program, &text, open.options)?;

    let workspace = conn.workspace()?;
    let own_project = open.new_tab.then_some(SELF);
    let pane = match open.project.as_deref().or(own_project) {
        Some(project) => {
            let project = workspace.project(project)?.id;
            create_tab_with_pane(conn, project, name, launch.argv, cwd)?
        }
        None => {
            let tab = workspace.pane(&open.at)?.pane.tab;
            create_pane(conn, tab, name, launch.argv, cwd)?
        }
    };
    if let Some(line) = launch.typed {
        // The tty holds the input until the shell is ready to read it.
        conn.send(&ClientMessage::PtyInput {
            session: pane,
            data: format!("{line}\n").into_bytes(),
        })?;
        conn.flush()?;
    }
    output::text(&format!("{}\n", pane.0))
}

fn create_tab_with_pane(
    conn: &mut Conn,
    project: ProjectId,
    name: Option<&str>,
    command: Option<Vec<String>>,
    cwd: Option<String>,
) -> Result<SessionId, CtlError> {
    let tab = conn.request(
        &ClientMessage::CreateTab {
            project,
            title: name.unwrap_or("shell").to_owned(),
        },
        answer!(ServerMessage::TabCreated { tab } => tab.id),
    )?;
    create_pane(conn, tab, name, command, cwd).inspect_err(|_| {
        // The pane's error is the one to report; an empty tab is all that could remain.
        let _ = conn.request(
            &ClientMessage::CloseTab { tab },
            answer!(ServerMessage::TabClosed { .. } => ()),
        );
    })
}

fn create_pane(
    conn: &mut Conn,
    tab: TabId,
    name: Option<&str>,
    command: Option<Vec<String>>,
    cwd: Option<String>,
) -> Result<SessionId, CtlError> {
    conn.request(
        &ClientMessage::CreatePane {
            tab,
            name: name.map(str::to_owned),
            cols: COLS,
            rows: ROWS,
            placement: Placement::ColumnsEqual,
            command,
            cwd,
        },
        answer!(ServerMessage::PaneCreated { pane, .. } => pane.id),
    )
}

/// Agents get the same command line as the scheduled jobs that open a pane.
fn launch(program: Program, text: &str, options: AgentOptions) -> Result<Launch, CtlError> {
    let text = text.trim();
    let mut command = program.command(text);
    options.apply(&mut command, CronMode::PersistentPane)?;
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
        let open = cli.open;
        launch(
            open.program,
            open.text.as_deref().unwrap_or_default(),
            open.options,
        )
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
