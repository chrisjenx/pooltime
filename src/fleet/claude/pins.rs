//! Claude Code's `jobs/pins.json`: a JSON array of pinned job ids. Internal and unstable, so
//! reading tolerates anything; writing refuses to overwrite a file it cannot understand.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::Value;

use crate::fsutil::{guarded_patch, Busy, Patch, WriteOutcome};

fn path(config_dir: &Path) -> PathBuf {
    config_dir.join("jobs").join("pins.json")
}

/// Pinned job ids in file order; empty when the file is absent or not an array of strings.
pub fn read(config_dir: &Path) -> Vec<String> {
    read_sure(config_dir).unwrap_or_default()
}

/// Like [`read`], but `None` when the file is there and can't be read or understood.
pub fn read_sure(config_dir: &Path) -> Option<Vec<String>> {
    let text = match std::fs::read_to_string(path(config_dir)) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Vec::new()),
        Err(_) => return None,
    };
    let ids: Vec<Value> = serde_json::from_str(&text).ok()?;
    let ids = ids.iter().filter_map(Value::as_str);
    Some(ids.map(str::to_owned).collect())
}

/// Pin edits from this process run one at a time (the agent runs commands concurrently), and
/// each is a [`guarded_patch`] so a concurrent rewrite by Claude Code is re-read, not lost.
static EDIT: Mutex<()> = Mutex::new(());
const RETRIES: u8 = 5;
/// A short wait: the session list waits for it in turn. The user's own pins are written in any case.
const USERS: Busy = Busy {
    wait: Duration::from_millis(100),
    ..Busy::WRITE
};
/// pooltime's own have a mark beside them that must be true: not now rather than perhaps lost.
const OURS: Busy = Busy {
    write: false,
    ..USERS
};

/// Apply `edit` to the parsed pin list (`None` when the file is absent). `edit` returns the new
/// list, or `None` to leave the file alone.
fn patch(
    config_dir: &Path,
    busy: Busy,
    mut edit: impl FnMut(Option<Vec<Value>>) -> Result<Option<Vec<Value>>>,
) -> Result<bool> {
    let file = path(config_dir);
    let Some(dir) = file.parent() else {
        bail!("bad pins path");
    };
    let _guard = EDIT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut created_dir = false;
    let outcome = guarded_patch(&file, 0o600, RETRIES, busy, |current| {
        let ids: Option<Vec<Value>> = match current {
            Some(bytes) => Some(
                serde_json::from_slice(bytes)
                    .with_context(|| format!("{} is not a JSON array", file.display()))?,
            ),
            None => None,
        };
        let Some(next) = edit(ids)? else {
            return Ok(Patch::Unchanged);
        };
        if !created_dir {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
            created_dir = true;
        }
        let mut bytes = serde_json::to_vec_pretty(&next)?;
        bytes.push(b'\n');
        Ok(Patch::Write(bytes))
    })
    .with_context(|| format!("write {}", file.display()))?;
    match outcome {
        WriteOutcome::Written => Ok(true),
        WriteOutcome::Unchanged => Ok(false),
        WriteOutcome::GaveUp => bail!("{} kept changing; try again", file.display()),
    }
}

/// Pin or unpin `job_id`, keeping the other entries and their order. Returns whether the file
/// changed (it is not rewritten otherwise).
pub fn set(config_dir: &Path, job_id: &str, pinned: bool) -> Result<bool> {
    set_as(config_dir, job_id, pinned, USERS)
}

/// [`set`] for a pin of pooltime's own: an error, and nothing written, while Claude Code is at the
/// file. The next look tries again.
pub(super) fn set_ours(config_dir: &Path, job_id: &str, pinned: bool) -> Result<bool> {
    set_as(config_dir, job_id, pinned, OURS)
}

fn set_as(config_dir: &Path, job_id: &str, pinned: bool, busy: Busy) -> Result<bool> {
    patch(config_dir, busy, |ids| {
        let mut ids = ids.unwrap_or_default();
        let present = ids.iter().any(|v| v.as_str() == Some(job_id));
        if present == pinned {
            return Ok(None);
        }
        if pinned {
            ids.push(Value::String(job_id.to_owned()));
        } else {
            ids.retain(|v| v.as_str() != Some(job_id));
        }
        Ok(Some(ids))
    })
}

/// Move `job_id` to position `to` of the pin list (clamped), keeping everything else in order.
/// Those that are `hidden` don't count. Returns whether the file changed; a job that isn't pinned is
/// an error.
pub fn move_to(
    config_dir: &Path,
    job_id: &str,
    to: usize,
    hidden: impl Fn(&str) -> bool,
) -> Result<bool> {
    patch(config_dir, USERS, |ids| {
        let Some(mut ids) = ids else {
            bail!("{job_id} is not pinned");
        };
        let Some(at) = ids.iter().position(|v| v.as_str() == Some(job_id)) else {
            bail!("{job_id} is not pinned");
        };
        let v = ids.remove(at);
        let shown = |v: &Value| !v.as_str().is_some_and(&hidden);
        let places: Vec<usize> = (0..ids.len()).filter(|i| shown(&ids[*i])).collect();
        if places.iter().filter(|p| **p < at).count() == to.min(places.len()) {
            return Ok(None);
        }
        // Before the one that is there now, or after the last.
        let last = || places.last().map_or(0, |p| p + 1);
        ids.insert(places.get(to).copied().unwrap_or_else(last), v);
        Ok(Some(ids))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pin of pooltime's own that got lost would pass for one the user took away.
    #[test]
    fn while_claude_code_saves_only_the_users_pins_are_written() {
        let d = tempfile::tempdir().unwrap();
        set(d.path(), "a", true).unwrap();
        // Dated ahead, so that it never looks left behind.
        let lock = path(d.path()).with_file_name("pins.json.lock");
        std::fs::create_dir(&lock).unwrap();
        let later = std::time::SystemTime::now() + Duration::from_secs(3600);
        let dir = std::fs::File::open(&lock).unwrap();
        dir.set_modified(later).unwrap();
        assert!(set_ours(d.path(), "b", true).is_err());
        assert_eq!(read(d.path()), ["a"]);
        assert!(set(d.path(), "b", true).unwrap());
        assert_eq!(read(d.path()), ["a", "b"]);
        assert!(lock.exists());
    }

    #[test]
    fn a_pin_moves_to_its_neighbours_place() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("jobs")).unwrap();
        std::fs::write(path(dir.path()), r#"["a","stale","b","c"]"#).unwrap();
        // Down past `b` (index 2), then back up to the top.
        assert!(move_to(dir.path(), "a", 2, |_| false).unwrap());
        assert_eq!(read(dir.path()), ["stale", "b", "a", "c"]);
        assert!(move_to(dir.path(), "a", 0, |_| false).unwrap());
        assert_eq!(read(dir.path()), ["a", "stale", "b", "c"]);
        assert!(!move_to(dir.path(), "a", 0, |_| false).unwrap());
        assert!(move_to(dir.path(), "zz", 0, |_| false).is_err());
    }

    #[test]
    fn round_trip_keeps_order_and_other_ids() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read(dir.path()).is_empty());
        assert!(set(dir.path(), "aaa", true).unwrap());
        assert!(set(dir.path(), "bbb", true).unwrap());
        assert!(set(dir.path(), "ccc", true).unwrap());
        assert!(!set(dir.path(), "bbb", true).unwrap());
        assert!(set(dir.path(), "bbb", false).unwrap());
        assert!(!set(dir.path(), "zzz", false).unwrap());
        let text = std::fs::read_to_string(path(dir.path())).unwrap();
        let ids: Vec<String> = serde_json::from_str(&text).unwrap();
        assert_eq!(ids, ["aaa", "ccc"]);
        assert_eq!(read(dir.path()), ["aaa", "ccc"]);
        // Atomic: no temp files left behind.
        let left: Vec<_> = std::fs::read_dir(dir.path().join("jobs"))
            .unwrap()
            .collect();
        assert_eq!(left.len(), 1);
    }

    #[test]
    fn concurrent_pins_are_all_kept() {
        let dir = tempfile::tempdir().unwrap();
        let ids: Vec<String> = (0..16).map(|i| format!("job{i}")).collect();
        std::thread::scope(|s| {
            for id in &ids {
                let d = dir.path();
                s.spawn(move || assert!(set(d, id, true).unwrap()));
            }
        });
        let mut got = read(dir.path());
        got.sort();
        let mut want = ids.clone();
        want.sort();
        assert_eq!(got, want);
    }

    #[test]
    fn moving_with_no_file_is_an_error_and_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(move_to(dir.path(), "a", 0, |_| false).is_err());
        assert!(!dir.path().join("jobs").exists());
        assert!(!set(dir.path(), "a", false).unwrap());
        assert!(!dir.path().join("jobs").exists());
    }

    #[test]
    fn unreadable_file_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("jobs")).unwrap();
        std::fs::write(path(dir.path()), "{not an array").unwrap();
        assert!(read(dir.path()).is_empty());
        assert!(set(dir.path(), "a", true).is_err());
        assert_eq!(
            std::fs::read_to_string(path(dir.path())).unwrap(),
            "{not an array"
        );
    }
}
