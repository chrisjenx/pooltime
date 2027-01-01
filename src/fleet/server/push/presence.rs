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

/// A view not heard from for `idle_after` plus this long is forgotten: it can no longer make the
/// owner active (its activity is never later than when it was last heard), and the catch-up it
/// held back has long gone by then.
const FORGET_SLACK: Duration = STALE_AFTER;

/// The longest view instance id kept; a longer one is cut.
pub const VIEW_ID_MAX: usize = 64;

/// At most this many views are kept; the longest-silent goes first.
const VIEWS_MAX: usize = 256;

/// The longest idle time taken as is; more is "idle for long" (and keeps `Instant` math sane).
const IDLE_MAX: Duration = Duration::from_secs(86_400);

/// `POST /fleet/v1/presence`'s body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// Whether the view's terminal has focus; `None`: unknown (no focus reporting, or attached).
    #[serde(default)]
    pub focused: Option<bool>,
    /// Milliseconds since the view last saw a key or mouse event.
    pub idle_ms: u64,
    /// The reporting view process (random, chosen at its start), so two views sharing a token
    /// are kept apart; `None` from older views.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
    /// It is the phone app, which is open on its screen (`focused`) or was just left.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub app: bool,
}

#[derive(Clone, Copy, Debug)]
struct View {
    /// When it last saw input; `None` when that was longer ago than [`IDLE_MAX`].
    last_input: Option<Instant>,
    focused: Option<bool>,
    /// The phone app: only assistants' alerts wait for it ([`Presence::looks`]).
    app: bool,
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
    /// By (token principal, view instance id; empty from older views).
    views: HashMap<(String, String), View>,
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

    /// Keep the report `r` of a view of token principal `principal`, received at `now`. Each view
    /// process (`r.view`) is kept on its own; views silent for `idle_after` plus
    /// [`STALE_AFTER`] are forgotten.
    pub fn report(&self, principal: &str, r: &Report, now: Instant, idle_after: Duration) {
        let idle = Duration::from_millis(r.idle_ms);
        let last_input = (idle <= IDLE_MAX).then(|| now.checked_sub(idle)).flatten();
        let instance: String = r
            .view
            .as_deref()
            .unwrap_or_default()
            .chars()
            .take(VIEW_ID_MAX)
            .collect();
        let key = (principal.to_owned(), instance);
        let mut inner = self.lock();
        let before = inner.views.get(&key).copied();
        let focus_lost = match (r.focused, before) {
            (Some(false), Some(b)) if b.focused == Some(false) => b.focus_lost.or(Some(now)),
            (Some(false), _) => Some(now),
            _ => None,
        };
        inner.views.insert(
            key,
            View {
                last_input,
                focused: r.focused,
                app: r.app,
                focus_lost,
                heard: now,
            },
        );
        inner
            .views
            .retain(|_, v| now.saturating_duration_since(v.heard) < idle_after + FORGET_SLACK);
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
    /// with input in the last day). The phone app is no view.
    pub fn activity_at(&self, now: Instant) -> Option<Instant> {
        let _ = now; // Stale views need no special case: their activity is never refreshed.
        self.last(|v| !v.app)
    }

    fn last(&self, which: impl Fn(&View) -> bool) -> Option<Instant> {
        let inner = self.lock();
        let views = inner.views.values().filter(|v| which(v));
        views.filter_map(View::activity_at).max()
    }

    /// Whether the owner seems to be looking: [`Presence::active`], or the phone app is open on its
    /// screen, or was less than `idle_after` ago.
    pub fn looks(&self, now: Instant, idle_after: Duration) -> bool {
        let lately = |at: Instant| now.saturating_duration_since(at) < idle_after;
        !idle_after.is_zero() && self.last(|_| true).is_some_and(lately)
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
            .any(|v| !v.app && v.last_input.is_some_and(|i| i > t))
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
            view: None,
            app: false,
        }
    }

    #[test]
    fn typing_keeps_active() {
        let p = Presence::default();
        let t0 = Instant::now();
        assert!(!p.active(t0, IDLE), "no reports: nobody is active");
        assert_eq!(p.activity_at(t0), None);
        p.report("laptop", &typed(0, Some(true)), t0, IDLE);
        assert!(p.active(t0, IDLE));
        assert!(p.active(t0 + secs(299), IDLE));
        assert!(!p.active(t0 + secs(300), IDLE));
        // Typing again keeps it going.
        p.report("laptop", &typed(0, Some(true)), t0 + secs(200), IDLE);
        assert!(p.active(t0 + secs(499), IDLE));
        assert!(!p.active(t0 + secs(500), IDLE));
    }

    #[test]
    fn leaving_focus_starts_cool_off() {
        let p = Presence::default();
        let t0 = Instant::now() + secs(3600);
        // Input a minute ago, then focus lost now.
        p.report("laptop", &typed(60_000, Some(false)), t0, IDLE);
        let input = t0 - secs(60);
        assert_eq!(p.activity_at(t0), Some(input));
        assert!(p.active(input + secs(299), IDLE));
        assert!(!p.active(input + secs(300), IDLE));
        // Input seen while unfocused (a scroll) is cut at when focus went.
        p.report("laptop", &typed(0, Some(false)), t0 + secs(30), IDLE);
        assert_eq!(p.activity_at(t0 + secs(30)), Some(t0));
        // Focus back and typing: active from the new input.
        p.report("laptop", &typed(0, Some(true)), t0 + secs(40), IDLE);
        assert_eq!(p.activity_at(t0 + secs(40)), Some(t0 + secs(40)));
    }

    #[test]
    fn a_stale_view_ages_out() {
        let p = Presence::default();
        let t0 = Instant::now();
        p.report("laptop", &typed(0, Some(true)), t0, IDLE);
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
        p.report("laptop", &typed(400_000, Some(true)), t0, IDLE);
        assert!(!p.active(t0, IDLE));
        p.report("desktop", &typed(1_000, None), t0, IDLE);
        assert!(p.active(t0, IDLE));
        assert_eq!(p.activity_at(t0), Some(t0 - secs(1)));
        // Focus unknown counts as focused.
        assert!(p.active(t0 + secs(298), IDLE));
    }

    #[test]
    fn zero_idle_after_is_never_active() {
        let p = Presence::default();
        let t0 = Instant::now();
        p.report("laptop", &typed(0, Some(true)), t0, IDLE);
        assert!(!p.active(t0, Duration::ZERO));
        // A huge idle time is just "idle".
        p.report("laptop", &typed(u64::MAX, Some(true)), t0, IDLE);
        assert!(!p.active(t0, IDLE));
        assert_eq!(p.activity_at(t0), None);
    }

    #[test]
    fn input_after_tracks_latest() {
        let p = Presence::default();
        let t0 = Instant::now() + secs(3600);
        assert!(!p.input_after(t0 - secs(10)));
        p.report("laptop", &typed(5_000, Some(true)), t0, IDLE);
        assert!(p.input_after(t0 - secs(10)));
        assert!(!p.input_after(t0 - secs(5)));
        p.report("desktop", &typed(0, None), t0 + secs(1), IDLE);
        assert!(p.input_after(t0));
    }

    #[test]
    fn flipped_says_when_the_answer_changes() {
        let p = Presence::default();
        let t0 = Instant::now();
        assert_eq!(p.flipped(t0, IDLE), (false, false));
        p.report("laptop", &typed(0, None), t0, IDLE);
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
        let r: Report =
            serde_json::from_str(r#"{"focused": null, "idle_ms": 0, "view": "ab12"}"#).unwrap();
        assert_eq!(r.view.as_deref(), Some("ab12"));
    }

    /// The phone app counts as a look, but is no view: what sessions alert themselves doesn't wait for it.
    #[test]
    fn the_phone_app_is_looked_at_but_is_no_view() {
        let p = Presence::default();
        let t0 = Instant::now();
        let app = |open| Report {
            app: true,
            ..from("app-1", 0, Some(open))
        };
        assert!(!p.looks(t0, IDLE));
        p.report("phone", &app(true), t0, IDLE);
        assert!(p.looks(t0 + secs(299), IDLE));
        assert!(!p.looks(t0 + secs(300), IDLE), "it stopped saying so");
        assert!(!p.looks(t0, Duration::ZERO));
        assert!(!p.active(t0, IDLE));
        assert!(!p.input_after(t0 - secs(10)));
        assert_eq!(p.activity_at(t0), None);
        // Left: the time runs from then.
        p.report("phone", &app(false), t0 + secs(60), IDLE);
        assert!(p.looks(t0 + secs(359), IDLE));
        assert!(!p.looks(t0 + secs(360), IDLE));
        // A view is looked at as well.
        p.report("laptop", &typed(0, None), t0 + secs(400), IDLE);
        assert!(p.looks(t0 + secs(400), IDLE) && p.active(t0 + secs(400), IDLE));
        // As it is sent, and by one that doesn't know of it.
        let sent = r#"{"focused": true, "idle_ms": 0, "view": "app-1", "app": true}"#;
        assert_eq!(serde_json::from_str::<Report>(sent).unwrap(), app(true));
        assert!(!serde_json::to_string(&typed(0, None))
            .unwrap()
            .contains("app"));
    }

    fn from(view: &str, ago_ms: u64, focused: Option<bool>) -> Report {
        Report {
            view: Some(view.into()),
            ..typed(ago_ms, focused)
        }
    }

    #[test]
    fn two_views_of_one_token_are_kept_apart() {
        let p = Presence::default();
        let t0 = Instant::now() + secs(3600);
        // Typing at one view while another of the same token sits unfocused.
        p.report("owner", &from("aa11", 0, Some(true)), t0, IDLE);
        p.report("owner", &from("bb22", 600_000, Some(false)), t0, IDLE);
        assert!(
            p.active(t0, IDLE),
            "the unfocused view does not hide the typing one"
        );
        assert_eq!(p.activity_at(t0), Some(t0));
        // An older view (no id) is a view of its own too.
        p.report("owner", &typed(0, None), t0 + secs(10), IDLE);
        assert_eq!(p.activity_at(t0 + secs(10)), Some(t0 + secs(10)));
        assert_eq!(p.lock().views.len(), 3);
    }

    #[test]
    fn silent_views_are_forgotten() {
        let p = Presence::default();
        let t0 = Instant::now();
        p.report("owner", &from("aa11", 0, Some(true)), t0, IDLE);
        // A view restarted (a new id) long after: the old one is gone.
        let later = t0 + IDLE + STALE_AFTER;
        p.report("owner", &from("cc33", 0, Some(true)), later, IDLE);
        let views = &p.lock().views;
        assert_eq!(views.len(), 1);
        assert!(views.contains_key(&("owner".into(), "cc33".into())));
    }

    #[test]
    fn a_long_view_id_is_cut() {
        let p = Presence::default();
        let t0 = Instant::now();
        let long = "a".repeat(500);
        p.report("owner", &from(&long, 0, None), t0, IDLE);
        let views = &p.lock().views;
        assert!(views.keys().all(|(_, id)| id.len() == VIEW_ID_MAX));
    }
}
