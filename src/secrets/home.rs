//! Whose home the fleet account's Bitwarden login lives in: this user's, from the user database
//! (`getpwuid_r`), never only `$HOME` or `POOLTIME_HOME`, which a session can point at a folder
//! of its own (a planted agent.toml or login, or a place to have the login written to).

use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Result};

/// The same folder, however it was spelled (a link to it, a trailing slash).
fn same(a: &Path, b: &Path) -> bool {
    let c = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    c(a) == c(b)
}

/// The home folder from the user database (`passwd`), refusing `env_home` (`$HOME`) when it is
/// set to anywhere else: a run with a stand-in home (a test's, a sandbox's, a session's) never
/// touches the real login, nor puts one where it shouldn't be.
pub fn secrets_home(passwd: Option<PathBuf>, env_home: Option<PathBuf>) -> Result<PathBuf> {
    let home =
        passwd.ok_or_else(|| anyhow!("no home folder for this user in the user database"))?;
    if let Some(env) = env_home {
        if !same(&env, &home) {
            bail!(
                "HOME ({}) is not your home folder ({}): pooltime keeps the Bitwarden login \
                 only there; run it with HOME unchanged",
                env.display(),
                home.display()
            );
        }
    }
    Ok(home)
}

/// This user's home from the user database, `None` when it has none.
pub fn passwd_home() -> Option<PathBuf> {
    crate::fleet::ssh::host::passwd_entry().1
}

/// [`secrets_home`] for this process.
pub fn user_home() -> Result<PathBuf> {
    secrets_home(passwd_home(), crate::config::home_dir())
}

/// `home`'s fleet folder (`~/.pooltime/fleet`), refusing `fleet_dir` (where this run reads
/// agent.toml) when it is anywhere else (`POOLTIME_HOME` set): an agent.toml there could name
/// another server, or be a link to the real one.
pub fn fleet_dir_of(home: &Path, fleet_dir: &Path) -> Result<PathBuf> {
    let want = home.join(".pooltime").join("fleet");
    if !same(fleet_dir, &want) {
        bail!(
            "the fleet's Bitwarden login goes only with the agent.toml in {}, not {} (is \
             POOLTIME_HOME set?)",
            want.display(),
            fleet_dir.display()
        );
    }
    Ok(want)
}

/// The home the fleet agent (whose agent.toml is in `fleet_dir`) may save the login in: this
/// user's, with `$HOME` and the fleet folder both where they belong.
pub fn login_home(fleet_dir: &Path) -> Result<PathBuf> {
    let home = user_home()?;
    fleet_dir_of(&home, fleet_dir)?;
    Ok(home)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_login_is_under_the_users_own_home_never_only_home() {
        let real = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let r = real.path().to_path_buf();
        assert_eq!(secrets_home(Some(r.clone()), None).unwrap(), r);
        assert_eq!(secrets_home(Some(r.clone()), Some(r.clone())).unwrap(), r);
        // The same folder by another path (a link to it) is still it.
        let link = other.path().join("link");
        std::os::unix::fs::symlink(&r, &link).unwrap();
        assert_eq!(secrets_home(Some(r.clone()), Some(link)).unwrap(), r);
        // HOME pointed elsewhere: refused, never used.
        let e = secrets_home(Some(r.clone()), Some(other.path().to_path_buf()))
            .unwrap_err()
            .to_string();
        assert!(e.contains("HOME") && e.contains("unchanged"), "{e}");
        assert!(secrets_home(None, Some(r)).is_err());
    }

    #[test]
    fn the_fleet_folder_must_be_the_homes_own() {
        let home = tempfile::tempdir().unwrap();
        let fleet = home.path().join(".pooltime/fleet");
        std::fs::create_dir_all(&fleet).unwrap();
        assert_eq!(fleet_dir_of(home.path(), &fleet).unwrap(), fleet);
        // Spelled another way, it is still the same folder.
        let spelled = home.path().join(".pooltime/./fleet/");
        assert!(fleet_dir_of(home.path(), &spelled).is_ok());
        // POOLTIME_HOME=/tmp/p: refused, even with agent.toml there linked to the real one.
        let other = tempfile::tempdir().unwrap();
        let p = other.path().join("fleet");
        std::fs::create_dir_all(&p).unwrap();
        std::os::unix::fs::symlink(fleet.join("agent.toml"), p.join("agent.toml")).unwrap();
        let e = fleet_dir_of(home.path(), &p).unwrap_err().to_string();
        assert!(e.contains("POOLTIME_HOME"), "{e}");
    }
}
