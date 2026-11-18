//! Triggers' schedules (docs/board-automation.md §9.2): a five-field cron
//! expression (minute, hour, day of month, month, day of week) in an IANA
//! time zone, or `every 15m`.

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp, ToSpan, Zoned};

#[derive(Debug, Clone)]
pub enum Schedule {
    Every(i64),
    Cron { cron: Cron, tz: TimeZone },
}

/// Each field's allowed values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cron {
    minutes: Vec<i8>,
    hours: Vec<i8>,
    days: Vec<i8>,
    months: Vec<i8>,
    weekdays: Vec<i8>,
    any_day: bool,
    any_weekday: bool,
}

fn field(s: &str, lo: i8, hi: i8, what: &str) -> Result<Vec<i8>, String> {
    let mut out = Vec::new();
    for part in s.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, st)) => (
                r,
                st.parse::<i8>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| format!("bad step {st:?} in the {what}"))?,
            ),
            None => (part, 1),
        };
        let (a, b) = if range == "*" {
            (lo, hi)
        } else if let Some((a, b)) = range.split_once('-') {
            let num = |x: &str| x.parse::<i8>().map_err(|_| format!("bad {what} {x:?}"));
            (num(a)?, num(b)?)
        } else {
            let n = range
                .parse::<i8>()
                .map_err(|_| format!("bad {what} {range:?}"))?;
            (n, if step > 1 { hi } else { n })
        };
        if a < lo || b > hi || a > b {
            return Err(format!("the {what} goes {lo} to {hi}"));
        }
        let mut v = a;
        while v <= b {
            out.push(v);
            v += step;
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

impl Cron {
    pub fn parse(s: &str) -> Result<Self, String> {
        let parts: Vec<&str> = s.split_whitespace().collect();
        let [m, h, dom, mon, dow] = parts[..] else {
            return Err("a cron expression has five fields: minute hour day month weekday".into());
        };
        let mut weekdays = field(dow, 0, 7, "weekday")?;
        // 7 is Sunday too.
        if weekdays.contains(&7) {
            weekdays.retain(|d| *d != 7);
            if !weekdays.contains(&0) {
                weekdays.insert(0, 0);
            }
        }
        Ok(Self {
            minutes: field(m, 0, 59, "minute")?,
            hours: field(h, 0, 23, "hour")?,
            days: field(dom, 1, 31, "day of the month")?,
            months: field(mon, 1, 12, "month")?,
            weekdays,
            any_day: dom == "*",
            any_weekday: dow == "*",
        })
    }

    /// Whether the date's day matches: when both day fields are set, either does (as cron has it).
    fn day_matches(&self, d: Date) -> bool {
        if !self.months.contains(&d.month()) {
            return false;
        }
        let dom = self.days.contains(&d.day());
        let dow = self.weekdays.contains(&d.weekday().to_sunday_zero_offset());
        match (self.any_day, self.any_weekday) {
            (true, true) => true,
            (false, true) => dom,
            (true, false) => dow,
            (false, false) => dom || dow,
        }
    }

    /// The first matching minute strictly after `after`, in `tz`, within four years.
    pub fn next(&self, after: &Zoned, tz: &TimeZone) -> Option<Zoned> {
        let start = after.datetime();
        let mut day = start.date();
        let first = start.time();
        for _ in 0..(366 * 4) {
            if self.day_matches(day) {
                for &h in &self.hours {
                    for &m in &self.minutes {
                        let t = Time::new(h, m, 0, 0).ok()?;
                        if day == start.date()
                            && t <= first.with().second(0).subsec_nanosecond(0).build().ok()?
                        {
                            continue;
                        }
                        let at = DateTime::from_parts(day, t);
                        // A time a DST gap skips runs at the gap's end.
                        if let Ok(z) = tz.to_ambiguous_zoned(at).compatible()
                            && z.timestamp() > after.timestamp()
                        {
                            return Some(z);
                        }
                    }
                }
            }
            day = day.tomorrow().ok()?;
        }
        None
    }
}

/// `15m`, `2h`, `1d`: its seconds.
fn interval(s: &str) -> Result<i64, String> {
    let s = s.trim();
    let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: i64 = n.parse().map_err(|_| format!("bad interval {s:?}"))?;
    let secs = match unit.trim() {
        "m" | "min" | "mins" | "minute" | "minutes" => n * 60,
        "h" | "hour" | "hours" => n * 3600,
        "d" | "day" | "days" => n * 86_400,
        _ => {
            return Err(format!(
                "an interval is minutes (15m), hours (2h) or days (1d), not {s:?}"
            ));
        }
    };
    if secs < 60 {
        return Err("a schedule runs at most once a minute".into());
    }
    Ok(secs)
}

impl Schedule {
    /// `every 15m`, or a cron expression in `tz` (an IANA name; UTC by default).
    pub fn parse(spec: &str, tz: Option<&str>) -> Result<Self, String> {
        let spec = spec.trim();
        if let Some(every) = spec.strip_prefix("every ") {
            return Ok(Self::Every(interval(every)?));
        }
        let tz = match tz.map(str::trim).filter(|t| !t.is_empty()) {
            None | Some("UTC") => TimeZone::UTC,
            Some(name) => TimeZone::get(name).map_err(|_| format!("no time zone {name:?}"))?,
        };
        Ok(Self::Cron {
            cron: Cron::parse(spec)?,
            tz,
        })
    }

    /// When it's due next after `after`.
    pub fn next(&self, after: Timestamp) -> Option<Timestamp> {
        match self {
            Self::Every(secs) => after.checked_add(Span::new().seconds(*secs)).ok(),
            Self::Cron { cron, tz } => cron
                .next(&after.to_zoned(tz.clone()), tz)
                .map(|z| z.timestamp()),
        }
    }
}

/// `time`'s instant as jiff's.
pub fn to_jiff(t: time::OffsetDateTime) -> Timestamp {
    Timestamp::from_second(t.unix_timestamp()).unwrap_or(Timestamp::UNIX_EPOCH)
        + (t.nanosecond() as i64).nanoseconds()
}

/// jiff's instant as `time`'s.
pub fn from_jiff(t: Timestamp) -> time::OffsetDateTime {
    time::OffsetDateTime::from_unix_timestamp_nanos(t.as_nanosecond())
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    #[test]
    fn cron_runs_at_the_next_matching_minute() {
        let weekdays = Schedule::parse("0 9 * * 1-5", None).unwrap();
        // Friday 10:00 UTC: next is Monday 09:00.
        assert_eq!(
            weekdays.next(at("2026-11-20T10:00:00Z")),
            Some(at("2026-11-23T09:00:00Z"))
        );
        assert_eq!(
            weekdays.next(at("2026-11-23T08:59:30Z")),
            Some(at("2026-11-23T09:00:00Z"))
        );
        // Exactly at a run: the one after.
        assert_eq!(
            weekdays.next(at("2026-11-23T09:00:00Z")),
            Some(at("2026-11-24T09:00:00Z"))
        );
        let quarter = Schedule::parse("*/15 * * * *", None).unwrap();
        assert_eq!(
            quarter.next(at("2026-11-20T10:07:00Z")),
            Some(at("2026-11-20T10:15:00Z"))
        );
        // Day of month or day of week, as cron has it; 7 is Sunday.
        let either = Schedule::parse("0 0 1 * 7", None).unwrap();
        assert_eq!(
            either.next(at("2026-11-20T00:00:00Z")),
            Some(at("2026-11-22T00:00:00Z"))
        );
        assert_eq!(
            either.next(at("2026-11-29T01:00:00Z")),
            Some(at("2026-12-01T00:00:00Z"))
        );
    }

    #[test]
    fn cron_follows_its_time_zone() {
        let nine = Schedule::parse("0 9 * * *", Some("America/New_York")).unwrap();
        // 9:00 in New York is 14:00 UTC in winter, 13:00 in summer.
        assert_eq!(
            nine.next(at("2026-11-20T15:00:00Z")),
            Some(at("2026-11-21T14:00:00Z"))
        );
        assert_eq!(
            nine.next(at("2026-07-01T00:00:00Z")),
            Some(at("2026-07-01T13:00:00Z"))
        );
        // A time the spring-forward gap skips runs when the gap ends.
        let gap = Schedule::parse("30 2 * * *", Some("America/New_York")).unwrap();
        assert_eq!(
            gap.next(at("2026-03-08T05:00:00Z")),
            Some(at("2026-03-08T07:30:00Z"))
        );
    }

    #[test]
    fn every_and_bad_schedules() {
        assert_eq!(
            Schedule::parse("every 15m", None)
                .unwrap()
                .next(at("2026-11-20T10:00:00Z")),
            Some(at("2026-11-20T10:15:00Z"))
        );
        assert!(Schedule::parse("every 2h", None).is_ok());
        for bad in [
            "every 10s",
            "every soon",
            "0 9 * *",
            "61 * * * *",
            "0 9 * * 8",
            "*/0 * * * *",
        ] {
            assert!(Schedule::parse(bad, None).is_err(), "{bad}");
        }
        assert!(Schedule::parse("0 9 * * *", Some("Mars/Olympus")).is_err());
    }
}
