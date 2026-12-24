//! Unified `AgentKind`-based pane launch and restart command preparation.
//!
//! Used by `session.rs` for `trm open`, persistent-pane crons, and daemon restarts so inline
//! settings, OpenCode plugin injection, and session-resume flag tables live in one place.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use trm_proto::AgentKind;

use super::{agy, basename, claude, opencode, read_statusline_command};

/// Injects inline hooks/statusline (`--settings` for Claude/Agy) or the TUI plugin
/// (`OPENCODE_CLI_CONFIG_CONTENT` + `--standalone` for OpenCode) into an interactive pane command.
pub fn prepare_pane_launch(
    argv: &mut Vec<String>,
    command: &mut Command,
    trm_exe: Option<&Path>,
    state_dir: Option<&Path>,
) {
    let Some(first) = argv.first() else {
        return;
    };
    let Some(kind) = AgentKind::from_name(basename(first)) else {
        return;
    };
    match kind {
        AgentKind::Claude | AgentKind::Agy => {
            let Some(trm) = trm_exe else {
                return;
            };
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let settings = match kind {
                AgentKind::Claude => {
                    let orig = home.as_ref().and_then(|h| {
                        read_statusline_command(&h.join(".claude/settings.json"))
                    });
                    claude::hooks_settings(trm, orig.as_deref())
                }
                AgentKind::Agy => {
                    let orig = home.as_ref().and_then(|h| {
                        read_statusline_command(&h.join(".gemini/antigravity-cli/settings.json"))
                    });
                    agy::statusline_settings(trm, orig.as_deref())
                }
                AgentKind::Opencode => return,
            };
            // Insert right after the binary so any trailing positional prompt stays intact.
            argv.splice(1..1, ["--settings".to_owned(), settings]);
        }
        AgentKind::Opencode if opencode::is_tui(argv) => {
            opencode::use_private_server(argv);
            if let (Some(trm), Some(state_dir)) = (trm_exe, state_dir) {
                match opencode::cli_config(state_dir, trm) {
                    Ok(config) => {
                        command.env(opencode::CLI_CONFIG_VAR, config);
                    }
                    Err(e) => eprintln!(
                        "trm-daemon: opencode starts without the trm plugin, status comes from its screen: {e}"
                    ),
                }
            }
        }
        AgentKind::Opencode => {}
    }
}

/// Rebuilds a pane's startup `command` after a daemon restart so interactive agents keep their
/// flags and resume their persisted conversation (`agent_session_id`), while one-shot prompts and
/// non-agent commands are dropped.
pub fn restart_command(
    command: Option<Vec<String>>,
    agent_session_id: Option<&str>,
) -> (Option<Vec<String>>, bool) {
    let Some(argv) = command else {
        return (None, false);
    };
    let Some(first) = argv.first() else {
        return (None, false);
    };
    let Some(kind) = AgentKind::from_name(basename(first)) else {
        return (None, false);
    };
    let (resume_flag, value_flags, bool_flags): (&str, &[&str], &[&str]) = match kind {
        AgentKind::Claude => (
            "--resume",
            &["--permission-mode", "--model", "--effort", "--agent"],
            &["--dangerously-skip-permissions"],
        ),
        AgentKind::Agy => (
            "--resume",
            &["--mode", "--model", "--effort", "--agent"],
            &["--dangerously-skip-permissions", "--sandbox"],
        ),
        AgentKind::Opencode => ("--session", &[], &["--auto", "--standalone"]),
    };
    let mut restarted = vec![first.clone()];
    let rest = &argv[1..];
    let mut i = 0;
    while i < rest.len() {
        let arg = &rest[i];
        if arg == "--" {
            break;
        }
        if value_flags.contains(&arg.as_str()) {
            if let Some(val) = rest.get(i + 1) {
                restarted.push(arg.clone());
                restarted.push(val.clone());
                i += 2;
                continue;
            }
        } else if value_flags
            .iter()
            .any(|flag| arg.strip_prefix(flag).is_some_and(|s| s.starts_with('=')))
            || bool_flags.contains(&arg.as_str())
        {
            restarted.push(arg.clone());
        }
        i += 1;
    }
    if let Some(id) = agent_session_id.filter(|id| trm_proto::is_valid_agent_session_id(id)) {
        restarted.push(resume_flag.to_owned());
        restarted.push(id.to_owned());
        (Some(restarted), true)
    } else {
        (Some(restarted), false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_command_preserves_agent_flags_and_attaches_resume_id() {
        let argv = |parts: &[&str]| parts.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let (cmd, resumed) = restart_command(
            Some(argv(&[
                "claude",
                "--model",
                "opus",
                "--effort=high",
                "--permission-mode",
                "auto",
                "--",
                "initial prompt",
            ])),
            Some("sess-42"),
        );
        assert!(resumed);
        assert_eq!(
            cmd,
            Some(argv(&[
                "claude",
                "--model",
                "opus",
                "--effort=high",
                "--permission-mode",
                "auto",
                "--resume",
                "sess-42",
            ]))
        );

        let (shell_cmd, shell_resumed) = restart_command(Some(argv(&["bash", "-l"])), Some("s1"));
        assert!(!shell_resumed);
        assert_eq!(shell_cmd, None);
    }
}
