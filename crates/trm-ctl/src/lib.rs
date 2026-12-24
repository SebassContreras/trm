//! The `trm` command line: a client of the daemon socket.
//! The only dependency on the rest of the workspace is the wire protocol.

mod cli;
mod client;
pub mod commands;
mod confirm;
mod error;
mod output;
mod report;
mod select;

pub use cli::Cli;
pub use client::Conn;
pub use error::CtlError;
