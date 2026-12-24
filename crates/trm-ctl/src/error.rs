//! What can go wrong in any command, and the exit code it ends with.

use std::path::PathBuf;

use trm_proto::{FrameError, ProtocolError};

#[derive(Debug, thiserror::Error)]
pub enum CtlError {
    #[error("cannot reach the trm daemon at {path}: {source} (is trm running?)")]
    Unreachable {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("connection to the daemon failed: {0}")]
    Frame(#[from] FrameError),
    #[error("the daemon closed the connection")]
    Closed,
    #[error("daemon error: {0}")]
    Daemon(#[from] ProtocolError),
    #[error("unexpected answer from the daemon: {0}")]
    Unexpected(String),
    #[error("no {kind} matches {selector:?}")]
    NotFound {
        kind: &'static str,
        selector: String,
    },
    #[error(
        "{selector:?} matches several {kind}s ({candidates}); use a numeric id or project/name"
    )]
    Ambiguous {
        kind: &'static str,
        selector: String,
        candidates: String,
    },
    #[error("pane {0} is not running; it starts when a trm window connects")]
    NotRunning(u64),
    #[error("pane {0} still has processes, and they cannot be killed")]
    Survived(u64),
    #[error("cannot write the output: {0}")]
    Output(#[source] std::io::Error),
    #[error("cancelled, nothing was changed")]
    Cancelled,
    #[error("{0}")]
    Usage(String),
    #[error("timed out")]
    Timeout,
}

impl CtlError {
    /// Stable process exit code, documented in `trm --help`.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Usage(_) => 2,
            Self::NotFound { .. } => 3,
            Self::Timeout => 4,
            _ => 1,
        }
    }
}
