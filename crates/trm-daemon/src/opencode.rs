//! OpenCode adapter: loads trm's status plugin into the TUIs trm launches, and reads the
//! screen of the ones typed by hand.
//!
//! OpenCode has no `--settings` flag. Its counterpart is `OPENCODE_CLI_CONFIG_CONTENT`, inline
//! JSON merged over the user's `cli.json` for one process. Arrays in it replace the user's, so
//! their `plugins` are read (never written) and repeated in front of ours.

use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde_json::{Value, json};
use trm_proto::{AgentModelInfo, AgentStatus, AgentStatusLine};

/// Inline CLI settings for one OpenCode process.
pub const CLI_CONFIG_VAR: &str = "OPENCODE_CLI_CONFIG_CONTENT";

const PLUGIN_SOURCE: &str = include_str!("../assets/opencode/tui.ts");

/// Whether `argv` starts the full-screen interface, as opposed to a subcommand such as `run`.
pub fn is_tui(argv: &[String]) -> bool {
    argv.first()
        .is_some_and(|program| program.rsplit('/').next() == Some("opencode"))
        && argv.get(1).is_none_or(|arg| arg.starts_with('-'))
}

/// Gives the TUI in `argv` a private server. The shared background service would otherwise be
/// started by, and die with, whichever pane happened to need it first.
pub fn use_private_server(argv: &mut Vec<String>) {
    let chosen = argv
        .iter()
        .any(|arg| arg == "--standalone" || arg == "--server" || arg.starts_with("--server="));
    if !chosen {
        argv.insert(1, "--standalone".to_owned());
    }
}

/// Installs the status plugin in `state_dir` and returns the [`CLI_CONFIG_VAR`] value that
/// loads it on top of the user's own plugins.
pub fn cli_config(state_dir: &Path, trm_exe: &Path) -> io::Result<String> {
    let mut plugins = match user_config_dir() {
        Some(dir) => user_plugins(&dir)?,
        None => Vec::new(),
    };
    let plugin = install_plugin(state_dir)?;
    plugins.push(json!({ "package": plugin, "options": { "trm": trm_exe } }));
    Ok(json!({ "plugins": plugins }).to_string())
}

fn install_plugin(state_dir: &Path) -> io::Result<PathBuf> {
    let dir = state_dir.join("opencode-plugin");
    let file = dir.join("tui.ts");
    if !fs::read_to_string(&file).is_ok_and(|current| current == PLUGIN_SOURCE) {
        fs::create_dir_all(&dir)?;
        fs::write(&file, PLUGIN_SOURCE)?;
    }
    Ok(dir)
}

fn user_config_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .map(|dir| dir.join("opencode"))
}

/// The `plugins` of the user's `cli.json`, with relative paths made absolute because inline
/// settings have no directory of their own. An unreadable file is an error: guessing would
/// silently turn the user's plugins off.
fn user_plugins(config_dir: &Path) -> io::Result<Vec<Value>> {
    let raw = match fs::read_to_string(config_dir.join("cli.json")) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let config: Value = serde_json::from_str(&raw)?;
    let mut plugins = config
        .get("plugins")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for plugin in &mut plugins {
        let specifier = match plugin {
            Value::Object(entry) => entry.get_mut("package"),
            other => Some(other),
        };
        if let Some(Value::String(path)) = specifier
            && (path.starts_with("./") || path.starts_with("../"))
        {
            *path = config_dir.join(&*path).to_string_lossy().into_owned();
        }
    }
    Ok(plugins)
}

/// The agent's state from the text on its screen.
pub fn classify(screen: &[String]) -> AgentStatus {
    let bottom: Vec<String> = screen
        .iter()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .take(4)
        .map(|line| line.to_lowercase())
        .collect();
    let shows = |words: [&str; 2]| {
        bottom
            .iter()
            .any(|line| words.iter().all(|word| line.contains(word)))
    };
    if shows(["allow once", "reject"]) || shows(["enter submit", "esc dismiss"]) {
        AgentStatus::WaitingApproval
    } else if shows(["esc ", "interrupt"]) {
        AgentStatus::Working
    } else if crate::agents::is_rate_limited(&bottom) {
        AgentStatus::RateLimited
    } else {
        AgentStatus::Idle
    }
}

/// Reads `┃  Plan · Big Pickle OpenCode`, the last line of the input box. While models load it
/// holds a "Connect a provider" hint instead of a model.
pub fn parse_screen(screen: &[String]) -> Option<AgentStatusLine> {
    let border = screen
        .iter()
        .rposition(|line| line.trim_start().starts_with("╹▀"))?;
    let line = screen.get(border.checked_sub(1)?)?;
    let (agent, model) = line.trim().strip_prefix('┃')?.split_once(" · ")?;
    if model.contains("Connect a provider") {
        return None;
    }
    let agent = agent.trim().to_lowercase();
    Some(AgentStatusLine {
        model: Some(model.trim().to_owned()),
        effort: None,
        cycle_mode: (agent != "build").then_some(agent),
    })
}

/// Models offered by `opencode models`.
pub fn detect_models() -> Vec<AgentModelInfo> {
    let output = Command::new("opencode")
        .args(["models", "--standalone"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match output {
        Ok(out) if out.status.success() => parse_models(&String::from_utf8_lossy(&out.stdout)),
        _ => Vec::new(),
    }
}

/// Parses `<provider>/<model>` lines, ignoring anything else.
fn parse_models(stdout: &str) -> Vec<AgentModelInfo> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|line| line.contains('/') && !line.contains(char::is_whitespace))
        .map(|id| AgentModelInfo {
            id: id.to_owned(),
            label: id.to_owned(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    fn argv(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    // Screens captured from OpenCode 2.6.0.
    const IDLE: &str = "  ┃  Run the shell command: echo hi\n     hi\n     Build · Big Pickle · 35.3s · 33.2 tok/s\n  ┃\n  ┃  Plan · Big Pickle OpenCode\n  ╹▀▀▀▀▀▀▀▀\n  /tmp/proj:main             5.3K (3%) · 98% cache  ctrl+p commands\n";
    const WORKING: &str = "  ┃\n  ┃  Build · Big Pickle OpenCode\n  ╹▀▀▀▀▀▀▀▀\n   ⬝⬝⬝⬝⬝⬝■■ esc interrupt       5.5K (3%) · 95% cache  ctrl+p commands\n";
    const PERMISSION: &str = "  ┃  ⠼ echo hi\n  ┃  △ Permission required\n  ┃\n  ┃  $ echo hi\n  ┃\n  ┃   Allow once   Always allow   Reject      ctrl+f fullscreen  ⇆ select  enter confirm\n  ┃\n";
    const QUESTION: &str = "  ┃  red or blue?\n  ┃  1. Red\n  ┃  3. Type your own answer\n  ┃\n  ┃  ↑↓ select  enter submit  esc dismiss\n  ┃\n";

    #[test]
    fn classifies_captured_screens() {
        assert_eq!(classify(&lines(IDLE)), AgentStatus::Idle);
        assert_eq!(classify(&lines(WORKING)), AgentStatus::Working);
        assert_eq!(classify(&lines(PERMISSION)), AgentStatus::WaitingApproval);
        assert_eq!(classify(&lines(QUESTION)), AgentStatus::WaitingApproval);
    }

    #[test]
    fn reads_model_and_agent_from_the_input_box() {
        let plan = parse_screen(&lines(IDLE)).unwrap_or_default();
        assert_eq!(plan.model.as_deref(), Some("Big Pickle OpenCode"));
        assert_eq!(plan.cycle_mode.as_deref(), Some("plan"));
        let build = parse_screen(&lines(WORKING)).unwrap_or_default();
        assert_eq!(build.cycle_mode, None);
        assert_eq!(parse_screen(&lines(PERMISSION)), None);
        let loading = "  ┃  Build · No provider selected Connect a provider\n  ╹▀▀▀▀\n";
        assert_eq!(parse_screen(&lines(loading)), None);
    }

    #[test]
    fn only_the_tui_gets_a_private_server_unless_one_was_chosen() {
        assert!(is_tui(&argv(&["/usr/bin/opencode"])));
        assert!(is_tui(&argv(&["opencode", "--auto"])));
        assert!(!is_tui(&argv(&["opencode", "run", "hi"])));
        assert!(!is_tui(&argv(&["claude"])));

        let mut plain = argv(&["opencode", "--auto"]);
        use_private_server(&mut plain);
        assert_eq!(plain, argv(&["opencode", "--standalone", "--auto"]));
        let mut remote = argv(&["opencode", "--server", "http://host"]);
        use_private_server(&mut remote);
        assert_eq!(remote, argv(&["opencode", "--server", "http://host"]));
    }

    #[test]
    fn user_plugins_are_kept_with_absolute_paths() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        assert!(user_plugins(dir.path())?.is_empty(), "no cli.json");

        let file = dir.path().join("cli.json");
        fs::write(
            &file,
            r#"{"plugins":["pkg","-team.*","./a",{"package":"../b","options":{"x":1}}]}"#,
        )?;
        let at = |path: &str| dir.path().join(path).to_string_lossy().into_owned();
        assert_eq!(
            user_plugins(dir.path())?,
            vec![
                json!("pkg"),
                json!("-team.*"),
                json!(at("./a")),
                json!({"package": at("../b"), "options": {"x": 1}}),
            ]
        );

        fs::write(&file, "{ // comment\n}")?;
        assert!(user_plugins(dir.path()).is_err());
        Ok(())
    }

    #[test]
    fn parse_models_keeps_only_model_ids() {
        let models = parse_models("Loading models...\nopencode/big-pickle\n\nopenrouter/a/b\n");
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["opencode/big-pickle", "openrouter/a/b"]);
    }

    #[test]
    fn classifies_opencode_rate_limit() {
        let limited = [
            "Error: Rate limit exceeded (too many requests)".to_owned(),
            "ctrl+p commands".to_owned(),
        ];
        assert_eq!(classify(&limited), AgentStatus::RateLimited);

        let working = [
            "Error: Rate limit exceeded".to_owned(),
            "esc interrupt".to_owned(),
        ];
        assert_eq!(classify(&working), AgentStatus::Working);
    }
}
