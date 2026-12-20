//! Whether the owner is at a pooltime view right now: each view reports (`POST
//! /fleet/v1/presence`) whether its terminal has focus and how long since its last key or mouse
//! input. Pushes are held while the owner is active ([`super::gate`]). In memory only: after a
//! restart nobody is active, and pushes behave as without presence. Nothing but times and a
//! focus flag is kept, and nothing is logged per report.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// A view not heard from this long is stale: its activity is what it last reported, so it ages
/// out on the same cool-off as one that stopped typing (a closed lid, a crashed view).
pub const STALE_AFTER: Duration = Duration::from_secs(90);

/// A view not heard from this long is forgotten.
const FORGET_AFTER: Duration = Duration::from_secs(3600);

/// At most this many views are kept; the longest-silent goes first.
const VIEWS_MAX: usize = 256;

/// The longest idle time taken as is; more is "idle for long" (and keeps `Instant` math sane).
const IDLE_MAX: Duration = Duration::from_secs(86_400);

/// `POST /fleet/v1/presence`'s body.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// Whether the view's terminal has focus; `None`: unknown (no focus reporting, or attached).
    #[serde(default)]
    pub focused: Option<bool>,
    /// Milliseconds since the view last saw a key or mouse event.
    pub idle_ms: u64,
}

#[derive(Clone, Copy, Debug)]
struct View {
    /// When it last saw input; `None` when that was longer ago than [`IDLE_MAX`].
    last_input: Option<Instant>,
    focused: Option<bool>,
    /// When it first reported losing focus (while it still has not regained it).
    focus_lost: Option<Instant>,
    heard: Instant,
}

impl View {
    /// When the owner was last active at it: its last input, cut at when it lost focus, and never
    /// later than when it was last heard from.
    fn activity_at(&self) -> Option<Instant> {
        let mut at = self.last_input?;
        if self.focused == Some(false) {
            if let Some(lost) = self.focus_lost {
                at = at.min(lost);
            }
        }
        Some(at.min(self.heard))
    }
}

#[derive(Default)]
struct Inner {
    views: HashMap<String, View>,
    /// The answer [`Presence::flipped`] last gave.
    was_active: bool,
}

/// Every view's latest report.
#[derive(Default)]
pub struct Presence {
    inner: Mutex<Inner>,
}

impl Presence {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Keep view `view`'s report `r`, received at `now`.
    pub fn report(&self, view: &str, r: Report, now: Instant) {
        let idle = Duration::from_millis(r.idle_ms);
        let last_input = (idle <= IDLE_MAX).then(|| now.checked_sub(idle)).flatten();
        let mut inner = self.lock();
        let before = inner.views.get(view).copied();
        let focus_lost = match (r.focused, before) {
            (Some(false), Some(b)) if b.focused == Some(false) => b.focus_lost.or(Some(now)),
            (Some(false), _) => Some(now),
            _ => None,
        };
        inner.views.insert(
            view.to_owned(),
            View {
                last_input,
                focused: r.focused,
                focus_lost,
                heard: now,
            },
        );
        inner
            .views
            .retain(|_, v| now.saturating_duration_since(v.heard) < FORGET_AFTER);
        while inner.views.len() > VIEWS_MAX {
            let Some(oldest) = inner
                .views
                .iter()
                .min_by_key(|(_, v)| v.heard)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            inner.views.remove(&oldest);
        }
    }

    /// The latest moment the owner was active at any view; `None` without reports (or none
    /// with input in the last day).
    pub fn activity_at(&self, now: Instant) -> Option<Instant> {
        let _ = now; // Stale views need no special case: their activity is never refreshed.
        self.lock()
            .views
            .values()
            .filter_map(View::activity_at)
            .max()
    }

    /// Whether the owner is active: some view saw input less than `idle_after` ago (cut at when
    /// it lost focus). Never with `idle_after` zero or without reports.
    pub fn active(&self, now: Instant, idle_after: Duration) -> bool {
        if idle_after.is_zero() {
            return false;
        }
        self.activity_at(now)
            .is_some_and(|at| now.saturating_duration_since(at) < idle_after)
    }

    /// Whether some view reported input after `t` (the owner saw what happened at `t`).
    pub fn input_after(&self, t: Instant) -> bool {
        self.lock()
            .views
            .values()
            .any(|v| v.last_input.is_some_and(|i| i > t))
    }

    /// [`Presence::active`], and whether that differs from what this last answered: the caller
    /// wakes the snapshot's subscribers when it does.
    pub fn flipped(&self, now: Instant, idle_after: Duration) -> (bool, bool) {
        let active = self.active(now, idle_after);
        let mut inner = self.lock();
        let flipped = inner.was_active != active;
        inner.was_active = active;
        (active, flipped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDLE: Duration = Duration::from_secs(300);

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    fn typed(ago_ms: u64, focused: Option<bool>) -> Report {
        Report {
            focused,
            idle_ms: ago_ms,
        }
    }

    #[test]
    fn typing_keeps_active() {
        let p = Presence::default();
        let t0 = Instant::now();
        assert!(!p.active(t0, IDLE), "no reports: nobody is active");
        assert_eq!(p.activity_at(t0), None);
        p.report("laptop", typed(0, Some(true)), t0);
        assert!(p.active(t0, IDLE));
        assert!(p.active(t0 + secs(299), IDLE));
        assert!(!p.active(t0 + secs(300), IDLE));
        // Typing again keeps it going.
        p.report("laptop", typed(0, Some(true)), t0 + secs(200));
        assert!(p.active(t0 + secs(499), IDLE));
        assert!(!p.active(t0 + secs(500), IDLE));
    }

    #[test]
    fn leaving_focus_starts_cool_off() {
        let p = Presence::default();
        let t0 = Instant::now() + secs(3600);
        // Input a minute ago, then focus lost now.
        p.report("laptop", typed(60_000, Some(false)), t0);
        let input = t0 - secs(60);
        assert_eq!(p.activity_at(t0), Some(input));
        assert!(p.active(input + secs(299), IDLE));
        assert!(!p.active(input + secs(300), IDLE));
        // Input seen while unfocused (a scroll) is cut at when focus went.
        p.report("laptop", typed(0, Some(false)), t0 + secs(30));
        assert_eq!(p.activity_at(t0 + secs(30)), Some(t0));
        // Focus back and typing: active from the new input.
        p.report("laptop", typed(0, Some(true)), t0 + secs(40));
        assert_eq!(p.activity_at(t0 + secs(40)), Some(t0 + secs(40)));
    }

    #[test]
    fn a_stale_view_ages_out() {
        let p = Presence::default();
        let t0 = Instant::now();
        p.report("laptop", typed(0, Some(true)), t0);
        // No more reports (lid closed mid-typing): idle on the same cool-off, never stuck.
        assert!(p.active(t0 + STALE_AFTER + secs(1), IDLE));
        assert!(!p.active(t0 + secs(300), IDLE));
        assert!(!p.active(t0 + secs(86_400), IDLE));
        assert!(p.activity_at(t0 + secs(400)).unwrap() <= t0);
    }

    #[test]
    fn any_view_keeps_active() {
        let p = Presence::default();
        let t0 = Instant::now() + secs(3600);
        p.report("laptop", typed(400_000, Some(true)), t0);
        assert!(!p.active(t0, IDLE));
        p.report("desktop", typed(1_000, None), t0);
        assert!(p.active(t0, IDLE));
        assert_eq!(p.activity_at(t0), Some(t0 - secs(1)));
        // Focus unknown counts as focused.
        assert!(p.active(t0 + secs(298), IDLE));
    }

    #[test]
    fn zero_idle_after_is_never_active() {
        let p = Presence::default();
        let t0 = Instant::now();
        p.report("laptop", typed(0, Some(true)), t0);
        assert!(!p.active(t0, Duration::ZERO));
        // A huge idle time is just "idle".
        p.report("laptop", typed(u64::MAX, Some(true)), t0);
        assert!(!p.active(t0, IDLE));
        assert_eq!(p.activity_at(t0), None);
    }

    #[test]
    fn input_after_tracks_latest() {
        let p = Presence::default();
        let t0 = Instant::now() + secs(3600);
        assert!(!p.input_after(t0 - secs(10)));
        p.report("laptop", typed(5_000, Some(true)), t0);
        assert!(p.input_after(t0 - secs(10)));
        assert!(!p.input_after(t0 - secs(5)));
        p.report("desktop", typed(0, None), t0 + secs(1));
        assert!(p.input_after(t0));
    }

    #[test]
    fn flipped_says_when_the_answer_changes() {
        let p = Presence::default();
        let t0 = Instant::now();
        assert_eq!(p.flipped(t0, IDLE), (false, false));
        p.report("laptop", typed(0, None), t0);
        assert_eq!(p.flipped(t0, IDLE), (true, true));
        assert_eq!(p.flipped(t0 + secs(1), IDLE), (true, false));
        assert_eq!(p.flipped(t0 + secs(300), IDLE), (false, true));
    }

    #[test]
    fn the_report_reads_focus_as_optional() {
        let r: Report = serde_json::from_str(r#"{"idle_ms": 12}"#).unwrap();
        assert_eq!(r, typed(12, None));
        let r: Report = serde_json::from_str(r#"{"focused": null, "idle_ms": 0}"#).unwrap();
        assert_eq!(r.focused, None);
        let r: Report = serde_json::from_str(r#"{"focused": false, "idle_ms": 0}"#).unwrap();
        assert_eq!(r.focused, Some(false));
    }
}
