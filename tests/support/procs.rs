//! Free ports ([`free_port`]) and child processes. Use these instead of `Command::spawn` /
//! `output`, `assert_cmd`'s `assert()`, or a `TcpListener::bind("127.0.0.1:0")` that is closed.

use std::net::SocketAddr;
use std::process::{Child, Command, Output, Stdio};

/// A loopback port nothing listens on, this test's own until its process ends.
pub fn free_port() -> u16 {
    super::ports::reserve()
}

/// [`free_port`] as a loopback address (a connect to it is refused).
pub fn free_addr() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], free_port()))
}

/// `c.spawn()`, which must work.
pub fn spawn(c: &mut Command) -> Child {
    c.spawn().unwrap()
}

/// `c.output()` through [`spawn`]: stdout and stderr captured (set stdin yourself).
pub fn output(c: &mut Command) -> Output {
    spawn(c.stdout(Stdio::piped()).stderr(Stdio::piped()))
        .wait_with_output()
        .unwrap()
}

/// [`output`] with stdin closed, as an `assert_cmd` assertion.
pub fn assert(c: &mut Command) -> assert_cmd::assert::Assert {
    use assert_cmd::assert::OutputAssertExt;
    output(c.stdin(Stdio::null())).assert()
}
