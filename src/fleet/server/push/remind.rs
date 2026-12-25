//! Reminders: while a session still needs input, each device whose settings ask for them gets a
//! reminder every `reminder_minutes`, at most [`MAX_REMINDERS`] per wait. What has been sent is
//! kept in memory only; see [`Reminders::due`] for why a restart never causes a burst.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use super::{Category, PushToken, MAX_REMINDERS};

/// A session that needs input now, and since when.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wait {
    pub session_id: String,
    /// When this wait started, as far as the server knows.
    pub since: Instant,
    /// The wait was already going when the server first saw the session (after a restart, or
    /// its machine's first report): its real start is unknown, so it gets one reminder at most.
    pub baseline: bool,
    /// The session works on meanwhile, which a flag lets it: no reminder now, but the clock and
    /// the count go on.
    pub paused: bool,
}

#[derive(Clone, Copy, Debug)]
struct Sent {
    since: Instant,
    /// Reminder thresholds (`since + k × interval`) accounted for.
    count: u32,
    /// The thresholds after `from.1` count from `from.0`: that one came late, after a pause.
    from: (Instant, u32),
    /// The wait was paused, and what fell due meanwhile, if anything, was not sent yet.
    paused: bool,
    /// Whether one of them reached the device ([`Reminders::reached`]).
    reached: bool,
}

/// How long what was sent for a wait that is gone is kept (its machine may be offline), and a
/// [`Reminders::restart`]: longer than a flag is likely to stand. Forgetting one that still counts
/// would have its wait reminded of again.
const KEEP: std::time::Duration = std::time::Duration::from_secs(30 * 86_400);

/// Per (device, session): which wait it was and how many reminders it is past.
#[derive(Default)]
pub struct Reminders {
    sent: HashMap<(String, String), Sent>,
    /// Sessions whose reminder clock starts over at a later moment than their wait began: the
    /// owner was at a view ([`Reminders::restart`]).
    restarted: HashMap<String, Instant>,
    /// The same for one device, `(token, session)`: it was just told ([`Reminders::told`]).
    told: HashMap<(String, String), Instant>,
}

/// A reminder that is due: [`Reminders::sent`] counts it once it was handed to the sender.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Due {
    pub token: String,
    pub session_id: String,
    since: Instant,
    /// The count once sent.
    count: u32,
    /// It fell due while the wait was paused: the next is an interval after this moment.
    late: Option<Instant>,
}

impl Reminders {
    /// The reminders to send now, at most one per (device, session). A wait's k-th reminder
    /// (k = 1..3) is due at `since + k × interval`, with the device's current interval (so a
    /// settings change applies on the next tick). Nothing counts until [`Reminders::sent`]: one
    /// held back (a backoff, a full per-device cap) is due again on the next tick, so it is
    /// delayed, not lost. When several thresholds have passed since the last one sent (the
    /// interval was shortened, reminders were switched back on, the session came back after its
    /// machine was gone, the reminder was held back) only one reminder is sent and the ones
    /// missed count as sent: never a burst. Those that passed while a flag's wait was paused count
    /// as one, and the next is an interval after that one was sent. A wait with an unknown start
    /// ([`Wait::baseline`]) gets at most one, a paused one none until it goes on. A session that
    /// waits anew starts from zero; one whose wait was only out of sight (its machine was gone)
    /// goes on. A device without reminders, or with Needs you off, gets none.
    pub fn due(&mut self, now: Instant, waiting: &[Wait], devices: &[PushToken]) -> Vec<Due> {
        let mut out = Vec::new();
        let mut live = HashSet::new();
        for w in waiting {
            let mut w = w.clone();
            if let Some(at) = self.restarted.get(&w.session_id) {
                w.since = w.since.max(*at);
            }
            for d in devices {
                let key = (d.token.clone(), w.session_id.clone());
                live.insert(key.clone());
                let mut w = w.clone();
                if let Some(at) = self.told.get(&key) {
                    w.since = w.since.max(*at);
                }
                if !d.wants(Category::Reminder) {
                    continue;
                }
                let Some(every) = d.prefs.and_then(|p| p.reminder_every()) else {
                    continue;
                };
                let anew = Sent {
                    since: w.since,
                    count: 0,
                    from: (w.since, 0),
                    paused: false,
                    reached: false,
                };
                let s = self.sent.entry(key.clone()).or_insert(anew);
                if s.since != w.since {
                    *s = anew;
                }
                let cap = if w.baseline { 1 } else { MAX_REMINDERS };
                s.paused |= w.paused;
                if w.paused || s.count >= cap {
                    continue;
                }
                let (from, before) = s.from;
                let passed = now.saturating_duration_since(from).as_secs() / every.as_secs().max(1);
                let passed = (u64::from(before) + passed).min(u64::from(MAX_REMINDERS)) as u32;
                if passed <= s.count {
                    s.paused = false;
                } else {
                    let count = if s.paused { s.count + 1 } else { passed };
                    out.push(Due {
                        token: key.0,
                        session_id: key.1,
                        since: w.since,
                        count: if w.baseline { cap } else { count },
                        late: s.paused.then_some(now),
                    });
                }
            }
        }
        self.sent
            .retain(|k, s| live.contains(k) || now.saturating_duration_since(s.since) < KEEP);
        out
    }

    /// Count session `session_id`'s reminders from `now` on (the owner just saw it): its next one
    /// is an interval away. A wait that begins later counts from its start.
    pub fn restart(&mut self, session_id: &str, now: Instant) {
        // A restart older than a wait's start changes nothing: those are only kept for a while.
        self.restarted
            .retain(|_, at| now.saturating_duration_since(*at) < KEEP);
        self.restarted.insert(session_id.to_owned(), now);
    }

    /// [`Reminders::restart`] for device `token` only: a push that went late just told it.
    /// Not once a reminder of the wait reached it: the count goes on.
    pub fn told(&mut self, token: &str, session_id: &str, now: Instant) {
        self.told
            .retain(|_, at| now.saturating_duration_since(*at) < KEEP);
        let key = (token.to_owned(), session_id.to_owned());
        if !self.sent.get(&key).is_some_and(|s| s.reached) {
            self.told.insert(key, now);
        }
    }

    /// `due` reached its device.
    pub fn reached(&mut self, due: &Due) {
        let key = (due.token.clone(), due.session_id.clone());
        if let Some(s) = self.sent.get_mut(&key).filter(|s| s.since == due.since) {
            s.reached = true;
        }
    }

    /// Count `due` as sent (it was handed to the sender), unless its wait has ended since.
    pub fn sent(&mut self, due: &Due) {
        if let Some(s) = self
            .sent
            .get_mut(&(due.token.clone(), due.session_id.clone()))
            .filter(|s| s.since == due.since)
        {
            s.count = s.count.max(due.count);
            if let Some(at) = due.late {
                s.from = (at, s.count);
                s.paused = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::server::auth::Platform;
    use crate::fleet::server::push::PushPrefs;
    use std::time::Duration;

    const MIN: Duration = Duration::from_secs(60);

    fn device(token: &str, prefs: Option<PushPrefs>) -> PushToken {
        PushToken {
            token: token.into(),
            name: "phone".into(),
            platform: Platform::Android,
            prefs,
        }
    }

    fn every(minutes: u32) -> PushPrefs {
        PushPrefs {
            reminder_minutes: minutes,
            ..PushPrefs::default()
        }
    }

    fn wait(id: &str, since: Instant) -> Wait {
        Wait {
            session_id: id.into(),
            since,
            baseline: false,
            paused: false,
        }
    }

    /// Ticks every 10 s from `from` to `to` (inclusive); the minutes (from `t0`) reminders fired.
    fn run(
        r: &mut Reminders,
        t0: Instant,
        from: u64,
        to: u64,
        waiting: &[Wait],
        devices: &[PushToken],
    ) -> Vec<(u64, String)> {
        let mut fired = Vec::new();
        let mut s = from * 60;
        while s <= to * 60 {
            for d in r.due(t0 + Duration::from_secs(s), waiting, devices) {
                r.sent(&d);
                fired.push((s / 60, d.token));
            }
            s += 10;
        }
        fired
    }

    fn at(fired: &[(u64, String)]) -> Vec<u64> {
        fired.iter().map(|(m, _)| *m).collect()
    }

    #[test]
    fn fires_at_each_interval_up_to_three() {
        let t0 = Instant::now();
        let mut r = Reminders::default();
        let w = [wait("s1", t0)];
        let d = [device("phone", Some(PushPrefs::default()))];
        assert_eq!(at(&run(&mut r, t0, 0, 120, &w, &d)), [15, 30, 45]);
        // Another device with its own interval.
        let mut r = Reminders::default();
        let d = [
            device("phone", Some(every(5))),
            device("tab", Some(every(30))),
        ];
        let fired = run(&mut r, t0, 0, 120, &w, &d);
        assert_eq!(
            fired,
            [
                (5, "phone".to_string()),
                (10, "phone".into()),
                (15, "phone".into()),
                (30, "tab".into()),
                (60, "tab".into()),
                (90, "tab".into()),
            ]
        );
    }

    #[test]
    fn stops_when_answered() {
        let t0 = Instant::now();
        let mut r = Reminders::default();
        let w = [wait("s1", t0)];
        let d = [device("phone", Some(PushPrefs::default()))];
        assert_eq!(at(&run(&mut r, t0, 0, 20, &w, &d)), [15]);
        // Answered at minute 20, between ticks: nothing after, even past the next threshold.
        assert!(run(&mut r, t0, 20, 120, &[], &d).is_empty());
    }

    #[test]
    fn restarts_count_on_a_new_wait() {
        let t0 = Instant::now();
        let mut r = Reminders::default();
        let d = [device("phone", Some(PushPrefs::default()))];
        assert_eq!(
            at(&run(&mut r, t0, 0, 50, &[wait("s1", t0)], &d)),
            [15, 30, 45]
        );
        // Answered, worked, then asked again at minute 60: three more, from the new wait.
        let again = t0 + 60 * MIN;
        assert!(run(&mut r, t0, 50, 59, &[], &d).is_empty());
        assert_eq!(
            at(&run(&mut r, t0, 60, 200, &[wait("s1", again)], &d)),
            [75, 90, 105]
        );
        // The same, without a tick in between that saw it answered: the new start resets it.
        let mut r = Reminders::default();
        run(&mut r, t0, 0, 50, &[wait("s1", t0)], &d);
        assert_eq!(
            at(&run(&mut r, t0, 60, 200, &[wait("s1", again)], &d)),
            [75, 90, 105]
        );
    }

    #[test]
    fn pref_change_applies_next_tick() {
        let t0 = Instant::now();
        let w = [wait("s1", t0)];
        let mut r = Reminders::default();
        let fired = run(&mut r, t0, 0, 20, &w, &[device("phone", Some(every(15)))]);
        assert_eq!(at(&fired), [15]);
        // Switched to 5 minutes at minute 20 (thresholds 5..20 passed): one catch-up now, not a
        // burst, then the schedule goes on (the cap is 3: thresholds 1..3 are all past).
        let fired = run(&mut r, t0, 20, 60, &w, &[device("phone", Some(every(5)))]);
        assert_eq!(at(&fired), [20]);
        // Off: none, also later.
        let mut r = Reminders::default();
        run(&mut r, t0, 0, 20, &w, &[device("phone", Some(every(15)))]);
        let off = PushPrefs {
            reminders: false,
            ..every(15)
        };
        assert!(run(&mut r, t0, 20, 120, &w, &[device("phone", Some(off))]).is_empty());
        // Longer after two were sent: the third comes at the new interval's third threshold.
        let mut r = Reminders::default();
        let fired = run(&mut r, t0, 0, 20, &w, &[device("phone", Some(every(10)))]);
        assert_eq!(at(&fired), [10, 20]);
        let fired = run(&mut r, t0, 21, 200, &w, &[device("phone", Some(every(30)))]);
        assert_eq!(at(&fired), [90]);
    }

    #[test]
    fn restart_sends_at_most_one_catch_up() {
        let t0 = Instant::now();
        let d = [device("phone", Some(PushPrefs::default()))];
        // A fresh state (the server restarted) and a wait it knows began 35 minutes ago: one
        // reminder now, then the third at 45.
        let mut r = Reminders::default();
        let fired = run(&mut r, t0, 35, 120, &[wait("s1", t0)], &d);
        assert_eq!(at(&fired), [35, 45]);
        // A wait whose start it cannot know (already waiting when first seen): one, then none.
        let mut r = Reminders::default();
        let w = [Wait {
            baseline: true,
            ..wait("s1", t0)
        }];
        assert_eq!(at(&run(&mut r, t0, 0, 120, &w, &d)), [15]);
    }

    #[test]
    fn reminders_off_sends_none() {
        let t0 = Instant::now();
        let w = [wait("s1", t0), wait("s2", t0)];
        let off = PushPrefs {
            reminders: false,
            ..PushPrefs::default()
        };
        let mut r = Reminders::default();
        let d = [device("off", Some(off)), device("legacy", None)];
        assert!(run(&mut r, t0, 0, 120, &w, &d).is_empty());
        // Two devices, different settings: only the one that asked.
        let d = [device("off", Some(off)), device("on", Some(every(60)))];
        let fired = run(&mut r, t0, 0, 70, &w, &d);
        assert_eq!(
            fired,
            [(60, "on".to_string()), (60, "on".to_string())],
            "both sessions, only the device that wants them"
        );
    }

    #[test]
    fn needs_you_off_sends_no_reminders() {
        let t0 = Instant::now();
        let w = [wait("s1", t0)];
        let deaf = PushPrefs {
            needs_input: false,
            ..PushPrefs::default()
        };
        let mut r = Reminders::default();
        let d = [device("deaf", Some(deaf)), device("on", Some(every(15)))];
        let fired = run(&mut r, t0, 0, 120, &w, &d);
        assert!(fired.iter().all(|(_, t)| t == "on"), "{fired:?}");
        assert_eq!(at(&fired), [15, 30, 45]);
    }

    #[test]
    fn a_blocked_reminder_is_delayed_not_lost() {
        let t0 = Instant::now();
        let w = [wait("s1", t0)];
        let d = [device("phone", Some(PushPrefs::default()))];
        let mut r = Reminders::default();
        // Due at 15, but held back (backoff, a full cap) until minute 17: it is due on every
        // tick meanwhile, once per tick, and counts only when it is handed over.
        let mut held = 0;
        let mut s = 0;
        while s < 17 * 60 {
            let due = r.due(t0 + Duration::from_secs(s), &w, &d);
            assert!(due.len() <= 1, "never a burst");
            held += due.len();
            s += 10;
        }
        assert_eq!(held, 6 * 2, "every tick from 15:00 to 16:50");
        assert_eq!(at(&run(&mut r, t0, 17, 120, &w, &d)), [17, 30, 45]);
        // Held back past the next threshold: one catch-up when it goes through (the threshold
        // passed meanwhile counts, as with any catch-up), then the schedule goes on.
        let mut r = Reminders::default();
        for s in (0..=35 * 60).step_by(10) {
            r.due(t0 + Duration::from_secs(s), &w, &d);
        }
        assert_eq!(at(&run(&mut r, t0, 36, 120, &w, &d)), [36, 45]);
    }

    #[test]
    fn a_restart_counts_reminders_from_then() {
        let t0 = Instant::now();
        let w = [wait("s1", t0)];
        let d = [device("phone", Some(PushPrefs::default()))];
        let mut r = Reminders::default();
        // The owner was at a view until minute 20 (restarted every tick): no reminder while
        // there, the first an interval after they left.
        for m in 0..=20 {
            r.restart("s1", t0 + MIN * m);
            assert!(r.due(t0 + MIN * m, &w, &d).is_empty(), "minute {m}");
        }
        assert_eq!(at(&run(&mut r, t0, 21, 120, &w, &d)), [35, 50, 65]);
        // A new wait after the restart counts from its own start.
        let mut r = Reminders::default();
        r.restart("s1", t0);
        let later = [wait("s1", t0 + MIN * 10)];
        assert_eq!(at(&run(&mut r, t0, 0, 60, &later, &d)), [25, 40, 55]);
        // Restarts are forgotten after a while.
        r.restart("s2", t0 + KEEP);
        assert_eq!(r.restarted.len(), 1);
    }
}
