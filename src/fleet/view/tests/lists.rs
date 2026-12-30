//! The fleet's lists as the view's loop gets them ([`super::super::newest`]).

use super::super::links::{Links, GRACE};
use super::super::{coalesce, drain, newest, Inbox, Msg};
use super::*;

struct Lists {
    incoming: newest::Incoming,
    tx: std::sync::mpsc::Sender<Msg>,
    rx: Inbox,
}

impl Lists {
    fn new() -> Lists {
        let incoming = newest::Incoming::default();
        let (tx, rx) = std::sync::mpsc::channel();
        let rx = (rx, incoming.newest());
        Lists { incoming, tx, rx }
    }

    fn come(&mut self, snap: Snapshot) {
        let m = Msg::Listed(self.incoming.arrived(snap));
        self.tx.send(m).unwrap();
    }

    /// The loop's turn: whether it has a new list.
    fn drain(&self, a: &mut App) -> bool {
        let mut places = coalesce::Coalescer::default();
        drain(a, &mut places, &self.rx, Instant::now())
    }
}

/// While a session is open the loop looks at no list, and gets only the newest after it.
#[test]
fn what_left_the_lists_while_a_session_was_open_keeps_its_links_for_the_grace_period() {
    let mut a = app();
    let links = Links::fixed("http://x");
    a.links = Some(links.clone());
    let mut lists = Lists::new();
    let first = fleet();
    lists.come(first.clone());
    lists.drain(&mut a);
    // All were last used long before the lists that the view didn't look at.
    let long_ago = Instant::now().checked_sub(GRACE * 2).unwrap();
    links.base_at("laptop", "laptop-old-1", long_ago);
    links.base_at("mini-1", "mini-1-mac studio speedup", long_ago);
    links.base_at("mini-04", "", long_ago);
    links.base_at("gone-before", "s", long_ago);
    // One session goes, one moves, a machine goes, and a last list changes nothing.
    let mut last = first;
    last.sessions.retain(|s| s.info.name != "old-1");
    last.machines.retain(|m| m.name != "mini-04");
    let moved = (last.sessions.iter_mut()).find(|s| s.info.name == "mac studio speedup");
    moved.unwrap().machine = "laptop".into();
    lists.come(last.clone());
    lists.come(last);
    assert!(lists.drain(&mut a));
    let open = links.open_bases();
    assert_eq!(open.len(), 3, "{open:?}");
    assert!(open.iter().all(|b| !b.contains("gone-before")), "{open:?}");
}

#[test]
fn the_last_word_of_the_stream_says_whether_it_is_up() {
    let (mut a, mut lists) = (app(), Lists::new());
    lists.come(fleet());
    assert!(lists.drain(&mut a) && a.connected);
    lists.come(fleet());
    lists.tx.send(Msg::Unlisted).unwrap();
    assert!(lists.drain(&mut a) && !a.connected);
    assert!(!lists.drain(&mut a), "nothing came");
    lists.tx.send(Msg::Unlisted).unwrap();
    lists.come(fleet());
    assert!(lists.drain(&mut a) && a.connected);
}
