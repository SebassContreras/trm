//! Client-local persistence for reusable prompt shortcuts (`prompts.json`).

use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

const PROMPTS_FILE_NAME: &str = "prompts.json";

/// One saved prompt shortcut shown as a button in the Prompts panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptEntry {
    pub id: u64,
    pub title: String,
    pub prompt: String,
}

/// On-disk JSON shape of `prompts.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptsConfig {
    #[serde(default)]
    pub prompts: Vec<PromptEntry>,
}

#[derive(Debug, Error)]
pub enum PromptStoreError {
    #[error("title is required")]
    EmptyTitle,
    #[error("prompt is required")]
    EmptyPrompt,
    #[error("duplicate prompt id: {0}")]
    DuplicateId(u64),
    #[error("prompt {0} was not found")]
    NotFound(u64),
    #[error("cannot write {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot encode prompts: {0}")]
    Json(#[from] serde_json::Error),
}

/// In-memory prompt list backed by an optional `prompts.json` file.
pub struct PromptStore {
    entries: Vec<PromptEntry>,
    next_id: u64,
    path: Option<PathBuf>,
    warning: Option<String>,
}

impl PromptStore {
    /// Loads `prompts.json` from the client config directory, or starts empty if none exists.
    pub fn load_default() -> Self {
        match config_path() {
            Some(path) => Self::load_from(path),
            None => Self::in_memory(Vec::new()),
        }
    }

    /// Loads saved prompts from `path`; missing files start empty and corrupt ones are set aside.
    pub fn load_from(path: PathBuf) -> Self {
        let (config, warning) = load_config(&path);
        let next_id = next_id_for(&config.prompts);
        Self {
            entries: config.prompts,
            next_id,
            path: Some(path),
            warning,
        }
    }

    /// Purely in-memory store for tests.
    pub fn in_memory(entries: Vec<PromptEntry>) -> Self {
        let next_id = next_id_for(&entries);
        Self {
            entries,
            next_id,
            path: None,
            warning: None,
        }
    }

    pub fn entries(&self) -> &[PromptEntry] {
        &self.entries
    }

    pub fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }

    pub fn add(&mut self, title: String, prompt: String) -> Result<&PromptEntry, PromptStoreError> {
        let (title, prompt) = normalize_fields(title, prompt)?;
        let id = self.next_id;
        let entry = PromptEntry { id, title, prompt };
        let mut next = self.entries.clone();
        next.push(entry);
        self.persist(&next)?;
        self.entries = next;
        self.next_id = self.next_id.saturating_add(1);
        self.entries
            .last()
            .ok_or(PromptStoreError::NotFound(id))
    }

    pub fn update(
        &mut self,
        id: u64,
        title: String,
        prompt: String,
    ) -> Result<&PromptEntry, PromptStoreError> {
        let (title, prompt) = normalize_fields(title, prompt)?;
        let Some(pos) = self.entries.iter().position(|entry| entry.id == id) else {
            return Err(PromptStoreError::NotFound(id));
        };
        let mut next = self.entries.clone();
        next[pos] = PromptEntry { id, title, prompt };
        self.persist(&next)?;
        self.entries = next;
        self.entries
            .get(pos)
            .ok_or(PromptStoreError::NotFound(id))
    }

    pub fn remove(&mut self, id: u64) -> Result<(), PromptStoreError> {
        let Some(pos) = self.entries.iter().position(|entry| entry.id == id) else {
            return Err(PromptStoreError::NotFound(id));
        };
        let mut next = self.entries.clone();
        next.remove(pos);
        self.persist(&next)?;
        self.entries = next;
        Ok(())
    }

    fn persist(&self, entries: &[PromptEntry]) -> Result<(), PromptStoreError> {
        let Some(path) = self.path.as_deref() else {
            return Ok(());
        };
        save_to(
            path,
            &PromptsConfig {
                prompts: entries.to_vec(),
            },
        )
    }
}

/// Default location for `prompts.json`, beside `daemons.json`.
pub fn config_path() -> Option<PathBuf> {
    crate::daemons::config_path().map(|p| p.with_file_name(PROMPTS_FILE_NAME))
}

fn next_id_for(entries: &[PromptEntry]) -> u64 {
    entries
        .iter()
        .map(|entry| entry.id)
        .max()
        .unwrap_or(0)
        .saturating_add(1)
}

fn normalize_fields(title: String, prompt: String) -> Result<(String, String), PromptStoreError> {
    let title = title.trim().to_owned();
    if title.is_empty() {
        return Err(PromptStoreError::EmptyTitle);
    }
    let prompt = prompt.replace("\r\n", "\n");
    if prompt.trim().is_empty() {
        return Err(PromptStoreError::EmptyPrompt);
    }
    Ok((title, prompt))
}

fn validate_config(config: &PromptsConfig) -> Result<(), PromptStoreError> {
    let mut seen = HashSet::with_capacity(config.prompts.len());
    for entry in &config.prompts {
        if entry.title.trim().is_empty() {
            return Err(PromptStoreError::EmptyTitle);
        }
        if entry.prompt.trim().is_empty() {
            return Err(PromptStoreError::EmptyPrompt);
        }
        if !seen.insert(entry.id) {
            return Err(PromptStoreError::DuplicateId(entry.id));
        }
    }
    Ok(())
}

fn parse_config(text: &str) -> Result<PromptsConfig, String> {
    let config: PromptsConfig = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("cannot be parsed: {e}"))?;
    validate_config(&config).map_err(|e| format!("is invalid: {e}"))?;
    Ok(config)
}

fn set_aside(path: &Path) -> String {
    let kept = path.with_extension(format!("broken-{}.json", jiff::Timestamp::now().as_second()));
    match fs::rename(path, &kept) {
        Ok(()) => format!("it was kept as {}", kept.display()),
        Err(e) => format!("fix it before changing any prompt here, or it will be lost ({e})"),
    }
}

fn load_config(path: &Path) -> (PromptsConfig, Option<String>) {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return (PromptsConfig::default(), None),
        Err(e) => {
            return (
                PromptsConfig::default(),
                Some(format!("cannot read {}: {e}", path.display())),
            );
        }
    };

    match parse_config(&text) {
        Ok(config) => (config, None),
        Err(reason) => (
            PromptsConfig::default(),
            Some(format!("{} {reason}; {}", path.display(), set_aside(path))),
        ),
    }
}

fn save_to(path: &Path, config: &PromptsConfig) -> Result<(), PromptStoreError> {
    validate_config(config)?;
    let json = serde_json::to_string_pretty(config)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| PromptStoreError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json).map_err(|source| PromptStoreError::Io {
        path: tmp.clone(),
        source,
    })?;
    fs::rename(&tmp, path).map_err(|source| PromptStoreError::Io {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_prompts_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "trm-prompts-test-{}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir.join(PROMPTS_FILE_NAME)
    }

    #[test]
    fn add_update_remove_and_reload_from_disk() {
        let path = temp_prompts_path("roundtrip");
        let mut store = PromptStore::load_from(path.clone());
        assert!(store.entries().is_empty());
        assert!(store.warning().is_none());

        let first_id = match store.add("  Commit and push  ".into(), "Commit and push all changes".into()) {
            Ok(entry) => {
                assert_eq!(entry.title, "Commit and push");
                assert_eq!(entry.prompt, "Commit and push all changes");
                entry.id
            }
            Err(err) => panic!("add failed: {err}"),
        };
        let second_id = match store.add("Prefix".into(), "Explain:\r\n ".into()) {
            Ok(entry) => {
                assert_eq!(entry.prompt, "Explain:\n ");
                entry.id
            }
            Err(err) => panic!("second add failed: {err}"),
        };
        assert_ne!(first_id, second_id);

        if let Err(err) = store.update(first_id, "Ship".into(), "Commit, push and open PR".into()) {
            panic!("update failed: {err}");
        }

        let reloaded = PromptStore::load_from(path.clone());
        assert!(reloaded.warning().is_none());
        assert_eq!(reloaded.entries().len(), 2);
        assert_eq!(reloaded.entries()[0].title, "Ship");
        assert_eq!(reloaded.entries()[0].prompt, "Commit, push and open PR");
        assert_eq!(reloaded.entries()[1].prompt, "Explain:\n ");

        let mut reloaded = reloaded;
        if let Err(err) = reloaded.remove(first_id) {
            panic!("remove failed: {err}");
        }
        let after_delete = PromptStore::load_from(path.clone());
        assert_eq!(after_delete.entries().len(), 1);
        assert_eq!(after_delete.entries()[0].id, second_id);

        if let Some(dir) = path.parent() {
            let _ = fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn rejects_empty_fields_and_unknown_ids() {
        let mut store = PromptStore::in_memory(Vec::new());
        assert!(matches!(
            store.add("   ".into(), "valid".into()),
            Err(PromptStoreError::EmptyTitle)
        ));
        assert!(matches!(
            store.add("Title".into(), " \n\t ".into()),
            Err(PromptStoreError::EmptyPrompt)
        ));
        assert!(matches!(
            store.update(99, "Title".into(), "Prompt".into()),
            Err(PromptStoreError::NotFound(99))
        ));
        assert!(matches!(
            store.remove(99),
            Err(PromptStoreError::NotFound(99))
        ));
    }

    #[test]
    fn loads_bom_and_sets_aside_corrupt_files() {
        let path = temp_prompts_path("corrupt");
        if let Some(dir) = path.parent() {
            assert!(fs::create_dir_all(dir).is_ok());
        }
        let bom_json = "\u{feff}{\"prompts\":[{\"id\":3,\"title\":\"Test\",\"prompt\":\"Run tests\"}]}";
        assert!(fs::write(&path, bom_json).is_ok());

        let store = PromptStore::load_from(path.clone());
        assert!(store.warning().is_none());
        assert_eq!(store.entries().len(), 1);
        assert_eq!(store.entries()[0].id, 3);

        assert!(fs::write(&path, "{broken json").is_ok());
        let broken = PromptStore::load_from(path.clone());
        assert!(broken.entries().is_empty());
        assert!(broken.warning().is_some());
        assert!(!path.exists());

        if let Some(dir) = path.parent() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}
