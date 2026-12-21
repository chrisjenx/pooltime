//! Where moved sessions lived here: a checkout a session left that stayed (a main checkout, or
//! a worktree Claude Code did not make), as it was left, so that a move back can return the
//! session there instead of to a new worktree. Kept in `<agent folder>/moves/homes.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::git::Home;

pub(super) const FILE: &str = "homes.json";
/// Older records are dropped: a checkout left that long ago is the owner's again.
const KEEP_FOR: Duration = Duration::from_secs(30 * 24 * 3600);
/// At most this many records, the newest kept.
const MAX: usize = 100;

/// A checkout a session left, as left.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeRecord {
    pub profile: Option<String>,
    pub home: Home,
    /// The ignored files the pack carried (relative to the checkout's top) and when they were
    /// picked: one not changed since may be replaced by the session's newer copy.
    #[serde(default)]
    pub carried: Vec<PathBuf>,
    #[serde(default)]
    pub picked_at: Option<SystemTime>,
    pub left_at: SystemTime,
}

fn path(state_dir: &Path) -> PathBuf {
    state_dir.join(super::DIR).join(FILE)
}

fn load(state_dir: &Path) -> BTreeMap<String, HomeRecord> {
    std::fs::read(path(state_dir))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save(state_dir: &Path, map: &BTreeMap<String, HomeRecord>) -> Result<()> {
    crate::fleet::tls::create_private_dir(&state_dir.join(super::DIR))?;
    crate::fsutil::atomic_write(&path(state_dir), &serde_json::to_vec(map)?, 0o600)
        .context("keeping where the session lived")
}

/// Keep `rec` for `session_id` (replacing an older one), dropping stale and surplus records.
pub fn put(state_dir: &Path, session_id: &str, rec: HomeRecord) -> Result<()> {
    let mut map = load(state_dir);
    map.insert(session_id.to_owned(), rec);
    let now = SystemTime::now();
    map.retain(|_, r| now.duration_since(r.left_at).map_or(true, |d| d < KEEP_FOR));
    while map.len() > MAX {
        let oldest = map
            .iter()
            .min_by_key(|(_, r)| r.left_at)
            .map(|(k, _)| k.clone());
        match oldest {
            Some(k) => map.remove(&k),
            None => break,
        };
    }
    save(state_dir, &map)
}

/// The record for `session_id` in `profile`, when there is a fresh one.
pub fn get(state_dir: &Path, session_id: &str, profile: Option<&str>) -> Option<HomeRecord> {
    load(state_dir)
        .remove(session_id)
        .filter(|r| r.profile.as_deref() == profile)
        .filter(|r| {
            SystemTime::now()
                .duration_since(r.left_at)
                .map_or(true, |d| d < KEEP_FOR)
        })
}

/// Forget `session_id`'s record (it went home, or its home is gone).
pub fn forget(state_dir: &Path, session_id: &str) {
    let mut map = load(state_dir);
    if map.remove(session_id).is_some() {
        let _ = save(state_dir, &map);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(profile: Option<&str>, left_at: SystemTime) -> HomeRecord {
        HomeRecord {
            profile: profile.map(str::to_owned),
            home: Home {
                top: PathBuf::from("/Users/me/repo"),
                branch: Some("main".into()),
                upstream: Some("origin/main".into()),
                head: "a".repeat(40),
                kept: "b".repeat(40),
                index_tree: None,
                leave: Vec::new(),
            },
            carried: vec![PathBuf::from("docs/plan.md")],
            picked_at: Some(left_at),
            left_at,
        }
    }

    #[test]
    fn records_round_trip_per_profile_and_expire() {
        let tmp = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        put(tmp.path(), "s1", rec(None, now)).unwrap();
        put(tmp.path(), "s2", rec(Some("work"), now)).unwrap();
        assert_eq!(get(tmp.path(), "s1", None), Some(rec(None, now)));
        assert_eq!(
            get(tmp.path(), "s1", Some("work")),
            None,
            "another profile's"
        );
        assert!(get(tmp.path(), "s2", Some("work")).is_some());
        forget(tmp.path(), "s1");
        assert_eq!(get(tmp.path(), "s1", None), None);
        // A stale one is not returned, and goes at the next write.
        let old = now - KEEP_FOR - Duration::from_secs(1);
        put(tmp.path(), "s3", rec(None, old)).unwrap();
        assert_eq!(get(tmp.path(), "s3", None), None);
        assert!(!load(tmp.path()).contains_key("s3"));
    }

    #[test]
    fn only_the_newest_are_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        for i in 0..(MAX + 5) {
            let at = now - Duration::from_secs((MAX + 5 - i) as u64);
            put(tmp.path(), &format!("s{i}"), rec(None, at)).unwrap();
        }
        let map = load(tmp.path());
        assert_eq!(map.len(), MAX);
        assert!(!map.contains_key("s0"));
        assert!(map.contains_key(&format!("s{}", MAX + 4)));
    }
}
