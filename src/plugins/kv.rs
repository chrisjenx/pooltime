//! A plugin's key-value store (D10): one JSON object in `plugins/<name>/kv.json` (0600, its
//! directory 0700), rewritten atomically on every change.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

pub const MAX_KEY: usize = 256;
pub const MAX_VALUE: usize = 1 << 20;
pub const MAX_TOTAL: usize = 16 << 20;

#[derive(Debug)]
pub enum KvError {
    /// A limit was exceeded (`LIMIT`).
    Limit(String),
    /// A bad key (`INVALID_PARAMS`).
    Invalid(String),
    /// Reading or writing the file failed.
    Io(anyhow::Error),
}

impl std::fmt::Display for KvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KvError::Limit(m) | KvError::Invalid(m) => f.write_str(m),
            KvError::Io(e) => write!(f, "{e:#}"),
        }
    }
}

pub struct Kv {
    path: PathBuf,
    map: BTreeMap<String, Value>,
}

impl Kv {
    /// Open the store at `dir/kv.json` (an absent file is an empty store).
    pub fn open(dir: &Path) -> Result<Kv, KvError> {
        let path = dir.join("kv.json");
        let map = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b)
                .map_err(|e| KvError::Io(anyhow::anyhow!("{} is corrupt: {e}", path.display())))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(KvError::Io(e.into())),
        };
        Ok(Kv { path, map })
    }

    fn check_key(key: &str) -> Result<(), KvError> {
        if key.is_empty() {
            return Err(KvError::Invalid("a key cannot be empty".into()));
        }
        if key.len() > MAX_KEY {
            return Err(KvError::Limit(format!(
                "a key is at most {MAX_KEY} bytes, this one {}",
                key.len()
            )));
        }
        Ok(())
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.map.get(key)
    }

    pub fn set(&mut self, key: &str, value: Value) -> Result<(), KvError> {
        Self::check_key(key)?;
        let size = serde_json::to_vec(&value).map(|v| v.len()).unwrap_or(0);
        if size > MAX_VALUE {
            return Err(KvError::Limit(format!(
                "a value is at most {MAX_VALUE} bytes as JSON, this one {size}"
            )));
        }
        let old = self.map.insert(key.to_owned(), value);
        let undo = |kv: &mut Kv| match &old {
            Some(v) => {
                kv.map.insert(key.to_owned(), v.clone());
            }
            None => {
                kv.map.remove(key);
            }
        };
        let bytes = match serde_json::to_vec(&self.map) {
            Ok(b) => b,
            Err(e) => {
                undo(self);
                return Err(KvError::Io(e.into()));
            }
        };
        if bytes.len() > MAX_TOTAL {
            undo(self);
            return Err(KvError::Limit(format!(
                "the store is at most {MAX_TOTAL} bytes; delete keys first"
            )));
        }
        if let Err(e) = self.write(&bytes) {
            undo(self);
            return Err(e);
        }
        Ok(())
    }

    /// Whether the key was set.
    pub fn delete(&mut self, key: &str) -> Result<bool, KvError> {
        let Some(old) = self.map.remove(key) else {
            return Ok(false);
        };
        let bytes = serde_json::to_vec(&self.map).map_err(|e| KvError::Io(e.into()))?;
        if let Err(e) = self.write(&bytes) {
            self.map.insert(key.to_owned(), old);
            return Err(e);
        }
        Ok(true)
    }

    /// Keys starting with `prefix`, sorted.
    pub fn list(&self, prefix: Option<&str>) -> Vec<String> {
        let p = prefix.unwrap_or("");
        self.map
            .keys()
            .filter(|k| k.starts_with(p))
            .cloned()
            .collect()
    }

    fn write(&self, bytes: &[u8]) -> Result<(), KvError> {
        if let Some(dir) = self.path.parent() {
            crate::fsutil::create_private_dir(dir).map_err(|e| KvError::Io(e.into()))?;
        }
        crate::fsutil::atomic_write(&self.path, bytes, 0o600).map_err(|e| KvError::Io(e.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn values_persist_privately() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("plugins/p");
        let mut kv = Kv::open(&dir).unwrap();
        assert_eq!(kv.get("a"), None);
        kv.set("card:s1", json!({"ts": "1.2"})).unwrap();
        kv.set("card:s2", json!(2)).unwrap();
        kv.set("other", json!(null)).unwrap();
        let kv2 = Kv::open(&dir).unwrap();
        assert_eq!(kv2.get("card:s1"), Some(&json!({"ts": "1.2"})));
        assert_eq!(kv2.list(Some("card:")), ["card:s1", "card:s2"]);
        assert_eq!(kv2.list(None).len(), 3);
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join("kv.json")), 0o600);
        assert!(kv.delete("card:s1").unwrap());
        assert!(!kv.delete("card:s1").unwrap());
        assert_eq!(Kv::open(&dir).unwrap().get("card:s1"), None);
    }

    #[test]
    fn limits_are_enforced_and_leave_the_store_unchanged() {
        let d = tempfile::tempdir().unwrap();
        let mut kv = Kv::open(d.path()).unwrap();
        assert!(matches!(kv.set("", json!(1)), Err(KvError::Invalid(_))));
        assert!(matches!(
            kv.set(&"k".repeat(MAX_KEY + 1), json!(1)),
            Err(KvError::Limit(_))
        ));
        kv.set(&"k".repeat(MAX_KEY), json!(1)).unwrap();
        let big = "x".repeat(MAX_VALUE);
        assert!(matches!(kv.set("big", json!(big)), Err(KvError::Limit(_))));
        let almost = json!("x".repeat(MAX_VALUE - 10));
        for i in 0..15 {
            kv.set(&format!("v{i}"), almost.clone()).unwrap();
        }
        let e = kv.set("v15", almost.clone()).unwrap_err();
        assert!(matches!(e, KvError::Limit(_)), "{e}");
        assert_eq!(kv.get("v15"), None);
        assert_eq!(Kv::open(d.path()).unwrap().get("v15"), None);
        // Replacing a value within the total still works.
        kv.set("v0", json!(1)).unwrap();
        kv.set("v15", almost).unwrap();
    }

    #[test]
    fn a_corrupt_file_is_an_error_not_an_empty_store() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("kv.json"), "{not json").unwrap();
        assert!(matches!(Kv::open(d.path()), Err(KvError::Io(_))));
    }
}
