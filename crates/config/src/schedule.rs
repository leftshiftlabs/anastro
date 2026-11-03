//! Schedules like `daily 03:15` and `weekly sun 05:00`, in UTC.

use std::fmt;
use std::str::FromStr;

use time::{Duration, OffsetDateTime, Time, Weekday};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Schedule {
    /// `None`: every day.
    pub weekday: Option<Weekday>,
    pub at: Time,
}

impl Schedule {
    /// The first time the schedule fires strictly after `t`.
    pub fn next_after(&self, t: OffsetDateTime) -> OffsetDateTime {
        let t = t.to_offset(time::UtcOffset::UTC);
        let mut day = t.date();
        loop {
            let candidate = day.with_time(self.at).assume_utc();
            if candidate > t && self.weekday.is_none_or(|w| day.weekday() == w) {
                return candidate;
            }
            day += Duration::days(1);
        }
    }
}

impl FromStr for Schedule {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let usage =
            || format!("{s:?}: expected \"daily HH:MM\" or \"weekly <mon..sun> HH:MM\" (UTC)");
        let words: Vec<&str> = s.split_whitespace().collect();
        let (weekday, at) = match words.as_slice() {
            ["daily", at] => (None, *at),
            ["weekly", day, at] => (Some(weekday(day).ok_or_else(usage)?), *at),
            _ => return Err(usage()),
        };
        let (h, m) = at.split_once(':').ok_or_else(usage)?;
        let at = match (h.parse(), m.parse()) {
            (Ok(h), Ok(m)) => Time::from_hms(h, m, 0).map_err(|_| usage())?,
            _ => return Err(usage()),
        };
        Ok(Self { weekday, at })
    }
}

impl fmt::Display for Schedule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.weekday {
            None => write!(f, "daily {:02}:{:02}", self.at.hour(), self.at.minute()),
            Some(w) => write!(
                f,
                "weekly {} {:02}:{:02}",
                &w.to_string()[..3].to_lowercase(),
                self.at.hour(),
                self.at.minute()
            ),
        }
    }
}

fn weekday(s: &str) -> Option<Weekday> {
    Some(match s {
        "mon" => Weekday::Monday,
        "tue" => Weekday::Tuesday,
        "wed" => Weekday::Wednesday,
        "thu" => Weekday::Thursday,
        "fri" => Weekday::Friday,
        "sat" => Weekday::Saturday,
        "sun" => Weekday::Sunday,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;

    #[test]
    fn parses_and_steps() {
        let daily: Schedule = "daily 03:15".parse().unwrap();
        assert_eq!(
            daily.next_after(datetime!(2026-11-03 03:15 UTC)),
            datetime!(2026-11-04 03:15 UTC)
        );
        assert_eq!(
            daily.next_after(datetime!(2026-11-03 03:14:59 UTC)),
            datetime!(2026-11-03 03:15 UTC)
        );
        let weekly: Schedule = "weekly sun 05:00".parse().unwrap();
        // 2026-11-03 is a Tuesday.
        assert_eq!(
            weekly.next_after(datetime!(2026-11-03 12:00 UTC)),
            datetime!(2026-11-08 05:00 UTC)
        );
        assert_eq!(weekly.to_string(), "weekly sun 05:00");
        for bad in [
            "daily",
            "daily 25:00",
            "daily 3:60",
            "weekly xyz 01:00",
            "hourly",
        ] {
            assert!(bad.parse::<Schedule>().is_err(), "{bad}");
        }
    }
}
