//! What a session last told its owner (Claude Code's `PushNotification`), for its row in every
//! view ([`SessionInfo::news`]): unseen until a view or the app says the owner saw it, then kept
//! until the session has something newer. The server's, keyed by session id (which a move keeps),
//! and kept in `fleet.db` beside the flags. The messages are never logged. What of it still goes
//! to a phone is [`super::push`]'s.
//!
//! [`SessionInfo::news`]: crate::fleet::proto::SessionInfo::news

use serde::{Deserialize, Serialize};

use super::push::gate;
use super::FleetState;
use crate::fleet::proto::SessionNews;

/// The most messages kept that the owner has not seen: the oldest go first.
const UNSEEN_MAX: usize = 100;

/// One thing told.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Line {
    /// Unix microseconds, never the same twice in a session.
    at: u64,
    text: String,
}

/// What a session told its owner, as far as a view shows it. No `Debug`: it is never logged.
#[derive(Clone, Serialize, Deserialize)]
pub struct Told {
    last: Line,
    /// Not seen yet, the oldest first; the last one is `last`.
    unseen: Vec<Line>,
    /// The session has said something newer: once seen, this goes.
    over: bool,
    /// Whether a turn, or work it started, ran when the session was last reported.
    busy: bool,
    /// Whether it waited for an answer then.
    asks: bool,
}

impl Told {
    /// `text` is told after what `old` has, by a session that `asks` its owner something or not.
    pub fn new(old: Option<&Told>, text: &str, asks: bool) -> Told {
        let at = gate::News::now();
        let last = Line {
            at: old.map_or(at, |o| at.max(o.last.at + 1)),
            text: text.to_owned(),
        };
        let mut unseen = old.map(|o| o.unseen.clone()).unwrap_or_default();
        unseen.retain(|l| l.text != last.text);
        unseen.push(last.clone());
        let extra = unseen.len().saturating_sub(UNSEEN_MAX);
        unseen.drain(..extra);
        Told {
            last,
            unseen,
            over: false,
            // Its own turn told it, whatever the last report says.
            busy: true,
            asks,
        }
    }

    pub fn at(&self) -> u64 {
        self.last.at
    }

    /// Whether the owner has still to see what was told at `at`.
    pub fn has_unseen(&self, at: u64) -> bool {
        self.unseen.iter().any(|l| l.at == at)
    }

    /// The owner saw what was told up to `at`. Whether that changes anything.
    pub fn see(&mut self, at: u64) -> bool {
        let before = self.unseen.len();
        self.unseen.retain(|l| l.at > at);
        self.unseen.len() != before
    }

    /// The session has something newer to show. Whether that changes anything.
    pub fn outdate(&mut self) -> bool {
        !std::mem::replace(&mut self.over, true)
    }

    /// The session was reported `busy` or not, asking its owner something or not, and with a
    /// text of its own or not. Its next prompt, its question and its result are newer than this.
    /// Whether anything changes.
    pub fn reported(&mut self, busy: bool, asks: bool, has_text: bool) -> bool {
        let prompt = busy && !self.busy && !self.asks;
        let result = !busy && self.busy && !asks && has_text;
        let question = asks && !self.asks;
        let changed = (busy, asks) != (self.busy, self.asks);
        (self.busy, self.asks) = (busy, asks);
        let outdated = (prompt || result || question) && self.outdate();
        changed || outdated
    }

    /// Nothing of it shows any more.
    pub fn is_done(&self) -> bool {
        self.over && self.unseen.is_empty()
    }

    /// As the views get it: all that is unseen as one, the newest first, or what was seen last.
    pub fn shown(&self) -> Option<SessionNews> {
        if self.is_done() {
            return None;
        }
        let text = match self.unseen.is_empty() {
            true => self.last.text.clone(),
            false => gate::joined(self.unseen.iter().rev().map(|l| l.text.as_str())),
        };
        Some(SessionNews {
            text,
            at: self.last.at,
            seen: self.unseen.is_empty(),
        })
    }
}

impl FleetState {
    /// `session_id` told its owner `text` (one line). When: what [`FleetState::see_news`] takes.
    pub(super) fn tell_news(&self, session_id: &str, text: &str) -> u64 {
        let at = self.registry().tell_news(session_id, text);
        self.keep_news();
        self.bump();
        at
    }

    /// The owner saw the news of `session_id` up to that of `at`: every view shows it so, and
    /// what of it waits to go to a phone doesn't go.
    pub async fn see_news(&self, session_id: &str, at: u64) {
        if self.registry().see_news(session_id, at) {
            self.keep_news();
            self.bump();
        }
        super::push::news_seen(self, session_id, at).await;
    }

    /// Write down what changed of the sessions' news.
    pub(super) fn keep_news(&self) {
        // Held from reading what changed to writing it, so an older state never goes last.
        let store = self.needs_you();
        let changed = self.registry().news_changed();
        let Some(store) = store.as_ref() else {
            return;
        };
        for (id, told) in changed {
            if let Err(e) = store.put_news(&id, told.as_ref()) {
                tracing::warn!("a session's news won't outlast a restart: {e:#}");
            }
        }
    }
}
