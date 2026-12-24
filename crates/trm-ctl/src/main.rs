use std::process::ExitCode;

use clap::Parser;
use trm_ctl::Cli;

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command.run(cli.socket) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("trm: {e}");
            ExitCode::from(e.exit_code())
        }
    }
}
