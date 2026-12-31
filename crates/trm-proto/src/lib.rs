//! OS-free, UI-free wire protocol shared by `trm-ui` and `trm-daemon`.
//!
//! A frame is a `u32` big-endian payload length followed by a `postcard`-encoded message.

pub mod agent;
pub mod schedule;

use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// Bumped on every incompatible wire change. Checked in the `Hello` handshake.
pub const PROTOCOL_VERSION: u16 = 32;

/// Maximum byte length accepted for a persisted agent conversation/session ID.
pub const MAX_AGENT_SESSION_ID_LEN: usize = 128;

/// Returns whether `id` is a safe agent session identifier suitable for storing and passing
/// as a CLI resume flag value (non-empty, bounded, no whitespace/control/path-separator chars,
/// and not starting with `-`).
pub fn is_valid_agent_session_id(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && id != ".."
        && id.len() <= MAX_AGENT_SESSION_ID_LEN
        && !id.starts_with('-')
        && id
            .chars()
            .all(|c| !c.is_control() && !c.is_whitespace() && c != '/' && c != '\\')
}

/// Most bytes `FsRead` returns.
pub const MAX_FS_READ: u32 = 256 * 1024;

/// Most entries `FsList` returns for one directory.
pub const MAX_FS_ENTRIES: usize = 5000;

/// Most directories one connection may watch.
pub const MAX_FS_WATCHES: usize = 64;

/// Most changed files a `GitStatus` answer carries.
pub const MAX_GIT_CHANGES: usize = 2000;

/// Most bytes of diff a `GitDiff` answer carries.
pub const MAX_GIT_DIFF: usize = 512 * 1024;

/// The time zone schedules are read in until the user picks another.
pub const DEFAULT_TIMEZONE: &str = "Europe/Madrid";

/// Most runs a `ListCronRuns` answer carries.
pub const MAX_CRON_RUNS: u32 = 200;

/// Longest rendered command line of a cron job. Linux takes no single argument over 128 KiB
/// (`MAX_ARG_STRLEN`, final NUL included) and a background job travels in one, after a short
/// prefix of the daemon that the 64 bytes leave room for.
pub const MAX_CRON_COMMAND_LEN: usize = 128 * 1024 - 64;

/// Longest shell command line typed into a pane. A Linux terminal holds 4096 bytes, the final
/// newline included, until the shell reads them, and drops the rest.
pub const MAX_CRON_TYPED_LEN: usize = 4095;

/// Maximum byte size of a persisted workbench layout JSON document.
pub const MAX_WORKBENCH_LAYOUT_BYTES: usize = 256 * 1024;

/// Maximum tabs in a saved workspace template.
pub const MAX_TEMPLATE_TABS: usize = 32;

/// Maximum byte size of a serialized workspace template.
pub const MAX_TEMPLATE_BYTES: usize = 256 * 1024;

/// Most scrollback lines `ReadScreen` can return.
pub const MAX_SCREEN_HISTORY: u32 = 10_000;

/// Most structured chat entries `ReadAgentTranscript` returns.
pub const MAX_TRANSCRIPT_ITEMS: u32 = 500;

/// Largest accepted payload; larger frames are rejected before allocating.
pub const MAX_FRAME_LEN: u32 = 4 * 1024 * 1024;

/// Largest `PtyOutput` / `PtyInput` payload, so one pane cannot monopolize a connection.
pub const MAX_PTY_CHUNK: usize = 64 * 1024;

/// Largest `Snapshot` payload. Older scrollback is dropped to fit, never the visible screen.
pub const MAX_SNAPSHOT_LEN: usize = MAX_FRAME_LEN as usize - 4096;

/// Longest accepted project, tab or pane name, in characters.
pub const MAX_NAME_LEN: usize = 64;

/// Accepted terminal size range, in cells.
pub const MAX_TERMINAL_DIMENSION: u16 = 1000;

const HEADER_LEN: usize = 4;

/// Identifies one daemon-owned shell session; stable across client connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionId(pub u64);

/// A project: a named working directory that groups tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProjectId(pub u64);

/// A tab of one project; holds a tree of split panes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TabId(pub u64);

/// A scheduled job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CronJobId(pub u64);

/// One execution of a scheduled job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CronRunId(pub u64);

/// One command running in the background for a client. The client chooses it, different from
/// those of the other commands it has running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CommandRunId(pub u64);

/// How a job runs when it fires.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CronMode {
    /// Runs without a terminal; the exit code and the tail of the output are stored.
    Background,
    /// Types the command into a new interactive pane (in a new tab of the project).
    PersistentPane,
}

/// Execution mode granted to an agent scheduled job.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CronPermission {
    #[default]
    Standard,
    Auto,
    AcceptEdits,
    Plan,
    /// Claude-only (`--permission-mode dontAsk`): auto-deny anything that would prompt.
    DontAsk,
}

/// Structured configuration for a coding agent (`claude`, `agy` or `opencode`) scheduled job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCronCommand {
    pub agent: AgentKind,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: CronPermission,
    pub full_access: bool,
    /// `agy --sandbox`
    pub sandbox: bool,
    /// `agy --no-server`
    pub no_server: bool,
    /// `claude --restricted`
    pub restricted: bool,
    /// `claude --worktree`
    pub worktree: bool,
    /// `claude --no-session-persistence` (Background `-p` only)
    pub no_session_persistence: bool,
    /// `claude --permission-prompts none` (Background `-p` only)
    pub deny_prompts: bool,
    /// `--disable-slash-commands` (Agy: Background `-p` only; Claude: both modes)
    pub disable_slash_commands: bool,
    /// `--output-format json|stream-json` (Background `-p` only)
    pub output_format: Option<String>,
    pub prompt: String,
}

impl AgentCronCommand {
    /// Returns a minimal agent cron command with default options.
    pub fn new(agent: AgentKind, prompt: impl Into<String>) -> Self {
        Self {
            agent,
            model: None,
            effort: None,
            permission: CronPermission::Standard,
            full_access: false,
            sandbox: false,
            no_server: false,
            restricted: false,
            worktree: false,
            no_session_persistence: false,
            deny_prompts: false,
            disable_slash_commands: false,
            output_format: None,
            prompt: prompt.into(),
        }
    }
}

/// Structured command executed by a scheduled job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CronCommand {
    Shell { command: String, sudo: bool },
    Agent(Box<AgentCronCommand>),
}

/// POSIX single-quote escaping so prompts and flags with spaces, quotes, or newlines stay intact.
pub fn shell_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_owned();
    }
    if s.bytes().all(|b| {
        matches!(
            b,
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'/' | b':' | b'@'
        )
    }) {
        return s.to_owned();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// OpenCode runs jobs through its `run` subcommand and shares no flag with the other agents.
/// `--standalone` keeps the job off the shared background service, which would otherwise be
/// started by the job and end with it.
fn opencode_argv(spec: &AgentCronCommand, mode: CronMode) -> Vec<String> {
    let mut argv = vec!["opencode".to_owned()];
    if mode == CronMode::Background {
        argv.push("run".to_owned());
    }
    argv.push("--standalone".to_owned());
    if spec.permission == CronPermission::Auto {
        argv.push("--auto".to_owned());
    }
    let prompt = spec.prompt.trim().to_owned();
    if mode == CronMode::PersistentPane {
        if !prompt.is_empty() {
            argv.push(format!("--prompt={prompt}"));
        }
        return argv;
    }
    if spec.permission == CronPermission::Plan {
        argv.extend(["--agent".to_owned(), "plan".to_owned()]);
    }
    for (flag, value) in [("--model", &spec.model), ("--format", &spec.output_format)] {
        if let Some(value) = value.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            argv.extend([flag.to_owned(), value.to_owned()]);
        }
    }
    argv.extend(["--".to_owned(), prompt]);
    argv
}

impl CronCommand {
    /// Convenience constructor for a non-sudo shell command.
    pub fn shell(command: impl Into<String>) -> Self {
        Self::Shell {
            command: command.into(),
            sudo: false,
        }
    }

    /// Validates that the command/prompt is non-empty, contains no NUL bytes, and fits within
    /// [`MAX_CRON_COMMAND_LEN`] (or [`MAX_CRON_TYPED_LEN`] if it is typed into a pane), and that
    /// `mode` supports every option it carries.
    pub fn validate(&self, mode: CronMode) -> Result<(), String> {
        let check_field = |s: &str| {
            if s.contains('\0') {
                Err("cron command fields cannot contain NUL bytes".to_owned())
            } else {
                Ok(())
            }
        };
        let limit = match self {
            Self::Shell { command, .. } => {
                check_field(command)?;
                if command.trim().is_empty() {
                    return Err("cron command must be non-empty".to_owned());
                }
                match mode {
                    CronMode::Background => MAX_CRON_COMMAND_LEN,
                    CronMode::PersistentPane => MAX_CRON_TYPED_LEN,
                }
            }
            Self::Agent(spec) => {
                check_field(&spec.prompt)?;
                let trimmed = spec.prompt.trim();
                if trimmed.is_empty() {
                    return Err("agent prompt must be non-empty".to_owned());
                }
                for opt in [
                    spec.model.as_deref(),
                    spec.effort.as_deref(),
                    spec.output_format.as_deref(),
                ]
                .into_iter()
                .flatten()
                {
                    check_field(opt)?;
                }
                // Dropping `Plan` silently would let a read-only job edit files.
                if (!spec.agent.supports_model(mode) && spec.model.is_some())
                    || !spec
                        .agent
                        .supported_permissions(mode)
                        .contains(&spec.permission)
                {
                    return Err(
                        "opencode takes a model or plan mode only in background jobs".to_owned(),
                    );
                }
                MAX_CRON_COMMAND_LEN
            }
        };
        let len = self.to_shell_line(mode).len();
        if len > limit {
            return Err(format!(
                "the command line takes {len} bytes and the limit is {limit}"
            ));
        }
        Ok(())
    }

    /// Returns the argv vector for launching an `Agent` cron directly (without a shell),
    /// or `None` for `Shell` crons.
    pub fn agent_argv(&self, mode: CronMode) -> Option<Vec<String>> {
        let Self::Agent(spec) = self else {
            return None;
        };
        let kind = spec.agent;
        if kind == AgentKind::Opencode {
            return Some(opencode_argv(spec, mode));
        }
        let trimmed = spec.prompt.trim();
        let mut argv = vec![kind.name().to_owned()];

        if let Some(m) = spec.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            argv.push("--model".to_owned());
            argv.push(m.to_owned());
        }
        if let Some(e) = spec.effort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            argv.push("--effort".to_owned());
            argv.push(e.to_owned());
        }
        match (kind, spec.permission) {
            (_, CronPermission::Standard) | (AgentKind::Opencode, _) => {}
            (AgentKind::Claude, CronPermission::Auto) => {
                argv.push("--permission-mode".to_owned());
                argv.push("auto".to_owned());
            }
            (AgentKind::Claude, CronPermission::AcceptEdits) => {
                argv.push("--permission-mode".to_owned());
                argv.push("acceptEdits".to_owned());
            }
            (AgentKind::Claude, CronPermission::Plan) => {
                argv.push("--permission-mode".to_owned());
                argv.push("plan".to_owned());
            }
            (AgentKind::Claude, CronPermission::DontAsk) => {
                argv.push("--permission-mode".to_owned());
                argv.push("dontAsk".to_owned());
            }
            (AgentKind::Agy, CronPermission::Auto) => {
                argv.push("--mode".to_owned());
                argv.push("auto".to_owned());
            }
            (AgentKind::Agy, CronPermission::AcceptEdits) => {
                argv.push("--mode".to_owned());
                argv.push("accept-edits".to_owned());
            }
            (AgentKind::Agy, CronPermission::Plan) => {
                argv.push("--mode".to_owned());
                argv.push("plan".to_owned());
            }
            (AgentKind::Agy, CronPermission::DontAsk) => {}
        }
        if spec.full_access {
            argv.push("--dangerously-skip-permissions".to_owned());
        }
        if kind == AgentKind::Agy {
            if spec.sandbox {
                argv.push("--sandbox".to_owned());
            }
            if spec.no_server {
                argv.push("--no-server".to_owned());
            }
        }
        // Claude-specific optional-arg flags that could swallow a positional
        // prompt in PersistentPane mode unless separated by `--`. A prompt that starts with a
        // dash (a Markdown list) would itself be read as a flag.
        let mut claude_needs_prompt_sep = trimmed.starts_with('-');
        if kind == AgentKind::Claude {
            if spec.restricted {
                argv.push("--restricted".to_owned());
            }
            if spec.worktree {
                argv.push("--worktree".to_owned());
                claude_needs_prompt_sep = true;
            }
            if spec.disable_slash_commands {
                argv.push("--disable-slash-commands".to_owned());
            }
        }
        if mode == CronMode::Background {
            if kind == AgentKind::Agy && spec.disable_slash_commands {
                argv.push("--disable-slash-commands".to_owned());
            }
            if kind == AgentKind::Claude && spec.no_session_persistence {
                argv.push("--no-session-persistence".to_owned());
            }
            if kind == AgentKind::Claude && spec.deny_prompts {
                argv.push("--permission-prompts".to_owned());
                argv.push("none".to_owned());
            }
            if let Some(fmt) = spec
                .output_format
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != "text")
            {
                argv.push("--output-format".to_owned());
                argv.push(fmt.to_owned());
            }
        }
        if !trimmed.is_empty() {
            match (mode, kind) {
                (CronMode::Background, _) => argv.push("-p".to_owned()),
                (CronMode::PersistentPane, AgentKind::Agy) => {
                    argv.push("--prompt-interactive".to_owned());
                }
                (CronMode::PersistentPane, AgentKind::Claude) => {
                    if claude_needs_prompt_sep {
                        argv.push("--".to_owned());
                    }
                }
                (CronMode::PersistentPane, AgentKind::Opencode) => {}
            }
            argv.push(trimmed.to_owned());
        }
        Some(argv)
    }

    /// Renders the concrete POSIX shell command line executed in `mode` (also used for UI
    /// previews).
    pub fn to_shell_line(&self, mode: CronMode) -> String {
        match self {
            Self::Shell { command, sudo } => {
                let trimmed = command.trim();
                if *sudo && !trimmed.is_empty() {
                    let prefix = match mode {
                        CronMode::Background => "sudo -n",
                        CronMode::PersistentPane => "sudo",
                    };
                    format!("{prefix} {trimmed}")
                } else {
                    trimmed.to_owned()
                }
            }
            Self::Agent(_) => self
                .agent_argv(mode)
                .unwrap_or_default()
                .into_iter()
                .map(|arg| shell_quote(&arg))
                .collect::<Vec<_>>()
                .join(" "),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CronJobInfo {
    pub id: CronJobId,
    /// `None` for global jobs (run in `$HOME`, background mode only).
    pub project: Option<ProjectId>,
    pub name: String,
    /// Text form of a [`schedule::Schedule`]; clock times are in the daemon's time zone.
    pub schedule: String,
    /// Structured shell or agent command run in the project's root (or `$HOME` if global).
    pub command: CronCommand,
    pub mode: CronMode,
    pub enabled: bool,
    /// Unix seconds of the next run; `None` while disabled.
    pub next_run: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CronRunStatus {
    Running,
    Succeeded,
    Failed,
    /// The scheduled time passed while the daemon was down; the run was not made up.
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CronRunInfo {
    pub id: CronRunId,
    pub job: CronJobId,
    /// Unix seconds.
    pub started: u64,
    pub finished: Option<u64>,
    pub status: CronRunStatus,
    pub exit_code: Option<i32>,
    /// The tail of the output of a background run, or a note about what happened.
    pub summary: String,
    /// The pane a `PersistentPane` run opened.
    pub pane: Option<SessionId>,
    /// Directory holding `output.log` and `artifacts/` for a background run, if created.
    pub run_dir: Option<String>,
    /// Number of regular files found inside `<run_dir>/artifacts/` when the run finished.
    pub artifact_count: u32,
}

/// Metadata for a regular file generated inside a background cron run's `artifacts/` directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CronArtifactInfo {
    /// Forward-slash path relative to `<run_dir>/artifacts/`.
    pub path: String,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FsKind {
    File,
    Dir,
    /// Listed but never followed by the listing itself; asking for its path resolves it and is
    /// refused if it leads outside the project.
    Symlink,
    Other,
}

/// How git sees a file, in the index or in the working tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GitChangeKind {
    Modified,
    Added,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
    Untracked,
    Conflicted,
}

/// One file with changes. `staged` is what is in the index versus HEAD, `unstaged` what is in
/// the working tree versus the index; at least one is set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitChange {
    /// Relative to the project root.
    pub path: String,
    /// For renames and copies, where the file came from.
    pub old_path: Option<String>,
    pub staged: Option<GitChangeKind>,
    pub unstaged: Option<GitChangeKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsEntry {
    pub name: String,
    pub kind: FsKind,
    pub size: u64,
    /// Unix seconds.
    pub modified: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInfo {
    pub id: ProjectId,
    pub name: String,
    /// Working directory of the project's panes.
    pub root: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabInfo {
    pub id: TabId,
    pub project: ProjectId,
    pub title: String,
    /// `None` while the tab has no panes.
    pub layout: Option<Layout>,
}

/// A pane is a session with a persistent identity: its id is the id of its `SessionId`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneInfo {
    pub id: SessionId,
    pub tab: TabId,
    pub name: String,
    /// `false` after a daemon restart, until a client attaches and the shell is started again.
    pub running: bool,
    /// Fixed size in cells along the parent split's axis, if pinned.
    pub pinned_cells: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SplitAxis {
    /// Children side by side.
    Horizontal,
    /// Children one above the other.
    Vertical,
}

/// Where a new pane goes: it splits `target`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitRequest {
    pub target: SessionId,
    pub axis: SplitAxis,
}

/// Where a new pane is placed inside a tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Placement {
    /// Side by side with the whole layout.
    Beside,
    /// Splits `target` along `axis`.
    Split(SplitRequest),
    /// Places all panes side by side as full-height columns sharing width equally (`1/N` each).
    ColumnsEqual,
}

/// Deepest accepted layout tree, so a client cannot make the daemon recurse without bound.
pub const MAX_LAYOUT_DEPTH: usize = 16;

/// Size of the first child of a split, in thousandths of the whole.
pub const MAX_SPLIT_RATIO: u16 = 999;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplatePane {
    pub name: String,
    pub command: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LayoutTemplate {
    Pane(TemplatePane),
    Split {
        axis: SplitAxis,
        ratio: u16,
        first: Box<LayoutTemplate>,
        second: Box<LayoutTemplate>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabTemplate {
    pub title: String,
    pub layout: LayoutTemplate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceTemplate {
    pub tabs: Vec<TabTemplate>,
}

impl LayoutTemplate {
    pub fn validate(&self, depth: usize) -> Result<usize, String> {
        if depth > MAX_LAYOUT_DEPTH {
            return Err(format!("template layout exceeds depth {MAX_LAYOUT_DEPTH}"));
        }
        match self {
            LayoutTemplate::Pane(p) => {
                if p.name.is_empty() || p.name.len() > MAX_NAME_LEN {
                    return Err("template pane name is invalid".to_owned());
                }
                if let Some(cmd) = &p.command
                    && (cmd.is_empty() || cmd[0].is_empty())
                {
                    return Err("template pane command cannot be empty".to_owned());
                }
                Ok(1)
            }
            LayoutTemplate::Split {
                ratio,
                first,
                second,
                ..
            } => {
                if *ratio == 0 || *ratio > MAX_SPLIT_RATIO {
                    return Err(format!("invalid split ratio {ratio}"));
                }
                Ok(first.validate(depth + 1)? + second.validate(depth + 1)?)
            }
        }
    }
}

impl WorkspaceTemplate {
    pub fn validate(&self) -> Result<(), String> {
        if self.tabs.is_empty() {
            return Err("template must have at least one tab".to_owned());
        }
        if self.tabs.len() > MAX_TEMPLATE_TABS {
            return Err(format!("template exceeds {MAX_TEMPLATE_TABS} tabs"));
        }
        for tab in &self.tabs {
            if tab.title.is_empty() || tab.title.len() > MAX_NAME_LEN {
                return Err("template tab title is invalid".to_owned());
            }
            tab.layout.validate(0)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MoveEdge {
    Bottom,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Layout {
    Pane(SessionId),
    Split {
        axis: SplitAxis,
        /// Share of the first child, `1..=MAX_SPLIT_RATIO` thousandths.
        ratio: u16,
        first: Box<Layout>,
        second: Box<Layout>,
    },
}

impl Layout {
    /// Pane ids in reading order.
    pub fn panes(&self) -> Vec<SessionId> {
        match self {
            Layout::Pane(id) => vec![*id],
            Layout::Split { first, second, .. } => {
                let mut ids = first.panes();
                ids.extend(second.panes());
                ids
            }
        }
    }

    /// Replaces the leaf `target` with a split holding it and `new`, half and half.
    /// Returns `false` if `target` is not in the tree.
    pub fn split(&mut self, target: SessionId, axis: SplitAxis, new: SessionId) -> bool {
        match self {
            Layout::Pane(id) if *id == target => {
                *self = Layout::Split {
                    axis,
                    ratio: 500,
                    first: Box::new(Layout::Pane(target)),
                    second: Box::new(Layout::Pane(new)),
                };
                true
            }
            Layout::Pane(_) => false,
            Layout::Split { first, second, .. } => {
                first.split(target, axis, new) || second.split(target, axis, new)
            }
        }
    }

    /// Builds a balanced split tree along `axis` where every pane receives an equal share
    /// (`1 / panes.len()`). Returns `None` when `panes` is empty.
    pub fn equal_split(panes: &[SessionId], axis: SplitAxis) -> Option<Layout> {
        match panes {
            [] => None,
            [only] => Some(Layout::Pane(*only)),
            _ => {
                let mid = panes.len() / 2;
                let ratio = ((mid as f64 / panes.len() as f64) * 1000.0)
                    .round()
                    .clamp(1.0, f64::from(MAX_SPLIT_RATIO)) as u16;
                let first = Self::equal_split(&panes[..mid], axis)?;
                let second = Self::equal_split(&panes[mid..], axis)?;
                Some(Layout::Split {
                    axis,
                    ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                })
            }
        }
    }

    /// Returns `true` if every split in the tree uses `axis` (a single pane is trivially uniform).
    pub fn is_uniform_axis(&self, target: SplitAxis) -> bool {
        match self {
            Layout::Pane(_) => true,
            Layout::Split {
                axis,
                first,
                second,
                ..
            } => *axis == target && first.is_uniform_axis(target) && second.is_uniform_axis(target),
        }
    }

    /// Appends `new` and distributes all panes in the tab equally side by side as
    /// full-height columns (each taking `1/N` of the width).
    pub fn insert_column_equal(self, new: SessionId) -> Layout {
        let mut panes = self.panes();
        panes.push(new);
        Self::equal_split(&panes, SplitAxis::Horizontal).unwrap_or(Layout::Pane(new))
    }

    /// Places `new` in a full-width row at the bottom of the tab. If a bottom row already
    /// exists (a `Vertical` split whose lower branch is a pane or a `Horizontal` row),
    /// `new` shares that row side by side.
    pub fn insert_at_bottom(self, new: SessionId) -> Layout {
        match self {
            Layout::Split {
                axis: SplitAxis::Vertical,
                ratio,
                first,
                second,
            } if matches!(
                second.as_ref(),
                Layout::Pane(_)
                    | Layout::Split {
                        axis: SplitAxis::Horizontal,
                        ..
                    }
            ) =>
            {
                Layout::Split {
                    axis: SplitAxis::Vertical,
                    ratio,
                    first,
                    second: Box::new(Layout::Split {
                        axis: SplitAxis::Horizontal,
                        ratio: 500,
                        first: second,
                        second: Box::new(Layout::Pane(new)),
                    }),
                }
            }
            other => Layout::Split {
                axis: SplitAxis::Vertical,
                ratio: 650,
                first: Box::new(other),
                second: Box::new(Layout::Pane(new)),
            },
        }
    }

    /// Places `new` in a full-height column at the right of the tab. If a right column
    /// already exists (a `Horizontal` split whose right branch is a pane or a `Vertical`
    /// stack), `new` shares that column stacked vertically.
    pub fn insert_at_right(self, new: SessionId) -> Layout {
        match self {
            Layout::Split {
                axis: SplitAxis::Horizontal,
                ratio,
                first,
                second,
            } if matches!(
                second.as_ref(),
                Layout::Pane(_)
                    | Layout::Split {
                        axis: SplitAxis::Vertical,
                        ..
                    }
            ) =>
            {
                Layout::Split {
                    axis: SplitAxis::Horizontal,
                    ratio,
                    first,
                    second: Box::new(Layout::Split {
                        axis: SplitAxis::Vertical,
                        ratio: 500,
                        first: second,
                        second: Box::new(Layout::Pane(new)),
                    }),
                }
            }
            other => Layout::Split {
                axis: SplitAxis::Horizontal,
                ratio: 650,
                first: Box::new(other),
                second: Box::new(Layout::Pane(new)),
            },
        }
    }

    /// Swaps the positions of panes `a` and `b`. No-op if `a == b` or either pane is absent.
    pub fn swap(&self, a: SessionId, b: SessionId) -> Layout {
        if a == b {
            return self.clone();
        }
        let panes = self.panes();
        if !panes.contains(&a) || !panes.contains(&b) {
            return self.clone();
        }
        self.replace_pair(a, b)
    }

    fn replace_pair(&self, a: SessionId, b: SessionId) -> Layout {
        match self {
            Layout::Pane(id) if *id == a => Layout::Pane(b),
            Layout::Pane(id) if *id == b => Layout::Pane(a),
            Layout::Pane(id) => Layout::Pane(*id),
            Layout::Split {
                axis,
                ratio,
                first,
                second,
            } => Layout::Split {
                axis: *axis,
                ratio: *ratio,
                first: Box::new(first.replace_pair(a, b)),
                second: Box::new(second.replace_pair(a, b)),
            },
        }
    }

    /// Moves `pane` to the bottom row or right column. No-op if `pane` is absent or alone.
    pub fn move_to_edge(&self, pane: SessionId, edge: MoveEdge) -> Layout {
        let panes = self.panes();
        if panes.len() <= 1 || !panes.contains(&pane) {
            return self.clone();
        }
        let Some(rest) = self.clone().without(pane) else {
            return self.clone();
        };
        match edge {
            MoveEdge::Bottom => rest.insert_at_bottom(pane),
            MoveEdge::Right => rest.insert_at_right(pane),
        }
    }

    /// Returns `(parent_axis, is_first_child)` if `target` is a direct child of a split.
    pub fn parent_slot(&self, target: SessionId) -> Option<(SplitAxis, bool)> {
        match self {
            Layout::Pane(_) => None,
            Layout::Split {
                axis,
                first,
                second,
                ..
            } => {
                if matches!(first.as_ref(), Layout::Pane(id) if *id == target) {
                    return Some((*axis, true));
                }
                if matches!(second.as_ref(), Layout::Pane(id) if *id == target) {
                    return Some((*axis, false));
                }
                first
                    .parent_slot(target)
                    .or_else(|| second.parent_slot(target))
            }
        }
    }

    /// Returns `true` if any split has both immediate children as panes in `pinned`.
    pub fn has_both_children_pinned(&self, pinned: &[SessionId]) -> bool {
        match self {
            Layout::Pane(_) => false,
            Layout::Split { first, second, .. } => {
                let first_pinned =
                    matches!(first.as_ref(), Layout::Pane(id) if pinned.contains(id));
                let second_pinned =
                    matches!(second.as_ref(), Layout::Pane(id) if pinned.contains(id));
                (first_pinned && second_pinned)
                    || first.has_both_children_pinned(pinned)
                    || second.has_both_children_pinned(pinned)
            }
        }
    }

    /// Removes the leaf `target`; its sibling takes the place of their parent.
    /// `None` means the tree is now empty.
    pub fn without(self, target: SessionId) -> Option<Layout> {
        match self {
            Layout::Pane(id) if id == target => None,
            leaf @ Layout::Pane(_) => Some(leaf),
            Layout::Split {
                axis,
                ratio,
                first,
                second,
            } => match (first.without(target), second.without(target)) {
                (Some(first), Some(second)) => Some(Layout::Split {
                    axis,
                    ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (only, None) | (None, only) => only,
            },
        }
    }

    /// Checks that this tree shows exactly `expected` (each pane once), is shallow enough and
    /// has sane ratios.
    pub fn validate(&self, expected: &[SessionId]) -> Result<(), String> {
        fn depth_and_ratios(layout: &Layout, depth: usize) -> Result<(), String> {
            if depth > MAX_LAYOUT_DEPTH {
                return Err(format!("deeper than {MAX_LAYOUT_DEPTH} levels"));
            }
            if let Layout::Split {
                ratio,
                first,
                second,
                ..
            } = layout
            {
                if !(1..=MAX_SPLIT_RATIO).contains(ratio) {
                    return Err(format!("split ratio {ratio} is out of range"));
                }
                depth_and_ratios(first, depth + 1)?;
                depth_and_ratios(second, depth + 1)?;
            }
            Ok(())
        }
        depth_and_ratios(self, 0)?;
        let mut shown = self.panes();
        shown.sort_by_key(|id| id.0);
        let mut wanted = expected.to_vec();
        wanted.sort_by_key(|id| id.0);
        if shown == wanted {
            Ok(())
        } else {
            Err("it must show every pane of the tab exactly once".to_owned())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProcessState {
    Running,
    /// Asked to close, but one or more processes of the pane are still alive.
    Closing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessInfo {
    pub session: SessionId,
    pub pid: u32,
    pub project: String,
    pub tab: String,
    pub pane_name: String,
    /// Unix seconds when this session started.
    pub started: u64,
    pub agent: Option<(AgentKind, AgentStatus)>,
    pub foreground_cmd: Option<String>,
    pub subscribers: u32,
    pub state: ProcessState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientMessage {
    /// Must be the first message on every connection.
    Hello {
        version: u16,
    },
    Ping {
        seq: u64,
    },
    CreateProject {
        name: String,
        root: String,
    },
    ListProjects,
    CreateTab {
        project: ProjectId,
        title: String,
    },
    ListTabs,
    /// Starts a shell (or `command` argv) in `cwd` (must be the project's root or one of its
    /// git worktrees; `None` uses the project root), shows it in the tab's layout according to
    /// `placement`, and attaches this connection to it.
    CreatePane {
        tab: TabId,
        name: Option<String>,
        cols: u16,
        rows: u16,
        placement: Placement,
        command: Option<Vec<String>>,
        cwd: Option<String>,
    },
    /// Removes the pane from its tab and ends every process it started.
    ClosePane {
        session: SessionId,
    },
    ListPanes,
    /// Replaces a tab's layout, e.g. after the user drags a divider.
    SetLayout {
        tab: TabId,
        layout: Layout,
    },
    /// Subscribes to an existing session. The daemon answers `Attached`, then a `Snapshot` of
    /// the current terminal state, then live `PtyOutput` batches.
    Attach {
        session: SessionId,
    },
    /// Stops this connection's output for `session`. The shell keeps running.
    Detach {
        session: SessionId,
    },
    PtyInput {
        session: SessionId,
        data: Vec<u8>,
    },
    Resize {
        session: SessionId,
        cols: u16,
        rows: u16,
    },
    CreateCronJob {
        project: Option<ProjectId>,
        name: String,
        schedule: String,
        command: CronCommand,
        mode: CronMode,
    },
    UpdateCronJob {
        job: CronJobId,
        name: String,
        schedule: String,
        command: CronCommand,
        mode: CronMode,
    },
    ListCronJobs,
    SetCronEnabled {
        job: CronJobId,
        enabled: bool,
    },
    DeleteCronJob {
        job: CronJobId,
    },
    /// The latest runs, newest first: of one job, or of all jobs.
    ListCronRuns {
        job: Option<CronJobId>,
        limit: u32,
    },
    /// The time zone `daily` and `weekly` schedules are read in.
    GetTimezone,
    /// Changes it (an IANA name such as `Europe/Madrid`) and recomputes the next run of every
    /// enabled job.
    SetTimezone {
        name: String,
    },
    /// The files git reports as changed in a project (or the worktree of `session`, if set).
    GitStatus {
        project: ProjectId,
        session: Option<SessionId>,
    },
    /// The diff of one file: `staged` compares the index with HEAD, otherwise the working
    /// tree with the index. Untracked files are shown as entirely added.
    GitDiff {
        project: ProjectId,
        session: Option<SessionId>,
        path: String,
        staged: bool,
    },
    /// Lists one directory of a project. `path` is relative to the project root (empty for the
    /// root itself); `..`, absolute paths and symlinks leading outside the root are refused.
    FsList {
        project: ProjectId,
        path: String,
    },
    /// Reads up to `max_bytes` (at most `MAX_FS_READ`) of a file of the project.
    FsRead {
        project: ProjectId,
        path: String,
        max_bytes: u32,
    },
    /// Tells this connection whenever the entries of a directory change (`FsChanged`).
    /// Not recursive: the client watches the directories it is showing.
    FsWatch {
        project: ProjectId,
        path: String,
    },
    FsUnwatch {
        project: ProjectId,
        path: String,
    },
    /// Asks for the pane's current screen as plain text, preceded by up to `history` lines of
    /// scrollback. Needs no attach, and starts the pane's shell if it is not running.
    ReadScreen {
        session: SessionId,
        history: u32,
    },
    /// Asks what is running in a tab, to say what closing it would end.
    InspectTab {
        tab: TabId,
    },
    /// The same for one pane.
    InspectPane {
        session: SessionId,
    },
    /// Removes a tab with its panes and ends every process they started.
    CloseTab {
        tab: TabId,
    },
    /// Lists every running or stuck PTY session.
    ListProcesses,
    /// Force-ends a PTY session and every process started from it. Succeeds if already gone.
    KillSession {
        session: SessionId,
    },
    /// Force-ends a running background cron run and its descendants. Succeeds if already gone.
    KillCronRun {
        run: CronRunId,
    },
    /// Reports a lifecycle hook event from an agent running in `session`.
    AgentHook {
        session: SessionId,
        token: String,
        event: String,
        /// Permission mode Claude reports in its hook payload, as Claude spells it.
        permission_mode: Option<String>,
        /// Error or failure reason reported by the hook payload (e.g. `StopFailure`).
        error: Option<String>,
    },
    /// Translates a Windows path (e.g. `C:\repo`) into a canonical Linux path via `wslpath`.
    ResolveWindowsPath {
        path: String,
    },
    /// Reads the saved global workbench dock layout.
    GetWorkbenchLayout,
    /// Saves or clears (`None`) the global workbench dock layout.
    SetWorkbenchLayout {
        json: Option<String>,
    },
    /// Closes a project: kills its processes, hides it from `ListProjects`, keeps data & pauses crons.
    CloseProject {
        project: ProjectId,
    },
    /// Permanently removes a project's workspace data, crons, runs, and settings from trm.
    RemoveProject {
        project: ProjectId,
    },
    /// Moves a project in the list, right before `before` or to the end (`None`). Answered with
    /// `Projects` in the new order.
    MoveProject {
        project: ProjectId,
        before: Option<ProjectId>,
    },
    /// Moves a closed or removed project's directory to the OS trash after strict validation.
    DeleteProjectFolder {
        project: ProjectId,
    },
    /// Captures `from` project's tabs/panes/layouts into a global or project template.
    SaveTemplate {
        scope: WorkbenchScope,
        from: ProjectId,
        include_commands: bool,
    },
    /// Fetches the saved template for `scope`, if any.
    GetTemplate {
        scope: WorkbenchScope,
    },
    /// Applies a saved template to `project` (adds its tabs and panes without replacing existing ones).
    ApplyTemplate {
        project: ProjectId,
        scope: WorkbenchScope,
    },
    /// Pins (`Some(cells)`) or unpins (`None`) a pane along its parent split's axis.
    SetPanePinned {
        session: SessionId,
        cells: Option<u16>,
    },
    /// Renames an existing tab. Answers with `TabUpdated`.
    RenameTab {
        tab: TabId,
        title: String,
    },
    /// Reports structured status-line telemetry (UI card data) from an agent running in `session`.
    AgentStatusLine {
        session: SessionId,
        token: String,
        /// Agent that emitted this status-line report, if known.
        agent: Option<AgentKind>,
        /// Structured model/effort/mode telemetry, if the payload carried any.
        status_line: Option<AgentStatusLine>,
        /// Plan limits of the account the agent runs with; empty when the payload had none.
        usage: Vec<UsageGroup>,
    },
    /// Persists the active conversation/session ID reported by an agent running in `session`.
    AgentSession {
        session: SessionId,
        token: String,
        session_id: String,
    },
    /// Asks how much of their plan limits the agents of this host have left.
    GetAgentUsage,
    /// Runs `git fetch --prune` in the project (or `session`'s worktree) to update ahead/behind.
    GitFetch {
        project: ProjectId,
        session: Option<SessionId>,
    },
    /// Lists the git worktrees belonging to `project`.
    ListWorktrees {
        project: ProjectId,
    },
    /// Creates a new linked git worktree for `project` with branch/folder `name`.
    CreateWorktree {
        project: ProjectId,
        name: String,
    },
    /// Discovers the models available to `agent` on the daemon host.
    ListAgentModels {
        agent: AgentKind,
    },
    /// Triggers an immediate manual run of a cron job without changing its schedule or enabled state.
    RunCronJob {
        job: CronJobId,
    },
    /// Runs a shell command without a pane, in `cwd` (the project's root or one of its git
    /// worktrees; `None` uses the root). Answered with `CommandFinished` when it ends, however
    /// it ends. It goes on if the client leaves.
    RunCommand {
        run: CommandRunId,
        project: ProjectId,
        cwd: Option<String>,
        command: String,
    },
    /// Force-ends a command of this connection and its descendants; `CommandFinished` follows.
    /// Does nothing if it already ended.
    KillCommand {
        run: CommandRunId,
    },
    /// Lists regular files inside a background cron run's `artifacts/` directory.
    ListCronRunArtifacts {
        run: CronRunId,
    },
    /// Reads up to `max_bytes` (capped at `MAX_FS_READ`) of a background cron run's `output.log`
    /// starting at `offset`.
    ReadCronRunLog {
        run: CronRunId,
        offset: u64,
        max_bytes: u32,
    },
    /// Lists subdirectories of an absolute host path (`None` defaults to `$HOME`)
    /// so the UI can offer a remote folder picker before adding a project.
    BrowseDirs {
        path: Option<String>,
    },
    /// Resolves a path inside `<run_dir>/artifacts/` (or the directory itself when `path` is
    /// empty) to a Windows path via `wslpath -w` so the UI can open it natively.
    ResolveCronArtifactPath {
        run: CronRunId,
        path: String,
    },
    /// Subscribes this connection to live agent state transitions across all running panes
    /// without attaching to or resizing any pane and without starting stopped panes.
    SubscribeAgentFeed,
    /// Stops delivering the daemon-wide agent feed to this connection.
    UnsubscribeAgentFeed,
    /// Safely submits a prompt to a running pane: refuses if an approval/choice dialog is open,
    /// refuses if a half-typed draft is detected unless `force` is true, wraps multi-line input
    /// with bracketed paste when the pane enabled it, and submits with Enter.
    SendPrompt {
        session: SessionId,
        text: String,
        force: bool,
    },
    /// Launches a coding agent in an existing project (either in a new tab or as a column of
    /// `tab`), detached from the caller.
    LaunchAgent {
        project: ProjectId,
        tab: Option<TabId>,
        name: Option<String>,
        agent: AgentKind,
        prompt: Option<String>,
        model: Option<String>,
        effort: Option<String>,
        permission: CronPermission,
        cwd: Option<String>,
    },
    /// Interrupts (`force: false`) or forcefully terminates (`force: true`) a running agent
    /// session without attaching to it.
    StopAgent {
        session: SessionId,
        force: bool,
    },
    /// Reads the structured conversation transcript of a Claude or `agy` agent pane (up to
    /// `max_items`, capped at `MAX_TRANSCRIPT_ITEMS`), or the current read-only screen for plain
    /// running shells, without ever attaching or starting a stopped pane.
    ReadAgentTranscript {
        session: SessionId,
        max_items: u32,
    },
    /// Answers an active Claude permission or `AskUserQuestion` dialog after verifying the
    /// live screen still matches `fingerprint` (first-responder-wins; stale/duplicate taps fail
    /// with `ProtocolError::ApprovalStale`).
    RespondApproval {
        session: SessionId,
        fingerprint: String,
        option_index: u8,
        text: Option<String>,
    },
}

/// Live git and worktree state of a pane's working directory, computed directly by `trm-daemon`
/// via `git` (independent of any coding agent).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PaneGitInfo {
    /// Resolved working directory of the pane.
    pub cwd: String,
    /// Repository toplevel directory of the active worktree.
    pub toplevel: String,
    /// Secondary worktree name (basename of `toplevel`), or `None` for the primary worktree.
    pub worktree: Option<String>,
    /// Current branch name, or `None` on detached HEAD.
    pub branch: Option<String>,
    /// Short commit SHA (7 chars) when `branch` is `None` (detached HEAD).
    pub detached_oid: Option<String>,
    /// Repository default branch (from `origin/HEAD`, fallback `main`/`master`).
    pub default_branch: Option<String>,
    /// Total changed files (staged, unstaged, and untracked).
    pub dirty_count: u32,
    /// Number of git stash entries.
    pub stash: u32,
    /// True when the branch tracks an upstream (`@{u}`).
    pub has_upstream: bool,
    /// Commits ahead of upstream (committed, not pushed).
    pub ahead: u32,
    /// Commits behind upstream (available to pull, from local tracking refs).
    pub behind: u32,
}

impl PaneGitInfo {
    /// Returns true when the pane is on a detached HEAD or on a branch other than the repo's
    /// default branch (`origin/HEAD`, or `main`/`master` when no default ref is configured).
    pub fn is_non_default_branch(&self) -> bool {
        let Some(branch) = self.branch.as_deref() else {
            return true;
        };
        match self.default_branch.as_deref() {
            Some(default) => branch != default,
            None => !matches!(branch, "main" | "master"),
        }
    }
}

/// One git worktree of a project repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeInfo {
    /// Canonical absolute path of the worktree root.
    pub path: String,
    /// Display name: `"principal"` for the main worktree, or the directory basename otherwise.
    pub name: String,
    /// Checked-out branch name, or `None` on detached HEAD.
    pub branch: Option<String>,
    /// True for the primary worktree.
    pub is_main: bool,
}

/// Structured status-line telemetry reported by `trm statusline` or parsed natively
/// from agent screens.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AgentStatusLine {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub cycle_mode: Option<String>,
}

/// Kind of interactive dialog currently awaiting the owner's decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ApprovalKind {
    Permission,
    Question,
}

/// One selectable option rendered inside a Claude permission or `AskUserQuestion` dialog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalOption {
    /// Zero-based option index passed back in `ClientMessage::RespondApproval`.
    pub index: u8,
    pub label: String,
    pub description: Option<String>,
    /// True when selecting this option accepts a custom free-text response (e.g. "Type something.").
    pub accepts_text: bool,
}

/// Structured pending permission or question dialog parsed from a live Claude VT screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingApproval {
    pub session: SessionId,
    pub agent: AgentKind,
    pub kind: ApprovalKind,
    /// Deterministic hash of the active dialog text and options used to reject stale answers.
    pub fingerprint: String,
    pub title: String,
    pub body: Option<String>,
    pub options: Vec<ApprovalOption>,
}

/// Snapshot entry of one currently running agent in `ServerMessage::AgentFeedSubscribed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentFeedItem {
    pub session: SessionId,
    pub agent: AgentKind,
    pub status: AgentStatus,
    pub status_line: Option<AgentStatusLine>,
    pub pending_approval: Option<PendingApproval>,
}

/// Speaker / entry kind in a parsed agent conversation transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ChatRole {
    User,
    Assistant,
    Tool,
    System,
}

/// One structured item parsed defensively from an agent's on-disk JSONL transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatEntry {
    pub index: u64,
    pub role: ChatRole,
    pub text: String,
    pub tool_name: Option<String>,
    pub tool_detail: Option<String>,
    pub is_error: bool,
    pub timestamp: Option<String>,
}

/// The two limits agent plans have: a short one that refills in hours, and a weekly one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UsageWindowKind {
    Session,
    Week,
}

/// What is left of one limit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageWindow {
    pub kind: UsageWindowKind,
    /// 0 to 100.
    pub remaining_percent: u8,
    /// Unix seconds at which the limit refills, if the agent said.
    pub resets_at: Option<i64>,
}

/// Limits shared by a set of models.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageGroup {
    /// The models it covers; empty when it covers all of them.
    pub name: String,
    pub windows: Vec<UsageWindow>,
}

/// The plan limits of the account an agent is signed in with on the daemon host. They belong to
/// the account, not to a pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentUsage {
    pub agent: AgentKind,
    /// The main group first. Empty when the agent answered without any limit.
    pub groups: Vec<UsageGroup>,
    /// Unix seconds at which the agent gave these figures.
    pub read_at: i64,
}

/// Scope of a persisted workbench layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WorkbenchScope {
    Global,
    Project(ProjectId),
}

/// A model option discovered for an agent CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentModelInfo {
    /// CLI value passed to `--model <id>`.
    pub id: String,
    /// Human-readable label shown in the selector.
    pub label: String,
}

/// The coding agents trm knows how to follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AgentKind {
    Claude,
    Agy,
    Opencode,
}

impl AgentKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Agy => "agy",
            Self::Opencode => "opencode",
        }
    }
}

/// What an agent running in a pane is doing, in increasing order of urgency to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AgentStatus {
    /// Waiting at its prompt for the next instruction.
    Idle,
    /// Its turn ended, but it goes on by itself when the subagents it started finish.
    WaitingSubagents,
    /// Its turn ended, but it goes on by itself when the commands it left in the background (tests,
    /// builds) finish. Servers do not count, as they never do.
    WaitingShells,
    Working,
    /// Blocked until the user approves or rejects something.
    WaitingApproval,
    /// Blocked because the agent hit a quota or rate limit.
    RateLimited,
    /// The agent process ended.
    Done,
}

/// `Hello`, `Pong` and `Error` sit first so a mismatched client/daemon pair still decodes
/// `ProtocolError::VersionMismatch`; all other variants may be freely changed or removed
/// when bumping `PROTOCOL_VERSION`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServerMessage {
    Hello {
        version: u16,
        daemon_pid: u32,
    },
    Pong {
        seq: u64,
    },
    Error(ProtocolError),
    ProjectCreated {
        project: ProjectInfo,
    },
    Projects {
        projects: Vec<ProjectInfo>,
    },
    TabCreated {
        tab: TabInfo,
    },
    Tabs {
        tabs: Vec<TabInfo>,
    },
    /// Answer to `CreatePane`; the connection is already attached and gets live output.
    PaneCreated {
        pane: PaneInfo,
        tab: TabInfo,
    },
    /// The pane is gone; `tab` is its tab with the pane removed from the layout. Without a
    /// layout that was the last pane, and the tab is gone too.
    PaneClosed {
        session: SessionId,
        tab: TabInfo,
    },
    Panes {
        panes: Vec<PaneInfo>,
    },
    /// Answer to `SetLayout`.
    TabUpdated {
        tab: TabInfo,
    },
    Attached {
        session: SessionId,
    },
    /// One coalesced batch of shell output. `seq` increases by one per batch of a session.
    PtyOutput {
        session: SessionId,
        seq: u64,
        data: Vec<u8>,
    },
    /// The complete terminal state as a self-contained VT byte stream. The receiver resizes its
    /// emulator to `cols` x `rows`, resets it, feeds `data`, and then applies every following
    /// `PtyOutput`. `seq` is the last output batch included. Sent on attach and whenever the
    /// daemon dropped output because this client fell behind.
    Snapshot {
        session: SessionId,
        seq: u64,
        cols: u16,
        rows: u16,
        data: Vec<u8>,
    },
    CronJobCreated {
        job: CronJobInfo,
    },
    CronJobs {
        jobs: Vec<CronJobInfo>,
    },
    CronJobUpdated {
        job: CronJobInfo,
    },
    CronJobDeleted {
        job: CronJobId,
    },
    CronRuns {
        runs: Vec<CronRunInfo>,
    },
    Timezone {
        name: String,
    },
    GitStatus {
        project: ProjectId,
        /// The pane whose worktree was inspected, or `None` when using the project root.
        session: Option<SessionId>,
        /// The checked-out branch, or `None` on a detached HEAD.
        branch: Option<String>,
        /// Compact git/worktree summary for the inspected directory.
        summary: Option<PaneGitInfo>,
        changes: Vec<GitChange>,
        /// More than `MAX_GIT_CHANGES` files changed; the rest are not listed.
        truncated: bool,
    },
    GitDiff {
        project: ProjectId,
        session: Option<SessionId>,
        path: String,
        staged: bool,
        text: String,
        /// The diff was longer than `MAX_GIT_DIFF` and was cut.
        truncated: bool,
    },
    FsListing {
        project: ProjectId,
        path: String,
        /// Directories first, then files, each group by name.
        entries: Vec<FsEntry>,
        /// More than `MAX_FS_ENTRIES` entries exist; the rest are not listed.
        truncated: bool,
    },
    FsFile {
        project: ProjectId,
        path: String,
        /// Full size of the file on disk.
        size: u64,
        /// The file is longer than what was read.
        truncated: bool,
        /// The content has NUL bytes or is not UTF-8, so `text` is empty.
        binary: bool,
        text: String,
    },
    FsWatching {
        project: ProjectId,
        path: String,
    },
    FsUnwatched {
        project: ProjectId,
        path: String,
    },
    /// The entries of a watched directory changed. Coalesced; a client that misses one still
    /// converges the next time it lists the directory.
    FsChanged {
        project: ProjectId,
        path: String,
    },
    /// Answer to `ReadScreen`. `lines` holds `history` scrollback lines followed by one line
    /// per screen row, each without trailing blanks. The cursor is relative to the screen.
    ScreenText {
        session: SessionId,
        history: u32,
        lines: Vec<String>,
        cursor_col: u16,
        cursor_row: u16,
        alt_screen: bool,
    },
    /// An agent started, changed state or ended in a pane. Sent to every client attached to
    /// the pane, and again after a `Snapshot` so a client that fell behind never misses the
    /// current state.
    AgentStatus {
        session: SessionId,
        agent: AgentKind,
        status: AgentStatus,
    },
    /// The shell ended. `exit_code` is `None` when it was killed by a signal.
    SessionExited {
        session: SessionId,
        exit_code: Option<i32>,
    },
    /// Answer to `InspectTab`.
    TabActivity {
        tab: TabId,
        /// Panes with a running shell.
        terminals: u32,
        /// Names of the other processes started from those panes, background ones included.
        processes: Vec<String>,
    },
    /// Answer to `InspectPane`: the names of the processes other than its shell.
    PaneActivity {
        session: SessionId,
        processes: Vec<String>,
    },
    /// The tab and its panes are gone. Their processes may take a few seconds to end.
    TabClosed {
        tab: TabId,
    },
    /// Closing a pane or tab could not end these processes (pid and name). Sent to the
    /// connection that closed it, some seconds after the answer.
    ProcessesSurvived {
        processes: Vec<(u32, String)>,
    },
    /// Answer to `ListProcesses`.
    Processes {
        processes: Vec<ProcessInfo>,
    },
    /// Answer to `KillSession`.
    SessionKilled {
        session: SessionId,
    },
    /// Answer to `KillCronRun`.
    CronRunKilled {
        run: CronRunId,
    },
    /// A command of `RunCommand` ended, or could not start.
    CommandFinished {
        run: CommandRunId,
        /// `None` if it did not start or was killed; `output` says why.
        exit_code: Option<i32>,
        /// The end of what it printed, errors included.
        output: String,
    },
    /// A launched command exited quickly with an error before the user could see it.
    LaunchFailed {
        session: SessionId,
        exit_code: Option<i32>,
        tail: String,
    },
    /// Answer to `ResolveWindowsPath`.
    WindowsPathResolved {
        linux_path: String,
    },
    /// Answer to `GetWorkbenchLayout` / `SetWorkbenchLayout`.
    WorkbenchLayout {
        json: Option<String>,
    },
    /// Answer to `CloseProject`.
    ProjectClosed {
        project: ProjectId,
    },
    /// Answer to `RemoveProject`.
    ProjectRemoved {
        project: ProjectId,
    },
    /// Answer to `DeleteProjectFolder`.
    ProjectFolderDeleted {
        project: ProjectId,
    },
    /// Answer to `SaveTemplate`.
    TemplateSaved {
        scope: WorkbenchScope,
        template: WorkspaceTemplate,
    },
    /// Answer to `GetTemplate`.
    Template {
        scope: WorkbenchScope,
        template: Option<WorkspaceTemplate>,
    },
    /// Answer to `ApplyTemplate`.
    TemplateApplied {
        project: ProjectId,
        tabs: Vec<TabInfo>,
        panes: Vec<PaneInfo>,
    },
    /// Answer to `SetPanePinned`.
    PanePinned {
        session: SessionId,
        cells: Option<u16>,
    },
    /// Broadcast whenever an agent reports updated status-line telemetry.
    AgentStatusLineChanged {
        session: SessionId,
        status_line: AgentStatusLine,
    },
    /// Answer to `GetAgentUsage`, and sent again when a reading it started, or an agent, brings
    /// newer figures. Only agents with a reading are listed.
    AgentUsage {
        usage: Vec<AgentUsage>,
    },
    /// Broadcast whenever the daemon detects a change in a pane's git or worktree state.
    PaneGitChanged {
        session: SessionId,
        git: Option<PaneGitInfo>,
    },
    /// Answer to `ListWorktrees`.
    Worktrees {
        project: ProjectId,
        worktrees: Vec<WorktreeInfo>,
    },
    /// Answer to `CreateWorktree`.
    WorktreeCreated {
        project: ProjectId,
        worktree: WorktreeInfo,
    },
    /// Answer to `GitFetch`.
    GitFetched {
        project: ProjectId,
        session: Option<SessionId>,
    },
    /// Answer to `ListAgentModels`.
    AgentModels {
        agent: AgentKind,
        models: Vec<AgentModelInfo>,
    },
    /// Answer to `RunCronJob`.
    CronJobTriggered {
        job: CronJobId,
        run: CronRunId,
        pane: Option<SessionId>,
    },
    /// Answer to `ListCronRunArtifacts`.
    CronRunArtifacts {
        run: CronRunId,
        artifacts: Vec<CronArtifactInfo>,
    },
    /// Answer to `ReadCronRunLog`.
    CronRunLog {
        run: CronRunId,
        offset: u64,
        content: String,
        total_size: u64,
    },
    /// Answer to `BrowseDirs`.
    DirsListed {
        path: String,
        parent: Option<String>,
        entries: Vec<String>,
    },
    /// Answer to `ResolveCronArtifactPath`.
    CronArtifactPathResolved {
        run: CronRunId,
        path: String,
        windows_path: String,
    },
    /// Answer to `SubscribeAgentFeed` with the live state of every currently running agent.
    AgentFeedSubscribed {
        states: Vec<AgentFeedItem>,
    },
    /// Answer to `UnsubscribeAgentFeed`.
    AgentFeedUnsubscribed,
    /// Answer to `SendPrompt`.
    PromptSent {
        session: SessionId,
    },
    /// Answer to `LaunchAgent`; the new pane runs detached from the caller.
    AgentLaunched {
        pane: PaneInfo,
        tab: TabInfo,
    },
    /// Answer to `StopAgent`.
    AgentStopped {
        session: SessionId,
        forced: bool,
    },
    /// Answer to `ReadAgentTranscript`. `fallback_screen` holds read-only screen lines when the
    /// pane is a running plain shell or an agent whose transcript file does not exist yet.
    AgentTranscript {
        session: SessionId,
        agent: Option<AgentKind>,
        entries: Vec<ChatEntry>,
        truncated: bool,
        fallback_screen: Option<Vec<String>>,
    },
    /// Broadcast to agent-feed subscribers whenever a pane's structured pending approval dialog
    /// appears, changes, or clears.
    ApprovalChanged {
        session: SessionId,
        approval: Option<PendingApproval>,
    },
    /// Answer to `RespondApproval`.
    ApprovalResponded {
        session: SessionId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum ProtocolError {
    #[error("protocol version mismatch: server speaks {server}, client speaks {client}")]
    VersionMismatch { server: u16, client: u16 },
    #[error("the first message on a connection must be Hello")]
    HandshakeRequired,
    #[error("unexpected message for the current connection state")]
    UnexpectedMessage,
    #[error("no such session: {session:?}")]
    UnknownSession { session: SessionId },
    #[error("invalid terminal size {cols}x{rows}")]
    InvalidSize { cols: u16, rows: u16 },
    #[error("could not start the shell: {reason}")]
    SessionStartFailed { reason: String },
    #[error("session {session:?} is no longer running")]
    SessionClosed { session: SessionId },
    #[error("the program in session {session:?} is not reading its input, so it was not sent")]
    InputBlocked { session: SessionId },
    #[error("no such project: {project:?}")]
    UnknownProject { project: ProjectId },
    #[error("no such tab: {tab:?}")]
    UnknownTab { tab: TabId },
    #[error("invalid layout: {reason}")]
    InvalidLayout { reason: String },
    #[error("invalid name: it must be 1 to {MAX_NAME_LEN} characters without control characters")]
    InvalidName,
    #[error("project root {root:?} must be an existing absolute directory")]
    InvalidRoot { root: String },
    #[error("no such cron job: {job:?}")]
    UnknownCronJob { job: CronJobId },
    #[error("invalid schedule: {reason}")]
    InvalidSchedule { reason: String },
    #[error("unknown time zone {name:?}: use an IANA name such as Europe/Madrid")]
    InvalidTimezone { name: String },
    #[error("{root:?} is not inside a git repository")]
    NotAGitRepository { root: String },
    #[error("git failed: {reason}")]
    GitFailed { reason: String },
    #[error("{path:?} is outside the project")]
    PathOutsideProject { path: String },
    #[error("{path:?} does not exist")]
    FsNotFound { path: String },
    #[error("cannot access {path:?}: {reason}")]
    FsFailed { path: String, reason: String },
    #[error("too many watched directories (at most {MAX_FS_WATCHES} per connection)")]
    TooManyWatches,
    #[error("the workspace database failed: {reason}")]
    Storage { reason: String },
    #[error("PTY payload of {len} bytes exceeds the {MAX_PTY_CHUNK} byte limit")]
    PayloadTooLarge { len: u64 },
    #[error("cannot look up running processes: {reason}")]
    ProcessLookupFailed { reason: String },
    #[error("invalid command: {reason}")]
    InvalidCommand { reason: String },
    #[error("a project already uses that folder: {name}")]
    DuplicateProject { name: String },
    #[error("cannot resolve Windows path {path:?}: {reason}")]
    InvalidWindowsPath { path: String, reason: String },
    #[error("invalid workbench layout: {reason}")]
    InvalidWorkbenchLayout { reason: String },
    #[error("refusing to delete folder: {reason}")]
    UnsafeFolderDelete { reason: String },
    #[error("could not move folder to trash: {reason}")]
    TrashFailed { reason: String },
    #[error("project {project:?} still has running processes")]
    ProjectHasRunningProcesses { project: ProjectId },
    #[error("global cron jobs only run in background mode")]
    GlobalCronCannotUsePane,
    #[error("invalid template: {reason}")]
    InvalidTemplate { reason: String },
    #[error("no template saved for that scope")]
    TemplateNotFound,
    #[error("cannot pin pane: {reason}")]
    InvalidPin { reason: String },
    #[error("invalid worktree: {reason}")]
    InvalidWorktree { reason: String },
    #[error("an interactive prompt or approval dialog is open in session {session:?}; resolve it first")]
    PromptDialogOpen { session: SessionId },
    #[error("session {session:?} has an unsent draft in its input box: {preview:?}")]
    DraftDetected { session: SessionId, preview: String },
    #[error("the pending approval in session {session:?} has already been answered or changed")]
    ApprovalStale { session: SessionId },
    #[error("remote approvals are not supported for the agent running in session {session:?}")]
    ApprovalUnsupported { session: SessionId },
}

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("I/O error while reading or writing a frame: {0}")]
    Io(#[from] io::Error),
    #[error("could not encode or decode the frame payload: {0}")]
    Codec(#[from] postcard::Error),
    #[error("frame of {len} bytes exceeds the {MAX_FRAME_LEN} byte limit")]
    TooLarge { len: u64 },
}

/// Writes one frame and flushes the writer.
pub fn write_frame<T: Serialize, W: Write>(writer: &mut W, message: &T) -> Result<(), FrameError> {
    let payload = postcard::to_allocvec(message)?;
    let len = u64::try_from(payload.len()).map_err(|_| FrameError::TooLarge { len: u64::MAX })?;
    let len32 = u32::try_from(len)
        .ok()
        .filter(|l| *l <= MAX_FRAME_LEN)
        .ok_or(FrameError::TooLarge { len })?;

    let mut frame = Vec::with_capacity(HEADER_LEN + payload.len());
    frame.extend_from_slice(&len32.to_be_bytes());
    frame.extend_from_slice(&payload);
    writer.write_all(&frame)?;
    writer.flush()?;
    Ok(())
}

/// Reads one frame. Returns `Ok(None)` on a clean EOF at a frame boundary;
/// EOF in the middle of a frame is an `UnexpectedEof` error.
pub fn read_frame<T: DeserializeOwned, R: Read>(reader: &mut R) -> Result<Option<T>, FrameError> {
    let mut header = [0u8; HEADER_LEN];
    let mut filled = 0;
    while filled < HEADER_LEN {
        match reader.read(&mut header[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }

    let len = u32::from_be_bytes(header);
    if len > MAX_FRAME_LEN {
        return Err(FrameError::TooLarge {
            len: u64::from(len),
        });
    }
    let mut payload = vec![0u8; len as usize];
    reader.read_exact(&mut payload)?;
    Ok(Some(postcard::from_bytes(&payload)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_error(mut wire: &[u8]) -> FrameError {
        match read_frame::<ClientMessage, _>(&mut wire) {
            Err(err) => err,
            Ok(frame) => panic!("expected a frame error, got {frame:?}"),
        }
    }

    /// A client from any other protocol version must still be able to read the reply that
    /// tells it the versions differ, so these positions are frozen.
    #[test]
    fn the_version_mismatch_reply_keeps_its_wire_encoding() -> Result<(), postcard::Error> {
        let mismatch = ServerMessage::Error(ProtocolError::VersionMismatch {
            server: 8,
            client: 5,
        });
        // [ServerMessage::Error = 2, ProtocolError::VersionMismatch = 0, server, client]
        assert_eq!(postcard::to_allocvec(&mismatch)?, [2, 0, 8, 5]);
        assert_eq!(
            postcard::to_allocvec(&ServerMessage::Hello {
                version: 1,
                daemon_pid: 1
            })?,
            [0, 1, 1]
        );
        assert_eq!(
            postcard::to_allocvec(&ServerMessage::Pong { seq: 3 })?,
            [1, 3]
        );
        Ok(())
    }

    #[test]
    fn frames_round_trip_back_to_back() -> Result<(), FrameError> {
        let mut wire = Vec::new();
        write_frame(
            &mut wire,
            &ClientMessage::Hello {
                version: PROTOCOL_VERSION,
            },
        )?;
        write_frame(&mut wire, &ClientMessage::Ping { seq: 7 })?;

        let mut reader = wire.as_slice();
        assert_eq!(
            read_frame::<ClientMessage, _>(&mut reader)?,
            Some(ClientMessage::Hello {
                version: PROTOCOL_VERSION
            })
        );
        assert_eq!(
            read_frame::<ClientMessage, _>(&mut reader)?,
            Some(ClientMessage::Ping { seq: 7 })
        );
        assert_eq!(read_frame::<ClientMessage, _>(&mut reader)?, None);
        Ok(())
    }

    #[test]
    fn session_messages_round_trip() -> Result<(), FrameError> {
        let session = SessionId(9);
        let messages = [
            ClientMessage::Attach { session },
            ClientMessage::Detach { session },
            ClientMessage::PtyInput {
                session,
                data: b"ls\r".to_vec(),
            },
            ClientMessage::Resize {
                session,
                cols: 80,
                rows: 24,
            },
            ClientMessage::AgentHook {
                session,
                token: "tok-1".to_owned(),
                event: "StopFailure".to_owned(),
                permission_mode: Some("auto".to_owned()),
                error: Some("rate_limit_error".to_owned()),
            },
            ClientMessage::AgentStatusLine {
                session,
                token: "tok-1".to_owned(),
                agent: Some(AgentKind::Agy),
                status_line: Some(AgentStatusLine {
                    model: Some("Opus".to_owned()),
                    effort: Some("high".to_owned()),
                    cycle_mode: None,
                }),
                usage: vec![UsageGroup {
                    name: "Gemini".to_owned(),
                    windows: vec![UsageWindow {
                        kind: UsageWindowKind::Week,
                        remaining_percent: 34,
                        resets_at: Some(1_798_440_509),
                    }],
                }],
            },
            ClientMessage::AgentSession {
                session,
                token: "tok-1".to_owned(),
                session_id: "ses_abc".to_owned(),
            },
            ClientMessage::GetAgentUsage,
        ];
        let mut wire = Vec::new();
        for message in &messages {
            write_frame(&mut wire, message)?;
        }
        let mut reader = wire.as_slice();
        for expected in messages {
            assert_eq!(read_frame::<ClientMessage, _>(&mut reader)?, Some(expected));
        }

        let outputs = [
            ServerMessage::PtyOutput {
                session,
                seq: 3,
                data: vec![0x1b, b'[', b'm', 0xff],
            },
            ServerMessage::Snapshot {
                session,
                seq: 3,
                cols: 80,
                rows: 24,
                data: b"\x1b[Hhi".to_vec(),
            },
        ];
        for output in outputs {
            let mut wire = Vec::new();
            write_frame(&mut wire, &output)?;
            assert_eq!(
                read_frame::<ServerMessage, _>(&mut wire.as_slice())?,
                Some(output)
            );
        }
        Ok(())
    }

    fn leaf(id: u64) -> Layout {
        Layout::Pane(SessionId(id))
    }

    #[test]
    fn splitting_and_removing_panes_keeps_the_tree_consistent() {
        let mut layout = leaf(1);
        assert!(layout.split(SessionId(1), SplitAxis::Horizontal, SessionId(2)));
        assert!(layout.split(SessionId(2), SplitAxis::Vertical, SessionId(3)));
        assert!(!layout.split(SessionId(9), SplitAxis::Vertical, SessionId(4)));
        assert_eq!(layout.panes(), [SessionId(1), SessionId(2), SessionId(3)]);
        assert_eq!(
            layout.validate(&[SessionId(3), SessionId(1), SessionId(2)]),
            Ok(())
        );

        // Closing 2 leaves 1 beside 3: the parent split of 2 collapses into its sibling.
        let layout = layout.without(SessionId(2));
        assert_eq!(
            layout.as_ref().map(Layout::panes),
            Some(vec![SessionId(1), SessionId(3)])
        );
        let layout = layout.and_then(|l| l.without(SessionId(1)));
        assert_eq!(layout, Some(leaf(3)));
        assert_eq!(layout.and_then(|l| l.without(SessionId(3))), None);
    }

    #[test]
    fn invalid_layouts_are_rejected() {
        let split = |ratio, first, second| Layout::Split {
            axis: SplitAxis::Horizontal,
            ratio,
            first: Box::new(first),
            second: Box::new(second),
        };
        let both = [SessionId(1), SessionId(2)];
        assert!(split(500, leaf(1), leaf(2)).validate(&both).is_ok());
        assert!(split(0, leaf(1), leaf(2)).validate(&both).is_err());
        assert!(split(1000, leaf(1), leaf(2)).validate(&both).is_err());
        assert!(
            split(500, leaf(1), leaf(1)).validate(&both).is_err(),
            "duplicate pane"
        );
        assert!(leaf(1).validate(&both).is_err(), "missing pane");
        assert!(
            split(500, leaf(1), leaf(3)).validate(&both).is_err(),
            "foreign pane"
        );

        let mut deep = leaf(1);
        for _ in 0..=MAX_LAYOUT_DEPTH {
            deep = split(500, deep, leaf(1));
        }
        assert!(deep.validate(&[SessionId(1)]).is_err());
    }

    #[test]
    fn workspace_messages_round_trip() -> Result<(), FrameError> {
        let tab = TabInfo {
            id: TabId(2),
            project: ProjectId(1),
            title: "build".to_owned(),
            layout: Some(leaf(5)),
        };
        let messages = [
            ServerMessage::PaneCreated {
                pane: PaneInfo {
                    id: SessionId(5),
                    tab: TabId(2),
                    name: "pane-5".to_owned(),
                    running: true,
                    pinned_cells: None,
                },
                tab: tab.clone(),
            },
            ServerMessage::Tabs { tabs: vec![tab] },
            ServerMessage::Projects {
                projects: vec![ProjectInfo {
                    id: ProjectId(1),
                    name: "trm".to_owned(),
                    root: "/home/u/trm".to_owned(),
                }],
            },
        ];
        for message in messages {
            let mut wire = Vec::new();
            write_frame(&mut wire, &message)?;
            assert_eq!(
                read_frame::<ServerMessage, _>(&mut wire.as_slice())?,
                Some(message)
            );
        }
        Ok(())
    }

    #[test]
    fn oversized_length_is_rejected_before_allocating() {
        let mut wire = (MAX_FRAME_LEN + 1).to_be_bytes().to_vec();
        wire.extend_from_slice(&[0; 8]);
        let err = read_error(&wire);
        assert!(matches!(err, FrameError::TooLarge { .. }), "{err}");
    }

    #[test]
    fn truncated_frames_are_errors_not_eof() {
        let mut wire = Vec::new();
        if let Err(e) = write_frame(&mut wire, &ClientMessage::Ping { seq: 1 }) {
            panic!("{e}");
        }
        for cut in 1..wire.len() {
            let err = read_error(&wire[..cut]);
            assert!(
                matches!(&err, FrameError::Io(e) if e.kind() == io::ErrorKind::UnexpectedEof),
                "cut at {cut}: {err}"
            );
        }
    }

    #[test]
    fn garbage_payload_is_a_codec_error() {
        let mut wire = 1u32.to_be_bytes().to_vec();
        wire.push(0xff);
        let err = read_error(&wire);
        assert!(matches!(err, FrameError::Codec(_)), "{err}");
    }

    #[test]
    fn insert_column_equal_distributes_width_equally() {
        let two = Layout::Pane(SessionId(1)).insert_column_equal(SessionId(2));
        assert_eq!(
            two,
            Layout::Split {
                axis: SplitAxis::Horizontal,
                ratio: 500,
                first: Box::new(Layout::Pane(SessionId(1))),
                second: Box::new(Layout::Pane(SessionId(2))),
            }
        );

        let three = two.insert_column_equal(SessionId(3));
        assert_eq!(
            three,
            Layout::Split {
                axis: SplitAxis::Horizontal,
                ratio: 333,
                first: Box::new(Layout::Pane(SessionId(1))),
                second: Box::new(Layout::Split {
                    axis: SplitAxis::Horizontal,
                    ratio: 500,
                    first: Box::new(Layout::Pane(SessionId(2))),
                    second: Box::new(Layout::Pane(SessionId(3))),
                }),
            }
        );
        assert!(three.is_uniform_axis(SplitAxis::Horizontal));
        assert!(!three.is_uniform_axis(SplitAxis::Vertical));

        let four = three.insert_column_equal(SessionId(4));
        assert_eq!(
            four,
            Layout::Split {
                axis: SplitAxis::Horizontal,
                ratio: 500,
                first: Box::new(Layout::Split {
                    axis: SplitAxis::Horizontal,
                    ratio: 500,
                    first: Box::new(Layout::Pane(SessionId(1))),
                    second: Box::new(Layout::Pane(SessionId(2))),
                }),
                second: Box::new(Layout::Split {
                    axis: SplitAxis::Horizontal,
                    ratio: 500,
                    first: Box::new(Layout::Pane(SessionId(3))),
                    second: Box::new(Layout::Pane(SessionId(4))),
                }),
            }
        );

        let five = four.insert_column_equal(SessionId(5));
        assert_eq!(
            five.panes(),
            vec![
                SessionId(1),
                SessionId(2),
                SessionId(3),
                SessionId(4),
                SessionId(5),
            ]
        );
        assert!(
            five.validate(&[
                SessionId(1),
                SessionId(2),
                SessionId(3),
                SessionId(4),
                SessionId(5),
            ])
            .is_ok()
        );
    }

    #[test]
    fn insert_at_bottom_creates_and_shares_a_full_width_bottom_row() {
        let tree = Layout::Pane(SessionId(1)).insert_at_bottom(SessionId(2));
        assert_eq!(
            tree,
            Layout::Split {
                axis: SplitAxis::Vertical,
                ratio: 650,
                first: Box::new(Layout::Pane(SessionId(1))),
                second: Box::new(Layout::Pane(SessionId(2))),
            }
        );
        let shared = tree.insert_at_bottom(SessionId(3));
        assert_eq!(
            shared,
            Layout::Split {
                axis: SplitAxis::Vertical,
                ratio: 650,
                first: Box::new(Layout::Pane(SessionId(1))),
                second: Box::new(Layout::Split {
                    axis: SplitAxis::Horizontal,
                    ratio: 500,
                    first: Box::new(Layout::Pane(SessionId(2))),
                    second: Box::new(Layout::Pane(SessionId(3))),
                }),
            }
        );
    }

    #[test]
    fn swap_handles_single_two_nested_same_and_invalid_panes() {
        let single = Layout::Pane(SessionId(1));
        assert_eq!(single.swap(SessionId(1), SessionId(1)), single);
        assert_eq!(single.swap(SessionId(1), SessionId(99)), single);

        let two = Layout::Split {
            axis: SplitAxis::Horizontal,
            ratio: 500,
            first: Box::new(Layout::Pane(SessionId(1))),
            second: Box::new(Layout::Pane(SessionId(2))),
        };
        let swapped_two = two.swap(SessionId(1), SessionId(2));
        assert_eq!(swapped_two.panes(), vec![SessionId(2), SessionId(1)]);

        let nested = Layout::Split {
            axis: SplitAxis::Horizontal,
            ratio: 500,
            first: Box::new(Layout::Pane(SessionId(1))),
            second: Box::new(Layout::Split {
                axis: SplitAxis::Vertical,
                ratio: 500,
                first: Box::new(Layout::Pane(SessionId(2))),
                second: Box::new(Layout::Pane(SessionId(3))),
            }),
        };
        let swapped_nested = nested.swap(SessionId(1), SessionId(3));
        assert_eq!(
            swapped_nested.panes(),
            vec![SessionId(3), SessionId(2), SessionId(1)]
        );
        assert!(swapped_nested.validate(&[SessionId(1), SessionId(2), SessionId(3)]).is_ok());
    }

    #[test]
    fn move_to_edge_handles_single_two_nested_and_invalid_panes() {
        let single = Layout::Pane(SessionId(1));
        assert_eq!(single.move_to_edge(SessionId(1), MoveEdge::Bottom), single);

        let nested = Layout::Split {
            axis: SplitAxis::Horizontal,
            ratio: 500,
            first: Box::new(Layout::Pane(SessionId(1))),
            second: Box::new(Layout::Split {
                axis: SplitAxis::Vertical,
                ratio: 500,
                first: Box::new(Layout::Pane(SessionId(2))),
                second: Box::new(Layout::Pane(SessionId(3))),
            }),
        };
        let moved_bottom = nested.move_to_edge(SessionId(1), MoveEdge::Bottom);
        assert_eq!(
            moved_bottom.panes(),
            vec![SessionId(2), SessionId(3), SessionId(1)]
        );
        assert!(moved_bottom.validate(&[SessionId(1), SessionId(2), SessionId(3)]).is_ok());

        let moved_right = nested.move_to_edge(SessionId(2), MoveEdge::Right);
        assert_eq!(
            moved_right.panes(),
            vec![SessionId(1), SessionId(3), SessionId(2)]
        );
        assert!(moved_right.validate(&[SessionId(1), SessionId(2), SessionId(3)]).is_ok());

        assert_eq!(nested.move_to_edge(SessionId(99), MoveEdge::Right), nested);
    }

    #[test]
    fn pane_git_info_detects_non_default_branches_and_round_trips() -> Result<(), FrameError> {
        let mut info = PaneGitInfo {
            cwd: "/repo-wt/fix-auth".to_owned(),
            toplevel: "/repo-wt/fix-auth".to_owned(),
            worktree: Some("fix-auth".to_owned()),
            branch: Some("main".to_owned()),
            detached_oid: None,
            default_branch: Some("main".to_owned()),
            dirty_count: 3,
            stash: 1,
            has_upstream: true,
            ahead: 2,
            behind: 1,
        };
        assert!(!info.is_non_default_branch());
        info.branch = Some("fix/login".to_owned());
        assert!(info.is_non_default_branch());
        info.branch = None;
        info.detached_oid = Some("a1b2c3d".to_owned());
        assert!(info.is_non_default_branch());
        info.default_branch = None;
        info.branch = Some("master".to_owned());
        assert!(!info.is_non_default_branch());

        let msg = ServerMessage::PaneGitChanged {
            session: SessionId(7),
            git: Some(info),
        };
        let mut wire = Vec::new();
        write_frame(&mut wire, &msg)?;
        assert_eq!(
            read_frame::<ServerMessage, _>(&mut wire.as_slice())?,
            Some(msg)
        );
        Ok(())
    }

    #[test]
    fn cron_command_length_is_limited_by_how_it_is_launched() {
        let shell = |len| CronCommand::shell("a".repeat(len));
        let (background, pane) = (CronMode::Background, CronMode::PersistentPane);
        assert!(shell(MAX_CRON_COMMAND_LEN).validate(background).is_ok());
        assert!(shell(MAX_CRON_COMMAND_LEN + 1).validate(background).is_err());
        assert!(shell(MAX_CRON_TYPED_LEN).validate(pane).is_ok());
        assert!(shell(MAX_CRON_TYPED_LEN + 1).validate(pane).is_err());

        // An agent gets its prompt as an argument in both modes; its options count too.
        let agent = |len| {
            let spec = AgentCronCommand::new(AgentKind::Claude, "a".repeat(len));
            CronCommand::Agent(Box::new(spec))
        };
        for mode in [background, pane] {
            assert!(agent(100_000).validate(mode).is_ok());
            assert!(agent(MAX_CRON_COMMAND_LEN).validate(mode).is_err());
        }
    }

    #[test]
    fn cron_command_renders_shell_and_agent_argv_cleanly() -> Result<(), FrameError> {
        let shell_sudo = CronCommand::Shell {
            command: "apt update".to_owned(),
            sudo: true,
        };
        assert_eq!(
            shell_sudo.to_shell_line(CronMode::Background),
            "sudo -n apt update"
        );
        assert_eq!(
            shell_sudo.to_shell_line(CronMode::PersistentPane),
            "sudo apt update"
        );
        assert_eq!(shell_sudo.agent_argv(CronMode::PersistentPane), None);

        let mut claude = AgentCronCommand::new(AgentKind::Claude, "review PRs");
        claude.model = Some("sonnet".to_owned());
        claude.effort = Some("high".to_owned());
        claude.permission = CronPermission::AcceptEdits;
        claude.worktree = true;
        claude.no_session_persistence = true;
        claude.deny_prompts = true;
        claude.output_format = Some("json".to_owned());
        let claude_cmd = CronCommand::Agent(Box::new(claude));

        assert_eq!(
            claude_cmd.to_shell_line(CronMode::Background),
            "claude --model sonnet --effort high --permission-mode acceptEdits --worktree --no-session-persistence --permission-prompts none --output-format json -p 'review PRs'"
        );
        assert_eq!(
            claude_cmd.agent_argv(CronMode::PersistentPane),
            Some(vec![
                "claude".to_owned(),
                "--model".to_owned(),
                "sonnet".to_owned(),
                "--effort".to_owned(),
                "high".to_owned(),
                "--permission-mode".to_owned(),
                "acceptEdits".to_owned(),
                "--worktree".to_owned(),
                "--".to_owned(),
                "review PRs".to_owned(),
            ])
        );

        // A prompt that starts with a dash is not a flag.
        let list = AgentCronCommand::new(AgentKind::Claude, "- check logs");
        assert_eq!(
            CronCommand::Agent(Box::new(list)).agent_argv(CronMode::PersistentPane),
            Some(vec![
                "claude".to_owned(),
                "--".to_owned(),
                "- check logs".to_owned(),
            ])
        );

        let mut agy = AgentCronCommand::new(AgentKind::Agy, "check 'logs'");
        agy.model = Some("gemini-4-neon-high".to_owned());
        agy.permission = CronPermission::Plan;
        agy.sandbox = true;
        agy.no_server = true;
        let agy_cmd = CronCommand::Agent(Box::new(agy));
        assert_eq!(
            agy_cmd.to_shell_line(CronMode::Background),
            "agy --model gemini-4-neon-high --mode plan --sandbox --no-server -p 'check '\\''logs'\\'''"
        );
        assert_eq!(
            agy_cmd.agent_argv(CronMode::PersistentPane),
            Some(vec![
                "agy".to_owned(),
                "--model".to_owned(),
                "gemini-4-neon-high".to_owned(),
                "--mode".to_owned(),
                "plan".to_owned(),
                "--sandbox".to_owned(),
                "--no-server".to_owned(),
                "--prompt-interactive".to_owned(),
                "check 'logs'".to_owned(),
            ])
        );

        let mut opencode = AgentCronCommand::new(AgentKind::Opencode, "- check logs");
        opencode.permission = CronPermission::Auto;
        assert_eq!(
            CronCommand::Agent(Box::new(opencode.clone())).agent_argv(CronMode::PersistentPane),
            Some(vec![
                "opencode".to_owned(),
                "--standalone".to_owned(),
                "--auto".to_owned(),
                "--prompt=- check logs".to_owned(),
            ])
        );
        opencode.permission = CronPermission::Plan;
        opencode.model = Some("opencode/big-pickle".to_owned());
        opencode.output_format = Some("json".to_owned());
        let opencode_cmd = CronCommand::Agent(Box::new(opencode));
        assert_eq!(
            opencode_cmd.to_shell_line(CronMode::Background),
            "opencode run --standalone --agent plan --model opencode/big-pickle --format json -- '- check logs'"
        );
        assert!(opencode_cmd.validate(CronMode::Background).is_ok());
        assert!(opencode_cmd.validate(CronMode::PersistentPane).is_err());

        // Wire round-trip preserves every structured field losslessly.
        let req = ClientMessage::CreateCronJob {
            project: None,
            name: "audit".to_owned(),
            schedule: "every 1h".to_owned(),
            command: claude_cmd,
            mode: CronMode::Background,
        };
        let mut wire = Vec::new();
        write_frame(&mut wire, &req)?;
        assert_eq!(
            read_frame::<ClientMessage, _>(&mut wire.as_slice())?,
            Some(req)
        );
        Ok(())
    }

    #[test]
    fn agent_feed_prompt_and_launch_messages_round_trip() -> Result<(), FrameError> {
        let session = SessionId(11);
        let client_msgs = [
            ClientMessage::SubscribeAgentFeed,
            ClientMessage::UnsubscribeAgentFeed,
            ClientMessage::SendPrompt {
                session,
                text: "line 1\nline 2".to_owned(),
                force: false,
            },
            ClientMessage::LaunchAgent {
                project: ProjectId(2),
                tab: Some(TabId(3)),
                name: Some("worker".to_owned()),
                agent: AgentKind::Claude,
                prompt: Some("run tests".to_owned()),
                model: Some("sonnet".to_owned()),
                effort: Some("medium".to_owned()),
                permission: CronPermission::AcceptEdits,
                cwd: None,
            },
            ClientMessage::StopAgent {
                session,
                force: true,
            },
            ClientMessage::ReadAgentTranscript {
                session,
                max_items: 100,
            },
            ClientMessage::RespondApproval {
                session,
                fingerprint: "0123456789abcdef".to_owned(),
                option_index: 0,
                text: Some("use cookies".to_owned()),
            },
        ];
        for msg in client_msgs {
            let mut wire = Vec::new();
            write_frame(&mut wire, &msg)?;
            assert_eq!(
                read_frame::<ClientMessage, _>(&mut wire.as_slice())?,
                Some(msg)
            );
        }

        let server_msgs = [
            ServerMessage::AgentFeedSubscribed {
                states: vec![AgentFeedItem {
                    session,
                    agent: AgentKind::Agy,
                    status: AgentStatus::WaitingShells,
                    status_line: Some(AgentStatusLine {
                        model: Some("Gemini Neon".to_owned()),
                        effort: Some("high".to_owned()),
                        cycle_mode: Some("accept-edits".to_owned()),
                    }),
                    pending_approval: None,
                }],
            },
            ServerMessage::AgentFeedUnsubscribed,
            ServerMessage::PromptSent { session },
            ServerMessage::AgentStopped {
                session,
                forced: true,
            },
            ServerMessage::Error(ProtocolError::PromptDialogOpen { session }),
            ServerMessage::Error(ProtocolError::DraftDetected {
                session,
                preview: "half typed".to_owned(),
            }),
            ServerMessage::AgentTranscript {
                session,
                agent: Some(AgentKind::Claude),
                entries: vec![
                    ChatEntry {
                        index: 1,
                        role: ChatRole::User,
                        text: "hello".to_owned(),
                        tool_name: None,
                        tool_detail: None,
                        is_error: false,
                        timestamp: Some("2026-01-01T00:00:00Z".to_owned()),
                    },
                    ChatEntry {
                        index: 2,
                        role: ChatRole::Tool,
                        text: "cargo test".to_owned(),
                        tool_name: Some("Bash".to_owned()),
                        tool_detail: Some("1 test failed".to_owned()),
                        is_error: true,
                        timestamp: None,
                    },
                ],
                truncated: true,
                fallback_screen: None,
            },
            ServerMessage::ApprovalChanged {
                session,
                approval: Some(PendingApproval {
                    session,
                    agent: AgentKind::Claude,
                    kind: ApprovalKind::Permission,
                    fingerprint: "0123456789abcdef".to_owned(),
                    title: "Do you want to proceed?".to_owned(),
                    body: Some("Bash command\ncargo test".to_owned()),
                    options: vec![
                        ApprovalOption {
                            index: 0,
                            label: "Yes".to_owned(),
                            description: None,
                            accepts_text: false,
                        },
                        ApprovalOption {
                            index: 1,
                            label: "No".to_owned(),
                            description: None,
                            accepts_text: false,
                        },
                    ],
                }),
            },
            ServerMessage::ApprovalResponded { session },
            ServerMessage::Error(ProtocolError::ApprovalStale { session }),
            ServerMessage::Error(ProtocolError::ApprovalUnsupported { session }),
        ];
        for msg in server_msgs {
            let mut wire = Vec::new();
            write_frame(&mut wire, &msg)?;
            assert_eq!(
                read_frame::<ServerMessage, _>(&mut wire.as_slice())?,
                Some(msg)
            );
        }
        Ok(())
    }

    #[test]
    fn agent_session_id_validation_rejects_traversal_and_flags() {
        assert!(is_valid_agent_session_id("6766e481-e900-4b12-b022-8318adb55201"));
        assert!(is_valid_agent_session_id("sess_01.a"));
        for bad in ["", ".", "..", "-resume", "a/b", "a\\b", "a b", "a\nb", "a\0b"] {
            assert!(!is_valid_agent_session_id(bad), "should reject {bad:?}");
        }
    }
}
