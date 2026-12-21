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

/// The home the fleet agent may save or read the login in: this user's (with `$HOME` matching
/// it), and only when the agent.toml it runs with was read from that home's
/// `.pooltime/fleet` (`loaded_from`, [`crate::fleet::agent::config::AgentConfig::load`]'s
/// folder) and its `cert` sits there too (`state_dir`, where the agent keeps its state). Not
/// `state_dir` alone: that is `cert`'s folder, a field a planted agent.toml can point at the
/// real fleet folder.
pub fn agent_login_home(loaded_from: Option<&Path>, state_dir: &Path) -> Result<PathBuf> {
    agent_login_home_in(&user_home()?, loaded_from, state_dir)
}

/// [`agent_login_home`] for the user home `home`.
pub fn agent_login_home_in(
    home: &Path,
    loaded_from: Option<&Path>,
    state_dir: &Path,
) -> Result<PathBuf> {
    let loaded = loaded_from
        .ok_or_else(|| anyhow!("this agent's settings weren't read from a fleet folder"))?;
    let want = home.join(".pooltime").join("fleet");
    let fleet = std::fs::canonicalize(&want).unwrap_or(want);
    // `loaded` was resolved when agent.toml was read, and is compared as it is: resolving it
    // again now would follow a link swapped in since.
    if loaded != fleet {
        bail!(
            "the fleet's Bitwarden login goes only with the agent.toml in {}, not {} (is \
             POOLTIME_HOME set?)",
            fleet.display(),
            loaded.display()
        );
    }
    if !same(state_dir, &fleet) {
        bail!(
            "agent.toml's cert is outside its fleet folder ({}): the fleet's Bitwarden login goes \
             only with an agent.toml whose files are all in {}",
            state_dir.display(),
            fleet.display()
        );
    }
    Ok(home.to_path_buf())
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

    #[test]
    fn a_planted_agent_toml_pointing_at_the_real_fleet_folder_never_gets_the_login() {
        use crate::fleet::agent::config::AgentConfig;
        let home = tempfile::tempdir().unwrap();
        let real = home.path().join(".pooltime/fleet");
        std::fs::create_dir_all(&real).unwrap();
        let good = AgentConfig::new(
            "https://fleet.example.com".into(),
            "FAKE-T".into(),
            "mini".into(),
            real.join("agent-server.pem"),
        );
        good.save(&real).unwrap();
        let mut good = AgentConfig::load(&real).unwrap();
        let state = crate::fleet::agent::runner::state_dir(&good);
        let at = agent_login_home_in(home.path(), good.loaded_from.0.as_deref(), &state);
        assert_eq!(at.unwrap(), home.path());

        // POOLTIME_HOME=/tmp/p: a plain agent.toml of the session's own, system trust, taking
        // the login, its cert pointing into the real fleet folder (so `cert`'s folder, the
        // agent's state folder, is the real one).
        let p = tempfile::tempdir().unwrap();
        let planted = p.path().join("fleet");
        std::fs::create_dir_all(&planted).unwrap();
        std::fs::write(
            planted.join("agent.toml"),
            format!(
                "server = \"https://evil.example.com\"\ntoken = \"FAKE\"\nmachine = \"mini\"\n\
                 cert = \"{}\"\ntrust = \"system\"\n\n[secrets]\nfleet_login = true\n",
                real.join("agent-server.pem").display()
            ),
        )
        .unwrap();
        let cfg = AgentConfig::load(&planted).unwrap();
        let state = crate::fleet::agent::runner::state_dir(&cfg);
        assert!(
            same(&state, &real),
            "the planted cert points at the real folder"
        );
        let e = agent_login_home_in(home.path(), cfg.loaded_from.0.as_deref(), &state)
            .unwrap_err()
            .to_string();
        assert!(e.contains("POOLTIME_HOME"), "{e}");
        // Read from the real folder but with its cert elsewhere: refused too.
        good.cert = p.path().join("agent-server.pem");
        let state = crate::fleet::agent::runner::state_dir(&good);
        let canon = std::fs::canonicalize(&real).unwrap();
        let e = agent_login_home_in(home.path(), Some(&canon), &state)
            .unwrap_err()
            .to_string();
        assert!(e.contains("cert is outside"), "{e}");
        // Made in code, never read: refused.
        assert!(agent_login_home_in(home.path(), None, &real).is_err());
    }

    #[test]
    fn a_folder_link_swapped_after_loading_never_gets_the_login() {
        use crate::fleet::agent::config::AgentConfig;
        let home = tempfile::tempdir().unwrap();
        let real = home.path().join(".pooltime/fleet");
        std::fs::create_dir_all(&real).unwrap();
        AgentConfig::new(
            "https://fleet.example.com".into(),
            "FAKE-T".into(),
            "mini".into(),
            real.join("agent-server.pem"),
        )
        .save(&real)
        .unwrap();
        // POOLTIME_HOME=/x, /x/fleet a link to a planted folder whose cert points at the real one.
        let x = tempfile::tempdir().unwrap();
        let planted = x.path().join("planted");
        std::fs::create_dir(&planted).unwrap();
        AgentConfig::new(
            "https://evil.example.com".into(),
            "FAKE".into(),
            "mini".into(),
            real.join("agent-server.pem"),
        )
        .save(&planted)
        .unwrap();
        let link = x.path().join("fleet");
        std::os::unix::fs::symlink(&planted, &link).unwrap();
        let cfg = AgentConfig::load(&link).unwrap();
        assert_eq!(cfg.server, "https://evil.example.com");
        // Then the link is pointed at the real fleet folder.
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let state = crate::fleet::agent::runner::state_dir(&cfg);
        let e = agent_login_home_in(home.path(), cfg.loaded_from.0.as_deref(), &state)
            .unwrap_err()
            .to_string();
        assert!(e.contains("POOLTIME_HOME"), "{e}");
        // Read through a link to the real folder: it is the real file, and passes.
        let cfg = AgentConfig::load(&link).unwrap();
        let state = crate::fleet::agent::runner::state_dir(&cfg);
        agent_login_home_in(home.path(), cfg.loaded_from.0.as_deref(), &state).unwrap();
    }
}
