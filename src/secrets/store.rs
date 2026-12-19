//! Where the fleet account's Bitwarden login is kept: a private file, `~/.pooltime/secrets/creds`
//! (folder 0700, file 0600), behind [`CredStore`] so tests use a temp folder or memory.
//!
//! Not the login Keychain: fleet sessions run under a launchd daemon, and there the login
//! Keychain is locked ("User interaction is not allowed") even while someone is logged in at the
//! console. `gh` on the minis keeps its token in a file for the same reason.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;

use super::Secret;

/// What `pooltime secrets` says off macOS.
pub const NEEDS_MACOS: &str = "pooltime secrets needs macOS";

/// The login file under `home`: `~/.pooltime/secrets/creds`.
pub fn creds_path(home: &Path) -> PathBuf {
    home.join(".pooltime/secrets/creds")
}

/// The largest login file read (a real one is well under 1 KiB).
const MAX_LEN: u64 = 64 * 1024;

/// The fleet account's Bitwarden login: its personal API key and its master password.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Creds {
    pub client_id: Secret,
    pub client_secret: Secret,
    pub password: Secret,
}

/// Keeps [`Creds`].
pub trait CredStore {
    /// The stored login, `None` when there is none.
    fn load(&self) -> Result<Option<Creds>>;
    fn save(&self, c: &Creds) -> Result<()>;
}

/// The login file, as JSON: `{"client_id":…,"client_secret":…,"password":…}`.
pub struct FileStore {
    path: PathBuf,
}

impl FileStore {
    /// The file at `path` (normally [`creds_path`]).
    pub fn new(path: PathBuf) -> Self {
        FileStore { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn folder(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new("."))
    }

    /// What to do about a file that isn't right: remove it and set up again.
    fn redo(&self) -> String {
        format!(
            "remove {} and run pooltime secrets setup",
            self.path.display()
        )
    }
}

impl CredStore for FileStore {
    fn load(&self) -> Result<Option<Creds>> {
        let p = self.path.display();
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&self.path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
                bail!("{p} is a symlink, which pooltime refuses: {}", self.redo())
            }
            Err(e) => return Err(e).with_context(|| format!("open {p}")),
        };
        // Checked on the open file, so it can't be swapped after the check.
        let m = file.metadata().with_context(|| format!("check {p}"))?;
        if !m.is_file() {
            bail!("{p} is not a file: {}", self.redo());
        }
        if m.uid() != crate::fsutil::uid() {
            bail!("{p} isn't owned by you: {}", self.redo());
        }
        if m.mode() & 0o077 != 0 {
            bail!("{p} can be read by others: run chmod 600 {p}");
        }
        let mut buf = Vec::new();
        file.take(MAX_LEN + 1)
            .read_to_end(&mut buf)
            .with_context(|| format!("read {p}"))?;
        let text = Secret::new(String::from_utf8(buf).unwrap_or_default());
        if text.expose().len() as u64 > MAX_LEN {
            bail!("{p} is too big for a login: {}", self.redo());
        }
        // serde's message can quote a value: never shown.
        let c: Creds = serde_json::from_str(text.expose())
            .map_err(|_| anyhow!("{p} is not a pooltime login: {}", self.redo()))?;
        for (what, v) in [
            ("client_id", &c.client_id),
            ("client_secret", &c.client_secret),
            ("password", &c.password),
        ] {
            if v.expose().is_empty() {
                bail!("{p} has an empty {what}: run pooltime secrets setup");
            }
        }
        Ok(Some(c))
    }

    fn save(&self, c: &Creds) -> Result<()> {
        let dir = self.folder();
        crate::fsutil::create_private_dir(dir)
            .with_context(|| format!("create {}", dir.display()))?;
        if !crate::fsutil::is_private_dir(dir) {
            bail!(
                "{} must be a folder only you can use (chmod 700)",
                dir.display()
            );
        }
        let json = Secret::new(
            serde_json::json!({
                "client_id": c.client_id.expose(),
                "client_secret": c.client_secret.expose(),
                "password": c.password.expose(),
            })
            .to_string(),
        );
        write_private(&self.path, json.expose().as_bytes())
            .with_context(|| format!("save the Bitwarden login to {}", self.path.display()))
    }
}

/// Replaces `path` with `bytes`: a new temp file beside it, mode 0600 from the start (never
/// following a link), written and synced, then renamed over `path`, then the folder synced.
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("creds");
    let (tmp, mut file) = new_temp(dir, name)?;
    let written = (|| {
        // The mode asked for at creation is cut by the umask: make it exactly 0600.
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    File::open(dir)?.sync_all()
}

/// A temp file `.<name>.tmp-…` in `dir`, created new (never an existing file or link), mode 0600.
fn new_temp(dir: &Path, name: &str) -> io::Result<(PathBuf, File)> {
    for _ in 0..16 {
        let tmp = dir.join(format!(
            ".{name}.tmp-{}-{:016x}",
            std::process::id(),
            rand::random::<u64>()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)
        {
            Ok(f) => return Ok((tmp, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("couldn't create a temp file"))
}

/// A [`CredStore`] in memory, for tests.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct MemStore(pub(crate) std::cell::RefCell<Option<Creds>>);

#[cfg(test)]
impl CredStore for MemStore {
    fn load(&self) -> Result<Option<Creds>> {
        Ok(self.0.borrow().clone())
    }

    fn save(&self, c: &Creds) -> Result<()> {
        *self.0.borrow_mut() = Some(c.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn creds() -> Creds {
        Creds {
            client_id: Secret::new("user.FAKE-ID"),
            client_secret: Secret::new("FAKE-SECRET"),
            password: Secret::new("FAKE pass \"q\" 'q' \\ end ü\n"),
        }
    }

    fn store(home: &Path) -> FileStore {
        FileStore::new(creds_path(home))
    }

    fn mode(p: &Path) -> u32 {
        std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777
    }

    fn err(s: &FileStore) -> String {
        format!("{:#} {:?}", s.load().unwrap_err(), s.load().unwrap_err())
    }

    #[test]
    fn the_login_file_is_pooltimes_own() {
        assert_eq!(
            creds_path(Path::new("/Users/me")),
            Path::new("/Users/me/.pooltime/secrets/creds")
        );
    }

    #[test]
    fn a_login_round_trips() {
        let home = tempfile::tempdir().unwrap();
        let s = store(home.path());
        assert_eq!(s.load().unwrap(), None);
        s.save(&creds()).unwrap();
        assert_eq!(s.load().unwrap(), Some(creds()));
        // Saving again replaces it, and leaves no temp file behind.
        let mut other = creds();
        other.password = Secret::new("FAKE-NEW");
        s.save(&other).unwrap();
        assert_eq!(s.load().unwrap(), Some(other));
        let names: Vec<_> = std::fs::read_dir(home.path().join(".pooltime/secrets"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["creds"]);
    }

    #[test]
    fn the_file_is_0600_in_a_0700_folder() {
        let home = tempfile::tempdir().unwrap();
        let s = store(home.path());
        s.save(&creds()).unwrap();
        assert_eq!(mode(s.path()), 0o600);
        assert_eq!(mode(&home.path().join(".pooltime/secrets")), 0o700);
        // An existing folder others could use is tightened, a loose file replaced by a 0600 one.
        std::fs::set_permissions(
            home.path().join(".pooltime/secrets"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        std::fs::set_permissions(s.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
        s.save(&creds()).unwrap();
        assert_eq!(mode(s.path()), 0o600);
        assert_eq!(mode(&home.path().join(".pooltime/secrets")), 0o700);
    }

    #[test]
    fn a_file_others_can_read_is_refused() {
        let home = tempfile::tempdir().unwrap();
        let s = store(home.path());
        s.save(&creds()).unwrap();
        for m in [0o640, 0o604, 0o660, 0o620] {
            std::fs::set_permissions(s.path(), std::fs::Permissions::from_mode(m)).unwrap();
            let e = err(&s);
            assert!(e.contains(&s.path().display().to_string()), "{e}");
            assert!(e.contains("chmod 600"), "{e}");
            assert!(!e.contains("FAKE"), "{e}");
        }
    }

    #[test]
    fn a_symlink_is_refused() {
        let home = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let real = store(elsewhere.path());
        real.save(&creds()).unwrap();
        let s = store(home.path());
        std::fs::create_dir_all(home.path().join(".pooltime/secrets")).unwrap();
        std::os::unix::fs::symlink(real.path(), s.path()).unwrap();
        let e = err(&s);
        assert!(e.contains("symlink") && e.contains("remove"), "{e}");
        assert!(e.contains(&s.path().display().to_string()), "{e}");
        assert!(!e.contains("FAKE"), "{e}");
        // Saving replaces the link itself, never the file it points to.
        let mut other = creds();
        other.password = Secret::new("FAKE-NEW");
        s.save(&other).unwrap();
        assert!(!std::fs::symlink_metadata(s.path())
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(real.load().unwrap(), Some(creds()));
    }

    #[test]
    fn a_folder_that_is_a_symlink_is_refused_on_save() {
        let home = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".pooltime")).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), home.path().join(".pooltime/secrets"))
            .unwrap();
        let e = format!("{:#}", store(home.path()).save(&creds()).unwrap_err());
        assert!(e.contains("only you can use"), "{e}");
        assert!(!e.contains("FAKE"), "{e}");
        assert!(!elsewhere.path().join("creds").exists());
    }

    #[test]
    fn a_bad_file_never_shows_its_content() {
        let home = tempfile::tempdir().unwrap();
        let s = store(home.path());
        s.save(&creds()).unwrap();
        for bad in [
            r#"{"client_id":"user.FAKE-ID","client_secret":"FAKE-SECRET"}"#,
            r#"{"client_id":"user.FAKE-ID","client_secret":"FAKE-SECRET","password":7}"#,
            r#"{"client_id":"FAKE-ID","client_secret":"FAKE-S","password":"FAKE-P","x":"FAKE"}"#,
            r#"FAKE-garbage "FAKE""#,
            r#"{"client_id":"user.FAKE-ID","client_secret":"","password":"FAKE-PW"}"#,
        ] {
            std::fs::write(s.path(), bad).unwrap();
            let e = err(&s);
            assert!(e.contains(&s.path().display().to_string()), "{e}");
            assert!(e.contains("pooltime secrets setup"), "{e}");
            assert!(!e.contains("FAKE"), "{e}");
        }
    }

    #[test]
    fn creds_never_print() {
        let c = creds();
        assert!(!format!("{c:?}").contains("FAKE"));
    }
}
