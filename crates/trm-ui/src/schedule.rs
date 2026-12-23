//! State and wording of the schedule picker in the scheduled-jobs form.

use trm_proto::schedule::{Schedule, Weekday, Weekdays};

/// How a job repeats: an interval in one unit, or a time of day on some days.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Repeat {
    Seconds,
    Minutes,
    Hours,
    Daily,
    Weekly,
}

impl Repeat {
    pub const ALL: [Self; 5] = [
        Self::Seconds,
        Self::Minutes,
        Self::Hours,
        Self::Daily,
        Self::Weekly,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Seconds => "Seconds",
            Self::Minutes => "Minutes",
            Self::Hours => "Hours",
            Self::Daily => "Every day",
            Self::Weekly => "Days of the week",
        }
    }

    /// Whether it runs at a time of day instead of at an interval.
    pub fn is_clock_time(self) -> bool {
        matches!(self, Self::Daily | Self::Weekly)
    }
}

/// What the picker holds. Amount, time and days are kept while the user tries other repeats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleForm {
    pub repeat: Repeat,
    pub amount: String,
    pub time: String,
    pub days: Weekdays,
}

impl Default for ScheduleForm {
    fn default() -> Self {
        Self {
            repeat: Repeat::Minutes,
            amount: "5".to_owned(),
            time: "09:00".to_owned(),
            days: Weekdays::default().with(Weekday::Monday),
        }
    }
}

impl From<Schedule> for ScheduleForm {
    fn from(schedule: Schedule) -> Self {
        match schedule {
            Schedule::Every { seconds } => {
                let (repeat, amount) = if seconds % 3600 == 0 {
                    (Repeat::Hours, seconds / 3600)
                } else if seconds % 60 == 0 {
                    (Repeat::Minutes, seconds / 60)
                } else {
                    (Repeat::Seconds, seconds)
                };
                Self {
                    repeat,
                    amount: amount.to_string(),
                    ..Self::default()
                }
            }
            Schedule::At {
                days,
                minute_of_day,
            } => Self {
                repeat: if days == Weekdays::EVERY_DAY {
                    Repeat::Daily
                } else {
                    Repeat::Weekly
                },
                time: format!("{:02}:{:02}", minute_of_day / 60, minute_of_day % 60),
                days,
                ..Self::default()
            },
        }
    }
}

impl ScheduleForm {
    /// Label of the one text field the current repeat needs.
    pub fn field_label(&self) -> &'static str {
        match self.repeat {
            Repeat::Seconds => "Every how many seconds",
            Repeat::Minutes => "Every how many minutes",
            Repeat::Hours => "Every how many hours",
            Repeat::Daily | Repeat::Weekly => "Time (HH:MM, 24-hour)",
        }
    }

    /// The schedule picked, or what is still wrong with it.
    pub fn schedule(&self) -> Result<Schedule, String> {
        let (amount, time) = (self.amount.trim(), self.time.trim());
        let text = match self.repeat {
            Repeat::Seconds => format!("every {amount}s"),
            Repeat::Minutes => format!("every {amount}m"),
            Repeat::Hours => format!("every {amount}h"),
            Repeat::Daily | Repeat::Weekly => format!("daily {time}"),
        };
        let field_error = match self.repeat {
            Repeat::Seconds | Repeat::Minutes | Repeat::Hours => {
                "Enter a whole number, from 1 second up to 365 days."
            }
            Repeat::Daily | Repeat::Weekly => "Enter a time between 00:00 and 23:59.",
        };
        let parsed = text.parse().map_err(|_| field_error.to_owned())?;
        match parsed {
            Schedule::At { minute_of_day, .. } if self.repeat == Repeat::Weekly => {
                if self.days.is_empty() {
                    return Err("Pick at least one day.".to_owned());
                }
                Ok(Schedule::At {
                    days: self.days,
                    minute_of_day,
                })
            }
            other => Ok(other),
        }
    }
}

/// `schedule` in words, such as `Mon, Thu at 09:00`.
pub fn describe(schedule: Schedule) -> String {
    match schedule {
        Schedule::Every { seconds } => {
            let (n, unit) = if seconds % 3600 == 0 {
                (seconds / 3600, "hour")
            } else if seconds % 60 == 0 {
                (seconds / 60, "minute")
            } else {
                (seconds, "second")
            };
            if n == 1 {
                format!("Every {unit}")
            } else {
                format!("Every {n} {unit}s")
            }
        }
        Schedule::At {
            days,
            minute_of_day,
        } => {
            let picked: Vec<Weekday> = days.iter().collect();
            let when = match picked.as_slice() {
                _ if days == Weekdays::EVERY_DAY => "Every day".to_owned(),
                _ if days == Weekdays::WORKDAYS => "Weekdays".to_owned(),
                _ if days == Weekdays::WEEKEND => "Weekends".to_owned(),
                [day] => format!("Every {}", day.name()),
                several => several
                    .iter()
                    .map(|d| d.short_name())
                    .collect::<Vec<_>>()
                    .join(", "),
            };
            format!(
                "{when} at {:02}:{:02}",
                minute_of_day / 60,
                minute_of_day % 60
            )
        }
    }
}

/// A stored schedule text in words, or unchanged if this build cannot read it.
pub fn describe_text(text: &str) -> String {
    text.parse().map_or_else(|_| text.to_owned(), describe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedules_are_described_in_words() {
        for (text, words) in [
            ("every 1h", "Every hour"),
            ("every 5m", "Every 5 minutes"),
            ("every 90s", "Every 90 seconds"),
            ("daily 09:30", "Every day at 09:30"),
            ("weekly mon 09:00", "Every Monday at 09:00"),
            ("weekly mon,thu 09:00", "Mon, Thu at 09:00"),
            ("weekly mon,tue,wed,thu,fri 09:00", "Weekdays at 09:00"),
            ("weekly sat,sun 09:00", "Weekends at 09:00"),
        ] {
            assert_eq!(describe_text(text), words);
        }
    }

    #[test]
    fn a_stored_schedule_opens_in_the_picker_and_saves_unchanged() {
        for (text, repeat) in [
            ("every 45s", Repeat::Seconds),
            ("every 90m", Repeat::Minutes),
            ("every 2h", Repeat::Hours),
            ("daily 09:30", Repeat::Daily),
            ("weekly mon,thu 18:05", Repeat::Weekly),
        ] {
            let form = text.parse().map(|s: Schedule| ScheduleForm::from(s));
            assert_eq!(form.as_ref().map(|f| f.repeat), Ok(repeat));
            let saved = form.map(|f| f.schedule().map(|s| s.to_string()));
            assert_eq!(saved, Ok(Ok(text.to_owned())));
        }
    }

    #[test]
    fn incomplete_picks_are_explained() {
        let mut form = ScheduleForm {
            repeat: Repeat::Weekly,
            ..ScheduleForm::default()
        };
        form.days.toggle(Weekday::Monday);
        assert_eq!(form.schedule(), Err("Pick at least one day.".to_owned()));
        form.days.toggle(Weekday::Thursday);
        form.time = "25:00".to_owned();
        assert!(form.schedule().is_err());
        form.repeat = Repeat::Minutes;
        form.amount.clear();
        assert!(form.schedule().is_err());
    }
}
