//! Taking over a new name the owner gave this machine (`pooltime fleet rename-machine`): the
//! server says it in every report's answer, the agent writes it into `agent.toml` and restarts
//! at a quiet moment. Until then it goes by the old one, which the server still takes.

use std::path::Path;
use std::time::Duration;

use anyhow::ensure;

use super::config::AgentConfig;
use super::update::Shared;
use crate::cli::update::{installed_bin, this_install};
use crate::fleet::server::auth::valid_name;

const LOOK_EVERY: Duration = Duration::from_secs(10);

/// Wait until the server calls this machine something else than `cfg` does, write that into the
/// `agent.toml` in `dir`, and return once the agent may restart onto it.
pub async fn taken_over(cfg: &AgentConfig, updates: &Shared, dir: &Path) {
    let mut written = cfg.machine.clone();
    let (mut since, mut said) = (None, String::new());
    let mut say = |what: String| {
        if what != said {
            tracing::info!("{what}");
            said = what;
        }
    };
    loop {
        // With a restart due, only looked at: it may be called something else again.
        let wait = match written == cfg.machine {
            true => Duration::MAX,
            false => Duration::ZERO,
        };
        let name = tokio::time::timeout(wait, updates.called(&written)).await;
        let name = name.unwrap_or_else(|_| written.clone());
        if name != written {
            let (d, c, n) = (dir.to_path_buf(), cfg.clone(), name.clone());
            let r = tokio::task::spawn_blocking(move || write(&d, &c, &n)).await;
            match r.map_err(anyhow::Error::from).and_then(|r| r) {
                Ok(()) => written = name,
                Err(e) => {
                    say(format!(
                        "this machine is called {name} now, but agent.toml isn't changed: {e:#}"
                    ));
                    tokio::time::sleep(LOOK_EVERY).await;
                    continue;
                }
            }
        }
        // Called what it was again before it restarted.
        if written == cfg.machine {
            continue;
        }
        // An update under way isn't cut short.
        let lock = this_install().and_then(|(exe, method)| {
            let bin = installed_bin(&method, &exe);
            crate::release::try_lock(bin.parent().unwrap_or(Path::new("/")), dir)
        });
        // One that can't be updated here has no lock to take.
        let why = match lock {
            Ok(None) => "an update is running".to_owned(),
            Ok(Some(_)) | Err(_) => match updates.quiet(false, &mut since).await {
                Ok(_held) => {
                    tracing::info!("this machine is called {written} now: restarting");
                    return;
                }
                Err(why) => why,
            },
        };
        say(format!(
            "this machine is called {written} now: the agent restarts onto it once nothing is cut off ({why})"
        ));
        tokio::time::sleep(LOOK_EVERY).await;
    }
}

/// Put `name` into the `agent.toml` in `dir`, unless the machine joined again since `cfg`.
fn write(dir: &Path, cfg: &AgentConfig, name: &str) -> anyhow::Result<()> {
    ensure!(valid_name(name), "not a machine's name");
    AgentConfig::update(dir, |now| {
        ensure!(
            now.token == cfg.token && now.server == cfg.server,
            "this machine has joined again since"
        );
        now.machine = name.to_owned();
        Ok(())
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_new_name_is_written_and_nothing_else() {
        let d = tempfile::tempdir().unwrap();
        let mut cfg = AgentConfig::new(
            "https://s.example.com".into(),
            "t".into(),
            "old".into(),
            "/c".into(),
        );
        cfg.capacity = Some(7);
        cfg.repos.insert("app".into(), "/git/app".into());
        cfg.save(d.path()).unwrap();
        let updates = Shared::default();
        updates.heard(None);
        updates.name_heard("old".into());
        let wait = Duration::from_millis(50);
        let r = tokio::time::timeout(wait, taken_over(&cfg, &updates, d.path())).await;
        assert!(r.is_err(), "its own name is no news");
        updates.name_heard("new".into());
        let wait = Duration::from_secs(20);
        tokio::time::timeout(wait, taken_over(&cfg, &updates, d.path()))
            .await
            .unwrap();
        let now = AgentConfig::load(d.path()).unwrap();
        cfg.machine = "new".into();
        assert_eq!(now.machine, "new");
        assert_eq!((now.token, now.capacity), (cfg.token.clone(), Some(7)));
        assert_eq!(now.repos, cfg.repos);
    }

    #[test]
    fn a_machine_that_joined_again_keeps_the_name_it_joined_with() {
        let d = tempfile::tempdir().unwrap();
        let cfg = |token: &str, name: &str| {
            AgentConfig::new(
                "https://s.example.com".into(),
                token.into(),
                name.into(),
                "/c".into(),
            )
        };
        cfg("second", "again").save(d.path()).unwrap();
        assert!(write(d.path(), &cfg("first", "old"), "new").is_err());
        assert!(write(d.path(), &cfg("second", "again"), "../x").is_err());
        assert_eq!(AgentConfig::load(d.path()).unwrap().machine, "again");
    }
}
