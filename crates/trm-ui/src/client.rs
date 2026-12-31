//! Connection to `trm-daemon` and the UI-side workspace model.
//!
//! One thread reads daemon frames and keeps the model current: the projects, tabs and layout
//! trees, and one local `alacritty_terminal` per pane. Another thread writes the requests the
//! view makes. The view only ever reads the shared model and posts requests through [`Handle`].

use std::{
    collections::{HashMap, HashSet, VecDeque},
    future::poll_fn,
    io::BufReader,
    process::{ChildStdin, ChildStdout},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU32, Ordering},
        mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError, channel, sync_channel},
    },
    task::{Poll, Waker},
    thread,
    time::Duration,
};

use alacritty_terminal::{
    event::{Event, EventListener},
    grid::{Dimensions, Scroll},
    index::{Column, Point, Side},
    selection::{Selection, SelectionType},
    term::{ClipboardType, Config, Term, TermMode, viewport_to_point},
    vte::ansi::Processor,
};
use trm_proto::{
    AgentKind, AgentModelInfo, AgentStatus, AgentStatusLine, AgentUsage, ClientMessage, CommandRunId,
    CronArtifactInfo,
    CronJobId, CronJobInfo, CronMode, CronRunId, CronRunInfo, FrameError, Layout,
    PROTOCOL_VERSION, PaneGitInfo, PaneInfo,
    Placement, ProcessInfo, ProjectId, ProjectInfo, ProtocolError, ServerMessage, SessionId,
    SplitAxis, SplitRequest, TabId, TabInfo, WorkbenchScope, WorkspaceTemplate, WorktreeInfo,
    read_frame, write_frame,
};

use crate::{
    changes::{DiffView, GitView},
    closing::{self, CloseTarget, Closing},
    command_runs::CommandRuns,
    askpass::{self, Answers},
    daemons::DaemonTransport,
    files::{Listing, Preview, parent_of},
    geometry::GridSpot,
    processes_panel::Target,
    transport::{ChildKiller, SshAuth, SshFailureKind, SshServer, StdioTransport, TransportError},
    wsl_path,
};

const REQUEST_QUEUE: usize = 1024;

/// How long a daemon may take to greet: a stopped WSL behind SSH needs a while to start.
const HANDSHAKE_LIMIT: Duration = Duration::from_secs(60);

/// Bytes of a file read for the preview.
const PREVIEW_BYTES: u32 = 64 * 1024;

/// Runs of all jobs kept in the model.
const CRON_RUNS_SHOWN: u32 = 100;

/// Well under the daemon's per-message limit, so a large paste is never rejected.
const PASTE_CHUNK: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Connecting,
    Connected,
    Failed(String),
}

/// Terminal replies are the daemon's job. If this parser answered cursor-position or
/// device-attribute queries too, the shell would receive every reply twice. Only text the
/// program copies (OSC 52) is kept; reading the clipboard is never answered, and other events
/// (title, bell) are not handled yet.
#[derive(Clone, Default)]
pub struct PaneEvents {
    copied: Arc<Mutex<Option<String>>>,
}

impl EventListener for PaneEvents {
    fn send_event(&self, event: Event) {
        if let Event::ClipboardStore(ClipboardType::Clipboard, text) = event {
            *lock(&self.copied) = Some(text);
        }
    }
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

impl GridSpot {
    fn point(self, display_offset: usize) -> Point {
        viewport_to_point(display_offset, Point::new(self.row, Column(self.col)))
    }

    fn side(self) -> Side {
        if self.right_half {
            Side::Right
        } else {
            Side::Left
        }
    }
}

/// Modifier keys relevant to terminal mouse and alternate-scroll encoding.
#[derive(Debug, Clone, Copy, Default)]
pub struct MouseModifiers {
    pub shift: bool,
    pub alt: bool,
    pub control: bool,
}

impl MouseModifiers {
    fn bits(self) -> u8 {
        (if self.shift { 4 } else { 0 })
            | (if self.alt { 8 } else { 0 })
            | (if self.control { 16 } else { 0 })
    }
}

/// A step of a left-button drag, as reported to a program that tracks the mouse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseStep {
    Press,
    Drag,
    Release,
}

fn encode_mouse(
    out: &mut Vec<u8>,
    mode: TermMode,
    button: u8,
    released: bool,
    col: usize,
    row: usize,
) {
    if mode.contains(TermMode::SGR_MOUSE) {
        use std::io::Write as _;
        let end = if released { 'm' } else { 'M' };
        let _ = write!(out, "\x1b[<{button};{col};{row}{end}");
        return;
    }
    // Older encodings do not say which button was released.
    let button = if released { button | 3 } else { button };
    if mode.contains(TermMode::UTF8_MOUSE) {
        out.extend_from_slice(b"\x1b[M");
        let mut buf = [0u8; 4];
        for val in [32 + usize::from(button), 32 + col, 32 + row] {
            if let Some(ch) = u32::try_from(val).ok().and_then(char::from_u32) {
                out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            }
        }
    } else if col <= 223 && row <= 223 {
        out.extend_from_slice(&[
            0x1b,
            b'[',
            b'M',
            32 + button,
            32 + col as u8,
            32 + row as u8,
        ]);
    }
}

pub struct PaneView {
    pub info: PaneInfo,
    pub term: Term<PaneEvents>,
    events: PaneEvents,
    pub cols: u16,
    pub rows: u16,
    /// The daemon has been asked to attach us, so resizes are accepted.
    ready: bool,
    /// Text to paste as soon as the shell of this new pane shows its prompt.
    waiting_paste: Option<String>,
}

impl PaneView {
    #[cfg(test)]
    pub(crate) fn for_test(info: PaneInfo, cols: u16, rows: u16) -> Self {
        Self::new(info, cols, rows)
    }

    fn new(info: PaneInfo, cols: u16, rows: u16) -> Self {
        let events = PaneEvents::default();
        let term = Term::new(
            Config {
                kitty_keyboard: true,
                ..Config::default()
            },
            &GridSize {
                cols: usize::from(cols),
                rows: usize::from(rows),
            },
            events.clone(),
        );
        Self {
            info,
            term,
            events,
            cols,
            rows,
            ready: false,
            waiting_paste: None,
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

/// Result of `BrowseDirs` for the folder picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirListing {
    pub path: String,
    pub parent: Option<String>,
    pub entries: Vec<String>,
}

/// `BrowseDirs` requests in flight. The daemon answers them in order, so only the answer to the
/// newest one is kept.
#[derive(Default)]
struct DirBrowse {
    pending: VecDeque<Option<String>>,
    result: Option<Result<DirListing, String>>,
}

impl DirBrowse {
    fn begin(&mut self, path: Option<String>) {
        self.result = None;
        self.pending.push_back(path);
    }

    /// Records the answer to the oldest request; returns whether it is the one being waited for.
    fn finish(&mut self, result: Result<DirListing, String>) -> bool {
        self.pending.pop_front();
        if !self.pending.is_empty() {
            return false;
        }
        self.result = Some(result);
        true
    }

    /// Whether `error` answers the oldest request. The daemon echoes the requested path, or the
    /// absolute home directory when none was given.
    fn is_answer(&self, error: &ProtocolError) -> bool {
        let (ProtocolError::FsNotFound { path } | ProtocolError::FsFailed { path, .. }) = error
        else {
            return false;
        };
        match self.pending.front() {
            Some(Some(requested)) => requested == path,
            Some(None) => path.starts_with('/'),
            None => false,
        }
    }

    /// Ends every request because the connection is gone.
    fn abort(&mut self, reason: &str) {
        if !self.pending.is_empty() {
            self.pending.clear();
            self.result = Some(Err(reason.to_owned()));
        }
    }
}

pub struct Model {
    pub status: Status,
    /// Fingerprint of the SSH host key that the user has to accept before connecting.
    pub unknown_host_key: Option<String>,
    /// The last non-fatal problem the daemon reported.
    pub notice: Option<String>,
    pub projects: Vec<ProjectInfo>,
    pub tabs: Vec<TabInfo>,
    pub panes: HashMap<SessionId, PaneView>,
    pub active_tab: Option<TabId>,
    /// The project shown while it has no tab to be active.
    empty_project: Option<ProjectId>,
    /// The tab being closed, while the daemon or the user is asked about it.
    pub closing: Option<Closing>,
    pub focused: Option<SessionId>,
    /// The agent running in each pane, if any, as last announced by the daemon (with unseen
    /// finished turns promoted to `Done` until the user acknowledges them).
    pub agents: HashMap<SessionId, (AgentKind, AgentStatus)>,
    /// Panes whose agent finished a turn and is shown as `Done` until the user interacts with
    /// or switches to that pane while the window is active.
    unseen_turns: HashSet<SessionId>,
    /// Latest structured status-line telemetry reported by `trm statusline` per pane.
    pub status_lines: HashMap<SessionId, AgentStatusLine>,
    /// Plan limits of the agents on the daemon host, in a fixed order.
    pub usage: Vec<AgentUsage>,
    /// Live daemon-computed git/worktree summary per pane (independent of agents).
    pub pane_git: HashMap<SessionId, PaneGitInfo>,
    /// Known git worktrees per project.
    pub worktrees: HashMap<ProjectId, Vec<WorktreeInfo>>,
    /// Selected target worktree path for launching new panes in each project (`None` = principal).
    pub launch_worktree: HashMap<ProjectId, String>,
    pub cron_jobs: Vec<CronJobInfo>,
    /// The latest runs of all jobs, newest first.
    pub cron_runs: Vec<CronRunInfo>,
    /// Cached artifacts listed for expanded background cron runs.
    pub cron_artifacts: HashMap<CronRunId, Vec<CronArtifactInfo>>,
    /// Cached full log slice `(content, total_size)` for expanded background cron runs.
    pub cron_logs: HashMap<CronRunId, (String, u64)>,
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
    /// Models discovered on the daemon host for each agent CLI.
    pub agent_models: HashMap<AgentKind, Vec<AgentModelInfo>>,
    /// Agent kinds with an in-flight `ListAgentModels` request.
    pub agent_models_loading: HashSet<AgentKind>,
    /// The project (and focused pane, if any) whose source-control panel is open; polled while it is.
    pub git_wanted: Option<(ProjectId, Option<SessionId>)>,
    pub git: Option<(ProjectId, Option<SessionId>, GitView)>,
    pub git_diff: Option<DiffView>,
    pub git_fetching: bool,
    /// Whether the process control panel is open; `/proc` is scanned only while it is.
    pub processes_wanted: bool,
    pub processes: Vec<ProcessInfo>,
    /// Saved global workbench layout JSON (`None` = not fetched yet, `Some(None)` = none saved).
    pub workbench_global: Option<Option<String>>,
    /// Saved global workspace template, if any.
    pub global_template: Option<WorkspaceTemplate>,
    /// Whether adding a new project folder automatically applies `global_template`.
    pub apply_global_template_on_add: bool,
    /// Pending project root waiting for `ProjectCreated` to auto-apply the global template.
    pending_template_for_root: Option<String>,
    /// Command and optional worktree cwd waiting for `TabCreated` when launching with no open tabs.
    pending_launch: Option<(ProjectId, Option<Vec<String>>, Option<String>)>,
    /// Texts for the shells that have been asked for and are not there yet, oldest first.
    pending_pastes: VecDeque<String>,
    /// The commands of the Commands panel, which run without a pane.
    pub command_runs: CommandRuns,
}

/// Every agent state, the one that needs the user most first.
const BY_URGENCY: [AgentStatus; 7] = [
    AgentStatus::WaitingApproval,
    AgentStatus::RateLimited,
    AgentStatus::Working,
    AgentStatus::WaitingSubagents,
    AgentStatus::WaitingShells,
    AgentStatus::Done,
    AgentStatus::Idle,
];

/// The most urgent state among `states`.
#[cfg(test)]
pub fn most_urgent(
    states: impl Iterator<Item = (AgentKind, AgentStatus)>,
) -> Option<(AgentKind, AgentStatus)> {
    states.min_by_key(|(_, status)| BY_URGENCY.iter().position(|s| s == status))
}

impl Model {
    #[cfg(test)]
    pub(crate) fn new_for_test() -> Self {
        Self::new()
    }

    fn new() -> Self {
        Self {
            status: Status::Connecting,
            unknown_host_key: None,
            notice: None,
            projects: Vec::new(),
            tabs: Vec::new(),
            panes: HashMap::new(),
            active_tab: None,
            empty_project: None,
            closing: None,
            focused: None,
            agents: HashMap::new(),
            unseen_turns: HashSet::new(),
            status_lines: HashMap::new(),
            usage: Vec::new(),
            pane_git: HashMap::new(),
            worktrees: HashMap::new(),
            launch_worktree: HashMap::new(),
            cron_jobs: Vec::new(),
            cron_runs: Vec::new(),
            cron_artifacts: HashMap::new(),
            cron_logs: HashMap::new(),
            previewing: false,
            fs_listings: HashMap::new(),
            fs_expanded: HashSet::new(),
            fs_opened: HashSet::new(),
            fs_preview: None,
            timezone: None,
            agent_models: HashMap::new(),
            agent_models_loading: HashSet::new(),
            git_wanted: None,
            git: None,
            git_diff: None,
            git_fetching: false,
            processes_wanted: false,
            processes: Vec::new(),
            workbench_global: None,
            global_template: None,
            apply_global_template_on_add: false,
            pending_template_for_root: None,
            pending_launch: None,
            pending_pastes: VecDeque::new(),
            command_runs: CommandRuns::default(),
        }
    }

    /// Removes all client state associated with a closed or deleted project so polling/refresh
    /// never queries a stale `ProjectId`.
    fn purge_project(&mut self, project: ProjectId, remove_crons: bool) {
        self.projects.retain(|p| p.id != project);
        let removed_tabs: HashSet<TabId> = self
            .tabs
            .iter()
            .filter(|t| t.project == project)
            .map(|t| t.id)
            .collect();
        self.tabs.retain(|t| t.project != project);
        self.panes.retain(|_, p| !removed_tabs.contains(&p.info.tab));
        let live_panes: HashSet<SessionId> = self.panes.keys().copied().collect();
        self.pane_git.retain(|id, _| live_panes.contains(id));
        self.worktrees.remove(&project);
        self.launch_worktree.remove(&project);
        if remove_crons {
            self.cron_jobs.retain(|j| j.project != Some(project));
        }
        self.fs_opened.remove(&project);
        self.fs_listings.retain(|(p, _), _| *p != project);
        if self.fs_preview.as_ref().is_some_and(|p| p.project == project) {
            self.fs_preview = None;
        }
        if self.git_wanted.is_some_and(|(p, _)| p == project) {
            self.git_wanted = None;
        }
        if self.git.as_ref().is_some_and(|(p, _, _)| *p == project) {
            self.git = None;
        }
        if self.git_diff.as_ref().is_some_and(|d| d.project == project) {
            self.git_diff = None;
        }
        if self
            .pending_launch
            .as_ref()
            .is_some_and(|(p, _, _)| *p == project)
        {
            self.pending_launch = None;
        }
        if self.empty_project == Some(project) {
            self.empty_project = self.projects.first().map(|p| p.id);
        }
        if self.active_tab.is_some_and(|t| removed_tabs.contains(&t)) {
            self.active_tab = self.tabs.first().map(|t| t.id);
        }
        self.repair_selection();
    }

    pub fn active_tab_info(&self) -> Option<&TabInfo> {
        let id = self.active_tab?;
        self.tabs.iter().find(|tab| tab.id == id)
    }

    pub fn active_layout(&self) -> Option<&Layout> {
        self.active_tab_info()?.layout.as_ref()
    }

    /// Every open agent in `project` (across all its tabs, worktrees and branches) and what it is
    /// doing, the most urgent first.
    pub fn project_agents(&self, project: ProjectId) -> Vec<(AgentKind, AgentStatus)> {
        let mut agents: Vec<(AgentKind, AgentStatus)> = self
            .tabs
            .iter()
            .filter(|tab| tab.project == project)
            .filter_map(|tab| tab.layout.as_ref())
            .flat_map(Layout::panes)
            .filter_map(|pane| self.agents.get(&pane).copied())
            .collect();
        agents.sort_by_key(|(_, status)| BY_URGENCY.iter().position(|s| s == status));
        agents
    }

    /// The states the agents of `project` are in, each once, the most urgent first.
    #[cfg(test)]
    pub fn project_states(&self, project: ProjectId) -> Vec<AgentStatus> {
        let states: Vec<AgentStatus> = self
            .tabs
            .iter()
            .filter(|tab| tab.project == project)
            .filter_map(|tab| tab.layout.as_ref())
            .flat_map(Layout::panes)
            .filter_map(|pane| Some(self.agents.get(&pane)?.1))
            .collect();
        BY_URGENCY
            .into_iter()
            .filter(|status| states.contains(status))
            .collect()
    }

    /// The project being shown: the one of the active tab, or one without tabs.
    pub fn active_project(&self) -> Option<ProjectId> {
        self.active_tab_info()
            .map(|tab| tab.project)
            .or(self.empty_project)
    }

    /// Returns `(tabs, panes, cron_jobs)` owned by `project` for destruction confirmations.
    pub fn project_destruction_counts(&self, project: ProjectId) -> (usize, usize, usize) {
        let tab_ids: HashSet<TabId> = self
            .tabs
            .iter()
            .filter(|t| t.project == project)
            .map(|t| t.id)
            .collect();
        let panes = self
            .panes
            .values()
            .filter(|p| tab_ids.contains(&p.info.tab))
            .count();
        let crons = self
            .cron_jobs
            .iter()
            .filter(|j| j.project == Some(project))
            .count();
        (tab_ids.len(), panes, crons)
    }

    /// The tabs of the active project, in creation order.
    pub fn visible_tabs(&self) -> Vec<&TabInfo> {
        let Some(project) = self.active_project() else {
            return Vec::new();
        };
        self.tabs
            .iter()
            .filter(|tab| tab.project == project)
            .collect()
    }

    /// Keeps the active tab and the focused pane pointing at something that exists.
    fn repair_selection(&mut self) {
        if self.active_tab_info().is_some() {
            self.empty_project = None;
        } else {
            // A project left without tabs stays selected; it must not jump to another one.
            let pinned = self.empty_project;
            let candidates = || {
                self.tabs
                    .iter()
                    .filter(move |tab| pinned.is_none_or(|project| tab.project == project))
            };
            // Prefer a tab that has something to show over an emptied one.
            self.active_tab = candidates()
                .find(|tab| tab.layout.is_some())
                .or_else(|| candidates().next())
                .map(|tab| tab.id);
        }
        let shown = self.active_layout().map(Layout::panes).unwrap_or_default();
        if !self.focused.is_some_and(|id| shown.contains(&id)) {
            self.focused = shown.first().copied();
        }
    }

    /// Forgets a closed tab and returns its panes. If it was active, its neighbour in the same
    /// project takes over, or the project stays selected without tabs.
    fn remove_tab(&mut self, tab: TabId) -> Vec<SessionId> {
        let left = self.tabs.iter().filter(|t| t.id != tab).cloned().collect();
        self.replace_tabs(left);
        self.panes
            .iter()
            .filter(|(_, pane)| pane.info.tab == tab)
            .map(|(id, _)| *id)
            .collect()
    }

    /// Takes over a new list of tabs. If the active one is gone, its neighbour in the same
    /// project is shown, or the project stays selected without tabs.
    fn replace_tabs(&mut self, tabs: Vec<TabInfo>) {
        let remains = |id: TabId| tabs.iter().any(|t| t.id == id);
        self.closing
            .take_if(|c| matches!(c.target, CloseTarget::Tab(tab) if !remains(tab)));
        if let Some(gone) = self.active_tab_info().filter(|t| !remains(t.id)) {
            let siblings: Vec<TabId> = self
                .tabs
                .iter()
                .filter(|t| t.project == gone.project)
                .map(|t| t.id)
                .collect();
            let at = siblings.iter().position(|id| *id == gone.id).unwrap_or(0);
            let (before, after) = siblings.split_at(at);
            let next = after
                .iter()
                .chain(before.iter().rev())
                .find(|id| remains(**id));
            self.empty_project = Some(gone.project);
            self.active_tab = next.copied();
            self.focused = None;
        }
        self.tabs = tabs;
        self.repair_selection();
    }

    fn replace_tab(&mut self, tab: TabInfo) {
        match self.tabs.iter_mut().find(|t| t.id == tab.id) {
            Some(slot) => *slot = tab,
            None => self.tabs.push(tab),
        }
    }

    fn remove_pane_from_tabs(&mut self, session: SessionId) {
        let Some(idx) = self.tabs.iter().position(|tab| {
            tab.layout
                .as_ref()
                .is_some_and(|layout| layout.panes().contains(&session))
        }) else {
            return;
        };
        let tab_id = self.tabs[idx].id;
        let next_layout = self.tabs[idx].layout.take().and_then(|l| l.without(session));
        if let Some(layout) = next_layout {
            self.tabs[idx].layout = Some(layout);
            self.repair_selection();
        } else {
            self.remove_tab(tab_id);
        }
    }

    fn drop_pane_state(&mut self, session: SessionId) {
        self.panes.remove(&session);
        self.agents.remove(&session);
        self.unseen_turns.remove(&session);
        self.status_lines.remove(&session);
        self.pane_git.remove(&session);
        self.remove_pane_from_tabs(session);
    }

    fn apply_agent_status(&mut self, session: SessionId, agent: AgentKind, status: AgentStatus) {
        let prev = self.agents.get(&session).map(|(_, s)| *s);
        let next = match status {
            AgentStatus::Idle
                if matches!(
                    prev,
                    Some(
                        AgentStatus::Working
                            | AgentStatus::WaitingSubagents
                            | AgentStatus::WaitingShells
                    )
                ) =>
            {
                self.unseen_turns.insert(session);
                AgentStatus::Done
            }
            AgentStatus::Idle if self.unseen_turns.contains(&session) => AgentStatus::Done,
            other => {
                self.unseen_turns.remove(&session);
                other
            }
        };
        self.agents.insert(session, (agent, next));
    }

    fn acknowledge_agent(&mut self, session: SessionId) -> bool {
        if self.unseen_turns.remove(&session) {
            if let Some(entry) = self.agents.get_mut(&session) {
                entry.1 = AgentStatus::Idle;
                return true;
            }
            return false;
        }
        if matches!(self.agents.get(&session), Some((_, AgentStatus::Done))) {
            self.agents.remove(&session);
            return true;
        }
        false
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
    #[error("the daemon did not answer in {} seconds", .0.as_secs())]
    NoAnswer(Duration),
    #[error("unexpected message from the daemon: {0:?}")]
    Unexpected(Box<ServerMessage>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirtyFlags(u32);

impl DirtyFlags {
    pub const NONE: Self = Self(0);
    pub const TERMINAL: Self = Self(1 << 0);
    pub const CHROME: Self = Self(1 << 1);
    pub const PROJECTS: Self = Self(1 << 2);
    pub const AGENTS: Self = Self(1 << 3);
    pub const FILES: Self = Self(1 << 4);
    pub const GIT: Self = Self(1 << 5);
    pub const CRON: Self = Self(1 << 6);
    pub const PROCESSES: Self = Self(1 << 7);
    pub const SETTINGS: Self = Self(1 << 8);
    pub const USAGE: Self = Self(1 << 9);
    pub const COMMANDS: Self = Self(1 << 10);
    pub const ALL: Self = Self((1 << 11) - 1);

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// Coalescing, lock-free-fast-path async wakeup signal between the daemon reader thread and
/// GPUI's UI task. Replaces fixed-interval timer polling with immediate push wakeups.
struct DirtySignal {
    flags: AtomicU32,
    waker: Mutex<Option<Waker>>,
}

impl DirtySignal {
    fn new(initial: DirtyFlags) -> Self {
        Self {
            flags: AtomicU32::new(initial.0),
            waker: Mutex::new(None),
        }
    }

    fn mark(&self, flags: DirtyFlags) {
        if flags.is_empty() {
            return;
        }
        self.flags.fetch_or(flags.0, Ordering::SeqCst);
        if let Some(waker) = lock(&self.waker).take() {
            waker.wake();
        }
    }

    async fn wait(&self) -> DirtyFlags {
        poll_fn(|cx| {
            let bits = self.flags.swap(0, Ordering::SeqCst);
            if bits != 0 {
                return Poll::Ready(DirtyFlags(bits));
            }
            *lock(&self.waker) = Some(cx.waker().clone());
            // Re-check after registering the waker so a concurrent `mark` can never be missed.
            let bits = self.flags.swap(0, Ordering::SeqCst);
            if bits != 0 {
                let _ = lock(&self.waker).take();
                return Poll::Ready(DirtyFlags(bits));
            }
            Poll::Pending
        })
        .await
    }
}

struct Shared {
    model: Mutex<Model>,
    dirty: DirtySignal,
    browse: Mutex<DirBrowse>,
    /// Wakes `Handle::browse_dirs`; the flags themselves carry no meaning here.
    browse_signal: DirtySignal,
    requests: Mutex<Option<SyncSender<ClientMessage>>>,
    /// Ends the `wsl.exe` or `ssh.exe` of this connection, once there is one.
    killer: Mutex<Option<ChildKiller>>,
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
    pub fn start(daemon_path: String, socket: Option<String>, cols: u16, rows: u16) -> Self {
        Self::start_transport(
            DaemonTransport::Wsl {
                distro: None,
                daemon_path,
                socket,
            },
            Answers::default(),
            cols,
            rows,
        )
    }

    /// Connects through the configured transport (`wsl.exe` or `ssh.exe`) on a background thread.
    /// `answers` is for an SSH server that asks for a password or shows an unknown key.
    pub fn start_transport(
        transport: DaemonTransport,
        answers: Answers,
        cols: u16,
        rows: u16,
    ) -> Self {
        let (requests, inbox) = sync_channel(REQUEST_QUEUE);
        let shared = Arc::new(Shared {
            model: Mutex::new(Model::new()),
            dirty: DirtySignal::new(DirtyFlags::ALL),
            browse: Mutex::default(),
            browse_signal: DirtySignal::new(DirtyFlags::NONE),
            requests: Mutex::new(Some(requests)),
            killer: Mutex::default(),
            default_size: (cols, rows),
        });
        let worker = Arc::clone(&shared);
        thread::spawn(move || worker.run(&transport, &answers, inbox));
        Self { shared }
    }

    /// Closes the request channel and ends the child transport, even one that hangs, so the
    /// worker thread terminates. The remote/local daemon and its shells keep running.
    pub fn disconnect(&self) {
        let _ = lock(&self.shared.requests).take();
        if let Some(killer) = lock(&self.shared.killer).take() {
            killer.kill();
        }
        self.shared.abort_browse("disconnected from the daemon");
        self.shared.touch(DirtyFlags::ALL);
    }

    #[cfg(test)]
    pub fn disconnected_for_test() -> Self {
        let (requests, _inbox) = sync_channel(REQUEST_QUEUE);
        let shared = Arc::new(Shared {
            model: Mutex::new(Model::new()),
            dirty: DirtySignal::new(DirtyFlags::NONE),
            browse: Mutex::default(),
            browse_signal: DirtySignal::new(DirtyFlags::NONE),
            requests: Mutex::new(Some(requests)),
            killer: Mutex::default(),
            default_size: (80, 24),
        });
        Self { shared }
    }

    /// A connection that `ssh` refused because nobody has accepted this host key yet.
    #[cfg(test)]
    pub fn unknown_key_for_test(key: &str) -> Self {
        let handle = Self::disconnected_for_test();
        lock(&handle.shared.model).unknown_host_key = Some(key.to_owned());
        handle.shared.fail("first connection".to_owned());
        handle
    }

    pub fn read<R>(&self, f: impl FnOnce(&Model) -> R) -> R {
        f(&lock(&self.shared.model))
    }

    /// Waits until at least one model slice changes and returns the coalesced dirty flags.
    pub async fn wait_dirty(&self) -> DirtyFlags {
        self.shared.dirty.wait().await
    }

    pub fn send_input(&self, session: SessionId, data: Vec<u8>) {
        let snapped = {
            let mut model = lock(&self.shared.model);
            let Some(pane) = model.panes.get_mut(&session) else {
                return;
            };
            if pane.term.grid().display_offset() != 0 {
                pane.term.scroll_display(Scroll::Bottom);
                true
            } else {
                false
            }
        };
        if snapped {
            self.shared.touch(DirtyFlags::TERMINAL);
        }
        self.shared.post(ClientMessage::PtyInput { session, data });
    }

    /// Scrolls a pane by `delta_lines` (> 0 scrolls up into history, < 0 scrolls down).
    /// When the running application has mouse tracking or alternate scroll enabled (and Shift
    /// is not held), forwards the wheel event to the PTY instead of scrolling local history.
    pub fn scroll_pane(
        &self,
        session: SessionId,
        delta_lines: i32,
        spot: Option<GridSpot>,
        modifiers: MouseModifiers,
    ) {
        if delta_lines == 0 {
            return;
        }
        let mut pty_bytes: Option<Vec<u8>> = None;
        let mut scrolled_local = false;

        {
            let mut model = lock(&self.shared.model);
            let Some(pane) = model.panes.get_mut(&session) else {
                return;
            };
            let mode = pane.term.mode();
            let count = delta_lines.unsigned_abs().min(32);

            if mode.intersects(TermMode::MOUSE_MODE) && !modifiers.shift {
                let col = spot
                    .map_or(1, |s| s.col.saturating_add(1))
                    .min(usize::from(pane.cols).max(1));
                let row = spot
                    .map_or(1, |s| s.row.saturating_add(1))
                    .min(usize::from(pane.rows).max(1));
                let button = (if delta_lines > 0 { 64 } else { 65 }) | modifiers.bits();
                let mut out = Vec::new();
                for _ in 0..count {
                    encode_mouse(&mut out, *mode, button, false, col, row);
                }
                if !out.is_empty() {
                    pty_bytes = Some(out);
                }
            } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL)
                && !modifiers.shift
            {
                let seq: &[u8] = match (delta_lines > 0, mode.contains(TermMode::APP_CURSOR)) {
                    (true, true) => b"\x1bOA",
                    (true, false) => b"\x1b[A",
                    (false, true) => b"\x1bOB",
                    (false, false) => b"\x1b[B",
                };
                let mut out = Vec::with_capacity(seq.len() * count as usize);
                for _ in 0..count {
                    out.extend_from_slice(seq);
                }
                pty_bytes = Some(out);
            } else {
                let before = pane.term.grid().display_offset();
                pane.term.scroll_display(Scroll::Delta(delta_lines));
                scrolled_local = pane.term.grid().display_offset() != before;
            }
        }

        if let Some(data) = pty_bytes {
            self.shared.post(ClientMessage::PtyInput { session, data });
        } else if scrolled_local {
            self.shared.touch(DirtyFlags::TERMINAL);
        }
    }

    /// Whether the program in a pane handles the mouse itself, selecting text included.
    pub fn tracks_mouse(&self, session: SessionId) -> bool {
        self.read(|m| {
            m.panes
                .get(&session)
                .is_some_and(|pane| pane.term.mode().intersects(TermMode::MOUSE_MODE))
        })
    }

    /// Reports a left-button step to the program in a pane, if it asked for that kind of event.
    pub fn report_mouse(
        &self,
        session: SessionId,
        step: MouseStep,
        spot: GridSpot,
        modifiers: MouseModifiers,
    ) {
        let mut data = Vec::new();
        {
            let model = lock(&self.shared.model);
            let Some(pane) = model.panes.get(&session) else {
                return;
            };
            let mode = *pane.term.mode();
            let wanted = match step {
                MouseStep::Press | MouseStep::Release => TermMode::MOUSE_MODE,
                MouseStep::Drag => TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION,
            };
            if !mode.intersects(wanted) {
                return;
            }
            let button = (if step == MouseStep::Drag { 32 } else { 0 }) | modifiers.bits();
            let released = step == MouseStep::Release;
            encode_mouse(&mut data, mode, button, released, spot.col + 1, spot.row + 1);
        }
        if !data.is_empty() {
            self.shared.post(ClientMessage::PtyInput { session, data });
        }
    }

    /// Text the program in the focused pane has copied since the last call. What other panes
    /// copy is dropped, so a program in the background cannot replace the clipboard.
    pub fn take_copied(&self) -> Option<String> {
        self.read(|m| {
            let mut focused = None;
            for (id, pane) in &m.panes {
                let copied = lock(&pane.events.copied).take();
                if m.focused == Some(*id) {
                    focused = copied;
                }
            }
            focused.filter(|text| !text.is_empty())
        })
    }

    /// Jumps a pane's viewport back to the live bottom (`display_offset == 0`).
    pub fn scroll_to_bottom(&self, session: SessionId) {
        let changed = {
            let mut model = lock(&self.shared.model);
            let Some(pane) = model.panes.get_mut(&session) else {
                return;
            };
            if pane.term.grid().display_offset() == 0 {
                false
            } else {
                pane.term.scroll_display(Scroll::Bottom);
                true
            }
        };
        if changed {
            self.shared.touch(DirtyFlags::TERMINAL);
        }
    }

    /// Starts selecting text in a pane, replacing any other selection.
    pub fn start_selection(&self, session: SessionId, kind: SelectionType, at: GridSpot) {
        let mut model = lock(&self.shared.model);
        for pane in model.panes.values_mut() {
            pane.term.selection = None;
        }
        if let Some(pane) = model.panes.get_mut(&session) {
            let offset = pane.term.grid().display_offset();
            pane.term.selection = Some(Selection::new(kind, at.point(offset), at.side()));
        }
        drop(model);
        self.shared.touch(DirtyFlags::TERMINAL);
    }

    pub fn extend_selection(&self, session: SessionId, to: GridSpot) {
        let mut model = lock(&self.shared.model);
        if let Some(pane) = model.panes.get_mut(&session) {
            let offset = pane.term.grid().display_offset();
            if let Some(selection) = pane.term.selection.as_mut() {
                selection.update(to.point(offset), to.side());
            }
        }
        drop(model);
        self.shared.touch(DirtyFlags::TERMINAL);
    }

    /// Ends the drag: returns the selected text, or drops a selection that holds none.
    pub fn finish_selection(&self, session: SessionId) -> Option<String> {
        let mut model = lock(&self.shared.model);
        let term = &mut model.panes.get_mut(&session)?.term;
        let text = term.selection_to_string().filter(|text| !text.is_empty());
        if text.is_none() {
            term.selection = None;
        }
        drop(model);
        self.shared.touch(DirtyFlags::TERMINAL);
        text
    }

    pub fn clear_selection(&self, session: SessionId) {
        let cleared = lock(&self.shared.model)
            .panes
            .get_mut(&session)
            .is_some_and(|pane| pane.term.selection.take().is_some());
        if cleared {
            self.shared.touch(DirtyFlags::TERMINAL);
        }
    }

    /// Sends pasted bytes in chunks the daemon accepts in one `PtyInput`.
    pub fn send_paste(&self, session: SessionId, bytes: &[u8]) {
        for chunk in bytes.chunks(PASTE_CHUNK) {
            self.send_input(session, chunk.to_vec());
        }
    }

    /// Writes `text` into the currently focused pane, respecting its bracketed-paste mode.
    /// Returns the targeted session, or `None` if no pane is focused.
    pub fn write_to_focused(&self, text: &str) -> Option<SessionId> {
        let (session, bracketed) = self.read(|m| {
            let id = m.focused?;
            let bracketed = m
                .panes
                .get(&id)?
                .term
                .mode()
                .contains(TermMode::BRACKETED_PASTE);
            Some((id, bracketed))
        })?;
        self.send_paste(session, &crate::keys::paste_bytes(text, bracketed));
        Some(session)
    }

    /// Runs a command without a pane in the active project, or in the worktree chosen for it.
    /// Does nothing if the previous run is still going.
    pub fn run_command(&self, run: CommandRunId, command: &str) {
        let request = {
            let mut model = lock(&self.shared.model);
            let Some(project) = model.active_project() else {
                return;
            };
            if matches!(model.status, Status::Failed(_)) || !model.command_runs.start(run) {
                return;
            }
            ClientMessage::RunCommand {
                run,
                project,
                cwd: model.launch_worktree.get(&project).cloned(),
                command: command.to_owned(),
            }
        };
        self.shared.post(request);
        self.shared.touch(DirtyFlags::COMMANDS);
    }

    pub fn stop_command(&self, run: CommandRunId) {
        lock(&self.shared.model).command_runs.stop(run);
        self.shared.post(ClientMessage::KillCommand { run });
        self.shared.touch(DirtyFlags::COMMANDS);
    }

    pub fn toggle_command_output(&self, run: CommandRunId) {
        lock(&self.shared.model).command_runs.toggle_output(run);
        self.shared.touch(DirtyFlags::COMMANDS);
    }

    pub fn forget_command_run(&self, run: CommandRunId) {
        lock(&self.shared.model).command_runs.forget(run);
        self.shared.touch(DirtyFlags::COMMANDS);
    }

    /// Opens a shell like `launch_bottom` does, and writes `text` at its prompt without running it.
    pub fn paste_in_new_shell(&self, text: &str) {
        {
            let mut model = lock(&self.shared.model);
            if model.active_project().is_none() {
                return;
            }
            model.pending_pastes.push_back(text.to_owned());
        }
        self.launch_bottom(None);
    }

    /// Pastes what is still waiting for a prompt, for shells that never say that theirs is ready.
    pub fn paste_without_prompt(&self) {
        let waiting: Vec<SessionId> = self.read(|m| {
            let waits = m.panes.iter().filter(|(_, p)| p.waiting_paste.is_some());
            waits.map(|(id, _)| *id).collect()
        });
        for session in waiting {
            self.shared.paste_waiting(session, true);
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
        self.shared.touch(DirtyFlags::TERMINAL);
        self.shared.post(ClientMessage::Resize {
            session,
            cols,
            rows,
        });
    }

    /// Shows the first tab of `project`, or the project itself if it has none.
    pub fn select_project(&self, project: ProjectId) {
        let first = lock(&self.shared.model)
            .tabs
            .iter()
            .find(|tab| tab.project == project)
            .map(|tab| tab.id);
        if let Some(tab) = first {
            return self.select_tab(tab);
        }
        let mut model = lock(&self.shared.model);
        model.active_tab = None;
        model.focused = None;
        model.empty_project = Some(project);
        drop(model);
        self.shared.touch(DirtyFlags::ALL);
    }

    /// Creates a project rooted at the WSL directory `root`, named after its last component.
    /// The daemon validates the path; the new project gets a first tab and shell.
    pub fn new_project(&self, name: String, root: String) {
        let apply = lock(&self.shared.model).apply_global_template_on_add;
        if apply {
            lock(&self.shared.model).pending_template_for_root = Some(root.clone());
        }
        self.shared
            .post(ClientMessage::CreateProject { name, root });
    }

    pub fn set_apply_global_template(&self, enabled: bool) {
        lock(&self.shared.model).apply_global_template_on_add = enabled;
        self.shared.touch(DirtyFlags::PROJECTS);
    }

    pub fn save_template(&self, scope: WorkbenchScope, from: ProjectId, include_commands: bool) {
        self.shared.post(ClientMessage::SaveTemplate {
            scope,
            from,
            include_commands,
        });
    }

    pub fn apply_template(&self, project: ProjectId, scope: WorkbenchScope) {
        self.shared
            .post(ClientMessage::ApplyTemplate { project, scope });
    }

    pub fn save_workbench_layout(&self, json: String) {
        self.shared
            .post(ClientMessage::SetWorkbenchLayout { json: Some(json) });
    }

    pub fn reset_workbench_layout(&self) {
        self.shared
            .post(ClientMessage::SetWorkbenchLayout { json: None });
    }

    pub fn close_project(&self, project: ProjectId) {
        self.shared.post(ClientMessage::CloseProject { project });
    }

    pub fn remove_project(&self, project: ProjectId) {
        self.shared.post(ClientMessage::RemoveProject { project });
    }

    /// Moves a project in the list, right before `before` or to the end.
    pub fn move_project(&self, project: ProjectId, before: Option<ProjectId>) {
        self.shared
            .post(ClientMessage::MoveProject { project, before });
    }

    pub fn delete_project_folder(&self, project: ProjectId) {
        self.shared
            .post(ClientMessage::DeleteProjectFolder { project });
    }

    /// Lists subdirectories of an absolute host path (`None` = daemon `$HOME`) for the folder
    /// picker. A newer call supersedes this one, so only one caller may wait at a time.
    pub async fn browse_dirs(&self, path: Option<String>) -> Result<DirListing, String> {
        if let Status::Failed(reason) = self.read(|m| m.status.clone()) {
            return Err(reason);
        }
        lock(&self.shared.browse).begin(path.clone());
        self.shared.post(ClientMessage::BrowseDirs { path });
        loop {
            if let Some(result) = lock(&self.shared.browse).result.take() {
                return result;
            }
            self.shared.browse_signal.wait().await;
        }
    }

    pub fn resolve_windows_path(&self, path: String) {
        self.shared.post(ClientMessage::ResolveWindowsPath { path });
    }

    pub fn set_notice(&self, notice: String) {
        lock(&self.shared.model).notice = Some(notice);
        self.shared.touch(DirtyFlags::CHROME);
    }

    /// Opens a pane side by side as an equal-width full-height column in the focused tab, or
    /// creates a new tab in the active project when no tab is open yet. Uses the project's
    /// selected launch worktree, if any.
    pub fn launch_bottom(&self, command: Option<Vec<String>>) {
        let request = {
            let mut model = lock(&self.shared.model);
            if let Some(tab) = model.active_tab {
                let project = model.active_tab_info().map(|t| t.project);
                let cwd = project.and_then(|p| model.launch_worktree.get(&p).cloned());
                let (cols, rows) = model
                    .focused
                    .and_then(|id| model.panes.get(&id))
                    .map_or(self.shared.default_size, |p| (p.cols, p.rows));
                let name = command
                    .as_ref()
                    .and_then(|argv| argv.first())
                    .map(|p| p.rsplit('/').next().unwrap_or(p).to_owned());
                ClientMessage::CreatePane {
                    tab,
                    name,
                    cols,
                    rows,
                    placement: Placement::ColumnsEqual,
                    command,
                    cwd,
                }
            } else {
                let Some(project) = model
                    .active_project()
                    .or_else(|| model.projects.first().map(|p| p.id))
                else {
                    return;
                };
                let cwd = model.launch_worktree.get(&project).cloned();
                let title = command
                    .as_ref()
                    .and_then(|argv| argv.first())
                    .map(|p| p.rsplit('/').next().unwrap_or(p).to_owned())
                    .unwrap_or_else(|| "shell".to_owned());
                model.pending_launch = Some((project, command, cwd));
                ClientMessage::CreateTab { project, title }
            }
        };
        self.shared.post(request);
    }

    pub fn focus(&self, session: SessionId) {
        let mut model = lock(&self.shared.model);
        let shown = model.active_layout().map(Layout::panes).unwrap_or_default();
        if shown.contains(&session) && model.focused != Some(session) {
            model.focused = Some(session);
            drop(model);
            self.shared.touch(DirtyFlags::TERMINAL.union(DirtyFlags::AGENTS));
        }
    }

    /// Marks a pane's `Done` state as seen after an explicit user interaction (or pane switch)
    /// while the window is active. Unseen finished turns return to `Idle`; exited agents are
    /// cleared from the list.
    pub fn acknowledge_agent(&self, session: SessionId) {
        let mut model = lock(&self.shared.model);
        let changed = model.acknowledge_agent(session);
        drop(model);
        if changed {
            self.shared.touch(
                DirtyFlags::TERMINAL
                    .union(DirtyFlags::AGENTS)
                    .union(DirtyFlags::PROJECTS),
            );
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
        // The daemon answers with what it knows and decides itself when to ask the agents.
        self.shared.post(ClientMessage::GetAgentUsage);
        // The source-control panel stays current by polling while it is open.
        let (wanted, diff, processes_wanted, active_project) = {
            let model = lock(&self.shared.model);
            let has_project = |id: ProjectId| model.projects.iter().any(|p| p.id == id);
            (
                model.git_wanted.filter(|(id, _)| has_project(*id)),
                model
                    .git_diff
                    .as_ref()
                    .filter(|d| has_project(d.project))
                    .map(|d| (d.project, d.session, d.path.clone(), d.staged)),
                model.processes_wanted,
                model.active_project().filter(|id| has_project(*id)),
            )
        };
        if let Some((project, session)) = wanted {
            self.shared
                .post(ClientMessage::GitStatus { project, session });
        }
        if let Some((project, session, path, staged)) = diff {
            self.shared.post(ClientMessage::GitDiff {
                project,
                session,
                path,
                staged,
            });
        }
        if let Some(project) = active_project {
            self.shared.post(ClientMessage::ListWorktrees { project });
        }
        if processes_wanted {
            self.shared.post(ClientMessage::ListProcesses);
        }
    }

    /// Says which project (and focused pane) the source-control panel is showing (`None` when
    /// closed). Called on every frame; only posts when the target actually changes.
    pub fn watch_git(&self, target: Option<(ProjectId, Option<SessionId>)>) {
        let changed = {
            let mut model = lock(&self.shared.model);
            if model.git_wanted == target {
                false
            } else {
                model.git_wanted = target;
                model.git_diff = None;
                if target.is_none() {
                    model.git = None;
                }
                true
            }
        };
        if let (true, Some((project, session))) = (changed, target) {
            self.shared
                .post(ClientMessage::GitStatus { project, session });
        }
    }

    pub fn watch_processes(&self, open: bool) {
        let changed = {
            let mut model = lock(&self.shared.model);
            if model.processes_wanted == open {
                false
            } else {
                model.processes_wanted = open;
                true
            }
        };
        if changed && open {
            self.shared.post(ClientMessage::ListProcesses);
            self.shared.post(ClientMessage::ListCronJobs);
            self.shared.post(ClientMessage::ListCronRuns {
                job: None,
                limit: CRON_RUNS_SHOWN,
            });
        }
    }

    pub fn kill_session(&self, session: SessionId) {
        {
            let mut model = lock(&self.shared.model);
            model.drop_pane_state(session);
            model.processes.retain(|p| p.session != session);
        }
        self.shared.touch(
            DirtyFlags::TERMINAL
                .union(DirtyFlags::PROJECTS)
                .union(DirtyFlags::AGENTS)
                .union(DirtyFlags::PROCESSES),
        );
        self.shared.post(ClientMessage::KillSession { session });
        self.shared.post(ClientMessage::ListProcesses);
    }

    pub fn kill_cron_run(&self, run: CronRunId) {
        self.shared.post(ClientMessage::KillCronRun { run });
        self.shared.post(ClientMessage::ListCronRuns {
            job: None,
            limit: CRON_RUNS_SHOWN,
        });
    }

    pub fn kill_targets(&self, targets: &[Target]) {
        for target in targets {
            match *target {
                Target::Session(session) => self.shared.post(ClientMessage::KillSession { session }),
                Target::CronRun(run) => self.shared.post(ClientMessage::KillCronRun { run }),
                Target::CronJob(job) => self.shared.post(ClientMessage::DeleteCronJob { job }),
            }
        }
        self.shared.post(ClientMessage::ListProcesses);
        self.shared.post(ClientMessage::ListCronRuns {
            job: None,
            limit: CRON_RUNS_SHOWN,
        });
    }

    pub fn git_diff(
        &self,
        project: ProjectId,
        session: Option<SessionId>,
        path: String,
        staged: bool,
    ) {
        self.shared.post(ClientMessage::GitDiff {
            project,
            session,
            path,
            staged,
        });
    }

    pub fn git_fetch(&self, project: ProjectId, session: Option<SessionId>) {
        {
            let mut model = lock(&self.shared.model);
            if model.git_fetching {
                return;
            }
            model.git_fetching = true;
        }
        self.shared.touch(DirtyFlags::GIT);
        self.shared
            .post(ClientMessage::GitFetch { project, session });
    }

    pub fn list_worktrees(&self, project: ProjectId) {
        self.shared.post(ClientMessage::ListWorktrees { project });
    }

    /// Requests the project's git worktrees once if not yet cached in the model.
    pub fn ensure_project_worktrees(&self, project: ProjectId) {
        let should_fetch = {
            let mut model = lock(&self.shared.model);
            if let std::collections::hash_map::Entry::Vacant(entry) =
                model.worktrees.entry(project)
            {
                // Insert empty sentinel so subsequent frames do not spam requests before reply.
                entry.insert(Vec::new());
                true
            } else {
                false
            }
        };
        if should_fetch {
            self.shared.post(ClientMessage::ListWorktrees { project });
        }
    }

    pub fn create_worktree(&self, project: ProjectId, name: String) {
        self.shared
            .post(ClientMessage::CreateWorktree { project, name });
    }

    pub fn set_launch_worktree(&self, project: ProjectId, path: Option<String>) {
        let mut model = lock(&self.shared.model);
        match path {
            Some(p) => {
                model.launch_worktree.insert(project, p);
            }
            None => {
                model.launch_worktree.remove(&project);
            }
        }
        drop(model);
        self.shared.touch(DirtyFlags::TERMINAL);
    }

    pub fn git_close_diff(&self) {
        lock(&self.shared.model).git_diff = None;
        self.shared.touch(DirtyFlags::GIT);
    }

    pub fn set_timezone(&self, name: String) {
        self.shared.post(ClientMessage::SetTimezone { name });
    }

    pub fn cron_create(
        &self,
        project: Option<ProjectId>,
        name: String,
        schedule: String,
        command: trm_proto::CronCommand,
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

    pub fn cron_update(
        &self,
        job: CronJobId,
        name: String,
        schedule: String,
        command: trm_proto::CronCommand,
        mode: CronMode,
    ) {
        self.shared.post(ClientMessage::UpdateCronJob {
            job,
            name,
            schedule,
            command,
            mode,
        });
    }

    /// Requests the list of models available to `agent` on the daemon host.
    pub fn list_agent_models(&self, agent: AgentKind) {
        lock(&self.shared.model).agent_models_loading.insert(agent);
        self.shared.post(ClientMessage::ListAgentModels { agent });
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

    /// Triggers an immediate manual run of `job` without changing its schedule or enabled state.
    pub fn cron_run_now(&self, job: CronJobId) {
        self.shared.post(ClientMessage::RunCronJob { job });
    }

    /// Requests the list of regular files inside a background cron run's `artifacts/` directory.
    pub fn cron_list_artifacts(&self, run: CronRunId) {
        self.shared
            .post(ClientMessage::ListCronRunArtifacts { run });
    }

    /// Requests up to `max_bytes` of a background cron run's `output.log` starting at `offset`.
    pub fn cron_read_log(&self, run: CronRunId, offset: u64, max_bytes: u32) {
        self.shared.post(ClientMessage::ReadCronRunLog {
            run,
            offset,
            max_bytes,
        });
    }

    /// Resolves an artifact path (or empty string for `artifacts/`) and opens it in Windows.
    pub fn cron_open_artifact(&self, run: CronRunId, path: String) {
        self.shared
            .post(ClientMessage::ResolveCronArtifactPath { run, path });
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
        self.shared.touch(DirtyFlags::FILES);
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
        self.shared.touch(DirtyFlags::FILES);
    }

    pub fn select_tab(&self, tab: TabId) {
        let mut model = lock(&self.shared.model);
        if model.tabs.iter().any(|t| t.id == tab) && model.active_tab != Some(tab) {
            model.active_tab = Some(tab);
            model.focused = None;
            model.repair_selection();
            drop(model);
            self.shared.touch(DirtyFlags::ALL);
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
            let cwd = model
                .pane_git
                .get(&target)
                .and_then(|g| g.worktree.as_ref().map(|_| g.toplevel.clone()));
            ClientMessage::CreatePane {
                tab,
                name: None,
                cols,
                rows,
                placement: Placement::Split(SplitRequest { target, axis }),
                command: None,
                cwd,
            }
        };
        self.shared.post(request);
    }

    pub fn close_focused(&self) {
        let (focused, last_of) = {
            let model = lock(&self.shared.model);
            let alone = matches!(model.active_layout(), Some(Layout::Pane(_)));
            (model.focused, model.active_tab.filter(|_| alone))
        };
        match (last_of, focused) {
            // The tab ends with its last pane, so it asks like any other way to close a tab.
            (Some(tab), _) => self.close_tab(tab),
            (None, Some(session)) => self.ask_to_close(CloseTarget::Pane(session)),
            (None, None) => {}
        }
    }

    /// A new tab in the active project; it gets its first pane as soon as it exists.
    pub fn new_tab(&self) {
        let request = {
            let model = lock(&self.shared.model);
            let Some(project) = model.active_project() else {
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

    pub fn rename_tab(&self, tab: TabId, title: String) {
        let trimmed = title.trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        {
            let mut model = lock(&self.shared.model);
            if let Some(slot) = model.tabs.iter_mut().find(|t| t.id == tab) {
                slot.title = trimmed.clone();
            }
        }
        self.shared.touch(DirtyFlags::TERMINAL);
        self.shared
            .post(ClientMessage::RenameTab { tab, title: trimmed });
    }

    /// Closes a tab with everything running in it. The user is asked first if that is more
    /// than idle shells.
    pub fn close_tab(&self, tab: TabId) {
        self.ask_to_close(CloseTarget::Tab(tab));
    }

    fn ask_to_close(&self, target: CloseTarget) {
        lock(&self.shared.model).closing = Some(Closing {
            target,
            losses: None,
        });
        self.shared.post(match target {
            CloseTarget::Tab(tab) => ClientMessage::InspectTab { tab },
            CloseTarget::Pane(session) => ClientMessage::InspectPane { session },
        });
    }

    /// The user's answer to the question `ask_to_close` raised.
    pub fn answer_closing(&self, close: bool) {
        let closing = lock(&self.shared.model).closing.take();
        if let (true, Some(closing)) = (close, closing) {
            self.shared.close(closing.target);
        }
        self.shared.touch(DirtyFlags::CHROME);
    }

    /// Shows a layout while a divider is being dragged, without telling the daemon yet.
    pub fn preview_layout(&self, tab: TabId, layout: Layout) {
        let mut model = lock(&self.shared.model);
        if let Some(slot) = model.tabs.iter_mut().find(|t| t.id == tab) {
            slot.layout = Some(layout);
        }
        model.previewing = true;
        drop(model);
        self.shared.touch(DirtyFlags::TERMINAL);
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

    /// Pins or unpins `session` to a fixed cell count along its split axis.
    pub fn set_pane_pinned(&self, session: SessionId, cells: Option<u16>) {
        self.shared
            .post(ClientMessage::SetPanePinned { session, cells });
    }
}

impl Shared {
    fn touch(&self, flags: DirtyFlags) {
        self.dirty.mark(flags);
    }

    fn post(&self, message: ClientMessage) {
        let guard = lock(&self.requests);
        let Some(sender) = guard.as_ref() else {
            return;
        };
        match sender.try_send(message) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                drop(guard);
                self.fail("request queue is full: the daemon is not reading".to_owned());
            }
            // The worker already ended and recorded why in the status.
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    fn fail(&self, message: String) {
        crate::daemons::log_event(&format!("daemon error: {message}"));
        {
            let mut model = lock(&self.model);
            model.status = Status::Failed(message.clone());
            model.command_runs.connection_lost();
            model.pending_pastes.clear();
        }
        self.abort_browse(&message);
        self.touch(DirtyFlags::ALL);
    }

    /// Pastes the text that waits for the shell of `session`, if there is one and the shell is
    /// ready: it turns bracketed paste on at its prompt. Before that, the terminal would take
    /// each line break as an Enter. `anyway` skips that check.
    fn paste_waiting(&self, session: SessionId, anyway: bool) {
        let bytes = {
            let mut model = lock(&self.model);
            let Some(pane) = model.panes.get_mut(&session) else {
                return;
            };
            let bracketed = pane.term.mode().contains(TermMode::BRACKETED_PASTE);
            if !bracketed && !anyway {
                return;
            }
            let Some(text) = pane.waiting_paste.take() else {
                return;
            };
            crate::keys::paste_bytes(&text, bracketed)
        };
        for chunk in bytes.chunks(PASTE_CHUNK) {
            self.post(ClientMessage::PtyInput {
                session,
                data: chunk.to_vec(),
            });
        }
    }

    fn close(&self, target: CloseTarget) {
        self.post(match target {
            CloseTarget::Tab(tab) => ClientMessage::CloseTab { tab },
            CloseTarget::Pane(session) => ClientMessage::ClosePane { session },
        });
    }

    /// The daemon said what runs in `target`: only idle shells are closed without asking. A
    /// late answer about something the user no longer wants to close is dropped.
    fn confirm_or_close(&self, target: CloseTarget, terminals: u32, processes: &[String]) {
        let losses = closing::losses(terminals, processes);
        let idle = losses.is_none();
        {
            let mut model = lock(&self.model);
            let Some(closing) = model.closing.as_mut().filter(|c| c.target == target) else {
                return;
            };
            closing.losses = losses;
            if idle {
                model.closing = None;
            }
        }
        if idle {
            self.close(target);
        }
    }

    fn abort_browse(&self, reason: &str) {
        lock(&self.browse).abort(reason);
        self.browse_signal.mark(DirtyFlags::ALL);
    }

    fn finish_browse(&self, result: Result<DirListing, String>) {
        if lock(&self.browse).finish(result) {
            self.browse_signal.mark(DirtyFlags::ALL);
        }
    }

    fn run(
        self: &Arc<Self>,
        transport_cfg: &DaemonTransport,
        answers: &Answers,
        inbox: Receiver<ClientMessage>,
    ) {
        let (transport_label, ssh_server, spawned) = match transport_cfg {
            DaemonTransport::Wsl {
                distro,
                daemon_path,
                socket,
            } => (
                "wsl",
                None,
                StdioTransport::spawn_wsl_distro(
                    distro.as_deref(),
                    daemon_path,
                    socket.as_deref(),
                ),
            ),
            DaemonTransport::Ssh { server, .. }
                if server.auth == SshAuth::Password && answers.password.is_none() =>
            {
                return self.fail(format!(
                    "there is no saved password for `{}`; edit this daemon to enter it",
                    server.host
                ));
            }
            DaemonTransport::Ssh {
                server,
                wsl_distro,
                daemon_path,
                socket,
            } => (
                "ssh",
                Some(server),
                StdioTransport::spawn_ssh(
                    server,
                    answers,
                    wsl_distro.as_deref(),
                    daemon_path,
                    socket.as_deref(),
                ),
            ),
        };
        let transport = match spawned {
            Ok(transport) => transport,
            Err(e) => return self.fail(e.to_string()),
        };
        self.talk(transport, transport_label, ssh_server, inbox, HANDSHAKE_LIMIT);
    }

    /// Drives a started transport until it ends, and records why it did.
    fn talk(
        self: &Arc<Self>,
        transport: StdioTransport,
        transport_label: &str,
        ssh_server: Option<&SshServer>,
        inbox: Receiver<ClientMessage>,
        handshake_limit: Duration,
    ) {
        let StdioTransport {
            stdin,
            mut stdout,
            mut guard,
        } = transport;
        *lock(&self.killer) = Some(guard.killer());
        // `disconnect` takes the requests first, so one of the two always ends the child.
        if lock(&self.requests).is_none() {
            guard.killer().kill();
        }
        let (greeted, waiting) = channel();
        let killer = guard.killer();
        let shared = Arc::clone(self);
        let watchdog = thread::spawn(move || {
            let late = waiting.recv_timeout(handshake_limit) == Err(RecvTimeoutError::Timeout);
            if late {
                killer.kill();
                // Said here because a helper of the child (the `ssh` of a `ProxyJump`) may keep
                // its pipes open, and this connection's thread waiting, for a while longer.
                shared.fail(ClientError::NoAnswer(handshake_limit).to_string());
            }
            late
        });
        if let Err(e) = self.drive(stdin, &mut stdout, inbox, greeted) {
            let stderr = guard.stop_and_collect_stderr();
            let e = match watchdog.join() {
                Ok(true) => ClientError::NoAnswer(handshake_limit),
                _ => e,
            };
            if let Some(server) = ssh_server
                && let Some(key) = askpass::unknown_key(&stderr)
            {
                lock(&self.model).unknown_host_key = Some(key);
                return self.fail(format!(
                    "first connection to `{}`: confirm its key in the Daemons panel",
                    server.host
                ));
            }
            let message = format_connection_failure(transport_label, ssh_server, &e, &stderr);
            self.fail(message);
        }
    }

    fn drive(
        self: &Arc<Self>,
        mut stdin: ChildStdin,
        stdout: &mut ChildStdout,
        inbox: Receiver<ClientMessage>,
        greeted: Sender<()>,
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
            other => return Err(ClientError::Unexpected(Box::new(other))),
        }
        drop(greeted);
        thread::spawn(move || write_requests(stdin, &inbox));

        lock(&self.model).status = Status::Connected;
        self.touch(DirtyFlags::ALL);
        // The answers rebuild the workspace; panes found there are attached one by one.
        self.post(ClientMessage::ListProjects);
        self.post(ClientMessage::ListTabs);
        self.post(ClientMessage::ListPanes);
        self.post(ClientMessage::GetWorkbenchLayout);
        self.post(ClientMessage::GetTemplate {
            scope: WorkbenchScope::Global,
        });
        self.post(ClientMessage::ListCronJobs);
        self.post(ClientMessage::ListCronRuns {
            job: None,
            limit: CRON_RUNS_SHOWN,
        });
        self.post(ClientMessage::GetTimezone);

        let mut sync = Sync::default();
        loop {
            let message = read_message(&mut reader)?;
            let dirty = self.handle(&mut sync, message);
            self.touch(dirty);
        }
    }

    fn handle(&self, sync: &mut Sync, message: ServerMessage) -> DirtyFlags {
        let (cols, rows) = self.default_size;
        match message {
            ServerMessage::Projects { projects } => {
                lock(&self.model).projects = projects;
                DirtyFlags::PROJECTS.union(DirtyFlags::CHROME)
            }
            ServerMessage::ProjectCreated { project } => {
                let id = project.id;
                let apply_template = {
                    let mut model = lock(&self.model);
                    model.projects.push(project);
                    let apply = model.pending_template_for_root.take().is_some()
                        && model.global_template.is_some();
                    if !apply {
                        model.empty_project = Some(id);
                        model.active_tab = None;
                        model.focused = None;
                    }
                    apply
                };
                if apply_template {
                    self.post(ClientMessage::ApplyTemplate {
                        project: id,
                        scope: WorkbenchScope::Global,
                    });
                }
                DirtyFlags::TERMINAL
                    .union(DirtyFlags::PROJECTS)
                    .union(DirtyFlags::AGENTS)
                    .union(DirtyFlags::CHROME)
            }
            ServerMessage::Tabs { tabs } => {
                lock(&self.model).replace_tabs(tabs);
                DirtyFlags::TERMINAL
                    .union(DirtyFlags::PROJECTS)
                    .union(DirtyFlags::AGENTS)
                    .union(DirtyFlags::CHROME)
            }
            ServerMessage::Panes { panes } => {
                self.adopt_panes(sync, panes);
                DirtyFlags::TERMINAL
                    .union(DirtyFlags::PROJECTS)
                    .union(DirtyFlags::AGENTS)
                    .union(DirtyFlags::PROCESSES)
            }
            ServerMessage::PaneCreated { pane, tab } => {
                let id = pane.id;
                self.add_pane(sync, pane, cols, rows);
                let mut model = lock(&self.model);
                let tab_id = tab.id;
                model.replace_tab(tab);
                model.active_tab = Some(tab_id);
                model.focused = Some(id);
                if let Some(text) = model.pending_pastes.pop_front()
                    && let Some(pane) = model.panes.get_mut(&id)
                {
                    pane.waiting_paste = Some(text);
                }
                DirtyFlags::TERMINAL
                    .union(DirtyFlags::PROJECTS)
                    .union(DirtyFlags::AGENTS)
                    .union(DirtyFlags::PROCESSES)
            }
            ServerMessage::PaneClosed { session, tab } => {
                self.drop_pane(sync, session);
                let mut model = lock(&self.model);
                if tab.layout.is_some() {
                    model.replace_tab(tab);
                    model.repair_selection();
                } else {
                    model.remove_tab(tab.id);
                }
                DirtyFlags::TERMINAL
                    .union(DirtyFlags::PROJECTS)
                    .union(DirtyFlags::AGENTS)
                    .union(DirtyFlags::PROCESSES)
            }
            ServerMessage::TabCreated { tab } => {
                let id = tab.id;
                let project = tab.project;
                let pending = {
                    let mut model = lock(&self.model);
                    model.replace_tab(tab);
                    model.active_tab = Some(id);
                    model.focused = None;
                    model.pending_launch.take_if(|(p, _, _)| *p == project)
                };
                if let Some((_, command, cwd)) = pending {
                    let name = command
                        .as_ref()
                        .and_then(|argv| argv.first())
                        .map(|p| p.rsplit('/').next().unwrap_or(p).to_owned());
                    self.post(ClientMessage::CreatePane {
                        tab: id,
                        name,
                        cols,
                        rows,
                        placement: Placement::Beside,
                        command,
                        cwd,
                    });
                }
                DirtyFlags::TERMINAL
                    .union(DirtyFlags::PROJECTS)
                    .union(DirtyFlags::AGENTS)
                    .union(DirtyFlags::CHROME)
            }
            ServerMessage::TabUpdated { tab } => {
                let mut model = lock(&self.model);
                model.replace_tab(tab);
                model.repair_selection();
                DirtyFlags::TERMINAL
                    .union(DirtyFlags::PROJECTS)
                    .union(DirtyFlags::AGENTS)
            }
            ServerMessage::PanePinned { session, cells } => {
                if let Some(pane) = lock(&self.model).panes.get_mut(&session) {
                    pane.info.pinned_cells = cells;
                }
                DirtyFlags::TERMINAL
            }
            ServerMessage::PtyOutput { session, data, .. } => {
                if let (Some(pane), Some(processor)) = (
                    lock(&self.model).panes.get_mut(&session),
                    sync.processors.get_mut(&session),
                ) {
                    processor.advance(&mut pane.term, &data);
                }
                self.paste_waiting(session, false);
                DirtyFlags::TERMINAL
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
                self.paste_waiting(session, false);
                DirtyFlags::TERMINAL
            }
            ServerMessage::TabActivity {
                tab,
                terminals,
                processes,
            } => {
                self.confirm_or_close(CloseTarget::Tab(tab), terminals, &processes);
                DirtyFlags::CHROME
            }
            ServerMessage::PaneActivity { session, processes } => {
                self.confirm_or_close(CloseTarget::Pane(session), 1, &processes);
                DirtyFlags::CHROME
            }
            ServerMessage::TabClosed { tab } => {
                let panes = lock(&self.model).remove_tab(tab);
                for session in panes {
                    self.drop_pane(sync, session);
                    sync.closed.insert(session);
                }
                DirtyFlags::TERMINAL
                    .union(DirtyFlags::PROJECTS)
                    .union(DirtyFlags::AGENTS)
                    .union(DirtyFlags::CHROME)
            }
            ServerMessage::ProcessesSurvived { processes } => {
                lock(&self.model).notice = Some(closing::survivors(&processes));
                DirtyFlags::CHROME.union(DirtyFlags::PROCESSES)
            }
            // The shell of a closed tab ended, as it should: nothing to replace.
            ServerMessage::SessionExited { session, .. } if sync.closed.remove(&session) => {
                DirtyFlags::PROCESSES
            }
            ServerMessage::SessionExited { session, .. } => {
                // The daemon already removed the pane, and its tab if it was the last one.
                self.drop_pane(sync, session);
                self.post(ClientMessage::ListTabs);
                DirtyFlags::TERMINAL
                    .union(DirtyFlags::PROJECTS)
                    .union(DirtyFlags::AGENTS)
                    .union(DirtyFlags::PROCESSES)
            }
            ServerMessage::AgentStatus {
                session,
                agent,
                status,
            } => {
                lock(&self.model).apply_agent_status(session, agent, status);
                DirtyFlags::TERMINAL
                    .union(DirtyFlags::AGENTS)
                    .union(DirtyFlags::PROJECTS)
                    .union(DirtyFlags::PROCESSES)
            }
            ServerMessage::AgentStatusLineChanged {
                session,
                status_line,
            } => {
                lock(&self.model)
                    .status_lines
                    .insert(session, status_line);
                DirtyFlags::AGENTS
            }
            ServerMessage::AgentUsage { mut usage } => {
                usage.sort_by_key(|u| u.agent != AgentKind::Claude);
                lock(&self.model).usage = usage;
                DirtyFlags::USAGE
            }
            ServerMessage::PaneGitChanged { session, git } => {
                let mut model = lock(&self.model);
                match git {
                    Some(info) => {
                        model.pane_git.insert(session, info);
                    }
                    None => {
                        model.pane_git.remove(&session);
                    }
                }
                DirtyFlags::TERMINAL
                    .union(DirtyFlags::AGENTS)
                    .union(DirtyFlags::GIT)
            }
            ServerMessage::Worktrees { project, worktrees } => {
                let mut model = lock(&self.model);
                if let Some(selected) = model.launch_worktree.get(&project)
                    && !worktrees.iter().any(|wt| &wt.path == selected)
                {
                    model.launch_worktree.remove(&project);
                }
                model.worktrees.insert(project, worktrees);
                DirtyFlags::TERMINAL
            }
            ServerMessage::WorktreeCreated { project, worktree } => {
                {
                    let mut model = lock(&self.model);
                    model.launch_worktree.insert(project, worktree.path.clone());
                    let entry = model.worktrees.entry(project).or_default();
                    if !entry.iter().any(|wt| wt.path == worktree.path) {
                        entry.push(worktree);
                    }
                }
                self.post(ClientMessage::ListWorktrees { project });
                DirtyFlags::TERMINAL
            }
            ServerMessage::GitFetched { project, session } => {
                lock(&self.model).git_fetching = false;
                self.post(ClientMessage::GitStatus { project, session });
                DirtyFlags::GIT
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
                DirtyFlags::FILES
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
                DirtyFlags::FILES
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
                DirtyFlags::NONE
            }
            ServerMessage::FsWatching { .. } | ServerMessage::FsUnwatched { .. } => {
                DirtyFlags::NONE
            }
            ServerMessage::CronJobs { jobs } => {
                lock(&self.model).cron_jobs = jobs;
                DirtyFlags::CRON
                    .union(DirtyFlags::PROJECTS)
                    .union(DirtyFlags::PROCESSES)
            }
            ServerMessage::CronJobCreated { job } => {
                lock(&self.model).cron_jobs.push(job);
                DirtyFlags::CRON
                    .union(DirtyFlags::PROJECTS)
                    .union(DirtyFlags::PROCESSES)
            }
            ServerMessage::CronJobUpdated { job } => {
                let mut model = lock(&self.model);
                match model.cron_jobs.iter_mut().find(|j| j.id == job.id) {
                    Some(slot) => *slot = job,
                    None => model.cron_jobs.push(job),
                }
                DirtyFlags::CRON.union(DirtyFlags::PROCESSES)
            }
            ServerMessage::CronJobDeleted { job } => {
                let mut model = lock(&self.model);
                model.cron_jobs.retain(|j| j.id != job);
                let removed: Vec<CronRunId> = model
                    .cron_runs
                    .iter()
                    .filter(|r| r.job == job)
                    .map(|r| r.id)
                    .collect();
                model.cron_runs.retain(|r| r.job != job);
                for run_id in removed {
                    model.cron_artifacts.remove(&run_id);
                    model.cron_logs.remove(&run_id);
                }
                DirtyFlags::CRON
                    .union(DirtyFlags::PROJECTS)
                    .union(DirtyFlags::PROCESSES)
            }
            ServerMessage::CronRuns { runs } => {
                lock(&self.model).cron_runs = runs;
                DirtyFlags::CRON.union(DirtyFlags::PROCESSES)
            }
            ServerMessage::Timezone { name } => {
                lock(&self.model).timezone = Some(name);
                // Daily jobs may have moved.
                self.post(ClientMessage::ListCronJobs);
                DirtyFlags::CRON.union(DirtyFlags::SETTINGS)
            }
            ServerMessage::GitStatus {
                project,
                session,
                branch,
                summary,
                changes,
                truncated,
            } => {
                lock(&self.model).git = Some((
                    project,
                    session,
                    GitView::Repo {
                        branch,
                        summary: summary.map(Box::new),
                        changes,
                        truncated,
                    },
                ));
                DirtyFlags::GIT
            }
            ServerMessage::GitDiff {
                project,
                session,
                path,
                staged,
                text,
                truncated,
            } => {
                let mut model = lock(&self.model);
                // A late answer for a diff the user has since closed or replaced is dropped.
                let wanted = model.git_diff.as_ref().is_none_or(|d| {
                    d.project == project
                        && d.session == session
                        && d.path == path
                        && d.staged == staged
                });
                if wanted {
                    model.git_diff = Some(DiffView {
                        project,
                        session,
                        path,
                        staged,
                        text,
                        truncated,
                    });
                }
                DirtyFlags::GIT
            }
            // Not a failure: the panel says so instead of raising a notice every poll.
            ServerMessage::Error(ProtocolError::NotAGitRepository { .. }) => {
                let mut model = lock(&self.model);
                model.git_fetching = false;
                if let Some((project, session)) = model.git_wanted {
                    model.git = Some((project, session, GitView::NotARepository));
                }
                DirtyFlags::GIT
            }
            // The folder picker shows its own errors.
            ServerMessage::Error(e) if lock(&self.browse).is_answer(&e) => {
                self.finish_browse(Err(e.to_string()));
                DirtyFlags::NONE
            }
            ServerMessage::CommandFinished {
                run,
                exit_code,
                output,
            } => {
                lock(&self.model)
                    .command_runs
                    .finish(run, exit_code, output);
                DirtyFlags::COMMANDS
            }
            ServerMessage::Error(e) => {
                crate::daemons::log_event(&format!("rpc error: {e}"));
                let mut model = lock(&self.model);
                // It may be about the shell they wait for, and the next pane is not theirs.
                model.pending_pastes.clear();
                model.git_fetching = false;
                // Someone else closed it while the user was being asked.
                let gone = match e {
                    ProtocolError::UnknownTab { tab } => Some(CloseTarget::Tab(tab)),
                    ProtocolError::UnknownSession { session } => Some(CloseTarget::Pane(session)),
                    _ => None,
                };
                model.closing.take_if(|c| Some(c.target) == gone);
                model.notice = Some(e.to_string());
                DirtyFlags::CHROME
            }
            ServerMessage::Processes { processes } => {
                lock(&self.model).processes = processes;
                DirtyFlags::PROCESSES
            }
            ServerMessage::SessionKilled { session } => {
                self.drop_pane(sync, session);
                lock(&self.model).processes.retain(|p| p.session != session);
                sync.closed.insert(session);
                self.post(ClientMessage::ListTabs);
                DirtyFlags::TERMINAL
                    .union(DirtyFlags::PROJECTS)
                    .union(DirtyFlags::AGENTS)
                    .union(DirtyFlags::PROCESSES)
            }
            ServerMessage::CronRunKilled { run } => {
                let mut model = lock(&self.model);
                if let Some(entry) = model.cron_runs.iter_mut().find(|r| r.id == run) {
                    entry.status = trm_proto::CronRunStatus::Failed;
                    entry.summary = "killed by the user".to_owned();
                }
                DirtyFlags::PROCESSES.union(DirtyFlags::CRON)
            }
            ServerMessage::CronJobTriggered { pane, .. } => {
                self.post(ClientMessage::ListCronRuns {
                    job: None,
                    limit: CRON_RUNS_SHOWN,
                });
                if pane.is_some() {
                    self.post(ClientMessage::ListTabs);
                    self.post(ClientMessage::ListPanes);
                }
                DirtyFlags::CRON
            }
            ServerMessage::CronRunArtifacts { run, artifacts } => {
                lock(&self.model).cron_artifacts.insert(run, artifacts);
                DirtyFlags::CRON
            }
            ServerMessage::CronRunLog {
                run,
                content,
                total_size,
                ..
            } => {
                lock(&self.model)
                    .cron_logs
                    .insert(run, (content, total_size));
                DirtyFlags::CRON
            }
            ServerMessage::DirsListed {
                path,
                parent,
                entries,
            } => {
                self.finish_browse(Ok(DirListing {
                    path,
                    parent,
                    entries,
                }));
                DirtyFlags::NONE
            }
            ServerMessage::CronArtifactPathResolved { windows_path, .. } => {
                open_windows_path(&windows_path);
                DirtyFlags::NONE
            }
            ServerMessage::LaunchFailed {
                exit_code, tail, ..
            } => {
                let code = exit_code.map_or_else(|| "signal".to_owned(), |c| format!("exit {c}"));
                let last = tail
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("command failed")
                    .trim();
                let message = if crate::cron::is_cli_missing(exit_code, last) {
                    format!("CLI not installed on this daemon: {last}")
                } else {
                    format!("Launch failed ({code}): {last}")
                };
                crate::daemons::log_event(&message);
                lock(&self.model).notice = Some(message);
                DirtyFlags::CHROME
            }
            ServerMessage::WindowsPathResolved { linux_path } => {
                let name = wsl_path::folder_name(&linux_path);
                let mut dirty = DirtyFlags::NONE;
                if wsl_path::is_windows_drive_mount(&linux_path) {
                    lock(&self.model).notice = Some(wsl_path::DRIVE_MOUNT_NOTICE.to_owned());
                    dirty = DirtyFlags::CHROME;
                }
                self.post(ClientMessage::CreateProject {
                    name,
                    root: linux_path,
                });
                dirty
            }
            ServerMessage::WorkbenchLayout { json } => {
                lock(&self.model).workbench_global = Some(json);
                DirtyFlags::CHROME.union(DirtyFlags::SETTINGS)
            }
            ServerMessage::ProjectClosed { project } => {
                lock(&self.model).purge_project(project, false);
                DirtyFlags::ALL
            }
            ServerMessage::ProjectRemoved { project } => {
                lock(&self.model).purge_project(project, true);
                DirtyFlags::ALL
            }
            ServerMessage::ProjectFolderDeleted { .. } => {
                lock(&self.model).notice = Some("Project folder moved to trash.".to_owned());
                DirtyFlags::CHROME
            }
            ServerMessage::TemplateSaved { scope, template } => {
                let mut model = lock(&self.model);
                if scope == WorkbenchScope::Global {
                    model.global_template = Some(template);
                }
                model.notice = Some("Saved workspace template.".to_owned());
                DirtyFlags::CHROME
                    .union(DirtyFlags::PROJECTS)
                    .union(DirtyFlags::SETTINGS)
            }
            ServerMessage::Template { scope, template } => {
                if scope == WorkbenchScope::Global {
                    lock(&self.model).global_template = template;
                }
                DirtyFlags::PROJECTS.union(DirtyFlags::SETTINGS)
            }
            ServerMessage::TemplateApplied { tabs, panes, .. } => {
                let first_tab = tabs.first().map(|t| t.id);
                {
                    let mut model = lock(&self.model);
                    model.tabs.extend(tabs);
                    if let Some(tab) = first_tab {
                        model.active_tab = Some(tab);
                    }
                    model.notice = Some("Applied workspace template.".to_owned());
                }
                for pane in panes {
                    self.add_pane(sync, pane, self.default_size.0, self.default_size.1);
                }
                DirtyFlags::ALL
            }
            ServerMessage::AgentModels { agent, models } => {
                let mut model = lock(&self.model);
                model.agent_models_loading.remove(&agent);
                model.agent_models.insert(agent, models);
                DirtyFlags::CRON
            }
            ServerMessage::Hello { .. }
            | ServerMessage::Pong { .. }
            | ServerMessage::Attached { .. }
            // Only the `trm` CLI and mobile web bridge ask for these messages.
            | ServerMessage::ScreenText { .. }
            | ServerMessage::AgentFeedSubscribed { .. }
            | ServerMessage::AgentFeedUnsubscribed
            | ServerMessage::PromptSent { .. }
            | ServerMessage::AgentLaunched { .. }
            | ServerMessage::AgentStopped { .. }
            | ServerMessage::AgentTranscript { .. }
            | ServerMessage::ApprovalChanged { .. }
            | ServerMessage::ApprovalResponded { .. } => DirtyFlags::NONE,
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
        lock(&self.model).drop_pane_state(session);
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
            let mut model = lock(&self.model);
            // Never auto-create a "default" project on startup; if an existing project has no
            // tabs yet, remember it as the active empty project.
            if model.tabs.is_empty()
                && let Some(project) = model.projects.first().map(|p| p.id)
            {
                model.empty_project = Some(project);
            }
        } else if !known.is_empty() {
            sync.bootstrapped = true;
        }
        lock(&self.model).repair_selection();
    }
}

/// What the reader thread tracks besides the shared model.
#[derive(Default)]
struct Sync {
    processors: HashMap<SessionId, Processor>,
    attached: HashSet<SessionId>,
    /// Panes of closed tabs whose shells have not reported their end yet.
    closed: HashSet<SessionId>,
    bootstrapped: bool,
}

fn read_message(reader: &mut impl std::io::Read) -> Result<ServerMessage, ClientError> {
    read_frame::<ServerMessage, _>(reader)?.ok_or(ClientError::Closed)
}

fn format_connection_failure(
    transport_label: &str,
    ssh_server: Option<&SshServer>,
    err: &ClientError,
    stderr: &str,
) -> String {
    if let ClientError::Daemon(ProtocolError::VersionMismatch { server, client }) = err {
        let target = ssh_server.map_or("local WSL", |server| &server.host);
        return format!(
            "protocol version mismatch on {target} (daemon v{server}, UI v{client}); upgrade the matching binary on this node"
        );
    }
    if stderr.is_empty() {
        return err.to_string();
    }
    if let Some(server) = ssh_server
        && let Some(hint) = SshFailureKind::classify(stderr).hint(server)
    {
        return format!("{hint} ({transport_label}: {stderr})");
    }
    format!("{err} ({transport_label}: {stderr})")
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

/// Opens a Windows path (file in its default app or directory in Explorer) without a console window.
fn open_windows_path(windows_path: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("explorer.exe")
            .arg(windows_path)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = windows_path;
    }
}

/// A connected handle whose daemon side is played by the test.
#[cfg(test)]
pub struct TestDaemon {
    shared: Arc<Shared>,
    inbox: Receiver<ClientMessage>,
}

#[cfg(test)]
impl TestDaemon {
    pub fn new() -> Self {
        let (requests, inbox) = sync_channel(REQUEST_QUEUE);
        let shared = Arc::new(Shared {
            model: Mutex::new(Model::new()),
            dirty: DirtySignal::new(DirtyFlags::NONE),
            browse: Mutex::default(),
            browse_signal: DirtySignal::new(DirtyFlags::NONE),
            requests: Mutex::new(Some(requests)),
            killer: Mutex::default(),
            default_size: (80, 24),
        });
        Self { shared, inbox }
    }

    pub fn handle(&self) -> Handle {
        Handle {
            shared: Arc::clone(&self.shared),
        }
    }

    pub fn next_request(&self) -> Option<ClientMessage> {
        self.inbox.try_recv().ok()
    }

    pub fn answer(&self, message: ServerMessage) {
        self.shared.handle(&mut Sync::default(), message);
    }

    /// Shows `data` in a pane as if its program had written it.
    pub fn print(&self, session: SessionId, data: &[u8]) {
        let mut sync = Sync::default();
        sync.processors.entry(session).or_default();
        let data = data.to_vec();
        let message = ServerMessage::PtyOutput {
            session,
            seq: 1,
            data,
        };
        let dirty = self.shared.handle(&mut sync, message);
        self.shared.touch(dirty);
    }
}

#[cfg(all(test, windows))]
mod connection_tests {
    use std::{process::Command, time::Instant};

    use super::*;

    /// Talks to `program`, which never greets. Returns the handle and the worker thread.
    fn silent_daemon(
        program: &str,
        args: &[&str],
        limit: Duration,
    ) -> Result<(Handle, thread::JoinHandle<()>), TransportError> {
        let mut silent = Command::new(program);
        silent.args(args);
        let transport = StdioTransport::spawn_for_test(silent)?;
        let (requests, inbox) = sync_channel(REQUEST_QUEUE);
        let handle = Handle::disconnected_for_test();
        *lock(&handle.shared.requests) = Some(requests);
        let shared = Arc::clone(&handle.shared);
        let worker = thread::spawn(move || shared.talk(transport, "wsl", None, inbox, limit));
        Ok((handle, worker))
    }

    fn soon(happened: impl Fn() -> bool) -> bool {
        let started = Instant::now();
        while !happened() && started.elapsed() < Duration::from_secs(10) {
            thread::sleep(Duration::from_millis(20));
        }
        happened()
    }

    #[test]
    fn a_daemon_that_never_greets_is_reported_instead_of_waited_for() -> Result<(), TransportError> {
        // The helper that `cmd.exe` starts outlives it and keeps the pipes open.
        let helper = ["/d", "/c", "waitfor.exe /t 15 TrmTestHelper"];
        let (handle, _worker) = silent_daemon("cmd.exe", &helper, Duration::from_secs(1))?;
        assert!(soon(|| handle.read(|m| matches!(
            &m.status,
            Status::Failed(why) if why.contains("did not answer in 1 seconds")
        ))));
        Ok(())
    }

    #[test]
    fn disconnecting_ends_a_connection_that_hangs() -> Result<(), TransportError> {
        let args = ["/t", "60", "TrmTestSilent"];
        let (handle, worker) = silent_daemon("waitfor.exe", &args, Duration::from_secs(60))?;
        thread::sleep(Duration::from_millis(200));
        assert!(!worker.is_finished());
        handle.disconnect();
        assert!(soon(|| worker.is_finished()));
        Ok(())
    }
}

#[cfg(test)]
mod browse_tests {
    use super::*;

    fn listing(path: &str) -> DirListing {
        DirListing {
            path: path.to_owned(),
            parent: None,
            entries: Vec::new(),
        }
    }

    #[test]
    fn only_the_newest_request_is_answered() {
        let mut browse = DirBrowse::default();
        browse.begin(None);
        browse.begin(Some("/b".to_owned()));
        assert!(!browse.finish(Ok(listing("/a"))));
        assert_eq!(browse.result, None);
        assert!(browse.finish(Ok(listing("/b"))));
        assert_eq!(browse.result, Some(Ok(listing("/b"))));
    }

    #[test]
    fn errors_of_other_requests_are_not_taken_and_a_lost_connection_ends_the_wait() {
        let mut browse = DirBrowse::default();
        let error = |path: &str| ProtocolError::FsNotFound {
            path: path.to_owned(),
        };
        assert!(!browse.is_answer(&error("/b")));
        browse.begin(Some("/b".to_owned()));
        assert!(!browse.is_answer(&error("src")));
        assert!(browse.is_answer(&error("/b")));
        browse.abort("gone");
        assert_eq!(browse.result, Some(Err("gone".to_owned())));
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

#[cfg(test)]
mod tab_tests {
    use super::*;

    const P: ProjectId = ProjectId(1);
    const Q: ProjectId = ProjectId(2);

    /// Tabs 1, 2 and 3 of project P and tab 9 of project Q, each with one pane.
    fn model(active: u64) -> Model {
        let tabs = [(1, P), (9, Q), (2, P), (3, P)].map(|(id, project)| TabInfo {
            id: TabId(id),
            project,
            title: format!("tab {id}"),
            layout: Some(Layout::Pane(SessionId(id * 10))),
        });
        let panes = tabs.iter().map(|tab| {
            let id = SessionId(tab.id.0 * 10);
            let info = PaneInfo {
                id,
                tab: tab.id,
                name: String::new(),
                running: true,
                pinned_cells: None,
            };
            (id, PaneView::new(info, 80, 24))
        });
        Model {
            panes: panes.collect(),
            tabs: tabs.to_vec(),
            active_tab: Some(TabId(active)),
            ..Model::new()
        }
    }

    #[test]
    fn a_project_shows_every_agent_and_its_status_by_urgency() {
        let mut m = model(1);
        assert!(m.project_agents(P).is_empty());
        m.agents = HashMap::from([
            (SessionId(10), (AgentKind::Claude, AgentStatus::Working)),
            (
                SessionId(20),
                (AgentKind::Agy, AgentStatus::WaitingApproval),
            ),
            (SessionId(30), (AgentKind::Claude, AgentStatus::Working)),
            (SessionId(90), (AgentKind::Claude, AgentStatus::Idle)),
        ]);
        assert_eq!(
            m.project_agents(P),
            [
                (AgentKind::Agy, AgentStatus::WaitingApproval),
                (AgentKind::Claude, AgentStatus::Working),
                (AgentKind::Claude, AgentStatus::Working),
            ]
        );
        assert_eq!(
            m.project_agents(Q),
            [(AgentKind::Claude, AgentStatus::Idle)]
        );
    }

    #[test]
    fn a_project_shows_each_state_of_its_own_agents_once_by_urgency() {
        let mut m = model(1);
        assert!(m.project_states(P).is_empty());
        m.agents = HashMap::from([
            (SessionId(10), (AgentKind::Claude, AgentStatus::Working)),
            (
                SessionId(20),
                (AgentKind::Agy, AgentStatus::WaitingApproval),
            ),
            (SessionId(30), (AgentKind::Claude, AgentStatus::Working)),
            (SessionId(90), (AgentKind::Claude, AgentStatus::Idle)),
        ]);
        assert_eq!(
            m.project_states(P),
            [AgentStatus::WaitingApproval, AgentStatus::Working]
        );
        assert_eq!(m.project_states(Q), [AgentStatus::Idle]);
    }

    #[test]
    fn closing_the_active_tab_shows_its_neighbour_in_the_same_project() {
        let mut m = model(2);
        assert_eq!(m.remove_tab(TabId(2)), [SessionId(20)]);
        assert_eq!(m.active_tab, Some(TabId(3)));
        assert_eq!(m.focused, Some(SessionId(30)));
        m.remove_tab(TabId(3));
        assert_eq!(m.active_tab, Some(TabId(1)), "the last tab falls back");
    }

    /// What happens after Ctrl+D in the last pane: the daemon's next list lacks the tab.
    #[test]
    fn a_tab_that_vanishes_from_the_list_is_replaced_like_a_closed_one() {
        let without = |m: &Model, gone: u64| -> Vec<TabInfo> {
            m.tabs.iter().filter(|t| t.id.0 != gone).cloned().collect()
        };
        let mut m = model(2);
        m.replace_tabs(without(&m, 2));
        assert_eq!(m.active_tab, Some(TabId(3)));

        let mut m = model(9);
        m.replace_tabs(without(&m, 9));
        assert_eq!((m.active_tab, m.active_project()), (None, Some(Q)));
    }

    #[test]
    fn selected_text_is_returned_and_a_plain_click_selects_nothing() {
        let (requests, _inbox) = sync_channel(REQUEST_QUEUE);
        let mut m = model(1);
        let id = SessionId(10);
        if let Some(pane) = m.panes.get_mut(&id) {
            let mut processor: Processor = Processor::default();
            processor.advance(&mut pane.term, b"one two\r\nthree");
        }
        let handle = Handle {
            shared: Arc::new(Shared {
                model: Mutex::new(m),
                dirty: DirtySignal::new(DirtyFlags::NONE),
                browse: Mutex::default(),
                browse_signal: DirtySignal::new(DirtyFlags::NONE),
                requests: Mutex::new(Some(requests)),
                killer: Mutex::default(),
                default_size: (80, 24),
            }),
        };
        let spot = |col, row, right_half| GridSpot {
            col,
            row,
            right_half,
        };

        handle.start_selection(id, SelectionType::Simple, spot(4, 0, false));
        handle.extend_selection(id, spot(2, 1, true));
        assert_eq!(handle.finish_selection(id).as_deref(), Some("two\nthr"));

        // A double click takes the word under the pointer.
        handle.start_selection(id, SelectionType::Semantic, spot(5, 0, false));
        assert_eq!(handle.finish_selection(id).as_deref(), Some("two"));

        handle.start_selection(id, SelectionType::Simple, spot(4, 0, false));
        assert_eq!(handle.finish_selection(id), None);
        assert!(handle.read(|m| m.panes[&id].term.selection.is_none()));
    }

    #[test]
    fn scroll_pane_scrolls_history_supports_selection_and_snaps_on_input() {
        let (requests, inbox) = sync_channel(REQUEST_QUEUE);
        let mut m = model(1);
        let id = SessionId(10);
        if let Some(pane) = m.panes.get_mut(&id) {
            let mut processor: Processor = Processor::default();
            for i in 0..30 {
                let line = format!("line {i:02}\r\n");
                processor.advance(&mut pane.term, line.as_bytes());
            }
        }
        let handle = Handle {
            shared: Arc::new(Shared {
                model: Mutex::new(m),
                dirty: DirtySignal::new(DirtyFlags::NONE),
                browse: Mutex::default(),
                browse_signal: DirtySignal::new(DirtyFlags::NONE),
                requests: Mutex::new(Some(requests)),
                killer: Mutex::default(),
                default_size: (80, 24),
            }),
        };

        handle.scroll_pane(id, 3, None, MouseModifiers::default());
        assert_eq!(handle.read(|m| m.panes[&id].term.grid().display_offset()), 3);

        // Selecting row 0 while scrolled up by 3 hits scrollback line 04 (30 lines + trailing newline -> top was 07).
        let expected_top = handle.read(|m| {
            use alacritty_terminal::index::Line;
            let grid = m.panes[&id].term.grid();
            let line = Line(-3);
            (0..7)
                .map(|c| grid[Point::new(line, Column(c))].c)
                .collect::<String>()
        });
        handle.start_selection(
            id,
            SelectionType::Simple,
            GridSpot {
                col: 0,
                row: 0,
                right_half: false,
            },
        );
        handle.extend_selection(
            id,
            GridSpot {
                col: 6,
                row: 0,
                right_half: true,
            },
        );
        assert_eq!(
            handle.finish_selection(id).as_deref(),
            Some(expected_top.as_str())
        );

        // Typing snaps back to the live bottom.
        handle.send_input(id, b"a".to_vec());
        assert_eq!(handle.read(|m| m.panes[&id].term.grid().display_offset()), 0);
        assert!(matches!(
            inbox.try_recv(),
            Ok(ClientMessage::PtyInput { session, data }) if session == id && data == b"a"
        ));
    }

    #[test]
    fn scroll_pane_forwards_mouse_wheel_and_alternate_scroll_unless_shift_held() {
        let (requests, inbox) = sync_channel(REQUEST_QUEUE);
        let mut m = model(1);
        let id = SessionId(10);
        if let Some(pane) = m.panes.get_mut(&id) {
            let mut processor: Processor = Processor::default();
            for i in 0..30 {
                processor.advance(&mut pane.term, format!("line {i:02}\r\n").as_bytes());
            }
            processor.advance(&mut pane.term, b"\x1b[?1000h\x1b[?1006h");
        }
        let handle = Handle {
            shared: Arc::new(Shared {
                model: Mutex::new(m),
                dirty: DirtySignal::new(DirtyFlags::NONE),
                browse: Mutex::default(),
                browse_signal: DirtySignal::new(DirtyFlags::NONE),
                requests: Mutex::new(Some(requests)),
                killer: Mutex::default(),
                default_size: (80, 24),
            }),
        };

        let at = Some(GridSpot {
            col: 4,
            row: 2,
            right_half: false,
        });
        handle.scroll_pane(id, 2, at, MouseModifiers::default());
        assert_eq!(handle.read(|m| m.panes[&id].term.grid().display_offset()), 0);
        assert!(matches!(
            inbox.try_recv(),
            Ok(ClientMessage::PtyInput { session, data })
                if session == id && data == b"\x1b[<64;5;3M\x1b[<64;5;3M"
        ));

        // Shift overrides mouse mode and scrolls local history.
        handle.scroll_pane(
            id,
            2,
            at,
            MouseModifiers {
                shift: true,
                ..Default::default()
            },
        );
        assert_eq!(handle.read(|m| m.panes[&id].term.grid().display_offset()), 2);
        assert!(inbox.try_recv().is_err());

        // Disable mouse mode, enable alt-screen + alternate scroll.
        {
            let mut guard = lock(&handle.shared.model);
            if let Some(pane) = guard.panes.get_mut(&id) {
                pane.term.scroll_display(Scroll::Bottom);
                let mut processor: Processor = Processor::default();
                processor.advance(&mut pane.term, b"\x1b[?1000l\x1b[?1049h\x1b[?1007h");
            }
        }
        handle.scroll_pane(id, -1, None, MouseModifiers::default());
        assert!(matches!(
            inbox.try_recv(),
            Ok(ClientMessage::PtyInput { session, data }) if session == id && data == b"\x1b[B"
        ));
    }

    #[test]
    fn mouse_steps_reach_a_program_that_tracks_the_mouse() {
        let handle = Handle::disconnected_for_test();
        let (requests, inbox) = sync_channel(REQUEST_QUEUE);
        *lock(&handle.shared.requests) = Some(requests);
        *lock(&handle.shared.model) = model(1);
        let id = SessionId(10);
        let feed = |bytes: &[u8]| {
            if let Some(pane) = lock(&handle.shared.model).panes.get_mut(&id) {
                let mut processor: Processor = Processor::default();
                processor.advance(&mut pane.term, bytes);
            }
        };
        let send = |step| {
            let spot = GridSpot {
                col: 4,
                row: 2,
                right_half: false,
            };
            handle.report_mouse(id, step, spot, MouseModifiers::default());
            match inbox.try_recv() {
                Ok(ClientMessage::PtyInput { data, .. }) => data,
                _ => Vec::new(),
            }
        };

        assert!(!handle.tracks_mouse(id));
        assert_eq!(send(MouseStep::Press), b"");

        // Clicks only: the program did not ask for the drag.
        feed(b"\x1b[?1000h");
        assert!(handle.tracks_mouse(id));
        assert_eq!(send(MouseStep::Press), b"\x1b[M %#");
        assert_eq!(send(MouseStep::Drag), b"");
        assert_eq!(send(MouseStep::Release), b"\x1b[M#%#");

        feed(b"\x1b[?1002h\x1b[?1006h");
        assert_eq!(send(MouseStep::Press), b"\x1b[<0;5;3M");
        assert_eq!(send(MouseStep::Drag), b"\x1b[<32;5;3M");
        assert_eq!(send(MouseStep::Release), b"\x1b[<0;5;3m");
    }

    #[test]
    fn only_the_focused_pane_can_copy_to_the_clipboard() {
        let handle = Handle::disconnected_for_test();
        *lock(&handle.shared.model) = model(1);
        let copy = |id| {
            if let Some(pane) = lock(&handle.shared.model).panes.get_mut(&SessionId(id)) {
                let mut processor: Processor = Processor::default();
                processor.advance(&mut pane.term, b"\x1b]52;c;aG9sYQ==\x07");
            }
        };
        lock(&handle.shared.model).focused = Some(SessionId(10));
        copy(10);
        assert_eq!(handle.take_copied().as_deref(), Some("hola"));
        assert_eq!(handle.take_copied(), None, "it is copied once");

        copy(20);
        assert_eq!(handle.take_copied(), None);
        lock(&handle.shared.model).focused = Some(SessionId(20));
        assert_eq!(handle.take_copied(), None, "focusing later does not copy it");
    }

    #[test]
    fn closing_another_tab_keeps_the_active_one() {
        let mut m = model(2);
        m.remove_tab(TabId(1));
        assert_eq!(m.active_tab, Some(TabId(2)));
    }

    #[test]
    fn a_project_without_tabs_stays_selected() {
        let mut m = model(9);
        m.remove_tab(TabId(9));
        assert_eq!((m.active_tab, m.active_project()), (None, Some(Q)));
        assert!(m.visible_tabs().is_empty());

        // The periodic refresh must not jump to another project either.
        m.repair_selection();
        assert_eq!((m.active_tab, m.active_project()), (None, Some(Q)));

        // A tab opened in it by a job or by `+` is shown.
        m.tabs.push(TabInfo {
            id: TabId(10),
            project: Q,
            title: "new".to_owned(),
            layout: None,
        });
        m.repair_selection();
        assert_eq!(m.active_tab, Some(TabId(10)));
    }

    #[test]
    fn dirty_signal_coalesces_flags_and_wakes_across_threads() {
        let signal = Arc::new(DirtySignal::new(DirtyFlags::NONE));
        signal.mark(DirtyFlags::TERMINAL);
        signal.mark(DirtyFlags::GIT);

        // Pre-marked flags resolve immediately and coalesce into a single bitmask.
        let mut pinned = std::pin::pin!(signal.wait());
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        assert_eq!(
            pinned.as_mut().poll(&mut cx),
            Poll::Ready(DirtyFlags::TERMINAL.union(DirtyFlags::GIT))
        );

        // Calling wait when clean parks until another OS thread calls mark().
        let signal_bg = Arc::clone(&signal);
        let t0 = std::time::Instant::now();
        let producer = thread::spawn(move || {
            thread::sleep(std::time::Duration::from_millis(5));
            signal_bg.mark(DirtyFlags::TERMINAL);
        });

        let notified = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        struct CondWaker(Arc<(Mutex<bool>, std::sync::Condvar)>);
        impl std::task::Wake for CondWaker {
            fn wake(self: Arc<Self>) {
                *lock(&self.0.0) = true;
                self.0.1.notify_one();
            }
        }
        let cond_waker = std::task::Waker::from(Arc::new(CondWaker(Arc::clone(&notified))));
        let mut wait_cx = std::task::Context::from_waker(&cond_waker);
        let mut fut = std::pin::pin!(signal.wait());
        let first = fut.as_mut().poll(&mut wait_cx);
        let flags = match first {
            Poll::Ready(flags) => flags,
            Poll::Pending => {
                let mut ready = lock(&notified.0);
                while !*ready {
                    ready = notified
                        .1
                        .wait(ready)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                match fut.as_mut().poll(&mut wait_cx) {
                    Poll::Ready(flags) => flags,
                    Poll::Pending => panic!("signal woke without setting flags"),
                }
            }
        };
        assert_eq!(flags, DirtyFlags::TERMINAL);
        assert!(t0.elapsed() < std::time::Duration::from_secs(1));
        assert!(producer.join().is_ok());
    }

    #[test]
    fn purging_a_project_clears_polled_git_and_fs_state() {
        let mut m = model(1);
        m.projects.push(ProjectInfo {
            id: P,
            name: "p".to_owned(),
            root: "/p".to_owned(),
        });
        m.git_wanted = Some((P, None));
        m.git = Some((P, None, GitView::NotARepository));
        m.git_diff = Some(DiffView {
            project: P,
            session: None,
            path: "a".to_owned(),
            staged: false,
            text: String::new(),
            truncated: false,
        });
        m.fs_opened.insert(P);
        m.pending_launch = Some((P, Some(vec!["claude".to_owned()]), None));

        m.purge_project(P, true);

        assert!(m.projects.is_empty());
        assert_eq!(m.git_wanted, None);
        assert!(m.git.is_none());
        assert!(m.git_diff.is_none());
        assert!(!m.fs_opened.contains(&P));
        assert!(m.pending_launch.is_none());
    }

    #[test]
    fn kill_session_drops_pane_updates_tabs_and_skips_subsequent_pty_input() {
        let (requests, inbox) = sync_channel(REQUEST_QUEUE);
        let mut m = model(1);
        let killed = SessionId(10);
        let survivor = SessionId(11);
        m.tabs[0].layout = Some(Layout::Split {
            axis: trm_proto::SplitAxis::Vertical,
            ratio: 500,
            first: Box::new(Layout::Pane(killed)),
            second: Box::new(Layout::Pane(survivor)),
        });
        m.panes.insert(
            survivor,
            PaneView::new(
                PaneInfo {
                    id: survivor,
                    tab: TabId(1),
                    name: "s11".to_owned(),
                    running: true,
                    pinned_cells: None,
                },
                80,
                24,
            ),
        );
        m.agents
            .insert(killed, (trm_proto::AgentKind::Claude, trm_proto::AgentStatus::Working));
        m.focused = Some(killed);

        let handle = Handle {
            shared: Arc::new(Shared {
                model: Mutex::new(m),
                dirty: DirtySignal::new(DirtyFlags::NONE),
                browse: Mutex::default(),
                browse_signal: DirtySignal::new(DirtyFlags::NONE),
                requests: Mutex::new(Some(requests)),
                killer: Mutex::default(),
                default_size: (80, 24),
            }),
        };

        handle.kill_session(killed);

        // Immediately removed from panes, agents, and tab layout; focus moves to survivor.
        handle.read(|m| {
            assert!(!m.panes.contains_key(&killed));
            assert!(!m.agents.contains_key(&killed));
            assert_eq!(m.focused, Some(survivor));
            assert_eq!(
                m.tabs[0].layout,
                Some(Layout::Pane(survivor))
            );
        });

        // Subsequent input to the killed session must not be posted to the daemon.
        handle.send_input(killed, b"abc".to_vec());
        let mut messages = Vec::new();
        while let Ok(msg) = inbox.try_recv() {
            messages.push(msg);
        }
        assert!(matches!(
            messages.as_slice(),
            [
                ClientMessage::KillSession { session },
                ClientMessage::ListProcesses,
            ] if *session == killed
        ));
    }

    #[test]
    fn turn_end_stays_done_until_acknowledged_and_exit_clears() {
        let mut m = Model::new_for_test();
        let pane = SessionId(7);
        let agent = AgentKind::Claude;

        // Initial Idle stays Idle.
        m.apply_agent_status(pane, agent, AgentStatus::Idle);
        assert_eq!(m.agents.get(&pane), Some(&(agent, AgentStatus::Idle)));

        // Working -> Idle promotes to Done (even if focused).
        m.focused = Some(pane);
        m.apply_agent_status(pane, agent, AgentStatus::Working);
        assert_eq!(m.agents.get(&pane), Some(&(agent, AgentStatus::Working)));
        m.apply_agent_status(pane, agent, AgentStatus::Idle);
        assert_eq!(m.agents.get(&pane), Some(&(agent, AgentStatus::Done)));

        // Replayed Idle keeps Done until acknowledged.
        m.apply_agent_status(pane, agent, AgentStatus::Idle);
        assert_eq!(m.agents.get(&pane), Some(&(agent, AgentStatus::Done)));

        // Acknowledging an unseen turn drops it back to Idle (agent still running).
        assert!(m.acknowledge_agent(pane));
        assert_eq!(m.agents.get(&pane), Some(&(agent, AgentStatus::Idle)));
        assert!(!m.acknowledge_agent(pane));

        // WaitingSubagents -> Idle also promotes to Done.
        m.apply_agent_status(pane, agent, AgentStatus::WaitingSubagents);
        m.apply_agent_status(pane, agent, AgentStatus::Idle);
        assert_eq!(m.agents.get(&pane), Some(&(agent, AgentStatus::Done)));

        // Shells in the background are not a finished turn until they end.
        m.apply_agent_status(pane, agent, AgentStatus::Working);
        m.apply_agent_status(pane, agent, AgentStatus::WaitingShells);
        assert_eq!(
            m.agents.get(&pane),
            Some(&(agent, AgentStatus::WaitingShells))
        );
        assert!(!m.acknowledge_agent(pane));
        m.apply_agent_status(pane, agent, AgentStatus::Idle);
        assert_eq!(m.agents.get(&pane), Some(&(agent, AgentStatus::Done)));

        // A new turn clears unseen Done straight to Working.
        m.apply_agent_status(pane, agent, AgentStatus::Working);
        assert_eq!(m.agents.get(&pane), Some(&(agent, AgentStatus::Working)));
        assert!(!m.unseen_turns.contains(&pane));

        // Daemon-sent Done (agent process exited) is removed when acknowledged.
        m.apply_agent_status(pane, agent, AgentStatus::Done);
        assert_eq!(m.agents.get(&pane), Some(&(agent, AgentStatus::Done)));
        assert!(m.acknowledge_agent(pane));
        assert!(!m.agents.contains_key(&pane));
    }

    #[test]
    fn format_connection_failure_explains_version_mismatch_and_ssh_hints() {
        let mismatch = ClientError::Daemon(ProtocolError::VersionMismatch {
            server: 10,
            client: 12,
        });
        let mut server = SshServer {
            host: "prod-box".to_owned(),
            user: Some("ana".to_owned()),
            port: None,
            auth: SshAuth::Key { via_wsl: false },
        };
        let msg = format_connection_failure("ssh", Some(&server), &mismatch, "");
        assert!(msg.contains("prod-box"));
        assert!(msg.contains("daemon v10"));
        assert!(msg.contains("UI v12"));

        let closed = ClientError::Closed;
        let host_key_msg = format_connection_failure(
            "ssh",
            Some(&server),
            &closed,
            "Host key verification failed.",
        );
        assert!(host_key_msg.contains("ssh prod-box"));
        assert!(host_key_msg.contains("Host key verification failed."));

        let auth_msg = format_connection_failure(
            "ssh",
            Some(&server),
            &closed,
            "Permission denied (publickey).",
        );
        assert!(auth_msg.contains("ssh-agent"));

        server.auth = SshAuth::Password;
        let auth_msg = format_connection_failure(
            "ssh",
            Some(&server),
            &closed,
            "ana@prod-box: Permission denied (publickey,password).",
        );
        assert!(auth_msg.contains("user and password"));
    }
}
