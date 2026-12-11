//! Quiet hours: the owner's Slack Do Not Disturb (schedule plus a manual pause), a fixed local
//! window, or none. Times are Unix seconds (f64) like Slack's `dnd.info`.

use serde_json::Value;

use crate::config::QuietSetting;

/// Used when Slack's Do Not Disturb can't be read.
pub const FALLBACK_QUIET: (u32, u32) = (22 * 60, 8 * 60);
/// How long a Do Not Disturb reading is trusted.
pub const DND_CACHE_SECS: f64 = 600.0;

/// When the quiet window `(from, to)` (local minutes of day) that `t` falls in ends;
/// `clock` = local (minute of day, second).
pub fn quiet_end(t: f64, (minute, sec): (u32, u32), (from, to): (u32, u32)) -> Option<f64> {
    if from == to {
        return None;
    }
    let quiet = if from <= to {
        (from..to).contains(&minute)
    } else {
        minute >= from || minute < to
    };
    quiet.then(|| t - f64::from(sec) + f64::from((to + 1440 - minute) % 1440) * 60.0)
}

/// (start, end) windows from a `dnd.info` response; a manual pause runs from now.
pub fn dnd_windows(res: &Value, t: f64) -> Vec<(f64, f64)> {
    let num = |k: &str| res.get(k).and_then(Value::as_f64).unwrap_or(0.0);
    let on = |k: &str| res.get(k).and_then(Value::as_bool) == Some(true);
    let mut w = Vec::new();
    if on("snooze_enabled") && num("snooze_endtime") > t {
        w.push((t, num("snooze_endtime")));
    }
    if on("dnd_enabled") && num("next_dnd_end_ts") > num("next_dnd_start_ts") {
        w.push((num("next_dnd_start_ts"), num("next_dnd_end_ts")));
    }
    w
}

/// When the Do Not Disturb `t` falls in ends, following overlapping windows (a pause running
/// into the schedule).
pub fn dnd_end(t: f64, windows: &[(f64, f64)]) -> Option<f64> {
    let mut end: Option<f64> = None;
    loop {
        let at = end.unwrap_or(t);
        let next = windows
            .iter()
            .filter(|(s, e)| *s <= at && at < *e)
            .map(|(_, e)| *e)
            .fold(None, |m: Option<f64>, e| Some(m.map_or(e, |m| m.max(e))));
        match next {
            Some(e) if Some(e) != end => end = Some(e),
            _ => return end,
        }
    }
}

/// Local (minute of day, second) at Unix seconds `t`.
pub fn local_clock(t: f64) -> (u32, u32) {
    let secs = t as libc::time_t;
    // SAFETY: tm is plain old data; localtime_r only writes into it.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are valid for the duration of the call.
    unsafe { libc::localtime_r(&secs, &mut tm) };
    ((tm.tm_hour * 60 + tm.tm_min) as u32, tm.tm_sec as u32)
}

/// `HH:MM` local time at Unix seconds `t`.
pub fn local_hhmm(t: f64) -> String {
    let (m, _) = local_clock(t);
    format!("{:02}:{:02}", m / 60, m % 60)
}

/// The end of the quiet time `t` falls in, if any. `dnd` is the latest `dnd.info` reading
/// (`Err` when Slack couldn't be read: the fallback window applies); `clock` the local clock.
pub fn quiet_until(
    setting: QuietSetting,
    t: f64,
    clock: (u32, u32),
    dnd: Option<&Result<Vec<(f64, f64)>, String>>,
) -> Option<f64> {
    match setting {
        QuietSetting::Off => None,
        QuietSetting::Fixed(f, to) => quiet_end(t, clock, (f, to)),
        QuietSetting::Slack => match dnd {
            Some(Ok(w)) => dnd_end(t, w),
            _ => quiet_end(t, clock, FALLBACK_QUIET),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn quiet_hours_span_midnight_and_end_in_the_morning() {
        let night = (22 * 60, 8 * 60);
        assert_eq!(
            quiet_end(1000.0, (23 * 60, 30), night),
            Some(1000.0 - 30.0 + 9.0 * 3600.0)
        );
        assert_eq!(quiet_end(1000.0, (7 * 60 + 59, 0), night), Some(1060.0));
        assert_eq!(quiet_end(1000.0, (8 * 60, 0), night), None);
        assert_eq!(
            quiet_end(1000.0, (13 * 60, 0), (12 * 60, 14 * 60)),
            Some(1000.0 + 3600.0)
        );
        assert_eq!(quiet_end(1000.0, (13 * 60, 0), (600, 600)), None);
    }

    #[test]
    fn slack_dnd_holds_until_the_pause_or_schedule_ends() {
        let res = json!({"ok": true, "dnd_enabled": true, "next_dnd_start_ts": 1000, "next_dnd_end_ts": 5000, "snooze_enabled": true, "snooze_endtime": 7000});
        let w = dnd_windows(&res, 500.0);
        assert_eq!(
            dnd_end(500.0, &w),
            Some(7000.0),
            "pause from now runs into the schedule"
        );
        let sched = dnd_windows(
            &json!({"dnd_enabled": true, "next_dnd_start_ts": 1000, "next_dnd_end_ts": 5000}),
            2000.0,
        );
        assert_eq!(dnd_end(2000.0, &sched), Some(5000.0));
        assert_eq!(dnd_end(500.0, &sched), None, "schedule not started yet");
        assert_eq!(dnd_end(6000.0, &sched), None);
        assert_eq!(
            dnd_windows(&json!({"dnd_enabled": false, "snooze_enabled": false}), 1.0),
            vec![]
        );
    }

    #[test]
    fn quiet_until_per_setting() {
        let night = (23 * 60, 0);
        let day = (12 * 60, 0);
        assert_eq!(quiet_until(QuietSetting::Off, 0.0, night, None), None);
        assert_eq!(
            quiet_until(QuietSetting::Fixed(22 * 60, 8 * 60), 0.0, night, None),
            Some(9.0 * 3600.0)
        );
        // Slack unreadable: 22:00-08:00.
        let err = Err("ratelimited".to_string());
        assert_eq!(
            quiet_until(QuietSetting::Slack, 0.0, night, Some(&err)),
            Some(9.0 * 3600.0)
        );
        assert_eq!(quiet_until(QuietSetting::Slack, 0.0, day, None), None);
        // Slack readable: only its windows count, even at night.
        let ok = Ok(vec![(0.0, 50.0)]);
        assert_eq!(
            quiet_until(QuietSetting::Slack, 10.0, night, Some(&ok)),
            Some(50.0)
        );
        assert_eq!(
            quiet_until(QuietSetting::Slack, 60.0, night, Some(&ok)),
            None
        );
    }

    #[test]
    fn local_hhmm_is_well_formed() {
        let s = local_hhmm(0.0);
        assert_eq!(s.len(), 5);
        assert_eq!(&s[2..3], ":");
    }
}
