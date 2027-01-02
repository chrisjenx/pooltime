//! Whether a session read the reply that woke it, and that reply once more when it surely didn't.
//!
//! Claude Code gives what is queued for a sleeping session to the process it starts. When that one ends
//! before it has read it, Claude Code starts another 10 s later, without it, and says so nowhere
//! (docs/spikes.md, 23 of the fleet's). Once anything newer went to the session it is never sent again: what
//! was said later may take it back. A move and a resume after a power cut look for that themselves.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

use super::arrived::{self, Since};
use super::at_prompt::{Guard, Rests};
use super::reply::{ForDialog, Once};
use super::{jobfiles, lock, peek, ClaudeCli};

/// How long a session may take to read it, and after its process crashed to have another one.
const WITHIN: Duration = Duration::from_secs(60);
const LOOK: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 500 });

/// What a session was started for.
#[derive(Clone, Debug)]
pub(super) struct Woke {
    pub session_id: String,
    /// Its lock key.
    pub key: String,
    pub job_id: String,
    /// All that was queued for it.
    pub text: String,
    /// When it was queued (Unix ms).
    pub since: u64,
}

/// The replies looked after: a number of each, and the ids its session goes by.
static LOOKED_AFTER: Mutex<Vec<(u64, [String; 2])>> = Mutex::new(Vec::new());
static NUMBER: AtomicU64 = AtomicU64::new(0);

/// A person's newer words go to the session with this id, or may have: no earlier reply is sent to it again.
pub(super) fn newer(id: &str) {
    let mut all = LOOKED_AFTER.lock().unwrap_or_else(PoisonError::into_inner);
    all.retain(|(_, ids)| !ids.iter().any(|i| i == id));
}

/// A reply's place in [`LOOKED_AFTER`], until dropped.
pub(super) struct Turn(u64);

impl Turn {
    /// Made while the reply has its session's lock, or a newer one could come before it.
    pub fn new(woke: &Woke) -> Turn {
        newer(&woke.key);
        let n = NUMBER.fetch_add(1, Ordering::Relaxed);
        let mut all = LOOKED_AFTER.lock().unwrap_or_else(PoisonError::into_inner);
        all.push((n, [woke.key.clone(), woke.session_id.clone()]));
        Turn(n)
    }

    fn over(&self) -> bool {
        let all = LOOKED_AFTER.lock().unwrap_or_else(PoisonError::into_inner);
        !all.iter().any(|(n, _)| *n == self.0)
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut all = LOOKED_AFTER.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|(n, _)| *n != self.0);
    }
}

/// What became of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fate {
    /// It is in the conversation, or its user stopped the session since.
    Over,
    /// It isn't, and somebody has said something else there since.
    Newer,
    /// The session's file says that it is stopped: since, or from before its start.
    Stopped,
    /// It isn't in the conversation, and the process that was given it crashed.
    Lost,
    /// It waits for the session's next start, or the conversation can't be read: it is not sent now.
    Unread,
    Unknown,
}

/// How sending it again went.
enum Again {
    Sent,
    /// Nothing of it went, and it may be tried again.
    NotYet,
    Never(&'static str),
}

const NEWER: &str = "something newer was said to the session";

impl ClaudeCli {
    /// See that the session gets it, off the reply's own path.
    pub(super) fn see_it_read(&self, woke: Woke, turn: Turn) {
        let cli = self.clone();
        tokio::spawn(async move { cli.read_or_again(&woke, &turn, WITHIN).await });
    }

    /// Wait until it was read, and send it once more if it is lost. Whether it was sent again.
    async fn read_or_again(&self, woke: &Woke, turn: &Turn, within: Duration) -> bool {
        let mut until = Instant::now() + super::actions::RESTART_TIMEOUT;
        while lock::is_starting(&woke.key) && Instant::now() < until {
            tokio::time::sleep(LOOK).await;
        }
        until = Instant::now() + within;
        // Right after a start the file can still tell of a crash before it, for some 0.1 s: one look is
        // no proof. Two are, and then the next process has nothing of it, whatever that does.
        let (mut crashed, mut lost) = (false, false);
        let mut why = "its session took nothing in time";
        while Instant::now() < until {
            if turn.over() {
                why = NEWER;
                break;
            }
            match self.fate(woke, lost).await {
                Fate::Over => return false,
                Fate::Stopped if lost => {
                    why = "the session was stopped";
                    break;
                }
                Fate::Newer => {
                    why = NEWER;
                    lost = true;
                    break;
                }
                Fate::Lost if crashed && !lost => {
                    lost = true;
                    until = Instant::now() + within;
                }
                Fate::Lost => crashed = true,
                Fate::Unread => {}
                Fate::Stopped | Fate::Unknown => crashed = false,
            }
            if lost && self.rests(woke).await {
                match self.again(woke, turn).await {
                    Again::Sent => {
                        tracing::warn!(session = %woke.session_id, "a session's process ended before it had read the reply that woke it: sent it again");
                        return true;
                    }
                    Again::NotYet => {}
                    Again::Never(w) => {
                        why = w;
                        break;
                    }
                }
            }
            tokio::time::sleep(LOOK).await;
        }
        if lost {
            tracing::warn!(session = %woke.session_id, "a reply was lost with the process it was given to, and is not sent again: {why}");
        }
        false
    }

    /// Send it into the process the session has, or nowhere. All is looked at anew with the session's
    /// lock, which every other reply of pooltime's takes: one that came first is seen.
    async fn again(&self, woke: &Woke, turn: &Turn) -> Again {
        let Ok(_lock) = lock::wait_for(&woke.key, lock::WAIT).await else {
            return Again::NotYet;
        };
        if lock::refuse_reply_if_stopped(&[&woke.session_id, &woke.key]).is_err() {
            return Again::Never("the session moves to another machine");
        }
        let dir = self.resolved_config_dir();
        let guard = self.guard_of(woke);
        let none = ForDialog {
            config_dir: dir.clone(),
            session_id: woke.session_id.clone(),
            job_id: woke.job_id.clone(),
            id: String::new(),
            or_nowhere: true,
        };
        if !none.open().await || !self.guard_clear(&guard).await || !self.rests(woke).await {
            return Again::NotYet;
        }
        // Last, right before it goes.
        match self.fate(woke, true).await {
            Fate::Over | Fate::Stopped => {
                return Again::Never("it was read, or the session stopped")
            }
            Fate::Newer => return Again::Never(NEWER),
            _ if turn.over() => return Again::Never(NEWER),
            Fate::Lost | Fate::Unread => return Again::NotYet,
            Fate::Unknown => {}
        }
        match self.once(&dir, &woke.job_id, &woke.text).await {
            Once::Sent => {
                super::model::note_reply(&woke.key);
                Again::Sent
            }
            Once::NotYet | Once::NotRunning => Again::NotYet,
            Once::Refused(_) => Again::Never("Claude Code refused it"),
            Once::Unsure => Again::Never("whether it arrived this time isn't known"),
        }
    }

    /// Whether the session has a process that runs its conversation and does nothing but what it left in
    /// the background.
    async fn rests(&self, woke: &Woke) -> bool {
        let guard = self.guard_of(woke);
        let look = move || {
            let state = peek::read_state(&guard.config_dir, &guard.job_id);
            let path = peek::transcript_path(&guard.config_dir, &guard.session_id, state.as_ref());
            guard.rests(path.as_deref()) == Rests::Yes
        };
        tokio::task::spawn_blocking(look).await.unwrap_or(false)
    }

    fn guard_of(&self, woke: &Woke) -> Guard {
        Guard {
            config_dir: self.resolved_config_dir(),
            session_id: woke.session_id.clone(),
            job_id: woke.job_id.clone(),
        }
    }

    /// `closely`: the conversation is read whatever the session's file says, not only after a crash.
    async fn fate(&self, woke: &Woke, closely: bool) -> Fate {
        let (dir, w) = (self.resolved_config_dir(), woke.clone());
        let looked = tokio::task::spawn_blocking(move || {
            // Before the conversation: what a process that ended had written is in it by then.
            let state = peek::read_state(&dir, &w.job_id);
            let of = |k: &str| state.as_ref().and_then(|s| s.get(k)?.as_str());
            let stopped = jobfiles::stopped_at(&dir, &w.job_id).is_some_and(|at| at >= w.since);
            if stopped {
                return Fate::Over;
            }
            // It waits for a start still.
            if of("queuedPrompt").is_some_and(|q| !q.is_empty()) {
                return Fate::Unread;
            }
            if of("state") == Some("stopped") {
                return Fate::Stopped;
            }
            let crashed = matches!(of("state"), Some("crashed" | "resuming"));
            if !crashed && !closely {
                return Fate::Unknown;
            }
            let path = peek::transcript_path(&dir, &w.session_id, state.as_ref());
            match path.map(|p| arrived::said_since(&p, &w.text, w.since)) {
                Some(Ok(Since::Its)) => Fate::Over,
                Some(Ok(Since::Other)) => Fate::Newer,
                Some(Ok(Since::Nothing)) if crashed => Fate::Lost,
                None | Some(Err(_)) => Fate::Unread,
                Some(Ok(Since::Nothing)) => Fate::Unknown,
            }
        });
        looked.await.unwrap_or(Fate::Unread)
    }
}

#[cfg(test)]
mod tests;
