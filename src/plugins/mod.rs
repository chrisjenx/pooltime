//! The plugin host: out-of-process plugins speaking the protocol of `crates/pooltime-plugin`
//! (newline-delimited JSON-RPC over stdio), supervised by the daemon or by `pooltime plugin
//! run`. See `docs/specs/2026-12-11-plugins-and-claude-jobs.md`.
//!
//! The host is generic: it knows sessions, machines, pool read-outs, per-plugin settings,
//! secrets and state, and nothing about what any particular plugin does with them.

pub mod builtin;
pub mod config;
pub mod conn;
pub mod diff;
pub mod hub;
pub mod kv;
pub mod logfile;
pub mod manifest;
pub mod presence;
pub mod secrets;
pub mod source;
pub mod supervisor;

use std::path::PathBuf;

use crate::config::Paths;

/// A plugin name: 1-32 characters of `a-z`, `0-9` and `-`.
pub fn valid_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `<home>/plugins/<name>`: the plugin's KV file and data directory live here.
pub fn plugin_dir(paths: &Paths, name: &str) -> PathBuf {
    paths.home.join("plugins").join(name)
}

/// `<home>/plugins/<name>/data`: the `data_dir` handed to the plugin.
pub fn data_dir(paths: &Paths, name: &str) -> PathBuf {
    plugin_dir(paths, name).join("data")
}

/// `logs/plugin-<name>.log`.
pub fn log_path(paths: &Paths, name: &str) -> PathBuf {
    paths.logs.join(format!("plugin-{name}.log"))
}

/// `run/plugin-<name>.lock`: one instance of a plugin per machine (D3).
pub fn lock_path(paths: &Paths, name: &str) -> PathBuf {
    paths.run.join(format!("plugin-{name}.lock"))
}

/// `run/plugin-<name>.status.json`.
pub fn status_path(paths: &Paths, name: &str) -> PathBuf {
    paths.run.join(format!("plugin-{name}.status.json"))
}

/// Unix milliseconds now.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The daemon's plugin host, stopped with [`HostHandle::shutdown`] (or aborted on drop, which
/// kills the plugins).
pub struct HostHandle {
    stop: tokio::sync::watch::Sender<bool>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl HostHandle {
    /// Stop every plugin cleanly, within a bound.
    pub async fn shutdown(mut self) {
        let _ = self.stop.send(true);
        if let Some(mut t) = self.task.take() {
            if tokio::time::timeout(std::time::Duration::from_secs(15), &mut t)
                .await
                .is_err()
            {
                t.abort();
            }
        }
    }
}

impl Drop for HostHandle {
    fn drop(&mut self) {
        if let Some(t) = &self.task {
            t.abort();
        }
    }
}

/// Run the plugin host for the daemon: every few seconds `config.toml` is read again; while a
/// plugin is enabled the session source is open (`[plugins] source`, with `server` the fleet
/// server this daemon runs) and the enabled plugins run.
pub fn spawn_host(
    paths: Paths,
    server: Option<source::select::FleetServerRef>,
    timing: supervisor::Timing,
) -> HostHandle {
    let (stop, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(host_loop(paths, server, timing, rx));
    HostHandle {
        stop,
        task: Some(task),
    }
}

async fn host_loop(
    paths: Paths,
    server: Option<source::select::FleetServerRef>,
    timing: supervisor::Timing,
    mut stop: tokio::sync::watch::Receiver<bool>,
) {
    use std::sync::Arc;
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("pooltime"));
    let mut current: Option<(config::SourceKind, supervisor::Host)> = None;
    let mut warned: Option<String> = None;
    let mut warn = |msg: String| {
        if warned.as_ref() != Some(&msg) {
            tracing::warn!(error = %msg, "plugin host");
            warned = Some(msg);
        }
    };
    loop {
        match crate::config::Config::load(&paths) {
            Ok(cfg) => {
                let wanted = supervisor::wanted(&cfg);
                let kind = cfg.plugins.source;
                let stale = current
                    .as_ref()
                    .is_some_and(|(k, _)| wanted.is_empty() || *k != kind);
                if stale {
                    if let Some((_, mut h)) = current.take() {
                        h.shutdown().await;
                    }
                }
                if !wanted.is_empty() && current.is_none() {
                    match source::open(kind, &paths, server.as_ref(), "plugins") {
                        Ok(o) => {
                            tracing::info!(source = o.kind, "plugin host started");
                            let env = Arc::new(supervisor::HostEnv {
                                paths: paths.clone(),
                                hub: hub::Hub::new(o.source),
                                services: Arc::new(conn::SystemServices {
                                    paths: paths.clone(),
                                }),
                                timing: timing.clone(),
                                exe: exe.clone(),
                                builtins: builtin::builtins(),
                                echo: false,
                            });
                            current = Some((kind, supervisor::Host::new(env)));
                        }
                        Err(e) => warn(format!("cannot open the session source: {e:#}")),
                    }
                }
                if let Some((_, h)) = current.as_mut() {
                    h.reconcile(&wanted).await;
                }
            }
            Err(e) => warn(format!(
                "config.toml did not load; plugins unchanged: {e:#}"
            )),
        }
        tokio::select! {
            _ = tokio::time::sleep(timing.reload_every) => {}
            _ = stop.wait_for(|s| *s) => break,
        }
    }
    if let Some((_, mut h)) = current.take() {
        h.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, FleetCfg};
    use crate::plugins::supervisor::tests::{plugin, timing, GOOD};
    use crate::plugins::supervisor::Status;
    use std::time::{Duration, Instant};

    async fn until(what: &str, mut f: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !f() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn the_daemon_host_follows_config_toml() {
        let d = tempfile::tempdir().unwrap();
        let paths = Paths::under(&d.path().join("home"));
        paths.ensure().unwrap();
        let fleet_dir = paths.fleet_dir();
        let hosted = crate::fleet::server::Hosted::open(&fleet_dir, &FleetCfg::default()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut server = source::select::FleetServerRef::hosted(&hosted, &fleet_dir);
        server.addr = listener.local_addr().unwrap();
        let fleet = tokio::spawn(async move {
            let _ = hosted.serve_on(listener).await;
        });
        let status = |n: &str| Status::read(&paths, n).unwrap_or_default().state;
        let mut entry = plugin(d.path(), "good", &[], GOOD);
        entry.enabled = false;
        let mut cfg = Config::default();
        cfg.plugins.source = config::SourceKind::FleetServer;
        cfg.plugins.entries.insert("good".into(), entry);
        cfg.save(&paths).unwrap();
        let host = spawn_host(paths.clone(), Some(server.clone()), timing());
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(status("good"), "", "disabled: never started");
        cfg.plugins.entries.get_mut("good").unwrap().enabled = true;
        cfg.save(&paths).unwrap();
        until("running", || status("good") == "running").await;
        // The host minted itself a view token.
        assert!(server
            .auth
            .list()
            .unwrap()
            .iter()
            .any(|t| t.name == "plugins" && t.revoked_at.is_none()));
        cfg.plugins.entries.get_mut("good").unwrap().enabled = false;
        cfg.save(&paths).unwrap();
        until("stopped", || status("good") == "stopped").await;
        cfg.plugins.entries.get_mut("good").unwrap().enabled = true;
        cfg.save(&paths).unwrap();
        until("running again", || status("good") == "running").await;
        host.shutdown().await;
        assert_eq!(status("good"), "stopped");
        fleet.abort();
    }

    #[test]
    fn names_are_short_lowercase_words() {
        for ok in ["a", "session-log", "x1", &"a".repeat(32)] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in ["", "Slack", "a_b", "a b", "../x", &"a".repeat(33), "é"] {
            assert!(!valid_name(bad), "{bad}");
        }
    }
}
