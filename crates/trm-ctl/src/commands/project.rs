//! `trm project`. Deleting the folder of a project is left to the window, which asks for its name.

use std::path::{Path, PathBuf};

use clap::Subcommand;
use serde_json::json;
use trm_proto::{ClientMessage, ServerMessage};

use super::{absolute, cron::jobs};
use crate::{Conn, CtlError, answer, confirm::Confirm, output, select::Workspace};

#[derive(Subcommand)]
pub enum Project {
    /// List the open projects.
    Ls {
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Add a folder as a project, or open again the closed one it had, and print its id.
    Add {
        /// Folder of the project.
        dir: PathBuf,
        /// Name of the project (default: the name of the folder).
        #[arg(long)]
        name: Option<String>,
    },
    /// End what runs in a project and hide it. `trm project add` opens it again as it was.
    Close {
        /// Project to close.
        project: String,
        #[command(flatten)]
        confirm: Confirm,
    },
    /// Delete the tabs, panes and scheduled jobs of a project. Its folder stays.
    Rm {
        /// Project to delete.
        project: String,
        #[command(flatten)]
        confirm: Confirm,
    },
}

pub fn run(conn: &mut Conn, command: Project) -> Result<(), CtlError> {
    match command {
        Project::Ls { json } => ls(conn, json),
        Project::Add { dir, name } => add(conn, &dir, name),
        Project::Close { project, confirm } => {
            let workspace = conn.workspace()?;
            let project = workspace.project(&project)?;
            let (tabs, panes, crons) = contents(conn, &workspace, project.id)?;
            confirm.ask(&format!(
                "This closes project {}: it ends {panes} pane(s) in {tabs} tab(s) and pauses \
                 {crons} scheduled job(s).",
                project.name
            ))?;
            conn.request(
                &ClientMessage::CloseProject {
                    project: project.id,
                },
                answer!(ServerMessage::ProjectClosed { .. } => ()),
            )
        }
        Project::Rm { project, confirm } => {
            let workspace = conn.workspace()?;
            let project = workspace.project(&project)?;
            let (tabs, panes, crons) = contents(conn, &workspace, project.id)?;
            confirm.ask(&format!(
                "This deletes project {} from trm for good: {tabs} tab(s), {panes} pane(s) and \
                 {crons} scheduled job(s) with their runs.",
                project.name
            ))?;
            conn.request(
                &ClientMessage::RemoveProject {
                    project: project.id,
                },
                answer!(ServerMessage::ProjectRemoved { .. } => ()),
            )
        }
    }
}

/// How many tabs, panes and scheduled jobs a project has.
fn contents(
    conn: &mut Conn,
    workspace: &Workspace,
    project: trm_proto::ProjectId,
) -> Result<(usize, usize, usize), CtlError> {
    let crons = jobs(conn)?
        .iter()
        .filter(|job| job.project == Some(project))
        .count();
    Ok((
        workspace.tabs_of(project).count(),
        workspace.panes_of(project),
        crons,
    ))
}

fn ls(conn: &mut Conn, json: bool) -> Result<(), CtlError> {
    let workspace = conn.workspace()?;
    let projects = &workspace.projects;
    if json {
        return output::json(
            &projects
                .iter()
                .map(|p| {
                    json!({
                        "id": p.id.0,
                        "name": p.name,
                        "root": p.root,
                        "tabs": workspace.tabs_of(p.id).map(|tab| tab.id.0).collect::<Vec<_>>(),
                        "panes": workspace.panes_of(p.id),
                    })
                })
                .collect(),
        );
    }
    output::table(
        ["ID", "NAME", "TABS", "PANES", "ROOT"],
        &projects
            .iter()
            .map(|p| {
                [
                    p.id.0.to_string(),
                    p.name.clone(),
                    workspace.tabs_of(p.id).count().to_string(),
                    workspace.panes_of(p.id).to_string(),
                    p.root.clone(),
                ]
            })
            .collect::<Vec<_>>(),
    )
}

fn add(conn: &mut Conn, dir: &Path, name: Option<String>) -> Result<(), CtlError> {
    let root = absolute("DIR", dir)?;
    let name = name
        .or_else(|| Some(Path::new(&root).file_name()?.to_str()?.to_owned()))
        .ok_or_else(|| CtlError::Usage("this folder has no name; pass --name".to_owned()))?;
    let id = conn.request(
        &ClientMessage::CreateProject { name, root },
        answer!(ServerMessage::ProjectCreated { project } => project.id),
    )?;
    output::text(&format!("{}\n", id.0))
}
