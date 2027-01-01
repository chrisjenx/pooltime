//! What a session waits for that its assistant asks on the list: that stands there, once, and the session
//! doesn't ask for the owner beside it. Worked out from the list, never kept.
//!
//! Only what the session wrote in its text, which Claude Code reads as a question, and a flag that its agent
//! raised. A dialog and a permission prompt always show, and so does what is in doubt.

use super::{Question, Whole};
use crate::fleet::proto::{FlagSource, NeedsYou, SessionInfo};

/// Which needs of a session stand on a list ([`Whole::listed`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Listed {
    /// What it wrote is asked there now.
    open: bool,
    /// When the last of its questions that the owner answered was answered (Unix ms): what it wrote before
    /// that has its answer.
    answered: u64,
    /// When the assistant last asked what the session itself needs: a flag from before that is the same need.
    flag: u64,
}

impl Listed {
    /// Whether what it wrote at `at` is asked there, or was answered since.
    pub fn has_text(&self, at: Option<u64>) -> bool {
        self.open || at.is_some_and(|at| at <= self.answered)
    }

    /// Whether `f` is asked there, or was answered.
    pub fn has_flag(&self, f: &NeedsYou) -> bool {
        f.source == FlagSource::Agent && f.since <= self.flag
    }
}

impl Whole {
    /// What of the needs of `s` stands on this list: in a question that names it, or for its text in one about
    /// a request that it is or was on.
    pub fn listed(&self, s: &SessionInfo) -> Listed {
        let named = |q: &Question| q.session.as_deref().is_some_and(|id| s.is(id));
        // With another one on it, nobody can tell whose question it is.
        let on = |n: u64| {
            let who = self.requests.get(&n).map(|r| &r.who[..]);
            matches!(who, Some([w]) if s.is(&w.id))
        };
        let about = |q: &Question| q.request.is_some_and(on);
        let mut out = Listed::default();
        // One that was taken back says nothing of the need.
        for q in self.questions.values().filter(|q| q.settled_at.is_none()) {
            let named = named(q);
            if named {
                out.flag = out.flag.max(q.at);
            }
            if named || (q.session.is_none() && about(q)) {
                out.open |= q.open();
                out.answered = out.answered.max(q.answer.as_ref().map_or(0, |a| a.at));
            }
        }
        out
    }
}
