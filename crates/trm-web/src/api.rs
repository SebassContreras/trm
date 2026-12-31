//! HTTP and SSE JSON DTOs backed directly by `trm-proto` types.

use serde::{Deserialize, Serialize};
use trm_proto::{
    AgentCronCommand, AgentKind, AgentModelInfo, AgentStatus, AgentStatusLine, AgentUsage,
    ApprovalKind, ApprovalOption, ChatEntry, ChatRole, CronCommand, CronJobInfo, CronMode,
    CronPermission, CronRunInfo, CronRunStatus, GitChange, GitChangeKind, PaneGitInfo, PaneInfo,
    PendingApproval, ProcessInfo, ProcessState, ProjectInfo, TabInfo, UsageGroup, UsageWindow,
    UsageWindowKind,
};

/// Canonical string identifier for a `trm_proto::AgentKind`, delegating to `AgentKind::name`.
pub fn agent_kind_str(kind: AgentKind) -> &'static str {
    kind.name()
}

/// Canonical kebab-case identifier for a `trm_proto::AgentStatus`.
///
/// Matches exhaustively so adding a variant to `trm-proto` triggers a compile error here.
pub fn agent_status_str(status: AgentStatus) -> &'static str {
    match status {
        AgentStatus::Idle => "idle",
        AgentStatus::WaitingSubagents => "waiting-subagents",
        AgentStatus::WaitingShells => "waiting-shells",
        AgentStatus::Working => "working",
        AgentStatus::WaitingApproval => "waiting-approval",
        AgentStatus::RateLimited => "rate-limited",
        AgentStatus::Done => "done",
    }
}

/// All `AgentKind` values in wire order, for TypeScript union generation.
pub const ALL_AGENT_KINDS: &[AgentKind] = &[AgentKind::Claude, AgentKind::Agy, AgentKind::Opencode];

/// All `AgentStatus` values in urgency order, for TypeScript union generation.
pub const ALL_AGENT_STATUSES: &[AgentStatus] = &[
    AgentStatus::Idle,
    AgentStatus::WaitingSubagents,
    AgentStatus::WaitingShells,
    AgentStatus::Working,
    AgentStatus::WaitingApproval,
    AgentStatus::RateLimited,
    AgentStatus::Done,
];

/// Returns whether transitioning from `prev` to `next` should raise an in-app `done` alert.
///
/// `WaitingShells` and `WaitingSubagents` are intentionally excluded from `done`: the agent is
/// still waiting for background work to complete.
pub fn is_done_transition(prev: Option<AgentStatus>, next: AgentStatus) -> bool {
    let was_active = matches!(
        prev,
        Some(
            AgentStatus::Working
                | AgentStatus::WaitingSubagents
                | AgentStatus::WaitingShells
                | AgentStatus::WaitingApproval
                | AgentStatus::RateLimited
        )
    );
    was_active && matches!(next, AgentStatus::Idle | AgentStatus::Done)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectDto {
    pub id: u64,
    pub name: String,
    pub root: String,
}

impl From<&ProjectInfo> for ProjectDto {
    fn from(p: &ProjectInfo) -> Self {
        Self {
            id: p.id.0,
            name: p.name.clone(),
            root: p.root.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabDto {
    pub id: u64,
    pub project: u64,
    pub title: String,
}

impl From<&TabInfo> for TabDto {
    fn from(t: &TabInfo) -> Self {
        Self {
            id: t.id.0,
            project: t.project.0,
            title: t.title.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusLineDto {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub cycle_mode: Option<String>,
}

impl From<&AgentStatusLine> for StatusLineDto {
    fn from(s: &AgentStatusLine) -> Self {
        Self {
            model: s.model.clone(),
            effort: s.effort.clone(),
            cycle_mode: s.cycle_mode.clone(),
        }
    }
}

/// Canonical string identifier for a `trm_proto::ApprovalKind`.
pub fn approval_kind_str(kind: ApprovalKind) -> &'static str {
    match kind {
        ApprovalKind::Permission => "permission",
        ApprovalKind::Question => "question",
    }
}

/// All `ApprovalKind` values for TypeScript union generation.
pub const ALL_APPROVAL_KINDS: &[ApprovalKind] =
    &[ApprovalKind::Permission, ApprovalKind::Question];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalOptionDto {
    pub index: u8,
    pub label: String,
    pub description: Option<String>,
    pub accepts_text: bool,
}

impl From<&ApprovalOption> for ApprovalOptionDto {
    fn from(o: &ApprovalOption) -> Self {
        Self {
            index: o.index,
            label: o.label.clone(),
            description: o.description.clone(),
            accepts_text: o.accepts_text,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingApprovalDto {
    pub session: u64,
    pub agent: String,
    pub kind: String,
    pub fingerprint: String,
    pub title: String,
    pub body: Option<String>,
    pub options: Vec<ApprovalOptionDto>,
}

impl From<&PendingApproval> for PendingApprovalDto {
    fn from(a: &PendingApproval) -> Self {
        Self {
            session: a.session.0,
            agent: agent_kind_str(a.agent).to_owned(),
            kind: approval_kind_str(a.kind).to_owned(),
            fingerprint: a.fingerprint.clone(),
            title: a.title.clone(),
            body: a.body.clone(),
            options: a.options.iter().map(ApprovalOptionDto::from).collect(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct RespondApprovalRequest {
    pub fingerprint: String,
    pub option_index: u8,
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneDto {
    pub id: u64,
    pub tab: u64,
    pub name: String,
    pub running: bool,
    pub agent: Option<String>,
    pub agent_status: Option<String>,
    pub status_line: Option<StatusLineDto>,
    pub foreground_cmd: Option<String>,
    pub pending_approval: Option<PendingApprovalDto>,
}

impl PaneDto {
    pub fn from_info(
        pane: &PaneInfo,
        agent: Option<(AgentKind, AgentStatus)>,
        status_line: Option<&AgentStatusLine>,
        foreground_cmd: Option<String>,
        pending_approval: Option<&PendingApproval>,
    ) -> Self {
        Self {
            id: pane.id.0,
            tab: pane.tab.0,
            name: pane.name.clone(),
            running: pane.running,
            agent: agent.map(|(k, _)| agent_kind_str(k).to_owned()),
            agent_status: agent.map(|(_, s)| agent_status_str(s).to_owned()),
            status_line: status_line.map(StatusLineDto::from),
            foreground_cmd,
            pending_approval: pending_approval.map(PendingApprovalDto::from),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoneAlertDto {
    pub id: u64,
    pub session: u64,
    pub project: String,
    pub tab: String,
    pub pane: String,
    pub agent: String,
    pub status: String,
    pub at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSnapshot {
    pub daemon_id: String,
    pub daemon_connected: bool,
    pub daemon_error: Option<String>,
    pub projects: Vec<ProjectDto>,
    pub tabs: Vec<TabDto>,
    pub panes: Vec<PaneDto>,
    pub alerts: Vec<DoneAlertDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SseEvent {
    Snapshot(WorkspaceSnapshot),
    AgentStatus {
        session: u64,
        agent: String,
        status: String,
    },
    StatusLine {
        session: u64,
        status_line: StatusLineDto,
    },
    ApprovalChanged {
        session: u64,
        approval: Option<PendingApprovalDto>,
    },
    DoneAlert(DoneAlertDto),
    AlertAcked {
        id: Option<u64>,
    },
    DaemonStatus {
        connected: bool,
        error: Option<String>,
    },
}

/// Canonical string identifier for a `trm_proto::ChatRole`.
pub fn chat_role_str(role: ChatRole) -> &'static str {
    match role {
        ChatRole::User => "user",
        ChatRole::Assistant => "assistant",
        ChatRole::Tool => "tool",
        ChatRole::System => "system",
    }
}

/// All `ChatRole` values for TypeScript union generation.
pub const ALL_CHAT_ROLES: &[ChatRole] = &[
    ChatRole::User,
    ChatRole::Assistant,
    ChatRole::Tool,
    ChatRole::System,
];

/// Parses the mobile allow-listed launch agents (`claude`, `agy`, and `opencode`).
pub fn parse_launch_agent(name: &str) -> Option<AgentKind> {
    match name.trim() {
        "claude" => Some(AgentKind::Claude),
        "agy" => Some(AgentKind::Agy),
        "opencode" => Some(AgentKind::Opencode),
        _ => None,
    }
}

/// Stable kebab-case permission mode strings serialized to the mobile PWA.
pub fn permission_str(permission: CronPermission) -> &'static str {
    match permission {
        CronPermission::Standard => "standard",
        CronPermission::Auto => "auto",
        CronPermission::AcceptEdits => "accept-edits",
        CronPermission::Plan => "plan",
        CronPermission::DontAsk => "dont-ask",
    }
}

/// All `CronPermission` values for TypeScript union generation.
pub const ALL_PERMISSIONS: &[CronPermission] = &[
    CronPermission::Standard,
    CronPermission::Auto,
    CronPermission::AcceptEdits,
    CronPermission::Plan,
    CronPermission::DontAsk,
];

/// Parses a permission mode string for `LaunchAgent`.
pub fn parse_permission(name: Option<&str>) -> Result<CronPermission, &'static str> {
    let Some(trimmed) = name.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(CronPermission::Standard);
    };
    ALL_PERMISSIONS
        .iter()
        .copied()
        .find(|p| permission_str(*p) == trimmed)
        .ok_or("invalid permission mode")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatEntryDto {
    pub index: u64,
    pub role: String,
    pub text: String,
    pub tool_name: Option<String>,
    pub tool_detail: Option<String>,
    pub is_error: bool,
    pub timestamp: Option<String>,
}

impl From<&ChatEntry> for ChatEntryDto {
    fn from(entry: &ChatEntry) -> Self {
        Self {
            index: entry.index,
            role: chat_role_str(entry.role).to_owned(),
            text: entry.text.clone(),
            tool_name: entry.tool_name.clone(),
            tool_detail: entry.tool_detail.clone(),
            is_error: entry.is_error,
            timestamp: entry.timestamp.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneChatDto {
    pub session: u64,
    pub agent: Option<String>,
    pub entries: Vec<ChatEntryDto>,
    pub truncated: bool,
    pub fallback_screen: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SendPromptRequest {
    pub text: String,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LaunchAgentRequest {
    pub project: u64,
    pub tab: Option<u64>,
    pub name: Option<String>,
    pub agent: String,
    pub prompt: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchAgentResponse {
    pub pane: PaneDto,
    pub tab: TabDto,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StopAgentRequest {
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentModelDto {
    pub id: String,
    pub label: String,
}

impl From<&AgentModelInfo> for AgentModelDto {
    fn from(m: &AgentModelInfo) -> Self {
        Self {
            id: m.id.clone(),
            label: m.label.clone(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct AckAlertRequest {
    pub id: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiErrorBody {
    pub error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

impl ApiErrorBody {
    pub fn simple(error: impl Into<String>) -> Self {
        Self {
            error: error.into(),
            code: None,
            preview: None,
        }
    }
}

/// Canonical kebab-case identifier for a `trm_proto::ProcessState`.
pub fn process_state_str(state: ProcessState) -> &'static str {
    match state {
        ProcessState::Running => "running",
        ProcessState::Closing => "closing",
    }
}

/// All `ProcessState` values for TypeScript union generation.
pub const ALL_PROCESS_STATES: &[ProcessState] = &[ProcessState::Running, ProcessState::Closing];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnippetDto {
    pub id: u64,
    pub title: String,
    pub text: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpsertSnippetRequest {
    pub title: String,
    pub text: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SendSavedPromptRequest {
    pub session: u64,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RunSavedCommandRequest {
    pub project: u64,
    pub cwd: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandRunStatusDto {
    Running,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandRunDto {
    pub id: u64,
    pub daemon_id: String,
    pub command_id: u64,
    pub title: String,
    pub command: String,
    pub project: u64,
    pub project_name: String,
    pub status: CommandRunStatusDto,
    pub exit_code: Option<i32>,
    pub output: String,
    pub started_at: i64,
    pub finished_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessDto {
    pub session: u64,
    pub pid: u32,
    pub project: String,
    pub tab: String,
    pub pane_name: String,
    pub started: u64,
    pub agent: Option<String>,
    pub agent_status: Option<String>,
    pub foreground_cmd: Option<String>,
    pub subscribers: u32,
    pub state: String,
}

impl From<&ProcessInfo> for ProcessDto {
    fn from(p: &ProcessInfo) -> Self {
        Self {
            session: p.session.0,
            pid: p.pid,
            project: p.project.clone(),
            tab: p.tab.clone(),
            pane_name: p.pane_name.clone(),
            started: p.started,
            agent: p.agent.map(|(k, _)| agent_kind_str(k).to_owned()),
            agent_status: p.agent.map(|(_, s)| agent_status_str(s).to_owned()),
            foreground_cmd: p.foreground_cmd.clone(),
            subscribers: p.subscribers,
            state: process_state_str(p.state).to_owned(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessKillTarget {
    Session,
    CronRun,
}

#[derive(Debug, Clone, Deserialize)]
pub struct KillProcessRequest {
    pub target: ProcessKillTarget,
    pub id: u64,
}

/// Canonical kebab-case identifier for a `trm_proto::GitChangeKind`.
pub fn git_change_kind_str(kind: GitChangeKind) -> &'static str {
    match kind {
        GitChangeKind::Modified => "modified",
        GitChangeKind::Added => "added",
        GitChangeKind::Deleted => "deleted",
        GitChangeKind::Renamed => "renamed",
        GitChangeKind::Copied => "copied",
        GitChangeKind::TypeChanged => "type-changed",
        GitChangeKind::Untracked => "untracked",
        GitChangeKind::Conflicted => "conflicted",
    }
}

/// All `GitChangeKind` values for TypeScript union generation.
pub const ALL_GIT_CHANGE_KINDS: &[GitChangeKind] = &[
    GitChangeKind::Modified,
    GitChangeKind::Added,
    GitChangeKind::Deleted,
    GitChangeKind::Renamed,
    GitChangeKind::Copied,
    GitChangeKind::TypeChanged,
    GitChangeKind::Untracked,
    GitChangeKind::Conflicted,
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitSummaryDto {
    pub worktree: Option<String>,
    pub branch: Option<String>,
    pub detached_oid: Option<String>,
    pub default_branch: Option<String>,
    pub dirty_count: u32,
    pub stash: u32,
    pub has_upstream: bool,
    pub ahead: u32,
    pub behind: u32,
    pub non_default_branch: bool,
}

impl From<&PaneGitInfo> for GitSummaryDto {
    fn from(info: &PaneGitInfo) -> Self {
        Self {
            worktree: info.worktree.clone(),
            branch: info.branch.clone(),
            detached_oid: info.detached_oid.clone(),
            default_branch: info.default_branch.clone(),
            dirty_count: info.dirty_count,
            stash: info.stash,
            has_upstream: info.has_upstream,
            ahead: info.ahead,
            behind: info.behind,
            non_default_branch: info.is_non_default_branch(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitChangeDto {
    pub path: String,
    pub old_path: Option<String>,
    pub staged: Option<String>,
    pub unstaged: Option<String>,
}

impl From<&GitChange> for GitChangeDto {
    fn from(c: &GitChange) -> Self {
        Self {
            path: c.path.clone(),
            old_path: c.old_path.clone(),
            staged: c.staged.map(|k| git_change_kind_str(k).to_owned()),
            unstaged: c.unstaged.map(|k| git_change_kind_str(k).to_owned()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitStatusDto {
    pub project: u64,
    pub session: Option<u64>,
    pub branch: Option<String>,
    pub summary: Option<GitSummaryDto>,
    pub changes: Vec<GitChangeDto>,
    pub truncated: bool,
}

/// Canonical kebab-case identifier for a `trm_proto::CronMode`.
pub fn cron_mode_str(mode: CronMode) -> &'static str {
    match mode {
        CronMode::Background => "background",
        CronMode::PersistentPane => "persistent-pane",
    }
}

/// All `CronMode` values for TypeScript union generation.
pub const ALL_CRON_MODES: &[CronMode] = &[CronMode::Background, CronMode::PersistentPane];

pub fn parse_cron_mode(name: &str) -> Result<CronMode, &'static str> {
    match name.trim() {
        "background" => Ok(CronMode::Background),
        "persistent-pane" => Ok(CronMode::PersistentPane),
        _ => Err("invalid cron mode (use 'background' or 'persistent-pane')"),
    }
}

/// Canonical kebab-case identifier for a `trm_proto::CronRunStatus`.
pub fn cron_run_status_str(status: CronRunStatus) -> &'static str {
    match status {
        CronRunStatus::Running => "running",
        CronRunStatus::Succeeded => "succeeded",
        CronRunStatus::Failed => "failed",
        CronRunStatus::Skipped => "skipped",
    }
}

/// All `CronRunStatus` values for TypeScript union generation.
pub const ALL_CRON_RUN_STATUSES: &[CronRunStatus] = &[
    CronRunStatus::Running,
    CronRunStatus::Succeeded,
    CronRunStatus::Failed,
    CronRunStatus::Skipped,
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CronCommandDto {
    Shell {
        command: String,
        #[serde(default)]
        sudo: bool,
    },
    Agent {
        agent: String,
        prompt: String,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
        #[serde(default)]
        permission: Option<String>,
    },
}

impl From<&CronCommand> for CronCommandDto {
    fn from(cmd: &CronCommand) -> Self {
        match cmd {
            CronCommand::Shell { command, sudo } => Self::Shell {
                command: command.clone(),
                sudo: *sudo,
            },
            CronCommand::Agent(spec) => Self::Agent {
                agent: agent_kind_str(spec.agent).to_owned(),
                prompt: spec.prompt.clone(),
                model: spec.model.clone(),
                effort: spec.effort.clone(),
                permission: Some(permission_str(spec.permission).to_owned()),
            },
        }
    }
}

impl CronCommandDto {
    pub fn into_proto(self) -> Result<CronCommand, &'static str> {
        match self {
            Self::Shell { command, sudo } => Ok(CronCommand::Shell { command, sudo }),
            Self::Agent {
                agent,
                prompt,
                model,
                effort,
                permission,
            } => {
                let kind = match agent.trim() {
                    "claude" => AgentKind::Claude,
                    "agy" => AgentKind::Agy,
                    "opencode" => AgentKind::Opencode,
                    _ => return Err("invalid agent kind"),
                };
                let perm = parse_permission(permission.as_deref())?;
                let model = match model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(m) => {
                        if m.starts_with('-')
                            || m.chars().any(|c| c.is_whitespace() || c.is_control())
                        {
                            return Err("invalid model identifier");
                        }
                        Some(m.to_owned())
                    }
                    None => None,
                };
                let effort = match effort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(e) => {
                        let norm = trm_proto::agent::normalize_effort(e)
                            .ok_or("invalid reasoning effort")?;
                        Some(norm.to_owned())
                    }
                    None => None,
                };
                let mut spec = AgentCronCommand::new(kind, prompt);
                spec.model = model;
                spec.effort = effort;
                spec.permission = perm;
                Ok(CronCommand::Agent(Box::new(spec)))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CronJobDto {
    pub id: u64,
    pub project: Option<u64>,
    pub name: String,
    pub schedule: String,
    pub command: CronCommandDto,
    pub mode: String,
    pub enabled: bool,
    pub next_run: Option<u64>,
}

impl From<&CronJobInfo> for CronJobDto {
    fn from(j: &CronJobInfo) -> Self {
        Self {
            id: j.id.0,
            project: j.project.map(|p| p.0),
            name: j.name.clone(),
            schedule: j.schedule.clone(),
            command: CronCommandDto::from(&j.command),
            mode: cron_mode_str(j.mode).to_owned(),
            enabled: j.enabled,
            next_run: j.next_run,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CronOverviewDto {
    pub timezone: String,
    pub jobs: Vec<CronJobDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CronRunDto {
    pub id: u64,
    pub job: u64,
    pub started: u64,
    pub finished: Option<u64>,
    pub status: String,
    pub exit_code: Option<i32>,
    pub summary: String,
    pub pane: Option<u64>,
    pub artifact_count: u32,
}

impl From<&CronRunInfo> for CronRunDto {
    fn from(r: &CronRunInfo) -> Self {
        Self {
            id: r.id.0,
            job: r.job.0,
            started: r.started,
            finished: r.finished,
            status: cron_run_status_str(r.status).to_owned(),
            exit_code: r.exit_code,
            summary: r.summary.clone(),
            pane: r.pane.map(|p| p.0),
            artifact_count: r.artifact_count,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateCronJobRequest {
    pub project: Option<u64>,
    pub name: String,
    pub schedule: String,
    pub mode: String,
    pub command: CronCommandDto,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateCronJobRequest {
    pub name: String,
    pub schedule: String,
    pub mode: String,
    pub command: CronCommandDto,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ToggleCronRequest {
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunCronResponse {
    pub run: u64,
}

/// Canonical identifier for a `trm_proto::UsageWindowKind`.
pub fn usage_window_kind_str(kind: UsageWindowKind) -> &'static str {
    match kind {
        UsageWindowKind::Session => "session",
        UsageWindowKind::Week => "week",
    }
}

/// All `UsageWindowKind` values for TypeScript union generation.
pub const ALL_USAGE_WINDOW_KINDS: &[UsageWindowKind] =
    &[UsageWindowKind::Session, UsageWindowKind::Week];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageWindowDto {
    pub kind: String,
    pub remaining_percent: u8,
    pub resets_at: Option<i64>,
}

impl From<&UsageWindow> for UsageWindowDto {
    fn from(w: &UsageWindow) -> Self {
        Self {
            kind: usage_window_kind_str(w.kind).to_owned(),
            remaining_percent: w.remaining_percent,
            resets_at: w.resets_at,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageGroupDto {
    pub name: String,
    pub windows: Vec<UsageWindowDto>,
}

impl From<&UsageGroup> for UsageGroupDto {
    fn from(g: &UsageGroup) -> Self {
        Self {
            name: g.name.clone(),
            windows: g.windows.iter().map(UsageWindowDto::from).collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentUsageDto {
    pub agent: String,
    pub groups: Vec<UsageGroupDto>,
    pub read_at: i64,
}

impl From<&AgentUsage> for AgentUsageDto {
    fn from(u: &AgentUsage) -> Self {
        Self {
            agent: agent_kind_str(u.agent).to_owned(),
            groups: u.groups.iter().map(UsageGroupDto::from).collect(),
            read_at: u.read_at,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonNodeDto {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub active: bool,
    pub connected: Option<bool>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonListDto {
    pub active_id: String,
    pub daemons: Vec<DaemonNodeDto>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SelectDaemonRequest {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushConfigDto {
    pub enabled: bool,
    pub vapid_public_key: String,
    pub subscription_count: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PushSubscribeRequest {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PushUnsubscribeRequest {
    pub endpoint: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn done_transitions_exclude_waiting_shells_and_subagents() {
        assert!(is_done_transition(Some(AgentStatus::Working), AgentStatus::Idle));
        assert!(is_done_transition(Some(AgentStatus::Working), AgentStatus::Done));
        assert!(is_done_transition(Some(AgentStatus::WaitingShells), AgentStatus::Idle));
        assert!(is_done_transition(Some(AgentStatus::WaitingSubagents), AgentStatus::Idle));
        assert!(is_done_transition(Some(AgentStatus::WaitingApproval), AgentStatus::Idle));

        assert!(!is_done_transition(Some(AgentStatus::Working), AgentStatus::WaitingShells));
        assert!(!is_done_transition(Some(AgentStatus::Working), AgentStatus::WaitingSubagents));
        assert!(!is_done_transition(Some(AgentStatus::Idle), AgentStatus::Idle));
        assert!(!is_done_transition(None, AgentStatus::Idle));
    }
}
