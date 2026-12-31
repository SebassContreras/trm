//! HTTP and SSE JSON DTOs backed directly by `trm-proto` types.

use serde::{Deserialize, Serialize};
use trm_proto::{
    AgentKind, AgentModelInfo, AgentStatus, AgentStatusLine, ChatEntry, ChatRole, CronPermission,
    PaneInfo, ProjectInfo, TabInfo,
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
}

impl PaneDto {
    pub fn from_info(
        pane: &PaneInfo,
        agent: Option<(AgentKind, AgentStatus)>,
        status_line: Option<&AgentStatusLine>,
        foreground_cmd: Option<String>,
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

/// Parses the mobile allow-listed launch agents (`claude` and `agy`; OpenCode follows in MOB-S8).
pub fn parse_launch_agent(name: &str) -> Option<AgentKind> {
    match name.trim() {
        "claude" => Some(AgentKind::Claude),
        "agy" => Some(AgentKind::Agy),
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
