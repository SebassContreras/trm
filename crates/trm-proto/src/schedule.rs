//! The schedule language of cron jobs: `every <n>s|m|h`, `daily HH:MM` and
//! `weekly <day>[,<day>…] HH:MM` with the days `mon` to `sun`.
//!
//! Only the text form crosses the wire. The daemon and the UI share this parser, so a schedule
//! the UI accepts is one the daemon can run.

use std::{fmt, str::FromStr};

/// Longest interval accepted (one year).
const MAX_INTERVAL: u64 = 365 * 86_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Weekday {
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

impl Weekday {
    /// The week in order, starting on Monday.
    pub const ALL: [Self; 7] = [
        Self::Monday,
        Self::Tuesday,
        Self::Wednesday,
        Self::Thursday,
        Self::Friday,
        Self::Saturday,
        Self::Sunday,
    ];

    /// Full English name, such as `Monday`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Monday => "Monday",
            Self::Tuesday => "Tuesday",
            Self::Wednesday => "Wednesday",
            Self::Thursday => "Thursday",
            Self::Friday => "Friday",
            Self::Saturday => "Saturday",
            Self::Sunday => "Sunday",
        }
    }

    /// Three-letter name, such as `Mon`. Schedules use it in any letter case.
    pub fn short_name(self) -> &'static str {
        &self.name()[..3]
    }
}

/// A set of weekdays.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Weekdays(u8);

impl Weekdays {
    pub const EVERY_DAY: Self = Self(0b111_1111);
    /// Monday to Friday.
    pub const WORKDAYS: Self = Self(0b001_1111);
    /// Saturday and Sunday.
    pub const WEEKEND: Self = Self(0b110_0000);

    pub fn contains(self, day: Weekday) -> bool {
        self.0 & (1 << day as u8) != 0
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[must_use]
    pub fn with(self, day: Weekday) -> Self {
        Self(self.0 | (1 << day as u8))
    }

    pub fn toggle(&mut self, day: Weekday) {
        self.0 ^= 1 << day as u8;
    }

    /// The days in the set, Monday first.
    pub fn iter(self) -> impl Iterator<Item = Weekday> {
        Weekday::ALL.into_iter().filter(move |d| self.contains(*d))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schedule {
    /// A plain interval.
    Every { seconds: u64 },
    /// A wall-clock time, in the daemon's time zone, on each of `days`.
    At { days: Weekdays, minute_of_day: u16 },
}

/// Why a schedule text was rejected, in words fit for the user.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScheduleError {
    #[error("use \"every 5m\", \"daily 09:30\" or \"weekly mon,thu 09:30\"")]
    Syntax,
    #[error("the interval must be a whole number of seconds, minutes or hours")]
    Interval,
    #[error("the interval must be between 1 second and 365 days")]
    IntervalRange,
    #[error("the time must be HH:MM, between 00:00 and 23:59")]
    Time,
    #[error("unknown day {0:?}: use mon, tue, wed, thu, fri, sat or sun")]
    Day(String),
}

fn parse_interval(text: &str) -> Result<Schedule, ScheduleError> {
    let (digits, unit) = [("s", 1), ("m", 60), ("h", 3600)]
        .into_iter()
        .find_map(|(suffix, unit)| Some((text.strip_suffix(suffix)?, unit)))
        .ok_or(ScheduleError::Interval)?;
    let n: u64 = digits.parse().map_err(|_| ScheduleError::Interval)?;
    let seconds = n.saturating_mul(unit);
    if seconds == 0 || seconds > MAX_INTERVAL {
        return Err(ScheduleError::IntervalRange);
    }
    Ok(Schedule::Every { seconds })
}

fn parse_time(text: &str) -> Result<u16, ScheduleError> {
    let (hour, minute) = text.split_once(':').ok_or(ScheduleError::Time)?;
    let hour: u16 = hour.parse().map_err(|_| ScheduleError::Time)?;
    let minute: u16 = minute.parse().map_err(|_| ScheduleError::Time)?;
    if hour > 23 || minute > 59 {
        return Err(ScheduleError::Time);
    }
    Ok(hour * 60 + minute)
}

fn parse_days(text: &str) -> Result<Weekdays, ScheduleError> {
    text.split(',').try_fold(Weekdays::default(), |days, word| {
        Weekday::ALL
            .into_iter()
            .find(|d| d.short_name().eq_ignore_ascii_case(word))
            .map(|d| days.with(d))
            .ok_or_else(|| ScheduleError::Day(word.to_owned()))
    })
}

impl FromStr for Schedule {
    type Err = ScheduleError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let text = text.to_lowercase();
        let words: Vec<&str> = text.split_whitespace().collect();
        match words.as_slice() {
            ["every", interval] => parse_interval(interval),
            ["daily", time] => Ok(Self::At {
                days: Weekdays::EVERY_DAY,
                minute_of_day: parse_time(time)?,
            }),
            ["weekly", days, time] => Ok(Self::At {
                days: parse_days(days)?,
                minute_of_day: parse_time(time)?,
            }),
            _ => Err(ScheduleError::Syntax),
        }
    }
}

/// Writes the text form, which parses back to the same schedule.
impl fmt::Display for Schedule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Every { seconds } if seconds % 3600 == 0 => {
                write!(f, "every {}h", seconds / 3600)
            }
            Self::Every { seconds } if seconds % 60 == 0 => write!(f, "every {}m", seconds / 60),
            Self::Every { seconds } => write!(f, "every {seconds}s"),
            Self::At {
                days,
                minute_of_day,
            } => {
                if days == Weekdays::EVERY_DAY {
                    f.write_str("daily")?;
                } else {
                    f.write_str("weekly")?;
                    for (i, day) in days.iter().enumerate() {
                        f.write_str(if i == 0 { " " } else { "," })?;
                        f.write_str(&day.short_name().to_lowercase())?;
                    }
                }
                write!(f, " {:02}:{:02}", minute_of_day / 60, minute_of_day % 60)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_intervals_daily_and_weekly_times() {
        let every = |seconds| Ok(Schedule::Every { seconds });
        assert_eq!("every 30s".parse(), every(30));
        assert_eq!(" Every 5m ".parse(), every(300));
        assert_eq!("every 2h".parse(), every(7200));
        assert_eq!(
            "daily 09:30".parse(),
            Ok(Schedule::At {
                days: Weekdays::EVERY_DAY,
                minute_of_day: 570
            })
        );
        assert_eq!(
            "weekly Mon,thu 09:30".parse(),
            Ok(Schedule::At {
                days: Weekdays::default()
                    .with(Weekday::Monday)
                    .with(Weekday::Thursday),
                minute_of_day: 570
            })
        );
    }

    #[test]
    fn the_text_form_is_canonical_and_round_trips() {
        for (text, canonical) in [
            ("every 90s", "every 90s"),
            ("every 60s", "every 1m"),
            ("every 120m", "every 2h"),
            ("daily 9:05", "daily 09:05"),
            ("weekly thu,mon,mon 9:00", "weekly mon,thu 09:00"),
            ("weekly sun 23:59", "weekly sun 23:59"),
            ("weekly mon,tue,wed,thu,fri,sat,sun 00:00", "daily 00:00"),
        ] {
            let parsed: Result<Schedule, _> = text.parse();
            assert_eq!(
                parsed.as_ref().map(Schedule::to_string),
                Ok(canonical.to_owned())
            );
            assert_eq!(canonical.parse(), parsed);
        }
    }

    #[test]
    fn rejects_everything_else() {
        for bad in [
            "",
            "every",
            "every 0s",
            "every 5",
            "every 5d",
            "every 5€",
            "every -1m",
            "every x",
            "every 5m now",
            "every 99999999h",
            "daily",
            "daily 24:00",
            "daily 12:60",
            "daily 9",
            "daily mon 09:00",
            "weekly",
            "weekly 09:00",
            "weekly mon",
            "weekly mon 24:00",
            "weekly mon, 09:00",
            "weekly mon,xyz 09:00",
            "weekly mon thu 09:00",
            "hourly",
        ] {
            assert!(
                bad.parse::<Schedule>().is_err(),
                "{bad:?} should be rejected"
            );
        }
    }

    #[test]
    fn day_sets_match_their_names() {
        let weekend: Vec<_> = Weekdays::WEEKEND.iter().collect();
        assert_eq!(weekend, [Weekday::Saturday, Weekday::Sunday]);
        assert_eq!(Weekdays::WORKDAYS.iter().count(), 5);
        let mut days = Weekdays::default().with(Weekday::Monday);
        days.toggle(Weekday::Monday);
        assert!(days.is_empty());
    }
}
