//! The flags the owner dismisses ([`crate::fleet::proto::SessionInfo::needs_you`]): held for a few
//! seconds, as an answer in the Assistant is, so that a wrong one can be taken back, then sent.

use std::time::{Duration, Instant};

use super::app::{within, Action, App, GRACE};
use super::assistant::HOLD;
use super::ui::DISMISSED;
use crate::fleet::proto::{FleetSession, NeedsYou};

/// How long after it was due a dismissal waits for its session to be listed again.
const MISSING_FOR: Duration = Duration::from_secs(30);

/// A flag the owner dismissed.
pub(super) struct Dismissal {
    session_id: String,
    name: String,
    flag: NeedsYou,
    way: Way,
}

enum Way {
    /// It goes at `due`, or as soon as the project page it was dismissed on (`on_page`) is left.
    Held { due: Instant, on_page: bool },
    /// Sent then: the flag is off the list until the fleet says so too.
    Sent(Instant),
}

/// A dismissal on its way to the server, until that answers.
pub(super) struct Dismissing {
    session_id: String,
    name: String,
    flag: NeedsYou,
    /// Why the server refused it.
    refused: Option<String>,
}

/// Whether `a` and `b` are one flag, which may have come to block its session meanwhile.
pub(super) fn same_flag(a: &NeedsYou, b: &NeedsYou) -> bool {
    (a.source, &a.shell_id, a.since, &a.what) == (b.source, &b.shell_id, b.since, &b.what)
}

impl Dismissal {
    fn is_of(&self, session_id: &str, flag: &NeedsYou) -> bool {
        self.session_id == session_id && same_flag(&self.flag, flag)
    }

    fn due(&self) -> Option<Instant> {
        match self.way {
            Way::Held { due, .. } => Some(due),
            Way::Sent(_) => None,
        }
    }
}

impl App {
    /// When the dismissal of `flag` goes, while it is held.
    pub(super) fn flag_held(&self, session_id: &str, flag: &NeedsYou) -> Option<Instant> {
        let d = (self.dismissals.iter()).find(|d| d.is_of(session_id, flag))?;
        d.due()
    }

    /// The same for the flag `s` shows.
    pub(super) fn dismissed(&self, s: &FleetSession) -> Option<Instant> {
        self.flag_held(&s.info.session_id, s.info.needs_you.as_ref()?)
    }

    /// Dismiss `flag`: held first. `on_page`: on the open project page.
    pub(super) fn hold_flag(
        &mut self,
        session_id: &str,
        flag: &NeedsYou,
        on_page: bool,
        now: Instant,
    ) {
        self.take_flag_back(session_id, flag);
        let mut all = self.snap.sessions.iter();
        let s = all.find(|s| s.info.session_id == session_id);
        self.dismissals.push(Dismissal {
            session_id: session_id.to_owned(),
            name: s.map(|s| s.info.name.clone()).unwrap_or_default(),
            flag: flag.clone(),
            way: Way::Held {
                due: now + HOLD,
                on_page,
            },
        });
    }

    pub(super) fn take_flag_back(&mut self, session_id: &str, flag: &NeedsYou) {
        self.dismissals.retain(|d| !d.is_of(session_id, flag));
    }

    /// opt+d: dismiss the selected session's flag, or take that back.
    pub(super) fn toggle_dismissed(&mut self, now: Instant) {
        let Some(s) = self.selected_session() else {
            return;
        };
        let (id, name) = (s.info.session_id.clone(), s.info.name.clone());
        // Its row says where it is instead.
        let own_text = s.offline_since.is_some() || s.info.moving.is_some();
        let Some(flag) = s.info.needs_you.clone() else {
            let why = if super::model::needs_input(&s.info) {
                "is at a question"
            } else {
                "isn't waiting on you"
            };
            self.set_status(format!("{name} {why}: nothing to dismiss"), false, now);
            return;
        };
        if self.flag_held(&id, &flag).is_some() {
            self.take_flag_back(&id, &flag);
            self.drop_dismissed_note();
        } else {
            self.hold_flag(&id, &flag, false, now);
            if own_text {
                self.set_status(DISMISSED, false, now);
            }
        }
    }

    /// The status line says no more that a dismissal can be taken back.
    fn drop_dismissed_note(&mut self) {
        self.status.take_if(|s| s.text == DISMISSED);
    }

    /// What was held for the owner and goes now: their answers in the Assistant and the flags
    /// they dismissed. `all`: whatever is left of the hold (they quit, or open a session).
    /// Called on every turn of the view's loop. A dismissal whose session isn't listed waits for
    /// it a while ([`MISSING_FOR`]).
    pub fn held_due(&mut self, now: Instant, all: bool) -> Vec<Action> {
        let mut out = if all {
            self.assistant_flush(now)
        } else {
            self.assistant_tick(now)
        };
        let sessions = &self.snap.sessions;
        let listed = |d: &Dismissal| (sessions.iter()).any(|s| s.info.session_id == d.session_id);
        self.dismissals
            .retain(|d| listed(d) || d.due().is_none_or(|due| now < due + MISSING_FOR));
        let go: Vec<bool> = (self.dismissals.iter())
            .map(|d| match d.way {
                Way::Held { .. } if !listed(d) => false,
                Way::Held { due, on_page } => {
                    all || now >= due || (on_page && !self.page_shows(&d.session_id, &d.flag))
                }
                Way::Sent(_) => false,
            })
            .collect();
        let sent: Vec<(String, NeedsYou)> = (self.dismissals.iter_mut().zip(go))
            .filter(|(_, go)| *go)
            .map(|(d, _)| {
                d.way = Way::Sent(now);
                (d.session_id.clone(), d.flag.clone())
            })
            .collect();
        for (id, flag) in &sent {
            let all = self.snap.sessions.iter_mut();
            for s in all.filter(|s| s.info.session_id == *id) {
                out.push(Action::DismissFlag(s.clone()));
                s.info.needs_you = None;
                self.dismissing.push(Dismissing {
                    session_id: id.clone(),
                    name: s.info.name.clone(),
                    flag: flag.clone(),
                    refused: None,
                });
            }
            self.page_dismissed(id, flag);
        }
        if !sent.is_empty() {
            self.drop_dismissed_note();
            self.fix_selection();
        }
        out
    }

    /// What the server said of the dismissal of `session_id`'s flag that began at `since`:
    /// `error` when it refused.
    pub(super) fn dismiss_answered(
        &mut self,
        session_id: &str,
        since: Option<u64>,
        error: Option<String>,
        now: Instant,
    ) {
        let of = |d: &Dismissing| {
            d.session_id == session_id && Some(d.flag.since) == since && d.refused.is_none()
        };
        let at = self.dismissing.iter().position(of);
        let Some(why) = error else {
            at.map(|n| self.dismissing.remove(n));
            return;
        };
        if let Some(n) = at {
            self.dismissing[n].refused = Some(why.clone());
        }
        self.change_failed(session_id);
        self.set_status(format!("could not dismiss: {why}"), true, now);
    }

    /// The view closes: what was refused before was said in its status line.
    pub(super) fn flags_quit(&mut self) {
        self.dismissing.retain(|d| d.refused.is_none());
    }

    /// No dismissal is held, or waits for the fleet.
    pub(super) fn flags_settled(&self, now: Instant) -> bool {
        let sent = |d: &Dismissal| matches!(d.way, Way::Sent(at) if !within(Some(at), now, GRACE));
        self.dismissals.iter().all(sent) && self.dismissing.iter().all(|d| d.refused.is_some())
    }

    /// What to print after the view closed: a line for each dismissal the server did not confirm.
    pub(super) fn flags_unsent(&self) -> Vec<String> {
        let line = |name: &str, flag: &NeedsYou, why: &str| {
            let name = if name.is_empty() { "a session" } else { name };
            let l = format!(
                "pooltime: could not dismiss \"{}\" of {name}: {why}",
                flag.what
            );
            // Session text: nothing in it may reach the terminal as a control.
            l.chars().filter(|c| !c.is_control()).collect::<String>()
        };
        let held = self.dismissals.iter().filter(|d| d.due().is_some());
        (self.dismissing.iter())
            .map(|d| {
                let why = d.refused.as_deref();
                let why = why.unwrap_or("no answer from the fleet server");
                line(&d.name, &d.flag, why)
            })
            .chain(held.map(|d| line(&d.name, &d.flag, "its session isn't listed now")))
            .collect()
    }

    /// Follow a new snapshot: what is held goes with its flag (not with its session, which may be
    /// missing from one snapshot, unless the owner removed that), and one sent keeps its flag off
    /// the list until the fleet lists it no more or the grace runs out.
    pub(super) fn flags_seen(&mut self, now: Instant) {
        let (all, removed) = (&mut self.snap.sessions, &self.pending.removed);
        self.dismissals.retain(|d| {
            if removed.contains_key(&d.session_id) {
                return false;
            }
            let s = all.iter_mut().find(|s| s.info.session_id == d.session_id);
            let Some(s) = s else {
                return d.due().is_some();
            };
            let listed = (s.info.needs_you.as_ref()).is_some_and(|f| same_flag(f, &d.flag));
            match d.way {
                Way::Held { .. } => listed,
                Way::Sent(at) if listed && within(Some(at), now, GRACE) => {
                    s.info.needs_you = None;
                    true
                }
                Way::Sent(_) => false,
            }
        });
    }

    /// The fleet refused a change of `session_id`: a flag whose dismissal was sent is up again.
    pub(super) fn flag_refused(&mut self, session_id: &str) {
        let sent = |d: &Dismissal| d.session_id == session_id && d.due().is_none();
        let Some(n) = self.dismissals.iter().rposition(sent) else {
            return;
        };
        let flag = self.dismissals.remove(n).flag;
        let all = self.snap.sessions.iter_mut();
        for s in all.filter(|s| s.info.session_id == session_id) {
            s.info.needs_you.get_or_insert_with(|| flag.clone());
        }
    }
}
