//! The fleet's lists on their way to the view's loop, which doesn't look while a session is open:
//! only the newest is kept. Of each one before it the loop gets what a later one no longer
//! tells ([`Left`]), in order with everything else that waits for it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::fleet::proto::Snapshot;

/// A machine, and the id of a session that a list no longer has there.
pub type Left = (String, String);

/// A list that arrived.
pub struct Arrived {
    n: u64,
    pub gone: Vec<Left>,
}

type Slot = Arc<Mutex<Option<(u64, Snapshot)>>>;

/// Where the lists come in.
#[derive(Default)]
pub struct Incoming {
    slot: Slot,
    n: u64,
    /// The machine of each session in the last list.
    places: HashMap<String, String>,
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
        let places: HashMap<String, String> = all
            .map(|s| (s.info.session_id.clone(), s.machine.clone()))
            .collect();
        let gone = (self.places.iter()).filter(|(id, m)| places.get(*id) != Some(m));
        let gone = gone.map(|(id, m)| (m.clone(), id.clone())).collect();
        self.places = places;
        self.news.listed(&snap, std::time::Instant::now());
        self.n += 1;
        *self.slot.lock().unwrap_or_else(|e| e.into_inner()) = Some((self.n, snap));
        Arrived { n: self.n, gone }
    }
}

impl Newest {
    /// The list that waits here with its number, if it isn't `seen`. It stays: the loop, which doesn't
    /// look now, takes it later.
    pub fn since(&self, seen: Option<u64>) -> Option<(u64, Snapshot)> {
        let slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        slot.as_ref().filter(|(n, _)| Some(*n) != seen).cloned()
    }

    /// The list that is `arrived`; `None` when a newer one, which is announced too, took its place.
    pub fn take(&self, arrived: &Arrived) -> Option<Snapshot> {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        slot.take_if(|(n, _)| *n == arrived.n).map(|(_, s)| s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::{FleetSession, SessionInfo};

    fn session(id: &str, machine: &str) -> FleetSession {
        FleetSession {
            machine: machine.into(),
            info: SessionInfo {
                session_id: id.into(),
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
    fn only_the_newest_list_is_kept_and_the_others_say_what_left() {
        let mut incoming = Incoming::default();
        let newest = incoming.newest();
        let first = incoming.arrived(list(vec![session("a", "x"), session("b", "x")]));
        assert_eq!(first.gone, [], "all are new");
        let same = incoming.arrived(list(vec![session("b", "x"), session("a", "x")]));
        assert_eq!(same.gone, []);
        let next = incoming.arrived(list(vec![session("a", "y")]));
        let mut gone = next.gone.clone();
        gone.sort();
        let left = |id: &str| ("x".to_owned(), id.to_owned());
        assert_eq!(gone, [left("a"), left("b")], "one moved, one is gone");

        assert!(newest.take(&first).is_none() && newest.take(&same).is_none());
        let (n, waits) = newest.since(None).expect("it waits");
        assert_eq!(waits.sessions.len(), 1);
        assert!(newest.since(Some(n)).is_none(), "seen");
        let got = newest.take(&next).expect("the newest");
        assert_eq!(got.sessions.len(), 1);
        assert!(newest.take(&next).is_none(), "taken once");
    }
}
