//! Claude Jobs: Slack DMs for Claude Code sessions that wait on you, on every machine of a pooltime
//! fleet, answerable from Slack. A pooltime plugin that sees pooltime only through the public
//! plugin protocol (`pooltime-plugin`). Setup: `docs/plugins-slack.md`.

pub mod app;
pub mod blocks;
pub mod cards;
pub mod config;
pub mod defer;
pub mod mrkdwn;
pub mod quiet;
pub mod redact;
pub mod slack;

#[cfg(test)]
mod e2e_tests;

use pooltime_plugin::caps;

pub const NAME: &str = "slack";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DESCRIPTION: &str =
    "Claude Jobs: Slack DMs for Claude Code sessions waiting on you, answerable from Slack";
/// What the plugin asks the owner to grant.
pub const CAPABILITIES: &[&str] = &[
    caps::SESSIONS_READ,
    caps::SESSIONS_PEEK,
    caps::SESSIONS_REPLY,
    caps::SESSIONS_CONTROL,
    caps::SESSIONS_START,
    caps::FILES_READ,
    caps::PRESENCE_READ,
];

/// Run the plugin on an already started connection until the host shuts it down.
pub async fn run(plugin: pooltime_plugin::Plugin) -> anyhow::Result<()> {
    app::run_with(plugin, None).await
}

/// Answer the host's `initialize` on stdin/stdout, then [`run`].
pub async fn main_stdio() -> anyhow::Result<()> {
    let plugin = pooltime_plugin::Plugin::start(NAME, VERSION)
        .await
        .map_err(|e| anyhow::anyhow!("plugin handshake: {e}"))?;
    run(plugin).await
}

#[cfg(test)]
mod tests {
    #[test]
    fn capabilities_are_known_and_cover_what_the_plugin_calls() {
        for c in super::CAPABILITIES {
            assert!(pooltime_plugin::caps::ALL.contains(c), "{c}");
        }
        assert_eq!(super::CAPABILITIES.len(), 7);
    }
}
