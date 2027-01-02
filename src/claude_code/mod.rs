//! Claude Code integration: profile discovery and guarded patching of the
//! JSON files Claude Code itself rewrites (`settings.json`, `.claude.json`),
//! plus the reversible `settings.json` `env` override and the pool's MCP registration in
//! `.claude.json` ([`mcp`]).

mod connect;
mod fable_cache;
pub mod mcp;
pub mod mcp_oauth;
pub(crate) mod pins;
mod profile;
pub mod remote;
pub mod repo_statusline;
mod safe_write;
mod scrub;
mod settings_env;
pub(crate) mod snapshot;
pub mod statusline;

pub use connect::{
    base_url as pool_base_url, catalog, connect, connect_with, disconnect, profile_of,
    spawn_profile_sync, sync_once, SYNC_INTERVAL,
};
pub use fable_cache::rewrite_fable_rows;
pub use pins::{max_context, newest_fable, newest_of_family, Newest};
pub use profile::{discover, Profile};
pub use safe_write::{patch_json, patch_json_keys, patch_json_later, patch_json_mode};
pub(crate) use safe_write::{read_top_key, read_top_key_checked};
pub use scrub::{scrub_legacy_pins, scrub_managed_context};
pub use settings_env::{apply, clear, drop_old_pins, is_connected, EnvBlock, MANAGED_KEYS};
pub use snapshot::snapshot_path;
