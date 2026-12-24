//! `trm template`: the global one. That of a single project is left to the window.

use clap::Subcommand;
use serde_json::json;
use trm_proto::{
    ClientMessage, LayoutTemplate, ProtocolError, ServerMessage, WorkbenchScope, WorkspaceTemplate,
};

use crate::{Conn, CtlError, answer, confirm::Confirm, output, select::InProject};

const SCOPE: WorkbenchScope = WorkbenchScope::Global;

#[derive(Subcommand)]
pub enum Template {
    /// Show the saved template.
    Show {
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Save the tabs and panes of a project as the template.
    Save {
        #[command(flatten)]
        inside: InProject,
        /// Keep the commands the panes were opened with. They may hold secrets.
        #[arg(long)]
        commands: bool,
        #[command(flatten)]
        confirm: Confirm,
    },
    /// Open the tabs and panes of the template in a project, next to those it has.
    Apply {
        #[command(flatten)]
        inside: InProject,
    },
}

pub fn run(conn: &mut Conn, command: Template) -> Result<(), CtlError> {
    match command {
        Template::Show { json } => {
            show(&saved(conn)?.ok_or(ProtocolError::TemplateNotFound)?, json)
        }
        Template::Save {
            inside,
            commands,
            confirm,
        } => {
            let from = conn.workspace()?.project(&inside.project)?.id;
            if saved(conn)?.is_some() {
                confirm.ask("This replaces the saved template.")?;
            }
            conn.request(
                &ClientMessage::SaveTemplate {
                    scope: SCOPE,
                    from,
                    include_commands: commands,
                },
                answer!(ServerMessage::TemplateSaved { .. } => ()),
            )
        }
        Template::Apply { inside } => {
            let project = conn.workspace()?.project(&inside.project)?.id;
            let panes = conn.request(
                &ClientMessage::ApplyTemplate {
                    project,
                    scope: SCOPE,
                },
                answer!(ServerMessage::TemplateApplied { panes, .. } => panes),
            )?;
            output::table(
                ["ID", "NAME", "STATE"],
                &panes
                    .into_iter()
                    .map(|pane| {
                        let state = if pane.running { "running" } else { "failed" };
                        [pane.id.0.to_string(), pane.name, state.to_owned()]
                    })
                    .collect::<Vec<_>>(),
            )
        }
    }
}

fn saved(conn: &mut Conn) -> Result<Option<WorkspaceTemplate>, CtlError> {
    conn.request(
        &ClientMessage::GetTemplate { scope: SCOPE },
        answer!(ServerMessage::Template { template, .. } => template),
    )
}

/// The panes of a tab as `(name, command)`.
fn panes(layout: &LayoutTemplate) -> Vec<(&str, Option<String>)> {
    match layout {
        LayoutTemplate::Pane(pane) => {
            let command = pane.command.as_ref().map(|argv| argv.join(" "));
            vec![(&pane.name, command)]
        }
        LayoutTemplate::Split { first, second, .. } => {
            let mut all = panes(first);
            all.extend(panes(second));
            all
        }
    }
}

fn show(template: &WorkspaceTemplate, json: bool) -> Result<(), CtlError> {
    let rows: Vec<_> = template
        .tabs
        .iter()
        .flat_map(|tab| {
            panes(&tab.layout)
                .into_iter()
                .map(|pane| (&tab.title, pane))
        })
        .collect();
    if json {
        return output::json(
            &rows
                .iter()
                .map(|(tab, (name, command))| {
                    json!({ "tab_title": tab, "name": name, "command": command })
                })
                .collect(),
        );
    }
    output::table(
        ["TAB", "PANE", "COMMAND"],
        &rows
            .into_iter()
            .map(|(tab, (name, command))| {
                [tab.clone(), name.to_owned(), command.unwrap_or_default()]
            })
            .collect::<Vec<_>>(),
    )
}
