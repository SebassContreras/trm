//! What is left of the plan limits of the agents on this host.
//!
//! No credentials are read and no agent configuration is changed. `agy` reports its limits in the
//! JSON it pipes to `trm statusline`; it is not asked, because Google does not support programs
//! that call `agy -p` on their own. Claude Code gives none there on every plan, so its own
//! `/usage` command is run, which does not call a model.

use std::{
    env,
    os::unix::process::CommandExt as _,
    process::{Command, Stdio},
    sync::{Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use jiff::{Timestamp, ToSpan as _, civil::DateTime, tz::TimeZone};
use trm_proto::{AgentKind, AgentUsage, UsageGroup, UsageWindow, UsageWindowKind};

use crate::{
    git::{kill_group, read_in_background},
    session::login_shell,
};

/// How often Claude Code is asked, and only while a client wants to know.
const CLAUDE_EVERY: Duration = Duration::from_secs(5 * 60);

/// How long the login shell and Claude Code may take to answer.
const CLAUDE_LIMIT: Duration = Duration::from_secs(30);

/// Far more than the answer takes.
const CLAUDE_MAX_OUTPUT: u64 = 256 * 1024;

/// An unchanged reading is announced again after this many seconds, so its age stays right.
const REPEAT_AFTER: i64 = 60;

/// The latest reading of each agent.
#[derive(Default)]
pub struct UsageBook {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    latest: Vec<AgentUsage>,
    claude_asked: Option<Instant>,
}

impl UsageBook {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn latest(&self) -> Vec<AgentUsage> {
        self.state().latest.clone()
    }

    /// Keeps a reading taken at `read_at`. `true` if clients should hear about it.
    pub fn record(&self, agent: AgentKind, groups: Vec<UsageGroup>, read_at: i64) -> bool {
        let reading = AgentUsage {
            agent,
            groups,
            read_at,
        };
        let mut state = self.state();
        match state.latest.iter_mut().find(|known| known.agent == agent) {
            Some(known) => {
                let news = known.groups != reading.groups
                    || read_at.saturating_sub(known.read_at) >= REPEAT_AFTER;
                if news {
                    *known = reading;
                }
                news
            }
            None => {
                state.latest.push(reading);
                true
            }
        }
    }

    /// `true` if it is time to ask Claude Code again. The caller must then do it: nobody else is
    /// told to until [`CLAUDE_EVERY`] has passed.
    pub fn claim_claude(&self, now: Instant) -> bool {
        let mut state = self.state();
        let due = state
            .claude_asked
            .is_none_or(|asked| now.saturating_duration_since(asked) >= CLAUDE_EVERY);
        if due {
            state.claude_asked = Some(now);
        }
        due
    }
}

/// Asks Claude Code for its plan limits. The groups are empty if it answered without any, as it
/// does with an API key.
pub fn ask_claude() -> Result<Vec<UsageGroup>, String> {
    // Through the login shell, because `wsl.exe -e` starts the daemon without the user's `PATH`.
    let mut command = Command::new(login_shell());
    command
        .args(["-lc", "exec \"$@\"", "trm"])
        .args(["claude", "-p", "/usage", "--safe-mode"])
        .args(["--no-session-persistence", "--output-format", "json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    if let Some(home) = env::var_os("HOME") {
        command.current_dir(home);
    }
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let Some(stdout) = child.stdout.take() else {
        return Err("it has no output pipe".to_owned());
    };
    let answer = read_in_background(stdout, CLAUDE_MAX_OUTPUT).recv_timeout(CLAUDE_LIMIT);
    if answer.is_err() {
        kill_group(&mut child);
    }
    // Its output has ended or it was killed, so this does not wait for long.
    thread::spawn(move || child.wait());
    let output = answer
        .map_err(|_| "it took too long and was stopped".to_owned())?
        .map_err(|e| e.to_string())?;
    let text = claude_result(&String::from_utf8_lossy(&output))
        .ok_or_else(|| "it gave no result".to_owned())?;
    Ok(parse_claude_usage(&text, Timestamp::now()))
}

/// The text in the JSON answer of `claude -p`. The user's shell profile may print lines too.
fn claude_result(stdout: &str) -> Option<String> {
    stdout.lines().rev().find_map(|line| {
        let answer: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
        Some(answer.get("result")?.as_str()?.to_owned())
    })
}

/// Reads lines like `Current week (all models): 48% used · day 4 of 7 · resets Dec 28, 1am
/// (Europe/Madrid)`. A line that says anything else is left out, never guessed.
fn parse_claude_usage(text: &str, now: Timestamp) -> Vec<UsageGroup> {
    let mut groups: Vec<UsageGroup> = Vec::new();
    for line in text.lines() {
        let Some((label, rest)) = line.trim().split_once(": ") else {
            continue;
        };
        let (kind, name) = if label == "Current session" {
            (UsageWindowKind::Session, "")
        } else if let Some(models) = label
            .strip_prefix("Current week (")
            .and_then(|models| models.strip_suffix(')'))
        {
            let name = if models == "all models" { "" } else { models };
            (UsageWindowKind::Week, name)
        } else {
            continue;
        };
        let mut parts = rest.split(" · ");
        let Some(used) = parts
            .next()
            .and_then(|used| used.strip_suffix("% used"))
            .and_then(|used| used.parse::<u8>().ok())
        else {
            continue;
        };
        let window = UsageWindow {
            kind,
            remaining_percent: 100_u8.saturating_sub(used),
            resets_at: parts
                .find_map(|part| part.strip_prefix("resets "))
                .and_then(|when| parse_claude_reset(when, now)),
        };
        match groups.iter_mut().find(|group| group.name == name) {
            Some(group) => group.windows.push(window),
            None => groups.push(UsageGroup {
                name: name.to_owned(),
                windows: vec![window],
            }),
        }
    }
    // What covers every model is the main group.
    groups.sort_by_key(|group| !group.name.is_empty());
    groups
}

/// Reads `Dec 24, 1:10pm (Europe/Madrid)`, which leaves out the year.
fn parse_claude_reset(when: &str, now: Timestamp) -> Option<i64> {
    let (local, zone) = when.strip_suffix(')')?.split_once(" (")?;
    let zone = TimeZone::get(zone).ok()?;
    let (date, clock) = local.split_once(", ")?;
    let (digits, half) = clock.split_at_checked(clock.len().checked_sub(2)?)?;
    let digits = if digits.contains(':') {
        digits.to_owned()
    } else {
        format!("{digits}:00")
    };
    let this_year = now.to_zoned(zone.clone()).year();
    let earliest = now.checked_sub(24.hours()).ok()?;
    [this_year, this_year.checked_add(1)?]
        .into_iter()
        .filter_map(|year| {
            let text = format!("{year} {date} {digits} {half}");
            let local = DateTime::strptime("%Y %b %d %I:%M %p", text).ok()?;
            Some(local.to_zoned(zone.clone()).ok()?.timestamp())
        })
        .find(|reset| *reset >= earliest)
        .map(Timestamp::as_second)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Result<Timestamp, jiff::Error> {
        text.parse()
    }

    fn window(kind: UsageWindowKind, remaining_percent: u8, resets_at: Option<i64>) -> UsageWindow {
        UsageWindow {
            kind,
            remaining_percent,
            resets_at,
        }
    }

    #[test]
    fn reads_the_limits_claude_prints() -> Result<(), jiff::Error> {
        let text = "You are currently using your subscription to power your Claude Code usage\n\n\
            Current session: 19% used · 1h 19m of 5h · resets Dec 24, 1:10pm (Europe/Madrid)\n\
            Current week (Opus): 100% used · resets Jan 2, 1am (Europe/Madrid)\n\
            Current week (all models): 48% used · day 4 of 7 · resets Dec 28, 12am (Europe/Madrid)\n\n\
            Last 24h · 853 requests · 37 sessions\n  65%  Start fresh when you switch tasks\n";
        let groups = parse_claude_usage(text, at("2026-12-24T08:30:00Z")?);
        let seconds = |text| at(text).map(Timestamp::as_second);
        assert_eq!(
            groups,
            [
                UsageGroup {
                    name: String::new(),
                    windows: vec![
                        window(
                            UsageWindowKind::Session,
                            81,
                            Some(seconds("2026-12-24T12:10:00Z")?)
                        ),
                        window(
                            UsageWindowKind::Week,
                            52,
                            Some(seconds("2026-12-27T23:00:00Z")?)
                        ),
                    ],
                },
                UsageGroup {
                    name: "Opus".to_owned(),
                    windows: vec![window(
                        UsageWindowKind::Week,
                        0,
                        Some(seconds("2027-01-02T00:00:00Z")?)
                    )],
                },
            ]
        );
        Ok(())
    }

    #[test]
    fn an_unknown_answer_gives_no_figures() -> Result<(), jiff::Error> {
        let now = at("2026-12-24T08:30:00Z")?;
        for text in [
            "",
            "Current session: plenty left",
            "Current session: 19 of 100 used",
            "Current week: 48% used",
        ] {
            assert_eq!(parse_claude_usage(text, now), [], "{text}");
        }
        // A reset it cannot read does not lose the percentage.
        let groups = parse_claude_usage("Current session: 5% used · resets soon", now);
        assert_eq!(
            groups[0].windows,
            [window(UsageWindowKind::Session, 95, None)]
        );
        Ok(())
    }

    #[test]
    fn finds_the_answer_among_what_the_profile_prints() {
        let stdout = "Welcome!\n{\"type\":\"result\",\"result\":\"Current session\"}\n";
        assert_eq!(claude_result(stdout).as_deref(), Some("Current session"));
        assert_eq!(claude_result("command not found"), None);
    }

    #[test]
    fn announces_news_and_an_unchanged_reading_only_once_a_minute() {
        let book = UsageBook::default();
        let groups = |left| {
            vec![UsageGroup {
                name: String::new(),
                windows: vec![window(UsageWindowKind::Week, left, None)],
            }]
        };
        assert!(book.record(AgentKind::Agy, groups(34), 1000));
        assert!(!book.record(AgentKind::Agy, groups(34), 1010));
        assert!(book.record(AgentKind::Agy, groups(33), 1011));
        assert!(book.record(AgentKind::Agy, groups(33), 1071));
        assert!(book.record(AgentKind::Claude, groups(33), 1071));
        assert_eq!(book.latest().len(), 2);
    }

    #[test]
    fn claude_is_asked_by_one_client_at_a_time() {
        let book = UsageBook::default();
        let now = Instant::now();
        assert!(book.claim_claude(now));
        assert!(!book.claim_claude(now + Duration::from_secs(299)));
        assert!(book.claim_claude(now + Duration::from_secs(300)));
    }
}
