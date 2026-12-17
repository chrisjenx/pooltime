//! Which sessions' generic "needs input" push the assistant holds back, and how that ends.
//!
//! A session at `safe` or above is claimed from the first pass that suspects a stall on it.
//! While the claim is [`Claim::Active`] the push path stashes the generic push instead of
//! sending it. The claim ends when the assistant held the stall for the owner ([`Claim::Held`]:
//! the held push is the "needs you" push), replied ([`Claim::Replied`]: the session needs no
//! push), or let it go ([`Claim::Released`]: the stall cleared, the level dropped below `safe`,
//! the owner took the session, the judge had nothing to do, or the deadline passed). A stash
//! the claim released is sent late, so a push is never lost to a judge that never ran.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

/// How a session's claim stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claim {
    /// The assistant may still answer or hold the stall: the generic push waits.
    Active,
    /// A held item was made for the stall; its push (or the owner's settings) covers it.
    Held,
    /// The assistant replied: the session needs no push.
    Replied,
    /// The assistant is not going to answer: the generic push may go, late.
    Released,
}

/// What to do with a stashed generic push.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    Wait,
    Drop,
    Deliver,
}

/// A claim that has ended is kept this long after its stall clears, so the push path sees how it
/// ended; and a stash waits this long for a claim that has not begun (the assistant's pass has
/// not looked at the session yet) before it is sent.
pub const SETTLE: Duration = Duration::from_secs(10);

struct Entry {
    /// The stall it is for ([`super::run`]'s stall key); `None` until a pass names it.
    key: Option<String>,
    state: Claim,
    /// Unix ms after which an active claim counts as released.
    deadline: u64,
    /// Unix ms it ended (when not active).
    ended: u64,
}

#[derive(Default)]
pub(super) struct Claims {
    by_session: HashMap<String, Entry>,
}

impl Claims {
    /// The session's claim now: `None` when it has none, and an active one past its deadline
    /// reads as released.
    pub(super) fn state(&self, sid: &str, now: u64) -> Option<Claim> {
        self.by_session.get(sid).map(|e| match e.state {
            Claim::Active if now >= e.deadline => Claim::Released,
            s => s,
        })
    }

    /// End the session's claim as `end`. A held or replied claim is recorded even when none was
    /// made yet; a release only ends an active claim, and only when it is still for stall `key`.
    pub(super) fn end(&mut self, sid: &str, end: Claim, key: Option<&str>, now: u64) {
        match self.by_session.get_mut(sid) {
            Some(e) if e.state == Claim::Active => {
                if end == Claim::Released && key.is_some() && e.key.as_deref() != key {
                    return;
                }
                e.state = end;
                e.ended = now;
            }
            Some(e)
                if matches!(end, Claim::Held | Claim::Replied) && e.state == Claim::Released =>
            {
                e.state = end;
                e.ended = now;
            }
            Some(_) => {}
            None if matches!(end, Claim::Held | Claim::Replied) => {
                self.by_session.insert(
                    sid.to_string(),
                    Entry {
                        key: None,
                        state: end,
                        deadline: 0,
                        ended: now,
                    },
                );
            }
            None => {}
        }
    }

    /// One pass: `claimable` sessions (resolved level `safe` or above, not driving, a stall
    /// suspected, an agent that can peek) with their stall key are claimed; an active claim of
    /// anything else ends released; claims that ended and whose stall is gone are forgotten
    /// after [`SETTLE`].
    pub(super) fn sync(
        &mut self,
        claimable: &HashMap<String, String>,
        stalled: &HashSet<String>,
        now: u64,
        window: Duration,
    ) {
        let window = u64::try_from(window.as_millis()).unwrap_or(u64::MAX);
        for (sid, e) in &mut self.by_session {
            if e.state == Claim::Active && (now >= e.deadline || !claimable.contains_key(sid)) {
                e.state = Claim::Released;
                e.ended = now;
            }
        }
        for (sid, key) in claimable {
            match self.by_session.get_mut(sid) {
                // The same stall, however it ended: not claimed again.
                Some(e) if e.key.is_none() || e.key.as_deref() == Some(key) => {
                    e.key = Some(key.clone());
                }
                _ => {
                    self.by_session.insert(
                        sid.clone(),
                        Entry {
                            key: Some(key.clone()),
                            state: Claim::Active,
                            deadline: now.saturating_add(window),
                            ended: 0,
                        },
                    );
                }
            }
        }
        let keep = u64::try_from(SETTLE.as_millis()).unwrap_or(u64::MAX);
        self.by_session.retain(|sid, e| {
            e.state == Claim::Active || stalled.contains(sid) || now.saturating_sub(e.ended) < keep
        });
    }

    /// Forget sessions no longer listed.
    pub(super) fn retain(&mut self, present: &std::collections::BTreeSet<String>) {
        self.by_session.retain(|k, _| present.contains(k));
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.by_session.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Duration = Duration::from_millis(1000);

    fn one(sid: &str, key: &str) -> HashMap<String, String> {
        HashMap::from([(sid.to_string(), key.to_string())])
    }

    fn stalled(sid: &str) -> HashSet<String> {
        HashSet::from([sid.to_string()])
    }

    #[test]
    fn a_claim_starts_at_first_suspicion_and_ends_at_its_deadline() {
        let mut c = Claims::default();
        assert_eq!(c.state("s1", 0), None);
        c.sync(&one("s1", "k"), &stalled("s1"), 100, WINDOW);
        assert_eq!(c.state("s1", 100), Some(Claim::Active));
        assert_eq!(c.state("s1", 1099), Some(Claim::Active));
        assert_eq!(c.state("s1", 1100), Some(Claim::Released));
        // Passes after the deadline do not claim the same stall again.
        c.sync(&one("s1", "k"), &stalled("s1"), 1200, WINDOW);
        assert_eq!(c.state("s1", 1200), Some(Claim::Released));
    }

    #[test]
    fn a_new_stall_is_claimed_afresh() {
        let mut c = Claims::default();
        c.sync(&one("s1", "k1"), &stalled("s1"), 0, WINDOW);
        c.end("s1", Claim::Replied, None, 10);
        assert_eq!(c.state("s1", 20), Some(Claim::Replied));
        c.sync(&one("s1", "k2"), &stalled("s1"), 30, WINDOW);
        assert_eq!(c.state("s1", 30), Some(Claim::Active));
    }

    #[test]
    fn a_claim_ends_released_when_the_session_stops_being_claimable() {
        let mut c = Claims::default();
        c.sync(&one("s1", "k"), &stalled("s1"), 0, WINDOW);
        // Level lowered, paused or driving: no longer claimable, stall still there.
        c.sync(&HashMap::new(), &stalled("s1"), 10, WINDOW);
        assert_eq!(c.state("s1", 10), Some(Claim::Released));
    }

    #[test]
    fn held_and_replied_win_over_release_and_are_recorded_without_a_claim() {
        let mut c = Claims::default();
        c.end("s1", Claim::Held, None, 5);
        assert_eq!(c.state("s1", 5), Some(Claim::Held));
        c.sync(&one("s1", "k"), &stalled("s1"), 6, WINDOW);
        assert_eq!(
            c.state("s1", 6),
            Some(Claim::Held),
            "adopts the stall, stays held"
        );
        c.end("s2", Claim::Released, None, 5);
        assert_eq!(c.state("s2", 5), None, "a release makes no claim");
    }

    #[test]
    fn a_release_for_an_older_stall_leaves_the_newer_claim() {
        let mut c = Claims::default();
        c.sync(&one("s1", "k2"), &stalled("s1"), 0, WINDOW);
        c.end("s1", Claim::Released, Some("k1"), 1);
        assert_eq!(c.state("s1", 1), Some(Claim::Active));
        c.end("s1", Claim::Released, Some("k2"), 2);
        assert_eq!(c.state("s1", 2), Some(Claim::Released));
    }

    #[test]
    fn ended_claims_are_forgotten_after_the_stall_clears() {
        let mut c = Claims::default();
        c.sync(&one("s1", "k"), &stalled("s1"), 0, WINDOW);
        c.end("s1", Claim::Replied, None, 10);
        let settle = SETTLE.as_millis() as u64;
        c.sync(&HashMap::new(), &HashSet::new(), 10 + settle - 1, WINDOW);
        assert_eq!(c.len(), 1);
        c.sync(&HashMap::new(), &HashSet::new(), 10 + settle, WINDOW);
        assert_eq!(c.len(), 0);
    }
}
