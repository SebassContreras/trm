//! Passive screen heuristics for `claude`, `agy`, and `opencode`.
//!
//! Used as a fallback when no structured hook / status-line telemetry is active, and for
//! interactive prompts (e.g. `ask_question`) that an agent's hook does not flag separately.

use trm_proto::{AgentKind, AgentStatus};

use super::opencode;

/// The state of the agent `kind` from the text on its screen.
pub fn screen_status(kind: AgentKind, screen: &[String]) -> AgentStatus {
    match kind {
        AgentKind::Claude | AgentKind::Agy => classify(screen),
        AgentKind::Opencode => opencode::classify(screen),
    }
}

/// The state of `claude` or `agy` from the text on its screen.
pub fn classify(screen: &[String]) -> AgentStatus {
    let raw_bottom: Vec<&String> = screen
        .iter()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(12)
        .collect();
    if raw_bottom.is_empty() {
        return AgentStatus::Idle;
    }
    let bottom: Vec<String> = raw_bottom.iter().map(|l| l.to_lowercase()).collect();

    let asks_permission = bottom.iter().any(|l| {
        let t = l.trim();
        t.contains("do you want to")
            || t.contains("allow this")
            || t.contains("would you like to")
            || t.contains("requesting permission")
            || t.contains("run this command?")
            || t.ends_with("(y/n)")
            || t.ends_with("[y/n]")
            || t.ends_with("(y/n)?")
            || t.ends_with("[y/n]?")
    });
    let offers_yes = bottom.iter().any(|l| {
        let t = l.trim();
        t.starts_with("1. yes")
            || t.starts_with("❯ 1. yes")
            || t.starts_with("> 1. yes")
            || t.ends_with("(y/n)")
            || t.ends_with("[y/n]")
            || t.ends_with("(y/n)?")
            || t.ends_with("[y/n]?")
    });
    if asks_permission && offers_yes {
        return AgentStatus::WaitingApproval;
    }
    let spinner_active = has_active_spinner(screen);
    if has_interactive_choice_prompt(&bottom, spinner_active) {
        return AgentStatus::WaitingApproval;
    }
    let working_text = bottom
        .iter()
        .take(8)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    if working_text.contains("esc to interrupt")
        || working_text.contains("esc to cancel")
        || spinner_active
        || has_active_tasks_footer(&bottom)
    {
        return AgentStatus::Working;
    }
    if is_rate_limited_screen(&raw_bottom) {
        return AgentStatus::RateLimited;
    }
    AgentStatus::Idle
}

/// Returns whether a machine error code/message or CLI banner indicates a quota or rate limit.
pub fn is_rate_limit_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("hit your limit")
        || lower.contains("usage limit reached")
        || lower.contains("daily limit reached")
        || lower.contains("session limit reached")
        || lower.contains("weekly limit reached")
        || lower.contains("rate limit reached")
        || lower.contains("rate limit exceeded")
        || lower.contains("rate_limit")
        || lower.contains("quota exceeded")
        || lower.contains("quota reached")
        || lower.contains("quota_exceeded")
        || lower.contains("insufficient quota")
        || lower.contains("insufficient_quota")
        || lower.contains("resource_exhausted")
        || lower.contains("resource exhausted")
        || lower.contains("too many requests")
        || lower.contains("out of credits")
        || lower.contains("credit balance is too low")
        || lower.contains("billing_error")
}

/// Strict screen-banner check used only when an agent is idle (no spinner / `esc to interrupt`).
///
/// Scans only the bottom 6 non-empty lines and ignores indented chat prose, quoted text, markdown
/// bullets, and fenced code so a conversation merely *discussing* rate limits never triggers a
/// false positive.
pub(crate) fn is_rate_limited_screen(raw_bottom_rev: &[&String]) -> bool {
    raw_bottom_rev.iter().take(6).any(|line| {
        // Indented assistant prose / code blocks in terminal chats start with 2+ spaces or a tab.
        if line.starts_with("  ") || line.starts_with('\t') {
            return false;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return false;
        }
        // Ignore prompts, quotes, bullets, box-drawing, and inline markdown quotes.
        if trimmed.starts_with(['>', '❯', '"', '\'', '`', '-', '*', '•', '●', '⏺', '│', '┃', '─'])
        {
            return false;
        }
        is_rate_limit_error(trimmed)
    })
}

fn has_interactive_choice_prompt(bottom: &[String], spinner_active: bool) -> bool {
    if bottom.is_empty() {
        return false;
    }
    let footer_hint = bottom.iter().take(3).any(|l| {
        l.contains("enter to select")
            || l.contains("enter select")
            || l.contains("enter to confirm")
            || l.contains("enter to submit")
            || l.contains("space to select")
            || l.contains("space to toggle")
            || l.contains("↑/↓ to navigate")
            || l.contains("↑/↓ navigate")
            || l.contains("up/down to navigate")
            || l.contains("arrow keys to navigate")
            || l.contains("tab/arrow keys")
            || l.contains("submit answers")
            || (l.contains("esc skip") && l.contains("navigate"))
            || (l.contains('⚑') && l.contains("needs you"))
    });
    if footer_hint {
        return true;
    }
    if spinner_active {
        return false;
    }
    let has_numbered_cursor = bottom.iter().any(|l| {
        let t = l.trim_start();
        (t.starts_with("❯ ") || t.starts_with("> "))
            && t.chars().nth(2).is_some_and(|c| c.is_ascii_digit())
    });
    let has_nav_or_cancel = bottom.iter().any(|l| {
        l.contains("to navigate")
            || l.contains("↑/↓ navigate")
            || l.contains("esc to cancel")
            || l.contains("esc skip")
            || l.contains("select an option")
            || l.contains("choose an option")
            || l.contains("write-in")
            || (l.contains("other") && l.contains("type"))
    });
    has_numbered_cursor && has_nav_or_cancel
}

fn has_active_tasks_footer(bottom: &[String]) -> bool {
    bottom.iter().take(3).any(|line| {
        let agy_tasks = line.contains("task(s)")
            && line.contains("/tasks")
            && line
                .split_whitespace()
                .zip(line.split_whitespace().skip(1))
                .any(|(count, word)| {
                    word.starts_with("task(s)") && count.parse::<u32>().is_ok_and(|n| n > 0)
                });
        let claude_bg_tasks = line.contains("↓ to manage")
            && line.contains('·')
            && (line.contains("shell")
                || line.contains("task")
                || line.contains("local agent")
                || line.contains("background"));
        agy_tasks || claude_bg_tasks
    })
}

fn has_active_spinner(screen: &[String]) -> bool {
    screen
        .iter()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(16)
        .any(|line| {
            let mut chars = line.trim_start().chars();
            matches!(chars.next(), Some(c) if ('\u{2801}'..='\u{28FF}').contains(&c))
                && chars.next() == Some(' ')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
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
                "● Ran 2 commands\n⣻ Running command...\n────────\n>\n────────"
            )),
            AgentStatus::Working
        );
        assert_eq!(
            classify(&screen(
                "● Explored 1 file\n⣷ Reading file...\n────────\n>\n────────\n? for shortcuts   accept-edits · Gemini Hydrogen · high"
            )),
            AgentStatus::Working
        );
        assert_eq!(
            classify(&screen("● Done.\n────────\n>\n────────")),
            AgentStatus::Idle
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
        assert_eq!(
            classify(&screen("Do you want to know more?")),
            AgentStatus::Idle
        );
        assert_eq!(
            classify(&screen(
                "Which approach do you prefer?\n❯ 1. Keep current protocol\n  2. Add new enum variant\n  3. Type something.\nEnter to select · ↑/↓ to navigate · Esc to cancel"
            )),
            AgentStatus::WaitingApproval
        );
        assert_eq!(
            classify(&screen(
                "Select features to enable:\n> [x] Caching\n  [ ] Logging\nSpace to toggle · Enter to confirm"
            )),
            AgentStatus::WaitingApproval
        );
        assert_eq!(
            classify(&screen(
                "Pick a target:\n> 1. Debug\n  2. Release\nEsc to cancel"
            )),
            AgentStatus::WaitingApproval
        );
        assert_eq!(
            classify(&screen(
                "Choose a branch strategy:\n❯ 1. Direct to main\n  2. Feature branch\n  3. Other (type your own)"
            )),
            AgentStatus::WaitingApproval
        );
        assert_eq!(
            classify(&screen(
                "Ready to submit your answers?\n❯ 1. Submit answers\n  2. Cancel"
            )),
            AgentStatus::WaitingApproval
        );
        assert_eq!(
            classify(&screen(
                "Question\n────────────────────────────────────────\n\nQuestion 1/1: Pick an option:\n\n> 1. (Recommended) First option\n  2. Second option\n  3. Third option\n  4. Write-in...\n\n  ↑/↓ Navigate · enter Select · esc Skip"
            )),
            AgentStatus::WaitingApproval
        );
        assert_eq!(
            classify(&screen(
                "The heuristic checks for esc to cancel in the footer.\nline 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\n● Done.\n────────\n>\n────────"
            )),
            AgentStatus::Idle
        );
        assert_eq!(
            classify(&screen(
                "Earlier I mentioned do you want to approve (y/n) and 1. yes.\nline 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8\n⣻ Working...\n────────\n>\n────────"
            )),
            AgentStatus::Working
        );
        assert_eq!(
            classify(&screen(
                "Hint matched: ↑/↓ Navigate · enter Select · esc Skip\n> follow-up message\n⣻ Working...\n└ Tip: Start your message with ! to run a shell command.\n────────\n>\n────────"
            )),
            AgentStatus::Working
        );
        assert_eq!(
            classify(&screen(
                "The old binary scans for approve / do you want to + (y/n) / 1. yes in scrollback.\n────────\n>\n────────"
            )),
            AgentStatus::Idle
        );
        assert_eq!(
            classify(&screen(
                "● [13:10:03] cargo test running\n────────\n>\n────────\n? for shortcuts   accept-edits · Gemini Neon · high · 1 task(s) · /tasks"
            )),
            AgentStatus::Working
        );
        assert_eq!(
            classify(&screen(
                "────────\n❯\n────────\n  ⏵⏵ auto mode on · 1 shell · ← 1 agent · ↓ to manage"
            )),
            AgentStatus::Working
        );
        assert_eq!(
            classify(&screen(
                "────────\n❯\n────────\n  ⏸ manual mode on · ? for shortcuts · ← 1 agent"
            )),
            AgentStatus::Idle
        );
        assert_eq!(
            classify(&screen(
                "Command\n────────\nRequesting permission for:\necho hi\nRun this command?\n> 1. Yes, run command\n  2. No, cancel"
            )),
            AgentStatus::WaitingApproval
        );
        assert_eq!(
            classify(&screen(
                "────────\n>\n────────\naccept-edits · Gemini Neon · high · ⚑ 1 needs you · alt+[ agents"
            )),
            AgentStatus::WaitingApproval
        );
        assert_eq!(
            classify(&screen(
                "⣷ Running command... 4s\n└ Tip: Press ctrl+o to expand.\n────────\n> line 1\n  line 2\n  line 3\n  line 4\n  line 5\n  line 6\n────────\n? for shortcuts   accept-edits · Gemini Neon · high"
            )),
            AgentStatus::Working
        );
    }

    #[test]
    fn classifies_rate_limit_banners_strictly_without_chat_false_positives() {
        let limited = screen("You've hit your limit · resets 5pm\n>");
        assert_eq!(classify(&limited), AgentStatus::RateLimited);

        let quota = screen("Error: RESOURCE_EXHAUSTED: quota exceeded");
        assert_eq!(classify(&quota), AgentStatus::RateLimited);

        // Indented assistant prose quoting a limit message must stay Idle.
        let indented_prose = screen(
            "  You've hit your limit · resets 5pm\n\
             \x20 Dejé el panel 7 abierto.\n\
             ────────\n\
             >\n\
             ────────",
        );
        assert_eq!(classify(&indented_prose), AgentStatus::Idle);

        // Quoted or bulleted prose mentioning rate limits must stay Idle.
        let bullet_prose = screen(
            "● Tested \"You've hit your limit · resets 5pm\"\n\
             - quota exceeded is handled\n\
             >",
        );
        assert_eq!(classify(&bullet_prose), AgentStatus::Idle);

        // Active work mentioning rate limits must stay Working.
        let working = screen("Fixing rate limit exceeded handling\nesc to interrupt");
        assert_eq!(classify(&working), AgentStatus::Working);
    }
}
