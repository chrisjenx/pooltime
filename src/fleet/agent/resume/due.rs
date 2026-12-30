//! Which of a session's schedules fell due while its machine was down. Claude Code arms the coming
//! ones again when the session starts, and says nothing of a slot that passed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::fleet::agent::moves::conversation::Ids;
use crate::fleet::agent::moves::{crons, source};
use crate::fleet::claude::activity::LiveCron;

const MINUTE: u64 = 60_000;
/// How far back a slot is looked for.
const FAR: u64 = 40 * 24 * 60 * MINUTE;

/// A schedule whose time passed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Missed {
    /// The latest time it should have run (Unix ms).
    pub at: u64,
    /// Its cron expression; `None` for a wake-up the session set itself (`ScheduleWakeup`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    pub prompt: String,
}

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

/// The latest slot of the five-field cron `expr`, in local time, after `from` and up to `to`.
pub fn last_slot(expr: &str, from: u64, to: u64) -> Option<u64> {
    let f: Vec<&str> = expr.split_whitespace().collect();
    let [minute, hour, day, month, weekday] = f[..] else {
        return None;
    };
    let any_day = day.starts_with('*');
    let any_weekday = weekday.starts_with('*');
    let (minutes, hours) = (field(minute, 0, 59)?, field(hour, 0, 23)?);
    let (days, months) = (field(day, 1, 31)?, field(month, 1, 12)?);
    // Both 0 and 7 are Sunday.
    let weekdays: Vec<u32> = field(weekday, 0, 7)?.iter().map(|d| d % 7).collect();
    let mut at = to / MINUTE * MINUTE;
    let first = from.max(to.saturating_sub(FAR));
    while at > first {
        let utc = time::OffsetDateTime::from_unix_timestamp((at / 1000) as i64).ok()?;
        let t = utc.to_offset(crate::analytics::local_offset(utc));
        let on_day = days.contains(&u32::from(t.day()));
        let on_weekday = weekdays.contains(&u32::from(t.weekday().number_days_from_sunday()));
        // As cron does: with both given, either will do.
        let today = match (any_day, any_weekday) {
            (false, false) => on_day || on_weekday,
            _ => on_day && on_weekday,
        };
        if today
            && minutes.contains(&u32::from(t.minute()))
            && hours.contains(&u32::from(t.hour()))
            && months.contains(&u32::from(u8::from(t.month())))
        {
            return Some(at);
        }
        at -= MINUTE;
    }
    None
}

/// When a schedule kept in the session was made, first due and runs out, as Claude Code answered.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Made {
    at: u64,
    first: u64,
    /// `u64::MAX`: never.
    ends: u64,
}

/// What Claude Code answered to each schedule the session made, by the schedule's id.
fn made(transcript: &Path) -> HashMap<String, Made> {
    use std::io::BufRead;
    let mut all = HashMap::new();
    let Ok(file) = std::fs::File::open(transcript) else {
        return all;
    };
    for line in std::io::BufReader::new(file)
        .split(b'\n')
        .map_while(Result::ok)
    {
        if !line.windows(12).any(|w| w == b"\"nextFireAt\"") {
            continue;
        }
        let row: Value = serde_json::from_slice(&line).unwrap_or_default();
        let Some(said) = row.get("toolUseResult") else {
            continue;
        };
        // A time may have a fraction.
        let ms = |k: &str| said.get(k).and_then(Value::as_f64).map(|t| t as u64);
        let at = row.get("timestamp").and_then(Value::as_str);
        let at = at.and_then(crate::fleet::claude::state::parse_iso_ms);
        let id = said.get("id").and_then(Value::as_str);
        if let (Some(id), Some(at), Some(first)) = (id, at, ms("nextFireAt")) {
            let ends = ms("maxAgeMs").map_or(u64::MAX, |age| at.saturating_add(age));
            all.insert(id.to_owned(), Made { at, first, ends });
        }
    }
    all
}

/// When the schedule `c` last fell due after `from` and up to `to`. A one-shot is never dropped from
/// the list once it ran, so it counts only by the time Claude Code gave for it.
fn due(c: &LiveCron, made: Option<&Made>, from: u64, to: u64) -> Option<u64> {
    if !c.recurring {
        return made.map(|m| m.first).filter(|t| *t > from && *t <= to);
    }
    let (from, to) = made.map_or((from, to), |m| (from.max(m.at), to.min(m.ends)));
    last_slot(&c.cron, from, to)
}

/// The wake-up the session set itself last and hasn't taken back: when it is due, and its prompt.
fn own_wake(transcript: &Path) -> Option<(u64, String)> {
    use std::io::BufRead;
    let mut asked: Option<(String, String)> = None;
    let mut set = None;
    let file = std::fs::File::open(transcript).ok()?;
    for line in std::io::BufReader::new(file)
        .split(b'\n')
        .map_while(Result::ok)
    {
        let has = |m: &[u8]| line.windows(m.len()).any(|w| w == m);
        if !has(b"\"ScheduleWakeup\"") && !(asked.is_some() && has(b"\"scheduledFor\"")) {
            continue;
        }
        let Ok(row) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if row.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let blocks = row.pointer("/message/content").and_then(Value::as_array);
        for b in blocks.into_iter().flatten() {
            let text = |k: &str| b.get(k).and_then(Value::as_str).unwrap_or_default();
            if text("type") == "tool_use" && text("name") == "ScheduleWakeup" {
                if b.pointer("/input/stop").and_then(Value::as_bool) == Some(true) {
                    (asked, set) = (None, None);
                } else {
                    let prompt = b.pointer("/input/prompt").and_then(Value::as_str);
                    let prompt = prompt.unwrap_or_default().to_owned();
                    asked = Some((text("id").to_owned(), prompt));
                }
            }
            if let Some((_, prompt)) = asked.take_if(|(id, _)| text("tool_use_id") == *id) {
                let at = row.pointer("/toolUseResult/scheduledFor");
                set = at.and_then(Value::as_u64).map(|at| (at, prompt)).or(set);
            }
        }
    }
    set
}

/// The schedules of a session that fell due after `from` and up to `to`. A one-shot kept in the
/// project's file is left out: Claude Code asks the user about that itself.
pub fn missed(
    config_dir: &Path,
    job: &str,
    id: &str,
    cwd: &Path,
    from: u64,
    to: u64,
) -> Vec<Missed> {
    let Ok(ids) = Ids::of(config_dir, Some(job), id) else {
        return Vec::new();
    };
    let transcript = ids.transcript(config_dir);
    let mut all = transcript
        .as_deref()
        .map(source::session_crons_in)
        .unwrap_or_default();
    let mut places: Vec<PathBuf> = vec![cwd.to_path_buf()];
    if let Ok(top) = crate::fleet::agent::moves::git_out(cwd, &["rev-parse", "--show-toplevel"]) {
        places = crons::places(cwd, Path::new(&top));
    }
    let kept = crons::take_from(&places, &ids);
    let kept = kept.iter().map(|(_, t)| source::as_live(t));
    all.extend(kept.filter(|c| c.recurring));
    let made = transcript.as_deref().map(made).unwrap_or_default();
    let mut missed: Vec<Missed> = all
        .into_iter()
        .filter_map(|c| {
            Some(Missed {
                at: due(&c, c.id.as_ref().and_then(|id| made.get(id)), from, to)?,
                cron: Some(c.cron),
                prompt: c.prompt,
            })
        })
        .collect();
    let own = transcript.as_deref().and_then(own_wake);
    if let Some((at, prompt)) = own.filter(|(at, _)| *at > from && *at <= to) {
        missed.push(Missed {
            at,
            cron: None,
            prompt,
        });
    }
    missed.sort_by_key(|m| m.at);
    missed
}

/// Whether a schedule that lives in the session itself is still to come after `now`: it runs only while the
/// session does.
pub fn to_come(transcript: &Path, now: u64) -> bool {
    let made = made(transcript);
    let comes = |c: &LiveCron| match c.id.as_ref().and_then(|id| made.get(id)) {
        Some(m) if c.recurring => m.ends > now,
        Some(m) => m.first > now,
        None => c.recurring,
    };
    source::session_crons_in(transcript).iter().any(comes)
        || own_wake(transcript).is_some_and(|(at, _)| at > now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Local wall-clock time as Unix ms.
    fn at(day: u8, hour: u8, minute: u8) -> u64 {
        let date = time::Date::from_calendar_date(2026, time::Month::December, day).unwrap();
        let naive = date.with_hms(hour, minute, 0).unwrap().assume_utc();
        let off = crate::analytics::local_offset(naive);
        ((naive.unix_timestamp() - i64::from(off.whole_seconds())) * 1000) as u64
    }

    #[test]
    fn a_slot_in_the_gap_is_found_and_one_outside_is_not() {
        // 30 December 2026 is a Wednesday.
        let (down, up) = (at(30, 8, 57), at(30, 10, 3));
        for (expr, slot) in [
            ("0 9 * * *", Some(at(30, 9, 0))),
            ("*/15 * * * *", Some(at(30, 10, 0))),
            ("7 * * * *", Some(at(30, 9, 7))),
            ("0 9 30 12 *", Some(at(30, 9, 0))),
            ("0 9 * * 1-5", Some(at(30, 9, 0))),
            ("0 9 * * 3", Some(at(30, 9, 0))),
            ("0 9 1 * 3", Some(at(30, 9, 0))),
            ("5/20 9 * * *", Some(at(30, 9, 45))),
            ("0,30 9 * * *", Some(at(30, 9, 30))),
            ("0 8 * * *", None),
            ("0 11 * * *", None),
            ("0 9 29 12 *", None),
            ("0 9 * * 0,7", None),
            ("0 9 * 11 *", None),
            // Nothing that can be read.
            ("0 9 * *", None),
            ("x 9 * * *", None),
            ("61 9 * * *", None),
            ("*/0 9 * * *", None),
        ] {
            assert_eq!(last_slot(expr, down, up), slot, "{expr}");
        }
        assert_eq!(last_slot("0 9 * * *", at(30, 9, 0), up), None, "ran before");
        assert_eq!(last_slot("0 9 * * *", at(27, 0, 0), up), Some(at(30, 9, 0)));
    }

    #[test]
    fn one_that_ran_or_ran_out_is_not_missed() {
        let (down, up) = (at(30, 14, 20), at(30, 14, 40));
        let cron = |recurring| LiveCron {
            id: Some("a".into()),
            cron: "30 14 * * *".into(),
            prompt: "deploy it".into(),
            recurring,
            durable: false,
        };
        let slot = at(30, 14, 30);
        let made = |at: u64, first: u64, ends: u64| Some(Made { at, first, ends });
        let on = |c: &LiveCron, m: Option<Made>| due(c, m.as_ref(), down, up);
        // Ran on Monday.
        let monday = made(at(28, 9, 0), at(28, 14, 30), u64::MAX);
        assert_eq!(on(&cron(false), monday), None);
        assert_eq!(
            on(&cron(false), made(at(30, 9, 0), slot, u64::MAX)),
            Some(slot)
        );
        assert_eq!(on(&cron(false), None), None, "not known when");
        assert_eq!(on(&cron(true), monday), Some(slot));
        assert_eq!(on(&cron(true), None), Some(slot));
        let ran_out = made(at(1, 9, 0), at(1, 14, 30), at(30, 9, 0));
        assert_eq!(on(&cron(true), ran_out), None);
    }

    #[test]
    fn a_wake_up_counts_until_it_is_taken_back_or_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let call = |id: &str, input: Value| {
            json!({"type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": id, "name": "ScheduleWakeup", "input": input}]}})
        };
        let result = |id: &str, at: u64| {
            json!({"type": "user", "toolUseResult": {"scheduledFor": at}, "message": {"content": [
                {"type": "tool_result", "tool_use_id": id, "content": "ok"}]}})
        };
        let read = |rows: &[Value]| {
            let text: Vec<String> = rows.iter().map(Value::to_string).collect();
            std::fs::write(&path, text.join("\n")).unwrap();
            own_wake(&path)
        };
        let one = [call("a", json!({"prompt": "look"})), result("a", 5)];
        assert_eq!(read(&one), Some((5, "look".into())));
        let mut two = one.to_vec();
        two.extend([call("b", json!({"prompt": "again"})), result("b", 9)]);
        assert_eq!(read(&two), Some((9, "again".into())));
        two.push(call("c", json!({"stop": true})));
        assert_eq!(read(&two), None);
        assert_eq!(read(&[]), None);
    }
}
