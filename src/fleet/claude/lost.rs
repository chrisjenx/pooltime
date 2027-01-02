//! Whether a session read the reply that woke it, and that reply once more when it surely didn't.
//!
//! Claude Code gives what is queued for a sleeping session to the process it starts. When that one ends
//! before it has read it, Claude Code starts another 10 s later, without it, and says so nowhere
//! (docs/spikes.md, 23 of the fleet's). A move and a resume after a power cut look for that themselves.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

use super::reply::REPLY_UNSURE;
use super::{arrived, jobfiles, lock, peek, ClaudeCli};
use crate::fleet::proto::SessionStatus;

/// How long a session may take to read it, and after its process crashed to have another one.
const WITHIN: Duration = Duration::from_secs(60);
const LOOK: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 500 });
/// Each look at a lost one lists the sessions.
const LOOK_LOST: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 2_000 });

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

/// One that is being looked after: its number, and what.
static LOOKED_AFTER: Mutex<Vec<(u64, Woke)>> = Mutex::new(Vec::new());
static NUMBER: AtomicU64 = AtomicU64::new(0);

/// [`LOOKED_AFTER`], until dropped.
struct Turn(u64);

impl Turn {
    /// What was queued behind an earlier one goes with it, so that one is not looked after any more.
    fn new(woke: &Woke) -> Turn {
        let n = NUMBER.fetch_add(1, Ordering::Relaxed);
        let mut all = LOOKED_AFTER.lock().unwrap_or_else(PoisonError::into_inner);
        let with = |w: &Woke| {
            let rest = woke.text.strip_prefix(&w.text);
            w.key == woke.key && rest.is_some_and(|r| r.is_empty() || r.starts_with('\n'))
        };
        all.retain(|(_, w)| !with(w));
        all.push((n, woke.clone()));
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
    /// The session's file says that it is stopped: since, or from before its start.
    Stopped,
    /// It isn't, and the process that was given it crashed.
    Lost,
    Unknown,
}

impl ClaudeCli {
    /// See that the session gets it, off the reply's own path.
    pub(super) fn see_it_read(&self, woke: Woke) {
        let (cli, turn) = (self.clone(), Turn::new(&woke));
        tokio::spawn(async move { cli.read_or_again(&woke, &turn, WITHIN).await });
    }

    /// Wait until it was read, and send it once more if it is lost. Whether it was sent again.
    async fn read_or_again(&self, woke: &Woke, turn: &Turn, within: Duration) -> bool {
        let mut until = Instant::now() + super::actions::RESTART_TIMEOUT;
        // Its start, and the crash before that one, say nothing of it.
        while lock::is_starting(&woke.key) && Instant::now() < until {
            tokio::time::sleep(LOOK).await;
        }
        until = Instant::now() + within;
        // Once it is: the next process has nothing of it, whatever that does.
        let mut lost = false;
        while Instant::now() < until && !turn.over() {
            match self.fate(woke).await {
                Fate::Over => return false,
                Fate::Stopped if lost => return false,
                Fate::Lost if !lost => {
                    lost = true;
                    until = Instant::now() + within;
                }
                Fate::Lost | Fate::Stopped | Fate::Unknown => {}
            }
            if lost && self.sits_idle(woke).await {
                // What the process before had written is there by now.
                if matches!(self.fate(woke).await, Fate::Over | Fate::Stopped) || turn.over() {
                    return false;
                }
                tracing::warn!(session = %woke.session_id, "a session's process ended before it had read the reply that woke it: sending it again");
                match self.reply_if_running(&woke.session_id, &woke.text).await {
                    Ok(()) => return true,
                    Err(e) => {
                        let e = format!("{e:#}");
                        tracing::warn!(session = %woke.session_id, "sending a lost reply again: {e}");
                        // Any other means that nothing of it was delivered.
                        if e.contains(REPLY_UNSURE) {
                            return true;
                        }
                    }
                }
            }
            tokio::time::sleep(if lost { LOOK_LOST } else { LOOK }).await;
        }
        if lost {
            tracing::warn!(session = %woke.session_id, "a reply was lost with the process it was given to");
        }
        false
    }

    async fn sits_idle(&self, woke: &Woke) -> bool {
        let row = self.session_row(&woke.session_id).await;
        row.is_ok_and(|(r, runs)| runs && r.status == Some(SessionStatus::Idle))
    }

    async fn fate(&self, woke: &Woke) -> Fate {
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
                return Fate::Unknown;
            }
            let path = peek::transcript_path(&dir, &w.session_id, state.as_ref());
            match path.map(|p| arrived::read_since(&p, &w.text, w.since)) {
                Some(Ok(true)) => Fate::Over,
                _ if of("state") == Some("stopped") => Fate::Stopped,
                Some(Ok(false)) if matches!(of("state"), Some("crashed" | "resuming")) => {
                    Fate::Lost
                }
                _ => Fate::Unknown,
            }
        });
        looked.await.unwrap_or(Fate::Unknown)
    }
}

#[cfg(test)]
mod tests;
