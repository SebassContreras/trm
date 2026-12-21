use std::{io, path::PathBuf, process::ExitStatus};

use trm_proto::{CronJobId, FrameError, ProjectId, TabId};

#[derive(Debug, thiserror::Error)]
pub enum PathError {
    #[error("HOME is not set, so the default socket location cannot be derived; pass --socket")]
    HomeNotSet,
    #[error("socket path {0} has no parent directory")]
    NoParent(PathBuf),
    #[error("cannot prepare directory {path}: {source}")]
    Prepare { path: PathBuf, source: io::Error },
    #[error("directory {path} has mode {mode:o}; it must not be accessible by group or others")]
    InsecureDir { path: PathBuf, mode: u32 },
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("workspace database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("cannot encode or decode a stored layout: {0}")]
    Codec(#[from] postcard::Error),
    #[error("cannot set permissions on {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error(
        "the workspace database has schema version {found}, this daemon supports up to {supported}"
    )]
    NewerSchema { found: i64, supported: i64 },
    #[error("no such project: {0:?}")]
    UnknownProject(ProjectId),
    #[error("no such tab: {0:?}")]
    UnknownTab(TabId),
    #[error("no such cron job: {0:?}")]
    UnknownCronJob(CronJobId),
    #[error("{0}")]
    InvalidLayout(String),
    #[error("a project already uses that folder: {0}")]
    DuplicateProject(String),
    #[error("global cron jobs only run in background mode")]
    GlobalCronCannotUsePane,
}

#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Path(#[from] PathError),
    #[error("a daemon is already listening on {0}")]
    AlreadyRunning(PathBuf),
    #[error("cannot detach from the controlling session: {0}")]
    Detach(rustix::io::Errno),
    #[error("I/O error on {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error(transparent)]
    Path(#[from] PathError),
    #[error("cannot reach the daemon socket {path}: {source}")]
    Socket { path: PathBuf, source: io::Error },
    #[error("cannot take the daemon start lock {path}: {source}")]
    Lock { path: PathBuf, source: io::Error },
    #[error("cannot start the daemon ({exe}): {source}")]
    Spawn { exe: PathBuf, source: io::Error },
    #[error("the daemon exited right after starting ({0}); see daemon.log next to the socket")]
    DaemonExited(ExitStatus),
    #[error("the daemon did not start listening on {0} in time; see daemon.log next to the socket")]
    StartTimeout(PathBuf),
    #[error("bridge I/O error: {0}")]
    Bridge(#[from] io::Error),
    #[error("the stdin forwarding thread panicked")]
    BridgePanic,
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectionError {
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error("I/O error on the client connection: {0}")]
    Io(#[from] io::Error),
    /// Not a failure: the client disconnected while the daemon still had something to send.
    #[error("the client disconnected")]
    ClientGone,
    #[error("the connection writer thread panicked")]
    WriterPanic,
}
