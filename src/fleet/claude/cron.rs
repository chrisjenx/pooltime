//! When a five-field cron expression falls due, in local time, as Claude Code runs it.

const MINUTE: u64 = 60_000;
/// How far back or ahead a slot is looked for.
const FAR: u64 = 40 * 24 * 60 * MINUTE;

/// One field of a cron expression: the values it takes, or `None` when it can't be read.
fn field(text: &str, low: u32, high: u32) -> Option<Vec<u32>> {
    let mut all = Vec::new();
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => (r, s.parse::<u32>().ok().filter(|s| *s > 0)?),
            None => (part, 1),
        };
        let (from, to) = match range.split_once('-') {
            _ if range == "*" => (low, high),
            Some((a, b)) => (a.parse().ok()?, b.parse().ok()?),
            None => {
                let one = range.parse().ok()?;
                // `5/15` runs on from 5.
                (one, if part.contains('/') { high } else { one })
            }
        };
        if from < low || to > high || from > to {
            return None;
        }
        all.extend((from..=to).step_by(step as usize));
    }
    Some(all)
}

struct Cron {
    minutes: Vec<u32>,
    hours: Vec<u32>,
    days: Vec<u32>,
    months: Vec<u32>,
    weekdays: Vec<u32>,
    /// Both the day of the month and of the week are given.
    either_day: bool,
}

impl Cron {
    fn read(expr: &str) -> Option<Cron> {
        let f: Vec<&str> = expr.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = f[..] else {
            return None;
        };
        Some(Cron {
            minutes: field(minute, 0, 59)?,
            hours: field(hour, 0, 23)?,
            days: field(day, 1, 31)?,
            months: field(month, 1, 12)?,
            // Both 0 and 7 are Sunday.
            weekdays: field(weekday, 0, 7)?.iter().map(|d| d % 7).collect(),
            either_day: !day.starts_with('*') && !weekday.starts_with('*'),
        })
    }

    /// Whether it falls due in the minute that begins at `at`; else how many minutes on it could at the
    /// earliest.
    fn at(&self, at: u64) -> Result<(), u64> {
        let Ok(utc) = time::OffsetDateTime::from_unix_timestamp((at / 1000) as i64) else {
            return Err(1);
        };
        let t = utc.to_offset(crate::analytics::local_offset(utc));
        let on_day = self.days.contains(&u32::from(t.day()));
        let on_weekday =
            (self.weekdays).contains(&u32::from(t.weekday().number_days_from_sunday()));
        // As cron does: with both given, either will do.
        let today = match self.either_day {
            true => on_day || on_weekday,
            false => on_day && on_weekday,
        };
        let hour = today
            && self.hours.contains(&u32::from(t.hour()))
            && self.months.contains(&u32::from(u8::from(t.month())));
        match (hour, self.minutes.contains(&u32::from(t.minute()))) {
            (true, true) => Ok(()),
            (true, false) => Err(1),
            (false, _) => Err(60 - u64::from(t.minute())),
        }
    }
}

/// The latest slot of `expr` after `from` and up to `to` (Unix ms).
pub fn last_slot(expr: &str, from: u64, to: u64) -> Option<u64> {
    let cron = Cron::read(expr)?;
    let mut at = to / MINUTE * MINUTE;
    let first = from.max(to.saturating_sub(FAR));
    while at > first {
        if cron.at(at).is_ok() {
            return Some(at);
        }
        at -= MINUTE;
    }
    None
}

/// The first slot of `expr` after `from` (Unix ms).
pub fn next_slot(expr: &str, from: u64) -> Option<u64> {
    let cron = Cron::read(expr)?;
    let mut at = (from / MINUTE + 1) * MINUTE;
    while at <= from + FAR {
        match cron.at(at) {
            Ok(()) => return Some(at),
            Err(minutes) => at += minutes * MINUTE,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_slot_is_the_first_after() {
        let from = 1_800_000_000_000 / MINUTE * MINUTE;
        for expr in ["*/5 * * * *", "0 9 * * *", "30 8 * * 1-5", "0 0 1 * *"] {
            let next = next_slot(expr, from).unwrap();
            assert!(next > from, "{expr}");
            assert_eq!(last_slot(expr, from, next), Some(next), "{expr}");
            assert_eq!(last_slot(expr, from, next - 1), None, "{expr}: one before");
            assert!(next_slot(expr, next).unwrap() > next, "{expr}");
        }
        assert_eq!(next_slot("every day", from), None);
        assert_eq!(next_slot("0 0 31 2 *", from), None, "never");
    }
}
