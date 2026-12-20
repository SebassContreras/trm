//! The schedule language: `every <n>s|m|h` and `daily HH:MM` (UTC).
//!
//! UTC keeps the daemon free of timezone data; the UI shows the schedule text unchanged so
//! the user sees exactly what was stored.

const DAY: u64 = 86_400;
/// Longest interval accepted (one year).
const MAX_INTERVAL: u64 = 365 * DAY;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schedule {
    Every { seconds: u64 },
    Daily { minute_of_day: u64 },
}

/// Parses a schedule; the error says what is wrong in words fit for the user.
pub fn parse(text: &str) -> Result<Schedule, String> {
    let text = text.trim().to_lowercase();
    let mut words = text.split_whitespace();
    match (words.next(), words.next(), words.next()) {
        (Some("every"), Some(amount), None) => {
            let (digits, unit) = amount.split_at(amount.len().saturating_sub(1));
            let n: u64 = digits
                .parse()
                .map_err(|_| format!("{amount:?} is not a number followed by s, m or h"))?;
            let seconds = match unit {
                "s" => n,
                "m" => n.saturating_mul(60),
                "h" => n.saturating_mul(3600),
                _ => return Err(format!("unknown unit {unit:?}: use s, m or h")),
            };
            if seconds == 0 || seconds > MAX_INTERVAL {
                return Err("the interval must be between 1 second and 365 days".to_owned());
            }
            Ok(Schedule::Every { seconds })
        }
        (Some("daily"), Some(clock), None) => {
            let (hour, minute) = clock
                .split_once(':')
                .ok_or_else(|| format!("{clock:?} is not HH:MM"))?;
            let hour: u64 = hour.parse().map_err(|_| format!("bad hour {hour:?}"))?;
            let minute: u64 = minute
                .parse()
                .map_err(|_| format!("bad minute {minute:?}"))?;
            if hour > 23 || minute > 59 {
                return Err("the time must be between 00:00 and 23:59".to_owned());
            }
            Ok(Schedule::Daily {
                minute_of_day: hour * 60 + minute,
            })
        }
        _ => {
            Err("use \"every 30s\", \"every 5m\", \"every 2h\" or \"daily 09:30\" (UTC)".to_owned())
        }
    }
}

impl Schedule {
    /// The first run strictly after `now` (Unix seconds).
    pub fn next_after(self, now: u64) -> u64 {
        match self {
            Self::Every { seconds } => now.saturating_add(seconds),
            Self::Daily { minute_of_day } => {
                let today = now - now % DAY + minute_of_day * 60;
                if today > now { today } else { today + DAY }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_intervals_and_daily_times() {
        assert_eq!(parse("every 30s"), Ok(Schedule::Every { seconds: 30 }));
        assert_eq!(parse(" Every 5m "), Ok(Schedule::Every { seconds: 300 }));
        assert_eq!(parse("every 2h"), Ok(Schedule::Every { seconds: 7200 }));
        assert_eq!(
            parse("daily 09:30"),
            Ok(Schedule::Daily { minute_of_day: 570 })
        );
    }

    #[test]
    fn rejects_everything_else_with_a_reason() {
        for bad in [
            "",
            "every",
            "every 0s",
            "every 5",
            "every 5d",
            "every -1m",
            "every x",
            "daily",
            "daily 24:00",
            "daily 12:60",
            "daily 9",
            "hourly",
            "every 5m now",
            "every 99999999h",
        ] {
            assert!(parse(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn next_runs_are_strictly_in_the_future() {
        let every = Schedule::Every { seconds: 60 };
        assert_eq!(every.next_after(1000), 1060);
        let daily = Schedule::Daily {
            minute_of_day: 9 * 60,
        };
        let midnight = 5 * DAY;
        assert_eq!(daily.next_after(midnight), midnight + 9 * 3600);
        assert_eq!(
            daily.next_after(midnight + 9 * 3600),
            midnight + DAY + 9 * 3600
        );
        assert_eq!(
            daily.next_after(midnight + 9 * 3600 - 1),
            midnight + 9 * 3600
        );
    }
}
