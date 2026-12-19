use std::{path::PathBuf, process::ExitCode};

use clap::{Parser, Subcommand};
use trm_daemon::{connect::connect, paths::default_socket_path, serve::serve};

#[derive(Parser)]
#[command(version, about = "trm headless daemon")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the daemon in the foreground (used by `connect`; usually not run by hand).
    Serve {
        /// Unix socket path; defaults to $HOME/.local/state/trm/daemon.sock.
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Leave the caller's session first so the daemon outlives it.
        #[arg(long)]
        detach: bool,
    },
    /// Bridge stdin/stdout to the daemon socket, starting the daemon if needed.
    Connect {
        #[arg(long)]
        socket: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("trm-daemon: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), String> {
    let resolve = |socket: Option<PathBuf>| match socket {
        Some(path) => Ok(path),
        None => default_socket_path().map_err(|e| e.to_string()),
    };
    match cli.command {
        Command::Serve { socket, detach } => {
            serve(&resolve(socket)?, detach).map_err(|e| e.to_string())
        }
        Command::Connect { socket } => {
            let exe = std::env::current_exe()
                .map_err(|e| format!("cannot locate own executable: {e}"))?;
            connect(&resolve(socket)?, &exe).map_err(|e| e.to_string())
        }
    }
}
