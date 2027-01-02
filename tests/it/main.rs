//! pooltime's integration tests, linked into one test binary (`cargo test --test it`) instead of
//! one binary per file: far less link time and disk. Each former `tests/<name>.rs` is the module
//! `<name>`; filter with `cargo test --test it <name>::`.
//!
//! Under `cargo test` the modules share one process, so nothing here mutates the process
//! environment: child commands get their environment via `Command::env`. A test that needs a port
//! nothing listens on takes it from [`support::procs::free_port`].

#[path = "../support/mod.rs"]
mod support;

mod accounts_transfer;
mod alone;
mod analytics;
mod ask_page;
mod attach;
mod claude_code;
mod claude_code_connect;
mod claude_code_settings;
mod claude_compat;
mod cli;
mod client_keys;
mod codex_discovery;
mod codex_translate_req;
mod codex_translate_stream;
mod compression;
mod count_tokens;
mod dialog_hook;
mod docs;
mod fleet_agent;
mod fleet_app;
mod fleet_launcher;
mod fleet_list_arrow;
mod fleet_list_lost_picture;
mod fleet_list_page;
mod fleet_list_press;
mod fleet_list_row;
mod fleet_list_take_over;
mod fleet_move;
mod fleet_moves;
mod fleet_peer;
mod fleet_push;
mod fleet_removals;
mod fleet_rename;
mod fleet_rig;
mod fleet_route;
mod fleet_server;
mod fleet_ssh;
mod fleet_sync;
mod fleet_uploads;
mod fleet_view;
mod import_bro;
mod journal;
mod mcp;
mod mgmt_api;
mod mobile_fixtures;
mod mobile_requests;
mod models_route;
mod move_e2e;
mod plugin_cli;
mod proxy_anthropic;
mod proxy_openai;
mod remote_admin;
mod routing;
mod routing_preview;
mod service;
mod setup_doctor;
mod state_sync;
mod supervisor;
mod tunnel;
mod view_crash;
mod view_ends;
mod view_profiles;
mod view_upgrade;
