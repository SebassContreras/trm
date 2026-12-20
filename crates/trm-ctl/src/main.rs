use std::{
    io::{Read, Write},
    path::PathBuf,
    process::ExitCode,
    sync::mpsc::{RecvTimeoutError, sync_channel},
    thread,
    time::{Duration, Instant},
};

use clap::{Args, Parser, Subcommand};
use regex::Regex;
use serde_json::json;
use trm_ctl::{Conn, CtlError, Located, socket_path, unescape};
use trm_proto::{ClientMessage, MAX_PTY_CHUNK, MAX_SCREEN_HISTORY, ServerMessage};

const AFTER_HELP: &str = "\
PANE is a numeric id, a name, project/name, or @self (the pane this command runs in).
Inside a trm pane, TRM_SOCKET and TRM_PANE_ID are already set.

Exit codes: 0 ok, 1 error, 2 usage, 3 pane not found, 4 timeout.";

#[derive(Parser)]
#[command(name = "trm", version, about = "Control the panes of a running trm", after_help = AFTER_HELP)]
struct Cli {
    /// Daemon socket (default: $TRM_SOCKET, then ~/.local/state/trm/daemon.sock).
    #[arg(long, global = true)]
    socket: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List every pane.
    Ls {
        #[arg(long)]
        json: bool,
    },
    /// Type text into a pane. TEXT of `-` reads stdin.
    Send {
        pane: String,
        text: String,
        /// Press Enter after the text.
        #[arg(long)]
        enter: bool,
        /// Expand \n \r \t \e \\ and \xHH in TEXT, for control keys.
        #[arg(long)]
        raw: bool,
    },
    /// Print the current screen of a pane as text.
    Read {
        pane: String,
        /// Include this many lines of scrollback above the screen.
        #[arg(long, default_value_t = 0)]
        scrollback: u32,
        #[arg(long)]
        json: bool,
    },
    /// Block until a condition holds.
    Wait {
        pane: String,
        #[command(flatten)]
        until: Until,
        /// Give up after this many seconds (exit code 4).
        #[arg(long)]
        timeout: Option<u64>,
    },
}

#[derive(Args)]
#[group(required = true, multiple = false)]
struct Until {
    /// The pane printed nothing for this many milliseconds.
    #[arg(long, value_name = "MS")]
    idle: Option<u64>,
    /// The screen (or its last 1000 scrollback lines) matches this regex.
    #[arg(long = "match", value_name = "REGEX")]
    pattern: Option<String>,
    /// The pane's shell ended.
    #[arg(long)]
    exit: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("trm: {e}");
            ExitCode::from(e.exit_code())
        }
    }
}

fn run(cli: Cli) -> Result<(), CtlError> {
    let socket = socket_path(cli.socket)?;
    let mut conn = Conn::open(&socket)?;
    match cli.command {
        Command::Ls { json } => ls(&mut conn, json),
        Command::Send {
            pane,
            text,
            enter,
            raw,
        } => send(&mut conn, &pane, &text, enter, raw),
        Command::Read {
            pane,
            scrollback,
            json,
        } => read(&mut conn, &pane, scrollback, json),
        Command::Wait {
            pane,
            until,
            timeout,
        } => wait(conn, &pane, &until, timeout.map(Duration::from_secs)),
    }
}

fn ls(conn: &mut Conn, json: bool) -> Result<(), CtlError> {
    let panes = conn.panes()?;
    if json {
        let rows: Vec<_> = panes.iter().map(pane_json).collect();
        println!("{}", json!(rows));
    } else {
        println!("{:<5} {:<16} {:<20} STATE", "ID", "PROJECT", "NAME");
        for l in &panes {
            let state = if l.pane.running { "running" } else { "stopped" };
            println!(
                "{:<5} {:<16} {:<20} {state}",
                l.pane.id.0,
                l.project_name(),
                l.pane.name
            );
        }
    }
    Ok(())
}

fn pane_json(l: &Located) -> serde_json::Value {
    json!({
        "id": l.pane.id.0,
        "name": l.pane.name,
        "project": l.project_name(),
        "running": l.pane.running,
    })
}

fn send(conn: &mut Conn, pane: &str, text: &str, enter: bool, raw: bool) -> Result<(), CtlError> {
    let target = conn.resolve(pane)?;
    let mut data = if text == "-" {
        let mut buf = Vec::new();
        std::io::stdin()
            .read_to_end(&mut buf)
            .map_err(|e| CtlError::Usage(format!("cannot read stdin: {e}")))?;
        buf
    } else if raw {
        unescape(text)?
    } else {
        text.as_bytes().to_vec()
    };
    if enter {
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

fn read(conn: &mut Conn, pane: &str, scrollback: u32, json: bool) -> Result<(), CtlError> {
    let target = conn.resolve(pane)?;
    let answer = conn.call(&ClientMessage::ReadScreen {
        session: target.pane.id,
        history: scrollback.min(MAX_SCREEN_HISTORY),
    })?;
    let ServerMessage::ScreenText {
        history,
        mut lines,
        cursor_col,
        cursor_row,
        alt_screen,
        ..
    } = answer
    else {
        return Err(CtlError::Unexpected(format!("{answer:?}")));
    };
    // Blank rows below the last text are padding, not content.
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    if json {
        println!(
            "{}",
            json!({
                "pane": target.pane.id.0,
                "history": history,
                "lines": lines,
                "cursor": { "col": cursor_col, "row": cursor_row },
                "alt_screen": alt_screen,
            })
        );
    } else {
        let mut out = std::io::stdout().lock();
        for line in &lines {
            writeln!(out, "{line}").map_err(|e| CtlError::Usage(format!("stdout: {e}")))?;
        }
    }
    Ok(())
}

fn wait(
    mut conn: Conn,
    pane: &str,
    until: &Until,
    timeout: Option<Duration>,
) -> Result<(), CtlError> {
    let target = conn.resolve(pane)?;
    let session = target.pane.id;
    let deadline = timeout.map(|t| Instant::now() + t);
    let expired = || deadline.is_some_and(|d| Instant::now() >= d);

    if let Some(pattern) = &until.pattern {
        let regex = Regex::new(pattern)
            .map_err(|e| CtlError::Usage(format!("bad regex {pattern:?}: {e}")))?;
        loop {
            let answer = conn.call(&ClientMessage::ReadScreen {
                session,
                history: 1000,
            })?;
            if let ServerMessage::ScreenText { lines, .. } = answer
                && regex.is_match(&lines.join("\n"))
            {
                return Ok(());
            }
            if expired() {
                return Err(CtlError::Timeout);
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    // Idle and exit follow the live stream: attach, then read frames on a helper thread so a
    // timeout never interrupts a frame halfway.
    conn.call(&ClientMessage::Attach { session })?;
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
    let idle = until.idle.map(Duration::from_millis);
    let mut last_output = Instant::now();
    loop {
        let mut slice = Duration::from_millis(50);
        if let Some(d) = deadline {
            slice = slice.min(d.saturating_duration_since(Instant::now()));
        }
        match rx.recv_timeout(slice) {
            Ok(Ok(ServerMessage::PtyOutput { session: s, .. })) if s == session => {
                last_output = Instant::now();
            }
            Ok(Ok(ServerMessage::SessionExited { session: s, .. })) if s == session => {
                return if until.exit {
                    Ok(())
                } else {
                    Err(CtlError::Unexpected("the pane's shell ended".to_owned()))
                };
            }
            Ok(Ok(ServerMessage::Error(e))) => return Err(e.into()),
            Ok(Ok(_)) => {}
            Ok(Err(e)) => return Err(e),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(CtlError::Closed),
        }
        if idle.is_some_and(|d| last_output.elapsed() >= d) {
            return Ok(());
        }
        if expired() {
            return Err(CtlError::Timeout);
        }
    }
}
