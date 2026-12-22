//! `pooltime secrets`: deploy keys from a Bitwarden collection, held in memory as [`Secret`]s
//! (see `docs/specs/2026-12-19-deploy-secrets.md`). The values come from a [`SecretSource`]
//! (`bw` now: [`BwSource`]); the login it needs is kept by a [`CredStore`] (a private file:
//! [`FileStore`]). [`run::run`] gives them to a command, its output passed through a
//! [`mask::Masker`].

pub mod add;
pub mod bw;
pub mod envfile;
pub mod fleet_login;
pub mod guard;
pub mod home;
pub mod mask;
pub mod run;
pub mod store;

use std::collections::BTreeMap;

pub use bw::BwSource;
pub use store::{CredStore, Creds, FileStore};

/// A secret value. `Debug` and `Display` never print it.
#[derive(Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(v: impl Into<String>) -> Self {
        Secret(v.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn into_inner(self) -> String {
        self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

impl std::fmt::Display for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Keys by environment variable name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Keys(BTreeMap<String, Secret>);

impl Keys {
    pub fn get(&self, name: &str) -> Option<&Secret> {
        self.0.get(name)
    }

    /// The variable names, sorted.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Secret)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn into_inner(self) -> BTreeMap<String, Secret> {
        self.0
    }
}

impl From<BTreeMap<String, Secret>> for Keys {
    fn from(m: BTreeMap<String, Secret>) -> Self {
        Keys(m)
    }
}

/// Where deploy keys come from: a `bw` collection now, a Secrets Manager project as the fallback.
pub trait SecretSource {
    /// The collections this machine can read, by name.
    fn collections(&self) -> anyhow::Result<Vec<String>>;
    /// The keys in `collection`, and the names skipped: those that are not valid variables, and
    /// valid ones of a marked note ([`KEY_NOTE_FIELD`]) with a line break in its text.
    fn keys(&self, collection: &str) -> anyhow::Result<(Keys, Vec<String>)>;
    /// The keys and the files in `collection`, read at once.
    fn entries(&self, collection: &str) -> anyhow::Result<Entries> {
        let (keys, _) = self.keys(collection)?;
        Ok(Entries {
            keys,
            files: BTreeMap::new(),
        })
    }
}

/// The collection the fleet's deploy keys (and the keys of a moved checkout's env files) are
/// in.
pub const DEPLOY: &str = "Deploy";

/// How a file's item in a collection is named: `file:~/<path in the home folder>` (a Secure
/// Note whose notes are the file's bytes in base64). Never a variable name, so
/// `pooltime secrets run` never gives it to a command. Nothing restores one: it is only kept.
pub const FILE_PREFIX: &str = "file:";

/// The custom field, a ticked checkbox, that makes a Secure Note a key: its name is the variable
/// and its notes the value. `add` keeps a value too long for a Login's password this way. Any
/// other note stays a note. A checkbox, because a pooltime from before these notes reads only
/// text and hidden fields as variables: to it the key is missing, never wrong.
pub const KEY_NOTE_FIELD: &str = "pooltime-key";

/// The largest file kept as an item: Bitwarden caps an encrypted note at about 10,000
/// characters, and base64 (a third more) and encryption (base64 again, plus its header) must
/// fit in that.
pub const FILE_ITEM_MAX: u64 = 2048;

/// The item name of the file at `rel` in the home folder.
pub fn file_item_name(rel: &std::path::Path) -> String {
    format!("{FILE_PREFIX}~/{}", rel.display())
}

/// What a collection holds: keys by variable name, files by item name (their bytes in base64).
#[derive(Debug, Clone, Default)]
pub struct Entries {
    pub keys: Keys,
    pub files: BTreeMap<String, Secret>,
}

/// `name` is a valid environment variable name: `[A-Za-z_][A-Za-z0-9_]*`.
pub fn valid_name(name: &str) -> bool {
    let mut cs = name.chars();
    cs.next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_never_prints() {
        let s = Secret::new("xoxb-FAKE");
        assert_eq!(format!("{s:?} {s}"), "<redacted> <redacted>");
        assert_eq!(s.expose(), "xoxb-FAKE");
        let k = Keys::from(BTreeMap::from([("A".to_owned(), s)]));
        assert!(!format!("{k:?}").contains("FAKE"));
    }

    #[test]
    fn variable_names() {
        for ok in ["A", "_", "CLOUDFLARE_API_TOKEN", "a1_b2"] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in ["", "1A", "my-key", "My Key", "A.B", "É"] {
            assert!(!valid_name(bad), "{bad}");
        }
    }
}
