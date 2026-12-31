//! Live async bridge from `trm-web` to `trm-daemon` over the daemon's private Unix socket.
//!
//! Never calls `Attach`, never resizes panes, and never starts stopped panes. Consumes
//! `SubscribeAgentFeed` plus periodic workspace listings (`ListProjects`/`ListTabs`/`ListPanes`),
//! tracks in-app `done` alerts (excluding `WaitingShells` and `WaitingSubagents`), and reconnects
//! cleanly if the daemon restarts or disconnects.

use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use serde::{Serialize, de::DeserializeOwned};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::UnixStream,
    sync::{Notify, broadcast, watch},
    time::{Instant, interval, sleep, timeout},
};
use trm_proto::{
    AgentKind, AgentStatus, AgentStatusLine, ClientMessage, MAX_FRAME_LEN, PROTOCOL_VERSION,
    PaneInfo, PendingApproval, ProjectInfo, ProtocolError, ServerMessage, SessionId, TabInfo,
};

use crate::api::{
    DoneAlertDto, PaneDto, PendingApprovalDto, ProjectDto, SseEvent, StatusLineDto, TabDto,
    WorkspaceSnapshot, agent_kind_str, agent_status_str, is_done_transition,
};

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

/// Shared state and SSE event broadcaster backed by one `trm-daemon` connection.
#[derive(Clone)]
pub struct DaemonHub {
    socket: Arc<PathBuf>,
    state: Arc<RwLock<HubState>>,
    tx: broadcast::Sender<SseEvent>,
    next_alert_id: Arc<AtomicU64>,
    shutdown_tx: Arc<watch::Sender<bool>>,
    refresh_notify: Arc<Notify>,
}

impl DaemonHub {
    /// Spawns the background daemon supervisor targeting `daemon_socket`.
    pub fn start(daemon_socket: PathBuf) -> Self {
        let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let hub = Self {
            socket: Arc::new(daemon_socket.clone()),
            state: Arc::new(RwLock::new(HubState::default())),
            tx,
            next_alert_id: Arc::new(AtomicU64::new(1)),
            shutdown_tx: Arc::new(shutdown_tx),
            refresh_notify: Arc::new(Notify::new()),
        };
        let worker = hub.clone();
        tokio::spawn(async move {
            worker.supervise(daemon_socket, shutdown_rx).await;
        });
        hub
    }

    /// Wakes the supervisor to refresh workspace projects/tabs/panes immediately.
    pub fn nudge_refresh(&self) {
        self.refresh_notify.notify_one();
    }

    /// Executes a single request/response RPC against `trm-daemon` over a dedicated short-lived
    /// Unix socket connection so slow disk/subprocess RPCs never stall the live SSE stream.
    pub async fn rpc(&self, message: &ClientMessage) -> Result<ServerMessage, BridgeError> {
        let mut shutdown = self.subscribe_shutdown();
        if *shutdown.borrow() {
            return Err(BridgeError::Eof);
        }
        let stream = tokio::select! {
            _ = shutdown.changed() => return Err(BridgeError::Eof),
            res = timeout(IO_TIMEOUT, UnixStream::connect(self.socket.as_path())) => {
                res.map_err(|_| BridgeError::Timeout)??
            }
        };
        let (mut reader, mut writer) = stream.into_split();

        send_cancellable(
            &mut writer,
            &ClientMessage::Hello {
                version: PROTOCOL_VERSION,
            },
            &mut shutdown,
        )
        .await?;
        let hello = tokio::select! {
            _ = shutdown.changed() => return Err(BridgeError::Eof),
            res = timeout(IO_TIMEOUT, read_frame_async::<ServerMessage, _>(&mut reader)) => {
                res.map_err(|_| BridgeError::Timeout)??
            }
        };
        match hello {
            ServerMessage::Hello { .. } => {}
            ServerMessage::Error(e) => return Err(BridgeError::Protocol(e)),
            _ => return Err(BridgeError::BadHandshake),
        }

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

    async fn supervise(self, socket: PathBuf, mut shutdown: watch::Receiver<bool>) {
        let mut backoff = RECONNECT_MIN;
        loop {
            if *shutdown.borrow() {
                return;
            }
            let started = Instant::now();
            match self.run_once(&socket, &mut shutdown).await {
                Ok(()) => return,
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
                    self.mark_disconnected(public_msg);
                    tokio::select! {
                        _ = sleep(backoff) => {}
                        _ = shutdown.changed() => return,
                    }
                    backoff = (backoff * 2).min(RECONNECT_MAX);
                }
            }
        }
    }

    fn mark_disconnected(&self, reason: String) {
        let mut state = self.write_state();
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
        shutdown: &mut watch::Receiver<bool>,
    ) -> Result<(), BridgeError> {
        let stream = tokio::select! {
            _ = shutdown.changed() => return Ok(()),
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
            _ = shutdown.changed() => return Ok(()),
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
                    return Ok(());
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
                    let need_refresh = self.handle_server_message(msg, &mut initial_synced);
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
    /// holding `write_state()` so concurrent `ack_alert` calls stay strictly ordered.
    /// Returns `true` when the workspace lists should be refreshed immediately.
    fn handle_server_message(&self, msg: ServerMessage, initial_synced: &mut bool) -> bool {
        match msg {
            ServerMessage::Projects { projects } => {
                let mut state = self.write_state();
                let diff = state.projects != projects;
                state.projects = projects;
                if *initial_synced && diff {
                    let _ = self.tx.send(SseEvent::Snapshot(state.snapshot()));
                }
                false
            }
            ServerMessage::Tabs { tabs } => {
                let mut state = self.write_state();
                let diff = state.tabs != tabs;
                state.tabs = tabs;
                if *initial_synced && diff {
                    let _ = self.tx.send(SseEvent::Snapshot(state.snapshot()));
                }
                false
            }
            ServerMessage::Panes { panes } => {
                let mut state = self.write_state();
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
                let diff = state.foreground_cmds != cmds;
                state.foreground_cmds = cmds;
                if *initial_synced && diff {
                    let _ = self.tx.send(SseEvent::Snapshot(state.snapshot()));
                }
                false
            }
            ServerMessage::AgentFeedSubscribed { states } => {
                let mut state = self.write_state();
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

async fn send_cancellable<T: Serialize, W: AsyncWrite + Unpin>(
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

async fn read_frame_async<T: DeserializeOwned, R: AsyncRead + Unpin>(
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
