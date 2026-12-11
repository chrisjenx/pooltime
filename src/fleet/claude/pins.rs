//! Claude Code's `jobs/pins.json`: a JSON array of pinned job ids. Internal and unstable, so
//! reading tolerates anything; writing refuses to overwrite a file it cannot understand.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::Value;

use crate::fsutil::atomic_write;

fn path(config_dir: &Path) -> PathBuf {
    config_dir.join("jobs").join("pins.json")
}

/// Pinned job ids in file order; empty when the file is absent or not an array of strings.
pub fn read(config_dir: &Path) -> Vec<String> {
    std::fs::read_to_string(path(config_dir))
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<Value>>(&t).ok())
        .map(|v| {
            v.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Pin or unpin `job_id`, keeping the other entries and their order. Returns whether the file
/// changed (it is not rewritten otherwise).
pub fn set(config_dir: &Path, job_id: &str, pinned: bool) -> Result<bool> {
    let file = path(config_dir);
    let mut ids: Vec<Value> = match std::fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str(&text)
            .with_context(|| format!("{} is not a JSON array", file.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e).with_context(|| format!("read {}", file.display())),
    };
    let present = ids.iter().any(|v| v.as_str() == Some(job_id));
    if present == pinned {
        return Ok(false);
    }
    if pinned {
        ids.push(Value::String(job_id.to_owned()));
    } else {
        ids.retain(|v| v.as_str() != Some(job_id));
    }
    let Some(dir) = file.parent() else {
        bail!("bad pins path");
    };
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let mut bytes = serde_json::to_vec_pretty(&ids)?;
    bytes.push(b'\n');
    atomic_write(&file, &bytes, 0o600).with_context(|| format!("write {}", file.display()))?;
    Ok(true)
}

/// Move `job_id` to position `to` of the pin list (clamped), keeping everything else in order.
/// Returns whether the file changed; a job that isn't pinned is an error.
pub fn move_to(config_dir: &Path, job_id: &str, to: usize) -> Result<bool> {
    let file = path(config_dir);
    let text =
        std::fs::read_to_string(&file).with_context(|| format!("read {}", file.display()))?;
    let mut ids: Vec<Value> = serde_json::from_str(&text)
        .with_context(|| format!("{} is not a JSON array", file.display()))?;
    let Some(at) = ids.iter().position(|v| v.as_str() == Some(job_id)) else {
        bail!("{job_id} is not pinned");
    };
    let to = to.min(ids.len() - 1);
    if at == to {
        return Ok(false);
    }
    let v = ids.remove(at);
    ids.insert(to, v);
    let mut bytes = serde_json::to_vec_pretty(&ids)?;
    bytes.push(b'\n');
    atomic_write(&file, &bytes, 0o600).with_context(|| format!("write {}", file.display()))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pin_moves_to_its_neighbours_place() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("jobs")).unwrap();
        std::fs::write(path(dir.path()), r#"["a","stale","b","c"]"#).unwrap();
        // Down past `b` (index 2), then back up to the top.
        assert!(move_to(dir.path(), "a", 2).unwrap());
        assert_eq!(read(dir.path()), ["stale", "b", "a", "c"]);
        assert!(move_to(dir.path(), "a", 0).unwrap());
        assert_eq!(read(dir.path()), ["a", "stale", "b", "c"]);
        assert!(!move_to(dir.path(), "a", 0).unwrap());
        assert!(move_to(dir.path(), "zz", 0).is_err());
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
