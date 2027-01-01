//! Client keys: named keys that buy inference and nothing else, for programs outside the fleet
//! (Claude Code in a CI job, say). `pooltime keys` and the dashboard's Keys view add and remove them.
//!
//! `client-keys.json` in the pooltime home (0600, written atomically) holds each key's name, its
//! SHA-256 and when it was made; the key itself is answered once, when it is made. The file is read
//! again whenever a request presents something shaped like a client key, so adding and removing
//! apply at once, without a restart and to a generation still draining. A file that can't be
//! read or parsed accepts no key.
//!
//! Two places take a client key: the pool's inference routes ([`crate::server::auth`]) and the
//! fleet server's inference relay ([`crate::fleet::proto::INFERENCE_PATH`]), which is how a
//! client reaches the pool over TLS. The journal records its requests as `key:NAME`, which no
//! fleet machine can be called.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The file under the pooltime home.
pub const FILE: &str = "client-keys.json";
/// What every client key starts with.
pub const PREFIX: &str = "ptc_";
/// What a client key's requests carry before its name in the journal's `client`.
pub const CLIENT_PREFIX: &str = "key:";

/// One key, as stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientKey {
    pub name: String,
    /// SHA-256 of the key, hex.
    pub hash: String,
    /// Unix seconds.
    pub created_at: i64,
}

impl ClientKey {
    /// The journal's `client` for this key's requests.
    pub fn client(&self) -> String {
        client_of(&self.name)
    }
}

/// The journal's `client` for requests made with the key called `name`.
pub fn client_of(name: &str) -> String {
    format!("{CLIENT_PREFIX}{name}")
}

#[derive(Default, Serialize, Deserialize)]
struct Doc {
    #[serde(default)]
    keys: Vec<ClientKey>,
}

/// Why a key was not added.
#[derive(Debug)]
pub enum AddError {
    BadName,
    Taken,
    Io(anyhow::Error),
}

/// `<home>/client-keys.json`.
pub fn path(home: &Path) -> PathBuf {
    home.join(FILE)
}

fn hash(key: &str) -> String {
    hex::encode(Sha256::digest(key.as_bytes()))
}

/// Whether `k` is shaped like a client key (so nothing else is ever looked up as one).
pub fn looks_like(k: &str) -> bool {
    k.strip_prefix(PREFIX)
        .is_some_and(|r| r.len() == 64 && r.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Every key, oldest first.
pub fn list(home: &Path) -> anyhow::Result<Vec<ClientKey>> {
    let path = path(home);
    match std::fs::read(&path) {
        Ok(b) => serde_json::from_slice::<Doc>(&b)
            .map(|d| d.keys)
            .map_err(|_| anyhow!("{} is not valid; fix or delete it", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(anyhow::Error::new(e).context(format!("reading {}", path.display()))),
    }
}

fn save(home: &Path, keys: Vec<ClientKey>) -> anyhow::Result<()> {
    let path = path(home);
    let text = serde_json::to_vec_pretty(&Doc { keys }).context("serializing")?;
    crate::fsutil::atomic_write(&path, &text, 0o600)
        .with_context(|| format!("writing {}", path.display()))
}

/// Make a key called `name`; the key itself, which nothing keeps.
pub fn add(home: &Path, name: &str) -> Result<(String, ClientKey), AddError> {
    if !crate::fleet::server::auth::valid_name(name) {
        return Err(AddError::BadName);
    }
    let _one = crate::config::config_write_lock();
    let mut keys = list(home).map_err(AddError::Io)?;
    if keys.iter().any(|k| k.name == name) {
        return Err(AddError::Taken);
    }
    let key = format!("{PREFIX}{}", crate::util::random_hex(32));
    let made = ClientKey {
        name: name.to_string(),
        hash: hash(&key),
        created_at: crate::util::now_secs(),
    };
    keys.push(made.clone());
    save(home, keys).map_err(AddError::Io)?;
    Ok((key, made))
}

/// Remove the key called `name`: it stops working with the next request. Whether there was one.
pub fn remove(home: &Path, name: &str) -> anyhow::Result<bool> {
    let _one = crate::config::config_write_lock();
    let mut keys = list(home)?;
    let before = keys.len();
    keys.retain(|k| k.name != name);
    if keys.len() == before {
        return Ok(false);
    }
    save(home, keys)?;
    Ok(true)
}

/// The name of the live key `presented` is. Compared by SHA-256, so timing says nothing about a
/// key.
pub fn owner(home: &Path, presented: &str) -> Option<String> {
    if !looks_like(presented) {
        return None;
    }
    let keys = match list(home) {
        Ok(k) => k,
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "client keys can't be read: none is accepted");
            return None;
        }
    };
    let h = hash(presented);
    keys.into_iter().find(|k| k.hash == h).map(|k| k.name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_key_works_until_removed_and_only_its_hash_is_kept() {
        let d = tempfile::tempdir().unwrap();
        assert!(list(d.path()).unwrap().is_empty());
        let (key, made) = add(d.path(), "ci").unwrap();
        assert!(looks_like(&key));
        assert_eq!(made.client(), "key:ci");
        assert_eq!(owner(d.path(), &key).as_deref(), Some("ci"));
        let file = path(d.path());
        assert!(!std::fs::read_to_string(&file).unwrap().contains(&key));
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let (other, _) = add(d.path(), "script").unwrap();
        assert!(remove(d.path(), "ci").unwrap());
        assert!(!remove(d.path(), "ci").unwrap());
        assert_eq!(owner(d.path(), &key), None);
        assert_eq!(owner(d.path(), &other).as_deref(), Some("script"));
        // A new key of the same name is another key.
        let (again, _) = add(d.path(), "ci").unwrap();
        assert_ne!(again, key);
        assert_eq!(owner(d.path(), &key), None);
    }

    #[test]
    fn names_are_checked_and_unique() {
        let d = tempfile::tempdir().unwrap();
        for bad in ["", "a b", "a/b", "key:x", &"x".repeat(65)] {
            assert!(
                matches!(add(d.path(), bad), Err(AddError::BadName)),
                "{bad}"
            );
        }
        add(d.path(), "ci").unwrap();
        assert!(matches!(add(d.path(), "ci"), Err(AddError::Taken)));
    }

    #[test]
    fn an_unreadable_file_accepts_nothing_and_is_not_overwritten() {
        let d = tempfile::tempdir().unwrap();
        let (key, _) = add(d.path(), "ci").unwrap();
        std::fs::write(path(d.path()), "{not json").unwrap();
        assert_eq!(owner(d.path(), &key), None);
        assert!(matches!(add(d.path(), "b"), Err(AddError::Io(_))));
        assert!(remove(d.path(), "ci").is_err());
        assert_eq!(
            std::fs::read_to_string(path(d.path())).unwrap(),
            "{not json"
        );
    }

    #[test]
    fn only_the_whole_shape_is_a_client_key() {
        let hex = "0".repeat(64);
        assert!(looks_like(&format!("ptc_{hex}")));
        for k in [
            hex.clone(),
            format!("ptk_{hex}"),
            format!("ptc_{hex}0"),
            "ptc_".into(),
            format!("ptc_{}", "z".repeat(64)),
        ] {
            assert!(!looks_like(&k), "{k}");
        }
    }
}
