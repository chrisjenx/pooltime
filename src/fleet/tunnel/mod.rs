//! Port tunnels: a view opens a machine's loopback dev server through the fleet server.
//!
//! The agent finds the ports its sessions listen on ([`discover`]); each TCP connection the
//! phone accepts becomes a websocket pair (view ↔ server ↔ agent) that the server splices
//! byte for byte, and the agent connects to its own `127.0.0.1:<port>`.

pub mod agent;
pub mod client;
pub mod discover;
pub mod splice;
