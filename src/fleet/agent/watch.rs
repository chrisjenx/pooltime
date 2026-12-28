//! Wakes the report loop as soon as Claude Code changes what a report shows (a session's name,
//! colour, state, order, board or pins), instead of on the next tick, the way `claude agents` follows
//! its own files.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::Notify;

/// Watch `<config>/jobs` and call `wake` on each change to a session's `state.json` or
/// `stateOrder`, its board, the pins, or a session folder coming or going. `None` while the folder doesn't
/// exist yet (no session has run) or can't be watched; the report loop's tick still runs.
pub fn start(jobs: &Path, wake: Arc<Notify>) -> Option<RecommendedWatcher> {
    if !jobs.is_dir() {
        return None;
    }
    let root = jobs.to_path_buf();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if res.is_ok_and(|e| e.paths.iter().any(|p| relevant(&root, p))) {
            wake.notify_one();
        }
    })
    .map_err(|e| tracing::warn!("can't watch the session files: {e}"))
    .ok()?;
    watcher
        .watch(jobs, RecursiveMode::Recursive)
        .map_err(|e| tracing::warn!("can't watch {}: {e}", jobs.display()))
        .ok()?;
    Some(watcher)
}

/// Whether a change at `path` can change a report: `<jobs>/<id>` itself, its `state.json`,
/// `stateOrder` or board (`tmp/board.json`), or `<jobs>/pins.json`. Transcripts and other
/// temporary files are ignored, since they change all the time while a session works.
fn relevant(jobs: &Path, path: &Path) -> bool {
    // FSEvents reports `/private/var/...` for `/var/...`; compare from `jobs/` on.
    let rel: PathBuf = match path.strip_prefix(jobs) {
        Ok(r) => r.to_path_buf(),
        Err(_) => match path
            .to_string_lossy()
            .rfind("/jobs/")
            .map(|i| PathBuf::from(&path.to_string_lossy()[i + 6..]))
        {
            Some(r) => r,
            None => return false,
        },
    };
    let parts: Vec<_> = rel.components().map(|c| c.as_os_str()).collect();
    match parts.as_slice() {
        [one] => *one == "pins.json" || !one.to_string_lossy().contains('.'),
        [_, file] => *file == "state.json" || *file == "stateOrder",
        [_, tmp, file] => *tmp == "tmp" && *file == crate::fleet::claude::board::FILE,
        _ => false,
    }
}

/// Watch a profile's `<config>/sessions` (peers on) and call `wake` when a session's
/// `<pid>.json` changes (a rename or status change a peer report shows). `None` while the
/// folder doesn't exist yet or can't be watched.
pub fn start_sessions(sessions: &Path, wake: Arc<Notify>) -> Option<RecommendedWatcher> {
    if !sessions.is_dir() {
        return None;
    }
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if res.is_ok_and(|e| e.paths.iter().any(|p| session_entry(p))) {
            wake.notify_one();
        }
    })
    .map_err(|e| tracing::warn!("can't watch the session entries: {e}"))
    .ok()?;
    watcher
        .watch(sessions, RecursiveMode::NonRecursive)
        .map_err(|e| tracing::warn!("can't watch {}: {e}", sessions.display()))
        .ok()?;
    Some(watcher)
}

/// `<pid>.json` (not its key file or a temporary file).
fn session_entry(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_suffix(".json"))
        .is_some_and(|stem| !stem.is_empty() && stem.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_session_entries_count() {
        assert!(session_entry(Path::new("/c/sessions/4242.json")));
        for p in [
            "/c/sessions/4242.abc.key",
            "/c/sessions/4242.json.tmp",
            "/c/sessions/x.json",
            "/c/sessions/.json",
        ] {
            assert!(!session_entry(Path::new(p)), "{p}");
        }
    }

    #[tokio::test]
    async fn a_session_entry_change_wakes_the_loop() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let wake = Arc::new(Notify::new());
        let _w = start_sessions(&sessions, wake.clone()).expect("watching");
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        std::fs::write(sessions.join("4242.json"), "{}").unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), wake.notified())
            .await
            .expect("woken by the change");
    }

    #[test]
    fn only_report_changes_count() {
        let jobs = Path::new("/c/jobs");
        for p in [
            "/c/jobs/ab12cd34",
            "/c/jobs/ab12cd34/state.json",
            "/c/jobs/ab12cd34/stateOrder",
            "/c/jobs/ab12cd34/tmp/board.json",
            "/c/jobs/pins.json",
            "/private/c/jobs/ab12cd34/state.json",
        ] {
            assert!(relevant(jobs, Path::new(p)), "{p}");
        }
        for p in [
            "/c/jobs/ab12cd34/timeline.jsonl",
            "/c/jobs/ab12cd34/state.json.tmp.1",
            "/c/jobs/ab12cd34/tmp/x",
            "/c/jobs/ab12cd34/tmp/.board.json.tmp",
            "/c/jobs/ab12cd34/tmp/repo/board.json",
            "/c/jobs/ab12cd34/other/board.json",
            "/c/jobs/ab12cd34/board.json",
            "/c/jobs/pins.json.tmp",
            "/c/other/state.json",
        ] {
            assert!(!relevant(jobs, Path::new(p)), "{p}");
        }
    }

    #[tokio::test]
    async fn a_state_change_wakes_the_loop() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = dir.path().join("jobs");
        std::fs::create_dir_all(jobs.join("ab12cd34")).unwrap();
        let wake = Arc::new(Notify::new());
        let _w = start(&jobs, wake.clone()).expect("watching");
        // Let the watcher settle before the change it should see.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        std::fs::write(jobs.join("ab12cd34/state.json"), "{}").unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), wake.notified())
            .await
            .expect("woken by the change");
    }

    #[tokio::test]
    async fn a_replaced_board_wakes_the_loop() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = dir.path().join("jobs");
        let tmp = jobs.join("ab12cd34/tmp");
        std::fs::create_dir_all(&tmp).unwrap();
        let wake = Arc::new(Notify::new());
        let _w = start(&jobs, wake.clone()).expect("watching");
        // Let the watcher settle, and drop any wake for the folders just made: only the board's
        // counts.
        let quiet = std::time::Duration::from_millis(300);
        while tokio::time::timeout(quiet, wake.notified()).await.is_ok() {}
        crate::fsutil::atomic_write_relaxed(&tmp.join("board.json"), b"{}", 0o600).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), wake.notified())
            .await
            .expect("woken by the change");
    }
}
