//! `trm worktree`. Git itself lists and removes them.

use clap::Subcommand;
use trm_proto::{ClientMessage, ServerMessage};

use crate::{Conn, CtlError, answer, output, select::InProject};

#[derive(Subcommand)]
pub enum Worktree {
    /// Create a worktree with its branch and print its folder, which `trm open --cwd` takes.
    Add {
        /// Name of the branch.
        name: String,
        #[command(flatten)]
        inside: InProject,
    },
}

pub fn run(conn: &mut Conn, command: Worktree) -> Result<(), CtlError> {
    let Worktree::Add { name, inside } = command;
    let project = conn.workspace()?.project(&inside.project)?.id;
    let path = conn.request(
        &ClientMessage::CreateWorktree { project, name },
        answer!(ServerMessage::WorktreeCreated { worktree, .. } => worktree.path),
    )?;
    output::text(&format!("{path}\n"))
}
