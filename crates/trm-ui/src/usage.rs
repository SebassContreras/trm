//! What the plan limits of the agents mean on screen: which one is shown, how urgent it is and
//! how its times read. Drawing them is up to `workbench/usage_meter.rs`.

use jiff::{Timestamp, tz::TimeZone};
use trm_proto::{AgentUsage, UsageWindow, UsageWindowKind};

/// A reading older than this is only roughly right: Claude's is renewed every five minutes, and
/// agy's while one of its panes is in use.
const STALE_AFTER: i64 = 15 * 60;

/// How much attention a limit needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Normal,
    Low,
    Critical,
}

pub fn level(percent: u8) -> Level {
    match percent {
        0..10 => Level::Critical,
        10..25 => Level::Low,
        _ => Level::Normal,
    }
}

/// What is left of a limit, or `None` once it has refilled: the reading says nothing about the
/// new period.
pub fn left(window: &UsageWindow, now: i64) -> Option<u8> {
    window
        .resets_at
        .is_none_or(|resets_at| resets_at > now)
        .then_some(window.remaining_percent)
}

/// What is left of one limit of the main group, if it is known.
fn main_left(usage: &AgentUsage, kind: UsageWindowKind, now: i64) -> Option<u8> {
    let windows = &usage.groups.first()?.windows;
    left(windows.iter().find(|window| window.kind == kind)?, now)
}

/// What is left of the 5-hour session, which is what the status bar shows.
pub fn session_left(usage: &AgentUsage, now: i64) -> Option<u8> {
    main_left(usage, UsageWindowKind::Session, now)
}

/// The figure in the status bar. `~` marks one that may have changed since.
pub fn figure(usage: &AgentUsage, now: i64) -> String {
    match session_left(usage, now) {
        Some(percent) if is_stale(usage, now) => format!("~{percent}%"),
        Some(percent) => format!("{percent}%"),
        None => "—".to_owned(),
    }
}

/// Both limits in words, for the tooltip and screen readers.
pub fn sentence(usage: &AgentUsage, now: i64) -> String {
    let said = |kind| {
        main_left(usage, kind, now)
            .map_or_else(|| "unknown".to_owned(), |percent| format!("{percent}% left"))
    };
    format!(
        "{}: 5-hour session {}, week {}",
        usage.agent.name(),
        said(UsageWindowKind::Session),
        said(UsageWindowKind::Week)
    )
}

fn is_stale(usage: &AgentUsage, now: i64) -> bool {
    now.saturating_sub(usage.read_at) > STALE_AFTER
}

pub fn age(read_at: i64, now: i64) -> String {
    match now.saturating_sub(read_at) / 60 {
        ..1 => "just now".to_owned(),
        minutes @ 1..60 => format!("{minutes} min ago"),
        minutes @ 60..1440 => format!("{} h ago", minutes / 60),
        minutes => format!("{} d ago", minutes / 1440),
    }
}

/// When a limit refills, on the clock of this computer: `today 13:10`, `Mon 01:00`.
pub fn reset_time(resets_at: i64, now: i64, zone: &TimeZone) -> Option<String> {
    let reset = Timestamp::from_second(resets_at)
        .ok()?
        .to_zoned(zone.clone());
    let today = Timestamp::from_second(now).ok()?.to_zoned(zone.clone());
    let days = today.date().until(reset.date()).ok()?.get_days();
    Some(match days {
        0 => reset.strftime("today %H:%M").to_string(),
        1..7 => reset.strftime("%a %H:%M").to_string(),
        _ => reset.strftime("%b %-d").to_string(),
    })
}

#[cfg(test)]
mod tests {
    use trm_proto::{AgentKind, UsageGroup};

    use super::*;

    const NOW: i64 = 1_798_101_000; // 2026-12-24 08:30 UTC, a Thursday

    fn window(kind: UsageWindowKind, remaining_percent: u8, resets_at: Option<i64>) -> UsageWindow {
        UsageWindow {
            kind,
            remaining_percent,
            resets_at,
        }
    }

    fn agy(session: UsageWindow, week: UsageWindow) -> AgentUsage {
        AgentUsage {
            agent: AgentKind::Agy,
            groups: vec![
                UsageGroup {
                    name: "Gemini".to_owned(),
                    windows: vec![session, week],
                },
                UsageGroup {
                    name: "Claude and GPT".to_owned(),
                    windows: vec![window(UsageWindowKind::Week, 3, None)],
                },
            ],
            read_at: NOW,
        }
    }

    #[test]
    fn shows_what_is_left_of_the_session_of_the_main_group() {
        let usage = agy(
            window(UsageWindowKind::Session, 81, Some(NOW + 9000)),
            window(UsageWindowKind::Week, 34, Some(NOW + 9000)),
        );
        assert_eq!(figure(&usage, NOW), "81%");
        assert_eq!(
            sentence(&usage, NOW),
            "agy: 5-hour session 81% left, week 34% left"
        );
        assert_eq!(figure(&usage, NOW + STALE_AFTER + 1), "~81%");
    }

    #[test]
    fn a_limit_that_has_refilled_is_unknown() {
        let mut usage = agy(
            window(UsageWindowKind::Session, 2, Some(NOW)),
            window(UsageWindowKind::Week, 34, Some(NOW + 60)),
        );
        assert_eq!(figure(&usage, NOW), "—");
        assert_eq!(
            sentence(&usage, NOW),
            "agy: 5-hour session unknown, week 34% left"
        );
        usage.groups.clear();
        assert_eq!(figure(&usage, NOW), "—");
    }

    #[test]
    fn warns_below_a_quarter_and_below_a_tenth() {
        assert_eq!(
            [0, 9, 10, 24, 25, 100].map(level),
            [
                Level::Critical,
                Level::Critical,
                Level::Low,
                Level::Low,
                Level::Normal,
                Level::Normal
            ]
        );
    }

    #[test]
    fn times_read_like_a_clock() {
        let hour = 3600;
        let at = |seconds| reset_time(NOW + seconds, NOW, &TimeZone::UTC);
        assert_eq!(at(4 * hour).as_deref(), Some("today 12:30"));
        assert_eq!(at(24 * hour).as_deref(), Some("Fri 08:30"));
        assert_eq!(at(20 * 24 * hour).as_deref(), Some("Jan 13"));
        assert_eq!(age(NOW + 5, NOW), "just now");
        assert_eq!(age(NOW - 125, NOW), "2 min ago");
        assert_eq!(age(NOW - 3 * hour, NOW), "3 h ago");
    }
}
