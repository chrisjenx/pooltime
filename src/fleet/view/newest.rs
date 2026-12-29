//! The fleet's lists on their way to the view's loop, which doesn't look while a session is open:
//! only the newest is kept. Of each one before it the loop gets what a later one no longer
//! tells ([`Passed`]), in order with everything else that waits for it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::assistant;
use crate::fleet::proto::Snapshot;

/// Where a session was, and whether it ran.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub machine: String,
    pub offline: bool,
    pub runs: bool,
}

/// What a list said of a session that the one before it didn't; `None`: it is gone.
pub type Passed = (String, Option<Place>);

/// A list that arrived.
pub struct Arrived {
    n: u64,
    pub passed: Vec<Passed>,
}

type Slot = Arc<Mutex<Option<(u64, Snapshot)>>>;

/// Where the lists come in.
#[derive(Default)]
pub struct Incoming {
    slot: Slot,
    n: u64,
    places: HashMap<String, Place>,
    /// Every list goes there too, also while a session is open.
    pub news: super::news::Board,
}

/// Where the newest is taken.
pub struct Newest(Slot);

impl Incoming {
    pub fn newest(&self) -> Newest {
        Newest(self.slot.clone())
    }

    /// Keep `snap` in the place of the one before.
    pub fn arrived(&mut self, snap: Snapshot) -> Arrived {
        // One listed both ways counts as here.
        let all = snap.offline_sessions.iter().chain(&snap.sessions);
        let places: HashMap<String, Place> = all
            .map(|s| (s.info.session_id.clone(), assistant::place(s)))
            .collect();
        let gone = (self.places.keys()).filter(|id| !places.contains_key(*id));
        let gone: Vec<Passed> = gone.map(|id| (id.clone(), None)).collect();
        let changed = places
            .iter()
            .filter(|(id, p)| self.places.get(*id) != Some(p));
        let passed = changed.map(|(id, p)| (id.clone(), Some(p.clone())));
        let passed = passed.chain(gone).collect();
        self.places = places;
        self.news.listed(&snap, std::time::Instant::now());
        self.n += 1;
        *self.slot.lock().unwrap_or_else(|e| e.into_inner()) = Some((self.n, snap));
        Arrived { n: self.n, passed }
    }
}

impl Newest {
    /// The list that is `arrived`; `None` when a newer one, which is announced too, took its place.
    pub fn take(&self, arrived: &Arrived) -> Option<Snapshot> {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        slot.take_if(|(n, _)| *n == arrived.n).map(|(_, s)| s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::{FleetSession, SessionInfo, SessionState};

    fn session(id: &str, machine: &str, state: SessionState) -> FleetSession {
        FleetSession {
            machine: machine.into(),
            info: SessionInfo {
                session_id: id.into(),
                state,
                ..Default::default()
            },
            offline_since: None,
            placement: None,
        }
    }

    fn list(sessions: Vec<FleetSession>) -> Snapshot {
        Snapshot {
            sessions,
            ..Default::default()
        }
    }

    #[test]
    fn only_the_newest_list_is_kept_and_the_others_say_what_changed() {
        use SessionState::{Done, Working};
        let mut incoming = Incoming::default();
        let newest = incoming.newest();
        let first = incoming.arrived(list(vec![session("a", "x", Done), session("b", "x", Done)]));
        assert_eq!(first.passed.len(), 2, "all are new");
        let same = incoming.arrived(list(vec![session("b", "x", Done), session("a", "x", Done)]));
        assert_eq!(same.passed, []);
        let next = incoming.arrived(list(vec![session("a", "y", Working)]));
        let mut passed = next.passed.clone();
        passed.sort_by(|a, b| a.0.cmp(&b.0));
        let at = Place {
            machine: "y".into(),
            offline: false,
            runs: true,
        };
        assert_eq!(passed, [("a".into(), Some(at)), ("b".into(), None)]);

        assert!(newest.take(&first).is_none() && newest.take(&same).is_none());
        let got = newest.take(&next).expect("the newest");
        assert_eq!(got.sessions.len(), 1);
        assert!(newest.take(&next).is_none(), "taken once");
    }
}
