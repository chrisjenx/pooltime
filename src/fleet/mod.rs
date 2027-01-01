//! Fleet mode: one server, many machines running Claude Code background sessions.
//! Nothing here runs unless a fleet command is used.

pub mod after;
pub mod agent;
pub mod ask;
pub mod asking;
pub mod attach;
pub mod claude;
mod closing;
pub mod dialog;
pub mod git;
pub(crate) mod guess;
pub mod join;
pub mod launcher;
pub mod list;
pub mod looks;
pub mod onboard;
pub mod peers;
pub mod plan;
pub mod prompt;
pub mod prompt_kind;
pub mod proto;
pub mod retry;
pub mod rewind;
pub mod route;
pub mod runs_on;
pub mod selfupdate;
pub mod server;
pub mod service;
pub mod setup;
pub mod ssh;
pub(crate) mod stall;
pub mod sync;
pub mod tls;
pub mod transcript;
pub mod tunnel;
pub mod view;
pub mod words;
