//! Commands that must not run twice (a dispatch starts a session, a reply sends a message),
//! remembered on disk by command id. The inbox drops a command handed out again while the agent
//! runs; this also covers one handed out again after the agent restarted, and one handed to a
//! second agent process on the same pooltime home: whoever claims the id first runs it.
//!
//! A claim names the claiming process. One whose process is gone (the agent stopped midway, say
//! during `claude --bg`), or that is older than [`RUNNING_MAX`] without an answer, is
//! [`Claim::Interrupted`]: it is not run again (it may have started a session) but answered with
//! an error, so the view is told instead of left to time out.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use crate::fleet::proto::CommandResult;

/// How long a command id is remembered. The server re-sends a command for a few polls at most,
/// and its ids never repeat across its restarts.
pub const KEEP: Duration = Duration::from_secs(24 * 3600);
/// How often a long-running agent forgets old ids.
const PRUNE_EVERY: Duration = Duration::from_secs(3600);
/// Longer than any start or reply takes (`claude --bg` is cut off after 20 s, a listing fallback
/// after 5 s more): a claim this old without an answer did not finish.
pub const RUNNING_MAX: Duration = Duration::from_secs(120);

pub struct Ledger {
    dir: PathBuf,
    pruned: Mutex<Option<Instant>>,
}

#[derive(Debug, PartialEq)]
pub enum Claim {
    /// First time: run it, then [`Ledger::record`] the result.
    Run,
    /// Already run here; this was its answer.
    Done(Box<CommandResult>),
    /// Claimed by another live agent process that has not finished it yet: it answers.
    Running,
    /// Claimed by a process that stopped, or long ago, without an answer: it may or may not
    /// have run.
    Interrupted,
}

impl Ledger {
    /// The ledger in `fleet_dir` (the agent's own folder).
    pub fn new(fleet_dir: &Path) -> Ledger {
        Ledger {
            dir: fleet_dir.join("commands"),
            pruned: Mutex::new(None),
        }
    }

    fn path(&self, id: &str) -> Option<PathBuf> {
        let plain = !id.is_empty()
            && id.len() <= 64
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        plain.then(|| self.dir.join(id))
    }

    /// Claim command `id`. When the disk can't be used it runs anyway: the inbox still keeps
    /// it from running twice while this agent is up.
    pub fn claim(&self, id: &str) -> Claim {
        let Some(path) = self.path(id) else {
            return Claim::Run;
        };
        if let Err(e) = crate::fleet::tls::create_private_dir(&self.dir) {
            tracing::warn!("command ledger: {e:#}");
            return Claim::Run;
        }
        let mut open = std::fs::OpenOptions::new();
        open.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
        match open.open(&path) {
            Ok(mut f) => {
                use std::io::Write;
                let _ = write!(f, "pid {}", std::process::id());
                Claim::Run
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => self.existing(&path),
            Err(e) => {
                tracing::warn!("command ledger: {e}");
                Claim::Run
            }
        }
    }

    /// What an existing claim file says.
    fn existing(&self, path: &Path) -> Claim {
        let bytes = std::fs::read(path).unwrap_or_default();
        if let Ok(r) = serde_json::from_slice::<CommandResult>(&bytes) {
            return Claim::Done(Box::new(r));
        }
        let pid = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|t| t.strip_prefix("pid "))
            .and_then(|p| p.trim().parse::<u32>().ok());
        let fresh = std::fs::metadata(path)
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().unwrap_or_default() < RUNNING_MAX);
        if fresh && pid.is_some_and(alive) {
            Claim::Running
        } else {
            Claim::Interrupted
        }
    }

    /// Keep the answer of a claimed command, to send again if it is handed out again.
    pub fn record(&self, id: &str, result: &CommandResult) {
        let due = {
            let mut at = self.pruned.lock().unwrap_or_else(|p| p.into_inner());
            let due = at.is_none_or(|t| t.elapsed() >= PRUNE_EVERY);
            if due {
                *at = Some(Instant::now());
            }
            due
        };
        if due {
            self.prune(KEEP, SystemTime::now());
        }
        let Some(path) = self.path(id) else { return };
        if let Ok(text) = serde_json::to_vec(result) {
            if let Err(e) = crate::fsutil::atomic_write(&path, &text, 0o600) {
                tracing::warn!("command ledger: {e:#}");
            }
        }
    }

    /// Forget ids claimed longer than `keep` ago.
    pub fn prune(&self, keep: Duration, now: SystemTime) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for e in entries.flatten() {
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| now.duration_since(t).unwrap_or_default() > keep);
            if old {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// Whether process `pid` exists.
fn alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 only checks that the process exists; nothing is sent.
    pid > 0
        && (unsafe { libc::kill(pid, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_claimed_once_and_its_answer_kept() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::new(dir.path());
        assert_eq!(ledger.claim("cab12-1"), Claim::Run);
        assert_eq!(ledger.claim("cab12-1"), Claim::Running);
        let answer = CommandResult {
            ok: true,
            job_id: Some("e32fa35d".into()),
            ..Default::default()
        };
        ledger.record("cab12-1", &answer);
        // Another process on the same home, or this agent after a restart.
        let again = Ledger::new(dir.path());
        assert_eq!(again.claim("cab12-1"), Claim::Done(Box::new(answer)));
        assert_eq!(again.claim("cab12-2"), Claim::Run);
    }

    #[test]
    fn a_claim_whose_process_is_gone_or_that_is_old_is_interrupted() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::new(dir.path());
        let path = dir.path().join("commands");
        std::fs::create_dir_all(&path).unwrap();
        // An agent that died mid `claude --bg` (a pid no process has), an empty claim (an
        // older build, or a write that failed), and a stale claim of a live process.
        std::fs::write(path.join("c1-1"), format!("pid {}", i32::MAX)).unwrap();
        assert_eq!(ledger.claim("c1-1"), Claim::Interrupted);
        std::fs::write(path.join("c1-2"), "").unwrap();
        assert_eq!(ledger.claim("c1-2"), Claim::Interrupted);
        let old = std::fs::File::create(path.join("c1-3")).unwrap();
        std::io::Write::write_all(&mut &old, format!("pid {}", std::process::id()).as_bytes())
            .unwrap();
        assert_eq!(ledger.claim("c1-3"), Claim::Running);
        old.set_modified(SystemTime::now() - RUNNING_MAX - Duration::from_secs(1))
            .unwrap();
        assert_eq!(ledger.claim("c1-3"), Claim::Interrupted);
    }

    #[test]
    fn odd_ids_and_a_broken_disk_still_run() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::new(dir.path());
        for id in ["", "../x", "a/b"] {
            assert_eq!(ledger.claim(id), Claim::Run, "{id:?}");
            assert_eq!(ledger.claim(id), Claim::Run, "{id:?}");
        }
        std::fs::write(dir.path().join("file"), "").unwrap();
        let broken = Ledger::new(&dir.path().join("file"));
        assert_eq!(broken.claim("c1-1"), Claim::Run);
        assert_eq!(broken.claim("c1-1"), Claim::Run);
    }

    #[test]
    fn old_ids_are_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::new(dir.path());
        assert_eq!(ledger.claim("c1-1"), Claim::Run);
        ledger.prune(KEEP, SystemTime::now());
        assert_eq!(ledger.claim("c1-1"), Claim::Running);
        ledger.prune(KEEP, SystemTime::now() + KEEP + Duration::from_secs(60));
        assert_eq!(ledger.claim("c1-1"), Claim::Run);
    }
}
