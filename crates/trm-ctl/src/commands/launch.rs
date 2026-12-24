//! What a pane or a scheduled job runs, for `trm open` and `trm cron`.

use clap::{Args, ValueEnum};
use trm_proto::{AgentCronCommand, AgentKind, CronCommand, CronMode, CronPermission};

use crate::CtlError;

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Program {
    Claude,
    Agy,
    Opencode,
    Shell,
}

impl Program {
    pub fn agent(self) -> Option<AgentKind> {
        match self {
            Self::Claude => Some(AgentKind::Claude),
            Self::Agy => Some(AgentKind::Agy),
            Self::Opencode => Some(AgentKind::Opencode),
            Self::Shell => None,
        }
    }

    /// The command that runs `text` in it.
    pub fn command(self, text: &str) -> CronCommand {
        match self.agent() {
            None => CronCommand::shell(text),
            Some(agent) => CronCommand::Agent(Box::new(AgentCronCommand::new(agent, text))),
        }
    }
}

#[derive(Args)]
pub struct AgentOptions {
    /// Model of the agent (opencode only takes it in background jobs).
    #[arg(long)]
    model: Option<String>,
    /// Reasoning effort of the agent (claude and agy).
    #[arg(long)]
    effort: Option<Effort>,
    /// Permission mode of the agent (in a pane, opencode only takes `auto`).
    #[arg(long)]
    mode: Option<Mode>,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Effort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl Effort {
    fn name(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Mode {
    /// Asks for each permission.
    Standard,
    Auto,
    AcceptEdits,
    Plan,
}

impl Mode {
    fn permission(self) -> CronPermission {
        match self {
            Self::Standard => CronPermission::Standard,
            Self::Auto => CronPermission::Auto,
            Self::AcceptEdits => CronPermission::AcceptEdits,
            Self::Plan => CronPermission::Plan,
        }
    }
}

impl AgentOptions {
    /// Sets the options that were given. Those the program would ignore are refused.
    pub fn apply(self, command: &mut CronCommand, mode: CronMode) -> Result<(), CtlError> {
        let spec = match command {
            CronCommand::Agent(spec) => spec,
            CronCommand::Shell { .. }
                if self.model.is_some() || self.effort.is_some() || self.mode.is_some() =>
            {
                return Err(CtlError::Usage(
                    "a shell takes no --model, --effort or --mode".to_owned(),
                ));
            }
            CronCommand::Shell { .. } => return Ok(()),
        };
        if let Some(model) = self.model {
            spec.model = Some(model);
        }
        if let Some(effort) = self.effort {
            spec.effort = Some(effort.name().to_owned());
        }
        if let Some(mode) = self.mode {
            spec.permission = mode.permission();
        }
        let unsupported = (spec.model.is_some() && !spec.agent.supports_model(mode))
            || (spec.effort.is_some() && !spec.agent.supports_effort(mode))
            || !spec
                .agent
                .supported_permissions(mode)
                .contains(&spec.permission);
        if !unsupported {
            return Ok(());
        }
        let refused = match (spec.agent, mode) {
            (AgentKind::Opencode, CronMode::PersistentPane) => {
                "in a pane, opencode takes no --model or --effort, and only --mode auto"
            }
            (AgentKind::Opencode, CronMode::Background) => {
                "opencode takes no --effort or --mode accept-edits"
            }
            _ => "this agent does not support the requested option in this mode",
        };
        Err(CtlError::Usage(refused.to_owned()))
    }
}
