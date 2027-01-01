//! Reordering sends one change per session, once the keys stop.
//!
//! Each Shift+↑/↓ moves the row on screen at once (the app shows the change until the fleet
//! reports it), but the fleet is only told after [`QUIET`] without another move: then each
//! session whose place really changed gets one request, the latest value, at most one in flight
//! per session. A dozen quick moves cost a request or two instead of a burst that a rate-limiting
//! proxy in front of the server refuses.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::fleet::proto::FleetSession;

/// How long after the last move the changes are sent.
pub const QUIET: Duration = Duration::from_millis(400);

/// A change to send now.
#[derive(Clone, Debug, PartialEq)]
pub enum Send {
    /// Set the session's `stateOrder` stamp.
    Order(FleetSession, u64),
    /// Move a pinned session to this place among the pins.
    Pin(FleetSession, u32),
}

impl Send {
    pub fn session_id(&self) -> &str {
        match self {
            Send::Order(s, _) | Send::Pin(s, _) => &s.info.session_id,
        }
    }
}

/// A session's wanted stamp.
struct Order {
    session: FleetSession,
    /// What the fleet has (or will have, once the request in flight lands).
    base: Option<u64>,
    want: u64,
    in_flight: bool,
}

/// A pin move. Pin moves shift their neighbours, so unlike stamps their order matters: they are
/// sent one at a time, in the order made, and only a run of moves of one session is merged.
struct PinMove {
    session: FleetSession,
    /// Its place before this run of moves.
    base: Option<u32>,
    to: u32,
}

#[derive(Default)]
pub struct Coalescer {
    orders: HashMap<String, Order>,
    pins: Vec<PinMove>,
    pin_in_flight: bool,
    last_move: Option<Instant>,
}

impl Coalescer {
    /// New stamps for these sessions (each as listed before the move).
    pub fn reorder(&mut self, changes: Vec<(FleetSession, u64)>, now: Instant) {
        self.last_move = Some(now);
        for (s, want) in changes {
            let id = s.info.session_id.clone();
            let o = self.orders.entry(id).or_insert_with(|| Order {
                base: s.info.order,
                session: s.clone(),
                want,
                in_flight: false,
            });
            o.want = want;
            o.session = s;
        }
    }

    /// Move the pinned session `s` (as listed before the move) to place `to`.
    pub fn move_pin(&mut self, s: FleetSession, to: u32, now: Instant) {
        self.last_move = Some(now);
        match self.pins.last_mut() {
            Some(last) if last.session.info.session_id == s.info.session_id => {
                last.to = to;
                if last.base == Some(to) {
                    self.pins.pop();
                }
            }
            _ => self.pins.push(PinMove {
                base: s.info.pin_order,
                session: s,
                to,
            }),
        }
    }

    /// The changes to send at `now`: none until [`QUIET`] has passed since the last move.
    pub fn due(&mut self, now: Instant) -> Vec<Send> {
        if self
            .last_move
            .is_some_and(|at| now.duration_since(at) < QUIET)
        {
            return Vec::new();
        }
        self.take_all()
    }

    /// No change waits to be sent.
    pub fn is_idle(&self) -> bool {
        self.pins.is_empty() && self.orders.values().all(|o| o.base == Some(o.want))
    }

    /// Every change not sent yet, now (the view is closing).
    pub fn flush(&mut self) -> Vec<Send> {
        // At the end there is no answer to wait for: a newer stamp goes after the one on its way, and
        // pin moves, else sent one at a time, go together.
        for o in self.orders.values_mut() {
            o.in_flight &= o.base == Some(o.want);
        }
        let mut out = self.take_all();
        out.extend(
            std::mem::take(&mut self.pins)
                .into_iter()
                .map(|p| Send::Pin(p.session, p.to)),
        );
        out
    }

    fn take_all(&mut self) -> Vec<Send> {
        let mut out = Vec::new();
        // Moved and moved back: nothing to say.
        self.orders
            .retain(|_, o| o.in_flight || o.base != Some(o.want));
        for o in self.orders.values_mut().filter(|o| !o.in_flight) {
            o.in_flight = true;
            o.base = Some(o.want);
            out.push(Send::Order(o.session.clone(), o.want));
        }
        out.sort_by(|a, b| a.session_id().cmp(b.session_id()));
        if !self.pin_in_flight && !self.pins.is_empty() {
            let p = self.pins.remove(0);
            self.pin_in_flight = true;
            out.push(Send::Pin(p.session, p.to));
        }
        out
    }

    /// The fleet answered the stamp sent for `session_id`. A newer stamp wanted meanwhile goes
    /// on the next [`Self::due`]; a refused one is dropped (the list shows the fleet's again).
    pub fn order_done(&mut self, session_id: &str, ok: bool) {
        if let Some(o) = self.orders.get_mut(session_id) {
            o.in_flight = false;
            if !ok || o.base == Some(o.want) {
                self.orders.remove(session_id);
            }
        }
    }

    /// The fleet answered a pin move. A refused one drops the moves queued after it (they
    /// assumed it); returns the sessions those were for, to show as the fleet has them again.
    pub fn pin_done(&mut self, ok: bool) -> Vec<String> {
        self.pin_in_flight = false;
        if ok {
            return Vec::new();
        }
        std::mem::take(&mut self.pins)
            .into_iter()
            .map(|p| p.session.info.session_id)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::{SessionInfo, SessionState, Snapshot};
    use crate::fleet::view::app::{Action, App};
    use crate::fleet::view::model::RowId;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn sess(id: &str, order: u64) -> FleetSession {
        FleetSession {
            machine: "a".into(),
            info: SessionInfo {
                session_id: id.into(),
                job_id: format!("job-{id}"),
                name: id.into(),
                state: SessionState::Working,
                order: Some(order),
                ..Default::default()
            },
            offline_since: None,
            placement: None,
        }
    }

    /// Five working sessions listed 1..=5 (highest stamp first).
    fn app() -> App {
        let mut a = App::new(Some("a".into()));
        a.set_snapshot(Snapshot {
            machines: vec![],
            sessions: (1..=5).map(|i| sess(&i.to_string(), 100 - i)).collect(),
            ..Default::default()
        });
        a
    }

    fn shift(a: &mut App, c: &mut Coalescer, down: bool, now: Instant) {
        let code = if down { KeyCode::Down } else { KeyCode::Up };
        match a.handle_key(KeyEvent::new(code, KeyModifiers::SHIFT), now) {
            Action::Reorder(v) => c.reorder(v, now),
            Action::MovePin(s, to) => c.move_pin(s, to, now),
            // At the end of its group: nothing moves.
            Action::None => {}
            other => panic!("{other:?}"),
        }
    }

    fn orders(sends: &[Send]) -> Vec<(&str, u64)> {
        sends
            .iter()
            .map(|s| match s {
                Send::Order(s, v) => (s.info.session_id.as_str(), *v),
                Send::Pin(..) => panic!("{s:?}"),
            })
            .collect()
    }

    #[test]
    fn quick_moves_send_one_change_per_moved_session_after_the_quiet() {
        let (mut a, mut c, t0) = (app(), Coalescer::default(), Instant::now());
        a.select(&RowId::session("1"));
        let ms = |n| t0 + Duration::from_millis(n);
        // Down to the bottom and back up one, ten keys 50 ms apart (the last ones at the end
        // of the list move nothing).
        for i in 0..9 {
            shift(&mut a, &mut c, true, ms(i * 50));
            assert!(c.due(ms(i * 50)).is_empty(), "nothing during the moves");
        }
        shift(&mut a, &mut c, false, ms(450));
        // Shown at once.
        assert_eq!(a.session_ids(), ["2", "3", "4", "1", "5"]);
        assert!(c.due(ms(450) + QUIET - Duration::from_millis(1)).is_empty());
        let sent = c.due(ms(450) + QUIET);
        // Session 1 sits where 4 was and 2..4 moved up one each; 5 never moved.
        assert_eq!(orders(&sent), [("1", 96), ("2", 99), ("3", 98), ("4", 97)]);
        assert!(c.due(ms(2000)).is_empty(), "each once");
    }

    #[test]
    fn a_move_and_back_sends_nothing() {
        let (mut a, mut c, t0) = (app(), Coalescer::default(), Instant::now());
        a.select(&RowId::session("2"));
        shift(&mut a, &mut c, true, t0);
        shift(&mut a, &mut c, false, t0);
        assert_eq!(a.session_ids(), ["1", "2", "3", "4", "5"]);
        assert!(c.due(t0 + QUIET).is_empty());
        assert!(c.flush().is_empty());
    }

    #[test]
    fn a_newer_stamp_waits_for_the_one_in_flight_then_goes() {
        let (mut c, t0) = (Coalescer::default(), Instant::now());
        c.reorder(vec![(sess("1", 10), 20)], t0);
        assert_eq!(orders(&c.due(t0 + QUIET)), [("1", 20)]);
        // Moved again while that is in flight: nothing more until it is answered.
        let t1 = t0 + Duration::from_secs(1);
        c.reorder(vec![(sess("1", 20), 30)], t1);
        assert!(c.due(t1 + QUIET).is_empty());
        c.order_done("1", true);
        assert_eq!(orders(&c.due(t1 + QUIET)), [("1", 30)]);
        c.order_done("1", true);
        assert!(c.due(t1 + QUIET).is_empty());
        // Moved away and back to what is in flight: nothing more.
        c.reorder(vec![(sess("1", 30), 40)], t1);
        let _ = c.due(t1 + QUIET);
        c.reorder(vec![(sess("1", 40), 50)], t1);
        c.reorder(vec![(sess("1", 50), 40)], t1);
        c.order_done("1", true);
        assert!(c.due(t1 + QUIET).is_empty());
        // A refused stamp is dropped, not sent again.
        c.reorder(vec![(sess("1", 40), 60)], t1);
        let _ = c.due(t1 + QUIET);
        c.order_done("1", false);
        assert!(c.due(t1 + QUIET).is_empty());
    }

    #[test]
    fn pin_moves_of_one_session_merge_and_go_one_at_a_time_in_order() {
        let pinned = |id: &str, at: u32| {
            let mut s = sess(id, 0);
            s.info.pinned = true;
            s.info.pin_order = Some(at);
            s
        };
        let (mut c, t0) = (Coalescer::default(), Instant::now());
        let pins = |sends: Vec<Send>| -> Vec<(String, u32)> {
            sends
                .into_iter()
                .map(|s| match s {
                    Send::Pin(s, to) => (s.info.session_id, to),
                    Send::Order(..) => panic!("{s:?}"),
                })
                .collect()
        };
        let one = |id: &str, to| vec![(id.to_owned(), to)];
        // A down three places, then B up one.
        c.move_pin(pinned("A", 0), 1, t0);
        c.move_pin(pinned("A", 1), 2, t0);
        c.move_pin(pinned("A", 2), 3, t0);
        c.move_pin(pinned("B", 1), 0, t0);
        assert_eq!(pins(c.due(t0 + QUIET)), one("A", 3));
        assert!(c.due(t0 + QUIET).is_empty(), "one at a time");
        assert!(c.pin_done(true).is_empty());
        assert_eq!(pins(c.due(t0 + QUIET)), one("B", 0));
        // Down and back up: nothing.
        c.pin_done(true);
        c.move_pin(pinned("C", 0), 1, t0);
        c.move_pin(pinned("C", 1), 0, t0);
        assert!(c.due(t0 + QUIET).is_empty());
        // A refused move drops the ones queued after it.
        c.move_pin(pinned("A", 0), 1, t0);
        c.move_pin(pinned("B", 1), 2, t0);
        assert_eq!(c.due(t0 + QUIET).len(), 1);
        assert_eq!(c.pin_done(false), ["B"]);
        assert!(c.due(t0 + QUIET).is_empty());
    }

    #[test]
    fn closing_sends_what_is_waiting_at_once() {
        let (mut c, t0) = (Coalescer::default(), Instant::now());
        c.reorder(vec![(sess("1", 10), 20)], t0);
        c.move_pin(sess("2", 0), 1, t0);
        c.move_pin(sess("3", 0), 1, t0);
        assert_eq!(c.flush().len(), 3);
        assert!(c.flush().is_empty());
    }

    #[test]
    fn a_move_made_while_another_is_on_its_way_goes_out_at_the_end() {
        let (mut c, now) = (Coalescer::default(), Instant::now());
        let a = sess("a", 1);
        c.reorder(vec![(a.clone(), 5)], now);
        assert_eq!(c.due(now + QUIET), [Send::Order(a.clone(), 5)]);
        // Nothing new: what is on its way is not sent twice.
        assert_eq!(c.flush(), []);
        c.reorder(vec![(a.clone(), 9)], now + QUIET);
        assert_eq!(c.flush(), [Send::Order(a, 9)]);
    }
}
