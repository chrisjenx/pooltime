//! Fleet peers: stand-in Claude Code session entries for sessions on other machines.
//! Nothing here reads agent config, so the stand-in child process can use it before any config
//! loads.

pub mod entry;
pub mod line;
pub mod standin;
