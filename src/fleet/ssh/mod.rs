//! Shells on other fleet machines through the fleet server (`pooltime ssh`): an SSH server
//! inside each agent that never listens on a socket ([`host`]), reached over a websocket pair
//! the server splices (`src/fleet/server/ssh.rs`), and the client side: OpenSSH's
//! `ProxyCommand` ([`client`]) and the generated `~/.pooltime/ssh/config` ([`config`]). See
//! `docs/superpowers/specs/2026-12-20-fleet-ssh-design.md`.

pub mod client;
pub mod config;
pub mod host;
pub mod hostkey;

/// What the server calls a machine that asks for a shell, in `from`.
pub fn machine_label(name: &str) -> String {
    format!("machine {name}")
}

/// What the server calls an admin view that asks for a shell, in `from`.
pub fn view_label(name: &str) -> String {
    format!("view {name}")
}
