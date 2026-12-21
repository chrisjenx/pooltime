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

    fn name(&self) -> &str {
        self.path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("creds")
    }

    /// The marker beside the login file that says the fleet agent saved it from the fleet
    /// server (`creds.from-server`): a random salt and a salted SHA-256 of the login it saved,
    /// never a value. Only a login that still matches it is taken out again when the server no
    /// longer has one; a login typed or put back here by hand never is.
    fn marker(&self) -> PathBuf {
        self.path
            .with_file_name(format!("{}.from-server", self.name()))
    }

    /// The login here is the one the fleet agent saved from the fleet server: the marker is
    /// there and matches the file as it is now.
    pub fn from_server(&self) -> bool {
        let Some((salt, want)) = self.read_marker() else {
            return false;
        };
        matches!(self.load(), Ok(Some(c)) if digest(&salt, &c) == want)
    }

    /// A marker is there (matching the file or not).
    pub fn has_marker(&self) -> bool {
        std::fs::symlink_metadata(self.marker()).is_ok()
    }

    /// The marker's salt and digest; `None` when it is missing, a link (symbolic, hard, or a
    /// folder on its way), another user's, or not one of ours.
    fn read_marker(&self) -> Option<(String, String)> {
        refuse_links(self.folder()).ok()?;
        let f = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.marker())
            .ok()?;
        let m = f.metadata().ok()?;
        if !m.is_file() || m.uid() != crate::fsutil::uid() || m.nlink() > 1 {
            return None;
        }
        let mut text = String::new();
        f.take(256).read_to_string(&mut text).ok()?;
        let mut parts = text.split_whitespace();
        match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some("v1"), Some(salt), Some(d), None) => Some((salt.to_owned(), d.to_owned())),
            _ => None,
        }
    }

    /// Saves `c` as the fleet server's login: the file, then the marker. A crash between the
    /// two leaves a login that counts as typed here, which is never taken out on its own.
    pub fn save_from_server(&self, c: &Creds) -> Result<()> {
        self.write(c)?;
        let salt = format!(
            "{:016x}{:016x}",
            rand::random::<u64>(),
            rand::random::<u64>()
        );
        let mark = format!("v1 {salt} {}\n", digest(&salt, c));
        if let Err(e) = write_private(&self.marker(), mark.as_bytes(), sync_dir) {
            return Err(e).with_context(|| format!("mark {}", self.path.display()));
        }
        Ok(())
    }

    /// Removes the marker only (the login stays, as typed here).
    pub fn remove_marker(&self) -> Result<()> {
        refuse_links(self.folder())?;
        match std::fs::remove_file(self.marker()) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("remove {}", self.marker().display()))
            }
            _ => Ok(()),
        }
    }

    /// Whether the agent may replace the login file: missing, or a plain file of this user's.
    /// A symlink, anything but a file, or another user's file is left for the owner, the error
    /// says what it is (never its content).
    pub fn replaceable(&self) -> Result<()> {
        let p = self.path.display();
        refuse_links(self.folder())?;
        match std::fs::symlink_metadata(&self.path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).with_context(|| format!("check {p}")),
            Ok(m) if m.file_type().is_symlink() => {
                bail!("{p} is a symlink, which pooltime refuses: remove it")
            }
            Ok(m) if !m.is_file() => bail!("{p} is not a file: remove it"),
            Ok(m) if m.uid() != crate::fsutil::uid() => bail!("{p} isn't owned by you: remove it"),
            Ok(m) if m.nlink() > 1 => {
                bail!("{p} has other hard links, which pooltime refuses: remove it")
            }
            Ok(_) => Ok(()),
        }
    }

    /// Removes the login file and its marker (never through a link). Whether a login was there.
    pub fn remove(&self) -> Result<bool> {
        refuse_links(self.folder())?;
        let gone = |r: io::Result<()>| match r {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        };
        // The marker first: a crash in between leaves a login that counts as typed here.
        gone(std::fs::remove_file(self.marker()))
            .with_context(|| format!("remove {}", self.marker().display()))?;
        let had = gone(std::fs::remove_file(&self.path))
            .with_context(|| format!("remove {}", self.path.display()))?;
        if had {
            let _ = sync_dir(self.folder());
        }
        Ok(had)
    }

    /// Writes the login file (atomically, 0600, in a private folder).
    fn write(&self, c: &Creds) -> Result<()> {
        let dir = self.folder();
        private_folder(dir)?;
        remove_stale_temps(dir, self.name());
        let json = Secret::new(
            serde_json::json!({
                "client_id": c.client_id.expose(),
                "client_secret": c.client_secret.expose(),
                "password": c.password.expose(),
            })
            .to_string(),
        );
        let unsynced = write_private(&self.path, json.expose().as_bytes(), sync_dir)
            .with_context(|| format!("save the Bitwarden login to {}", self.path.display()))?;
        if let Some(e) = unsynced {
            // The file was replaced: the save worked, only its folder's sync didn't.
            eprintln!(
                "pooltime: warning: saved {}, but couldn't sync its folder ({e}): after a crash \
                 it may need pooltime secrets setup again",
                self.path.display()
            );
        }
        Ok(())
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
        // A symlinked folder could hand over a file planted anywhere.
        refuse_links(self.folder())?;
        remove_stale_temps(self.folder(), self.name());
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
        // Another name for the same file, which could be anywhere, and stays when this one is
        // replaced.
        if m.nlink() > 1 {
            bail!(
                "{p} has other hard links, which pooltime refuses: {}",
                self.redo()
            );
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

    /// A login typed here: no longer the fleet server's (the marker goes first, so a crash
    /// never leaves this login marked as the server's).
    fn save(&self, c: &Creds) -> Result<()> {
        private_folder(self.folder())?;
        match std::fs::remove_file(self.marker()) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("remove {}", self.marker().display()))
            }
            _ => {}
        }
        self.write(c)
    }
}

/// A salted SHA-256 of the login, hex: tells the login the agent saved from any other, without
/// keeping a value. Each field is length-prefixed, so no two logins hash the same input.
fn digest(salt: &str, c: &Creds) -> String {
    let mut buf = Secret::new(String::from(salt));
    for v in [&c.client_id, &c.client_secret, &c.password] {
        let mut s = buf.into_inner();
        s.push_str(&format!("\0{}\0", v.expose().len()));
        s.push_str(v.expose());
        buf = Secret::new(s);
    }
    crate::fleet::sync::sha256_hex(buf.expose().as_bytes())
}

/// Creates `dir` (mode 0700) if missing, and refuses one others can use. A symlink at `dir` or
/// above it (up to `.pooltime`) is refused first, so nothing outside pooltime's folder is ever
/// created or chmodded.
pub(crate) fn private_folder(dir: &Path) -> Result<()> {
    refuse_links(dir)?;
    crate::fsutil::create_private_dir(dir).with_context(|| format!("create {}", dir.display()))?;
    if !crate::fsutil::is_private_dir(dir) {
        bail!(
            "{} must be a folder only you can use (chmod 700)",
            dir.display()
        );
    }
    Ok(())
}

/// Refuses a symlink at `dir` or above it, up to and including the `.pooltime` folder.
pub(crate) fn refuse_links(dir: &Path) -> Result<()> {
    for p in dir.ancestors().take(4) {
        if std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) {
            bail!(
                "{} is a symlink, which pooltime refuses: make it a plain folder",
                p.display()
            );
        }
        if p.file_name() == Some(std::ffi::OsStr::new(".pooltime")) {
            break;
        }
    }
    Ok(())
}

/// Removes the temp files a crashed save of `name` left in `dir` (each a full copy of the
/// login): `.<name>.tmp-<pid>-…` whose process is gone. One of a save under way is kept.
fn remove_stale_temps(dir: &Path, name: &str) {
    let prefix = format!(".{name}.tmp-");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let file = e.file_name();
        let Some(rest) = file.to_str().and_then(|f| f.strip_prefix(&prefix)) else {
            continue;
        };
        let pid = rest.split('-').next().and_then(|p| p.parse::<i32>().ok());
        if pid.is_some_and(|p| p == std::process::id() as i32 || running(p)) {
            continue;
        }
        // remove_file never follows a link.
        let _ = std::fs::remove_file(e.path());
    }
}

/// A process `pid` exists (one of another user's counts).
fn running(pid: i32) -> bool {
    // SAFETY: kill(2) with signal 0 only checks.
    pid > 0
        && (unsafe { libc::kill(pid, 0) } == 0
            || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
}

/// Syncs the folder `dir`, so a rename in it survives a crash.
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// Replaces `path` with `bytes`: a new temp file beside it, mode 0600 from the start (never
/// following a link), written and synced, then renamed over `path`, then the folder synced with
/// `sync`. Once the rename is done the file is replaced: a failed folder sync is returned as
/// `Ok(Some(error))`, for a warning, not as a failed save.
fn write_private(
    path: &Path,
    bytes: &[u8],
    sync: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<Option<io::Error>> {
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
    Ok(sync(dir).err())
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
    fn a_folder_that_is_a_symlink_is_refused_before_any_chmod() {
        for link in [".pooltime/secrets", ".pooltime"] {
            let home = tempfile::tempdir().unwrap();
            let elsewhere = tempfile::tempdir().unwrap();
            std::fs::set_permissions(elsewhere.path(), std::fs::Permissions::from_mode(0o755))
                .unwrap();
            std::fs::create_dir_all(home.path().join(link).parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(elsewhere.path(), home.path().join(link)).unwrap();
            let e = format!("{:#}", store(home.path()).save(&creds()).unwrap_err());
            assert!(e.contains("symlink"), "{link}: {e}");
            assert!(!e.contains("FAKE"), "{e}");
            assert_eq!(
                mode(elsewhere.path()),
                0o755,
                "{link}: chmodded through the link"
            );
            assert_eq!(
                std::fs::read_dir(elsewhere.path()).unwrap().count(),
                0,
                "{link}: created something through the link"
            );
        }
    }

    #[test]
    fn a_hard_linked_login_or_marker_is_refused() {
        let home = tempfile::tempdir().unwrap();
        let s = store(home.path());
        s.save_from_server(&creds()).unwrap();
        assert!(s.from_server());
        // A second name for the marker: it no longer says the login is the server's.
        let extra = home.path().join("marker-copy");
        std::fs::hard_link(s.marker(), &extra).unwrap();
        assert!(!s.from_server());
        std::fs::remove_file(&extra).unwrap();
        assert!(s.from_server());
        // A second name for the login: not read, nor replaced in place.
        std::fs::hard_link(s.path(), &extra).unwrap();
        let e = err(&s);
        assert!(e.contains("hard links") && e.contains("remove"), "{e}");
        assert!(!e.contains("FAKE"), "{e}");
        let e = format!("{:#}", s.replaceable().unwrap_err());
        assert!(e.contains("hard links"), "{e}");
        assert!(!s.from_server());
    }

    #[test]
    fn a_login_behind_a_symlinked_folder_is_never_read() {
        for link in [".pooltime/secrets", ".pooltime"] {
            let home = tempfile::tempdir().unwrap();
            let elsewhere = tempfile::tempdir().unwrap();
            // A whole .pooltime/secrets elsewhere, with a login and its marker.
            let real = store(elsewhere.path());
            real.save_from_server(&creds()).unwrap();
            let target = elsewhere.path().join(link);
            std::fs::create_dir_all(home.path().join(link).parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(&target, home.path().join(link)).unwrap();
            let s = store(home.path());
            let e = err(&s);
            assert!(e.contains("symlink"), "{link}: {e}");
            assert!(!e.contains("FAKE"), "{e}");
            assert!(!s.from_server(), "{link}");
        }
    }

    #[test]
    fn a_crashed_save_leaves_no_copy_behind() {
        let home = tempfile::tempdir().unwrap();
        let s = store(home.path());
        s.save(&creds()).unwrap();
        let dir = home.path().join(".pooltime/secrets");
        // A pid that can't exist (a crashed save), and pid 1 (always running: a save under way).
        let stale = dir.join(".creds.tmp-999999999-00000000000000ab");
        let live = dir.join(".creds.tmp-1-00000000000000cd");
        let names = || {
            let mut v: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            v.sort();
            v
        };
        let want = [".creds.tmp-1-00000000000000cd", "creds"];
        std::fs::write(&stale, "FAKE copy").unwrap();
        std::fs::write(&live, "FAKE copy").unwrap();
        s.save(&creds()).unwrap();
        assert_eq!(names(), want, "on save");
        std::fs::write(&stale, "FAKE copy").unwrap();
        assert_eq!(s.load().unwrap(), Some(creds()));
        assert_eq!(names(), want, "on load");
    }

    #[test]
    fn a_failed_folder_sync_after_the_rename_is_only_a_warning() {
        let home = tempfile::tempdir().unwrap();
        let s = store(home.path());
        s.save(&creds()).unwrap();
        let got = write_private(s.path(), b"{}", |_| Err(io::Error::other("sync-failed"))).unwrap();
        assert_eq!(got.unwrap().to_string(), "sync-failed");
        assert_eq!(
            std::fs::read(s.path()).unwrap(),
            b"{}",
            "the file was replaced"
        );
        // A failure before the rename is still an error, and leaves the file as it was.
        std::fs::set_permissions(
            home.path().join(".pooltime/secrets"),
            std::fs::Permissions::from_mode(0o500),
        )
        .unwrap();
        let r = write_private(s.path(), b"[]", |_| Ok(()));
        std::fs::set_permissions(
            home.path().join(".pooltime/secrets"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        assert!(r.is_err());
        assert_eq!(std::fs::read(s.path()).unwrap(), b"{}");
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
