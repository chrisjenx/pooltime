//! One `pooltime agent run` per `POOLTIME_HOME`: a second copy (a service plus a foreground run,
//! or two services) would answer every command twice. The running agent holds an exclusive
//! `flock` on `fleet/agent.lock`, which also holds its pid for the message a second one prints.

use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::fsutil::FileLock;

/// Held while the agent runs; released on drop or exit.
#[derive(Debug)]
pub struct InstanceLock {
    _lock: FileLock,
}

pub fn lock_path(fleet_dir: &Path) -> PathBuf {
    fleet_dir.join("agent.lock")
}

/// The pid the running agent wrote, if any.
pub fn holder(fleet_dir: &Path) -> Option<u32> {
    std::fs::read_to_string(lock_path(fleet_dir))
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Take the lock, or fail saying another agent runs here.
pub fn acquire(fleet_dir: &Path) -> anyhow::Result<InstanceLock> {
    crate::fsutil::create_private_dir(fleet_dir)
        .with_context(|| format!("create {}", fleet_dir.display()))?;
    let path = lock_path(fleet_dir);
    match FileLock::try_acquire(&path).with_context(|| format!("open {}", path.display()))? {
        Some(lock) => {
            // The lock is on the inode: rewriting the file's bytes keeps it.
            std::fs::write(&path, format!("{}\n", std::process::id()))
                .with_context(|| format!("write {}", path.display()))?;
            Ok(InstanceLock { _lock: lock })
        }
        None => {
            let pid = holder(fleet_dir).map_or(String::new(), |p| format!(" (pid {p})"));
            anyhow::bail!(
                "another `pooltime agent run` is already running for {}{pid}: only one may run \
                 per POOLTIME_HOME. Stop it first (the service: `pooltime agent service \
                 uninstall`), or give this one its own POOLTIME_HOME",
                fleet_dir.display()
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_agent_is_refused_until_the_first_stops() {
        let dir = tempfile::tempdir().unwrap();
        let fleet = dir.path().join("fleet");
        let first = acquire(&fleet).unwrap();
        assert_eq!(holder(&fleet), Some(std::process::id()));
        let e = acquire(&fleet).unwrap_err().to_string();
        assert!(e.contains("already running"), "{e}");
        assert!(e.contains(&format!("pid {}", std::process::id())), "{e}");
        drop(first);
        let again = crate::test_support::once_forked_children_exec(|| acquire(&fleet).ok());
        assert!(
            again.is_some(),
            "still refused after the first agent stopped"
        );
    }
}
