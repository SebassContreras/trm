//! `trm tab`.

use clap::Subcommand;
use serde_json::json;
use trm_proto::{ClientMessage, Layout, ServerMessage, TabInfo};

use crate::{Conn, CtlError, answer, confirm::Confirm, output};

#[derive(Subcommand)]
pub enum Tab {
    /// List every tab.
    Ls {
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Change the title of a tab.
    Rename {
        /// Tab to rename.
        tab: String,
        /// Its new title.
        title: String,
    },
    /// Close a tab with its panes and end what runs in them.
    Close {
        /// Tab to close.
        tab: String,
        #[command(flatten)]
        confirm: Confirm,
    },
}

pub fn run(conn: &mut Conn, command: Tab) -> Result<(), CtlError> {
    match command {
        Tab::Ls { json } => ls(conn, json),
        Tab::Rename { tab, title } => {
            let tab = conn.workspace()?.tab(&tab)?.id;
            conn.request(
                &ClientMessage::RenameTab { tab, title },
                answer!(ServerMessage::TabUpdated { .. } => ()),
            )
        }
        Tab::Close { tab, confirm } => close(conn, &tab, &confirm),
    }
}

fn pane_ids(tab: &TabInfo) -> Vec<u64> {
    let panes = tab.layout.as_ref().map(Layout::panes).unwrap_or_default();
    panes.iter().map(|id| id.0).collect()
}

fn ls(conn: &mut Conn, json: bool) -> Result<(), CtlError> {
    let workspace = conn.workspace()?;
    let tabs = &workspace.tabs;
    if json {
        return output::json(
            &tabs
                .iter()
                .map(|tab| {
                    json!({
                        "id": tab.id.0,
                        "title": tab.title,
                        "project": workspace.project_name(tab.project),
                        "panes": pane_ids(tab),
                    })
                })
                .collect(),
        );
    }
    output::table(
        ["ID", "PROJECT", "TITLE", "PANES"],
        &tabs
            .iter()
            .map(|tab| {
                [
                    tab.id.0.to_string(),
                    workspace.project_name(tab.project).to_owned(),
                    tab.title.clone(),
                    pane_ids(tab)
                        .iter()
                        .map(u64::to_string)
                        .collect::<Vec<_>>()
                        .join(","),
                ]
            })
            .collect::<Vec<_>>(),
    )
}

fn close(conn: &mut Conn, selector: &str, confirm: &Confirm) -> Result<(), CtlError> {
    let workspace = conn.workspace()?;
    let info = workspace.tab(selector)?;
    let tab = info.id;
    let processes = conn.request(
        &ClientMessage::InspectTab { tab },
        answer!(ServerMessage::TabActivity { processes, .. } => processes),
    )?;
    if !processes.is_empty() {
        confirm.ask(&format!(
            "This closes tab {} ({}/{}) with {} pane(s) and ends {}.",
            tab.0,
            workspace.project_name(info.project),
            info.title,
            pane_ids(&info).len(),
            processes.join(", ")
        ))?;
    }
    conn.request(
        &ClientMessage::CloseTab { tab },
        answer!(ServerMessage::TabClosed { .. } => ()),
    )
}
