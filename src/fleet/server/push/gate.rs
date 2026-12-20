//! Pushes held while the owner is at a pooltime view ([`super::presence`]), and what of them is
//! still worth sending once they have been away for `idle_after`: each session that still needs
//! input (never dropped, only delayed), and each finish or move nobody saw at a view since.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use super::watch::Transition;
use super::Notice;
use crate::config::PushEvent;

/// At most this many sessions' pushes are held; one that does not fit is sent at once instead.
pub const HELD_MAX: usize = 256;

/// One held push of a session.
#[derive(Clone, Debug)]
struct Item {
    transition: Transition,
    /// When it happened: a view's input after this means the owner saw it.
    at: Instant,
    /// The devices it has reached in a catch-up that the cap cut short.
    reached: HashSet<String>,
}

/// A held move push ("Moved to", "Move stuck", "Move failed").
#[derive(Clone, Debug)]
struct Move {
    notice: Notice,
    at: Instant,
}

/// The pushes held back while the owner is active, at most one per session (a newer one
/// replaces it, as it would replace it on the phone).
#[derive(Default)]
pub struct Held {
    items: HashMap<String, Item>,
    moves: HashMap<String, Move>,
}

/// Whether a push of `event` tells of a wait (kept until the session stops waiting), rather than
/// of something that happened (dropped once the owner saw it).
fn waits(event: PushEvent) -> bool {
    matches!(
        event,
        PushEvent::NeedsInput | PushEvent::Held | PushEvent::Reminder
    )
}

impl Held {
    /// Hold `t`, or give it back when the store is full (it is then sent at once).
    pub fn hold(&mut self, t: Transition, now: Instant) -> Option<Transition> {
        if self.len() >= HELD_MAX && !self.items.contains_key(&t.session_id) {
            return Some(t);
        }
        self.moves.remove(&t.session_id);
        self.items.insert(
            t.session_id.clone(),
            Item {
                transition: t,
                at: now,
                reached: HashSet::new(),
            },
        );
        None
    }

    /// Hold the move push `n` (it has a session), or give it back when the store is full.
    pub fn hold_move(&mut self, n: Notice, now: Instant) -> Option<Notice> {
        let Some(id) = n.session.clone() else {
            return Some(n);
        };
        if self.len() >= HELD_MAX && !self.moves.contains_key(&id) {
            return Some(n);
        }
        self.items.remove(&id);
        self.moves.insert(id, Move { notice: n, at: now });
        None
    }

    pub fn len(&self) -> usize {
        self.items.len() + self.moves.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The held pushes still worth sending now that the owner is away, in the order they
    /// happened; what is no longer is forgotten. A wait (needs input, held item) goes while its
    /// session `still_waiting`; a finish while its session `still_finished` (it did not start a
    /// new turn) and no view saw input after it (`seen_after`). What it returns stays held until
    /// [`Held::sent`] (a catch-up the cap cut short is retried).
    pub fn release(
        &mut self,
        still_waiting: impl Fn(&str) -> bool,
        still_finished: impl Fn(&str) -> bool,
        seen_after: impl Fn(Instant) -> bool,
    ) -> Vec<Transition> {
        self.items.retain(|id, item| {
            if waits(item.transition.event) {
                still_waiting(id)
            } else {
                still_finished(id) && !seen_after(item.at)
            }
        });
        let mut due: Vec<&Item> = self.items.values().collect();
        due.sort_by_key(|i| i.at);
        due.into_iter().map(|i| i.transition.clone()).collect()
    }

    /// The held move pushes to send now (and forgotten here): "Moved to" only when no view saw
    /// input after it; a stuck or failed move always.
    pub fn release_moves(&mut self, seen_after: impl Fn(Instant) -> bool) -> Vec<Notice> {
        let mut out: Vec<Move> = self
            .moves
            .drain()
            .map(|(_, m)| m)
            .filter(|m| m.notice.event != "moved" || !seen_after(m.at))
            .collect();
        out.sort_by_key(|m| m.at);
        out.into_iter().map(|m| m.notice).collect()
    }

    /// Whether session `session`'s held push already reached device `token`.
    pub fn reached(&self, session: &str, token: &str) -> bool {
        self.items
            .get(session)
            .is_some_and(|i| i.reached.contains(token))
    }

    /// Session `session`'s held push reached device `token`.
    pub fn mark_reached(&mut self, session: &str, token: &str) {
        if let Some(i) = self.items.get_mut(session) {
            i.reached.insert(token.to_owned());
        }
    }

    /// Session `session`'s held push of `event` went to every device: no longer held.
    pub fn sent(&mut self, session: &str, event: PushEvent) {
        if self
            .items
            .get(session)
            .is_some_and(|i| i.transition.event == event)
        {
            self.items.remove(session);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn t(id: &str, event: PushEvent) -> Transition {
        Transition {
            session_id: id.into(),
            name: "fix-login".into(),
            event,
            profile_label: None,
        }
    }

    fn ids(v: &[Transition]) -> Vec<(&str, PushEvent)> {
        v.iter().map(|t| (t.session_id.as_str(), t.event)).collect()
    }

    #[test]
    fn active_holds_needs_input() {
        let mut h = Held::default();
        let t0 = Instant::now();
        assert!(h.hold(t("s1", PushEvent::NeedsInput), t0).is_none());
        assert_eq!(h.len(), 1);
        // Released while it still waits, and kept until sent (a catch-up may be cut short).
        let due = h.release(|_| true, |_| false, |_| false);
        assert_eq!(ids(&due), [("s1", PushEvent::NeedsInput)]);
        assert_eq!(h.len(), 1);
        h.sent("s1", PushEvent::NeedsInput);
        assert!(h.is_empty());
    }

    #[test]
    fn answered_while_active_sends_nothing() {
        let mut h = Held::default();
        let t0 = Instant::now();
        h.hold(t("s1", PushEvent::NeedsInput), t0);
        h.hold(t("s2", PushEvent::Held), t0);
        assert!(h.release(|_| false, |_| true, |_| false).is_empty());
        assert!(h.is_empty(), "forgotten once the session stops waiting");
    }

    #[test]
    fn idle_sends_what_still_waits() {
        let mut h = Held::default();
        let t0 = Instant::now();
        h.hold(t("answered", PushEvent::NeedsInput), t0);
        h.hold(
            t("waits", PushEvent::NeedsInput),
            t0 + Duration::from_secs(1),
        );
        h.hold(t("item", PushEvent::Held), t0 + Duration::from_secs(2));
        // Input after them does not matter: a wait is sent while it waits.
        let due = h.release(|id| id != "answered", |_| false, |_| true);
        assert_eq!(
            ids(&due),
            [("waits", PushEvent::NeedsInput), ("item", PushEvent::Held)]
        );
    }

    #[test]
    fn finished_seen_is_dropped() {
        let mut h = Held::default();
        let t0 = Instant::now();
        h.hold(t("s1", PushEvent::Finished), t0);
        assert!(h
            .release(|_| false, |_| true, |at| at <= t0 + Duration::from_secs(1))
            .is_empty());
        assert!(h.is_empty());
        // A new turn before idle: dropped too.
        h.hold(t("s1", PushEvent::Finished), t0);
        assert!(h.release(|_| false, |_| false, |_| false).is_empty());
        assert!(h.is_empty());
    }

    #[test]
    fn finished_unseen_is_sent() {
        let mut h = Held::default();
        let t0 = Instant::now();
        h.hold(t("s1", PushEvent::Finished), t0);
        let due = h.release(|_| false, |id| id == "s1", |_| false);
        assert_eq!(ids(&due), [("s1", PushEvent::Finished)]);
    }

    #[test]
    fn one_per_session_the_newest() {
        let mut h = Held::default();
        let t0 = Instant::now();
        h.hold(t("s1", PushEvent::NeedsInput), t0);
        h.hold(t("s1", PushEvent::Finished), t0);
        assert_eq!(h.len(), 1);
        let due = h.release(|_| true, |_| true, |_| false);
        assert_eq!(ids(&due), [("s1", PushEvent::Finished)]);
        // `sent` for an older event leaves a newer one held.
        h.sent("s1", PushEvent::NeedsInput);
        assert_eq!(h.len(), 1);
    }

    #[test]
    fn a_full_store_sends_instead_of_dropping() {
        let mut h = Held::default();
        let t0 = Instant::now();
        for i in 0..HELD_MAX {
            assert!(h
                .hold(t(&format!("s{i}"), PushEvent::NeedsInput), t0)
                .is_none());
        }
        let back = h.hold(t("one-too-many", PushEvent::NeedsInput), t0);
        assert_eq!(back.map(|t| t.session_id), Some("one-too-many".into()));
        assert!(
            h.hold(t("s0", PushEvent::Finished), t0).is_none(),
            "replaced"
        );
        assert_eq!(h.len(), HELD_MAX);
    }

    #[test]
    fn reached_devices_are_remembered_until_sent() {
        let mut h = Held::default();
        h.hold(t("s1", PushEvent::NeedsInput), Instant::now());
        assert!(!h.reached("s1", "phone"));
        h.mark_reached("s1", "phone");
        assert!(h.reached("s1", "phone") && !h.reached("s1", "tablet"));
        h.sent("s1", PushEvent::NeedsInput);
        assert!(!h.reached("s1", "phone"));
    }

    #[test]
    fn moves_are_sent_unless_a_seen_success() {
        let n = |id: &str, event: &str| Notice {
            event: event.into(),
            session: Some(id.into()),
            ..Notice::test()
        };
        let mut h = Held::default();
        let t0 = Instant::now();
        assert!(h.hold_move(n("a", "moved"), t0).is_none());
        assert!(h.hold_move(n("b", "move_stuck"), t0).is_none());
        assert!(h.hold_move(n("c", "move_failed"), t0).is_none());
        assert!(
            h.hold_move(Notice::test(), t0).is_some(),
            "no session: not held"
        );
        let sent: Vec<String> = h
            .release_moves(|_| true)
            .into_iter()
            .map(|n| n.event)
            .collect();
        let mut sent = sent;
        sent.sort();
        assert_eq!(sent, ["move_failed", "move_stuck"]);
        assert!(h.is_empty());
        h.hold_move(n("a", "moved"), t0);
        assert_eq!(h.release_moves(|_| false).len(), 1, "unseen: sent");
    }
}
