//! Opening a session through the fleet server: the frame protocol between a view and an agent
//! ([`frame`]) and the PTY spawning both ends of it share with the local attach relay ([`pty`]).

pub mod frame;
pub mod host;
pub mod pty;
