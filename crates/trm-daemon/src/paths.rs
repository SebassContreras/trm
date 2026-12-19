use std::{
    fs::{self, DirBuilder},
    io,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};

use crate::error::PathError;

/// `$HOME/.local/state/trm/daemon.sock`
pub fn default_socket_path() -> Result<PathBuf, PathError> {
    let home = std::env::var_os("HOME").ok_or(PathError::HomeNotSet)?;
    Ok(PathBuf::from(home).join(".local/state/trm/daemon.sock"))
}

pub fn lock_path(socket: &Path) -> PathBuf {
    socket.with_extension("lock")
}

pub fn log_path(socket: &Path) -> PathBuf {
    socket.with_extension("log")
}

/// Creates the socket's parent directory with mode 0700, or verifies that an existing one
/// is not reachable by group/others. Returns the directory.
pub fn ensure_private_parent(socket: &Path) -> Result<PathBuf, PathError> {
    let dir = socket
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| PathError::NoParent(socket.to_path_buf()))?
        .to_path_buf();
    let prepare = |source: io::Error| PathError::Prepare {
        path: dir.clone(),
        source,
    };

    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(prepare)?;
    let mode = fs::metadata(&dir).map_err(prepare)?.mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(PathError::InsecureDir { path: dir, mode });
    }
    Ok(dir)
}
