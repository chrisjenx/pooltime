//! Session lifecycle events that queue a cleanup pass for one session's folder at once, instead
//! of waiting for the scheduled pass and its idle limit: a finished session whose pull request
//! merged has been quiet for the settle time; a session was stopped; a session left the list
//! (removed). The pass for an event still applies every rule; it only skips the idle wait, and
//! only merged work goes (see [`super::run_event_pass`]).

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use super::live;
use crate::fleet::proto::{SessionInfo, SessionState};

/// Why a session's folder is looked at now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// Its pull request merged and it has been finished and quiet for the settle time.
    PrMerged,
    Stopped,
    /// It is no longer listed.
    Removed,
}

impl Cause {
    pub fn as_str(self) -> &'static str {
        match self {
            Cause::PrMerged => "pr-merged",
            Cause::Stopped => "stopped",
            Cause::Removed => "removed",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub session_id: String,
    pub cwd: PathBuf,
    pub cause: Cause,
    /// The merged pull request, when one is known.
    pub pr: Option<u64>,
}

#[derive(Clone, Debug)]
struct Seen {
    cwd: PathBuf,
    state: SessionState,
    pinned: bool,
    quiet_since: Option<SystemTime>,
    fired: bool,
}

/// What the last listings showed, to see changes in the next.
#[derive(Debug, Default)]
pub struct Events {
    seen: HashMap<String, Seen>,
}

fn merged_pr(s: &SessionInfo) -> Option<u64> {
    s.prs
        .iter()
        .find(|p| p.state == "merged")
        .map(|p| p.number)
        .or_else(|| {
            s.pr.as_ref()
                .filter(|p| p.state == "merged")
                .map(|p| p.number)
        })
}

fn finished(s: &SessionInfo) -> bool {
    matches!(
        s.state,
        SessionState::Done | SessionState::Failed | SessionState::Stopped
    ) && !live::active(s)
}

impl Events {
    /// Compare a listing with the last one. `complete` is false when some profile's listing
    /// failed: then a session missing from it is not taken as removed.
    pub fn observe(
        &mut self,
        sessions: &[SessionInfo],
        complete: bool,
        now: SystemTime,
        settle: Duration,
    ) -> Vec<Event> {
        let mut out = Vec::new();
        for s in sessions.iter().filter(|s| !s.cwd.is_empty()) {
            let cwd = PathBuf::from(&s.cwd);
            let active = live::active(s);
            let prev = self.seen.get(&s.session_id).cloned();
            let mut seen = prev.clone().unwrap_or(Seen {
                cwd: cwd.clone(),
                state: s.state,
                pinned: s.pinned,
                quiet_since: None,
                fired: false,
            });
            seen.cwd = cwd.clone();
            seen.pinned = s.pinned;
            if active {
                // Back at work: any settle starts again later.
                seen.quiet_since = None;
                seen.fired = false;
            } else if seen.quiet_since.is_none() {
                seen.quiet_since = Some(now);
            }
            if let Some(p) = &prev {
                if p.state != SessionState::Stopped && s.state == SessionState::Stopped && !s.pinned
                {
                    out.push(Event {
                        session_id: s.session_id.clone(),
                        cwd: cwd.clone(),
                        cause: Cause::Stopped,
                        pr: merged_pr(s),
                    });
                }
            }
            seen.state = s.state;
            if let (Some(pr), Some(q)) = (merged_pr(s), seen.quiet_since) {
                let settled = now.duration_since(q).unwrap_or(Duration::ZERO) >= settle;
                if settled && finished(s) && !s.pinned && !seen.fired {
                    seen.fired = true;
                    out.push(Event {
                        session_id: s.session_id.clone(),
                        cwd,
                        cause: Cause::PrMerged,
                        pr: Some(pr),
                    });
                }
            }
            self.seen.insert(s.session_id.clone(), seen);
        }
        if complete {
            let listed: std::collections::HashSet<&str> =
                sessions.iter().map(|s| s.session_id.as_str()).collect();
            let gone: Vec<String> = self
                .seen
                .keys()
                .filter(|id| !listed.contains(id.as_str()))
                .cloned()
                .collect();
            for id in gone {
                if let Some(s) = self.seen.remove(&id) {
                    if !s.pinned {
                        out.push(Event {
                            session_id: id,
                            cwd: s.cwd,
                            cause: Cause::Removed,
                            pr: None,
                        });
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::PrInfo;

    const MIN: Duration = Duration::from_secs(60);
    const SETTLE: Duration = Duration::from_secs(30 * 60);

    fn s(state: SessionState, merged: bool) -> SessionInfo {
        SessionInfo {
            session_id: "s1".into(),
            cwd: "/r/app/.wt/a".into(),
            state,
            prs: if merged {
                vec![PrInfo {
                    number: 12,
                    state: "merged".into(),
                    ..PrInfo::default()
                }]
            } else {
                vec![]
            },
            ..SessionInfo::default()
        }
    }

    #[test]
    fn a_merged_finished_session_fires_once_after_the_settle_time() {
        let mut e = Events::default();
        let t0 = SystemTime::now();
        assert!(e
            .observe(&[s(SessionState::Done, true)], true, t0, SETTLE)
            .is_empty());
        assert!(e
            .observe(&[s(SessionState::Done, true)], true, t0 + 29 * MIN, SETTLE)
            .is_empty());
        let ev = e.observe(&[s(SessionState::Done, true)], true, t0 + 31 * MIN, SETTLE);
        assert_eq!(ev.len(), 1);
        assert_eq!((ev[0].cause, ev[0].pr), (Cause::PrMerged, Some(12)));
        assert!(e
            .observe(&[s(SessionState::Done, true)], true, t0 + 60 * MIN, SETTLE)
            .is_empty());
    }

    #[test]
    fn going_back_to_work_cancels_the_settle_and_pinned_never_fires() {
        let mut e = Events::default();
        let t0 = SystemTime::now();
        e.observe(&[s(SessionState::Done, true)], true, t0, SETTLE);
        e.observe(
            &[s(SessionState::Working, true)],
            true,
            t0 + 20 * MIN,
            SETTLE,
        );
        assert!(e
            .observe(&[s(SessionState::Done, true)], true, t0 + 40 * MIN, SETTLE)
            .is_empty());
        assert_eq!(
            e.observe(&[s(SessionState::Done, true)], true, t0 + 71 * MIN, SETTLE)
                .len(),
            1
        );
        let mut e = Events::default();
        let mut p = s(SessionState::Done, true);
        p.pinned = true;
        e.observe(std::slice::from_ref(&p), true, t0, SETTLE);
        assert!(e.observe(&[p], true, t0 + 99 * MIN, SETTLE).is_empty());
        // Not merged: nothing.
        let mut e = Events::default();
        e.observe(&[s(SessionState::Done, false)], true, t0, SETTLE);
        assert!(e
            .observe(&[s(SessionState::Done, false)], true, t0 + 99 * MIN, SETTLE)
            .is_empty());
    }

    #[test]
    fn stop_and_removal_fire_but_not_from_an_incomplete_listing() {
        let mut e = Events::default();
        let t0 = SystemTime::now();
        e.observe(&[s(SessionState::Working, false)], true, t0, SETTLE);
        let ev = e.observe(&[s(SessionState::Stopped, false)], true, t0 + MIN, SETTLE);
        assert_eq!(ev[0].cause, Cause::Stopped);
        assert!(e.observe(&[], false, t0 + 2 * MIN, SETTLE).is_empty());
        let ev = e.observe(&[], true, t0 + 3 * MIN, SETTLE);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].cause, Cause::Removed);
        assert_eq!(ev[0].cwd, PathBuf::from("/r/app/.wt/a"));
        // First seen already stopped: no event.
        let mut e = Events::default();
        assert!(e
            .observe(&[s(SessionState::Stopped, false)], true, t0, SETTLE)
            .is_empty());
    }
}
