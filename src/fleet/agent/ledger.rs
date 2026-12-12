//! Commands that must not run twice (a dispatch starts a session, a reply sends a message),
//! remembered on disk by command id. The inbox drops a command handed out again while the agent
//! runs; this also covers one handed out again after the agent restarted, and one handed to a
//! second agent process on the same pooltime home: whoever claims the id first runs it.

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
    /// Claimed but not finished (by another agent process, or one that stopped midway).
    Running,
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
            Ok(_) => Claim::Run,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => std::fs::read(&path)
                .ok()
                .and_then(|b| serde_json::from_slice::<CommandResult>(&b).ok())
                .map_or(Claim::Running, |r| Claim::Done(Box::new(r))),
            Err(e) => {
                tracing::warn!("command ledger: {e}");
                Claim::Run
            }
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
