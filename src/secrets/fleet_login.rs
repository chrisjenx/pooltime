//! The fleet server's Bitwarden login on a fleet machine: the fleet agent saves what the server
//! hands out (`GET /fleet/v1/secrets/login`) in `~/.pooltime/secrets/creds`, with the same
//! checks as `pooltime secrets setup` ([`FileStore`]), so a new machine runs `pooltime secrets`
//! with no setup step. The server's login wins over one typed here (rotation happens there); a
//! login typed here stays while the server has none. Only a login the agent saved, and still as
//! it saved it ([`FileStore::from_server`]), is taken out again when the server no longer has
//! one. Every
//! change empties `bw`'s state, under `bw.lock`, as setup does. Nothing here logs a value.

use std::path::Path;
use std::time::Duration;

use anyhow::Result;

use super::{bw, CredStore, Creds, FileStore};

/// What [`apply`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied {
    /// The server's login saved (none here, or a different one); `bw`'s state emptied.
    Saved,
    /// This machine already has the server's login: nothing written.
    Unchanged,
    /// The server has none any more: the copy the agent had saved was taken out.
    Removed,
    /// The server has none: the login here (typed here, or none) stays as it is.
    Kept,
    /// Another `pooltime secrets` command is using Bitwarden: nothing changed, try again later.
    Busy,
}

/// How long the agent waits for a running `pooltime secrets` command before trying again later.
pub const LOCK_WAIT: Duration = Duration::from_secs(2);

/// Brings the login in `store` in line with the server's (`server`: `None` when it has none).
/// `bw_state` is `bw`'s state folder, emptied (under its lock, waiting at most `wait`) whenever
/// the login changes. A symlink, a non-file or another user's file at the login's path is
/// refused (an error naming it), never followed or replaced.
pub fn apply(
    store: &FileStore,
    bw_state: &Path,
    server: Option<&Creds>,
    wait: Duration,
) -> Result<Applied> {
    let Some(want) = server else {
        if !store.from_server() {
            // A login typed or put back by hand since: it stays, and so does nothing else claim
            // it is the server's.
            if store.has_marker() {
                store.remove_marker()?;
            }
            return Ok(Applied::Kept);
        }
        let Some(lock) = lock(bw_state, wait)? else {
            return Ok(Applied::Busy);
        };
        // Checked again under the lock: `setup` saves under it too.
        if !store.from_server() {
            return Ok(Applied::Kept);
        }
        let had = store.remove()?;
        bw::clear_state(bw_state, &lock)?;
        return Ok(if had { Applied::Removed } else { Applied::Kept });
    };
    store.replaceable()?;
    // An unreadable file (not a login, loose mode) is replaced; the checks above keep what
    // isn't the agent's to replace.
    if let Ok(Some(have)) = store.load() {
        if &have == want {
            return Ok(Applied::Unchanged);
        }
    }
    let Some(lock) = lock(bw_state, wait)? else {
        return Ok(Applied::Busy);
    };
    // State first: a failed save leaves no state of the old login behind, and is tried again.
    bw::clear_state(bw_state, &lock)?;
    store.save_from_server(want)?;
    Ok(Applied::Saved)
}

/// `bw`'s lock, or `None` when another command kept it past `wait`.
fn lock(bw_state: &Path, wait: Duration) -> Result<Option<bw::StateLock>> {
    match bw::lock_state_within(bw_state, wait) {
        Ok(l) => Ok(Some(l)),
        Err(e) if e.downcast_ref::<bw::Busy>().is_some() => Ok(None),
        Err(e) => Err(e),
    }
}

/// Where this machine's login comes from: `fleet` (saved from the fleet server), `own` (typed
/// here) or `none`. Reads no value.
pub fn local_state(store: &FileStore) -> &'static str {
    match std::fs::symlink_metadata(store.path()) {
        Ok(_) if store.from_server() => "fleet",
        Ok(_) => "own",
        Err(_) => "none",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::store::creds_path;
    use crate::secrets::Secret;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn login(pw: &str) -> Creds {
        Creds {
            client_id: Secret::new("user.FAKE-ID"),
            client_secret: Secret::new("FAKE-SECRET"),
            password: Secret::new(pw),
        }
    }

    struct Machine {
        _home: tempfile::TempDir,
        home: std::path::PathBuf,
        store: FileStore,
        bw: std::path::PathBuf,
    }

    fn machine() -> Machine {
        let home = tempfile::tempdir().unwrap();
        let h = home.path().to_path_buf();
        Machine {
            store: FileStore::new(creds_path(&h)),
            bw: bw::state_dir(&h),
            home: h,
            _home: home,
        }
    }

    impl Machine {
        fn apply(&self, server: Option<&Creds>) -> Result<Applied> {
            apply(&self.store, &self.bw, server, Duration::ZERO)
        }

        /// What `bw` kept of an earlier login.
        fn bw_kept(&self) -> bool {
            self.bw.join("data.json").exists()
        }

        fn bw_keeps_something(&self) {
            std::fs::create_dir_all(&self.bw).unwrap();
            std::fs::write(self.bw.join("data.json"), "{}").unwrap();
        }

        fn mode(&self, p: &Path) -> u32 {
            std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777
        }
    }

    #[test]
    fn a_machine_without_a_login_gets_the_servers_privately() {
        let m = machine();
        m.bw_keeps_something();
        assert_eq!(m.apply(Some(&login("FAKE-PW"))).unwrap(), Applied::Saved);
        assert_eq!(m.store.load().unwrap(), Some(login("FAKE-PW")));
        assert_eq!(m.mode(m.store.path()), 0o600);
        assert_eq!(m.mode(m.store.path().parent().unwrap()), 0o700);
        assert!(m.store.from_server());
        assert_eq!(local_state(&m.store), "fleet");
        assert!(!m.bw_kept(), "bw starts afresh with the new login");
        assert_eq!(m.mode(&m.bw), 0o700);
        // No temp file left behind.
        let mut names: Vec<_> = std::fs::read_dir(m.store.path().parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["bw", "bw.lock", "creds", "creds.from-server"]);
    }

    #[test]
    fn the_same_login_is_never_written_again() {
        let m = machine();
        m.apply(Some(&login("FAKE-PW"))).unwrap();
        let before = std::fs::metadata(m.store.path()).unwrap();
        m.bw_keeps_something();
        assert_eq!(
            m.apply(Some(&login("FAKE-PW"))).unwrap(),
            Applied::Unchanged
        );
        let after = std::fs::metadata(m.store.path()).unwrap();
        assert_eq!(before.ino(), after.ino(), "the file was replaced");
        assert!(m.bw_kept(), "bw's state was emptied for nothing");
        // One typed here that is the same is left as it is (and stays the owner's).
        let m = machine();
        m.store.save(&login("FAKE-PW")).unwrap();
        assert_eq!(
            m.apply(Some(&login("FAKE-PW"))).unwrap(),
            Applied::Unchanged
        );
        assert_eq!(local_state(&m.store), "own");
    }

    #[test]
    fn the_servers_login_replaces_one_typed_here() {
        let m = machine();
        m.store.save(&login("FAKE-OLD")).unwrap();
        assert_eq!(local_state(&m.store), "own");
        m.bw_keeps_something();
        assert_eq!(m.apply(Some(&login("FAKE-NEW"))).unwrap(), Applied::Saved);
        assert_eq!(m.store.load().unwrap(), Some(login("FAKE-NEW")));
        assert!(m.store.from_server());
        assert!(!m.bw_kept());
        // A rotation on the server comes through the same way.
        assert_eq!(m.apply(Some(&login("FAKE-NEWER"))).unwrap(), Applied::Saved);
        assert_eq!(m.store.load().unwrap(), Some(login("FAKE-NEWER")));
    }

    #[test]
    fn a_file_that_is_not_a_login_is_replaced() {
        let m = machine();
        std::fs::create_dir_all(m.store.path().parent().unwrap()).unwrap();
        std::fs::write(m.store.path(), "FAKE-garbage").unwrap();
        std::fs::set_permissions(m.store.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(m.apply(Some(&login("FAKE-PW"))).unwrap(), Applied::Saved);
        assert_eq!(m.store.load().unwrap(), Some(login("FAKE-PW")));
        assert_eq!(m.mode(m.store.path()), 0o600);
    }

    #[test]
    fn a_symlink_is_refused_and_never_followed() {
        let m = machine();
        let elsewhere = tempfile::tempdir().unwrap();
        let target = elsewhere.path().join("creds");
        std::fs::write(&target, "FAKE-theirs").unwrap();
        std::fs::create_dir_all(m.store.path().parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, m.store.path()).unwrap();
        let e = format!("{:#}", m.apply(Some(&login("FAKE-PW"))).unwrap_err());
        assert!(e.contains("symlink"), "{e}");
        assert!(!e.contains("FAKE"), "{e}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "FAKE-theirs");
        assert!(std::fs::symlink_metadata(m.store.path())
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(!m.store.from_server());
        // A linked folder too: nothing is created through it.
        let m = machine();
        std::fs::create_dir_all(m.home.join(".pooltime")).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), m.home.join(".pooltime/secrets")).unwrap();
        let e = format!("{:#}", m.apply(Some(&login("FAKE-PW"))).unwrap_err());
        assert!(e.contains("symlink"), "{e}");
        let names: Vec<_> = std::fs::read_dir(elsewhere.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["creds"]);
    }

    #[test]
    fn a_login_the_server_removed_goes_only_if_the_agent_saved_it() {
        let m = machine();
        m.apply(Some(&login("FAKE-PW"))).unwrap();
        m.bw_keeps_something();
        assert_eq!(m.apply(None).unwrap(), Applied::Removed);
        assert_eq!(m.store.load().unwrap(), None);
        assert!(!m.store.from_server());
        assert!(!m.bw_kept());
        assert_eq!(local_state(&m.store), "none");
        assert_eq!(m.apply(None).unwrap(), Applied::Kept);
        // One typed here stays, even after the agent had saved the server's before it.
        let m = machine();
        m.apply(Some(&login("FAKE-PW"))).unwrap();
        m.store.save(&login("FAKE-MINE")).unwrap();
        assert!(!m.store.from_server());
        assert_eq!(m.apply(None).unwrap(), Applied::Kept);
        assert_eq!(m.store.load().unwrap(), Some(login("FAKE-MINE")));
        // A file put back by hand that differs from what the agent saved (the marker left
        // behind) stays, and the stale marker goes.
        let m = machine();
        m.apply(Some(&login("FAKE-PW"))).unwrap();
        let other = serde_json::json!({
            "client_id": "user.FAKE-ID", "client_secret": "FAKE-SECRET", "password": "FAKE-BACKUP"
        });
        std::fs::write(m.store.path(), other.to_string()).unwrap();
        assert!(m.store.has_marker() && !m.store.from_server());
        assert_eq!(local_state(&m.store), "own");
        assert_eq!(m.apply(None).unwrap(), Applied::Kept);
        assert_eq!(m.store.load().unwrap(), Some(login("FAKE-BACKUP")));
        assert!(!m.store.has_marker());
    }

    #[test]
    fn the_marker_holds_no_value() {
        let m = machine();
        m.apply(Some(&login("FAKE-PW"))).unwrap();
        let mark =
            std::fs::read_to_string(m.home.join(".pooltime/secrets/creds.from-server")).unwrap();
        assert!(mark.starts_with("v1 "), "{mark}");
        assert!(!mark.contains("FAKE"), "{mark}");
        assert_eq!(
            m.mode(&m.home.join(".pooltime/secrets/creds.from-server")),
            0o600
        );
        // Typing a login (setup) drops it.
        m.store.save(&login("FAKE-MINE")).unwrap();
        assert!(!m.store.has_marker());
    }

    #[test]
    fn a_running_secrets_command_is_never_raced() {
        let m = machine();
        m.store.save(&login("FAKE-OLD")).unwrap();
        m.bw_keeps_something();
        let held = bw::lock_state(&m.bw).unwrap();
        assert_eq!(m.apply(Some(&login("FAKE-NEW"))).unwrap(), Applied::Busy);
        assert_eq!(m.store.load().unwrap(), Some(login("FAKE-OLD")));
        assert!(m.bw_kept());
        drop(held);
        assert_eq!(m.apply(Some(&login("FAKE-NEW"))).unwrap(), Applied::Saved);
        // A removal waits the same way.
        let held = bw::lock_state(&m.bw).unwrap();
        assert_eq!(m.apply(None).unwrap(), Applied::Busy);
        assert!(m.store.load().unwrap().is_some());
        drop(held);
        assert_eq!(m.apply(None).unwrap(), Applied::Removed);
    }
}
