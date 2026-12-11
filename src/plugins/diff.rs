//! Snapshots to events (D5): computed once by the host and fanned out to every subscription.

use std::collections::HashMap;

use pooltime_plugin::{events, Event, Machine, Previous, Session};

use super::source::Snap;

fn event(kind: &str, at: u64) -> Event {
    Event {
        kind: kind.into(),
        at,
        ..Event::default()
    }
}

fn previous(s: &Session) -> Previous {
    Previous {
        state: s.state.clone(),
        status: s.status.clone(),
        needs: s.needs.clone(),
    }
}

fn machine_event(kind: &str, m: &Machine, at: u64) -> Event {
    Event {
        machine: Some(m.clone()),
        ..event(kind, at)
    }
}

/// The events that turn `prev` into `next`, in this order: machines going offline or online,
/// sessions removed, sessions added (an added session already waiting is also `waiting`), then
/// per changed session `changed`, and `waiting` / `finished` when it entered those.
pub fn diff(prev: &Snap, next: &Snap, now_ms: u64) -> Vec<Event> {
    let mut out = Vec::new();

    let old_machines: HashMap<&str, &Machine> =
        prev.machines.iter().map(|m| (m.name.as_str(), m)).collect();
    let new_machines: HashMap<&str, &Machine> =
        next.machines.iter().map(|m| (m.name.as_str(), m)).collect();
    for m in &prev.machines {
        let gone_or_off = new_machines.get(m.name.as_str()).is_none_or(|n| !n.online);
        if m.online && gone_or_off {
            let shown = new_machines.get(m.name.as_str()).copied().unwrap_or(m);
            let mut shown = shown.clone();
            shown.online = false;
            out.push(machine_event(events::MACHINE_OFFLINE, &shown, now_ms));
        }
    }
    for m in &next.machines {
        let was_online = old_machines.get(m.name.as_str()).is_some_and(|o| o.online);
        if m.online && !was_online {
            out.push(machine_event(events::MACHINE_ONLINE, m, now_ms));
        }
    }

    let old: HashMap<&str, &Session> = prev
        .sessions
        .iter()
        .map(|s| (s.session_id.as_str(), s))
        .collect();
    let new: HashMap<&str, &Session> = next
        .sessions
        .iter()
        .map(|s| (s.session_id.as_str(), s))
        .collect();
    for s in &prev.sessions {
        if !new.contains_key(s.session_id.as_str()) {
            out.push(Event {
                session: Some(s.clone()),
                ..event(events::SESSION_REMOVED, now_ms)
            });
        }
    }
    for s in &next.sessions {
        match old.get(s.session_id.as_str()) {
            None => {
                out.push(Event {
                    session: Some(s.clone()),
                    ..event(events::SESSION_ADDED, now_ms)
                });
                if s.waiting() {
                    out.push(Event {
                        session: Some(s.clone()),
                        ..event(events::SESSION_WAITING, now_ms)
                    });
                }
            }
            Some(o) if *o != s => {
                let with_prev = |kind: &str| Event {
                    session: Some(s.clone()),
                    previous: Some(previous(o)),
                    ..event(kind, now_ms)
                };
                out.push(with_prev(events::SESSION_CHANGED));
                if s.waiting() && (!o.waiting() || o.needs != s.needs) {
                    out.push(with_prev(events::SESSION_WAITING));
                }
                if s.finished() && !o.finished() {
                    out.push(with_prev(events::SESSION_FINISHED));
                }
            }
            Some(_) => {}
        }
    }
    out
}

/// `source.status`: the source went down (`error`) or came back.
pub fn source_status(ok: bool, error: Option<String>, now_ms: u64) -> Event {
    Event {
        ok: Some(ok),
        error,
        ..event(events::SOURCE_STATUS, now_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(id: &str, state: &str) -> Session {
        Session {
            session_id: id.into(),
            machine: "mini-1".into(),
            state: state.into(),
            ..Session::default()
        }
    }

    fn m(name: &str, online: bool) -> Machine {
        Machine {
            name: name.into(),
            online,
            ..Machine::default()
        }
    }

    fn snap(sessions: Vec<Session>, machines: Vec<Machine>) -> Snap {
        Snap { sessions, machines }
    }

    fn kinds(e: &[Event]) -> Vec<&str> {
        e.iter().map(|e| e.kind.as_str()).collect()
    }

    #[test]
    fn nothing_changed_nothing_sent() {
        let a = snap(vec![s("a", "working")], vec![m("mini-1", true)]);
        assert!(diff(&a, &a.clone(), 1).is_empty());
    }

    #[test]
    fn added_and_removed() {
        let a = snap(vec![s("a", "working")], vec![]);
        let b = snap(vec![s("b", "working")], vec![]);
        let e = diff(&a, &b, 7);
        assert_eq!(kinds(&e), ["session.removed", "session.added"]);
        assert_eq!(e[0].session.as_ref().unwrap().session_id, "a");
        assert_eq!(e[1].session.as_ref().unwrap().session_id, "b");
        assert_eq!(e[1].at, 7);
        assert!(e[1].previous.is_none());
    }

    #[test]
    fn a_new_session_that_already_waits_is_also_waiting() {
        let e = diff(&Snap::default(), &snap(vec![s("a", "blocked")], vec![]), 1);
        assert_eq!(kinds(&e), ["session.added", "session.waiting"]);
    }

    #[test]
    fn entering_blocked_is_waiting_with_the_previous_state() {
        let mut b = s("a", "blocked");
        b.needs = Some("pick one".into());
        let e = diff(
            &snap(vec![s("a", "working")], vec![]),
            &snap(vec![b], vec![]),
            1,
        );
        assert_eq!(kinds(&e), ["session.changed", "session.waiting"]);
        assert_eq!(e[1].previous.as_ref().unwrap().state, "working");
        assert_eq!(
            e[1].session.as_ref().unwrap().needs.as_deref(),
            Some("pick one")
        );
    }

    #[test]
    fn new_needs_while_blocked_is_waiting_again_but_other_changes_are_not() {
        let mut a = s("a", "blocked");
        a.needs = Some("first".into());
        let mut b = a.clone();
        b.needs = Some("second".into());
        let e = diff(&snap(vec![a.clone()], vec![]), &snap(vec![b], vec![]), 1);
        assert_eq!(kinds(&e), ["session.changed", "session.waiting"]);
        assert_eq!(
            e[1].previous.as_ref().unwrap().needs.as_deref(),
            Some("first")
        );
        let mut c = a.clone();
        c.detail = Some("still waiting".into());
        let e = diff(&snap(vec![a], vec![]), &snap(vec![c], vec![]), 1);
        assert_eq!(kinds(&e), ["session.changed"]);
    }

    #[test]
    fn finishing_once() {
        for end in ["done", "failed", "stopped"] {
            let e = diff(
                &snap(vec![s("a", "working")], vec![]),
                &snap(vec![s("a", end)], vec![]),
                1,
            );
            assert_eq!(kinds(&e), ["session.changed", "session.finished"], "{end}");
        }
        let e = diff(
            &snap(vec![s("a", "stopped")], vec![]),
            &snap(vec![s("a", "done")], vec![]),
            1,
        );
        assert_eq!(kinds(&e), ["session.changed"]);
        // Resuming from blocked to working is only a change.
        let e = diff(
            &snap(vec![s("a", "blocked")], vec![]),
            &snap(vec![s("a", "working")], vec![]),
            1,
        );
        assert_eq!(kinds(&e), ["session.changed"]);
    }

    #[test]
    fn unknown_fields_count_as_changes() {
        let a = s("a", "working");
        let mut b = a.clone();
        b.extra.insert("future".into(), serde_json::json!(1));
        let e = diff(&snap(vec![a], vec![]), &snap(vec![b], vec![]), 1);
        assert_eq!(kinds(&e), ["session.changed"]);
    }

    #[test]
    fn machines_going_offline_and_online() {
        let a = snap(
            vec![s("a", "working")],
            vec![m("mini-1", true), m("mini-2", false)],
        );
        let b = snap(vec![], vec![m("mini-1", false), m("mini-2", true)]);
        let e = diff(&a, &b, 1);
        assert_eq!(
            kinds(&e),
            ["machine.offline", "machine.online", "session.removed"]
        );
        assert_eq!(e[0].machine.as_ref().unwrap().name, "mini-1");
        assert_eq!(e[1].machine.as_ref().unwrap().name, "mini-2");
        // A machine that appears online, and one that disappears.
        let e = diff(
            &snap(vec![], vec![m("old", true)]),
            &snap(vec![], vec![m("new", true)]),
            1,
        );
        assert_eq!(kinds(&e), ["machine.offline", "machine.online"]);
        assert!(!e[0].machine.as_ref().unwrap().online);
        // Offline machines that stay offline, or vanish, say nothing.
        assert!(diff(&snap(vec![], vec![m("x", false)]), &Snap::default(), 1).is_empty());
    }

    #[test]
    fn source_status_events() {
        let down = source_status(false, Some("stream down".into()), 3);
        assert_eq!(
            serde_json::to_value(&down).unwrap(),
            serde_json::json!({"type": "source.status", "at": 3, "ok": false, "error": "stream down"})
        );
        assert_eq!(source_status(true, None, 4).ok, Some(true));
    }
}
