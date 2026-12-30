//! A file a move looked through for secrets and is about to send as it is on disk (a
//! git-ignored file, one of the conversation's): whether it is still what was looked at. The
//! commit has its own check ([`super::tree::Gathered::settled`]).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::secrets;

/// A file's identity, size and times: the same later means the same content.
pub type Stamp = (u64, u64, i64, i64, i64, i64);

pub fn stamp(m: &std::fs::Metadata) -> Stamp {
    use std::os::unix::fs::MetadataExt;
    (
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    )
}

/// How a file was looked at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum How {
    /// A git-ignored file, at this path in the checkout.
    Ignored(PathBuf),
    /// One of the conversation's, a copy of this file when that is known.
    Loose(Option<PathBuf>),
}

/// A file looked at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Looked {
    at: PathBuf,
    /// As it was right before.
    stamp: Stamp,
    how: How,
}

impl Looked {
    pub fn new(at: &Path, before: &std::fs::Metadata, how: How) -> Looked {
        Looked {
            at: at.to_path_buf(),
            stamp: stamp(before),
            how,
        }
    }

    /// Whether it may go: unchanged since, or, changed (a log something still writes to),
    /// looked at again and still without a secret.
    pub fn may_go(&self) -> bool {
        let Ok(m) = std::fs::symlink_metadata(&self.at) else {
            // Gone: whoever sends it says so.
            return true;
        };
        if stamp(&m) == self.stamp {
            return true;
        }
        m.is_file()
            && match &self.how {
                How::Ignored(rel) => secrets::checkout_secret(&self.at, rel, &m, true).is_none(),
                How::Loose(was) => !secrets::loose_secret(&self.at, was.as_deref()),
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_turned_into_a_secret_since_may_not_go() {
        let tmp = tempfile::tempdir().unwrap();
        let at = tmp.path().join("run.log");
        let secret = format!("api_token={}\n", "A1b2C3d4E5".repeat(3));
        for how in [
            How::Ignored("logs/run.log".into()),
            How::Loose(None),
            How::Loose(Some("/w/run.log".into())),
        ] {
            std::fs::write(&at, "started\n").unwrap();
            let l = Looked::new(&at, &std::fs::metadata(&at).unwrap(), how);
            assert!(l.may_go());
            std::fs::write(&at, "started\nand going\n").unwrap();
            assert!(l.may_go(), "a log that grew: {l:?}");
            std::fs::write(&at, &secret).unwrap();
            assert!(!l.may_go(), "{l:?}");
            std::fs::remove_file(&at).unwrap();
            std::os::unix::fs::symlink("elsewhere", &at).unwrap();
            assert!(!l.may_go(), "a link now: {l:?}");
            std::fs::remove_file(&at).unwrap();
        }
    }
}
