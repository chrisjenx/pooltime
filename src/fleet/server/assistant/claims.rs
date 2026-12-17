//! Which sessions' generic "needs input" push the assistant holds back, and how that ends.
//!
//! A session at `safe` or above is claimed from the first pass that suspects a stall on it. While
//! the claim is [`Claim::Active`] the push path stashes the generic push instead of sending it.
//! The claim lasts until its deadline (first suspected + grace + a minute: an owner at the screen
//! should not wait longer), or, when a judge is in flight for the session at that moment, until
//! that judge ends. It ends in one of five ways:
//!
//! - [`Claim::Held`]: the assistant held the stall for the owner. The held push is the "needs you"
//!   push, and the stash is dropped.
//! - [`Claim::Replied`]: the assistant replied. The session needs no push, and the stash is dropped.
//! - [`Claim::Released`]: the assistant is not going to answer it (the stall cleared, the level
//!   dropped below `safe` or the pause went on, the owner took the session, the judge had nothing
//!   to do, or the deadline passed). The stash is sent late.
//! - [`Claim::Pushed`]: the push path sent the stash. Terminal: nothing changes it for that stall
//!   and a held item made afterwards for the same stall does not push again. A reply that comes
//!   after it cannot take the push back.
//!
//! A claim belongs to one stall. A session that is seen not stalled in a pass and then stalls
//! again gets a fresh claim whatever its stall key. A stash is owned by a claim that ended after
//! the stash was taken, or by one that [`View::covers`] the wait the push path stashed it for:
//! the assistant may see a stall, and even answer it, before the push path first sees the
//! session wait, and that late push is still the claim's to decide.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

/// How a session's claim stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claim {
    /// The assistant may still answer or hold the stall: the generic push waits.
    Active,
    /// A held item was made for the stall.
    Held,
    /// The assistant replied.
    Replied,
    /// The assistant is not going to answer: the generic push may go, late.
    Released,
    /// The generic push was sent (late). Terminal.
    Pushed,
}

/// What to do with a stashed generic push.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    Wait,
    Drop,
    Deliver,
}

/// A claim that has ended is kept this long after its stall clears, so the push path sees how it
/// ended; and a stash waits this long for a claim that is not there (the assistant's pass has not
/// looked at the session yet, or looked at it again after the machine came back) before it is sent.
pub const SETTLE: Duration = Duration::from_secs(10);

/// A claim as the push path reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    pub claim: Claim,
    /// Unix ms it ended (0 while active).
    pub ended: u64,
    /// The stall was seen cleared since this claim began: whatever it says is about an older one.
    pub gap: bool,
    /// Unix ms the pass that began it read the fleet (and found the stall), at or before it read.
    pub began: u64,
}

impl View {
    /// Whether this claim is about the wait the push path saw begin after it last saw the
    /// session not waiting at `clear_ms` (stamped at or after that read): the pass that began
    /// the claim read the fleet later, so it found this same wait, and no pass saw the stall
    /// clear since.
    pub fn covers(&self, clear_ms: u64) -> bool {
        !self.gap && self.began > clear_ms
    }
}

struct Entry {
    /// The stall it is for ([`super::run`]'s stall key); `None` until a pass names it.
    key: Option<String>,
    state: Claim,
    /// Unix ms after which an active claim counts as released (unless a judge is in flight).
    deadline: u64,
    /// Unix ms it ended (when not active).
    ended: u64,
    /// A pass saw the session not stalled after this claim began.
    gap: bool,
    /// Unix ms the pass that began it read the fleet.
    began: u64,
}

impl Entry {
    fn fresh(key: Option<String>, began: u64, deadline: u64) -> Entry {
        Entry {
            key,
            state: Claim::Active,
            deadline,
            ended: 0,
            gap: false,
            began,
        }
    }

    fn done(state: Claim, now: u64) -> Entry {
        Entry {
            key: None,
            state,
            deadline: 0,
            ended: now,
            gap: false,
            began: now,
        }
    }
}

#[derive(Default)]
pub(super) struct Claims {
    by_session: HashMap<String, Entry>,
}

impl Claims {
    /// The session's claim now. An active claim past its deadline reads as released, unless
    /// `extend` (a judge is in flight: how much longer it may run) keeps it going.
    pub(super) fn state(&self, sid: &str, now: u64, extend: Option<u64>) -> Option<View> {
        self.by_session.get(sid).map(|e| {
            let live =
                now < e.deadline || extend.is_some_and(|x| now < e.deadline.saturating_add(x));
            match e.state {
                Claim::Active if !live => View {
                    claim: Claim::Released,
                    ended: e.deadline,
                    gap: e.gap,
                    began: e.began,
                },
                s => View {
                    claim: s,
                    ended: e.ended,
                    gap: e.gap,
                    began: e.began,
                },
            }
        })
    }

    /// The assistant held the stall: `true` when its held push should go, `false` when the
    /// generic push already did (a held item never pushes after that).
    pub(super) fn held(&mut self, sid: &str, now: u64) -> bool {
        match self.by_session.get_mut(sid) {
            Some(e) if e.state == Claim::Pushed => false,
            Some(e) => {
                e.state = Claim::Held;
                e.ended = now;
                true
            }
            None => {
                self.by_session
                    .insert(sid.to_string(), Entry::done(Claim::Held, now));
                true
            }
        }
    }

    /// The assistant replied: ends an active or released claim as replied (a pushed or held one
    /// stays as it is).
    pub(super) fn replied(&mut self, sid: &str, now: u64) {
        match self.by_session.get_mut(sid) {
            Some(e) if matches!(e.state, Claim::Active | Claim::Released) => {
                e.state = Claim::Replied;
                e.ended = now;
            }
            Some(_) => {}
            None => {
                self.by_session
                    .insert(sid.to_string(), Entry::done(Claim::Replied, now));
            }
        }
    }

    /// The assistant let go of an active claim for stall `key` (and only that stall).
    pub(super) fn released(&mut self, sid: &str, key: &str, now: u64) {
        if let Some(e) = self.by_session.get_mut(sid) {
            if e.state == Claim::Active && e.key.as_deref().is_none_or(|k| k == key) {
                e.state = Claim::Released;
                e.ended = now;
            }
        }
    }

    /// The push path sent the stash: the claim is `Pushed`, whatever it was.
    pub(super) fn pushed(&mut self, sid: &str, now: u64) {
        match self.by_session.get_mut(sid) {
            Some(e) if e.state == Claim::Pushed => {}
            Some(e) => {
                e.state = Claim::Pushed;
                e.ended = now;
            }
            None => {
                self.by_session
                    .insert(sid.to_string(), Entry::done(Claim::Pushed, now));
            }
        }
    }

    /// One pass, which read the fleet at `seen` (Unix ms, taken before the read): `claimable`
    /// sessions (resolved level `safe` or above, not driving, a stall suspected, an agent that
    /// can peek) with their stall key are claimed, `stalled` are the sessions with a suspected
    /// stall, and `extend(sid)` says how long a judge in flight may still run. An active claim of
    /// anything else ends released; claims that ended and whose stall is gone are forgotten after
    /// [`SETTLE`].
    pub(super) fn sync(
        &mut self,
        claimable: &HashMap<String, String>,
        stalled: &HashSet<String>,
        seen: u64,
        now: u64,
        window: Duration,
        extend: impl Fn(&str) -> Option<u64>,
    ) {
        let window = u64::try_from(window.as_millis()).unwrap_or(u64::MAX);
        for (sid, e) in &mut self.by_session {
            if !stalled.contains(sid) {
                e.gap = true;
            }
            if e.state == Claim::Active {
                let live = now < e.deadline
                    || extend(sid).is_some_and(|x| now < e.deadline.saturating_add(x));
                if !live || !claimable.contains_key(sid) {
                    e.state = Claim::Released;
                    e.ended = now;
                }
            }
        }
        for (sid, key) in claimable {
            let fresh = || Entry::fresh(Some(key.clone()), seen, now.saturating_add(window));
            match self.by_session.get_mut(sid) {
                None => {
                    self.by_session.insert(sid.clone(), fresh());
                }
                // Seen cleared since: a new stall, whatever its key.
                Some(e) if e.gap => *e = fresh(),
                // The key moved (a PR's checks changed, say) with the stall still there: the
                // claim stays what it is, deadline and all, so a stream of updates cannot keep
                // a push waiting.
                Some(e) => e.key = Some(key.clone()),
            }
        }
        let keep = u64::try_from(SETTLE.as_millis()).unwrap_or(u64::MAX);
        self.by_session.retain(|sid, e| {
            e.state == Claim::Active || stalled.contains(sid) || now.saturating_sub(e.ended) < keep
        });
    }

    /// Forget sessions no longer listed.
    pub(super) fn retain(&mut self, present: &BTreeSet<String>) {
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
    const NO: fn(&str) -> Option<u64> = |_| None;

    fn one(sid: &str, key: &str) -> HashMap<String, String> {
        HashMap::from([(sid.to_string(), key.to_string())])
    }

    fn stalled(sid: &str) -> HashSet<String> {
        HashSet::from([sid.to_string()])
    }

    fn claim(c: &Claims, sid: &str, now: u64) -> Option<Claim> {
        c.state(sid, now, None).map(|v| v.claim)
    }

    #[test]
    fn a_claim_starts_at_first_suspicion_and_ends_at_its_deadline() {
        let mut c = Claims::default();
        assert_eq!(claim(&c, "s1", 0), None);
        c.sync(&one("s1", "k"), &stalled("s1"), 100, 100, WINDOW, NO);
        assert_eq!(claim(&c, "s1", 100), Some(Claim::Active));
        assert_eq!(claim(&c, "s1", 1099), Some(Claim::Active));
        assert_eq!(claim(&c, "s1", 1100), Some(Claim::Released));
        // Passes after the deadline do not claim the same stall again.
        c.sync(&one("s1", "k"), &stalled("s1"), 1200, 1200, WINDOW, NO);
        assert_eq!(claim(&c, "s1", 1200), Some(Claim::Released));
    }

    #[test]
    fn a_judge_in_flight_keeps_the_claim_past_its_deadline_for_as_long_as_it_may_run() {
        let mut c = Claims::default();
        c.sync(&one("s1", "k"), &stalled("s1"), 0, 0, WINDOW, NO);
        assert_eq!(
            c.state("s1", 1500, Some(1000)).unwrap().claim,
            Claim::Active
        );
        assert_eq!(
            c.state("s1", 2000, Some(1000)).unwrap().claim,
            Claim::Released
        );
        // A pass inside the extension does not release it either.
        c.sync(&one("s1", "k"), &stalled("s1"), 1500, 1500, WINDOW, |_| {
            Some(1000)
        });
        assert_eq!(
            c.state("s1", 1500, Some(1000)).unwrap().claim,
            Claim::Active
        );
        // Without the judge, the same pass releases it.
        c.sync(&one("s1", "k"), &stalled("s1"), 1600, 1600, WINDOW, NO);
        assert_eq!(claim(&c, "s1", 1600), Some(Claim::Released));
    }

    #[test]
    fn a_stall_seen_cleared_and_back_is_claimed_afresh_whatever_its_key() {
        let mut c = Claims::default();
        c.sync(&one("s1", "k"), &stalled("s1"), 0, 0, WINDOW, NO);
        c.replied("s1", 10);
        assert_eq!(claim(&c, "s1", 20), Some(Claim::Replied));
        // Same key, no pass saw it clear: still the same stall.
        c.sync(&one("s1", "k"), &stalled("s1"), 30, 30, WINDOW, NO);
        assert_eq!(claim(&c, "s1", 30), Some(Claim::Replied));
        // A pass saw the session not stalled; then it stalls again with the same key.
        c.sync(&HashMap::new(), &HashSet::new(), 40, 40, WINDOW, NO);
        assert!(c.state("s1", 40, None).unwrap().gap);
        c.sync(&one("s1", "k"), &stalled("s1"), 50, 50, WINDOW, NO);
        let v = c.state("s1", 50, None).unwrap();
        assert_eq!((v.claim, v.gap), (Claim::Active, false));
    }

    #[test]
    fn a_claim_covers_a_wait_the_push_path_saw_begin_before_the_pass_that_began_it() {
        let mut c = Claims::default();
        // The push path last saw the session not waiting at 100. The pass that began the claim
        // read the fleet at 120 and synced at 130; the assistant replied at 140, before the push
        // path looked again.
        c.sync(&one("s1", "k"), &stalled("s1"), 120, 130, WINDOW, NO);
        c.replied("s1", 140);
        let v = c.state("s1", 150, None).unwrap();
        assert_eq!((v.claim, v.began), (Claim::Replied, 120));
        assert!(v.covers(100), "the same wait, which the push path saw late");
        assert!(
            !v.covers(120),
            "not waiting as the pass read: maybe a newer wait"
        );
        assert!(!v.covers(145), "not waiting after the reply: a new wait");
        // A pass saw the stall clear since: it covers nothing.
        c.sync(&HashMap::new(), &HashSet::new(), 160, 160, WINDOW, NO);
        assert!(!c.state("s1", 160, None).unwrap().covers(100));
    }

    #[test]
    fn a_changed_key_keeps_the_deadline_of_an_active_claim() {
        let mut c = Claims::default();
        c.sync(&one("s1", "checks 1/3"), &stalled("s1"), 0, 0, WINDOW, NO);
        // CI updates move the key; the deadline stays where the first suspicion put it.
        for (t, key) in [
            (400, "checks 2/3"),
            (800, "checks 3/3"),
            (950, "checks 4/3"),
        ] {
            c.sync(&one("s1", key), &stalled("s1"), t, t, WINDOW, NO);
            assert_eq!(claim(&c, "s1", t), Some(Claim::Active));
        }
        assert_eq!(claim(&c, "s1", 999), Some(Claim::Active));
        assert_eq!(claim(&c, "s1", 1000), Some(Claim::Released));
        c.sync(
            &one("s1", "checks 5/3"),
            &stalled("s1"),
            1001,
            1001,
            WINDOW,
            NO,
        );
        assert_eq!(
            claim(&c, "s1", 1001),
            Some(Claim::Released),
            "no new window"
        );
    }

    #[test]
    fn a_claim_ends_released_when_the_session_stops_being_claimable() {
        let mut c = Claims::default();
        c.sync(&one("s1", "k"), &stalled("s1"), 0, 0, WINDOW, NO);
        // Level lowered, paused or driving: no longer claimable, stall still there.
        c.sync(&HashMap::new(), &stalled("s1"), 10, 10, WINDOW, NO);
        let v = c.state("s1", 10, None).unwrap();
        assert_eq!((v.claim, v.ended, v.gap), (Claim::Released, 10, false));
    }

    #[test]
    fn pushed_is_terminal_and_a_held_item_after_it_does_not_push() {
        let mut c = Claims::default();
        c.sync(&one("s1", "k"), &stalled("s1"), 0, 0, WINDOW, NO);
        c.released("s1", "k", 5);
        c.pushed("s1", 6);
        assert_eq!(claim(&c, "s1", 7), Some(Claim::Pushed));
        assert!(!c.held("s1", 8), "the generic push went: no held push");
        c.replied("s1", 9);
        c.released("s1", "k", 9);
        assert_eq!(claim(&c, "s1", 10), Some(Claim::Pushed), "never downgraded");
        // A key move with the stall still there keeps it pushed.
        c.sync(&one("s1", "k2"), &stalled("s1"), 11, 11, WINDOW, NO);
        assert_eq!(claim(&c, "s1", 11), Some(Claim::Pushed));
        // A pushed claim made with no claim before it (no pass had looked) blocks too.
        c.pushed("s2", 1);
        assert!(!c.held("s2", 2));
        c.sync(&one("s2", "k"), &stalled("s2"), 3, 3, WINDOW, NO);
        assert_eq!(claim(&c, "s2", 3), Some(Claim::Pushed), "adopts the stall");
    }

    #[test]
    fn held_and_replied_are_recorded_without_a_claim_and_a_release_only_ends_its_stall() {
        let mut c = Claims::default();
        assert!(c.held("s1", 5));
        assert_eq!(claim(&c, "s1", 5), Some(Claim::Held));
        c.sync(&one("s1", "k"), &stalled("s1"), 6, 6, WINDOW, NO);
        assert_eq!(
            claim(&c, "s1", 6),
            Some(Claim::Held),
            "adopts the stall, stays held"
        );
        c.released("s2", "k", 5);
        assert_eq!(claim(&c, "s2", 5), None, "a release makes no claim");
        let mut c = Claims::default();
        c.sync(&one("s1", "k2"), &stalled("s1"), 0, 0, WINDOW, NO);
        c.released("s1", "k1", 1);
        assert_eq!(claim(&c, "s1", 1), Some(Claim::Active));
        c.released("s1", "k2", 2);
        assert_eq!(claim(&c, "s1", 2), Some(Claim::Released));
        // A reply after a release still ends as a reply (the stash is not sent yet).
        c.replied("s1", 3);
        assert_eq!(claim(&c, "s1", 3), Some(Claim::Replied));
    }

    #[test]
    fn ended_claims_are_forgotten_after_the_stall_clears() {
        let mut c = Claims::default();
        c.sync(&one("s1", "k"), &stalled("s1"), 0, 0, WINDOW, NO);
        c.replied("s1", 10);
        let settle = SETTLE.as_millis() as u64;
        c.sync(
            &HashMap::new(),
            &HashSet::new(),
            10 + settle - 1,
            10 + settle - 1,
            WINDOW,
            NO,
        );
        assert_eq!(c.len(), 1);
        c.sync(
            &HashMap::new(),
            &HashSet::new(),
            10 + settle,
            10 + settle,
            WINDOW,
            NO,
        );
        assert_eq!(c.len(), 0);
    }
}
