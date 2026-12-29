//! What the view tells the fleet server about the owner being here: when it last saw a key or
//! mouse event (in its own UI or typed into an attached session) and whether its terminal has
//! focus. The server holds phone pushes while the owner is active (`POST /fleet/v1/presence`).
//!
//! Only a timestamp, a focus flag and a random id of this view process (so the server tells two
//! views on one token apart) leave this module: never what was typed.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::client::Client;

/// A heartbeat goes at least this often.
pub const HEARTBEAT: Duration = Duration::from_secs(30);
/// Input after this long without any is sent at once (the owner is back).
pub const QUIET: Duration = Duration::from_secs(20);
/// How often the heartbeat task checks whether a report is due.
const TICK: Duration = Duration::from_secs(1);

/// The body of `POST /fleet/v1/presence`: exactly these three fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Report {
    /// Whether the terminal has focus; `None` when unknown (no focus reports, or attached).
    pub focused: Option<bool>,
    /// Milliseconds since the last input.
    pub idle_ms: u64,
    /// This view process: random hex chosen at its start, identifying nothing else.
    pub view: String,
}

/// See [`before`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Before {
    view: String,
    idle_ms: u64,
    focused: Option<bool>,
}

const FOCUS_UNKNOWN: u8 = 0;
const FOCUS_IN: u8 = 1;
const FOCUS_OUT: u8 = 2;

fn focus_code(f: Option<bool>) -> u8 {
    match f {
        None => FOCUS_UNKNOWN,
        Some(true) => FOCUS_IN,
        Some(false) => FOCUS_OUT,
    }
}

/// The view's presence: shared by its UI loop, the relay and the heartbeat task.
pub struct State {
    start: Instant,
    /// This process's random instance id ([`Report::view`]).
    id: String,
    /// The last input, in ms since `start` (starting the view counts as input).
    last_input: AtomicU64,
    focus: AtomicU8,
    /// Something happened that should be sent before the next heartbeat.
    urgent: AtomicBool,
}

impl State {
    pub fn new(start: Instant) -> State {
        State {
            start,
            id: crate::util::random_hex(8),
            last_input: AtomicU64::new(0),
            focus: AtomicU8::new(FOCUS_UNKNOWN),
            urgent: AtomicBool::new(false),
        }
    }

    /// The view `b` was, at `now`.
    fn after(b: &Before, now: Instant) -> State {
        let idle = Duration::from_millis(b.idle_ms);
        State {
            id: b.view.clone(),
            focus: AtomicU8::new(focus_code(b.focused)),
            ..State::new(now.checked_sub(idle).unwrap_or(now))
        }
    }

    fn ms(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.start).as_millis() as u64
    }

    /// A key or mouse event at `now`.
    pub fn touch(&self, now: Instant) {
        let at = self.ms(now);
        let before = self.last_input.fetch_max(at, Ordering::Relaxed);
        if at.saturating_sub(before) >= QUIET.as_millis() as u64 {
            self.urgent.store(true, Ordering::Relaxed);
        }
    }

    /// The terminal's focus changed (`None`: unknown, as while attached).
    pub fn set_focus(&self, f: Option<bool>) {
        let code = focus_code(f);
        if self.focus.swap(code, Ordering::Relaxed) != code {
            self.urgent.store(true, Ordering::Relaxed);
        }
    }

    /// What to send as of `now`; taking it clears what made a report urgent.
    pub fn report(&self, now: Instant) -> Report {
        self.urgent.store(false, Ordering::Relaxed);
        let focused = match self.focus.load(Ordering::Relaxed) {
            FOCUS_IN => Some(true),
            FOCUS_OUT => Some(false),
            _ => None,
        };
        let idle_ms = self
            .ms(now)
            .saturating_sub(self.last_input.load(Ordering::Relaxed));
        Report {
            focused,
            idle_ms,
            view: self.id.clone(),
        }
    }

    /// Whether a report is due, the last having gone at `last_sent`: every [`HEARTBEAT`], and
    /// at once on a focus change or input after [`QUIET`] without any.
    pub fn due(&self, last_sent: Instant, now: Instant) -> bool {
        self.urgent.load(Ordering::Relaxed) || now.saturating_duration_since(last_sent) >= HEARTBEAT
    }
}

static STATE: LazyLock<State> = LazyLock::new(|| match BEFORE.get() {
    Some(b) => State::after(b, Instant::now()),
    None => State::new(Instant::now()),
});

/// The presence of the view this one took the place of.
static BEFORE: OnceLock<Before> = OnceLock::new();

/// Go on as `b`: a view that starts itself again is no sign of the owner. Before anything else here.
pub(super) fn go_on(b: Before) {
    let _ = BEFORE.set(b);
}

/// What the view that takes this one's place goes on from.
pub(super) fn before() -> Before {
    let urgent = STATE.urgent.load(Ordering::Relaxed);
    let r = STATE.report(Instant::now());
    STATE.urgent.store(urgent, Ordering::Relaxed);
    Before {
        view: r.view,
        idle_ms: r.idle_ms,
        focused: r.focused,
    }
}

/// A key or mouse event now.
pub fn touch() {
    STATE.touch(Instant::now());
}

/// The terminal's focus changed (`None`: unknown).
pub fn set_focus(f: Option<bool>) {
    STATE.set_focus(f);
}

/// The focus flag and milliseconds since the last input, as of now.
pub fn report() -> (Option<bool>, u64) {
    let r = STATE.report(Instant::now());
    (r.focused, r.idle_ms)
}

/// See [`State::due`].
pub fn due(last_sent: Instant, now: Instant) -> bool {
    STATE.due(last_sent, now)
}

/// Report presence to the fleet server for as long as the view runs (abort the handle to stop).
/// A server without the route (404) is not asked again.
pub fn spawn_heartbeat(client: Client) -> tokio::task::JoinHandle<()> {
    LazyLock::force(&STATE);
    tokio::spawn(async move { beat(&client, &STATE, TICK).await })
}

/// The heartbeat loop: returns only when the server has no presence route.
async fn beat(client: &Client, state: &State, tick: Duration) {
    let mut last_sent: Option<Instant> = None;
    loop {
        let now = Instant::now();
        if last_sent.is_none_or(|t| state.due(t, now)) {
            let r = state.report(now);
            last_sent = Some(now);
            // An error (server unreachable) is tried again at the next heartbeat.
            if let Ok(false) = client.presence(&r).await {
                return;
            }
        }
        tokio::time::sleep(tick).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    #[test]
    fn idle_ms_counts_from_last_touch() {
        let t0 = Instant::now();
        let s = State::new(t0);
        // Starting the view counts as input.
        assert_eq!(s.report(t0 + secs(3)).idle_ms, 3000);
        s.touch(t0 + secs(5));
        assert_eq!(s.report(t0 + secs(7)).idle_ms, 2000);
        // A touch stamped earlier than the latest one does not move it back.
        s.touch(t0 + secs(4));
        assert_eq!(s.report(t0 + secs(7)).idle_ms, 2000);
        assert_eq!(s.report(t0 + secs(7)).focused, None);
    }

    #[test]
    fn a_view_that_started_itself_again_is_no_input() {
        let b = Before {
            view: "v".into(),
            idle_ms: 5000,
            focused: Some(false),
        };
        let now = Instant::now();
        let r = State::after(&b, now).report(now + secs(1));
        assert_eq!(
            (r.idle_ms, r.focused, r.view),
            (6000, Some(false), "v".into())
        );
    }

    #[test]
    fn focus_change_is_due_at_once() {
        let t0 = Instant::now();
        let s = State::new(t0);
        let sent = t0 + secs(1);
        let _ = s.report(sent);
        assert!(!s.due(sent, sent + secs(1)));
        s.set_focus(Some(false));
        assert!(s.due(sent, sent + secs(1)));
        assert_eq!(s.report(sent + secs(1)).focused, Some(false));
        let sent = sent + secs(1);
        assert!(!s.due(sent, sent));
        // The same focus again is no change.
        s.set_focus(Some(false));
        assert!(!s.due(sent, sent));
        s.set_focus(None);
        assert!(s.due(sent, sent));
        assert_eq!(s.report(sent).focused, None);
    }

    #[test]
    fn input_after_quiet_is_due_at_once() {
        let t0 = Instant::now();
        let s = State::new(t0);
        let _ = s.report(t0);
        // Typing along is not urgent.
        s.touch(t0 + secs(5));
        s.touch(t0 + secs(10));
        assert!(!s.due(t0, t0 + secs(10)));
        // The first input after 20 s without any is.
        let back = t0 + secs(30) + Duration::from_millis(1);
        s.touch(back);
        let sent = t0 + secs(25);
        assert!(s.due(sent, back));
        assert_eq!(s.report(back).idle_ms, 0);
        assert!(!s.due(back, back + secs(1)));
    }

    #[test]
    fn heartbeat_every_30s() {
        let t0 = Instant::now();
        let s = State::new(t0);
        let _ = s.report(t0);
        assert!(!s.due(t0, t0 + secs(29)));
        assert!(s.due(t0, t0 + secs(30)));
    }

    #[test]
    fn the_report_is_three_fields() {
        let r = Report {
            focused: None,
            idle_ms: 7,
            view: "ab12".into(),
        };
        assert_eq!(
            serde_json::to_value(r).unwrap(),
            json!({"focused": null, "idle_ms": 7, "view": "ab12"})
        );
        let r = Report {
            focused: Some(true),
            idle_ms: 0,
            view: "ab12".into(),
        };
        assert_eq!(
            serde_json::to_value(r).unwrap(),
            json!({"focused": true, "idle_ms": 0, "view": "ab12"})
        );
    }

    #[test]
    fn each_view_process_has_its_own_random_id() {
        let t0 = Instant::now();
        let (a, b) = (State::new(t0), State::new(t0));
        let id = a.report(t0).view;
        assert_eq!(id.len(), 16);
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(a.report(t0).view, id, "the same for the life of the view");
        assert_ne!(b.report(t0).view, id);
    }

    #[tokio::test]
    async fn presence_404_stops_sending() {
        let (c, seen) = super::super::client::tests::echo(404, json!({"error": "no"})).await;
        let s = State::new(Instant::now());
        s.set_focus(Some(true));
        tokio::time::timeout(secs(5), beat(&c, &s, Duration::from_millis(5)))
            .await
            .expect("a 404 ends the heartbeat");
        let got = seen.lock().unwrap().clone();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, "POST");
        assert_eq!(got[0].1, "/fleet/v1/presence");
        let body: serde_json::Value = serde_json::from_str(&got[0].2).unwrap();
        assert_eq!(body["focused"], json!(true));
        assert!(body["idle_ms"].is_u64());
        assert!(body["view"].is_string());
        assert_eq!(body.as_object().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn a_server_with_the_route_keeps_hearing() {
        let (c, seen) = super::super::client::tests::echo(200, json!({"ok": true})).await;
        let s = State::new(Instant::now());
        let beating = beat(&c, &s, Duration::from_millis(5));
        let ended = tokio::time::timeout(secs(5), async {
            tokio::pin!(beating);
            // A focus change goes at once, not at the next 30 s heartbeat.
            loop {
                tokio::select! {
                    () = &mut beating => return true,
                    () = tokio::time::sleep(Duration::from_millis(50)) => {
                        if seen.lock().unwrap().len() == 1 {
                            s.set_focus(Some(false));
                        }
                        if seen.lock().unwrap().len() >= 2 {
                            return false;
                        }
                    }
                }
            }
        })
        .await;
        assert_eq!(ended, Ok(false));
        let got = seen.lock().unwrap().clone();
        let body: serde_json::Value = serde_json::from_str(&got[1].2).unwrap();
        assert_eq!(body["focused"], json!(false));
    }
}
