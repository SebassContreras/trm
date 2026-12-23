//! Project-scoped filesystem access: directory listings, bounded file reads and change
//! watching, all confined to a project's root.
//!
//! **Confinement.** A client path is relative to the project root. `..`, absolute paths and
//! other non-normal components are refused outright; the rest is joined to the canonical root
//! and canonicalized again, which resolves every symlink, and the result must still start with
//! the root. A symlink inside the project that points outside is therefore refused when
//! followed (and merely listed, as a symlink, otherwise). Reads re-check the file they actually
//! opened through `/proc/self/fd`, which closes the window in which a path could be swapped
//! for a symlink after the check.

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Component, Path, PathBuf},
    sync::mpsc::{SyncSender, TrySendError, sync_channel},
    thread,
    time::{Duration, UNIX_EPOCH},
};

use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use rustix::fs::OFlags;
use trm_proto::{
    FsEntry, FsKind, MAX_FS_ENTRIES, MAX_FS_READ, MAX_FS_WATCHES, ProjectId, ProtocolError,
    ServerMessage,
};

/// Change events within this window are reported once, after it.
const DEBOUNCE: Duration = Duration::from_millis(150);

/// Maximum subdirectory names returned by `browse_dirs` for the remote folder picker.
const MAX_BROWSE_DIRS: usize = 500;

/// Lists sorted subdirectories of `path` (or `$HOME` / `/` when `None`) for adding a project.
/// Does not expose file contents or fail on individual unreadable entries.
pub fn browse_dirs(path: Option<&str>) -> Result<(String, Option<String>, Vec<String>), ProtocolError> {
    let raw = match path.map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .unwrap_or_else(|| PathBuf::from("/")),
    };
    let display_input = raw.to_string_lossy().into_owned();
    let canonical = raw.canonicalize().map_err(|e| failed(&display_input, &e))?;
    let reader = fs::read_dir(&canonical).map_err(|e| failed(&display_input, &e))?;

    let mut entries = Vec::new();
    for entry in reader.flatten() {
        let Ok(meta) = entry.path().metadata() else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.is_empty() {
            entries.push(name);
        }
        if entries.len() >= MAX_BROWSE_DIRS {
            break;
        }
    }
    entries.sort_by_key(|name| name.to_ascii_lowercase());

    let parent = canonical
        .parent()
        .map(|p| p.to_string_lossy().into_owned());
    Ok((canonical.to_string_lossy().into_owned(), parent, entries))
}

fn failed(path: &str, e: &io::Error) -> ProtocolError {
    match e.kind() {
        io::ErrorKind::NotFound => ProtocolError::FsNotFound {
            path: path.to_owned(),
        },
        _ => ProtocolError::FsFailed {
            path: path.to_owned(),
            reason: e.to_string(),
        },
    }
}

fn outside(path: &str) -> ProtocolError {
    ProtocolError::PathOutsideProject {
        path: path.to_owned(),
    }
}

/// The canonical absolute path of `relative` under `root`, or why it is not allowed.
pub fn resolve(root: &str, relative: &str) -> Result<PathBuf, ProtocolError> {
    let canonical_root = Path::new(root)
        .canonicalize()
        .map_err(|e| failed(root, &e))?;
    let mut joined = canonical_root.clone();
    for component in Path::new(relative).components() {
        match component {
            Component::Normal(part) => joined.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(outside(relative));
            }
        }
    }
    let resolved = joined.canonicalize().map_err(|e| failed(relative, &e))?;
    if resolved.starts_with(&canonical_root) {
        Ok(resolved)
    } else {
        Err(outside(relative))
    }
}

fn kind_of(file_type: fs::FileType) -> FsKind {
    if file_type.is_symlink() {
        FsKind::Symlink
    } else if file_type.is_dir() {
        FsKind::Dir
    } else if file_type.is_file() {
        FsKind::File
    } else {
        FsKind::Other
    }
}

/// The entries of the directory `relative`, directories first, and whether the list was cut.
pub fn list(root: &str, relative: &str) -> Result<(Vec<FsEntry>, bool), ProtocolError> {
    let dir = resolve(root, relative)?;
    let reader = fs::read_dir(&dir).map_err(|e| failed(relative, &e))?;
    let mut entries = Vec::new();
    let mut truncated = false;
    for entry in reader {
        let entry = entry.map_err(|e| failed(relative, &e))?;
        if entries.len() >= MAX_FS_ENTRIES {
            truncated = true;
            break;
        }
        // `symlink_metadata`: describe the link itself, never what it points at.
        let meta = match entry.path().symlink_metadata() {
            Ok(meta) => meta,
            // Removed between the listing and now.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(failed(relative, &e)),
        };
        entries.push(FsEntry {
            name: entry.file_name().to_string_lossy().into_owned(),
            kind: kind_of(meta.file_type()),
            size: meta.len(),
            modified: meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs()),
        });
    }
    entries.sort_by(|a, b| {
        let dir_first = (b.kind == FsKind::Dir).cmp(&(a.kind == FsKind::Dir));
        dir_first.then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok((entries, truncated))
}

/// What `read` returns.
pub struct FileContent {
    pub size: u64,
    pub truncated: bool,
    pub binary: bool,
    pub text: String,
}

/// Reads at most `max_bytes` (capped at [`MAX_FS_READ`]) of the file `relative`.
pub fn read(root: &str, relative: &str, max_bytes: u32) -> Result<FileContent, ProtocolError> {
    let path = resolve(root, relative)?;
    let canonical_root = Path::new(root)
        .canonicalize()
        .map_err(|e| failed(root, &e))?;
    // Without `O_NONBLOCK`, opening a named pipe waits for a writer that may never come.
    let file = File::options()
        .read(true)
        .custom_flags(OFlags::NONBLOCK.bits().cast_signed())
        .open(&path)
        .map_err(|e| failed(relative, &e))?;
    // The path may have been swapped for a symlink since `resolve`; what matters is the file
    // that is actually open.
    let opened = fs::read_link(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&file)
    ))
    .map_err(|e| failed(relative, &e))?;
    if !opened.starts_with(&canonical_root) {
        return Err(outside(relative));
    }
    let meta = file.metadata().map_err(|e| failed(relative, &e))?;
    if !meta.is_file() {
        return Err(ProtocolError::FsFailed {
            path: relative.to_owned(),
            reason: "not a regular file".to_owned(),
        });
    }
    let limit = u64::from(max_bytes.min(MAX_FS_READ));
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|e| failed(relative, &e))?;
    let size = meta.len();
    let truncated = size > bytes.len() as u64;
    let text = match String::from_utf8(bytes) {
        Ok(text) if !text.contains('\0') => Ok(text),
        Ok(_) => Err(()),
        // A multi-byte character may have been cut by the limit; only that is excusable.
        Err(e) if truncated && e.utf8_error().error_len().is_none() => {
            let valid = e.utf8_error().valid_up_to();
            let mut bytes = e.into_bytes();
            bytes.truncate(valid);
            String::from_utf8(bytes).map_err(|_| ())
        }
        Err(_) => Err(()),
    };
    Ok(match text {
        Ok(text) => FileContent {
            size,
            truncated,
            binary: false,
            text,
        },
        Err(()) => FileContent {
            size,
            truncated,
            binary: true,
            text: String::new(),
        },
    })
}

/// The directories one connection is watching. Dropping it stops every watcher.
#[derive(Default)]
pub struct Watches {
    active: HashMap<(ProjectId, String), RecommendedWatcher>,
}

impl Watches {
    /// Starts reporting changes of the directory `relative` to `queue`. Watching a directory
    /// twice is a no-op.
    pub fn add(
        &mut self,
        project: ProjectId,
        root: &str,
        relative: &str,
        queue: &SyncSender<ServerMessage>,
    ) -> Result<(), ProtocolError> {
        let key = (project, relative.to_owned());
        if self.active.contains_key(&key) {
            return Ok(());
        }
        if self.active.len() >= MAX_FS_WATCHES {
            return Err(ProtocolError::TooManyWatches);
        }
        let dir = resolve(root, relative)?;

        // notify's callback only pokes a one-slot channel; a thread turns pokes into one
        // debounced message. A full slot means a report is already pending.
        let (poke, pokes) = sync_channel::<()>(1);
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                if event.is_ok() {
                    match poke.try_send(()) {
                        Ok(())
                        | Err(TrySendError::Full(()))
                        | Err(TrySendError::Disconnected(())) => {}
                    }
                }
            })
            .map_err(|e| watch_failed(relative, &e))?;
        watcher
            .watch(&dir, RecursiveMode::NonRecursive)
            .map_err(|e| watch_failed(relative, &e))?;

        let queue = queue.clone();
        let reported = relative.to_owned();
        thread::spawn(move || {
            // Ends when the watcher (and with it the sender) is dropped.
            while pokes.recv().is_ok() {
                thread::sleep(DEBOUNCE);
                while pokes.try_recv().is_ok() {}
                let message = ServerMessage::FsChanged {
                    project,
                    path: reported.clone(),
                };
                // A full queue means the client is far behind; it re-lists when it catches
                // up. Waiting here would only pile work up behind a stalled client.
                match queue.try_send(message) {
                    Ok(()) | Err(TrySendError::Full(_)) => {}
                    Err(TrySendError::Disconnected(_)) => break,
                }
            }
        });
        self.active.insert(key, watcher);
        Ok(())
    }

    pub fn remove(&mut self, project: ProjectId, relative: &str) {
        self.active.remove(&(project, relative.to_owned()));
    }
}

fn watch_failed(path: &str, e: &notify::Error) -> ProtocolError {
    ProtocolError::FsFailed {
        path: path.to_owned(),
        reason: e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn project() -> Result<(tempfile::TempDir, String), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?.to_string_lossy().into_owned();
        Ok((dir, root))
    }

    #[test]
    fn browse_dirs_returns_sorted_subdirectories_only() {
        let dir = tempfile::tempdir();
        assert!(dir.is_ok());
        let Ok(dir) = dir else { return };
        let _ = fs::create_dir(dir.path().join("zebra"));
        let _ = fs::create_dir(dir.path().join("Alpha"));
        let _ = fs::write(dir.path().join("file.txt"), b"hello");

        let root = dir.path().to_string_lossy().into_owned();
        let listed = browse_dirs(Some(&root));
        assert!(listed.is_ok(), "browse_dirs failed: {listed:?}");
        if let Ok((path, parent, entries)) = listed {
            assert_eq!(path, root);
            assert!(parent.is_some());
            assert_eq!(entries, vec!["Alpha", "zebra"]);
        }

        let missing = browse_dirs(Some("/definitely/does/not/exist/trm-test"));
        assert!(matches!(missing, Err(ProtocolError::FsNotFound { .. })));
    }

    #[test]
    fn traversal_and_absolute_paths_are_refused() -> TestResult {
        let (dir, root) = project()?;
        fs::create_dir(dir.path().join("sub"))?;
        for bad in ["..", "../x", "sub/../..", "sub/../../etc", "/etc/passwd"] {
            assert!(
                matches!(
                    resolve(&root, bad),
                    Err(ProtocolError::PathOutsideProject { .. })
                ),
                "{bad:?} must be refused"
            );
        }
        assert!(resolve(&root, "sub").is_ok());
        assert!(resolve(&root, "./sub/.").is_ok());
        assert!(resolve(&root, "").is_ok());
        Ok(())
    }

    #[test]
    fn symlinks_may_stay_inside_but_not_leave() -> TestResult {
        let (dir, root) = project()?;
        fs::create_dir(dir.path().join("sub"))?;
        symlink("sub", dir.path().join("alias"))?;
        symlink("/etc", dir.path().join("escape"))?;
        symlink("/etc/passwd", dir.path().join("passwd"))?;
        assert!(resolve(&root, "alias").is_ok());
        assert!(matches!(
            resolve(&root, "escape"),
            Err(ProtocolError::PathOutsideProject { .. })
        ));
        assert!(matches!(
            resolve(&root, "escape/hostname"),
            Err(ProtocolError::PathOutsideProject { .. })
        ));
        assert!(matches!(
            read(&root, "passwd", 100),
            Err(ProtocolError::PathOutsideProject { .. })
        ));
        // Listing shows the link itself without following it.
        let (entries, _) = list(&root, "")?;
        let escape = entries.iter().find(|e| e.name == "escape");
        assert_eq!(escape.map(|e| e.kind), Some(FsKind::Symlink));
        Ok(())
    }

    #[test]
    fn listings_put_directories_first_and_cap_reads() -> TestResult {
        let (dir, root) = project()?;
        fs::create_dir(dir.path().join("zeta"))?;
        fs::write(dir.path().join("Alpha.txt"), "hello")?;
        fs::write(dir.path().join("beta.bin"), [0u8, 1, 2])?;
        let (entries, truncated) = list(&root, "")?;
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["zeta", "Alpha.txt", "beta.bin"]);
        assert!(!truncated);

        let text = read(&root, "Alpha.txt", 3)?;
        assert_eq!(
            (text.text.as_str(), text.truncated, text.size),
            ("hel", true, 5)
        );
        assert!(read(&root, "beta.bin", 100)?.binary);
        assert!(matches!(
            read(&root, "zeta", 10),
            Err(ProtocolError::FsFailed { .. })
        ));
        assert!(matches!(
            read(&root, "missing", 10),
            Err(ProtocolError::FsNotFound { .. })
        ));
        Ok(())
    }

    #[test]
    fn a_character_cut_by_the_limit_is_not_binary() -> TestResult {
        let (dir, root) = project()?;
        fs::write(dir.path().join("accents.txt"), "aé")?;
        // "é" is two bytes; a limit of 2 cuts it in half.
        let cut = read(&root, "accents.txt", 2)?;
        assert_eq!(
            (cut.binary, cut.text.as_str(), cut.truncated),
            (false, "a", true)
        );
        Ok(())
    }
}
