//! Keeps the process of a session that waits at a question dialog or a permission prompt.
//!
//! Claude Code ends the process of a session that did nothing for an hour, and with it the dialog, its
//! hook and every way to answer it. It means to leave one that waits for its user, and mostly does, but
//! not always (2.1.358, `docs/spikes.md`; when is not known). A pinned session it leaves. So one that has
//! waited for [`AFTER`] is pinned here, and unpinned once it waits no more.
//!
//! Such a pin is pooltime's own: the file [`MARK`] in the job's folder says so, and nothing that is
//! reported shows it. Whoever pins the session from a view meanwhile makes it theirs ([`set_by_user`]). In
//! Claude Code's own list they have to unpin it for that first: once that was seen here, the wait is left
//! alone, and a pin that comes after is theirs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::{jobfiles, pins, state};
use crate::fleet::proto::{SessionInfo, SessionStatus};

/// In the folder of a job that was pinned here, for as long as it waits.
const MARK: &str = "pooltime-kept";
/// What the mark says once the user took that pin away.
const TAKEN: &str = "unpinned by the user";
/// A pin and its mark are looked at and changed as one.
static EDIT: Mutex<()> = Mutex::new(());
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
    mark(config_dir, job).is_some_and(|m| is_ours(&m))
}

fn is_ours(mark: &Path) -> bool {
    std::fs::read_to_string(mark).is_ok_and(|said| said != TAKEN)
}

fn edit() -> MutexGuard<'static, ()> {
    EDIT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The pinned jobs in their order, without those pinned here.
pub fn pinned_by_user(config_dir: &Path) -> Vec<String> {
    let _one = edit();
    let mut all = pins::read(config_dir);
    all.retain(|job| !ours(config_dir, job));
    all
}

/// Its user pins or unpins `job`: a pin is theirs from now on.
pub fn set_by_user(config_dir: &Path, job: &str, pinned: bool) -> anyhow::Result<()> {
    let _one = edit();
    if let Some(m) = mark(config_dir, job).filter(|m| m.exists()) {
        std::fs::write(m, TAKEN)?;
    }
    pins::set(config_dir, job, pinned)?;
    Ok(())
}

/// Move the pinned `job` to position `to` of [`pinned_by_user`].
pub fn move_to(config_dir: &Path, job: &str, to: usize) -> anyhow::Result<bool> {
    let _one = edit();
    pins::move_to(config_dir, job, to, |other| ours(config_dir, other))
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
        let mut since = self.since.lock().unwrap_or_else(PoisonError::into_inner);
        for s in sessions {
            let Some(mark) = mark(config_dir, &s.job_id) else {
                continue;
            };
            let _one = edit();
            if !waits(s) {
                since.remove(&mark);
                if mark.exists() {
                    unpin(config_dir, &s.job_id, &mark);
                }
                continue;
            }
            // `None`: the file can't be read just now, which says nothing.
            let pinned = || pins::read_sure(config_dir).map(|all| all.contains(&s.job_id));
            if mark.exists() {
                if is_ours(&mark) && pinned() == Some(false) {
                    let _ = std::fs::write(&mark, TAKEN);
                }
                continue;
            }
            let seen = since.entry(mark.clone()).or_insert_with(Instant::now);
            // Its file is as old as the wait, or newer: it may have waited before this agent was there.
            let written = state::read(config_dir, &s.job_id).and_then(|j| j.updated_at);
            let written = written.map(|at| Duration::from_millis(now_ms.saturating_sub(at)));
            let long = seen.elapsed().max(written.unwrap_or_default()) >= AFTER;
            if long && pinned() == Some(false) {
                pin(config_dir, &s.job_id, &mark);
            }
        }
    }
}

/// Take the pin away if it is pooltime's, and the mark.
fn unpin(config_dir: &Path, job: &str, mark: &Path) {
    let done = match is_ours(mark) {
        true => pins::set_ours(config_dir, job, false).map(drop),
        false => Ok(()),
    };
    // The mark goes last: a pin without it would pass for the user's.
    match done {
        Ok(()) => drop(std::fs::remove_file(mark)),
        Err(e) => tracing::warn!(job, "a session kept for its question stays pinned: {e:#}"),
    }
}

fn pin(config_dir: &Path, job: &str, mark: &Path) {
    let done = std::fs::write(mark, "")
        .map_err(anyhow::Error::from)
        .and_then(|()| pins::set_ours(config_dir, job, true));
    match done {
        Ok(true) => tracing::info!(job, "keeping a session that waits for an answer: pinned"),
        // Its user was faster.
        Ok(false) => drop(std::fs::remove_file(mark)),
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
        set_by_user(dir, "j1", false).unwrap();
        p.look(WAITS);
        assert_eq!((p.pins().0.len(), p.pins().1.len()), (1, 0));
        set_by_user(dir, "j1", true).unwrap();
        assert_eq!(p.pins().1, ["j1"]);
        p.look(None);
        assert_eq!(p.pins().1, ["j1"]);
    }

    #[test]
    fn one_that_its_user_unpins_is_not_pinned_again_for_that_wait() {
        let p = Profile::new(21);
        p.look(WAITS);
        pins::set(p.dir.path(), "j1", false).unwrap();
        p.look(WAITS);
        assert_eq!(p.pins().0, NONE);
        p.look(Some(SessionStatus::Busy));
        p.look(WAITS);
        assert_eq!(p.pins().0, ["j1"]);
    }

    #[test]
    fn a_pin_list_that_cannot_be_read_changes_nothing() {
        let p = Profile::new(21);
        let file = p.dir.path().join("jobs/pins.json");
        p.look(WAITS);
        let good = std::fs::read(&file).unwrap();
        for bad in ["", "[\"j1", "{}"] {
            std::fs::write(&file, bad).unwrap();
            p.look(WAITS);
            std::fs::write(&file, &good).unwrap();
            assert_eq!(p.pins(), (vec!["j1".into()], vec![]), "{bad:?}");
        }
        p.look(None);
        assert_eq!(p.pins().0, NONE);
        // Not pinned on such a read either, but on the next.
        std::fs::write(&file, "[").unwrap();
        p.look(WAITS);
        assert_eq!(std::fs::read(&file).unwrap(), b"[");
        std::fs::write(&file, "[]").unwrap();
        p.look(WAITS);
        assert_eq!(p.pins().0, ["j1"]);
    }

    /// In Claude Code's own list, where it looked pinned to them already.
    #[test]
    fn one_that_its_user_unpins_and_pins_there_is_theirs() {
        let p = Profile::new(21);
        let dir = p.dir.path();
        p.look(WAITS);
        pins::set(dir, "j1", false).unwrap();
        p.look(WAITS);
        pins::set(dir, "j1", true).unwrap();
        for s in [WAITS, None, WAITS, None] {
            p.look(s);
            assert_eq!(p.pins(), (vec!["j1".into()], vec!["j1".into()]));
        }
    }

    #[test]
    fn a_pin_moves_among_those_that_are_shown() {
        let p = Profile::new(21);
        let dir = p.dir.path();
        pins::set(dir, "a", true).unwrap();
        p.look(WAITS);
        for own in ["b", "c"] {
            pins::set(dir, own, true).unwrap();
        }
        for (job, to, then) in [
            ("a", 1, "bac"),
            ("c", 0, "cba"),
            ("c", 9, "bac"),
            ("a", 1, "bac"),
        ] {
            move_to(dir, job, to).unwrap();
            assert_eq!(p.pins().1.concat(), then);
            assert_eq!(p.pins().0.len(), 4);
        }
    }
}
