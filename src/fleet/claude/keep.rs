//! Keeps the process of a session that waits at a question dialog or a permission prompt.
//!
//! Claude Code ends the process of a session that did nothing for an hour, and with it the dialog, its
//! hook and every way to answer it. It means to leave one that waits for its user, but doesn't where
//! the session had finished a turn before (2.1.358, `docs/spikes.md`). A pinned session it leaves. So
//! one that has waited for [`AFTER`] is pinned here, and unpinned once it waits no more.
//!
//! Such a pin is pooltime's own: the file [`MARK`] in the job's folder says so, and nothing that is
//! reported shows it. Whoever pins the session meanwhile makes it theirs ([`theirs`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{jobfiles, pins, state};
use crate::fleet::proto::{SessionInfo, SessionStatus};

/// In the folder of a job that was pinned here, for as long as it waits.
const MARK: &str = "pooltime-kept";
/// How long a session waits before it is pinned: most are answered by then, and it is well before
/// Claude Code would end it.
const AFTER: Duration = Duration::from_secs(20 * 60);

/// Since when each session waits, as far as this agent saw it.
#[derive(Debug, Default)]
pub struct Kept {
    since: Mutex<HashMap<PathBuf, Instant>>,
}

fn mark(config_dir: &Path, job: &str) -> Option<PathBuf> {
    Some(jobfiles::job_path(config_dir, job)?.join(MARK))
}

/// Whether the pin of `job` is one of these.
fn ours(config_dir: &Path, job: &str) -> bool {
    mark(config_dir, job).is_some_and(|m| m.exists())
}

/// The pinned jobs in their order, without those pinned here.
pub fn pinned_by_user(config_dir: &Path) -> Vec<String> {
    let mut all = pins::read(config_dir);
    all.retain(|job| !ours(config_dir, job));
    all
}

/// Its user pins or unpins `job`: what is there from now on is theirs. An unpinned one isn't pinned
/// again for the wait it is at.
pub fn theirs(config_dir: &Path, job: &str, pinned: bool) {
    if let Some(m) = mark(config_dir, job).filter(|_| pinned) {
        let _ = std::fs::remove_file(m);
    }
}

/// Whether the process of `s` stands at something that only its user can answer.
fn waits(s: &SessionInfo) -> bool {
    s.pid.is_some() && s.status == Some(SessionStatus::Waiting)
}

impl Kept {
    /// Pin those of `sessions`, all of the profile in `config_dir`, that have waited long enough, and
    /// unpin those that wait no more. Blocking.
    pub fn look<'a>(
        &self,
        config_dir: &Path,
        sessions: impl IntoIterator<Item = &'a SessionInfo>,
        now_ms: u64,
    ) {
        let mut since = self.since.lock().unwrap_or_else(|e| e.into_inner());
        for s in sessions {
            let Some(mark) = mark(config_dir, &s.job_id) else {
                continue;
            };
            if !waits(s) {
                since.remove(&mark);
                if mark.exists() {
                    self.unpin(config_dir, &s.job_id, &mark);
                }
                continue;
            }
            let seen = since.entry(mark.clone()).or_insert_with(Instant::now);
            // Its file is as old as the wait, or newer: it may have waited before this agent was there.
            let written = state::read(config_dir, &s.job_id).and_then(|j| j.updated_at);
            let written = written.map(|at| Duration::from_millis(now_ms.saturating_sub(at)));
            let long = seen.elapsed().max(written.unwrap_or_default()) >= AFTER;
            // With the mark and no pin its user took that away.
            if long && !mark.exists() && !pins::read(config_dir).contains(&s.job_id) {
                pin(config_dir, &s.job_id, &mark);
            }
        }
    }

    fn unpin(&self, config_dir: &Path, job: &str, mark: &Path) {
        // The mark goes last: a pin without it would pass for the user's.
        match pins::set(config_dir, job, false) {
            Ok(_) => {
                let _ = std::fs::remove_file(mark);
            }
            Err(e) => tracing::warn!(job, "a session kept for its question stays pinned: {e:#}"),
        }
    }
}

fn pin(config_dir: &Path, job: &str, mark: &Path) {
    let done = std::fs::write(mark, "")
        .map_err(anyhow::Error::from)
        .and_then(|()| pins::set(config_dir, job, true));
    match done {
        Ok(_) => tracing::info!(job, "keeping a session that waits for an answer: pinned"),
        Err(e) => {
            let _ = std::fs::remove_file(mark);
            tracing::warn!(
                job,
                "a session that waits for an answer can't be kept: {e:#}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: u64 = 1_800_000_000_000;

    struct Profile {
        dir: tempfile::TempDir,
        kept: Kept,
    }

    impl Profile {
        /// With the job `j1`, whose file was written `mins` ago.
        fn new(mins: u64) -> Profile {
            let dir = tempfile::tempdir().unwrap();
            let job = dir.path().join("jobs/j1");
            std::fs::create_dir_all(&job).unwrap();
            let at = time::OffsetDateTime::from_unix_timestamp((NOW / 1000 - mins * 60) as i64);
            let at = at.unwrap();
            let at = at.format(&time::format_description::well_known::Rfc3339);
            let v = json!({"sessionId": "s1", "updatedAt": at.unwrap()});
            std::fs::write(job.join("state.json"), v.to_string()).unwrap();
            let kept = Kept::default();
            Profile { dir, kept }
        }

        fn look(&self, status: Option<SessionStatus>) {
            let s = SessionInfo {
                job_id: "j1".into(),
                pid: status.map(|_| 7),
                status,
                ..SessionInfo::default()
            };
            self.kept.look(self.dir.path(), [&s], NOW);
        }

        /// The pins, and those of them that are reported.
        fn pins(&self) -> (Vec<String>, Vec<String>) {
            let dir = self.dir.path();
            (pins::read(dir), pinned_by_user(dir))
        }
    }

    const WAITS: Option<SessionStatus> = Some(SessionStatus::Waiting);
    const NONE: [&str; 0] = [];

    #[test]
    fn a_session_that_waits_is_pinned_for_as_long_as_it_does() {
        for then in [Some(SessionStatus::Busy), Some(SessionStatus::Idle), None] {
            let p = Profile::new(21);
            pins::set(p.dir.path(), "own", true).unwrap();
            for _ in 0..2 {
                p.look(WAITS);
                assert_eq!(
                    p.pins(),
                    (vec!["own".into(), "j1".into()], vec!["own".into()])
                );
            }
            p.look(then);
            assert_eq!(p.pins(), (vec!["own".into()], vec!["own".into()]));
            // The next wait.
            p.look(WAITS);
            assert_eq!(p.pins().0.len(), 2);
        }
    }

    #[test]
    fn one_that_waits_for_a_short_while_or_not_at_all_is_not() {
        let p = Profile::new(19);
        p.look(WAITS);
        assert_eq!(p.pins().0, NONE);
        let p = Profile::new(600);
        for s in [None, Some(SessionStatus::Idle), Some(SessionStatus::Busy)] {
            p.look(s);
            assert_eq!(p.pins().0, NONE);
        }
    }

    #[test]
    fn a_pin_of_its_users_stays_theirs() {
        let p = Profile::new(21);
        let dir = p.dir.path();
        // Pinned before the wait.
        pins::set(dir, "j1", true).unwrap();
        p.look(WAITS);
        p.look(None);
        assert_eq!(p.pins().1, ["j1"]);
        // Pinned from a view while it waits.
        pins::set(dir, "j1", false).unwrap();
        p.look(WAITS);
        assert_eq!(p.pins().1, NONE);
        theirs(dir, "j1", true);
        assert_eq!(p.pins().1, ["j1"]);
        p.look(None);
        assert_eq!(p.pins().1, ["j1"]);
    }

    #[test]
    fn one_that_its_user_unpins_is_not_pinned_again_for_that_wait() {
        let p = Profile::new(21);
        p.look(WAITS);
        pins::set(p.dir.path(), "j1", false).unwrap();
        theirs(p.dir.path(), "j1", false);
        p.look(WAITS);
        assert_eq!(p.pins().0, NONE);
        p.look(Some(SessionStatus::Busy));
        p.look(WAITS);
        assert_eq!(p.pins().0, ["j1"]);
    }
}
