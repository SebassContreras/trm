//! Follows `claude` and `agy` running inside a pane.
//!
//! The daemon finds the agent through the pane's foreground process (the process group that
//! owns the PTY) and reads its state from the pane's headless screen. Both are heuristics: the
//! agents have no stable machine interface for this yet, so the markers below are the text
//! their terminal UIs print. They live in one place so they are cheap to adjust, and
//! [`classify`] is covered by unit tests.

use std::{path::Path, time::{Duration, Instant}};

use trm_proto::{AgentKind, AgentStatus, AgentStatusLine};

/// How long the screen heuristic must contradict a hook state before correcting it.
const HOOK_STALE_CORRECTION: Duration = Duration::from_secs(5);

/// Programs that run an agent script, as in `node /usr/lib/claude`.
const LAUNCHERS: &[&str] = &[
    "node", "bun", "deno", "python", "python3", "sh", "bash", "zsh", "dash",
];

/// Which agent a process is, from the NUL-separated contents of `/proc/<pid>/cmdline`.
pub fn detect(cmdline: &[u8]) -> Option<AgentKind> {
    let mut args = cmdline
        .split(|b| *b == 0)
        .filter(|arg| !arg.is_empty())
        .map(|arg| String::from_utf8_lossy(arg).into_owned());
    let program = args.next()?;
    let kind_of = |path: &str| match basename(path) {
        "claude" => Some(AgentKind::Claude),
        "agy" => Some(AgentKind::Agy),
        _ => None,
    };
    if let Some(kind) = kind_of(&program) {
        return Some(kind);
    }
    if LAUNCHERS.contains(&basename(&program)) {
        // Skip interpreter flags such as `node --no-warnings /path/claude`.
        return args
            .find(|arg| !arg.starts_with('-'))
            .as_deref()
            .and_then(kind_of);
    }
    None
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The agent's state from the text on its screen.
pub fn classify(screen: &[String]) -> AgentStatus {
    let text = screen.join("\n").to_lowercase();
    let asks_permission = text.contains("do you want to")
        || text.contains("(y/n)")
        || text.contains("[y/n]")
        || text.contains("allow this")
        || text.contains("approve");
    let offers_yes = text.contains("1. yes") || text.contains("(y/n)") || text.contains("[y/n]");
    if asks_permission && offers_yes {
        return AgentStatus::WaitingApproval;
    }
    if text.contains("esc to interrupt") || text.contains("esc to cancel") {
        return AgentStatus::Working;
    }
    AgentStatus::Idle
}

/// Passively parses the rendered `statusline.sh` line from the bottom of an agent's
/// terminal screen (used for Claude Code when `--settings` ignores `statusLine` overrides,
/// without touching any file in `~/.claude/`).
pub fn parse_status_line_from_screen(screen: &[String]) -> Option<AgentStatusLine> {
    let sl_idx = screen.iter().rposition(|line| {
        line.contains("📦") && line.contains("🌿") && line.contains('│')
    })?;
    let line = &screen[sl_idx];
    let mut info = AgentStatusLine::default();

    for raw_seg in line.split('│') {
        let seg = raw_seg.trim();
        if let Some(rest) = seg.strip_prefix("🤖") {
            let mut rest = rest.trim().to_owned();
            if let Some(brain_pos) = rest.find("🧠") {
                let ctx_str = rest[brain_pos + "🧠".len()..].trim();
                if let Some(pct_str) = ctx_str.split('%').next() {
                    if let Ok(pct) = pct_str.trim().parse::<u8>() {
                        info.context_pct = Some(pct.min(100));
                    }
                }
                rest = rest[..brain_pos].trim().to_owned();
            }
            for (emoji, name) in [
                ("🟢", "low"),
                ("🟡", "medium"),
                ("🟠", "high"),
                ("🔴", "xhigh"),
                ("🟣", "max"),
            ] {
                if let Some(pos) = rest.find(emoji) {
                    info.effort = Some(name.to_owned());
                    rest = rest[..pos].trim().to_owned();
                    break;
                }
            }
            if !rest.is_empty() {
                info.model = Some(rest);
            }
        } else if let Some(rest) = seg.strip_prefix("📦") {
            let repo = rest.trim();
            if !repo.is_empty() {
                info.repo = Some(repo.to_owned());
            }
        } else if let Some(rest) = seg.strip_prefix("🌳") {
            let wt = rest.trim();
            if !wt.is_empty() {
                info.worktree = Some(wt.to_owned());
            }
        } else if let Some(rest) = seg.strip_prefix("🌿") {
            let mut rest = rest.trim().to_owned();
            if let Some(stash_pos) = rest.find("📥") {
                let stash_str = rest[stash_pos + "📥".len()..].trim();
                info.stash = stash_str
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(0);
                rest = rest[..stash_pos].trim().to_owned();
            }
            if rest.contains('⊘') {
                info.has_upstream = false;
                rest = rest.replace('⊘', "").trim().to_owned();
            }
            let mut tokens = rest.split_whitespace();
            if let Some(branch_tok) = tokens.next() {
                let (branch, dirty) = match branch_tok.strip_suffix('*') {
                    Some(b) => (b, true),
                    None => (branch_tok, false),
                };
                if !branch.is_empty() {
                    info.branch = Some(branch.to_owned());
                    info.dirty = dirty;
                }
            }
            for tok in tokens {
                if let Some(a) = tok.strip_prefix('↑') {
                    info.has_upstream = true;
                    info.ahead = a.parse::<u32>().ok().filter(|&n| n > 0);
                } else if let Some(b) = tok.strip_prefix('↓') {
                    info.has_upstream = true;
                    info.behind = b.parse::<u32>().ok().filter(|&n| n > 0);
                }
            }
        }
    }

    // Look at the next non-empty line for mode indicator (`auto mode on`, `accept edits on`, `plan mode on`).
    for next in screen[sl_idx + 1..].iter() {
        let lower = next.to_lowercase();
        if lower.contains("plan mode on") {
            info.cycle_mode = Some("plan".to_owned());
            break;
        } else if lower.contains("accept edits on") {
            info.cycle_mode = Some("accept-edits".to_owned());
            break;
        } else if lower.contains("auto mode on") {
            info.cycle_mode = Some("auto".to_owned());
            break;
        }
    }

    (info.model.is_some() || info.repo.is_some() || info.branch.is_some()).then_some(info)
}

/// Maps a Claude Code hook event name to an agent status.
pub fn hook_status(event: &str) -> Option<(AgentKind, AgentStatus)> {
    let status = match event {
        "UserPromptSubmit" | "PostToolUse" => AgentStatus::Working,
        "PermissionRequest" => AgentStatus::WaitingApproval,
        "Stop" => AgentStatus::Idle,
        _ => return None,
    };
    Some((AgentKind::Claude, status))
}

/// Reads `statusLine.command` from an agent's JSON settings file, if configured.
pub fn read_statusline_command(settings_path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(settings_path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    value
        .get("statusLine")?
        .get("command")?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn statusline_command(trm_exe: &Path, agent: &str, existing_statusline: Option<&str>) -> String {
    let mut cmd = format!(
        "{} statusline --agent {}",
        shell_quote(&trm_exe.to_string_lossy()),
        agent
    );
    if let Some(orig) = existing_statusline.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.push_str(" --wrap ");
        cmd.push_str(&shell_quote(orig));
    }
    cmd
}

fn shell_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Inline `--settings` JSON instructing Claude Code to report lifecycle hooks and status line
/// telemetry to `trm`, while preserving any existing `statusLine.command` via `--wrap`.
pub fn claude_hooks_settings(trm_exe: &Path, existing_statusline: Option<&str>) -> String {
    let trm = json_escape(&trm_exe.to_string_lossy());
    let entry = |event: &str| {
        format!(
            r#"[{{"hooks":[{{"type":"command","command":"{trm} hook {event}"}}]}}]"#
        )
    };
    let sl = json_escape(&statusline_command(trm_exe, "claude", existing_statusline));
    format!(
        r#"{{"hooks":{{"UserPromptSubmit":{},"PostToolUse":{},"PermissionRequest":{},"Stop":{}}},"statusLine":{{"type":"command","command":"{sl}"}}}}"#,
        entry("UserPromptSubmit"),
        entry("PostToolUse"),
        entry("PermissionRequest"),
        entry("Stop"),
    )
}

/// Inline `--settings` JSON instructing `agy` to report status line telemetry to `trm`,
/// while preserving any existing `statusLine.command` via `--wrap`.
pub fn agy_statusline_settings(trm_exe: &Path, existing_statusline: Option<&str>) -> String {
    let sl = json_escape(&statusline_command(trm_exe, "agy", existing_statusline));
    format!(r#"{{"statusLine":{{"type":"command","command":"{sl}"}}}}"#)
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Turns what is observed on each poll into the events to announce.
#[derive(Debug, Default)]
pub struct Tracker {
    current: Option<(AgentKind, AgentStatus)>,
    hook_at: Option<Instant>,
    contradicted_since: Option<Instant>,
}

impl Tracker {
    pub fn current(&self) -> Option<(AgentKind, AgentStatus)> {
        self.current
    }

    /// Applies an authoritative lifecycle hook event.
    pub fn apply_hook(&mut self, event: &str) -> Option<(AgentKind, AgentStatus)> {
        let state = hook_status(event)?;
        self.hook_at = Some(Instant::now());
        self.contradicted_since = None;
        if self.current == Some(state) {
            None
        } else {
            self.current = Some(state);
            Some(state)
        }
    }

    /// `None` means no agent is running in the pane. Returns the event to announce, if the
    /// state changed.
    pub fn observe(
        &mut self,
        seen: Option<(AgentKind, AgentStatus)>,
    ) -> Option<(AgentKind, AgentStatus)> {
        let Some(next) = seen else {
            self.hook_at = None;
            self.contradicted_since = None;
            if let Some((kind, _)) = self.current.take() {
                return Some((kind, AgentStatus::Done));
            }
            return None;
        };

        if self.hook_at.is_some() && next.0 == AgentKind::Claude {
            if self.current == Some(next) {
                self.contradicted_since = None;
                return None;
            }
            let since = *self.contradicted_since.get_or_insert_with(Instant::now);
            if since.elapsed() < HOOK_STALE_CORRECTION {
                return None;
            }
            self.hook_at = None;
            self.contradicted_since = None;
        }

        if self.current == Some(next) {
            None
        } else {
            self.current = Some(next);
            Some(next)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn finds_agents_by_program_or_launcher_script() {
        assert_eq!(detect(b"claude\0--resume\0"), Some(AgentKind::Claude));
        assert_eq!(
            detect(b"/home/u/.local/bin/claude\0"),
            Some(AgentKind::Claude)
        );
        assert_eq!(
            detect(b"node\0--no-warnings\0/usr/lib/claude\0"),
            Some(AgentKind::Claude)
        );
        assert_eq!(detect(b"/bin/sh\0/tmp/bin/agy\0"), Some(AgentKind::Agy));
    }

    #[test]
    fn ignores_programs_that_merely_mention_an_agent() {
        assert_eq!(detect(b"vim\0claude\0"), None);
        assert_eq!(detect(b"grep\0agy\0file\0"), None);
        assert_eq!(detect(b"-bash\0"), None);
        assert_eq!(detect(b""), None);
    }

    #[test]
    fn classifies_the_screen() {
        assert_eq!(classify(&screen("> hello")), AgentStatus::Idle);
        assert_eq!(
            classify(&screen("✻ Thinking… (12s · esc to interrupt)")),
            AgentStatus::Working
        );
        assert_eq!(
            classify(&screen(
                "Do you want to proceed?\n❯ 1. Yes\n  2. No\nesc to interrupt"
            )),
            AgentStatus::WaitingApproval
        );
        assert_eq!(
            classify(&screen("Run rm -rf build? (y/n)")),
            AgentStatus::WaitingApproval
        );
        // Asking something without offering a yes/no is just text.
        assert_eq!(
            classify(&screen("Do you want to know more?")),
            AgentStatus::Idle
        );
    }

    #[test]
    fn tracker_reports_only_changes_and_ends_with_done() {
        let mut tracker = Tracker::default();
        let working = Some((AgentKind::Claude, AgentStatus::Working));
        assert_eq!(tracker.observe(None), None);
        assert_eq!(tracker.observe(working), working);
        assert_eq!(tracker.observe(working), None);
        let waiting = Some((AgentKind::Claude, AgentStatus::WaitingApproval));
        assert_eq!(tracker.observe(waiting), waiting);
        assert_eq!(
            tracker.observe(None),
            Some((AgentKind::Claude, AgentStatus::Done))
        );
        assert_eq!(tracker.observe(None), None);
        assert_eq!(tracker.current(), None);
    }

    #[test]
    fn parses_passive_status_line_from_claude_screen() {
        let lines = screen(
            "  🤖  Opus 5.5 🟡 🧠 42% │ 📦  trm │ 🌳  principal │ 🌿  main* ↑2 ↓1 📥3\n\
             \x20 ⏵⏵ auto mode on (shift+tab to cycle)",
        );
        let parsed = parse_status_line_from_screen(&lines).expect("should parse status line");
        assert_eq!(parsed.model.as_deref(), Some("Opus 5.5"));
        assert_eq!(parsed.effort.as_deref(), Some("medium"));
        assert_eq!(parsed.context_pct, Some(42));
        assert_eq!(parsed.repo.as_deref(), Some("trm"));
        assert_eq!(parsed.worktree.as_deref(), Some("principal"));
        assert_eq!(parsed.branch.as_deref(), Some("main"));
        assert!(parsed.dirty);
        assert!(parsed.has_upstream);
        assert_eq!(parsed.ahead, Some(2));
        assert_eq!(parsed.behind, Some(1));
        assert_eq!(parsed.stash, 3);
        assert_eq!(parsed.cycle_mode.as_deref(), Some("auto"));
    }

    #[test]
    fn parses_passive_status_line_with_no_upstream() {
        let lines = screen(
            "🤖  Gemini Helium 🟢 │ 📦  trm │ 🌳  feat-x │ 🌿  feat/x ⊘\n\
             \x20 ⏸ plan mode on (shift+tab to cycle)",
        );
        let parsed = parse_status_line_from_screen(&lines).expect("should parse status line");
        assert_eq!(parsed.model.as_deref(), Some("Gemini Helium"));
        assert_eq!(parsed.effort.as_deref(), Some("low"));
        assert_eq!(parsed.context_pct, None);
        assert_eq!(parsed.worktree.as_deref(), Some("feat-x"));
        assert_eq!(parsed.branch.as_deref(), Some("feat/x"));
        assert!(!parsed.dirty);
        assert!(!parsed.has_upstream);
        assert_eq!(parsed.cycle_mode.as_deref(), Some("plan"));
    }
}
