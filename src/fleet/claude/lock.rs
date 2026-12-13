//! One lock per session on this machine. A rewind holds it from before it stops the session
//! until the background service has the restarted worker (or the restart ends), so a reply
//! cannot wake the job between the stop and the cut or restart it a second time, and a removal
//! cannot delete it midway. Replies, stops and removals take it briefly and wait their
//! turn; a rewind does not queue behind anything.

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
        Err(_) => bail!(
            "the session is being rewound (or restarted after a rewind); try again when that \
             has finished"
        ),
    }
}

/// The session's lock, now or not at all.
pub fn take(session_id: &str) -> Result<OwnedMutexGuard<()>> {
    match lock_of(session_id).try_lock_owned() {
        Ok(g) => Ok(g),
        Err(_) => bail!(
            "the session is busy with another rewind or a reply being delivered; try again in a \
             moment"
        ),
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
}
