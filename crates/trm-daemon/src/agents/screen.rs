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
    if working_text.contains("esc to interrupt") || spinner_active {
        return AgentStatus::Working;
    }
    // Claude Code's quota-exhausted footer shows `⚠ Usage limit reached` alongside
    // `Continuing automatically at ... · esc to cancel`; check it before `esc to cancel` so the
    // retry countdown does not read as active work.
    if has_rate_limit_footer(screen) {
        return AgentStatus::RateLimited;
    }
    if working_text.contains("esc to cancel") {
        return AgentStatus::Working;
    }
    if waits_for_subagents(screen)
        || lists_running_subagents(screen)
        || has_subagents_footer(&bottom)
    {
        return AgentStatus::WaitingSubagents;
    }
    if is_rate_limited_screen(&raw_bottom) {
        return AgentStatus::RateLimited;
    }
    if agy_background_tasks(screen) > 0 || background_shells(screen) > 0 {
        return AgentStatus::WaitingShells;
    }
    AgentStatus::Idle
}

/// Returns whether a machine error code/message or CLI banner indicates a quota or rate limit.
pub fn is_rate_limit_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    mentions_hit_limit(&lower)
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
        || lower.contains("out of extra usage")
        || lower.contains("credit balance is too low")
        || lower.contains("billing_error")
}

/// Matches `"hit your limit"` and qualified variants such as `"hit your 5-hour limit"` or
/// `"hit your weekly limit"`.
fn mentions_hit_limit(lower: &str) -> bool {
    lower.match_indices("hit your ").any(|(idx, pat)| {
        lower[idx + pat.len()..]
            .split_whitespace()
            .take(3)
            .any(|word| word.trim_end_matches(|c: char| !c.is_ascii_alphanumeric()) == "limit")
    })
}

/// Lines drawn below the input box's bottom horizontal rule (native footer chrome only, never
/// transcript prose or draft input).
fn footer_lines(screen: &[String]) -> &[String] {
    match screen.iter().rposition(|line| line.starts_with('─')) {
        Some(input_end) => &screen[input_end + 1..],
        None => &[],
    }
}

/// Whether the native footer below the input box displays a warning banner for a rate or quota
/// limit (e.g. Claude Code's `⚠ Usage limit reached · limit resets 1:30pm`).
fn has_rate_limit_footer(screen: &[String]) -> bool {
    footer_lines(screen).iter().any(|line| {
        line.trim()
            .strip_prefix('⚠')
            .is_some_and(is_rate_limit_error)
    })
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
        if trimmed.starts_with([
            '>', '❯', '"', '\'', '`', '-', '*', '•', '●', '◯', '⏺', '│', '┃', '─',
        ]) {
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
            || (l.contains("esc to cancel") && !l.contains("continuing automatically"))
            || l.contains("esc skip")
            || l.contains("select an option")
            || l.contains("choose an option")
            || l.contains("write-in")
            || (l.contains("other") && l.contains("type"))
    });
    has_numbered_cursor && has_nav_or_cancel
}

/// Whether `claude` ended its turn on `✻ Waiting for 1 background agent to finish`.
///
/// That line stays in the transcript once the subagents end, so it only counts as the last one
/// above the input box, not counting the indented tips under it.
fn waits_for_subagents(screen: &[String]) -> bool {
    let mut above_input = screen
        .iter()
        .rev()
        .skip_while(|line| !line.starts_with('─'))
        .skip(1)
        .skip_while(|line| !line.starts_with('─'))
        .skip(1);
    above_input
        .find(|line| !line.trim().is_empty() && !line.starts_with(' '))
        .and_then(|line| line.split_once(' '))
        .is_some_and(|(glyph, text)| {
            matches!(glyph, "·" | "✢" | "✳" | "✶" | "✻" | "✽" | "*")
                && text.starts_with("Waiting for ")
                && text.contains("background agent")
                && text.trim_end().ends_with("to finish")
        })
}

/// Whether the list that `claude` draws under its input box has a subagent still running.
///
/// It is the only sign once Claude goes on after one of them and ends that turn with plain text.
/// A finished subagent stays in the list while it is open (`●`) and looks like a running one, so
/// for that row only the keys that stop it count.
fn lists_running_subagents(screen: &[String]) -> bool {
    footer_lines(screen).iter().any(|line| {
        line.contains("esc to stop")
            || line.contains("to stop all agents")
            || line
                .trim_start_matches([' ', '❯'])
                .strip_prefix("◯ ")
                .is_some_and(is_running_subagent)
    })
}

/// Whether a row such as `Explore  Reading a file  2m 20s · ↓ 153.0k tokens` is of a running
/// subagent. The others have their state before the time: `stopped · 36s · ↓ 35.1k tokens`.
fn is_running_subagent(row: &str) -> bool {
    let before_tokens = row.rsplit_once(['↓', '↑']).map_or(row, |(head, _)| head);
    let mut words = before_tokens
        .trim_end_matches([' ', '·'])
        .split_whitespace()
        .rev()
        .peekable();
    let mut has_time = false;
    while words.next_if(|word| is_time(word)).is_some() {
        has_time = true;
    }
    has_time && words.next() != Some("·")
}

/// Whether `word` is part of an elapsed time, such as the `2m` and the `20s` of `2m 20s`.
fn is_time(word: &str) -> bool {
    word.strip_suffix(['s', 'm', 'h', 'd'])
        .is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether Claude's footer reports running local/background subagents
/// (e.g. `⏵⏵ auto mode on · 1 local agent · ↓ to manage`).
fn has_subagents_footer(bottom: &[String]) -> bool {
    bottom.iter().take(3).any(|line| {
        line.contains("↓ to manage")
            && line.contains('·')
            && (line.contains("local agent") || line.contains("background agent"))
    })
}

/// How many commands Claude's footer says that run in the background, as in
/// `⏵⏵ auto mode on · 2 shells · ↓ to manage`. It calls them `background tasks` when they are of
/// several kinds.
pub(super) fn background_shells(screen: &[String]) -> usize {
    footer_lines(screen)
        .iter()
        .flat_map(|line| line.split(['·', ',']))
        .filter_map(|part| part.trim().split_once(' '))
        .filter(|(_, what)| {
            matches!(
                *what,
                "shell" | "shells" | "background task" | "background tasks"
            )
        })
        .filter_map(|(count, _)| count.parse::<usize>().ok())
        .sum()
}

/// How many background tasks `agy`'s built-in footer reports
/// (e.g. `accept-edits · Gemini Neon · high · 1 task(s) · /tasks`).
pub(super) fn agy_background_tasks(screen: &[String]) -> usize {
    screen
        .iter()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(3)
        .find_map(|line| {
            let lower = line.to_ascii_lowercase();
            if !lower.contains("task(s)") || !lower.contains("/tasks") {
                return None;
            }
            lower
                .split_whitespace()
                .zip(lower.split_whitespace().skip(1))
                .find_map(|(count, word)| {
                    word.starts_with("task(s)")
                        .then(|| count.parse::<usize>().ok())
                        .flatten()
                })
        })
        .unwrap_or(0)
}

pub(super) fn has_active_spinner(screen: &[String]) -> bool {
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
            AgentStatus::WaitingShells
        );
        assert_eq!(
            classify(&screen(
                "────────\n❯\n────────\n  ⏵⏵ auto mode on · 1 shell · ← 1 agent · ↓ to manage"
            )),
            AgentStatus::WaitingShells
        );
        assert_eq!(
            classify(&screen(
                "● Dev server running on :3000\n────────\n❯\n────────\n  ⏵⏵ auto mode on · 1 shell · ↓ to manage"
            )),
            AgentStatus::WaitingShells
        );
        assert_eq!(
            classify(&screen(
                "────────\n❯\n────────\n  ⏵⏵ auto mode on · 2 shells · ↓ to manage"
            )),
            AgentStatus::WaitingShells
        );
        assert_eq!(
            classify(&screen(
                "────────\n❯\n────────\n  ⏵⏵ auto mode on · 2 background tasks · ↓ to manage"
            )),
            AgentStatus::WaitingShells
        );
        assert_eq!(
            classify(&screen(
                "✻ Thinking… (12s · esc to interrupt)\n────────\n❯\n────────\n  ⏵⏵ auto mode on · 1 shell · ↓ to manage"
            )),
            AgentStatus::Working
        );
        assert_eq!(
            classify(&screen(
                "────────\n❯\n────────\n  ⏵⏵ auto mode on · 1 local agent · ↓ to manage"
            )),
            AgentStatus::WaitingSubagents
        );
        assert_eq!(
            classify(&screen(
                "────────\n❯\n────────\n  ⏵⏵ auto mode on · 1 shell · 1 background agent · ↓ to manage"
            )),
            AgentStatus::WaitingSubagents
        );
        // The same words in the conversation or in the input box say nothing about now.
        assert_eq!(
            classify(&screen(
                "● auto mode on · 1 shell · ↓ to manage\n────────\n❯ 1 shell\n────────\n  ⏵⏵ auto mode on"
            )),
            AgentStatus::Idle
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
    fn waits_for_subagents_only_while_the_line_is_the_last_one() {
        // Screens of Claude Code 2.1.358.
        let waiting = "● waiting\n\n✻ Waiting for 1 background agent to finish\n\n";
        let input = "────────\n❯\n────────\n  ⏵⏵ auto mode on (shift+tab to cycle)";
        let agents = " · ← for agents · ↓ to manage\n  ● main\n  ◯ general-purpose  Run sleep 6";
        let state = |text: String| classify(&screen(&text));

        assert_eq!(
            state(format!("{waiting}{input}{agents}")),
            AgentStatus::WaitingSubagents
        );
        assert_eq!(
            state(format!(
                "✻ Waiting for 2 background agents to finish\n  ⎿  Tip: Use /feedback\n{input}{agents}"
            )),
            AgentStatus::WaitingSubagents
        );
        // A footer that counts the agents does not hide the wait.
        assert_eq!(
            state(format!("{waiting}{input} · 1 local agent · ↓ to manage")),
            AgentStatus::WaitingSubagents
        );
        // The subagent reported back and Claude goes on.
        assert_eq!(
            state(format!(
                "{waiting}✻ Hyperspacing… (0s · thinking)\n{input} · esc to interrupt"
            )),
            AgentStatus::Working
        );
        // The turn is over; the old line is still on the screen.
        assert_eq!(
            state(format!(
                "{waiting}● finished\n\n● Agent \"Run sleep 6 and reply\" finished · 8s\n\n{input}"
            )),
            AgentStatus::Idle
        );
        // A subagent asks for permission.
        assert_eq!(
            state(format!(
                "{waiting}────────\nDo you want to proceed?\n❯ 1. Yes\n  2. No"
            )),
            AgentStatus::WaitingApproval
        );
        assert_eq!(
            state(format!(
                "● Waiting for 1 background agent to finish\n{input}"
            )),
            AgentStatus::Idle
        );
    }

    #[test]
    fn waits_for_subagents_while_the_list_under_the_input_has_a_running_one() {
        // Screens of Claude Code 2.1.358. Claude had gone on after some of its subagents and ended
        // that turn with plain text, so no line says that it waits.
        let input = "● Te aviso cuando terminen.\n\n────────\n❯\n────────\n  ⏵⏵ auto mode on";
        let state = |list: &str| classify(&screen(&format!("{input}{list}")));

        assert_eq!(
            state(
                " · ↓ to manage\n\n  ● main\n  ◯ Explore  Leyendo tabla.tsx      2m 20s · ↓ 259.2k tokens\n  ↓ 4 more"
            ),
            AgentStatus::WaitingSubagents
        );
        // A narrow pane, with the cursor on the row.
        assert_eq!(
            state("\n  ● main\n❯ ◯ general-purpose  Sleep 20… 1s · ↑ 34.9k tokens"),
            AgentStatus::WaitingSubagents
        );
        // The user has opened the only one, which stays in the list once it finishes.
        let open = "\n  ◯ main\n  ● general-purpose  Sleep      20s · ↓ 38.8k tokens";
        assert_eq!(
            state(&format!(" · esc to stop · ↓ to manage{open}")),
            AgentStatus::WaitingSubagents
        );
        assert_eq!(
            state(&format!(" · /tasks to see subagents · ↓ to manage{open}")),
            AgentStatus::Idle
        );
        // One was stopped and the other one goes on.
        assert_eq!(
            state(
                "\n  ● main\n  ◯ Explore  Sleep      stopped · 36s · ↓ 35.1k tokens\n  ◯ Explore  Sleep      36s · ↓ 35.1k tokens"
            ),
            AgentStatus::WaitingSubagents
        );
        // Stopped subagents stay in the list.
        assert_eq!(
            state(
                " · ↓ to resume subagent\n  ◯ main\n  ● Explore  Sleep      stopped · 36s · ↓ 35.1k tokens\n  ◯ Explore  Sleep      stopped · 36s · ↓ 35.1k tokens"
            ),
            AgentStatus::Idle
        );
        assert_eq!(
            state(" · esc to interrupt\n  ● main\n  ◯ Explore  Sleep      36s · ↓ 35.1k tokens"),
            AgentStatus::Working
        );
        // The same row in the conversation says nothing about now.
        assert_eq!(
            classify(&screen(&format!(
                "  ◯ Explore  Sleep      36s · ↓ 35.1k tokens\n{input}"
            ))),
            AgentStatus::Idle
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

        // Claude Code 2.1.x quota limit with auto-continue footer (`esc to cancel` cancels the
        // retry timer, not active work) must classify as RateLimited, not Working.
        let claude_auto_continue = screen(
            "  Ran 1 shell command\n\
             \x20 ⎿  You've hit your 5-hour limit · resets 1:30pm (Europe/Madrid)\n\
             \n\
             ∷ Usage limit reached · set to continue automatically at\n\
             \x20 1:30pm\n\
             ──────────────────────────────────── session-name ─\n\
             ❯\n\
             ───────────────────────────────────────────────────\n\
             \x20 ⚠ Usage limit reached · limit resets 1:30pm\n\
             \x20   Continuing automatically at 1:30pm · esc to cancel\n\
             \x20 ⏵⏵ auto mode on (shift+tab to cycle)",
        );
        assert_eq!(classify(&claude_auto_continue), AgentStatus::RateLimited);

        // Same footer even with failed subagents above and a drafted prompt (including a
        // numbered draft, which must not look like a choice prompt because of `esc to cancel`).
        let claude_with_draft = screen(
            "● Agent \"task\" failed: Agent terminated early due to an API error: You've hit your 5-hour limit\n\
             ───────────────────────────────────────────────────\n\
             ❯ 1. continue with the task\n\
             ───────────────────────────────────────────────────\n\
             \x20 ⚠ Usage limit reached · limit resets 1:30pm\n\
             \x20   Continuing automatically at 1:30pm · esc to cancel\n\
             \x20 ⏵⏵ auto mode on (shift+tab to cycle)",
        );
        assert_eq!(classify(&claude_with_draft), AgentStatus::RateLimited);

        // Footer warning after user cancelled auto-continue (no `esc to cancel` line).
        let claude_footer_only = screen(
            "● Done.\n\
             ───────────────────────────────────────────────────\n\
             ❯\n\
             ───────────────────────────────────────────────────\n\
             \x20 ⚠ Usage limit reached · limit resets 1:30pm\n\
             \x20 ⏵⏵ auto mode on (shift+tab to cycle)",
        );
        assert_eq!(classify(&claude_footer_only), AgentStatus::RateLimited);

        // Qualified limit phrasing such as "5-hour limit" or "weekly limit" is recognized.
        assert!(is_rate_limit_error(
            "You've hit your 5-hour limit · resets 1:30pm (Europe/Madrid)"
        ));
        assert!(is_rate_limit_error("You've hit your weekly limit"));
        assert!(is_rate_limit_error("You're out of extra usage"));
        assert!(!is_rate_limit_error(
            "You've hit your head on the wall and reached the speed limit"
        ));

        // A running subagent or statusline in the footer mentioning rate limits must not false-positive.
        let subagent_mentioning_limit = screen(
            "● Working on it.\n\
             ───────────────────────────────────────────────────\n\
             ❯\n\
             ───────────────────────────────────────────────────\n\
             \x20 ⏵⏵ auto mode on · ↓ to manage\n\
             \x20 ● main\n\
             \x20 ◯ Explore  Fix rate limit exceeded bug   12s · ↓ 10.0k tokens",
        );
        assert_eq!(
            classify(&subagent_mentioning_limit),
            AgentStatus::WaitingSubagents
        );

        let branch_mentioning_limit = screen(
            "● Done.\n\
             ───────────────────────────────────────────────────\n\
             ❯\n\
             ───────────────────────────────────────────────────\n\
             \x20 ⏵⏵ auto mode on · branch fix/rate_limit_handling",
        );
        assert_eq!(classify(&branch_mentioning_limit), AgentStatus::Idle);

        // Active turn (spinner or `esc to interrupt`) wins even if a warning was still drawn.
        let resumed = screen(
            "✻ Thinking… (2s · esc to interrupt)\n\
             ───────────────────────────────────────────────────\n\
             ❯\n\
             ───────────────────────────────────────────────────\n\
             \x20 ⚠ Usage limit reached · limit resets 1:30pm",
        );
        assert_eq!(classify(&resumed), AgentStatus::Working);
    }
}
