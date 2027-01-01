//! What a session waits for that its assistant asks on the list: that stands there, once, and the session
//! doesn't ask for the owner beside it. Worked out from the list, never kept.
//!
//! Only what the assistant says a question stands for, as it was when it asked: what the session wrote in its
//! text, which Claude Code reads as a question, or the flag that its agent raised. What comes up after that
//! shows, a dialog and a permission prompt always do, and so does what is in doubt.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::Whole;
use crate::fleet::proto::{FlagSource, NeedsYou, SessionInfo};

/// The one need of a session that a question stands for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Need {
    pub session: String,
    /// What it waits with in its text ([`mark`]): its words are not the list's to keep.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The session was seen without that since: in the same words it is a new question.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub over: bool,
    /// When the flag was raised (Unix ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flag: Option<u64>,
}

/// What tells `line` from another one.
pub fn mark(line: &str) -> String {
    let d = Sha256::digest(line.as_bytes());
    d.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

impl Need {
    /// Whether it is `line`, which the session waits with now.
    pub fn is_text(&self, line: &str) -> bool {
        !self.over && self.text.as_ref().is_some_and(|t| *t == mark(line))
    }

    /// Whether it is `f`, which the session's agent raised.
    pub fn is_flag(&self, f: &NeedsYou) -> bool {
        f.source == FlagSource::Agent && self.flag == Some(f.since)
    }
}

/// A need that stands on a list, or stood there and was answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    /// The number of its question.
    pub n: u64,
    pub need: Need,
    /// When it was asked there, by the server's clock (Unix ms).
    pub at: u64,
}

impl Listed {
    /// Whether it is `line`, which the session waits with. `began`: when the server saw that begin, if it did.
    pub fn is_text(&self, line: &str, began: Option<u64>) -> bool {
        self.need.is_text(line) && began.is_none_or(|b| b <= self.at)
    }
}

impl Whole {
    /// Whether the assistant of this list, of `profile` and `project`, may say that it asks for `s`: a session
    /// of its project, or one that it started or had on a request.
    pub fn asks_for(&self, profile: &str, project: &str, s: &SessionInfo) -> bool {
        let same = s.profile.as_deref() == Some(profile);
        let own = self.about.assistant.as_deref().is_some_and(|a| s.is(a));
        let had = || self.its_sessions().iter().any(|id| s.is(id));
        self.has_session(profile, project, s) || (same && !own && had())
    }

    /// The needs of `s` that stand on this list. One that was taken back says nothing of the need.
    pub fn listed<'a>(&'a self, s: &'a SessionInfo) -> impl Iterator<Item = Listed> + 'a {
        let all = self
            .questions
            .iter()
            .filter(|(_, q)| q.settled_at.is_none());
        all.filter_map(move |(n, q)| {
            let need = q.need.clone().filter(|n| s.is(&n.session))?;
            Some(Listed {
                n: *n,
                need,
                at: q.at,
            })
        })
    }

    /// Whether the owner answered a question that stands for the flag raised at `since`.
    pub fn flag_answered(&self, since: u64) -> bool {
        let its = |n: &Need| n.flag == Some(since);
        let mut all = self.questions.values();
        all.any(|q| q.answer.is_some() && q.need.as_ref().is_some_and(its))
    }

    /// The session of question `n` was seen without the text that it stands for.
    pub fn went_on(&mut self, n: u64) {
        let q = self.questions.get_mut(&n);
        if let Some(need) = q.and_then(|q| q.need.as_mut()) {
            need.over = true;
        }
    }
}
