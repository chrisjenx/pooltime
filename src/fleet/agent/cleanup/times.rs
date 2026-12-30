//! The cleanup times the fleet server sets for this machine ([`CleanupTimes`]), kept in a file so
//! they hold while the server is away, over the agent's restarts, and for `pooltime agent
//! cleanup`.

use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::fleet::agent::config::CleanupConfig;
use crate::fleet::proto::{CleanupTimes, ReportAnswer};

/// The file in the agent's state folder.
pub fn path(state_dir: &Path) -> PathBuf {
    state_dir.join("cleanup-times.json")
}

/// The cleanup times a report's answer sets for this machine; `None`, which changes nothing, for
/// one that names none or can't be read.
pub fn answer_times(body: &[u8]) -> Option<CleanupTimes> {
    let answer = serde_json::from_slice::<ReportAnswer>(body).ok()?;
    Some(answer.cleanup?.valid())
}

/// What was last heard; none when nothing was, or the file can't be read.
pub fn load(state_dir: &Path) -> CleanupTimes {
    std::fs::read(path(state_dir))
        .ok()
        .and_then(|b| serde_json::from_slice::<CleanupTimes>(&b).ok())
        .unwrap_or_default()
        .valid()
}

pub fn save(state_dir: &Path, times: &CleanupTimes) -> anyhow::Result<()> {
    let path = path(state_dir);
    if times.is_empty() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("remove {}", path.display()))
            }
            _ => Ok(()),
        };
    }
    let bytes = serde_json::to_vec(times)?;
    crate::fsutil::atomic_write(&path, &bytes, 0o600)
        .with_context(|| format!("write {}", path.display()))
}

/// `own`, the machine's settings, with the times the server sets.
pub fn apply(own: &CleanupConfig, times: &CleanupTimes) -> CleanupConfig {
    CleanupConfig {
        unclaimed_hours: times.unclaimed_hours.unwrap_or(own.unclaimed_hours),
        worktree_idle_hours: times.worktree_idle_hours.unwrap_or(own.worktree_idle_hours),
        build_output_hours: times.build_output_hours.unwrap_or(own.build_output_hours),
        old_days: times.old_days.unwrap_or(own.old_days),
        ..own.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_servers_times_stand_for_the_machines_own_and_nothing_else_changes() {
        let own = CleanupConfig {
            enabled: false,
            old_days: 5,
            ..CleanupConfig::default()
        };
        assert_eq!(apply(&own, &CleanupTimes::default()), own);
        let times = CleanupTimes {
            unclaimed_hours: Some(1),
            worktree_idle_hours: Some(4),
            build_output_hours: Some(12),
            old_days: None,
        };
        let want = CleanupConfig {
            unclaimed_hours: 1,
            worktree_idle_hours: 4,
            build_output_hours: 12,
            ..own.clone()
        };
        assert_eq!(apply(&own, &times), want);
    }

    #[test]
    fn they_last_until_the_server_takes_them_back() {
        let d = tempfile::tempdir().unwrap();
        assert!(load(d.path()).is_empty());
        let times = CleanupTimes {
            old_days: Some(1),
            ..CleanupTimes::default()
        };
        save(d.path(), &times).unwrap();
        assert_eq!(load(d.path()), times);
        save(d.path(), &CleanupTimes::default()).unwrap();
        assert!(!path(d.path()).exists());
        save(d.path(), &CleanupTimes::default()).unwrap();
        std::fs::write(path(d.path()), "{\"unclaimed_hours\": 0, \"old_days\": 2}").unwrap();
        assert_eq!(load(d.path()).to_string(), "old_days=2");
        std::fs::write(path(d.path()), "not json").unwrap();
        assert!(load(d.path()).is_empty());
    }
}
