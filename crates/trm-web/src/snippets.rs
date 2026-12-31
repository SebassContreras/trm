//! Private-state persistence for saved mobile Prompts (`prompts.json`) and Commands
//! (`commands.json`).
//!
//! Uses the exact JSON shape of `trm-ui/src/snippets.rs`:
//! `{"prompts": [{"id": 1, "title": "...", "prompt": "..."}]}` and
//! `{"commands": [{"id": 1, "title": "...", "command": "..."}]}`.

use std::{
    collections::{BTreeMap, HashSet},
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Read as _, Write as _},
    os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering},
    },
};

use jiff::Timestamp;
use rustix::fs::{Mode, OFlags};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const MAX_SNIPPET_TITLE_BYTES: usize = 120;
pub const MAX_SNIPPET_TEXT_BYTES: usize = 32 * 1024;
pub const MAX_SNIPPETS: usize = 200;
const MAX_SNIPPET_FILE_BYTES: u64 = 8 * 1024 * 1024;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// What a saved text is for. Each kind has its own JSON file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnippetKind {
    Prompt,
    Command,
}

impl SnippetKind {
    pub fn noun(self) -> &'static str {
        match self {
            Self::Prompt => "prompt",
            Self::Command => "command",
        }
    }

    pub fn plural(self) -> &'static str {
        match self {
            Self::Prompt => "prompts",
            Self::Command => "commands",
        }
    }
}

impl fmt::Display for SnippetKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.noun())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snippet {
    pub id: u64,
    pub title: String,
    pub text: String,
}

#[derive(Serialize, Deserialize)]
struct StoredSnippet {
    id: u64,
    title: String,
    #[serde(flatten)]
    text: BTreeMap<String, String>,
}

#[derive(Debug, Error)]
pub enum SnippetError {
    #[error("title is required")]
    EmptyTitle,
    #[error("title exceeds {MAX_SNIPPET_TITLE_BYTES} bytes")]
    TitleTooLong,
    #[error("{0} is required")]
    EmptyText(SnippetKind),
    #[error("{0} exceeds {MAX_SNIPPET_TEXT_BYTES} bytes")]
    TextTooLong(SnippetKind),
    #[error("maximum of {MAX_SNIPPETS} saved {0}s reached")]
    TooMany(SnippetKind),
    #[error("{0} {1} was not found")]
    NotFound(SnippetKind, u64),
    #[error("cannot write {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot encode snippet file: {0}")]
    Json(#[from] serde_json::Error),
}

struct StoreInner {
    entries: Vec<Snippet>,
    next_id: u64,
}

/// Thread-safe store of one snippet kind backed by an optional `0600` JSON file.
#[derive(Clone)]
pub struct SnippetStore {
    kind: SnippetKind,
    path: Option<PathBuf>,
    inner: Arc<RwLock<StoreInner>>,
}

impl SnippetStore {
    pub fn load_from(kind: SnippetKind, path: PathBuf) -> Self {
        let entries = load_entries(kind, &path);
        let next_id = next_id_for(&entries);
        Self {
            kind,
            path: Some(path),
            inner: Arc::new(RwLock::new(StoreInner { entries, next_id })),
        }
    }

    pub fn in_memory(kind: SnippetKind, entries: Vec<Snippet>) -> Self {
        let next_id = next_id_for(&entries);
        Self {
            kind,
            path: None,
            inner: Arc::new(RwLock::new(StoreInner { entries, next_id })),
        }
    }

    pub fn list(&self) -> Vec<Snippet> {
        self.read().entries.clone()
    }

    pub fn get(&self, id: u64) -> Option<Snippet> {
        self.read().entries.iter().find(|e| e.id == id).cloned()
    }

    pub fn add(&self, title: String, text: String) -> Result<Snippet, SnippetError> {
        let (title, text) = normalize_fields(self.kind, title, text)?;
        let mut inner = self.write();
        if inner.entries.len() >= MAX_SNIPPETS {
            return Err(SnippetError::TooMany(self.kind));
        }
        let id = inner.next_id;
        let entry = Snippet { id, title, text };
        let mut next = inner.entries.clone();
        next.push(entry.clone());
        self.persist(&next)?;
        inner.entries = next;
        inner.next_id = inner.next_id.saturating_add(1);
        Ok(entry)
    }

    pub fn update(&self, id: u64, title: String, text: String) -> Result<Snippet, SnippetError> {
        let (title, text) = normalize_fields(self.kind, title, text)?;
        let mut inner = self.write();
        let Some(pos) = inner.entries.iter().position(|e| e.id == id) else {
            return Err(SnippetError::NotFound(self.kind, id));
        };
        let entry = Snippet { id, title, text };
        let mut next = inner.entries.clone();
        next[pos] = entry.clone();
        self.persist(&next)?;
        inner.entries = next;
        Ok(entry)
    }

    pub fn delete(&self, id: u64) -> Result<(), SnippetError> {
        let mut inner = self.write();
        let Some(pos) = inner.entries.iter().position(|e| e.id == id) else {
            return Err(SnippetError::NotFound(self.kind, id));
        };
        let mut next = inner.entries.clone();
        next.remove(pos);
        self.persist(&next)?;
        inner.entries = next;
        Ok(())
    }

    fn persist(&self, entries: &[Snippet]) -> Result<(), SnippetError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        write_entries(self.kind, path, entries)
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, StoreInner> {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, StoreInner> {
        self.inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Paired saved Prompts and Commands stores for `trm-web`.
#[derive(Clone)]
pub struct SnippetStores {
    pub prompts: SnippetStore,
    pub commands: SnippetStore,
}

impl SnippetStores {
    pub fn load_dir(dir: &Path) -> Self {
        Self {
            prompts: SnippetStore::load_from(SnippetKind::Prompt, dir.join("prompts.json")),
            commands: SnippetStore::load_from(SnippetKind::Command, dir.join("commands.json")),
        }
    }

    pub fn in_memory() -> Self {
        Self {
            prompts: SnippetStore::in_memory(SnippetKind::Prompt, Vec::new()),
            commands: SnippetStore::in_memory(SnippetKind::Command, Vec::new()),
        }
    }
}

fn next_id_for(entries: &[Snippet]) -> u64 {
    entries
        .iter()
        .map(|e| e.id)
        .max()
        .unwrap_or(0)
        .saturating_add(1)
}

fn normalize_fields(
    kind: SnippetKind,
    title: String,
    text: String,
) -> Result<(String, String), SnippetError> {
    let title = title.trim().to_owned();
    if title.is_empty() {
        return Err(SnippetError::EmptyTitle);
    }
    if title.len() > MAX_SNIPPET_TITLE_BYTES {
        return Err(SnippetError::TitleTooLong);
    }
    let text = text.replace("\r\n", "\n");
    if text.trim().is_empty() {
        return Err(SnippetError::EmptyText(kind));
    }
    if text.len() > MAX_SNIPPET_TEXT_BYTES {
        return Err(SnippetError::TextTooLong(kind));
    }
    Ok((title, text))
}

fn read_confined_regular(path: &Path) -> io::Result<Option<String>> {
    let fd = match rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(err) if io::Error::from(err).kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(io::Error::from(err)),
    };
    let file = File::from(fd);
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("snippet path is not a regular file"));
    }
    if meta.len() > MAX_SNIPPET_FILE_BYTES {
        return Err(io::Error::other("snippet file exceeds size limit"));
    }
    let mut buf = Vec::new();
    file.take(MAX_SNIPPET_FILE_BYTES + 1)
        .read_to_end(&mut buf)?;
    if (buf.len() as u64) > MAX_SNIPPET_FILE_BYTES {
        return Err(io::Error::other("snippet file exceeds size limit"));
    }
    let text = String::from_utf8(buf)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "snippet file is not UTF-8"))?;
    Ok(Some(text))
}

fn backup_corrupt(path: &Path) {
    let ts = Timestamp::now().as_second();
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("snippets");
    let backup = path.with_file_name(format!("{stem}.broken-{ts}.json"));
    if let Err(err) = fs::rename(path, &backup) {
        eprintln!(
            "trm-web: could not back up corrupt snippet file {}: {err}",
            path.display()
        );
    } else {
        eprintln!(
            "trm-web: set aside corrupt snippet file to {}",
            backup.display()
        );
    }
}

fn load_entries(kind: SnippetKind, path: &Path) -> Vec<Snippet> {
    let raw = match read_confined_regular(path) {
        Ok(Some(raw)) => raw,
        Ok(None) => return Vec::new(),
        Err(err) => {
            eprintln!("trm-web: could not read {}: {err}", path.display());
            return Vec::new();
        }
    };
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let mut root = match serde_json::from_str::<BTreeMap<String, Vec<StoredSnippet>>>(trimmed) {
        Ok(root) => root,
        Err(err) => {
            eprintln!("trm-web: invalid JSON in {}: {err}", path.display());
            backup_corrupt(path);
            return Vec::new();
        }
    };
    let Some(items) = root.remove(kind.plural()) else {
        eprintln!(
            "trm-web: missing '{}' key in {}",
            kind.plural(),
            path.display()
        );
        backup_corrupt(path);
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(items.len().min(MAX_SNIPPETS));
    for item in items {
        if out.len() >= MAX_SNIPPETS {
            break;
        }
        if !seen.insert(item.id) {
            continue;
        }
        let Some(text) = item.text.get(kind.noun()).cloned() else {
            continue;
        };
        let title = item.title.trim().to_owned();
        let text = text.replace("\r\n", "\n");
        if title.is_empty() || text.trim().is_empty() {
            continue;
        }
        out.push(Snippet {
            id: item.id,
            title,
            text,
        });
    }
    out
}

fn ensure_private_parent(parent: &Path) -> Result<(), SnippetError> {
    let io_err = |source: io::Error| SnippetError::Io {
        path: parent.to_path_buf(),
        source,
    };
    match fs::symlink_metadata(parent) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(io_err(io::Error::other("parent is not a regular directory")));
            }
            let my_uid = rustix::process::geteuid().as_raw();
            if meta.uid() != my_uid {
                return Err(io_err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "parent directory is not owned by the current user",
                )));
            }
            if meta.permissions().mode() & 0o077 != 0 {
                fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).map_err(io_err)?;
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(io_err),
        Err(e) => Err(io_err(e)),
    }
}

fn write_entries(kind: SnippetKind, path: &Path, entries: &[Snippet]) -> Result<(), SnippetError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        ensure_private_parent(parent)?;
    }
    let stored: Vec<StoredSnippet> = entries
        .iter()
        .map(|entry| {
            let mut text = BTreeMap::new();
            text.insert(kind.noun().to_owned(), entry.text.clone());
            StoredSnippet {
                id: entry.id,
                title: entry.title.clone(),
                text,
            }
        })
        .collect();
    let mut root = BTreeMap::new();
    root.insert(kind.plural().to_owned(), stored);
    let json = serde_json::to_vec_pretty(&root)?;

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let stem = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("snippets.json");
    let tmp = path.with_file_name(format!(".{stem}.{}.{seq}.tmp", std::process::id()));
    let write_res = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .custom_flags(OFlags::NOFOLLOW.bits() as i32)
            .open(&tmp)?;
        file.write_all(&json)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(source) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(SnippetError::Io { path: tmp, source });
    }
    if let Err(source) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(SnippetError::Io {
            path: path.to_path_buf(),
            source,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_prompts_and_commands_with_trm_ui_schema_and_bom()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700))?;
        let stores = SnippetStores::load_dir(dir.path());
        let p = stores
            .prompts
            .add("Review".to_owned(), "Please review\r\nthe diff".to_owned())?;
        assert_eq!(p.id, 1);
        assert_eq!(p.text, "Please review\nthe diff");
        let c = stores
            .commands
            .add("Test".to_owned(), "cargo test".to_owned())?;
        assert_eq!(c.id, 1);

        let prompts_path = dir.path().join("prompts.json");
        let raw = fs::read_to_string(&prompts_path)?;
        assert!(raw.contains("\"prompts\""));
        // Prefix with UTF-8 BOM and verify reload preserves entries.
        fs::write(&prompts_path, format!("\u{feff}{raw}"))?;

        let reloaded = SnippetStores::load_dir(dir.path());
        assert_eq!(reloaded.prompts.list().len(), 1);
        assert_eq!(reloaded.commands.list().len(), 1);

        reloaded
            .prompts
            .update(1, "Review PR".to_owned(), "Check tests too".to_owned())?;
        assert_eq!(
            reloaded.prompts.get(1).map(|s| s.title),
            Some("Review PR".to_owned())
        );
        reloaded.prompts.delete(1)?;
        assert!(reloaded.prompts.list().is_empty());

        // Corrupt JSON is set aside as broken-*.json instead of silently overwritten.
        fs::write(&prompts_path, "{corrupt")?;
        let after_corrupt = SnippetStores::load_dir(dir.path());
        assert!(after_corrupt.prompts.list().is_empty());
        assert!(!prompts_path.exists());
        let has_backup = fs::read_dir(dir.path())?
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().contains("broken-"));
        assert!(has_backup, "corrupt file should be backed up");
        Ok(())
    }
}
