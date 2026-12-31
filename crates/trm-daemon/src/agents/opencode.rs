//! OpenCode adapter: loads trm's status plugin into the TUIs trm launches, and reads the
//! screen of the ones typed by hand.
//!
//! OpenCode has no `--settings` flag. Its counterpart is `OPENCODE_CLI_CONFIG_CONTENT`, inline
//! JSON merged over the user's `cli.json` for one process. Arrays in it replace the user's, so
//! their `plugins` are read (never written) and repeated in front of ours.

use std::{
    fs::{self, OpenOptions},
    io::{self, Write as _},
    os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

use serde_json::{Value, json};
use trm_proto::{AgentModelInfo, AgentStatus, AgentStatusLine};

use super::screen::is_rate_limited_screen;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Inline CLI settings for one OpenCode process.
pub const CLI_CONFIG_VAR: &str = "OPENCODE_CLI_CONFIG_CONTENT";

const PLUGIN_SOURCE: &str = include_str!("../../assets/opencode/tui.ts");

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

/// Private directory inside `trm-daemon`'s state directory where `tui.ts` writes bounded
/// JSONL chat transcripts for OpenCode sessions.
pub fn transcripts_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("opencode-transcripts")
}

/// Path to one OpenCode session transcript inside [`transcripts_dir`].
pub fn transcript_path(state_dir: &Path, session_id: &str) -> PathBuf {
    transcripts_dir(state_dir).join(format!("{session_id}.jsonl"))
}

/// Ensures `dir` exists as a non-symlink directory owned by the current UID with `0700`
/// permissions (failing closed if an existing entry is a symlink, wrong type, wrong owner, or
/// group/world-accessible).
fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(io::Error::other(format!(
                    "{} must be a regular directory",
                    dir.display()
                )));
            }
            let my_uid = rustix::process::geteuid().as_raw();
            if meta.uid() != my_uid {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("{} is not owned by the current user", dir.display()),
                ));
            }
            if meta.permissions().mode() & 0o077 != 0 {
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir),
        Err(e) => Err(e),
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
    let transcripts = transcripts_dir(state_dir);
    ensure_private_dir(&transcripts)?;
    plugins.push(json!({
        "package": plugin,
        "options": {
            "trm": trm_exe,
            "transcriptDir": transcripts,
        }
    }));
    Ok(json!({ "plugins": plugins }).to_string())
}

fn install_plugin(state_dir: &Path) -> io::Result<PathBuf> {
    let dir = state_dir.join("opencode-plugin");
    ensure_private_dir(&dir)?;
    let file = dir.join("tui.ts");
    let up_to_date = fs::symlink_metadata(&file).is_ok_and(|meta| {
        !meta.file_type().is_symlink()
            && meta.is_file()
            && meta.permissions().mode() & 0o077 == 0
    }) && fs::read_to_string(&file).is_ok_and(|current| current == PLUGIN_SOURCE);
    if !up_to_date {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".tui.{}.{seq}.tmp", std::process::id()));
        let write_res = (|| -> io::Result<()> {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc_o_nofollow())
                .open(&tmp)?;
            f.write_all(PLUGIN_SOURCE.as_bytes())?;
            f.sync_all()?;
            Ok(())
        })();
        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
        if let Err(err) = fs::rename(&tmp, &file) {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
    }
    Ok(dir)
}

fn libc_o_nofollow() -> i32 {
    rustix::fs::OFlags::NOFOLLOW.bits() as i32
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
    let raw_bottom: Vec<&String> = screen
        .iter()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .take(6)
        .collect();
    let bottom: Vec<String> = raw_bottom
        .iter()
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
    } else if is_rate_limited_screen(&raw_bottom) {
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

    fn screen(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn classifies_idle_working_and_prompts() {
        assert_eq!(
            classify(&screen("  tab agents  ctrl+p commands")),
            AgentStatus::Idle
        );
        assert_eq!(
            classify(&screen("  ■ esc interrupt  tab agents")),
            AgentStatus::Working
        );
        assert_eq!(
            classify(&screen("  Allow once   Allow always   Reject")),
            AgentStatus::WaitingApproval
        );
        assert_eq!(
            classify(&screen("  ↑↓ select  enter submit  esc dismiss")),
            AgentStatus::WaitingApproval
        );
    }

    #[test]
    fn parses_model_and_non_default_mode_from_the_input_box() {
        let build = screen("┃  Build · Big Pickle OpenCode\n╹▀▀▀▀▀▀▀");
        assert_eq!(
            parse_screen(&build),
            Some(AgentStatusLine {
                model: Some("Big Pickle OpenCode".to_owned()),
                effort: None,
                cycle_mode: None,
            })
        );
        let plan = screen("┃  Plan · Big Pickle OpenCode\n╹▀▀▀▀▀▀▀");
        assert_eq!(
            parse_screen(&plan),
            Some(AgentStatusLine {
                model: Some("Big Pickle OpenCode".to_owned()),
                effort: None,
                cycle_mode: Some("plan".to_owned()),
            })
        );
        let loading = screen("┃  Build · Connect a provider\n╹▀▀▀▀▀▀▀");
        assert_eq!(parse_screen(&loading), None);
    }

    #[test]
    fn detects_tui_invocations_and_adds_standalone_once() {
        let argv = |parts: &[&str]| parts.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(is_tui(&argv(&["opencode"])));
        assert!(is_tui(&argv(&["/usr/local/bin/opencode", "--auto"])));
        assert!(!is_tui(&argv(&["opencode", "run", "hi"])));
        assert!(!is_tui(&argv(&["claude"])));

        let mut plain = argv(&["opencode", "--auto"]);
        use_private_server(&mut plain);
        assert_eq!(plain, argv(&["opencode", "--standalone", "--auto"]));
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
    fn classifies_opencode_rate_limit_without_chat_false_positives() {
        let limited = screen("Error: Rate limit exceeded (too many requests)\nctrl+p commands");
        assert_eq!(classify(&limited), AgentStatus::RateLimited);

        let indented = screen("  Rate limit exceeded in chat reply\nctrl+p commands");
        assert_eq!(classify(&indented), AgentStatus::Idle);

        let working = screen("Error: Rate limit exceeded\nesc interrupt");
        assert_eq!(classify(&working), AgentStatus::Working);
    }
}
