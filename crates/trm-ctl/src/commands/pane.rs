//! `trm ls`, `trm send`, `trm read` and `trm close`.

use clap::Args;
use serde_json::json;
use trm_proto::{
    ClientMessage, MAX_PTY_CHUNK, MAX_SCREEN_HISTORY, ProcessInfo, ProcessState, ServerMessage,
    SessionId, TabId,
};

use super::{agent::status_name, read_stdin, text_or_stdin};
use crate::{Conn, CtlError, answer, confirm::Confirm, output};

#[derive(Args)]
pub struct Ls {
    /// Print JSON instead of text.
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
pub struct Send {
    /// Pane to type into.
    pane: String,
    /// What to type.
    text: String,
    /// Press Enter after the text.
    #[arg(long)]
    enter: bool,
    /// Expand \n \r \t \e \\ and \xHH in TEXT, for control keys.
    #[arg(long)]
    raw: bool,
    /// Submit TEXT safely as an agent prompt (bracketed paste + Enter; refuses open dialogs and drafts).
    #[arg(long, conflicts_with_all = ["enter", "raw"])]
    prompt: bool,
    /// Override a half-typed draft warning when using --prompt.
    #[arg(long, requires = "prompt")]
    force: bool,
}

#[derive(Args)]
pub struct Read {
    /// Pane to read.
    pane: String,
    /// Include this many lines of scrollback above the screen.
    #[arg(long, value_name = "LINES", default_value_t = 0)]
    scrollback: u32,
    /// Print JSON instead of text.
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
pub struct Close {
    /// Pane to close, or the id of a closed one that `trm ls` still lists.
    pane: String,
    #[command(flatten)]
    confirm: Confirm,
}

fn processes(conn: &mut Conn) -> Result<Vec<ProcessInfo>, CtlError> {
    conn.request(
        &ClientMessage::ListProcesses,
        answer!(ServerMessage::Processes { processes } => processes),
    )
}

/// Agents are started with long inline settings, and only `--json` needs them all.
const COMMAND_WIDTH: usize = 60;

/// A pane as `trm ls` shows it.
struct Row {
    id: SessionId,
    project: String,
    tab: Option<TabId>,
    tab_title: String,
    name: String,
    state: &'static str,
    process: Option<ProcessInfo>,
}

impl Row {
    fn command(&self) -> String {
        let Some(process) = &self.process else {
            return String::new();
        };
        match (process.agent, &process.foreground_cmd) {
            (Some((kind, status)), _) => format!("{} ({})", kind.name(), status_name(status)),
            (None, command) => command
                .iter()
                .flat_map(|c| c.chars())
                .take(COMMAND_WIDTH)
                .collect(),
        }
    }
}

/// The panes, then the closed ones that did not end.
fn rows(conn: &mut Conn) -> Result<Vec<Row>, CtlError> {
    let workspace = conn.workspace()?;
    let mut processes = processes(conn)?;
    let mut rows: Vec<Row> = workspace
        .located()
        .map(|l| {
            let process = processes
                .iter()
                .position(|p| p.session == l.pane.id && p.state == ProcessState::Running)
                .map(|index| processes.swap_remove(index));
            Row {
                id: l.pane.id,
                project: l.project_name().to_owned(),
                tab: Some(l.pane.tab),
                tab_title: l.tab_title().to_owned(),
                name: l.pane.name,
                state: if l.pane.running { "running" } else { "stopped" },
                process,
            }
        })
        .collect();
    processes.retain(|p| p.state == ProcessState::Closing);
    processes.sort_by_key(|p| p.session.0);
    rows.extend(processes.into_iter().map(|p| Row {
        id: p.session,
        project: p.project.clone(),
        tab: None,
        tab_title: p.tab.clone(),
        name: p.pane_name.clone(),
        state: "closing",
        process: Some(p),
    }));
    Ok(rows)
}

pub fn ls(conn: &mut Conn, args: Ls) -> Result<(), CtlError> {
    let rows = rows(conn)?;
    if args.json {
        return output::json(
            &rows
                .iter()
                .map(|row| {
                    let process = row.process.as_ref();
                    let agent = process.and_then(|p| p.agent);
                    json!({
                        "id": row.id.0,
                        "name": row.name,
                        "project": row.project,
                        "tab": row.tab.map(|tab| tab.0),
                        "tab_title": row.tab_title,
                        "state": row.state,
                        "agent": agent.map(|(kind, _)| kind.name()),
                        "agent_status": agent.map(|(_, status)| status_name(status)),
                        "command": process.and_then(|p| p.foreground_cmd.as_deref()),
                        "pid": process.map(|p| p.pid),
                        "started": process.map(|p| p.started),
                    })
                })
                .collect(),
        );
    }
    output::table(
        ["ID", "PROJECT", "TAB", "NAME", "STATE", "COMMAND"],
        &rows
            .into_iter()
            .map(|row| {
                let command = row.command();
                [
                    row.id.0.to_string(),
                    row.project,
                    row.tab_title,
                    row.name,
                    row.state.to_owned(),
                    command,
                ]
            })
            .collect::<Vec<_>>(),
    )
}

pub fn close(conn: &mut Conn, args: Close) -> Result<(), CtlError> {
    let target = match conn.resolve(&args.pane) {
        Ok(target) => target,
        Err(CtlError::NotFound { kind, selector }) => {
            let id = selector.parse().ok().map(SessionId);
            return match closing(conn, id)? {
                Some(session) => kill(conn, session),
                None => Err(CtlError::NotFound { kind, selector }),
            };
        }
        Err(e) => return Err(e),
    };
    let session = target.pane.id;
    if target.pane.running {
        let processes = conn.request(
            &ClientMessage::InspectPane { session },
            answer!(ServerMessage::PaneActivity { processes, .. } => processes),
        )?;
        if !processes.is_empty() {
            args.confirm.ask(&format!(
                "This closes pane {} ({}/{}) and ends {}.",
                session.0,
                target.project_name(),
                target.pane.name,
                processes.join(", ")
            ))?;
        }
    }
    conn.request(
        &ClientMessage::ClosePane { session },
        answer!(ServerMessage::PaneClosed { .. } => ()),
    )
}

/// `id`, if it is a closed pane whose processes did not end.
fn closing(conn: &mut Conn, id: Option<SessionId>) -> Result<Option<SessionId>, CtlError> {
    Ok(processes(conn)?
        .iter()
        .find(|p| Some(p.session) == id && p.state == ProcessState::Closing)
        .map(|p| p.session))
}

/// Kills what is left of a closed pane. The daemon answers the same if it could not.
fn kill(conn: &mut Conn, session: SessionId) -> Result<(), CtlError> {
    conn.request(
        &ClientMessage::KillSession { session },
        answer!(ServerMessage::SessionKilled { .. } => ()),
    )?;
    match closing(conn, Some(session))? {
        None => Ok(()),
        Some(_) => Err(CtlError::Survived(session.0)),
    }
}

pub fn send(conn: &mut Conn, args: Send) -> Result<(), CtlError> {
    let target = conn.resolve_running(&args.pane)?;
    if args.prompt {
        let text = text_or_stdin(args.text)?;
        return conn.request(
            &ClientMessage::SendPrompt {
                session: target.pane.id,
                text,
                force: args.force,
            },
            answer!(ServerMessage::PromptSent { .. } => ()),
        );
    }
    let mut data = if args.text == "-" {
        read_stdin()?
    } else if args.raw {
        unescape(&args.text)?
    } else {
        args.text.as_bytes().to_vec()
    };
    if args.enter {
        data.push(b'\r');
    }
    for chunk in data.chunks(MAX_PTY_CHUNK) {
        conn.send(&ClientMessage::PtyInput {
            session: target.pane.id,
            data: chunk.to_vec(),
        })?;
    }
    conn.flush()
}

pub fn read(conn: &mut Conn, args: Read) -> Result<(), CtlError> {
    let target = conn.resolve_running(&args.pane)?;
    let (history, mut lines, cursor, alt_screen) = conn.request(
        &ClientMessage::ReadScreen {
            session: target.pane.id,
            history: args.scrollback.min(MAX_SCREEN_HISTORY),
        },
        answer!(ServerMessage::ScreenText {
            history, lines, cursor_col, cursor_row, alt_screen, ..
        } => (history, lines, (cursor_col, cursor_row), alt_screen)),
    )?;
    // Blank rows below the last text are padding, not content.
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    if args.json {
        return output::json(&json!({
            "pane": target.pane.id.0,
            "history": history,
            "lines": lines,
            "cursor": { "col": cursor.0, "row": cursor.1 },
            "alt_screen": alt_screen,
        }));
    }
    let mut screen = lines.join("\n");
    if !lines.is_empty() {
        screen.push('\n');
    }
    output::text(&screen)
}

/// Expands `\n \r \t \e \\ \xHH` so scripts can send control keys with `--raw`.
fn unescape(text: &str) -> Result<Vec<u8>, CtlError> {
    let bad = |what: &str| CtlError::Usage(format!("bad escape in --raw text: {what}"));
    let mut out = Vec::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            let mut buf = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            continue;
        }
        match chars.next() {
            Some('n') => out.push(b'\n'),
            Some('r') => out.push(b'\r'),
            Some('t') => out.push(b'\t'),
            Some('e') => out.push(0x1b),
            Some('\\') => out.push(b'\\'),
            Some('x') => {
                let hex: String = chars.by_ref().take(2).collect();
                let byte = Some(&hex)
                    .filter(|h| h.len() == 2)
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
                    .ok_or_else(|| bad(&format!("\\x{hex}")))?;
                out.push(byte);
            }
            Some(other) => return Err(bad(&format!("\\{other}"))),
            None => return Err(bad("trailing backslash")),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_escapes_expand() -> Result<(), CtlError> {
        assert_eq!(unescape("a\\n\\x03\\e[A\\\\")?, b"a\n\x03\x1b[A\\");
        assert!(unescape("\\q").is_err());
        assert!(unescape("\\x4").is_err());
        assert!(unescape("end\\").is_err());
        Ok(())
    }
}
