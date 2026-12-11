//! The plugin host: out-of-process plugins speaking the protocol of `crates/pooltime-plugin`
//! (newline-delimited JSON-RPC over stdio), supervised by the daemon or by `pooltime plugin
//! run`. See `docs/specs/2026-12-11-plugins-and-claude-jobs.md`.
//!
//! The host is generic: it knows sessions, machines, pool read-outs, per-plugin settings,
//! secrets and state, and nothing about what any particular plugin does with them.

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

#[cfg(test)]
mod tests {
    use super::*;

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
