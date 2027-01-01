//! The owner's answer to what a session asked in its last message: a message of theirs that goes to
//! that session while it waits right there, or nowhere. This is a way of its own: nothing here queues
//! words for a session or starts one, and everything is looked at again before each request to
//! Claude Code's background service. What is left is the time of that one request.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context;
use tokio::time::Instant;

use super::at_prompt::{Guard, Rests};
use super::last;
use super::reply::Once;
use super::ClaudeCli;

/// Why nothing was said, or not surely.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum No {
    /// The session does not run, or nobody can say that it does.
    Stopped,
    /// It is at something: that passes.
    Busy,
    /// Its last message is another one, or something came in since.
    Over,
    /// The answer doesn't fit that message, for this reason.
    Unfit(&'static str),
    /// The background service took nothing, for this reason.
    Refused(String),
    /// The session may have it.
    Unsure,
}

/// The session's last message as it is held against an answer.
pub type Fits<'a> = &'a (dyn Fn(&last::Last) -> Result<(), &'static str> + Send + Sync);

/// How often a session that takes no reply yet is asked again.
const TRIES: u32 = 10;
const EVERY: Duration = Duration::from_millis(200);

/// What is seen of a session right before words go to it.
struct Seen {
    rests: Rests,
    last: std::io::Result<Option<last::Last>>,
}

impl Seen {
    /// The last message, where that is the one with this `id` and nothing came after it.
    fn last_is(self, id: &str) -> Result<last::Last, No> {
        let last = self.last.map_err(|_| No::Unfit("nobody can read it"))?;
        last.filter(|l| l.id == id && !l.over).ok_or(No::Over)
    }
}

async fn seen(guard: &Guard) -> Result<Seen, No> {
    let g = guard.clone();
    let look = move || {
        let state = super::peek::read_state(&g.config_dir, &g.job_id);
        let path = super::peek::transcript_path(&g.config_dir, &g.session_id, state.as_ref());
        let rests = g.rests(path.as_deref());
        // Last: what reaches a session is in its transcript at once, before its status says so.
        let last = path.map_or(Ok(None), |p| last::read(&p));
        Seen { rests, last }
    };
    let seen = tokio::task::spawn_blocking(look).await;
    seen.map_err(|_| No::Busy)
}

impl ClaudeCli {
    /// Say `text` to the session `session_id` as its user's next message, by `until`, while its last
    /// message is the one with this `id`, which `fits`, and it waits for its user. `held`: something
    /// of it waits for an answer that only its hooks know of.
    pub(crate) async fn say(
        &self,
        session_id: &str,
        (id, text): (&str, &str),
        fits: Fits<'_>,
        held: &(dyn Fn() -> bool + Send + Sync),
        until: Instant,
    ) -> Result<(), No> {
        let key = self.canonical_id(session_id).await;
        let left = until.saturating_duration_since(Instant::now());
        // No reply, rewind or restart of pooltime's own beside it.
        let turn = super::lock::wait_for(&key, super::lock::WAIT.min(left)).await;
        let _turn = turn.map_err(|_| No::Busy)?;
        let (dir, sid) = (self.resolved_config_dir(), session_id.to_owned());
        let job = tokio::task::spawn_blocking(move || super::peek::job_for_session(&dir, &sid));
        let job_id = job.await.ok().flatten().ok_or(No::Stopped)?;
        let guard = Guard {
            config_dir: self.resolved_config_dir(),
            session_id: session_id.to_owned(),
            job_id,
        };
        let last = seen(&guard).await?.last_is(id)?;
        fits(&last).map_err(No::Unfit)?;
        let mut tries = 0;
        loop {
            // First: what follows is the last look before the words go.
            self.runs(&guard).await?;
            let seen = seen(&guard).await?;
            let rests = seen.rests;
            if seen.last_is(id)? != last {
                return Err(No::Over);
            }
            if rests == Rests::Gone {
                return Err(No::Stopped);
            }
            let ids = [session_id, &*key];
            let moved = super::lock::refuse_reply_if_stopped(&ids).is_err();
            // A reply that went after the message, and doesn't show yet.
            let told = super::model::replied_since(&ids, last.at);
            let restarts = super::lock::is_restarting(&key);
            if rests != Rests::Yes || moved || told || restarts || held() {
                return Err(No::Busy);
            }
            match self.once(&guard.config_dir, &guard.job_id, text).await {
                Once::Sent => {
                    super::model::note_reply(&key);
                    return Ok(());
                }
                Once::Unsure => return Err(No::Unsure),
                Once::NotRunning => return Err(No::Stopped),
                Once::Refused(why) => return Err(No::Refused(why)),
                Once::NotYet => {}
            }
            tries += 1;
            if tries > TRIES || Instant::now() + EVERY >= until {
                return Err(No::Busy);
            }
            tokio::time::sleep(EVERY).await;
        }
    }

    /// When a message that `is` the one looked for came in after the message `id` of the session. Fails
    /// where nobody can tell.
    pub(crate) async fn heard(
        &self,
        session_id: &str,
        id: &str,
        is: impl Fn(&str) -> bool + Send + 'static,
    ) -> anyhow::Result<Option<u64>> {
        let (dir, sid, id) = (
            self.resolved_config_dir(),
            session_id.to_owned(),
            id.to_owned(),
        );
        tokio::task::spawn_blocking(move || {
            let job = super::peek::job_for_session(&dir, &sid);
            let state = job.and_then(|j| super::peek::read_state(&dir, &j));
            let path: Option<PathBuf> = super::peek::transcript_path(&dir, &sid, state.as_ref());
            let path = path.context("the session has no transcript here")?;
            Ok(last::heard(&path, &id, is)?)
        })
        .await?
    }
}
