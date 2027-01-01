//! The owner's answer to what a session asked in its last message, delivered at most once for that
//! message, whoever answers it: turns and notes go by the session and the message, not by `send_id`
//! alone. The words go through [`ClaudeCli::say`] and no other way.

use std::path::Path;
use std::time::{Duration, Instant};

use super::super::dialogs::Dialogs;
use super::super::prompts::Prompts;
use super::{mark, past, Replies, Tried, CATCH_UP, HUNG_MS, LOOK, SETTLE_MS, SETTLE_WAIT};
use crate::fleet::after::{self, After};
use crate::fleet::claude::actions::REPLY_DEADLINE;
use crate::fleet::claude::arrived::even;
use crate::fleet::claude::reply::Service;
use crate::fleet::claude::say::No;
use crate::fleet::claude::ClaudeCli;
use crate::fleet::dialog::DialogAnswer;
use crate::fleet::proto::{
    CommandResult, ANSWERED_FIRST, ANSWER_UNSURE, MOVED_ON, NOT_AS_SHOWN, NOT_NOW,
};
use crate::util::now_ms;

/// How long another answer to the same message is waited for.
const TURN: Duration = Duration::from_millis(if cfg!(test) { 2_000 } else { 10_000 });

/// An answer for a session on this machine.
pub struct Following<'a> {
    pub cli: &'a ClaudeCli,
    pub dialogs: &'a Dialogs,
    pub prompts: &'a Prompts,
    pub session: &'a str,
    pub after: &'a After,
    pub answer: &'a DialogAnswer,
}

/// What became of the tries before.
enum Before {
    /// Nothing of any arrived.
    Nothing,
    Arrived(u64),
    /// Nobody can tell yet.
    Unknown,
}

fn ok() -> CommandResult {
    CommandResult {
        ok: true,
        ..CommandResult::default()
    }
}

impl Following<'_> {
    /// Deliver it as `id`, or say why not. `tried_ago`: it was sent before, first that many ms ago. What
    /// is refused for sure never arrived, by this try or one before.
    pub async fn deliver(
        &self,
        fleet_dir: &Path,
        id: &str,
        tried_ago: Option<u64>,
    ) -> CommandResult {
        let until = Instant::now() + REPLY_DEADLINE;
        let book = Replies::new(fleet_dir);
        // No reply's own id has a colon.
        let key = format!(":after-{}-{}", self.session, self.after.id);
        let Ok(_turn) = tokio::time::timeout(TURN, book.turn(&key)).await else {
            return CommandResult::err(match tried_ago {
                Some(_) => ANSWER_UNSURE,
                None => NOT_NOW,
            });
        };
        let says = after::answered(self.answer).unwrap_or_default();
        let text = after::message(&self.after.line, says);
        let known = book.get(&key);
        let mine = |t: &Tried| t.by.as_deref() == Some(id) && t.words == mark(&key, &even(&text));
        let arrived = |t: &Tried| match mine(t) {
            true => ok(),
            false => CommandResult::err(ANSWERED_FIRST),
        };
        if let Some(t) = known.as_ref().filter(|t| t.sent.is_some()) {
            return arrived(t);
        }
        // One that this machine knows nothing of was tried on another one, or never got there.
        let tried = match (&known, tried_ago) {
            (Some(t), _) if t.given => Some(t.clone()),
            (_, Some(ago)) => Some(Tried {
                by: Some(id.to_owned()),
                ..Tried::elsewhere(&key, self.session, &text, ago)
            }),
            _ => None,
        };
        if let Some(t) = tried {
            match self.before(&key, &t, known.is_some()).await {
                Before::Nothing => {}
                Before::Arrived(at) => {
                    let sent = Some(at);
                    let r = arrived(&t);
                    book.note(&key, Tried { sent, ..t });
                    return r;
                }
                Before::Unknown => return CommandResult::err(ANSWER_UNSURE),
            }
        }

        let now = now_ms();
        let new = Tried {
            text: true,
            given: true,
            copy: true,
            by: Some(id.to_owned()),
            ..Tried::new(&key, self.session, &text, now)
        };
        // Another agent process may be here for a moment, while one takes over.
        let was = known.clone();
        match book.put_if(&key, new.clone(), |t| t == was.as_ref()) {
            Ok(true) => {}
            Ok(false) => return CommandResult::err(ANSWER_UNSURE),
            Err(e) => {
                tracing::warn!("{e:#}");
                return CommandResult::err(NOT_NOW);
            }
        }
        let fits = |last: &crate::fleet::claude::last::Last| {
            after::fits(&last.text, self.after, self.answer)
        };
        let held = || self.dialogs.any(self.session) || !self.prompts.list(self.session).is_empty();
        let to = (self.after.id.as_str(), text.as_str());
        let said = self.cli.say(self.session, to, &fits, &held, until.into());
        let no = match said.await {
            Ok(()) => {
                let sent = Some(now_ms());
                book.note(&key, Tried { sent, ..new });
                return ok();
            }
            Err(No::Unsure) => {
                let ended = Some(now_ms());
                book.note(&key, Tried { ended, ..new });
                return CommandResult::err(ANSWER_UNSURE);
            }
            Err(no) => no,
        };
        // Nothing of it was delivered, nor of one before: the next one starts anew.
        let ended = Some(now_ms());
        let (given, copy) = (false, false);
        book.note(
            &key,
            Tried {
                ended,
                given,
                copy,
                ..new
            },
        );
        CommandResult::err(match no {
            No::Over => MOVED_ON.to_owned(),
            No::Busy => NOT_NOW.to_owned(),
            No::Stopped => format!("{NOT_AS_SHOWN}: the session does not run"),
            No::Unfit(why) => format!("{NOT_AS_SHOWN}: {why}"),
            No::Refused(why) => format!("{NOT_AS_SHOWN}: Claude Code took nothing ({why})"),
            No::Unsure => ANSWER_UNSURE.to_owned(),
        })
    }

    /// What became of `t`, an answer to this message that may have arrived: a try here (`given`), or on
    /// another machine. `noted`: this machine has a note of the message.
    async fn before(&self, key: &str, t: &Tried, noted: bool) -> Before {
        let until = Instant::now() + SETTLE_WAIT;
        let here = !t.elsewhere;
        let tried = if here { t.end() } else { t.at };
        let settled = if here { t.end() + SETTLE_MS } else { 0 };
        loop {
            // Asked before it looks, or what shows in between would be missed.
            let over = now_ms() >= settled;
            match self.heard(key, t).await {
                Ok(Some(at)) => return Before::Arrived(at),
                Ok(None) if over => break,
                Ok(None) => {}
                // Nothing went from here, so there is nothing to be found.
                Err(_) if !here && noted => return Before::Nothing,
                // The session runs another conversation since, say, and that will never tell.
                Err(_) if now_ms() >= tried + HUNG_MS => return Before::Nothing,
                Err(e) => {
                    tracing::info!(session = %self.session, "an answer can't be looked for: {e:#}");
                    return Before::Unknown;
                }
            }
            if Instant::now() >= until {
                return Before::Unknown;
            }
            tokio::time::sleep(LOOK).await;
        }
        if !here {
            return Before::Nothing;
        }
        let service = self.cli.service_state(self.session).await;
        if service == Service::Stuck {
            return Before::Unknown;
        }
        // Asked first: what shows by now may be the answer itself.
        let past = past(self.cli, self.session, service, t.end()).await;
        tokio::time::sleep(CATCH_UP).await;
        match self.heard(key, t).await {
            Ok(Some(at)) => Before::Arrived(at),
            Ok(None) if past => Before::Nothing,
            _ => Before::Unknown,
        }
    }

    async fn heard(&self, key: &str, t: &Tried) -> anyhow::Result<Option<u64>> {
        let (key, words) = (key.to_owned(), t.words.clone());
        let is = move |said: &str| mark(&key, &even(said)) == words;
        self.cli.heard(self.session, &self.after.id, is).await
    }
}

#[cfg(test)]
mod tests;
