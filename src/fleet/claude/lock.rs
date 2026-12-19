//! One lock per session on this machine. A rewind holds it from before it stops the session
//! until the background service has the restarted worker (or the restart ends), so a reply
//! cannot wake the job between the stop and the cut or restart it a second time, and a removal
//! cannot delete it midway. Replies, stops and removals take it briefly and wait their
//! turn; a rewind does not queue behind anything.
//!
//! A session being moved to another machine is marked ([`set_moving`]) for as long as its
//! source agent holds an unfinished move of it: stops, removals and rewinds are refused before
//! they take the lock, replies still go through.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use anyhow::{bail, Result};
use tokio::sync::OwnedMutexGuard;

/// How long a reply, stop or removal waits for a rewind of its session (and the restart that
/// ends it).
pub const WAIT: Duration = Duration::from_secs(30);

static LOCKS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Default::default);

/// Sessions being moved away from this machine, by session id: the machine they go to, and
/// whether the move has stopped them.
static MOVING: LazyLock<Mutex<HashMap<String, (String, bool)>>> = LazyLock::new(Default::default);

fn moving() -> std::sync::MutexGuard<'static, HashMap<String, (String, bool)>> {
    MOVING.lock().unwrap_or_else(|p| p.into_inner())
}

/// Mark `session_id` as being moved to machine `to` (not stopped yet: replies still go through).
pub fn set_moving(session_id: &str, to: &str) {
    moving().insert(session_id.to_owned(), (to.to_owned(), false));
}

/// The move of a marked `session_id` stopped it (or is about to): from now on replies are
/// refused too, since one would start it again here while it moves.
pub fn set_move_stopped(session_id: &str) {
    if let Some(m) = moving().get_mut(session_id) {
        m.1 = true;
    }
}

/// Refuse a reply to a session a move has stopped (by any of the ids given).
pub fn refuse_reply_if_stopped(ids: &[&str]) -> Result<()> {
    let m = moving();
    match ids.iter().find_map(|id| m.get(*id).filter(|(_, s)| *s)) {
        Some((to, _)) => {
            bail!("the session is stopped while it moves to {to}; reply once it runs there")
        }
        None => Ok(()),
    }
}

/// The move of `session_id` ended (or never started here).
pub fn clear_moving(session_id: &str) {
    moving().remove(session_id);
}

/// The machine `session_id` is being moved to, while it is.
pub fn moving_to(session_id: &str) -> Option<String> {
    moving().get(session_id).map(|(to, _)| to.clone())
}

/// Refuse a stop, removal or rewind of a session being moved (by any of the ids given).
pub fn refuse_if_moving(ids: &[&str]) -> Result<()> {
    match ids.iter().find_map(|id| moving_to(id)) {
        Some(to) => bail!("{}", moving_message(&to)),
        None => Ok(()),
    }
}

fn moving_message(to: &str) -> String {
    format!("the session is being moved to {to}")
}

fn lock_of(session_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut m = LOCKS.lock().unwrap_or_else(|p| p.into_inner());
    // Forget locks nobody holds or waits for.
    m.retain(|_, l| Arc::strong_count(l) > 1);
    m.entry(session_id.to_owned()).or_default().clone()
}

/// The session's lock, waiting up to [`WAIT`] for a rewind to finish.
pub async fn wait(session_id: &str) -> Result<OwnedMutexGuard<()>> {
    wait_for(session_id, WAIT).await
}

pub(super) async fn wait_for(session_id: &str, wait: Duration) -> Result<OwnedMutexGuard<()>> {
    match tokio::time::timeout(wait, lock_of(session_id).lock_owned()).await {
        Ok(g) => Ok(g),
        Err(_) => match moving_to(session_id) {
            Some(to) => bail!("{}", moving_message(&to)),
            None => bail!(
                "the session is being rewound (or restarted after a rewind); try again when \
                 that has finished"
            ),
        },
    }
}

/// The session's lock, now or not at all.
pub fn take(session_id: &str) -> Result<OwnedMutexGuard<()>> {
    match lock_of(session_id).try_lock_owned() {
        Ok(g) => Ok(g),
        Err(_) => match moving_to(session_id) {
            Some(to) => bail!("{}", moving_message(&to)),
            None => bail!(
                "the session is busy with another rewind or a reply being delivered; try again \
                 in a moment"
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_held_lock_refuses_a_rewind_and_makes_others_wait() {
        let g = take("lock-test").unwrap();
        assert!(take("lock-test").is_err());
        assert!(take("lock-test-other").is_ok());
        let waiter = tokio::spawn(async { wait("lock-test").await.map(drop) });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiter.is_finished());
        drop(g);
        waiter.await.unwrap().unwrap();
        assert!(take("lock-test").is_ok());
    }

    #[tokio::test]
    async fn a_waiter_gives_up_with_a_clear_message() {
        let _g = take("lock-test-slow").unwrap();
        let err = wait_for("lock-test-slow", Duration::from_millis(100))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("being rewound"), "{err}");
    }

    #[tokio::test]
    async fn a_moving_session_is_refused_and_named_in_lock_errors() {
        assert!(refuse_if_moving(&["lock-test-moving", "lock-test-moving-2"]).is_ok());
        set_moving("lock-test-moving-2", "mini-1");
        assert_eq!(moving_to("lock-test-moving-2").as_deref(), Some("mini-1"));
        let err = refuse_if_moving(&["lock-test-moving", "lock-test-moving-2"])
            .unwrap_err()
            .to_string();
        assert_eq!(err, "the session is being moved to mini-1");
        // A move driver holding the lock: the others are told why.
        let _g = take("lock-test-moving-2").unwrap();
        let err = take("lock-test-moving-2").unwrap_err().to_string();
        assert!(err.contains("being moved to mini-1"), "{err}");
        let err = wait_for("lock-test-moving-2", Duration::from_millis(50))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("being moved to mini-1"), "{err}");
        // Replies go through until the move stops it.
        assert!(refuse_reply_if_stopped(&["lock-test-moving-2"]).is_ok());
        set_move_stopped("lock-test-moving-2");
        let err = refuse_reply_if_stopped(&["x", "lock-test-moving-2"])
            .unwrap_err()
            .to_string();
        assert!(err.contains("stopped while it moves to mini-1"), "{err}");
        clear_moving("lock-test-moving-2");
        assert!(refuse_if_moving(&["lock-test-moving-2"]).is_ok());
        assert!(refuse_reply_if_stopped(&["lock-test-moving-2"]).is_ok());
        // Unmarked sessions are never flagged.
        set_move_stopped("lock-test-moving-3");
        assert!(refuse_reply_if_stopped(&["lock-test-moving-3"]).is_ok());
    }
}
