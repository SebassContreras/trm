//! Shared agent capability metadata and telemetry normalization helpers.
//!
//! Keeps per-agent rules (effort normalization, supported permissions, output formats, model/effort
//! availability per execution mode) in one OS-free place so `trm-daemon`, `trm-ctl`, and `trm-ui`
//! never drift.

use crate::{AgentKind, CronMode, CronPermission};

/// Canonical reasoning effort levels accepted by `claude` and `agy`.
pub const EFFORT_LEVELS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// Normalizes a reasoning effort string to its canonical lowercase token.
pub fn normalize_effort(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "low" => Some("low"),
        "medium" | "med" => Some("medium"),
        "high" => Some("high"),
        "xhigh" | "extra high" | "extra-high" => Some("xhigh"),
        "max" => Some("max"),
        _ => None,
    }
}

/// Strips a trailing ` (Low|Medium|High|XHigh|Max)` effort suffix from a model display name.
pub fn strip_effort_suffix(model: &str) -> Option<(&str, &'static str)> {
    let trimmed = model.trim();
    let open = trimmed.rfind(" (")?;
    let rest = trimmed.get(open + 2..)?;
    let inner = rest.strip_suffix(')')?;
    let effort = normalize_effort(inner)?;
    let name = trimmed[..open].trim();
    (!name.is_empty()).then_some((name, effort))
}

impl AgentKind {
    /// Parses a CLI binary or `--agent` name into its [`AgentKind`].
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim() {
            "claude" => Some(Self::Claude),
            "agy" => Some(Self::Agy),
            "opencode" => Some(Self::Opencode),
            _ => None,
        }
    }

    /// Permission modes accepted by `self` in `mode`.
    pub fn supported_permissions(self, mode: CronMode) -> &'static [CronPermission] {
        match self {
            Self::Agy => &[
                CronPermission::Standard,
                CronPermission::Auto,
                CronPermission::AcceptEdits,
                CronPermission::Plan,
            ],
            Self::Claude => &[
                CronPermission::Standard,
                CronPermission::Auto,
                CronPermission::AcceptEdits,
                CronPermission::Plan,
                CronPermission::DontAsk,
            ],
            Self::Opencode => match mode {
                CronMode::Background => &[
                    CronPermission::Standard,
                    CronPermission::Auto,
                    CronPermission::Plan,
                ],
                CronMode::PersistentPane => &[CronPermission::Standard, CronPermission::Auto],
            },
        }
    }

    /// Output formats accepted by `self` in background jobs (`None` means plain text).
    pub fn supported_output_formats(self) -> &'static [Option<&'static str>] {
        match self {
            Self::Claude | Self::Agy => &[None, Some("json"), Some("stream-json")],
            Self::Opencode => &[None, Some("json")],
        }
    }

    /// Whether `self` accepts a `--model` flag in `mode`.
    pub fn supports_model(self, mode: CronMode) -> bool {
        match self {
            Self::Claude | Self::Agy => true,
            Self::Opencode => mode == CronMode::Background,
        }
    }

    /// Whether `self` accepts an `--effort` flag in `mode`.
    pub fn supports_effort(self, _mode: CronMode) -> bool {
        matches!(self, Self::Claude | Self::Agy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_effort_variants_and_strips_suffixes() {
        assert_eq!(normalize_effort("Low"), Some("low"));
        assert_eq!(normalize_effort(" med "), Some("medium"));
        assert_eq!(normalize_effort("Extra-High"), Some("xhigh"));
        assert_eq!(normalize_effort("extra high"), Some("xhigh"));
        assert_eq!(normalize_effort("MAX"), Some("max"));
        assert_eq!(normalize_effort("turbo"), None);

        assert_eq!(
            strip_effort_suffix("Gemini Neon (High)"),
            Some(("Gemini Neon", "high"))
        );
        assert_eq!(
            strip_effort_suffix("Gemini Helium (Extra High)"),
            Some(("Gemini Helium", "xhigh"))
        );
        assert_eq!(strip_effort_suffix(" (high)"), None);
        assert_eq!(strip_effort_suffix("Opus 4.6"), None);
    }

    #[test]
    fn agent_capabilities_match_cli_contracts() {
        assert_eq!(AgentKind::from_name("claude"), Some(AgentKind::Claude));
        assert_eq!(AgentKind::from_name("agy"), Some(AgentKind::Agy));
        assert_eq!(AgentKind::from_name("opencode"), Some(AgentKind::Opencode));
        assert_eq!(AgentKind::from_name("bash"), None);

        assert!(!AgentKind::Opencode.supports_model(CronMode::PersistentPane));
        assert!(AgentKind::Opencode.supports_model(CronMode::Background));
        assert!(!AgentKind::Opencode.supports_effort(CronMode::Background));
        assert!(
            AgentKind::Claude
                .supported_permissions(CronMode::Background)
                .contains(&CronPermission::DontAsk)
        );
        assert!(
            !AgentKind::Opencode
                .supported_permissions(CronMode::PersistentPane)
                .contains(&CronPermission::Plan)
        );
    }
}
