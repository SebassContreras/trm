//! Live async bridge from `trm-web` to `trm-daemon` over the daemon's private Unix socket.
//!
//! Never calls `Attach`, never resizes panes, and never starts stopped panes. Consumes
//! `SubscribeAgentFeed` plus periodic workspace listings (`ListProjects`/`ListTabs`/`ListPanes`),
//! tracks in-app `done` alerts (excluding `WaitingShells` and `WaitingSubagents`), and reconnects
//! cleanly if the daemon restarts or disconnects.

use std::{
    collections::HashMap,
    fs::File,
    io::{self, Read as _},
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use rustix::fs::{Mode, OFlags};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{
        UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::{Notify, broadcast, watch},
    time::{Instant, interval, sleep, timeout},
};
use trm_proto::{
    AgentKind, AgentStatus, AgentStatusLine, ClientMessage, MAX_FRAME_LEN, PROTOCOL_VERSION,
    PaneInfo, PendingApproval, ProjectInfo, ProtocolError, ServerMessage, SessionId, TabInfo,
};

use crate::api::{
    DaemonListDto, DaemonNodeDto, DoneAlertDto, PaneDto, PendingApprovalDto, ProjectDto, SseEvent,
    StatusLineDto, TabDto, WorkspaceSnapshot, agent_kind_str, agent_status_str, is_done_transition,
};

const DAEMONS_CONFIG_FILE: &str = "web-daemons.json";
const MAX_DAEMONS_CONFIG_BYTES: u64 = 64 * 1024;
const MAX_DAEMON_TARGETS: usize = 32;

/// One pre-configured `trm-daemon` Unix socket endpoint available to the mobile Daemons switcher.
///
/// Configured exclusively on the host (CLI / `web-daemons.json`); never writable over HTTP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonTarget {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub socket: PathBuf,
}

#[derive(Deserialize)]
struct StoredDaemonTarget {
    id: String,
    name: String,
    #[serde(default)]
    kind: Option<String>,
    socket: PathBuf,
}

fn read_private_config(path: &Path) -> io::Result<Option<String>> {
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
        return Err(io::Error::other("config path is not a regular file"));
    }
    let my_uid = rustix::process::geteuid().as_raw();
    if meta.uid() != my_uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "config file is not owned by the current user",
        ));
    }
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "config file must have 0600 permissions (no group/other access)",
        ));
    }
    if meta.len() > MAX_DAEMONS_CONFIG_BYTES {
        return Err(io::Error::other("config file exceeds 64 KiB limit"));
    }
    let mut buf = Vec::new();
    file.take(MAX_DAEMONS_CONFIG_BYTES + 1)
        .read_to_end(&mut buf)?;
    if (buf.len() as u64) > MAX_DAEMONS_CONFIG_BYTES {
        return Err(io::Error::other("config file exceeds 64 KiB limit"));
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "config file is not UTF-8"))
}

/// Builds the allow-listed daemon targets starting with `primary_socket` (`"local"`) plus any
/// additional pre-configured Unix-socket nodes in `<state_dir>/web-daemons.json`.
pub fn load_configured_targets(primary_socket: PathBuf, state_dir: Option<&Path>) -> Vec<DaemonTarget> {
    let mut targets = vec![DaemonTarget {
        id: "local".to_owned(),
        name: "Local".to_owned(),
        kind: "local".to_owned(),
        socket: primary_socket,
    }];
    let Some(dir) = state_dir else {
        return targets;
    };
    let config_path = dir.join(DAEMONS_CONFIG_FILE);
    let raw = match read_private_config(&config_path) {
        Ok(Some(raw)) => raw,
        Ok(None) => return targets,
        Err(err) => {
            eprintln!("trm-web: ignoring {}: {err}", config_path.display());
            return targets;
        }
    };
    let entries = match serde_json::from_str::<Vec<StoredDaemonTarget>>(&raw) {
        Ok(entries) => entries,
        Err(err) => {
            eprintln!("trm-web: ignoring invalid {}: {err}", config_path.display());
            return targets;
        }
    };
    for entry in entries {
        if targets.len() >= MAX_DAEMON_TARGETS {
            eprintln!("trm-web: ignoring extra daemon targets beyond {MAX_DAEMON_TARGETS}");
            break;
        }
        let id = entry.id.trim().to_owned();
        let name = entry.name.trim().to_owned();
        if id.is_empty() || name.is_empty() || !entry.socket.is_absolute() {
            eprintln!("trm-web: skipping invalid daemon target entry");
            continue;
        }
        if targets.iter().any(|t| t.id == id) {
            eprintln!("trm-web: skipping duplicate daemon target id '{id}'");
            continue;
        }
        let kind = entry
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("remote")
            .to_owned();
        targets.push(DaemonTarget {
            id,
            name,
            kind,
            socket: entry.socket,
        });
    }
    targets
}

const BROADCAST_CAPACITY: usize = 256;
const WORKSPACE_POLL_INTERVAL: Duration = Duration::from_secs(3);
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const RECONNECT_MIN: Duration = Duration::from_millis(250);
const RECONNECT_MAX: Duration = Duration::from_secs(2);
const MAX_ALERTS: usize = 50;

#[derive(Debug, thiserror::Error)]
pub enum BridgeError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("codec error: {0}")]
    Codec(#[from] postcard::Error),
    #[error("frame of {len} bytes exceeds {MAX_FRAME_LEN} byte limit")]
    FrameTooLarge { len: u64 },
    #[error("daemon I/O timed out")]
    Timeout,
    #[error("daemon closed connection")]
    Eof,
    #[error("daemon error: {0}")]
    Protocol(#[from] ProtocolError),
    #[error("unexpected handshake reply from daemon")]
    BadHandshake,
}

#[derive(Default)]
struct HubState {
    active_idx: usize,
    generation: u64,
    daemon_id: String,
    daemon_connected: bool,
    daemon_error: Option<String>,
    projects: Vec<ProjectInfo>,
    tabs: Vec<TabInfo>,
    panes: Vec<PaneInfo>,
    agents: HashMap<SessionId, (AgentKind, AgentStatus)>,
    status_lines: HashMap<SessionId, AgentStatusLine>,
    foreground_cmds: HashMap<SessionId, String>,
    approvals: HashMap<SessionId, PendingApproval>,
    alerts: Vec<DoneAlertDto>,
}

impl HubState {
    fn snapshot(&self) -> WorkspaceSnapshot {
        let projects = self.projects.iter().map(ProjectDto::from).collect();
        let tabs = self.tabs.iter().map(TabDto::from).collect();
        let panes = self
            .panes
            .iter()
            .map(|p| {
                let agent = self.agents.get(&p.id).copied();
                let sl = self.status_lines.get(&p.id);
                let cmd = self.foreground_cmds.get(&p.id).cloned();
                let approval = self.approvals.get(&p.id);
                PaneDto::from_info(p, agent, sl, cmd, approval)
            })
            .collect();
        WorkspaceSnapshot {
            daemon_id: self.daemon_id.clone(),
            daemon_connected: self.daemon_connected,
            daemon_error: self.daemon_error.clone(),
            projects,
            tabs,
            panes,
            alerts: self.alerts.clone(),
        }
    }

    fn locate_names(&self, session: SessionId) -> (String, String, String) {
        let Some(pane) = self.panes.iter().find(|p| p.id == session) else {
            return (String::new(), String::new(), format!("pane-{}", session.0));
        };
        let tab = self.tabs.iter().find(|t| t.id == pane.tab);
        let project = tab
            .and_then(|t| self.projects.iter().find(|p| p.id == t.project))
            .map(|p| p.name.clone())
            .unwrap_or_default();
        let tab_title = tab.map(|t| t.title.clone()).unwrap_or_default();
        (project, tab_title, pane.name.clone())
    }
}

/// Shared state and SSE event broadcaster backed by the active `trm-daemon` connection.
#[derive(Clone)]
pub struct DaemonHub {
    targets: Arc<Vec<DaemonTarget>>,
    active_tx: Arc<watch::Sender<(usize, u64)>>,
    state: Arc<RwLock<HubState>>,
    tx: broadcast::Sender<SseEvent>,
    next_alert_id: Arc<AtomicU64>,
    shutdown_tx: Arc<watch::Sender<bool>>,
    refresh_notify: Arc<Notify>,
}

impl DaemonHub {
    /// Spawns the background daemon supervisor targeting a single local `daemon_socket`.
    pub fn start(daemon_socket: PathBuf) -> Self {
        Self::start_with_targets(vec![DaemonTarget {
            id: "local".to_owned(),
            name: "Local".to_owned(),
            kind: "local".to_owned(),
            socket: daemon_socket,
        }])
    }

    /// Spawns the background daemon supervisor with an allow-listed set of daemon targets.
    ///
    /// Index 0 is selected initially. Callers must pass at least one target.
    pub fn start_with_targets(mut targets: Vec<DaemonTarget>) -> Self {
        if targets.is_empty() {
            targets.push(DaemonTarget {
                id: "local".to_owned(),
                name: "Local".to_owned(),
                kind: "local".to_owned(),
                socket: PathBuf::from("/nonexistent/trm-daemon.sock"),
            });
        }
        let initial_id = targets[0].id.clone();
        let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (active_tx, active_rx) = watch::channel((0usize, 0u64));
        let initial_state = HubState {
            daemon_id: initial_id,
            ..HubState::default()
        };
        let hub = Self {
            targets: Arc::new(targets),
            active_tx: Arc::new(active_tx),
            state: Arc::new(RwLock::new(initial_state)),
            tx,
            next_alert_id: Arc::new(AtomicU64::new(1)),
            shutdown_tx: Arc::new(shutdown_tx),
            refresh_notify: Arc::new(Notify::new()),
        };
        let worker = hub.clone();
        tokio::spawn(async move {
            worker.supervise(active_rx, shutdown_rx).await;
        });
        hub
    }

    /// Returns the Unix socket path of the currently selected `trm-daemon`.
    pub fn socket_path(&self) -> PathBuf {
        let idx = self.read_state().active_idx;
        self.targets
            .get(idx)
            .unwrap_or(&self.targets[0])
            .socket
            .clone()
    }

    /// Returns the identifier of the currently active daemon node.
    pub fn active_daemon_id(&self) -> String {
        self.read_state().daemon_id.clone()
    }

    /// Atomically captures `(daemon_id, socket, project_name)` under one state lock so launching
    /// a saved command cannot race across a concurrent daemon switch.
    pub(crate) fn active_target_and_project(&self, project_id: u64) -> (String, PathBuf, String) {
        let state = self.read_state();
        let target = self
            .targets
            .get(state.active_idx)
            .unwrap_or(&self.targets[0]);
        let project_name = state
            .projects
            .iter()
            .find(|p| p.id.0 == project_id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| format!("project-{project_id}"));
        (target.id.clone(), target.socket.clone(), project_name)
    }

    /// Lists all configured daemon nodes and reports the live connection state of the active one.
    pub fn daemons_status(&self) -> DaemonListDto {
        let state = self.read_state();
        let active_idx = if state.active_idx < self.targets.len() {
            state.active_idx
        } else {
            0
        };
        let daemons = self
            .targets
            .iter()
            .enumerate()
            .map(|(i, target)| {
                let active = i == active_idx;
                DaemonNodeDto {
                    id: target.id.clone(),
                    name: target.name.clone(),
                    kind: target.kind.clone(),
                    active,
                    connected: active.then_some(state.daemon_connected),
                    error: if active {
                        state.daemon_error.clone()
                    } else {
                        None
                    },
                }
            })
            .collect();
        DaemonListDto {
            active_id: self.targets[active_idx].id.clone(),
            daemons,
        }
    }

    /// Switches the active daemon to a configured target by `id`. Returns `None` if unknown.
    pub fn select_daemon(&self, id: &str) -> Option<DaemonListDto> {
        let target_idx = self.targets.iter().position(|t| t.id == id)?;
        {
            let mut state = self.write_state();
            if state.active_idx != target_idx {
                state.active_idx = target_idx;
                state.generation = state.generation.wrapping_add(1);
                state.daemon_id = self.targets[target_idx].id.clone();
                state.daemon_connected = false;
                state.daemon_error = Some("switching daemon...".to_owned());
                state.projects.clear();
                state.tabs.clear();
                state.panes.clear();
                state.agents.clear();
                state.status_lines.clear();
                state.foreground_cmds.clear();
                state.approvals.clear();
                state.alerts.clear();
                let _ = self.active_tx.send((target_idx, state.generation));
                let _ = self.tx.send(SseEvent::Snapshot(state.snapshot()));
            }
        }
        Some(self.daemons_status())
    }

    /// Wakes the supervisor to refresh workspace projects/tabs/panes immediately.
    pub fn nudge_refresh(&self) {
        self.refresh_notify.notify_one();
    }

    /// Executes a single request/response RPC against the currently active `trm-daemon` over a
    /// dedicated short-lived Unix socket connection so slow disk/subprocess RPCs never stall SSE.
    pub async fn rpc(&self, message: &ClientMessage) -> Result<ServerMessage, BridgeError> {
        let socket = self.socket_path();
        self.rpc_on(&socket, message).await
    }

    /// Executes a single request/response RPC against a specific pinned daemon `socket`.
    pub async fn rpc_on(
        &self,
        socket: &Path,
        message: &ClientMessage,
    ) -> Result<ServerMessage, BridgeError> {
        let mut shutdown = self.subscribe_shutdown();
        let (mut reader, mut writer) = connect_and_hello(socket, &mut shutdown).await?;
        send_cancellable(&mut writer, message, &mut shutdown).await?;
        let reply = tokio::select! {
            _ = shutdown.changed() => return Err(BridgeError::Eof),
            res = timeout(Duration::from_secs(15), read_frame_async::<ServerMessage, _>(&mut reader)) => {
                res.map_err(|_| BridgeError::Timeout)??
            }
        };
        match reply {
            ServerMessage::Error(e) => Err(BridgeError::Protocol(e)),
            other => Ok(other),
        }
    }

    /// Signals the background daemon supervisor and every active SSE stream to stop.
    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    /// Returns a receiver notified when [`Self::shutdown`] is invoked.
    pub fn subscribe_shutdown(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    pub fn snapshot(&self) -> WorkspaceSnapshot {
        self.read_state().snapshot()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<SseEvent> {
        self.tx.subscribe()
    }

    /// Acknowledges one alert (`Some(id)`) or all alerts (`None`) and broadcasts the update
    /// while holding `write_state()` so event ordering matches state mutations.
    pub fn ack_alert(&self, id: Option<u64>) {
        let mut state = self.write_state();
        match id {
            Some(target) => state.alerts.retain(|a| a.id != target),
            None => state.alerts.clear(),
        }
        let _ = self.tx.send(SseEvent::AlertAcked { id });
    }

    fn read_state(&self) -> std::sync::RwLockReadGuard<'_, HubState> {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write_state(&self) -> std::sync::RwLockWriteGuard<'_, HubState> {
        self.state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn supervise(
        self,
        mut active_rx: watch::Receiver<(usize, u64)>,
        mut shutdown: watch::Receiver<bool>,
    ) {
        let mut backoff = RECONNECT_MIN;
        loop {
            if *shutdown.borrow() {
                return;
            }
            let (idx, generation) = *active_rx.borrow_and_update();
            let socket = self
                .targets
                .get(idx)
                .unwrap_or(&self.targets[0])
                .socket
                .clone();
            let started = Instant::now();
            match self
                .run_once(&socket, generation, &mut active_rx, &mut shutdown)
                .await
            {
                Ok(RunStop::Shutdown) => return,
                Ok(RunStop::Switched) => {
                    backoff = RECONNECT_MIN;
                }
                Err(err) => {
                    if started.elapsed() > Duration::from_secs(5) {
                        backoff = RECONNECT_MIN;
                    }
                    eprintln!("trm-web: daemon connection lost: {err}");
                    let public_msg = match err {
                        BridgeError::Timeout => "trm-daemon timed out".to_owned(),
                        BridgeError::BadHandshake => {
                            "trm-daemon protocol handshake failed".to_owned()
                        }
                        BridgeError::Protocol(ProtocolError::VersionMismatch { .. }) => {
                            "trm-daemon protocol version mismatch".to_owned()
                        }
                        _ => "trm-daemon disconnected".to_owned(),
                    };
                    self.mark_disconnected(generation, public_msg);
                    tokio::select! {
                        _ = sleep(backoff) => {}
                        _ = active_rx.changed() => {
                            backoff = RECONNECT_MIN;
                        }
                        _ = shutdown.changed() => return,
                    }
                    backoff = (backoff * 2).min(RECONNECT_MAX);
                }
            }
        }
    }

    fn mark_disconnected(&self, generation: u64, reason: String) {
        let mut state = self.write_state();
        if state.generation != generation {
            return;
        }
        let was_connected = state.daemon_connected;
        let same_err = state.daemon_error.as_deref() == Some(reason.as_str());
        state.daemon_connected = false;
        state.daemon_error = Some(reason.clone());
        state.agents.clear();
        state.status_lines.clear();
        state.foreground_cmds.clear();
        state.approvals.clear();
        if was_connected || !same_err {
            let _ = self.tx.send(SseEvent::DaemonStatus {
                connected: false,
                error: Some(reason),
            });
        }
    }

    async fn run_once(
        &self,
        socket: &Path,
        generation: u64,
        active_rx: &mut watch::Receiver<(usize, u64)>,
        shutdown: &mut watch::Receiver<bool>,
    ) -> Result<RunStop, BridgeError> {
        let stream = tokio::select! {
            _ = shutdown.changed() => return Ok(RunStop::Shutdown),
            _ = active_rx.changed() => return Ok(RunStop::Switched),
            res = timeout(IO_TIMEOUT, UnixStream::connect(socket)) => {
                res.map_err(|_| BridgeError::Timeout)??
            }
        };
        let (mut reader, mut writer) = stream.into_split();

        send_cancellable(
            &mut writer,
            &ClientMessage::Hello {
                version: PROTOCOL_VERSION,
            },
            shutdown,
        )
        .await?;
        let hello = tokio::select! {
            _ = shutdown.changed() => return Ok(RunStop::Shutdown),
            _ = active_rx.changed() => return Ok(RunStop::Switched),
            res = timeout(IO_TIMEOUT, read_frame_async::<ServerMessage, _>(&mut reader)) => {
                res.map_err(|_| BridgeError::Timeout)??
            }
        };
        match hello {
            ServerMessage::Hello { .. } => {}
            ServerMessage::Error(e) => return Err(BridgeError::Protocol(e)),
            _ => return Err(BridgeError::BadHandshake),
        }

        // Initial workspace sync + subscribe to live daemon-wide agent feed (no Attach!).
        for req in [
            ClientMessage::ListProjects,
            ClientMessage::ListTabs,
            ClientMessage::ListPanes,
            ClientMessage::ListProcesses,
            ClientMessage::SubscribeAgentFeed,
        ] {
            send_cancellable(&mut writer, &req, shutdown).await?;
        }

        let mut poll = interval(WORKSPACE_POLL_INTERVAL);
        poll.tick().await;

        let mut initial_synced = false;

        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    return Ok(RunStop::Shutdown);
                }
                _ = active_rx.changed() => {
                    return Ok(RunStop::Switched);
                }
                _ = poll.tick() => {
                    for req in [
                        ClientMessage::ListProjects,
                        ClientMessage::ListTabs,
                        ClientMessage::ListPanes,
                        ClientMessage::ListProcesses,
                    ] {
                        send_cancellable(&mut writer, &req, shutdown).await?;
                    }
                }
                _ = self.refresh_notify.notified() => {
                    for req in [
                        ClientMessage::ListProjects,
                        ClientMessage::ListTabs,
                        ClientMessage::ListPanes,
                        ClientMessage::ListProcesses,
                    ] {
                        send_cancellable(&mut writer, &req, shutdown).await?;
                    }
                }
                frame = read_frame_async::<ServerMessage, _>(&mut reader) => {
                    let msg = frame?;
                    let need_refresh = self.handle_server_message(generation, msg, &mut initial_synced);
                    if need_refresh {
                        for req in [
                            ClientMessage::ListProjects,
                            ClientMessage::ListTabs,
                            ClientMessage::ListPanes,
                        ] {
                            send_cancellable(&mut writer, &req, shutdown).await?;
                        }
                    }
                }
            }
        }
    }

    /// Applies one `ServerMessage` to `HubState` and broadcasts any derived SSE events while
    /// holding `write_state()` so concurrent `ack_alert` and `select_daemon` calls stay strictly
    /// ordered. Ignores frames from superseded daemon generations.
    fn handle_server_message(
        &self,
        generation: u64,
        msg: ServerMessage,
        initial_synced: &mut bool,
    ) -> bool {
        match msg {
            ServerMessage::Projects { projects } => {
                let mut state = self.write_state();
                if state.generation != generation {
                    return false;
                }
                let diff = state.projects != projects;
                state.projects = projects;
                if *initial_synced && diff {
                    let _ = self.tx.send(SseEvent::Snapshot(state.snapshot()));
                }
                false
            }
            ServerMessage::Tabs { tabs } => {
                let mut state = self.write_state();
                if state.generation != generation {
                    return false;
                }
                let diff = state.tabs != tabs;
                state.tabs = tabs;
                if *initial_synced && diff {
                    let _ = self.tx.send(SseEvent::Snapshot(state.snapshot()));
                }
                false
            }
            ServerMessage::Panes { panes } => {
                let mut state = self.write_state();
                if state.generation != generation {
                    return false;
                }
                let diff = state.panes != panes;
                state.panes = panes;
                if *initial_synced && diff {
                    let _ = self.tx.send(SseEvent::Snapshot(state.snapshot()));
                }
                false
            }
            ServerMessage::Processes { processes } => {
                let mut cmds = HashMap::new();
                for proc in processes {
                    if let Some(cmd) = proc.foreground_cmd {
                        cmds.insert(proc.session, cmd);
                    }
                }
                let mut state = self.write_state();
                if state.generation != generation {
                    return false;
                }
                let diff = state.foreground_cmds != cmds;
                state.foreground_cmds = cmds;
                if *initial_synced && diff {
                    let _ = self.tx.send(SseEvent::Snapshot(state.snapshot()));
                }
                false
            }
            ServerMessage::AgentFeedSubscribed { states } => {
                let mut state = self.write_state();
                if state.generation != generation {
                    return false;
                }
                let was_connected = state.daemon_connected;
                state.daemon_connected = true;
                state.daemon_error = None;
                state.agents.clear();
                state.status_lines.clear();
                state.approvals.clear();
                for item in states {
                    state.agents.insert(item.session, (item.agent, item.status));
                    if let Some(sl) = item.status_line {
                        state.status_lines.insert(item.session, sl);
                    }
                    if let Some(approval) = item.pending_approval {
                        state.approvals.insert(item.session, approval);
                    }
                }
                *initial_synced = true;
                if !was_connected {
                    let _ = self.tx.send(SseEvent::DaemonStatus {
                        connected: true,
                        error: None,
                    });
                }
                let _ = self.tx.send(SseEvent::Snapshot(state.snapshot()));
                false
            }
            ServerMessage::AgentStatus {
                session,
                agent,
                status,
            } => {
                let mut state = self.write_state();
                if state.generation != generation {
                    return false;
                }
                let prev = state.agents.get(&session).map(|(_, s)| *s);
                if status == AgentStatus::Done {
                    state.agents.remove(&session);
                    state.status_lines.remove(&session);
                    state.approvals.remove(&session);
                } else {
                    state.agents.insert(session, (agent, status));
                    if agent != AgentKind::Claude {
                        state.approvals.remove(&session);
                    }
                }
                let alert = if is_done_transition(prev, status) {
                    let (project, tab, pane) = state.locate_names(session);
                    let dto = DoneAlertDto {
                        id: self.next_alert_id.fetch_add(1, Ordering::Relaxed),
                        session: session.0,
                        project,
                        tab,
                        pane,
                        agent: agent_kind_str(agent).to_owned(),
                        status: agent_status_str(status).to_owned(),
                        at: jiff::Timestamp::now().as_second(),
                    };
                    state.alerts.insert(0, dto.clone());
                    state.alerts.truncate(MAX_ALERTS);
                    Some(dto)
                } else {
                    None
                };
                let unknown_pane = !state.panes.iter().any(|p| p.id == session);
                let _ = self.tx.send(SseEvent::AgentStatus {
                    session: session.0,
                    agent: agent_kind_str(agent).to_owned(),
                    status: agent_status_str(status).to_owned(),
                });
                if let Some(alert) = alert {
                    let _ = self.tx.send(SseEvent::DoneAlert(alert));
                }
                unknown_pane
            }
            ServerMessage::AgentStatusLineChanged {
                session,
                status_line,
            } => {
                let dto = StatusLineDto::from(&status_line);
                let mut state = self.write_state();
                if state.generation != generation {
                    return false;
                }
                state.status_lines.insert(session, status_line);
                let _ = self.tx.send(SseEvent::StatusLine {
                    session: session.0,
                    status_line: dto,
                });
                false
            }
            ServerMessage::ApprovalChanged { session, approval } => {
                let dto = approval.as_ref().map(PendingApprovalDto::from);
                let mut state = self.write_state();
                if state.generation != generation {
                    return false;
                }
                match approval {
                    Some(pending) => {
                        state.approvals.insert(session, pending);
                    }
                    None => {
                        state.approvals.remove(&session);
                    }
                }
                let _ = self.tx.send(SseEvent::ApprovalChanged {
                    session: session.0,
                    approval: dto,
                });
                false
            }
            ServerMessage::SessionExited { session, .. } => {
                let mut state = self.write_state();
                if state.generation != generation {
                    return false;
                }
                state.agents.remove(&session);
                state.status_lines.remove(&session);
                state.foreground_cmds.remove(&session);
                state.approvals.remove(&session);
                true
            }
            ServerMessage::Error(err) => {
                eprintln!("trm-web: daemon reported error: {err}");
                false
            }
            _ => false,
        }
    }
}

enum RunStop {
    Shutdown,
    Switched,
}

/// Connects to `socket` and completes the `trm-proto` `Hello` handshake cleanly.
pub(crate) async fn connect_and_hello(
    socket: &Path,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<(OwnedReadHalf, OwnedWriteHalf), BridgeError> {
    if *shutdown.borrow() {
        return Err(BridgeError::Eof);
    }
    let stream = tokio::select! {
        _ = shutdown.changed() => return Err(BridgeError::Eof),
        res = timeout(IO_TIMEOUT, UnixStream::connect(socket)) => {
            res.map_err(|_| BridgeError::Timeout)??
        }
    };
    let (mut reader, mut writer) = stream.into_split();
    send_cancellable(
        &mut writer,
        &ClientMessage::Hello {
            version: PROTOCOL_VERSION,
        },
        shutdown,
    )
    .await?;
    let hello = tokio::select! {
        _ = shutdown.changed() => return Err(BridgeError::Eof),
        res = timeout(IO_TIMEOUT, read_frame_async::<ServerMessage, _>(&mut reader)) => {
            res.map_err(|_| BridgeError::Timeout)??
        }
    };
    match hello {
        ServerMessage::Hello { .. } => Ok((reader, writer)),
        ServerMessage::Error(e) => Err(BridgeError::Protocol(e)),
        _ => Err(BridgeError::BadHandshake),
    }
}

pub(crate) async fn send_cancellable<T: Serialize, W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &T,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<(), BridgeError> {
    if *shutdown.borrow() {
        return Err(BridgeError::Eof);
    }
    tokio::select! {
        _ = shutdown.changed() => Err(BridgeError::Eof),
        res = timeout(IO_TIMEOUT, write_frame_async(writer, message)) => {
            res.map_err(|_| BridgeError::Timeout)?
        }
    }
}

async fn write_frame_async<T: Serialize, W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &T,
) -> Result<(), BridgeError> {
    let payload = postcard::to_allocvec(message)?;
    let len = u64::try_from(payload.len()).unwrap_or(u64::MAX);
    let len32 = u32::try_from(len)
        .ok()
        .filter(|l| *l <= MAX_FRAME_LEN)
        .ok_or(BridgeError::FrameTooLarge { len })?;
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&len32.to_be_bytes());
    frame.extend_from_slice(&payload);
    writer.write_all(&frame).await?;
    writer.flush().await?;
    Ok(())
}

pub(crate) async fn read_frame_async<T: DeserializeOwned, R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<T, BridgeError> {
    let mut header = [0u8; 4];
    match reader.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Err(BridgeError::Eof),
        Err(e) => return Err(BridgeError::Io(e)),
    }
    let len = u32::from_be_bytes(header);
    if len > MAX_FRAME_LEN {
        return Err(BridgeError::FrameTooLarge {
            len: u64::from(len),
        });
    }
    let mut payload = vec![0u8; len as usize];
    reader.read_exact(&mut payload).await?;
    Ok(postcard::from_bytes(&payload)?)
}
