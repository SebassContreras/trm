//! Connection to `trm-daemon` and the UI-side workspace model.
//!
//! One thread reads daemon frames and keeps the model current: the projects, tabs and layout
//! trees, and one local `alacritty_terminal` per pane. Another thread writes the requests the
//! view makes. The view only ever reads the shared model and posts requests through [`Handle`].

use std::{
    collections::{HashMap, HashSet},
    io::BufReader,
    process::{ChildStdin, ChildStdout},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    },
    thread,
    time::{Duration, Instant},
};

use alacritty_terminal::{
    event::{Event, EventListener},
    grid::Dimensions,
    term::{Config, Term},
    vte::ansi::Processor,
};
use trm_proto::{
    AgentKind, AgentStatus, ClientMessage, CronJobId, CronJobInfo, CronMode, CronRunId,
    CronRunInfo, CronRunStatus, FrameError, Layout, PROTOCOL_VERSION, PaneInfo, ProjectId,
    ProjectInfo, ProtocolError, ServerMessage, SessionId, SplitAxis, SplitRequest, TabId, TabInfo,
    read_frame, write_frame,
};

use crate::{
    changes::{DiffView, GitView},
    files::{Listing, Preview, parent_of},
    transport::{StdioTransport, TransportError},
};

const REQUEST_QUEUE: usize = 1024;

/// Bytes of a file read for the preview.
const PREVIEW_BYTES: u32 = 64 * 1024;

/// Runs of all jobs kept in the model.
const CRON_RUNS_SHOWN: u32 = 100;

/// Well under the daemon's per-message limit, so a large paste is never rejected.
const PASTE_CHUNK: usize = 16 * 1024;

/// A shell that keeps dying right away must not be restarted in a tight loop.
const MIN_RESPAWN_GAP: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Connecting,
    Connected,
    Failed(String),
}

/// Terminal replies are the daemon's job. If this parser answered cursor-position or
/// device-attribute queries too, the shell would receive every reply twice. All other
/// events (title, bell, clipboard) are not handled yet.
pub struct Silent;

impl EventListener for Silent {
    fn send_event(&self, _event: Event) {}
}

struct GridSize {
    cols: usize,
    rows: usize,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

pub struct PaneView {
    pub info: PaneInfo,
    pub term: Term<Silent>,
    pub cols: u16,
    pub rows: u16,
    /// The daemon has been asked to attach us, so resizes are accepted.
    ready: bool,
}

impl PaneView {
    fn new(info: PaneInfo, cols: u16, rows: u16) -> Self {
        let term = Term::new(
            Config::default(),
            &GridSize {
                cols: usize::from(cols),
                rows: usize::from(rows),
            },
            Silent,
        );
        Self {
            info,
            term,
            cols,
            rows,
            ready: false,
        }
    }

    fn resize_local(&mut self, cols: u16, rows: u16) {
        self.cols = cols;
        self.rows = rows;
        self.term.resize(GridSize {
            cols: usize::from(cols),
            rows: usize::from(rows),
        });
    }
}

pub struct Model {
    pub status: Status,
    /// The last non-fatal problem the daemon reported.
    pub notice: Option<String>,
    pub projects: Vec<ProjectInfo>,
    pub tabs: Vec<TabInfo>,
    pub panes: HashMap<SessionId, PaneView>,
    pub active_tab: Option<TabId>,
    pub focused: Option<SessionId>,
    /// The agent running in each pane, if any, as last announced by the daemon.
    pub agents: HashMap<SessionId, (AgentKind, AgentStatus)>,
    /// Things the user should be told about even if trm is in the background; drained by the
    /// view with `Handle::take_alerts`.
    pub alerts: Vec<Alert>,
    pub cron_jobs: Vec<CronJobInfo>,
    /// The latest runs of all jobs, newest first.
    pub cron_runs: Vec<CronRunInfo>,
    /// A divider is being dragged: the shown layout is ahead of the daemon's.
    pub previewing: bool,
    /// Directories of the projects as last listed, by (project, path relative to its root).
    pub fs_listings: HashMap<(ProjectId, String), Listing>,
    /// Directories the file manager shows open.
    pub fs_expanded: HashSet<(ProjectId, String)>,
    /// Projects whose root is already listed and watched.
    pub fs_opened: HashSet<ProjectId>,
    pub fs_preview: Option<Preview>,
    /// The IANA zone `daily` schedules are read in, once the daemon has said.
    pub timezone: Option<String>,
    /// The project whose source-control panel is open, if any; polled while it is.
    pub git_wanted: Option<ProjectId>,
    pub git: Option<(ProjectId, GitView)>,
    pub git_diff: Option<DiffView>,
}

/// A desktop notification to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    pub session: Option<SessionId>,
    pub title: String,
    pub body: String,
}

/// The most urgent state among `states`: approval, then work, then finished, then idle.
pub fn most_urgent(
    states: impl Iterator<Item = (AgentKind, AgentStatus)>,
) -> Option<(AgentKind, AgentStatus)> {
    let rank = |status: AgentStatus| match status {
        AgentStatus::WaitingApproval => 3,
        AgentStatus::Working => 2,
        AgentStatus::Done => 1,
        AgentStatus::Idle => 0,
    };
    states.max_by_key(|(_, status)| rank(*status))
}

impl Model {
    pub fn active_tab_info(&self) -> Option<&TabInfo> {
        let id = self.active_tab?;
        self.tabs.iter().find(|tab| tab.id == id)
    }

    pub fn active_layout(&self) -> Option<&Layout> {
        self.active_tab_info()?.layout.as_ref()
    }

    /// The most urgent agent state among the panes of `tab`.
    pub fn tab_agent(&self, tab: TabId) -> Option<(AgentKind, AgentStatus)> {
        let layout = self.tabs.iter().find(|t| t.id == tab)?.layout.as_ref()?;
        most_urgent(
            layout
                .panes()
                .into_iter()
                .filter_map(|pane| self.agents.get(&pane).copied()),
        )
    }

    /// The most urgent agent state among the panes of every tab of `project`.
    pub fn project_agent(&self, project: ProjectId) -> Option<(AgentKind, AgentStatus)> {
        most_urgent(
            self.tabs
                .iter()
                .filter(|tab| tab.project == project)
                .filter_map(|tab| self.tab_agent(tab.id)),
        )
    }

    /// The tabs of the active tab's project, in creation order.
    pub fn visible_tabs(&self) -> Vec<&TabInfo> {
        let Some(project) = self.active_tab_info().map(|tab| tab.project) else {
            return Vec::new();
        };
        self.tabs
            .iter()
            .filter(|tab| tab.project == project)
            .collect()
    }

    /// Keeps the active tab and the focused pane pointing at something that exists.
    fn repair_selection(&mut self) {
        if self.active_tab_info().is_none() {
            // Prefer a tab that has something to show over an emptied one.
            self.active_tab = self
                .tabs
                .iter()
                .find(|tab| tab.layout.is_some())
                .or_else(|| self.tabs.first())
                .map(|tab| tab.id);
        }
        let shown = self.active_layout().map(Layout::panes).unwrap_or_default();
        if !self.focused.is_some_and(|id| shown.contains(&id)) {
            self.focused = shown.first().copied();
        }
    }

    fn replace_tab(&mut self, tab: TabInfo) {
        match self.tabs.iter_mut().find(|t| t.id == tab.id) {
            Some(slot) => *slot = tab,
            None => self.tabs.push(tab),
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum ClientError {
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error("the daemon refused the request: {0}")]
    Daemon(#[from] trm_proto::ProtocolError),
    #[error("the connection closed unexpectedly")]
    Closed,
    #[error("unexpected message from the daemon: {0:?}")]
    Unexpected(ServerMessage),
}

struct Shared {
    model: Mutex<Model>,
    dirty: AtomicBool,
    requests: SyncSender<ClientMessage>,
    /// Size given to panes created before the view has measured them.
    default_size: (u16, u16),
}

#[derive(Clone)]
pub struct Handle {
    shared: Arc<Shared>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Handle {
    /// Connects through `wsl.exe` on a background thread and returns immediately.
    pub fn start(daemon_path: String, cols: u16, rows: u16) -> Self {
        let (requests, inbox) = sync_channel(REQUEST_QUEUE);
        let shared = Arc::new(Shared {
            model: Mutex::new(Model {
                status: Status::Connecting,
                notice: None,
                projects: Vec::new(),
                tabs: Vec::new(),
                panes: HashMap::new(),
                active_tab: None,
                focused: None,
                agents: HashMap::new(),
                alerts: Vec::new(),
                cron_jobs: Vec::new(),
                cron_runs: Vec::new(),
                previewing: false,
                fs_listings: HashMap::new(),
                fs_expanded: HashSet::new(),
                fs_opened: HashSet::new(),
                fs_preview: None,
                timezone: None,
                git_wanted: None,
                git: None,
                git_diff: None,
            }),
            dirty: AtomicBool::new(true),
            requests,
            default_size: (cols, rows),
        });
        let worker = Arc::clone(&shared);
        thread::spawn(move || worker.run(&daemon_path, inbox));
        Self { shared }
    }

    pub fn read<R>(&self, f: impl FnOnce(&Model) -> R) -> R {
        f(&lock(&self.shared.model))
    }

    /// True once per batch of changes; the view repaints only when it is.
    pub fn take_dirty(&self) -> bool {
        self.shared.dirty.swap(false, Ordering::AcqRel)
    }

    pub fn send_input(&self, session: SessionId, data: Vec<u8>) {
        self.shared.post(ClientMessage::PtyInput { session, data });
    }

    /// Sends pasted bytes in chunks the daemon accepts in one `PtyInput`.
    pub fn send_paste(&self, session: SessionId, bytes: &[u8]) {
        for chunk in bytes.chunks(PASTE_CHUNK) {
            self.send_input(session, chunk.to_vec());
        }
    }

    /// Resizes a pane locally and tells the daemon. No-op if the size is unchanged or the
    /// pane is not attached yet.
    pub fn resize(&self, session: SessionId, cols: u16, rows: u16) {
        {
            let mut model = lock(&self.shared.model);
            let Some(pane) = model.panes.get_mut(&session) else {
                return;
            };
            if !pane.ready || (pane.cols, pane.rows) == (cols, rows) {
                return;
            }
            pane.resize_local(cols, rows);
        }
        self.shared.touch();
        self.shared.post(ClientMessage::Resize {
            session,
            cols,
            rows,
        });
    }

    /// Shows the first tab of `project`.
    pub fn select_project(&self, project: ProjectId) {
        let first = lock(&self.shared.model)
            .tabs
            .iter()
            .find(|tab| tab.project == project)
            .map(|tab| tab.id);
        if let Some(tab) = first {
            self.select_tab(tab);
        }
    }

    /// Creates a project rooted at the WSL directory `root`, named after its last component.
    /// The daemon validates the path; the new project gets a first tab and shell.
    pub fn new_project(&self, name: String, root: String) {
        self.shared
            .post(ClientMessage::CreateProject { name, root });
    }

    pub fn focus(&self, session: SessionId) {
        let mut model = lock(&self.shared.model);
        let shown = model.active_layout().map(Layout::panes).unwrap_or_default();
        if shown.contains(&session) && model.focused != Some(session) {
            model.focused = Some(session);
            // Looking at a pane acknowledges that its agent has finished.
            if matches!(model.agents.get(&session), Some((_, AgentStatus::Done))) {
                model.agents.remove(&session);
            }
            drop(model);
            self.shared.touch();
        }
    }

    /// Asks the daemon for everything that may have changed behind this client's back: panes
    /// and tabs opened by scheduled jobs or by `trm`, job runs. Skipped while a divider is
    /// being dragged, so a stale layout never snaps back under the pointer.
    pub fn refresh(&self) {
        if lock(&self.shared.model).previewing {
            return;
        }
        self.shared.post(ClientMessage::ListProjects);
        self.shared.post(ClientMessage::ListTabs);
        self.shared.post(ClientMessage::ListPanes);
        self.shared.post(ClientMessage::ListCronJobs);
        self.shared.post(ClientMessage::ListCronRuns {
            job: None,
            limit: CRON_RUNS_SHOWN,
        });
        // The source-control panel stays current by polling while it is open.
        let (wanted, diff) = {
            let model = lock(&self.shared.model);
            (
                model.git_wanted,
                model
                    .git_diff
                    .as_ref()
                    .map(|d| (d.project, d.path.clone(), d.staged)),
            )
        };
        if let Some(project) = wanted {
            self.shared.post(ClientMessage::GitStatus { project });
        }
        if let Some((project, path, staged)) = diff {
            self.shared.post(ClientMessage::GitDiff {
                project,
                path,
                staged,
            });
        }
    }

    /// Says which project's source-control panel is open (`None` when none is). Called on
    /// every frame; it only does something when the answer changes.
    pub fn watch_git(&self, project: Option<ProjectId>) {
        let changed = {
            let mut model = lock(&self.shared.model);
            if model.git_wanted == project {
                false
            } else {
                model.git_wanted = project;
                if project.is_none() {
                    model.git = None;
                    model.git_diff = None;
                }
                true
            }
        };
        if let (true, Some(project)) = (changed, project) {
            self.shared.post(ClientMessage::GitStatus { project });
        }
    }

    pub fn git_diff(&self, project: ProjectId, path: String, staged: bool) {
        self.shared.post(ClientMessage::GitDiff {
            project,
            path,
            staged,
        });
    }

    pub fn git_close_diff(&self) {
        lock(&self.shared.model).git_diff = None;
        self.shared.touch();
    }

    pub fn set_timezone(&self, name: String) {
        self.shared.post(ClientMessage::SetTimezone { name });
    }

    pub fn cron_create(
        &self,
        project: ProjectId,
        name: String,
        schedule: String,
        command: String,
        mode: CronMode,
    ) {
        self.shared.post(ClientMessage::CreateCronJob {
            project,
            name,
            schedule,
            command,
            mode,
        });
    }

    /// Switches a job on or off.
    pub fn cron_toggle(&self, job: CronJobId) {
        let enabled = lock(&self.shared.model)
            .cron_jobs
            .iter()
            .find(|j| j.id == job)
            .map(|j| j.enabled);
        if let Some(enabled) = enabled {
            self.shared.post(ClientMessage::SetCronEnabled {
                job,
                enabled: !enabled,
            });
        }
    }

    pub fn cron_delete(&self, job: CronJobId) {
        self.shared.post(ClientMessage::DeleteCronJob { job });
    }

    /// Shows the tab that holds `pane`, if this client knows it.
    pub fn show_pane(&self, pane: SessionId) {
        let tab = lock(&self.shared.model)
            .panes
            .get(&pane)
            .map(|p| p.info.tab);
        if let Some(tab) = tab {
            self.select_tab(tab);
            self.focus(pane);
        }
    }

    /// Starts showing a project's files: its root is listed and watched, once.
    pub fn fs_open(&self, project: ProjectId) {
        if lock(&self.shared.model).fs_opened.insert(project) {
            self.shared.post(ClientMessage::FsList {
                project,
                path: String::new(),
            });
            self.shared.post(ClientMessage::FsWatch {
                project,
                path: String::new(),
            });
        }
    }

    /// Opens or closes a directory of the tree. Open directories are listed and watched.
    pub fn fs_toggle(&self, project: ProjectId, path: String) {
        let opened = {
            let mut model = lock(&self.shared.model);
            let key = (project, path.clone());
            let was_open = model.fs_expanded.remove(&key);
            if !was_open {
                model.fs_expanded.insert(key);
            }
            !was_open
        };
        if opened {
            self.shared.post(ClientMessage::FsList {
                project,
                path: path.clone(),
            });
            self.shared.post(ClientMessage::FsWatch { project, path });
        } else {
            self.shared.post(ClientMessage::FsUnwatch { project, path });
        }
        self.shared.touch();
    }

    pub fn fs_preview(&self, project: ProjectId, path: String) {
        self.shared.post(ClientMessage::FsRead {
            project,
            path,
            max_bytes: PREVIEW_BYTES,
        });
    }

    pub fn fs_close_preview(&self) {
        lock(&self.shared.model).fs_preview = None;
        self.shared.touch();
    }

    /// Notifications raised since the last call.
    pub fn take_alerts(&self) -> Vec<Alert> {
        std::mem::take(&mut lock(&self.shared.model).alerts)
    }

    /// Shows `text` in the status bar.
    pub fn notice(&self, text: String) {
        lock(&self.shared.model).notice = Some(text);
        self.shared.touch();
    }

    pub fn select_tab(&self, tab: TabId) {
        let mut model = lock(&self.shared.model);
        if model.tabs.iter().any(|t| t.id == tab) && model.active_tab != Some(tab) {
            model.active_tab = Some(tab);
            model.focused = None;
            model.repair_selection();
            let empty = model.active_layout().is_none();
            drop(model);
            // A tab whose panes were all closed gets a fresh shell instead of staying blank.
            if empty {
                let (cols, rows) = self.shared.default_size;
                self.shared.post(ClientMessage::CreatePane {
                    tab,
                    name: None,
                    cols,
                    rows,
                    split: None,
                });
            }
            self.shared.touch();
        }
    }

    /// Splits the focused pane; the daemon answers with the new pane and layout.
    pub fn split_focused(&self, axis: SplitAxis) {
        let request = {
            let model = lock(&self.shared.model);
            let (Some(tab), Some(target)) = (model.active_tab, model.focused) else {
                return;
            };
            let (cols, rows) = model
                .panes
                .get(&target)
                .map_or(self.shared.default_size, |p| (p.cols, p.rows));
            ClientMessage::CreatePane {
                tab,
                name: None,
                cols,
                rows,
                split: Some(SplitRequest { target, axis }),
            }
        };
        self.shared.post(request);
    }

    pub fn close_focused(&self) {
        let focused = lock(&self.shared.model).focused;
        if let Some(session) = focused {
            self.shared.post(ClientMessage::ClosePane { session });
        }
    }

    /// A new tab in the active project; it gets its first pane as soon as it exists.
    pub fn new_tab(&self) {
        let request = {
            let model = lock(&self.shared.model);
            let Some(project) = model.active_tab_info().map(|t| t.project) else {
                return;
            };
            let number = model.tabs.iter().filter(|t| t.project == project).count() + 1;
            ClientMessage::CreateTab {
                project,
                title: format!("tab {number}"),
            }
        };
        self.shared.post(request);
    }

    /// Shows a layout while a divider is being dragged, without telling the daemon yet.
    pub fn preview_layout(&self, tab: TabId, layout: Layout) {
        let mut model = lock(&self.shared.model);
        if let Some(slot) = model.tabs.iter_mut().find(|t| t.id == tab) {
            slot.layout = Some(layout);
        }
        model.previewing = true;
        drop(model);
        self.shared.touch();
    }

    /// Persists the layout currently shown for `tab`.
    pub fn commit_layout(&self, tab: TabId) {
        let layout = {
            let mut model = lock(&self.shared.model);
            model.previewing = false;
            model
                .tabs
                .iter()
                .find(|t| t.id == tab)
                .and_then(|t| t.layout.clone())
        };
        if let Some(layout) = layout {
            self.shared.post(ClientMessage::SetLayout { tab, layout });
        }
    }
}

impl Shared {
    fn touch(&self) {
        self.dirty.store(true, Ordering::Release);
    }

    fn post(&self, message: ClientMessage) {
        match self.requests.try_send(message) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.fail("request queue is full: the daemon is not reading".to_owned());
            }
            // The worker already ended and recorded why in the status.
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    fn fail(&self, message: String) {
        lock(&self.model).status = Status::Failed(message);
        self.touch();
    }

    fn run(self: &Arc<Self>, daemon_path: &str, inbox: Receiver<ClientMessage>) {
        let transport = match StdioTransport::spawn_wsl(daemon_path) {
            Ok(transport) => transport,
            Err(e) => return self.fail(e.to_string()),
        };
        let StdioTransport {
            stdin,
            mut stdout,
            mut guard,
        } = transport;
        if let Err(e) = self.drive(stdin, &mut stdout, inbox) {
            let stderr = guard.stop_and_collect_stderr();
            let message = if stderr.is_empty() {
                e.to_string()
            } else {
                format!("{e} (wsl: {stderr})")
            };
            self.fail(message);
        }
    }

    fn drive(
        self: &Arc<Self>,
        mut stdin: ChildStdin,
        stdout: &mut ChildStdout,
        inbox: Receiver<ClientMessage>,
    ) -> Result<(), ClientError> {
        let mut reader = BufReader::new(stdout);

        write_frame(
            &mut stdin,
            &ClientMessage::Hello {
                version: PROTOCOL_VERSION,
            },
        )?;
        match read_message(&mut reader)? {
            ServerMessage::Hello { .. } => {}
            ServerMessage::Error(e) => return Err(e.into()),
            other => return Err(ClientError::Unexpected(other)),
        }
        thread::spawn(move || write_requests(stdin, &inbox));

        lock(&self.model).status = Status::Connected;
        self.touch();
        // The answers rebuild the workspace; panes found there are attached one by one.
        self.post(ClientMessage::ListProjects);
        self.post(ClientMessage::ListTabs);
        self.post(ClientMessage::ListPanes);
        self.post(ClientMessage::ListCronJobs);
        self.post(ClientMessage::ListCronRuns {
            job: None,
            limit: CRON_RUNS_SHOWN,
        });
        self.post(ClientMessage::GetTimezone);

        let mut sync = Sync::default();
        loop {
            let message = read_message(&mut reader)?;
            self.handle(&mut sync, message);
            self.touch();
        }
    }

    fn handle(&self, sync: &mut Sync, message: ServerMessage) {
        let (cols, rows) = self.default_size;
        match message {
            ServerMessage::Projects { projects } => lock(&self.model).projects = projects,
            ServerMessage::ProjectCreated { project } => {
                let id = project.id;
                lock(&self.model).projects.push(project);
                // A project is useless without a tab; its first pane follows `TabCreated`.
                self.post(ClientMessage::CreateTab {
                    project: id,
                    title: "main".to_owned(),
                });
            }
            ServerMessage::Tabs { tabs } => {
                let mut model = lock(&self.model);
                model.tabs = tabs;
                model.repair_selection();
            }
            ServerMessage::Panes { panes } => self.adopt_panes(sync, panes),
            ServerMessage::SessionCreated { session } => {
                // The bootstrap pane: output may follow before the lists come back.
                let info = PaneInfo {
                    id: session,
                    tab: TabId(0),
                    name: String::new(),
                    running: true,
                };
                self.add_pane(sync, info, cols, rows);
                self.post(ClientMessage::ListProjects);
                self.post(ClientMessage::ListTabs);
                self.post(ClientMessage::ListPanes);
            }
            ServerMessage::PaneCreated { pane, tab } => {
                let id = pane.id;
                self.add_pane(sync, pane, cols, rows);
                let mut model = lock(&self.model);
                let tab_id = tab.id;
                model.replace_tab(tab);
                model.active_tab = Some(tab_id);
                model.focused = Some(id);
            }
            ServerMessage::PaneClosed { session, tab } => {
                self.drop_pane(sync, session);
                let mut model = lock(&self.model);
                model.replace_tab(tab);
                model.repair_selection();
            }
            ServerMessage::TabCreated { tab } => {
                let id = tab.id;
                {
                    let mut model = lock(&self.model);
                    model.replace_tab(tab);
                    model.active_tab = Some(id);
                    model.focused = None;
                }
                self.post(ClientMessage::CreatePane {
                    tab: id,
                    name: None,
                    cols,
                    rows,
                    split: None,
                });
            }
            ServerMessage::TabUpdated { tab } => {
                let mut model = lock(&self.model);
                model.replace_tab(tab);
                model.repair_selection();
            }
            ServerMessage::PtyOutput { session, data, .. } => {
                if let (Some(pane), Some(processor)) = (
                    lock(&self.model).panes.get_mut(&session),
                    sync.processors.get_mut(&session),
                ) {
                    processor.advance(&mut pane.term, &data);
                }
            }
            // A full state transfer: the data starts with a terminal reset.
            ServerMessage::Snapshot {
                session,
                cols,
                rows,
                data,
                ..
            } => {
                if let (Some(pane), Some(processor)) = (
                    lock(&self.model).panes.get_mut(&session),
                    sync.processors.get_mut(&session),
                ) {
                    pane.resize_local(cols, rows);
                    processor.advance(&mut pane.term, &data);
                }
            }
            ServerMessage::SessionExited { session, .. } => {
                // The daemon already removed the pane from its tab: learn the new layouts.
                self.drop_pane(sync, session);
                self.post(ClientMessage::ListTabs);
                self.respawn_if_empty(sync);
            }
            ServerMessage::AgentStatus {
                session,
                agent,
                status,
            } => {
                let mut model = lock(&self.model);
                let before = model.agents.insert(session, (agent, status));
                let newly_waiting = status == AgentStatus::WaitingApproval
                    && before.map(|(_, s)| s) != Some(AgentStatus::WaitingApproval);
                if newly_waiting {
                    let name = model
                        .panes
                        .get(&session)
                        .map_or_else(String::new, |pane| pane.info.name.clone());
                    model.alerts.push(Alert {
                        session: Some(session),
                        title: format!("{} needs approval", agent.name()),
                        body: format!("Pane {name} is waiting for your decision."),
                    });
                }
            }
            ServerMessage::FsListing {
                project,
                path,
                entries,
                truncated,
            } => {
                lock(&self.model)
                    .fs_listings
                    .insert((project, path), Listing { entries, truncated });
            }
            ServerMessage::FsFile {
                project,
                path,
                size,
                truncated,
                binary,
                text,
            } => {
                lock(&self.model).fs_preview = Some(Preview {
                    project,
                    path,
                    size,
                    truncated,
                    binary,
                    text,
                });
            }
            ServerMessage::FsChanged { project, path } => {
                // Something in this directory changed: list it again, and re-read the
                // previewed file if it lives there.
                let reread = lock(&self.model)
                    .fs_preview
                    .as_ref()
                    .filter(|p| p.project == project && parent_of(&p.path) == path)
                    .map(|p| p.path.clone());
                self.post(ClientMessage::FsList { project, path });
                if let Some(path) = reread {
                    self.post(ClientMessage::FsRead {
                        project,
                        path,
                        max_bytes: PREVIEW_BYTES,
                    });
                }
            }
            ServerMessage::FsWatching { .. } | ServerMessage::FsUnwatched { .. } => {}
            ServerMessage::CronJobs { jobs } => lock(&self.model).cron_jobs = jobs,
            ServerMessage::CronJobCreated { job } => lock(&self.model).cron_jobs.push(job),
            ServerMessage::CronJobUpdated { job } => {
                let mut model = lock(&self.model);
                match model.cron_jobs.iter_mut().find(|j| j.id == job.id) {
                    Some(slot) => *slot = job,
                    None => model.cron_jobs.push(job),
                }
            }
            ServerMessage::CronJobDeleted { job } => {
                let mut model = lock(&self.model);
                model.cron_jobs.retain(|j| j.id != job);
                model.cron_runs.retain(|r| r.job != job);
            }
            ServerMessage::CronRuns { runs } => {
                let mut model = lock(&self.model);
                alert_new_runs(&mut model, sync, &runs);
                model.cron_runs = runs;
            }
            ServerMessage::Timezone { name } => {
                lock(&self.model).timezone = Some(name);
                // Daily jobs may have moved.
                self.post(ClientMessage::ListCronJobs);
            }
            ServerMessage::GitStatus {
                project,
                branch,
                changes,
                truncated,
            } => {
                lock(&self.model).git = Some((
                    project,
                    GitView::Repo {
                        branch,
                        changes,
                        truncated,
                    },
                ));
            }
            ServerMessage::GitDiff {
                project,
                path,
                staged,
                text,
                truncated,
            } => {
                let mut model = lock(&self.model);
                // A late answer for a diff the user has since closed or replaced is dropped.
                let wanted = model
                    .git_diff
                    .as_ref()
                    .is_none_or(|d| d.project == project && d.path == path && d.staged == staged);
                if wanted {
                    model.git_diff = Some(DiffView {
                        project,
                        path,
                        staged,
                        text,
                        truncated,
                    });
                }
            }
            // Not a failure: the panel says so instead of raising a notice every poll.
            ServerMessage::Error(ProtocolError::NotAGitRepository { .. }) => {
                let mut model = lock(&self.model);
                if let Some(project) = model.git_wanted {
                    model.git = Some((project, GitView::NotARepository));
                }
            }
            ServerMessage::Error(e) => lock(&self.model).notice = Some(e.to_string()),
            ServerMessage::Hello { .. }
            | ServerMessage::Pong { .. }
            | ServerMessage::Sessions { .. }
            | ServerMessage::Attached { .. }
            // Only the `trm` CLI asks for screen text.
            | ServerMessage::ScreenText { .. } => {}
        }
    }

    /// Creates the local terminal of a pane the daemon has attached us to.
    fn add_pane(&self, sync: &mut Sync, info: PaneInfo, cols: u16, rows: u16) {
        let id = info.id;
        let mut model = lock(&self.model);
        match model.panes.get_mut(&id) {
            Some(pane) => pane.info = info,
            None => {
                let mut pane = PaneView::new(info, cols, rows);
                pane.ready = true;
                model.panes.insert(id, pane);
            }
        }
        sync.processors.entry(id).or_default();
        sync.attached.insert(id);
    }

    fn drop_pane(&self, sync: &mut Sync, session: SessionId) {
        {
            let mut model = lock(&self.model);
            model.panes.remove(&session);
            model.agents.remove(&session);
        }
        sync.processors.remove(&session);
        sync.attached.remove(&session);
    }

    /// Mirrors the daemon's pane list; panes this connection is not attached to yet are
    /// attached now.
    fn adopt_panes(&self, sync: &mut Sync, panes: Vec<PaneInfo>) {
        let (cols, rows) = self.default_size;
        let known: HashSet<SessionId> = panes.iter().map(|p| p.id).collect();
        {
            let mut model = lock(&self.model);
            model.panes.retain(|id, _| known.contains(id));
            for info in &panes {
                if let Some(pane) = model.panes.get_mut(&info.id) {
                    pane.info = info.clone();
                }
            }
        }
        sync.processors.retain(|id, _| known.contains(id));
        sync.attached.retain(|id| known.contains(id));

        for info in panes {
            if sync.attached.contains(&info.id) {
                continue;
            }
            let id = info.id;
            self.add_pane(sync, info, cols, rows);
            // No resize here: the snapshot brings the pane's real size, and a needless
            // resize would make the shell redraw its prompt.
            self.post(ClientMessage::Attach { session: id });
        }

        if known.is_empty() && !sync.bootstrapped {
            sync.bootstrapped = true;
            self.post(ClientMessage::CreateSession { cols, rows });
        } else if !known.is_empty() {
            sync.bootstrapped = true;
        }
        lock(&self.model).repair_selection();
    }

    /// A tab is never left without a shell: if its last pane ended, start a new one.
    fn respawn_if_empty(&self, sync: &mut Sync) {
        let (cols, rows) = self.default_size;
        let tab = {
            let model = lock(&self.model);
            model.panes.is_empty().then_some(model.active_tab).flatten()
        };
        let Some(tab) = tab else { return };
        if sync
            .last_respawn
            .is_some_and(|at| at.elapsed() < MIN_RESPAWN_GAP)
        {
            lock(&self.model).notice =
                Some("the shell exits as soon as it starts; not restarting it".to_owned());
            return;
        }
        sync.last_respawn = Some(Instant::now());
        self.post(ClientMessage::CreatePane {
            tab,
            name: None,
            cols,
            rows,
            split: None,
        });
    }
}

/// What the reader thread tracks besides the shared model.
#[derive(Default)]
struct Sync {
    /// Runs already known to be finished, so each is announced once. `None` until the first
    /// list arrives: runs that finished before this client started are not news.
    announced_runs: Option<HashSet<CronRunId>>,
    processors: HashMap<SessionId, Processor>,
    attached: HashSet<SessionId>,
    bootstrapped: bool,
    last_respawn: Option<Instant>,
}

/// Raises a notification for every job run that finished since the last list.
fn alert_new_runs(model: &mut Model, sync: &mut Sync, runs: &[CronRunInfo]) {
    let finished =
        |run: &&CronRunInfo| matches!(run.status, CronRunStatus::Succeeded | CronRunStatus::Failed);
    let Some(announced) = sync.announced_runs.as_mut() else {
        sync.announced_runs = Some(runs.iter().filter(finished).map(|r| r.id).collect());
        return;
    };
    for run in runs.iter().filter(finished) {
        if !announced.insert(run.id) {
            continue;
        }
        let name = model
            .cron_jobs
            .iter()
            .find(|j| j.id == run.job)
            .map_or_else(|| "a scheduled job".to_owned(), |j| j.name.clone());
        let (verb, session) = match (run.status, run.pane) {
            (CronRunStatus::Failed, pane) => ("failed", pane),
            (_, Some(pane)) => ("opened a pane", Some(pane)),
            (_, None) => ("finished", None),
        };
        let last = run
            .summary
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim();
        model.alerts.push(Alert {
            session,
            title: format!("{name} {verb}"),
            body: last.chars().take(120).collect(),
        });
    }
}

fn read_message(reader: &mut impl std::io::Read) -> Result<ServerMessage, ClientError> {
    read_frame::<ServerMessage, _>(reader)?.ok_or(ClientError::Closed)
}

/// Sole writer of request frames. Ends when the UI drops its handle or the pipe breaks; the
/// reader thread notices a broken pipe on its own and reports it.
fn write_requests(mut stdin: impl std::io::Write, inbox: &Receiver<ClientMessage>) {
    for message in inbox {
        if write_frame(&mut stdin, &message).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod agent_tests {
    use super::*;

    const CLAUDE: AgentKind = AgentKind::Claude;

    #[test]
    fn the_most_urgent_state_wins() {
        let states = [
            (CLAUDE, AgentStatus::Idle),
            (AgentKind::Agy, AgentStatus::WaitingApproval),
            (CLAUDE, AgentStatus::Working),
        ];
        assert_eq!(
            most_urgent(states.into_iter()),
            Some((AgentKind::Agy, AgentStatus::WaitingApproval))
        );
        assert_eq!(most_urgent(std::iter::empty()), None);
        let calm = [(CLAUDE, AgentStatus::Idle), (CLAUDE, AgentStatus::Done)];
        assert_eq!(
            most_urgent(calm.into_iter()),
            Some((CLAUDE, AgentStatus::Done))
        );
    }
}
