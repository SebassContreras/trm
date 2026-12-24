//! The command line as a whole. `README.md` of this crate is checked against it.

use std::path::PathBuf;

use clap::Parser;

use crate::commands::Command;

const AFTER_HELP: &str = "\
PANE, TAB, PROJECT and JOB are a numeric id, a name or project/name. All but JOB can also be
@self: the pane this command runs in, its tab or its project.
Commands that end or delete something ask first. Without a terminal they need --yes.
Inside a trm pane, TRM_SOCKET and TRM_PANE_ID are already set.

Exit codes: 0 ok, 1 error, 2 usage, 3 not found, 4 timeout.";

#[derive(Parser)]
#[command(name = "trm", version, about = "Control a running trm", after_help = AFTER_HELP)]
pub struct Cli {
    /// Daemon socket (default: $TRM_SOCKET, then ~/.local/state/trm/daemon.sock).
    #[arg(long, global = true)]
    pub socket: Option<PathBuf>,
    #[command(subcommand)]
    pub command: Command,
}
