//! Local configuration for configured `trm-daemon` endpoints (WSL and SSH).

#![allow(dead_code)]

use std::{
    collections::HashMap,
    env, fmt, fs::{self, OpenOptions}, io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    task::{Poll, Waker},
};

use serde::{Deserialize, Serialize};

use crate::{
    client::{Handle, Status},
    transport::{TransportError, validate_ssh_host},
};

pub const DEFAULT_DAEMON_ID: &str = "workstation";
pub const DEFAULT_DAEMON_NAME: &str = "Workstation";
const CONFIG_FILE_NAME: &str = "daemons.json";
const CLIENT_LOG_FILE_NAME: &str = "client.log";

/// Appends a timestamped event or error line to `client.log` beside `daemons.json`.
pub fn log_event(message: &str) {
    let Some(path) = client_log_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) else {
        return;
    };
    let ts = jiff::Timestamp::now();
    let _ = writeln!(file, "[{ts}] {message}");
}

/// Location of `client.log` on the client machine.
pub fn client_log_path() -> Option<PathBuf> {
    config_path().map(|p| p.with_file_name(CLIENT_LOG_FILE_NAME))
}

/// Stable client-local identifier for a configured daemon.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DaemonId(pub String);

impl DaemonId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DaemonId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// How `trm-ui` connects to a `trm-daemon` instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DaemonTransport {
    Wsl {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        distro: Option<String>,
        daemon_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        socket: Option<String>,
    },
    Ssh {
        host: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wsl_distro: Option<String>,
        #[serde(default)]
        via_wsl: bool,
        daemon_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        socket: Option<String>,
    },
}

impl DaemonTransport {
    pub fn daemon_path(&self) -> &str {
        match self {
            Self::Wsl { daemon_path, .. } | Self::Ssh { daemon_path, .. } => daemon_path,
        }
    }

    pub fn socket(&self) -> Option<&str> {
        match self {
            Self::Wsl { socket, .. } | Self::Ssh { socket, .. } => {
                socket.as_deref().filter(|s| !s.is_empty())
            }
        }
    }

    pub fn kind_label(&self) -> &'static str {
        match self {
            Self::Wsl { .. } => "WSL",
            Self::Ssh { .. } => "SSH",
        }
    }
}

/// One configured daemon entry shown in the Daemons and Projects panels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonEntry {
    pub id: DaemonId,
    pub name: String,
    pub transport: DaemonTransport,
    #[serde(default = "default_auto_connect")]
    pub auto_connect: bool,
}

fn default_auto_connect() -> bool {
    true
}

/// Client-local list of configured daemons persisted in `daemons.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonsConfig {
    pub daemons: Vec<DaemonEntry>,
}

#[derive(Debug, thiserror::Error)]
pub enum DaemonConfigError {
    #[error("daemon id cannot be empty")]
    EmptyId,
    #[error("daemon name cannot be empty")]
    EmptyName,
    #[error("daemon binary path cannot be empty")]
    EmptyDaemonPath,
    #[error(transparent)]
    InvalidTransport(#[from] TransportError),
    #[error("duplicate daemon id {0:?}")]
    DuplicateId(String),
    #[error("cannot remove the last configured daemon")]
    CannotRemoveLast,
    #[error("unknown daemon id {0:?}")]
    UnknownId(String),
    #[error("failed to serialize daemons config: {0}")]
    Serialize(#[from] serde_json::Error),
    #[error("failed to write daemons config at {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct ManagerInner {
    entries: Vec<DaemonEntry>,
    handles: HashMap<DaemonId, Handle>,
    active: DaemonId,
    config_path: Option<PathBuf>,
    warning: Option<String>,
    default_size: (u16, u16),
    switch_request: Option<DaemonId>,
}

struct SwitchSignal {
    pending: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

impl SwitchSignal {
    fn new() -> Self {
        Self {
            pending: AtomicBool::new(false),
            waker: Mutex::new(None),
        }
    }

    fn notify(&self) {
        self.pending.store(true, Ordering::SeqCst);
        if let Some(waker) = lock(&self.waker).take() {
            waker.wake();
        }
    }

    async fn wait(&self) {
        std::future::poll_fn(|cx| {
            if self.pending.swap(false, Ordering::SeqCst) {
                let _ = lock(&self.waker).take();
                return Poll::Ready(());
            }
            *lock(&self.waker) = Some(cx.waker().clone());
            if self.pending.swap(false, Ordering::SeqCst) {
                let _ = lock(&self.waker).take();
                return Poll::Ready(());
            }
            Poll::Pending
        })
        .await;
    }
}

/// Cloneable registry owning configured daemons and their active `Handle`s.
#[derive(Clone)]
pub struct DaemonManager {
    inner: Arc<Mutex<ManagerInner>>,
    switch_signal: Arc<SwitchSignal>,
}

impl DaemonManager {
    /// Creates a manager from loaded config and connects all `auto_connect` daemons.
    pub fn start(
        config: DaemonsConfig,
        config_path: Option<PathBuf>,
        warning: Option<String>,
        cols: u16,
        rows: u16,
    ) -> Self {
        let active = config
            .daemons
            .first()
            .map(|e| e.id.clone())
            .unwrap_or_else(|| DaemonId(DEFAULT_DAEMON_ID.to_owned()));
        let mut handles = HashMap::new();
        for entry in &config.daemons {
            if entry.auto_connect || entry.id == active {
                handles.insert(
                    entry.id.clone(),
                    Handle::start_transport(entry.transport.clone(), cols, rows),
                );
            }
        }
        Self {
            inner: Arc::new(Mutex::new(ManagerInner {
                entries: config.daemons,
                handles,
                active,
                config_path,
                warning: warning.clone(),
                default_size: (cols, rows),
                switch_request: None,
            })),
            switch_signal: Arc::new(SwitchSignal::new()),
        }
    }

    #[cfg(test)]
    pub fn single_for_test(handle: Handle) -> Self {
        let id = DaemonId(DEFAULT_DAEMON_ID.to_owned());
        let mut handles = HashMap::new();
        handles.insert(id.clone(), handle);
        Self {
            inner: Arc::new(Mutex::new(ManagerInner {
                entries: vec![DaemonEntry {
                    id: id.clone(),
                    name: DEFAULT_DAEMON_NAME.to_owned(),
                    transport: DaemonTransport::Wsl {
                        distro: None,
                        daemon_path: "trm-daemon".to_owned(),
                        socket: None,
                    },
                    auto_connect: true,
                }],
                handles,
                active: id,
                config_path: None,
                warning: None,
                default_size: (80, 24),
                switch_request: None,
            })),
            switch_signal: Arc::new(SwitchSignal::new()),
        }
    }

    pub fn entries(&self) -> Vec<DaemonEntry> {
        lock(&self.inner).entries.clone()
    }

    pub fn warning(&self) -> Option<String> {
        lock(&self.inner).warning.clone()
    }

    pub fn active_id(&self) -> DaemonId {
        lock(&self.inner).active.clone()
    }

    pub fn active_name(&self) -> String {
        let inner = lock(&self.inner);
        inner
            .entries
            .iter()
            .find(|e| e.id == inner.active)
            .map(|e| e.name.clone())
            .unwrap_or_else(|| inner.active.0.clone())
    }

    pub fn handle_for(&self, id: &DaemonId) -> Option<Handle> {
        lock(&self.inner).handles.get(id).cloned()
    }

    pub fn active_handle(&self) -> Option<Handle> {
        let inner = lock(&self.inner);
        inner.handles.get(&inner.active).cloned()
    }

    pub fn all_handles(&self) -> Vec<(DaemonId, Handle)> {
        lock(&self.inner)
            .handles
            .iter()
            .map(|(id, h)| (id.clone(), h.clone()))
            .collect()
    }

    pub fn status_for(&self, id: &DaemonId) -> Option<Status> {
        let handle = self.handle_for(id)?;
        Some(handle.read(|m| m.status.clone()))
    }

    pub fn request_switch(&self, id: &DaemonId) {
        let mut inner = lock(&self.inner);
        if inner.entries.iter().any(|e| &e.id == id) {
            inner.switch_request = Some(id.clone());
            drop(inner);
            self.switch_signal.notify();
        }
    }

    /// Waits immediately until a daemon switch request is queued and returns `(id, handle)`.
    pub async fn wait_switch(&self) -> (DaemonId, Handle) {
        loop {
            if let Some(next) = self.take_switch_request() {
                return next;
            }
            self.switch_signal.wait().await;
        }
    }

    pub fn take_switch_request(&self) -> Option<(DaemonId, Handle)> {
        let mut inner = lock(&self.inner);
        let id = inner.switch_request.take()?;
        let handle = inner.handles.get(&id).cloned()?;
        inner.active = id.clone();
        Some((id, handle))
    }

    pub fn connect(&self, id: &DaemonId) {
        let mut inner = lock(&self.inner);
        if inner.handles.contains_key(id) {
            return;
        }
        let Some(entry) = inner.entries.iter().find(|e| &e.id == id).cloned() else {
            return;
        };
        let (cols, rows) = inner.default_size;
        log_event(&format!(
            "daemon connect id={} name={:?} kind={}",
            entry.id,
            entry.name,
            entry.transport.kind_label()
        ));
        let handle = Handle::start_transport(entry.transport, cols, rows);
        inner.handles.insert(id.clone(), handle);
        let wake = inner.active == *id;
        if wake {
            inner.switch_request = Some(id.clone());
        }
        drop(inner);
        if wake {
            self.switch_signal.notify();
        }
    }

    pub fn disconnect(&self, id: &DaemonId) {
        let handle = lock(&self.inner).handles.remove(id);
        if let Some(handle) = handle {
            log_event(&format!("daemon disconnect id={id}"));
            handle.disconnect();
        }
    }

    pub fn reconnect(&self, id: &DaemonId) {
        self.disconnect(id);
        self.connect(id);
    }

    pub fn add_entry(&self, entry: DaemonEntry) -> Result<(), DaemonConfigError> {
        let mut inner = lock(&self.inner);
        let mut next = inner.entries.clone();
        next.push(entry.clone());
        let config = DaemonsConfig { daemons: next };
        validate_config(&config)?;
        if let Some(path) = inner.config_path.as_deref() {
            save_to(path, &config)?;
        }
        inner.entries = config.daemons;
        if entry.auto_connect {
            let (cols, rows) = inner.default_size;
            let handle = Handle::start_transport(entry.transport, cols, rows);
            inner.handles.insert(entry.id, handle);
        }
        Ok(())
    }

    pub fn update_entry(&self, entry: DaemonEntry) -> Result<(), DaemonConfigError> {
        let mut inner = lock(&self.inner);
        let Some(pos) = inner.entries.iter().position(|e| e.id == entry.id) else {
            return Err(DaemonConfigError::UnknownId(entry.id.0));
        };
        let transport_changed = inner.entries[pos].transport != entry.transport;
        let mut next = inner.entries.clone();
        next[pos] = entry.clone();
        let config = DaemonsConfig { daemons: next };
        validate_config(&config)?;
        if let Some(path) = inner.config_path.as_deref() {
            save_to(path, &config)?;
        }
        inner.entries = config.daemons;
        if transport_changed && inner.handles.contains_key(&entry.id) {
            if let Some(old) = inner.handles.remove(&entry.id) {
                old.disconnect();
            }
            let (cols, rows) = inner.default_size;
            let handle = Handle::start_transport(entry.transport, cols, rows);
            inner.handles.insert(entry.id.clone(), handle);
            let wake = inner.active == entry.id;
            if wake {
                inner.switch_request = Some(entry.id);
            }
            drop(inner);
            if wake {
                self.switch_signal.notify();
            }
        }
        Ok(())
    }

    pub fn remove_entry(&self, id: &DaemonId) -> Result<(), DaemonConfigError> {
        let mut inner = lock(&self.inner);
        if inner.entries.len() <= 1 {
            return Err(DaemonConfigError::CannotRemoveLast);
        }
        let Some(pos) = inner.entries.iter().position(|e| &e.id == id) else {
            return Err(DaemonConfigError::UnknownId(id.0.clone()));
        };
        let mut next = inner.entries.clone();
        next.remove(pos);
        let config = DaemonsConfig { daemons: next };
        if let Some(path) = inner.config_path.as_deref() {
            save_to(path, &config)?;
        }
        inner.entries = config.daemons;
        if let Some(old) = inner.handles.remove(id) {
            old.disconnect();
        }
        let mut wake = false;
        if inner.active == *id
            && let Some(first) = inner.entries.first()
        {
            inner.active = first.id.clone();
            if inner.handles.contains_key(&inner.active) {
                inner.switch_request = Some(inner.active.clone());
                wake = true;
            }
        }
        drop(inner);
        if wake {
            self.switch_signal.notify();
        }
        Ok(())
    }
}

/// Builds the default single-daemon config targeting local WSL.
pub fn default_config(daemon_path: &str, socket: Option<&str>) -> DaemonsConfig {
    DaemonsConfig {
        daemons: vec![DaemonEntry {
            id: DaemonId(DEFAULT_DAEMON_ID.to_owned()),
            name: DEFAULT_DAEMON_NAME.to_owned(),
            transport: DaemonTransport::Wsl {
                distro: None,
                daemon_path: daemon_path.to_owned(),
                socket: socket.map(str::to_owned),
            },
            auto_connect: true,
        }],
    }
}

/// Default location for `daemons.json` on the client machine.
pub fn config_path() -> Option<PathBuf> {
    if let Some(appdata) = env::var_os("APPDATA") {
        return Some(PathBuf::from(appdata).join("trm").join(CONFIG_FILE_NAME));
    }
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME") {
        return Some(PathBuf::from(xdg).join("trm").join(CONFIG_FILE_NAME));
    }
    env::var_os("HOME").map(|home| {
        PathBuf::from(home)
            .join(".config")
            .join("trm")
            .join(CONFIG_FILE_NAME)
    })
}

/// Loads `daemons.json` if present; otherwise returns the default local WSL config.
/// A file that cannot be used is set aside, so the next change does not overwrite what the user
/// had, and the default config is returned with a warning.
pub fn load_from(
    path: &Path,
    fallback_daemon_path: &str,
    fallback_socket: Option<&str>,
) -> (DaemonsConfig, Option<String>) {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return (default_config(fallback_daemon_path, fallback_socket), None);
        }
        Err(e) => {
            return (
                default_config(fallback_daemon_path, fallback_socket),
                Some(format!("cannot read {}: {e}", path.display())),
            );
        }
    };

    match parse_config(&text) {
        Ok(config) => (config, None),
        Err(reason) => (
            default_config(fallback_daemon_path, fallback_socket),
            Some(format!("{} {reason}; {}", path.display(), set_aside(path))),
        ),
    }
}

fn parse_config(text: &str) -> Result<DaemonsConfig, String> {
    // Some Windows editors start the file with a byte order mark.
    let config: DaemonsConfig = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("cannot be parsed: {e}"))?;
    if config.daemons.is_empty() {
        return Err("has no daemons configured".to_owned());
    }
    validate_config(&config).map_err(|e| format!("is invalid: {e}"))?;
    Ok(config)
}

/// Renames an unusable config file and says where it went.
fn set_aside(path: &Path) -> String {
    let kept = path.with_extension(format!("broken-{}.json", jiff::Timestamp::now().as_second()));
    match fs::rename(path, &kept) {
        Ok(()) => format!("it was kept as {}", kept.display()),
        Err(e) => format!("fix it before changing any daemon here, or it will be lost ({e})"),
    }
}

/// Validates and atomically writes `daemons.json`.
pub fn save_to(path: &Path, config: &DaemonsConfig) -> Result<(), DaemonConfigError> {
    validate_config(config)?;
    let json = serde_json::to_string_pretty(config)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| DaemonConfigError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json).map_err(|source| DaemonConfigError::Io {
        path: tmp.clone(),
        source,
    })?;
    fs::rename(&tmp, path).map_err(|source| DaemonConfigError::Io {
        path: path.to_path_buf(),
        source,
    })
}

pub fn validate_config(config: &DaemonsConfig) -> Result<(), DaemonConfigError> {
    let mut seen = Vec::with_capacity(config.daemons.len());
    for entry in &config.daemons {
        validate_entry(entry)?;
        if seen.contains(&entry.id) {
            return Err(DaemonConfigError::DuplicateId(entry.id.0.clone()));
        }
        seen.push(entry.id.clone());
    }
    Ok(())
}

pub fn validate_entry(entry: &DaemonEntry) -> Result<(), DaemonConfigError> {
    if entry.id.0.trim().is_empty() {
        return Err(DaemonConfigError::EmptyId);
    }
    if entry.name.trim().is_empty() {
        return Err(DaemonConfigError::EmptyName);
    }
    if entry.transport.daemon_path().trim().is_empty() {
        return Err(DaemonConfigError::EmptyDaemonPath);
    }
    if let DaemonTransport::Ssh { host, wsl_distro, .. } = &entry.transport {
        validate_ssh_host(host)?;
        if let Some(distro) = wsl_distro.as_deref().filter(|d| !d.is_empty()) {
            validate_ssh_host(distro)?;
        }
    }
    Ok(())
}

/// Generates a unique slug `DaemonId` from a display name.
pub fn slug_for_name(name: &str, existing: &[DaemonEntry]) -> DaemonId {
    let mut base = String::new();
    let mut prev_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            base.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !base.is_empty() {
            base.push('-');
            prev_dash = true;
        }
    }
    while base.ends_with('-') {
        base.pop();
    }
    if base.is_empty() {
        base = "daemon".to_owned();
    }

    if !existing.iter().any(|d| d.id.0 == base) {
        return DaemonId(base);
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{base}-{n}");
        if !existing.iter().any(|d| d.id.0 == candidate) {
            return DaemonId(candidate);
        }
        n += 1;
    }
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn temp_config_path(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        env::temp_dir().join(format!("trm-daemons-test-{label}-{nanos}.json"))
    }

    #[test]
    fn roundtrip_save_and_load() {
        let path = temp_config_path("roundtrip");
        let config = DaemonsConfig {
            daemons: vec![
                DaemonEntry {
                    id: DaemonId("workstation".to_owned()),
                    name: "Workstation".to_owned(),
                    transport: DaemonTransport::Wsl {
                        distro: None,
                        daemon_path: "trm-daemon".to_owned(),
                        socket: None,
                    },
                    auto_connect: true,
                },
                DaemonEntry {
                    id: DaemonId("desarrollo".to_owned()),
                    name: "Desarrollo".to_owned(),
                    transport: DaemonTransport::Ssh {
                        host: "des-srv".to_owned(),
                        wsl_distro: Some("Debian".to_owned()),
                        via_wsl: true,
                        daemon_path: "trm-daemon".to_owned(),
                        socket: Some("/run/user/1000/trm.sock".to_owned()),
                    },
                    auto_connect: false,
                },
            ],
        };

        let saved = save_to(&path, &config);
        assert!(saved.is_ok(), "save failed: {saved:?}");

        let (loaded, warning) = load_from(&path, "trm-daemon", None);
        assert!(warning.is_none(), "unexpected warning: {warning:?}");
        assert_eq!(loaded, config);

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn missing_file_returns_default_workstation() {
        let path = temp_config_path("missing");
        let (loaded, warning) = load_from(&path, "/custom/trm-daemon", Some("/tmp/dev.sock"));
        assert!(warning.is_none());
        assert_eq!(loaded.daemons.len(), 1);
        assert_eq!(loaded.daemons[0].id.as_str(), DEFAULT_DAEMON_ID);
        assert_eq!(loaded.daemons[0].name, DEFAULT_DAEMON_NAME);
        assert_eq!(
            loaded.daemons[0].transport.daemon_path(),
            "/custom/trm-daemon"
        );
        assert_eq!(loaded.daemons[0].transport.socket(), Some("/tmp/dev.sock"));
    }

    #[test]
    fn corrupt_file_falls_back_with_warning() {
        let path = temp_config_path("corrupt");
        let _ = fs::write(&path, "{not valid json");
        let (loaded, warning) = load_from(&path, "trm-daemon", None);
        assert_eq!(loaded.daemons[0].name, DEFAULT_DAEMON_NAME);

        // What the user had survives the next save, under the name the warning gives.
        assert!(save_to(&path, &loaded).is_ok());
        let warning = warning.unwrap_or_default();
        let kept = warning.rsplit("kept as ").next().unwrap_or_default();
        assert_eq!(fs::read_to_string(kept).ok().as_deref(), Some("{not valid json"));
        let _ = fs::remove_file(kept);

        // A byte order mark is not a reason to refuse the file.
        let text = fs::read_to_string(&path).unwrap_or_default();
        let _ = fs::write(&path, format!("\u{feff}{text}"));
        assert_eq!(load_from(&path, "trm-daemon", None), (loaded, None));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn validation_rejects_duplicate_ids_and_bad_ssh_host() {
        let bad_ssh = DaemonsConfig {
            daemons: vec![DaemonEntry {
                id: DaemonId("bad".to_owned()),
                name: "Bad".to_owned(),
                transport: DaemonTransport::Ssh {
                    host: "-oProxyCommand=id".to_owned(),
                    wsl_distro: None,
                    via_wsl: false,
                    daemon_path: "trm-daemon".to_owned(),
                    socket: None,
                },
                auto_connect: true,
            }],
        };
        assert!(validate_config(&bad_ssh).is_err());

        let dup = DaemonsConfig {
            daemons: vec![
                DaemonEntry {
                    id: DaemonId("same".to_owned()),
                    name: "One".to_owned(),
                    transport: DaemonTransport::Wsl {
                        distro: None,
                        daemon_path: "trm-daemon".to_owned(),
                        socket: None,
                    },
                    auto_connect: true,
                },
                DaemonEntry {
                    id: DaemonId("same".to_owned()),
                    name: "Two".to_owned(),
                    transport: DaemonTransport::Wsl {
                        distro: None,
                        daemon_path: "trm-daemon".to_owned(),
                        socket: None,
                    },
                    auto_connect: true,
                },
            ],
        };
        assert!(validate_config(&dup).is_err());
    }

    #[test]
    fn slug_for_name_generates_unique_ids() {
        let existing = vec![DaemonEntry {
            id: DaemonId("desarrollo".to_owned()),
            name: "Desarrollo".to_owned(),
            transport: DaemonTransport::Ssh {
                host: "des".to_owned(),
                wsl_distro: None,
                via_wsl: false,
                daemon_path: "trm-daemon".to_owned(),
                socket: None,
            },
            auto_connect: true,
        }];
        assert_eq!(slug_for_name("Desarrollo", &existing).as_str(), "desarrollo-2");
        assert_eq!(slug_for_name("Pre Prod!", &existing).as_str(), "pre-prod");
        assert_eq!(slug_for_name("   ", &existing).as_str(), "daemon");
    }

    #[test]
    fn switch_request_updates_active_daemon_immediately() {
        let first = DaemonEntry {
            id: DaemonId("workstation".to_owned()),
            name: "Workstation".to_owned(),
            transport: DaemonTransport::Wsl {
                distro: None,
                daemon_path: "trm-daemon".to_owned(),
                socket: None,
            },
            auto_connect: false,
        };
        let second = DaemonEntry {
            id: DaemonId("desarrollo".to_owned()),
            name: "Desarrollo".to_owned(),
            transport: DaemonTransport::Ssh {
                host: "srv-des".to_owned(),
                wsl_distro: Some("Debian".to_owned()),
                via_wsl: true,
                daemon_path: "/usr/local/bin/trm-daemon".to_owned(),
                socket: None,
            },
            auto_connect: false,
        };
        let manager = DaemonManager {
            inner: Arc::new(Mutex::new(ManagerInner {
                entries: vec![first, second],
                handles: HashMap::from([
                    (
                        DaemonId("workstation".to_owned()),
                        Handle::disconnected_for_test(),
                    ),
                    (
                        DaemonId("desarrollo".to_owned()),
                        Handle::disconnected_for_test(),
                    ),
                ]),
                active: DaemonId("workstation".to_owned()),
                config_path: None,
                warning: None,
                default_size: (80, 24),
                switch_request: None,
            })),
            switch_signal: Arc::new(SwitchSignal::new()),
        };

        manager.request_switch(&DaemonId("desarrollo".to_owned()));
        let switched = manager.take_switch_request();
        assert!(switched.is_some());
        if let Some((id, _)) = switched {
            assert_eq!(id.as_str(), "desarrollo");
        }
        assert_eq!(manager.active_id().as_str(), "desarrollo");
    }
}
