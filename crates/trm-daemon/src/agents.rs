//! Follows `claude` and `agy` running inside a pane.
//!
//! The daemon finds the agent through the pane's foreground process (the process group that
//! owns the PTY) and reads its state from the pane's headless screen. Both are heuristics: the
//! agents have no stable machine interface for this yet, so the markers below are the text
//! their terminal UIs print. They live in one place so they are cheap to adjust, and
//! [`classify`] is covered by unit tests.

use trm_proto::{AgentKind, AgentStatus};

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

/// Turns what is observed on each poll into the events to announce.
#[derive(Debug, Default)]
pub struct Tracker {
    current: Option<(AgentKind, AgentStatus)>,
}

impl Tracker {
    pub fn current(&self) -> Option<(AgentKind, AgentStatus)> {
        self.current
    }

    /// `None` means no agent is running in the pane. Returns the event to announce, if the
    /// state changed.
    pub fn observe(
        &mut self,
        seen: Option<(AgentKind, AgentStatus)>,
    ) -> Option<(AgentKind, AgentStatus)> {
        match (self.current, seen) {
            (before, after) if before == after => None,
            (_, Some(state)) => {
                self.current = Some(state);
                Some(state)
            }
            (Some((kind, _)), None) => {
                self.current = None;
                Some((kind, AgentStatus::Done))
            }
            (None, None) => None,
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
}
