//! The schedule language: `every <n>s|m|h` and `daily HH:MM`.
//!
//! `every` is a plain interval. `daily` is a wall-clock time in the configured IANA time zone
//! (Europe/Madrid unless the user picked another), so it follows daylight saving: 09:00 stays
//! 09:00 on the clock. On the day the clocks skip an hour, a time inside the gap runs right
//! after it; on the day they repeat one, a time inside the overlap runs once, the first time
//! it occurs. The UI shows the schedule text unchanged so the user sees what was stored.

use jiff::{Timestamp, tz::TimeZone};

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
        _ => Err("use \"every 30s\", \"every 5m\", \"every 2h\" or \"daily 09:30\"".to_owned()),
    }
}

/// The time zone called `name` (an IANA name such as `Europe/Madrid`).
pub fn timezone(name: &str) -> Result<TimeZone, String> {
    TimeZone::get(name).map_err(|e| e.to_string())
}

impl Schedule {
    /// The first run strictly after `now` (Unix seconds), reading `daily` times in `zone`.
    pub fn next_after(self, now: u64, zone: &TimeZone) -> Result<u64, String> {
        match self {
            Self::Every { seconds } => Ok(now.saturating_add(seconds)),
            Self::Daily { minute_of_day } => {
                let now = i64::try_from(now).map_err(|e| e.to_string())?;
                let local = Timestamp::from_second(now)
                    .map_err(|e| e.to_string())?
                    .to_zoned(zone.clone());
                let (hour, minute) = ((minute_of_day / 60) as i8, (minute_of_day % 60) as i8);
                let mut date = local.date();
                // A zone can skip a whole day at most once in a long while; three is plenty.
                for _ in 0..3 {
                    let wanted = zone
                        .to_zoned(date.at(hour, minute, 0, 0))
                        .map_err(|e| e.to_string())?
                        .timestamp()
                        .as_second();
                    if wanted > now {
                        return u64::try_from(wanted).map_err(|e| e.to_string());
                    }
                    date = date.tomorrow().map_err(|e| e.to_string())?;
                }
                Err("cannot find the next daily run".to_owned())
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

    fn at(text: &str) -> u64 {
        text.parse::<Timestamp>()
            .map(|t| t.as_second() as u64)
            .unwrap_or_default()
    }

    fn madrid() -> TimeZone {
        timezone("Europe/Madrid").unwrap_or(TimeZone::UTC)
    }

    #[test]
    fn intervals_ignore_the_zone() {
        let every = Schedule::Every { seconds: 60 };
        assert_eq!(every.next_after(1000, &madrid()), Ok(1060));
    }

    #[test]
    fn daily_times_are_read_in_the_zone_and_strictly_in_the_future() {
        let daily = Schedule::Daily {
            minute_of_day: 9 * 60,
        };
        // Winter: Madrid is UTC+1, so 09:00 is 08:00Z.
        assert_eq!(
            daily.next_after(at("2025-01-15T00:00:00Z"), &madrid()),
            Ok(at("2025-01-15T08:00:00Z"))
        );
        // Exactly at the time, the next run is tomorrow's.
        assert_eq!(
            daily.next_after(at("2025-01-15T08:00:00Z"), &madrid()),
            Ok(at("2025-01-16T08:00:00Z"))
        );
        // Summer: UTC+2, so 09:00 is 07:00Z.
        assert_eq!(
            daily.next_after(at("2025-07-15T00:00:00Z"), &madrid()),
            Ok(at("2025-07-15T07:00:00Z"))
        );
        // UTC itself is still available.
        assert_eq!(
            daily.next_after(at("2025-07-15T00:00:00Z"), &TimeZone::UTC),
            Ok(at("2025-07-15T09:00:00Z"))
        );
    }

    #[test]
    fn daily_times_keep_the_wall_clock_across_daylight_saving() {
        let daily = Schedule::Daily {
            minute_of_day: 9 * 60,
        };
        // Clocks go forward on 2025-03-30: 09:00 on the 29th is 08:00Z, on the 30th 07:00Z.
        assert_eq!(
            daily.next_after(at("2025-03-29T08:00:00Z"), &madrid()),
            Ok(at("2025-03-30T07:00:00Z"))
        );
        // Clocks go back on 2025-10-26.
        assert_eq!(
            daily.next_after(at("2025-10-25T07:00:00Z"), &madrid()),
            Ok(at("2025-10-26T08:00:00Z"))
        );
    }

    #[test]
    fn a_time_inside_the_spring_gap_runs_right_after_it() {
        // 02:30 does not exist in Madrid on 2025-03-30 (02:00 jumps to 03:00).
        let daily = Schedule::Daily {
            minute_of_day: 2 * 60 + 30,
        };
        assert_eq!(
            daily.next_after(at("2025-03-30T00:00:00Z"), &madrid()),
            Ok(at("2025-03-30T01:30:00Z"))
        );
    }

    #[test]
    fn a_time_inside_the_autumn_overlap_runs_once() {
        // 02:30 happens twice in Madrid on 2025-10-26; the first is 00:30Z.
        let daily = Schedule::Daily {
            minute_of_day: 2 * 60 + 30,
        };
        assert_eq!(
            daily.next_after(at("2025-10-25T23:00:00Z"), &madrid()),
            Ok(at("2025-10-26T00:30:00Z"))
        );
        assert_eq!(
            daily.next_after(at("2025-10-26T00:30:00Z"), &madrid()),
            Ok(at("2025-10-27T01:30:00Z"))
        );
    }

    #[test]
    fn unknown_zones_are_rejected() {
        assert!(timezone("Europe/Madrid").is_ok());
        assert!(timezone("America/New_York").is_ok());
        assert!(timezone("Mars/Olympus").is_err());
        assert!(timezone("").is_err());
    }
}
