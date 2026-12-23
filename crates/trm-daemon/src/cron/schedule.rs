//! When a [`Schedule`] runs next.
//!
//! `daily` and `weekly` are wall-clock times in the configured IANA time zone (Europe/Madrid
//! unless the user picked another), so they follow daylight saving: 09:00 stays 09:00 on the
//! clock. On the day the clocks skip an hour, a time inside the gap runs right after it; on the
//! day they repeat one, a time inside the overlap runs once, the first time it occurs.

use jiff::{Timestamp, civil::Date, tz::TimeZone};
use trm_proto::schedule::{Schedule, Weekday, Weekdays};

/// The time zone called `name` (an IANA name such as `Europe/Madrid`).
pub fn timezone(name: &str) -> Result<TimeZone, String> {
    TimeZone::get(name).map_err(|e| e.to_string())
}

/// The first run of `schedule` strictly after `now` (Unix seconds), reading clock times in `zone`.
pub fn next_after(schedule: Schedule, now: u64, zone: &TimeZone) -> Result<u64, String> {
    let (days, minute_of_day) = match schedule {
        Schedule::Every { seconds } => return Ok(now.saturating_add(seconds)),
        Schedule::At {
            days,
            minute_of_day,
        } => (days, minute_of_day),
    };
    let now = i64::try_from(now).map_err(|e| e.to_string())?;
    let local = Timestamp::from_second(now)
        .map_err(|e| e.to_string())?
        .to_zoned(zone.clone());
    let (hour, minute) = ((minute_of_day / 60) as i8, (minute_of_day % 60) as i8);
    let mut date = local.date();
    // Today through the same weekday next week, for when today's time has already passed.
    for _ in 0..=7 {
        if runs_on(days, date) {
            let wanted = zone
                .to_zoned(date.at(hour, minute, 0, 0))
                .map_err(|e| e.to_string())?
                .timestamp()
                .as_second();
            if wanted > now {
                return u64::try_from(wanted).map_err(|e| e.to_string());
            }
        }
        date = date.tomorrow().map_err(|e| e.to_string())?;
    }
    Err("cannot find the next run".to_owned())
}

fn runs_on(days: Weekdays, date: Date) -> bool {
    let offset = date.weekday().to_monday_zero_offset();
    Weekday::ALL
        .into_iter()
        .zip(0i8..)
        .any(|(day, i)| i == offset && days.contains(day))
}

#[cfg(test)]
mod tests {
    use trm_proto::schedule::Weekday;

    use super::*;

    fn at(text: &str) -> u64 {
        text.parse::<Timestamp>()
            .map(|t| t.as_second() as u64)
            .unwrap_or_default()
    }

    fn madrid() -> TimeZone {
        timezone("Europe/Madrid").unwrap_or(TimeZone::UTC)
    }

    fn daily(minute_of_day: u16) -> Schedule {
        Schedule::At {
            days: Weekdays::EVERY_DAY,
            minute_of_day,
        }
    }

    #[test]
    fn intervals_ignore_the_zone() {
        let every = Schedule::Every { seconds: 60 };
        assert_eq!(next_after(every, 1000, &madrid()), Ok(1060));
    }

    #[test]
    fn daily_times_are_read_in_the_zone_and_strictly_in_the_future() {
        let daily = daily(9 * 60);
        // Winter: Madrid is UTC+1, so 09:00 is 08:00Z.
        assert_eq!(
            next_after(daily, at("2025-01-15T00:00:00Z"), &madrid()),
            Ok(at("2025-01-15T08:00:00Z"))
        );
        // Exactly at the time, the next run is tomorrow's.
        assert_eq!(
            next_after(daily, at("2025-01-15T08:00:00Z"), &madrid()),
            Ok(at("2025-01-16T08:00:00Z"))
        );
        // Summer: UTC+2, so 09:00 is 07:00Z.
        assert_eq!(
            next_after(daily, at("2025-07-15T00:00:00Z"), &madrid()),
            Ok(at("2025-07-15T07:00:00Z"))
        );
        // UTC itself is still available.
        assert_eq!(
            next_after(daily, at("2025-07-15T00:00:00Z"), &TimeZone::UTC),
            Ok(at("2025-07-15T09:00:00Z"))
        );
    }

    #[test]
    fn daily_times_keep_the_wall_clock_across_daylight_saving() {
        let daily = daily(9 * 60);
        // Clocks go forward on 2025-03-30: 09:00 on the 29th is 08:00Z, on the 30th 07:00Z.
        assert_eq!(
            next_after(daily, at("2025-03-29T08:00:00Z"), &madrid()),
            Ok(at("2025-03-30T07:00:00Z"))
        );
        // Clocks go back on 2025-10-26.
        assert_eq!(
            next_after(daily, at("2025-10-25T07:00:00Z"), &madrid()),
            Ok(at("2025-10-26T08:00:00Z"))
        );
    }

    #[test]
    fn a_time_inside_the_spring_gap_runs_right_after_it() {
        // 02:30 does not exist in Madrid on 2025-03-30 (02:00 jumps to 03:00).
        let daily = daily(2 * 60 + 30);
        assert_eq!(
            next_after(daily, at("2025-03-30T00:00:00Z"), &madrid()),
            Ok(at("2025-03-30T01:30:00Z"))
        );
    }

    #[test]
    fn a_time_inside_the_autumn_overlap_runs_once() {
        // 02:30 happens twice in Madrid on 2025-10-26; the first is 00:30Z.
        let daily = daily(2 * 60 + 30);
        assert_eq!(
            next_after(daily, at("2025-10-25T23:00:00Z"), &madrid()),
            Ok(at("2025-10-26T00:30:00Z"))
        );
        assert_eq!(
            next_after(daily, at("2025-10-26T00:30:00Z"), &madrid()),
            Ok(at("2025-10-27T01:30:00Z"))
        );
    }

    #[test]
    fn weekly_times_run_only_on_the_chosen_days() {
        let weekly = Schedule::At {
            days: Weekdays::default()
                .with(Weekday::Monday)
                .with(Weekday::Thursday),
            minute_of_day: 9 * 60,
        };
        // 2025-01-13 is a Monday; Madrid is UTC+1.
        for (now, next) in [
            ("2025-01-13T07:59:59Z", "2025-01-13T08:00:00Z"),
            ("2025-01-13T08:00:00Z", "2025-01-16T08:00:00Z"),
            ("2025-01-16T08:00:00Z", "2025-01-20T08:00:00Z"),
        ] {
            assert_eq!(next_after(weekly, at(now), &madrid()), Ok(at(next)));
        }
    }

    #[test]
    fn a_single_day_repeats_a_week_later_across_daylight_saving() {
        let sunday = Schedule::At {
            days: Weekdays::default().with(Weekday::Sunday),
            minute_of_day: 9 * 60,
        };
        assert_eq!(
            next_after(sunday, at("2025-03-23T08:00:00Z"), &madrid()),
            Ok(at("2025-03-30T07:00:00Z"))
        );
    }

    #[test]
    fn the_weekday_is_the_one_in_the_zone() {
        let monday = Schedule::At {
            days: Weekdays::default().with(Weekday::Monday),
            minute_of_day: 30,
        };
        // Monday 00:30 in Madrid is still Sunday in UTC.
        assert_eq!(
            next_after(monday, at("2025-01-12T22:00:00Z"), &madrid()),
            Ok(at("2025-01-12T23:30:00Z"))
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
