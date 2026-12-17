//! The card lifecycle, as a pure state machine with an injected clock (Unix milliseconds).
//!
//! Per session: `Pending(since)` → `Posted{sig, posted_at, remind_at, leaving}` → deleted. The
//! machine decides *what* should happen (post, edit, delete, re-post); the app renders and talks
//! to Slack, then reports back (`posted` / `post_failed`).
//!
//! - Waiting starts `Pending`; after `grace` with the owner absent the card is posted, unless quiet
//!   hours hold it until they end. Present → checked again every 30 s.
//! - While posted, a new signature edits the card in place.
//! - Not waiting any more → `leaving`; after 60 s the card is deleted. Waiting again within those
//!   60 s keeps the same card.
//! - Answered from Slack, stopped or dismissed → deleted at once; no new card until the session
//!   asks something new (a new signature).
//! - Posted and unanswered for `remind_after` → re-posted at the bottom once (outside quiet hours,
//!   and not while the owner is in the session).
//! - Session removed → deleted.
//! - Deferred to the app: when a card is due but the fleet already pushes `needs_input` to the
//!   owner's phone ([`Inputs::app_covers`]), no card; the entry waits `Deferred`. With
//!   `escalate_after` set (off by default), still waiting that long after the wait began → the
//!   card is posted once (outside quiet hours, not
//!   while the owner is in the session), with no reminder after it. Not waiting any more →
//!   forgotten, nothing posted.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// A card that stopped waiting goes after this long; a re-wait within it keeps the card.
pub const DEBOUNCE_MS: u64 = 60_000;
/// While the owner is in a waiting session, look again this often.
pub const PRESENCE_RECHECK_MS: u64 = 30_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    pub grace_ms: u64,
    /// `None` = no reminders.
    pub remind_after_ms: Option<u64>,
    /// After a deferral to the app, post the card this long after the wait began; `None` =
    /// never.
    pub escalate_after_ms: Option<u64>,
}

/// What the app must do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Post a new card at the bottom of the DM.
    Post(String),
    /// Edit the card in place (its signature changed).
    Update(String),
    /// Delete the card with its replies and uploads.
    Delete(String),
    /// Delete the card and post it again at the bottom (a reminder).
    Repost(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    /// Waiting; a card is due at `due` (grace end, presence re-check or quiet-hours end).
    Pending { since: u64, due: u64 },
    /// The card is up.
    Posted {
        posted_at: u64,
        /// When to re-post it; `None` once reminded (or reminders are off).
        remind_at: Option<u64>,
        /// When the session stopped waiting.
        leaving: Option<u64>,
    },
    /// No card until the signature changes.
    Quiet,
    /// Left to the pooltime app's push; escalated to a card at `escalate_at` (`None` = never).
    Deferred {
        since: u64,
        escalate_at: Option<u64>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub phase: Phase,
    /// The signature the card shows (posted) or the session has (pending).
    pub sig: String,
    /// Whether the session is waiting on the owner right now.
    pub waiting: bool,
    /// When the current wait began (for "waited 3h" in the header).
    pub wait_since: u64,
    /// The card is (being) posted as the escalation of a deferral: no deferral again and no
    /// reminder for this wait.
    #[serde(default)]
    pub escalated: bool,
}

/// What the app knows when it ticks.
#[derive(Clone, Debug, Default)]
pub struct Inputs {
    /// Sessions the owner is in right now (only those [`Machine::needs_presence`] asked for
    /// matter).
    pub present: BTreeSet<String>,
    /// The end of the current quiet hours (ms), if it is quiet now.
    pub quiet_until: Option<u64>,
    /// The fleet pushes `needs_input` to at least one of the owner's devices (and the owner
    /// wants Slack to defer to it): due cards are deferred instead of posted.
    pub app_covers: bool,
}

#[derive(Clone, Debug)]
pub struct Machine {
    timing: Timing,
    entries: BTreeMap<String, Entry>,
}

impl Machine {
    pub fn new(timing: Timing) -> Machine {
        Machine {
            timing,
            entries: BTreeMap::new(),
        }
    }

    pub fn entry(&self, sid: &str) -> Option<&Entry> {
        self.entries.get(sid)
    }

    pub fn has_card(&self, sid: &str) -> bool {
        matches!(
            self.entries.get(sid).map(|e| &e.phase),
            Some(Phase::Posted { .. })
        )
    }

    /// Sessions with a card up.
    pub fn posted(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter(|(_, e)| matches!(e.phase, Phase::Posted { .. }))
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// Resume a card found in the KV store after a restart.
    pub fn restore(&mut self, sid: &str, sig: &str, posted_at: u64, remind_at: Option<u64>) {
        self.entries.insert(
            sid.to_string(),
            Entry {
                phase: Phase::Posted {
                    posted_at,
                    remind_at,
                    leaving: None,
                },
                sig: sig.to_string(),
                waiting: true,
                wait_since: posted_at,
                escalated: false,
            },
        );
    }

    /// The session's current state: `waiting` on the owner, with card signature `sig`.
    pub fn observe(&mut self, sid: &str, waiting: bool, sig: &str, now: u64) -> Vec<Effect> {
        let grace = self.timing.grace_ms;
        let remind = self.timing.remind_after_ms;
        let Some(e) = self.entries.get_mut(sid) else {
            if waiting {
                self.entries.insert(
                    sid.to_string(),
                    Entry {
                        phase: Phase::Pending {
                            since: now,
                            due: now + grace,
                        },
                        sig: sig.to_string(),
                        waiting: true,
                        wait_since: now,
                        escalated: false,
                    },
                );
            }
            return vec![];
        };
        let was_waiting = e.waiting;
        e.waiting = waiting;
        if waiting && !was_waiting {
            e.wait_since = now;
        }
        match &mut e.phase {
            Phase::Pending { .. } | Phase::Deferred { .. } if !waiting => {
                self.entries.remove(sid);
                vec![]
            }
            Phase::Pending { .. } | Phase::Deferred { .. } => {
                e.sig = sig.to_string();
                vec![]
            }
            Phase::Posted {
                leaving, remind_at, ..
            } => {
                if !waiting {
                    leaving.get_or_insert(now);
                    return vec![];
                }
                *leaving = None;
                if e.sig == sig {
                    return vec![];
                }
                e.sig = sig.to_string();
                // Something new in the same card earns its one reminder again (an escalation is
                // the only one its wait gets).
                if remind_at.is_none() && !e.escalated {
                    *remind_at = remind.map(|r| now + r);
                }
                vec![Effect::Update(sid.to_string())]
            }
            Phase::Quiet => {
                if waiting && e.sig != sig {
                    e.sig = sig.to_string();
                    e.phase = Phase::Pending {
                        since: now,
                        due: now + grace,
                    };
                    e.wait_since = now;
                    e.escalated = false;
                }
                vec![]
            }
        }
    }

    /// The session is gone.
    pub fn removed(&mut self, sid: &str) -> Vec<Effect> {
        match self.entries.remove(sid) {
            Some(Entry {
                phase: Phase::Posted { .. },
                ..
            }) => vec![Effect::Delete(sid.to_string())],
            _ => vec![],
        }
    }

    /// Answered from Slack, stopped or dismissed: the card goes now, and stays away until the
    /// session asks something new.
    pub fn settle(&mut self, sid: &str) -> Vec<Effect> {
        let Some(e) = self.entries.get_mut(sid) else {
            return vec![];
        };
        let had = matches!(e.phase, Phase::Posted { .. });
        e.phase = Phase::Quiet;
        if had {
            vec![Effect::Delete(sid.to_string())]
        } else {
            vec![]
        }
    }

    pub fn answered(&mut self, sid: &str) -> Vec<Effect> {
        self.settle(sid)
    }

    pub fn dismissed(&mut self, sid: &str) -> Vec<Effect> {
        self.settle(sid)
    }

    /// The app posted the card. `false` when the session stopped waiting (or went) meanwhile:
    /// the app should delete what it just posted.
    pub fn posted_ok(&mut self, sid: &str, now: u64) -> bool {
        let remind = self.timing.remind_after_ms;
        match self.entries.get_mut(sid) {
            Some(e) if matches!(e.phase, Phase::Pending { .. }) => {
                e.phase = Phase::Posted {
                    posted_at: now,
                    remind_at: remind.filter(|_| !e.escalated).map(|r| now + r),
                    leaving: None,
                };
                true
            }
            // A reminder re-post.
            Some(e) if matches!(e.phase, Phase::Posted { .. }) => true,
            _ => false,
        }
    }

    /// Posting failed (Slack down): try again after the presence re-check interval.
    pub fn post_failed(&mut self, sid: &str, now: u64) {
        if let Some(e) = self.entries.get_mut(sid) {
            if let Phase::Pending { due, .. } = &mut e.phase {
                *due = now + PRESENCE_RECHECK_MS;
            }
        }
    }

    /// Whether a card is due now that the app's push may cover ([`Inputs::app_covers`]).
    pub fn needs_app(&self, now: u64) -> bool {
        self.entries.values().any(|e| {
            !e.escalated && e.waiting && matches!(e.phase, Phase::Pending { due, .. } if due <= now)
        })
    }

    /// Sessions whose card (or reminder, or escalation) is due now and so need a presence
    /// reading.
    pub fn needs_presence(&self, now: u64) -> Vec<String> {
        self.entries
            .iter()
            .filter(|(_, e)| match e.phase {
                Phase::Pending { due, .. } => e.waiting && due <= now,
                Phase::Deferred {
                    escalate_at: Some(at),
                    ..
                } => e.waiting && at <= now,
                Phase::Posted {
                    remind_at: Some(r),
                    leaving: None,
                    ..
                } => r <= now,
                _ => false,
            })
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// Whether anything is due now that depends on quiet hours.
    pub fn anything_due(&self, now: u64) -> bool {
        !self.needs_presence(now).is_empty()
    }

    /// Advance timers. A `Post` leaves the entry pending until [`Machine::posted_ok`].
    pub fn tick(&mut self, now: u64, inputs: &Inputs) -> Vec<Effect> {
        let mut out = Vec::new();
        let mut gone = Vec::new();
        for (sid, e) in self.entries.iter_mut() {
            match &mut e.phase {
                Phase::Pending { due, since } if e.waiting && *due <= now => {
                    if let Some(until) = inputs.quiet_until.filter(|u| *u > now) {
                        *due = until;
                    } else if inputs.present.contains(sid) {
                        *due = now + PRESENCE_RECHECK_MS;
                    } else if inputs.app_covers && !e.escalated {
                        // The phone got (or gets) a push: no card, unless it is still waiting
                        // `escalate_after` into the wait.
                        let since = *since;
                        e.phase = Phase::Deferred {
                            since,
                            escalate_at: self.timing.escalate_after_ms.map(|x| since + x),
                        };
                    } else {
                        // Don't post twice while the app is posting.
                        *due = u64::MAX;
                        out.push(Effect::Post(sid.clone()));
                    }
                }
                Phase::Deferred {
                    since,
                    escalate_at: Some(at),
                } if e.waiting && *at <= now => {
                    if let Some(until) = inputs.quiet_until.filter(|u| *u > now) {
                        *at = until;
                    } else if inputs.present.contains(sid) {
                        *at = now + PRESENCE_RECHECK_MS;
                    } else {
                        // Once: the card goes up as usual, with no deferral or reminder after.
                        e.escalated = true;
                        e.phase = Phase::Pending {
                            since: *since,
                            due: u64::MAX,
                        };
                        out.push(Effect::Post(sid.clone()));
                    }
                }
                Phase::Posted {
                    leaving: Some(l), ..
                } if now >= *l + DEBOUNCE_MS => {
                    gone.push(sid.clone());
                    out.push(Effect::Delete(sid.clone()));
                }
                Phase::Posted {
                    remind_at,
                    leaving: None,
                    posted_at,
                } if remind_at.is_some_and(|r| r <= now) => {
                    if let Some(until) = inputs.quiet_until.filter(|u| *u > now) {
                        *remind_at = Some(until);
                    } else if inputs.present.contains(sid) {
                        *remind_at = Some(now + PRESENCE_RECHECK_MS);
                    } else {
                        // One reminder per wait.
                        *posted_at = now;
                        *remind_at = None;
                        out.push(Effect::Repost(sid.clone()));
                    }
                }
                _ => {}
            }
        }
        for sid in gone {
            self.entries.remove(&sid);
        }
        out
    }

    /// When [`Machine::tick`] must run next, if ever.
    pub fn next_deadline(&self) -> Option<u64> {
        self.entries
            .values()
            .filter_map(|e| match e.phase {
                Phase::Pending { due, .. } if e.waiting && due != u64::MAX => Some(due),
                Phase::Deferred {
                    escalate_at: Some(at),
                    ..
                } if e.waiting => Some(at),
                Phase::Posted {
                    leaving: Some(l), ..
                } => Some(l + DEBOUNCE_MS),
                Phase::Posted {
                    remind_at: Some(r),
                    leaving: None,
                    ..
                } => Some(r),
                _ => None,
            })
            .min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = 1000;
    const T0: u64 = 1_000_000;

    fn m() -> Machine {
        Machine::new(Timing {
            grace_ms: 15 * S,
            remind_after_ms: Some(3 * 3600 * S),
            escalate_after_ms: Some(15 * 60 * S),
        })
    }

    fn none() -> Inputs {
        Inputs::default()
    }

    fn post(m: &mut Machine, sid: &str, at: u64) {
        assert_eq!(m.tick(at, &none()), vec![Effect::Post(sid.into())]);
        assert!(m.posted_ok(sid, at));
    }

    #[test]
    fn posts_after_grace_not_before() {
        let mut m = m();
        assert!(m.observe("a", true, "q1", T0).is_empty());
        assert!(m.tick(T0 + 14 * S, &none()).is_empty());
        assert_eq!(m.next_deadline(), Some(T0 + 15 * S));
        assert_eq!(m.needs_presence(T0 + 15 * S), vec!["a".to_string()]);
        post(&mut m, "a", T0 + 15 * S);
        assert!(m.has_card("a"));
        assert!(m.tick(T0 + 16 * S, &none()).is_empty(), "posted once");
    }

    #[test]
    fn a_short_wait_never_posts() {
        let mut m = m();
        m.observe("a", true, "q1", T0);
        m.observe("a", false, "q1", T0 + 5 * S);
        assert!(m.tick(T0 + 20 * S, &none()).is_empty());
        assert!(m.entry("a").is_none());
    }

    #[test]
    fn presence_rechecks_every_30s() {
        let mut m = m();
        m.observe("a", true, "q1", T0);
        let here = Inputs {
            present: ["a".to_string()].into(),
            ..Inputs::default()
        };
        assert!(m.tick(T0 + 15 * S, &here).is_empty());
        assert_eq!(m.next_deadline(), Some(T0 + 45 * S));
        assert!(m.tick(T0 + 30 * S, &none()).is_empty(), "not due yet");
        assert!(m.tick(T0 + 45 * S, &here).is_empty());
        post(&mut m, "a", T0 + 75 * S);
    }

    #[test]
    fn a_new_signature_edits_in_place() {
        let mut m = m();
        m.observe("a", true, "q1", T0);
        post(&mut m, "a", T0 + 15 * S);
        assert!(m.observe("a", true, "q1", T0 + 20 * S).is_empty());
        assert_eq!(
            m.observe("a", true, "q2", T0 + 30 * S),
            vec![Effect::Update("a".into())]
        );
    }

    #[test]
    fn stopping_to_wait_deletes_after_60s() {
        let mut m = m();
        m.observe("a", true, "q1", T0);
        post(&mut m, "a", T0 + 15 * S);
        m.observe("a", false, "q1", T0 + 100 * S);
        assert!(m.tick(T0 + 159 * S, &none()).is_empty());
        assert_eq!(m.next_deadline(), Some(T0 + 160 * S));
        assert_eq!(
            m.tick(T0 + 160 * S, &none()),
            vec![Effect::Delete("a".into())]
        );
        assert!(m.entry("a").is_none());
    }

    #[test]
    fn waiting_again_within_60s_keeps_the_card() {
        let mut m = m();
        m.observe("a", true, "q1", T0);
        post(&mut m, "a", T0 + 15 * S);
        m.observe("a", false, "q1", T0 + 100 * S);
        assert_eq!(
            m.observe("a", true, "q2", T0 + 130 * S),
            vec![Effect::Update("a".into())]
        );
        assert!(m.tick(T0 + 200 * S, &none()).is_empty());
        assert!(m.has_card("a"));
        // Same question again: kept, not even edited.
        m.observe("a", false, "q2", T0 + 300 * S);
        assert!(m.observe("a", true, "q2", T0 + 310 * S).is_empty());
        assert!(m.has_card("a"));
    }

    #[test]
    fn answered_from_slack_deletes_at_once_and_stays_away_until_asked_anew() {
        let mut m = m();
        m.observe("a", true, "q1", T0);
        post(&mut m, "a", T0 + 15 * S);
        assert_eq!(m.answered("a"), vec![Effect::Delete("a".into())]);
        assert!(!m.has_card("a"));
        // The source still says blocked with the old question: no card.
        m.observe("a", true, "q1", T0 + 20 * S);
        assert!(m.tick(T0 + 60 * S, &none()).is_empty());
        // A new question: a new card after grace.
        m.observe("a", true, "q2", T0 + 100 * S);
        assert!(m.tick(T0 + 114 * S, &none()).is_empty());
        post(&mut m, "a", T0 + 115 * S);
    }

    #[test]
    fn dismiss_hides_until_a_new_signature() {
        let mut m = m();
        m.observe("a", true, "q1", T0);
        post(&mut m, "a", T0 + 15 * S);
        assert_eq!(m.dismissed("a"), vec![Effect::Delete("a".into())]);
        m.observe("a", false, "q1", T0 + 30 * S);
        m.observe("a", true, "q1", T0 + 40 * S);
        assert!(m.tick(T0 + 100 * S, &none()).is_empty());
        m.observe("a", true, "q3", T0 + 200 * S);
        post(&mut m, "a", T0 + 215 * S);
    }

    #[test]
    fn dismissing_a_pending_card_prevents_it() {
        let mut m = m();
        m.observe("a", true, "q1", T0);
        assert!(m.dismissed("a").is_empty());
        assert!(m.tick(T0 + 20 * S, &none()).is_empty());
    }

    #[test]
    fn reminder_reposts_once_after_remind_after() {
        let mut m = m();
        m.observe("a", true, "q1", T0 - 15 * S);
        post(&mut m, "a", T0);
        let r = T0 + 3 * 3600 * S;
        assert_eq!(m.next_deadline(), Some(r));
        assert!(m.tick(r - 1, &none()).is_empty());
        assert_eq!(m.tick(r, &none()), vec![Effect::Repost("a".into())]);
        assert_eq!(m.next_deadline(), None);
        assert!(m.tick(r + 10 * 3600 * S, &none()).is_empty(), "only once");
        // A new question in the same card earns one more.
        m.observe("a", true, "q2", r + 20 * S);
        assert_eq!(m.next_deadline(), Some(r + 20 * S + 3 * 3600 * S));
    }

    #[test]
    fn reminders_off() {
        let mut m = Machine::new(Timing {
            grace_ms: 0,
            remind_after_ms: None,
            escalate_after_ms: None,
        });
        m.observe("a", true, "q1", T0);
        post(&mut m, "a", T0);
        assert_eq!(m.next_deadline(), None);
    }

    #[test]
    fn reminders_wait_for_quiet_hours_and_presence() {
        let mut m = m();
        m.observe("a", true, "q1", T0 - 15 * S);
        post(&mut m, "a", T0);
        let r = T0 + 3 * 3600 * S;
        let quiet = Inputs {
            quiet_until: Some(r + 3600 * S),
            ..Inputs::default()
        };
        assert!(m.tick(r, &quiet).is_empty());
        assert_eq!(m.next_deadline(), Some(r + 3600 * S));
        let here = Inputs {
            present: ["a".to_string()].into(),
            ..Inputs::default()
        };
        assert!(m.tick(r + 3600 * S, &here).is_empty());
        assert_eq!(
            m.tick(r + 3600 * S + 30 * S, &none()),
            vec![Effect::Repost("a".into())]
        );
    }

    #[test]
    fn quiet_hours_queue_new_cards_until_they_end() {
        let mut m = m();
        m.observe("a", true, "q1", T0);
        m.observe("b", true, "q1", T0 + S);
        let end = T0 + 8 * 3600 * S;
        let quiet = Inputs {
            quiet_until: Some(end),
            ..Inputs::default()
        };
        assert!(m.tick(T0 + 20 * S, &quiet).is_empty());
        assert_eq!(m.next_deadline(), Some(end));
        // Edits while queued are just remembered.
        m.observe("a", true, "q2", T0 + 3600 * S);
        let posts = m.tick(end, &none());
        assert_eq!(
            posts,
            vec![Effect::Post("a".into()), Effect::Post("b".into())]
        );
    }

    #[test]
    fn cards_already_up_are_still_edited_in_quiet_hours() {
        let mut m = m();
        m.observe("a", true, "q1", T0);
        post(&mut m, "a", T0 + 15 * S);
        assert_eq!(
            m.observe("a", true, "q2", T0 + 20 * S),
            vec![Effect::Update("a".into())]
        );
    }

    #[test]
    fn removed_session_deletes_its_card() {
        let mut m = m();
        m.observe("a", true, "q1", T0);
        post(&mut m, "a", T0 + 15 * S);
        assert_eq!(m.removed("a"), vec![Effect::Delete("a".into())]);
        assert!(m.removed("a").is_empty());
        m.observe("b", true, "q1", T0);
        assert!(m.removed("b").is_empty(), "pending: nothing to delete");
    }

    #[test]
    fn a_failed_post_is_retried() {
        let mut m = m();
        m.observe("a", true, "q1", T0);
        assert_eq!(m.tick(T0 + 15 * S, &none()), vec![Effect::Post("a".into())]);
        assert_eq!(m.next_deadline(), None, "no double post while posting");
        m.post_failed("a", T0 + 16 * S);
        assert_eq!(m.next_deadline(), Some(T0 + 46 * S));
        post(&mut m, "a", T0 + 46 * S);
    }

    #[test]
    fn a_card_posted_after_the_wait_ended_is_reported_stale() {
        let mut m = m();
        m.observe("a", true, "q1", T0);
        assert_eq!(m.tick(T0 + 15 * S, &none()), vec![Effect::Post("a".into())]);
        m.observe("a", false, "q1", T0 + 16 * S);
        assert!(!m.posted_ok("a", T0 + 17 * S));
    }

    #[test]
    fn restored_cards_resume() {
        let mut m = m();
        m.restore("a", "q1", T0, Some(T0 + 10 * S));
        assert!(m.has_card("a"));
        assert!(m.observe("a", true, "q1", T0 + S).is_empty());
        assert_eq!(
            m.tick(T0 + 10 * S, &none()),
            vec![Effect::Repost("a".into())]
        );
    }

    #[test]
    fn wait_since_tracks_the_current_wait() {
        let mut m = m();
        m.observe("a", true, "q1", T0);
        post(&mut m, "a", T0 + 15 * S);
        assert_eq!(m.entry("a").unwrap().wait_since, T0);
        m.observe("a", false, "q1", T0 + 20 * S);
        m.observe("a", true, "q1", T0 + 30 * S);
        assert_eq!(m.entry("a").unwrap().wait_since, T0 + 30 * S);
    }

    fn app() -> Inputs {
        Inputs {
            app_covers: true,
            ..Inputs::default()
        }
    }

    #[test]
    fn the_app_covers_it_no_card_then_one_escalation_after_15m() {
        let mut m = m();
        m.observe("a", true, "q1", T0);
        assert!(m.needs_app(T0 + 15 * S));
        assert!(m.tick(T0 + 15 * S, &app()).is_empty(), "deferred, no card");
        assert!(!m.has_card("a") && !m.needs_app(T0 + 16 * S));
        let at = T0 + 15 * 60 * S;
        assert_eq!(m.next_deadline(), Some(at));
        assert!(m.tick(at - 1, &app()).is_empty());
        assert_eq!(m.needs_presence(at), vec!["a".to_string()]);
        // Escalation ignores the app: it is the point.
        assert_eq!(m.tick(at, &app()), vec![Effect::Post("a".into())]);
        assert!(m.posted_ok("a", at));
        assert!(m.has_card("a"));
        assert_eq!(m.next_deadline(), None, "no reminder after an escalation");
        assert!(m.tick(at + 10 * 3600 * S, &app()).is_empty(), "never again");
        // A new question in the escalated card edits it but earns no reminder.
        assert_eq!(
            m.observe("a", true, "q2", at + 60 * S),
            vec![Effect::Update("a".into())]
        );
        assert_eq!(m.next_deadline(), None);
    }

    #[test]
    fn an_escalation_is_cancelled_when_the_session_stops_waiting() {
        let mut m = m();
        m.observe("a", true, "q1", T0);
        assert!(m.tick(T0 + 15 * S, &app()).is_empty());
        // Answered on the phone.
        assert!(m.observe("a", false, "q1", T0 + 5 * 60 * S).is_empty());
        assert!(m.entry("a").is_none());
        assert_eq!(m.next_deadline(), None);
        assert!(m.tick(T0 + 15 * 60 * S, &app()).is_empty());
        // Waiting again is a new wait: deferred again, with its own clock.
        m.observe("a", true, "q2", T0 + 20 * 60 * S);
        assert!(m.tick(T0 + 20 * 60 * S + 15 * S, &app()).is_empty());
        assert_eq!(m.next_deadline(), Some(T0 + 35 * 60 * S));
    }

    #[test]
    fn escalation_off_defers_for_good() {
        let mut m = Machine::new(Timing {
            grace_ms: 15 * S,
            remind_after_ms: Some(3 * 3600 * S),
            escalate_after_ms: None,
        });
        m.observe("a", true, "q1", T0);
        assert!(m.tick(T0 + 15 * S, &app()).is_empty());
        assert_eq!(m.next_deadline(), None);
        assert!(m.tick(T0 + 48 * 3600 * S, &none()).is_empty());
        assert!(!m.has_card("a"));
    }

    #[test]
    fn without_the_app_the_card_posts_as_before() {
        let mut m = m();
        m.observe("a", true, "q1", T0);
        assert_eq!(m.tick(T0 + 15 * S, &none()), vec![Effect::Post("a".into())]);
    }

    #[test]
    fn an_escalation_waits_for_quiet_hours_and_presence_and_retries_a_failed_post() {
        let mut m = m();
        m.observe("a", true, "q1", T0);
        m.tick(T0 + 15 * S, &app());
        let at = T0 + 15 * 60 * S;
        let quiet = Inputs {
            quiet_until: Some(at + 3600 * S),
            app_covers: true,
            ..Inputs::default()
        };
        assert!(m.tick(at, &quiet).is_empty());
        assert_eq!(m.next_deadline(), Some(at + 3600 * S));
        let here = Inputs {
            present: ["a".to_string()].into(),
            app_covers: true,
            ..Inputs::default()
        };
        assert!(m.tick(at + 3600 * S, &here).is_empty());
        let t = at + 3600 * S + 30 * S;
        assert_eq!(m.tick(t, &app()), vec![Effect::Post("a".into())]);
        // Slack is down: retried later as a card, not deferred again.
        m.post_failed("a", t);
        assert!(!m.needs_app(t + 30 * S));
        assert_eq!(m.tick(t + 30 * S, &app()), vec![Effect::Post("a".into())]);
    }

    #[test]
    fn a_new_question_while_deferred_keeps_the_wait_clock() {
        let mut m = m();
        m.observe("a", true, "q1", T0);
        m.tick(T0 + 15 * S, &app());
        assert!(m.observe("a", true, "q2", T0 + 60 * S).is_empty());
        assert_eq!(m.entry("a").unwrap().sig, "q2");
        assert_eq!(m.next_deadline(), Some(T0 + 15 * 60 * S));
    }

    #[test]
    fn dismissing_a_deferred_session_quiets_it() {
        let mut m = m();
        m.observe("a", true, "q1", T0);
        m.tick(T0 + 15 * S, &app());
        assert!(m.dismissed("a").is_empty());
        assert!(m.tick(T0 + 15 * 60 * S, &none()).is_empty());
    }
}
