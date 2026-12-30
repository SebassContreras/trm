//! Client-local persistence for the texts the user reuses: prompts (`prompts.json`) and commands
//! (`commands.json`).

use std::{
    collections::{BTreeMap, HashSet},
    fmt, fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// What a saved text is for. Each kind has its own file and panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnippetKind {
    Prompt,
    Command,
}

impl SnippetKind {
    /// Its name in messages, and the key of the text in its file.
    pub fn noun(self) -> &'static str {
        match self {
            Self::Prompt => "prompt",
            Self::Command => "command",
        }
    }

    /// The key of the list in its file, which is also the name of the file.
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

/// One saved text, shown as a button in the panel of its kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snippet {
    pub id: u64,
    pub title: String,
    pub text: String,
}

/// A snippet on disk, with the text under the name of its kind: `{"id", "title", "prompt"}`.
/// The file is a list of them under the plural: `{"prompts": [...]}`.
#[derive(Serialize, Deserialize)]
struct StoredSnippet {
    id: u64,
    title: String,
    #[serde(flatten)]
    text: BTreeMap<String, String>,
}

#[derive(Debug, Error)]
pub enum SnippetStoreError {
    #[error("title is required")]
    EmptyTitle,
    #[error("{0} is required")]
    EmptyText(SnippetKind),
    #[error("duplicate id: {0}")]
    DuplicateId(u64),
    #[error("{0} {1} was not found")]
    NotFound(SnippetKind, u64),
    #[error("cannot write {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot encode the file: {0}")]
    Json(#[from] serde_json::Error),
}

/// In-memory list of the snippets of one kind, backed by an optional file.
pub struct SnippetStore {
    kind: SnippetKind,
    entries: Vec<Snippet>,
    next_id: u64,
    path: Option<PathBuf>,
    warning: Option<String>,
}

impl SnippetStore {
    /// Loads the file of `kind` from the client config directory, or starts empty if none exists.
    pub fn load_default(kind: SnippetKind) -> Self {
        match config_path(kind) {
            Some(path) => Self::load_from(kind, path),
            None => Self::in_memory(kind, Vec::new()),
        }
    }

    /// Loads saved snippets from `path`; missing files start empty and corrupt ones are set aside.
    pub fn load_from(kind: SnippetKind, path: PathBuf) -> Self {
        let (entries, warning) = load_entries(kind, &path);
        let next_id = next_id_for(&entries);
        Self {
            kind,
            entries,
            next_id,
            path: Some(path),
            warning,
        }
    }

    /// Purely in-memory store for tests.
    pub fn in_memory(kind: SnippetKind, entries: Vec<Snippet>) -> Self {
        let next_id = next_id_for(&entries);
        Self {
            kind,
            entries,
            next_id,
            path: None,
            warning: None,
        }
    }

    pub fn kind(&self) -> SnippetKind {
        self.kind
    }

    pub fn entries(&self) -> &[Snippet] {
        &self.entries
    }

    pub fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }

    pub fn add(&mut self, title: String, text: String) -> Result<&Snippet, SnippetStoreError> {
        let (title, text) = normalize_fields(self.kind, title, text)?;
        let id = self.next_id;
        let entry = Snippet { id, title, text };
        let mut next = self.entries.clone();
        next.push(entry);
        self.persist(&next)?;
        self.entries = next;
        self.next_id = self.next_id.saturating_add(1);
        self.entries
            .last()
            .ok_or(SnippetStoreError::NotFound(self.kind, id))
    }

    pub fn update(
        &mut self,
        id: u64,
        title: String,
        text: String,
    ) -> Result<&Snippet, SnippetStoreError> {
        let (title, text) = normalize_fields(self.kind, title, text)?;
        let Some(pos) = self.entries.iter().position(|entry| entry.id == id) else {
            return Err(SnippetStoreError::NotFound(self.kind, id));
        };
        let mut next = self.entries.clone();
        next[pos] = Snippet { id, title, text };
        self.persist(&next)?;
        self.entries = next;
        self.entries
            .get(pos)
            .ok_or(SnippetStoreError::NotFound(self.kind, id))
    }

    pub fn remove(&mut self, id: u64) -> Result<(), SnippetStoreError> {
        let Some(pos) = self.entries.iter().position(|entry| entry.id == id) else {
            return Err(SnippetStoreError::NotFound(self.kind, id));
        };
        let mut next = self.entries.clone();
        next.remove(pos);
        self.persist(&next)?;
        self.entries = next;
        Ok(())
    }

    fn persist(&self, entries: &[Snippet]) -> Result<(), SnippetStoreError> {
        let Some(path) = self.path.as_deref() else {
            return Ok(());
        };
        save_to(self.kind, path, entries)
    }
}

/// The snippets of every kind.
pub struct SnippetStores {
    pub prompts: SnippetStore,
    pub commands: SnippetStore,
}

impl SnippetStores {
    pub fn load_default() -> Self {
        Self {
            prompts: SnippetStore::load_default(SnippetKind::Prompt),
            commands: SnippetStore::load_default(SnippetKind::Command),
        }
    }

    /// Nothing saved, and nothing written to disk.
    #[cfg(test)]
    pub fn in_memory() -> Self {
        Self {
            prompts: SnippetStore::in_memory(SnippetKind::Prompt, Vec::new()),
            commands: SnippetStore::in_memory(SnippetKind::Command, Vec::new()),
        }
    }
}

/// Default location of the file of `kind`, beside `daemons.json`.
fn config_path(kind: SnippetKind) -> Option<PathBuf> {
    let file_name = format!("{}.json", kind.plural());
    crate::daemons::config_path().map(|p| p.with_file_name(file_name))
}

fn next_id_for(entries: &[Snippet]) -> u64 {
    entries
        .iter()
        .map(|entry| entry.id)
        .max()
        .unwrap_or(0)
        .saturating_add(1)
}

fn normalize_fields(
    kind: SnippetKind,
    title: String,
    text: String,
) -> Result<(String, String), SnippetStoreError> {
    let title = title.trim().to_owned();
    if title.is_empty() {
        return Err(SnippetStoreError::EmptyTitle);
    }
    let text = text.replace("\r\n", "\n");
    if text.trim().is_empty() {
        return Err(SnippetStoreError::EmptyText(kind));
    }
    Ok((title, text))
}

fn validate_entries(kind: SnippetKind, entries: &[Snippet]) -> Result<(), SnippetStoreError> {
    let mut seen = HashSet::with_capacity(entries.len());
    for entry in entries {
        if entry.title.trim().is_empty() {
            return Err(SnippetStoreError::EmptyTitle);
        }
        if entry.text.trim().is_empty() {
            return Err(SnippetStoreError::EmptyText(kind));
        }
        if !seen.insert(entry.id) {
            return Err(SnippetStoreError::DuplicateId(entry.id));
        }
    }
    Ok(())
}

fn parse_entries(kind: SnippetKind, text: &str) -> Result<Vec<Snippet>, String> {
    let mut file: BTreeMap<String, Vec<StoredSnippet>> =
        serde_json::from_str(text.trim_start_matches('\u{feff}'))
            .map_err(|e| format!("cannot be parsed: {e}"))?;
    let entries: Vec<Snippet> = file
        .remove(kind.plural())
        .unwrap_or_default()
        .into_iter()
        .map(|mut stored| Snippet {
            id: stored.id,
            title: stored.title,
            text: stored.text.remove(kind.noun()).unwrap_or_default(),
        })
        .collect();
    validate_entries(kind, &entries).map_err(|e| format!("is invalid: {e}"))?;
    Ok(entries)
}

fn set_aside(path: &Path) -> String {
    let kept = path.with_extension(format!("broken-{}.json", jiff::Timestamp::now().as_second()));
    match fs::rename(path, &kept) {
        Ok(()) => format!("it was kept as {}", kept.display()),
        Err(e) => format!("fix it before changing anything here, or it will be lost ({e})"),
    }
}

fn load_entries(kind: SnippetKind, path: &Path) -> (Vec<Snippet>, Option<String>) {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return (Vec::new(), None),
        Err(e) => {
            return (
                Vec::new(),
                Some(format!("cannot read {}: {e}", path.display())),
            );
        }
    };

    match parse_entries(kind, &text) {
        Ok(entries) => (entries, None),
        Err(reason) => (
            Vec::new(),
            Some(format!("{} {reason}; {}", path.display(), set_aside(path))),
        ),
    }
}

fn save_to(kind: SnippetKind, path: &Path, entries: &[Snippet]) -> Result<(), SnippetStoreError> {
    validate_entries(kind, entries)?;
    let stored: Vec<StoredSnippet> = entries
        .iter()
        .map(|entry| StoredSnippet {
            id: entry.id,
            title: entry.title.clone(),
            text: BTreeMap::from([(kind.noun().to_owned(), entry.text.clone())]),
        })
        .collect();
    let json = serde_json::to_string_pretty(&BTreeMap::from([(kind.plural(), stored)]))?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| SnippetStoreError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json).map_err(|source| SnippetStoreError::Io {
        path: tmp.clone(),
        source,
    })?;
    fs::rename(&tmp, path).map_err(|source| SnippetStoreError::Io {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "trm-snippets-test-{}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir.join("prompts.json")
    }

    #[test]
    fn add_update_remove_and_reload_from_disk() {
        let path = temp_path("roundtrip");
        let mut store = SnippetStore::load_from(SnippetKind::Prompt, path.clone());
        assert!(store.entries().is_empty());
        assert!(store.warning().is_none());

        let first_id = match store.add("  Commit and push  ".into(), "Commit and push all changes".into()) {
            Ok(entry) => {
                assert_eq!(entry.title, "Commit and push");
                assert_eq!(entry.text, "Commit and push all changes");
                entry.id
            }
            Err(err) => panic!("add failed: {err}"),
        };
        let second_id = match store.add("Prefix".into(), "Explain:\r\n ".into()) {
            Ok(entry) => {
                assert_eq!(entry.text, "Explain:\n ");
                entry.id
            }
            Err(err) => panic!("second add failed: {err}"),
        };
        assert_ne!(first_id, second_id);

        if let Err(err) = store.update(first_id, "Ship".into(), "Commit, push and open PR".into()) {
            panic!("update failed: {err}");
        }

        let reloaded = SnippetStore::load_from(SnippetKind::Prompt, path.clone());
        assert!(reloaded.warning().is_none());
        assert_eq!(reloaded.entries().len(), 2);
        assert_eq!(reloaded.entries()[0].title, "Ship");
        assert_eq!(reloaded.entries()[0].text, "Commit, push and open PR");
        assert_eq!(reloaded.entries()[1].text, "Explain:\n ");

        let mut reloaded = reloaded;
        if let Err(err) = reloaded.remove(first_id) {
            panic!("remove failed: {err}");
        }
        let after_delete = SnippetStore::load_from(SnippetKind::Prompt, path.clone());
        assert_eq!(after_delete.entries().len(), 1);
        assert_eq!(after_delete.entries()[0].id, second_id);

        if let Some(dir) = path.parent() {
            let _ = fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn each_kind_names_its_keys_after_itself() {
        for (kind, json) in [
            (
                SnippetKind::Prompt,
                r#"{"prompts":[{"id":1,"title":"Test","prompt":"Run it"}]}"#,
            ),
            (
                SnippetKind::Command,
                r#"{"commands":[{"id":1,"title":"Test","command":"Run it"}]}"#,
            ),
        ] {
            let path = temp_path(kind.plural());
            let mut store = SnippetStore::load_from(kind, path.clone());
            assert!(store.add("Test".into(), "Run it".into()).is_ok());
            let saved = fs::read_to_string(&path).unwrap_or_default();
            let value = |text: &str| serde_json::from_str::<serde_json::Value>(text).ok();
            assert_eq!(value(&saved), value(json));
            assert_eq!(
                SnippetStore::load_from(kind, path.clone()).entries(),
                store.entries()
            );
            if let Some(dir) = path.parent() {
                let _ = fs::remove_dir_all(dir);
            }
        }
        // The file of one kind is not taken for an empty one of the other.
        let swapped = r#"{"commands":[{"id":1,"title":"Test","prompt":"Run it"}]}"#;
        assert!(parse_entries(SnippetKind::Command, swapped).is_err());
    }

    #[test]
    fn rejects_empty_fields_and_unknown_ids() {
        let mut store = SnippetStore::in_memory(SnippetKind::Command, Vec::new());
        assert!(matches!(
            store.add("   ".into(), "valid".into()),
            Err(SnippetStoreError::EmptyTitle)
        ));
        assert!(matches!(
            store.add("Title".into(), " \n\t ".into()),
            Err(SnippetStoreError::EmptyText(SnippetKind::Command))
        ));
        assert!(matches!(
            store.update(99, "Title".into(), "Prompt".into()),
            Err(SnippetStoreError::NotFound(SnippetKind::Command, 99))
        ));
        assert!(matches!(
            store.remove(99),
            Err(SnippetStoreError::NotFound(SnippetKind::Command, 99))
        ));
    }

    #[test]
    fn loads_bom_and_sets_aside_corrupt_files() {
        let path = temp_path("corrupt");
        if let Some(dir) = path.parent() {
            assert!(fs::create_dir_all(dir).is_ok());
        }
        let bom_json = "\u{feff}{\"prompts\":[{\"id\":3,\"title\":\"Test\",\"prompt\":\"Run tests\"}]}";
        assert!(fs::write(&path, bom_json).is_ok());

        let store = SnippetStore::load_from(SnippetKind::Prompt, path.clone());
        assert!(store.warning().is_none());
        assert_eq!(store.entries().len(), 1);
        assert_eq!(store.entries()[0].id, 3);

        assert!(fs::write(&path, "{broken json").is_ok());
        let broken = SnippetStore::load_from(SnippetKind::Prompt, path.clone());
        assert!(broken.entries().is_empty());
        assert!(broken.warning().is_some());
        assert!(!path.exists());

        if let Some(dir) = path.parent() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}
