//! Loopback ports that stay a test's own. Shared by the integration tests ([`super::procs`]) and
//! the library's unit tests (`crate::test_ports`).
//!
//! "Bind port 0, note the port, close it" gives a port from the range the system hands out to
//! every other `bind(0)` and outgoing connection. Thousands of tests do both at once, each in a
//! process of its own under nextest, so now and then one took the port between the close and its
//! use: a daemon then found it taken, or a test talked to another test's server. These ports are
//! below that range (Linux from 32768, macOS from 49152), and each is held with a file lock until
//! the test's process ends, so no two tests on the machine get the same one.

use std::fs::{File, OpenOptions};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::sync::Mutex;
use std::time::Duration;

const FIRST: u16 = 20_000;
/// Up to 27999: the phone app's tests (`TunnelSessionTest.kt`) take theirs from there on.
const COUNT: u16 = 8_000;

/// The locks of the ports this process was given, held until it ends.
static HELD: Mutex<Vec<File>> = Mutex::new(Vec::new());

/// A port nothing listens on, on either loopback, that no other test is given meanwhile.
pub fn reserve() -> u16 {
    // One folder for all runs of this user, whatever their `TMPDIR`, and none shared with another
    // user, who couldn't write to it.
    let uid = unsafe { libc::getuid() };
    let dir = std::path::PathBuf::from(format!("/tmp/pooltime-test-ports-{uid}"));
    std::fs::create_dir_all(&dir).unwrap();
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    // Tests running side by side have neighbouring pids: start each somewhere else.
    let start = std::process::id().wrapping_mul(7919) % u32::from(COUNT);
    for i in 0..COUNT {
        let port = FIRST + ((start + u32::from(i)) % u32::from(COUNT)) as u16;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(port.to_string()))
            .unwrap();
        // A lock this process holds counts too: each open file has its own.
        if lock.try_lock().is_ok() && closed(port) {
            held.push(lock);
            return port;
        }
    }
    panic!("no free port from {FIRST} on");
}

/// Whether a connection to `port` is refused. Asked by connecting, never by binding: a listener,
/// however short-lived, can be inherited by a child another thread starts at that moment.
fn closed(port: u16) -> bool {
    [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    ]
    .into_iter()
    .all(|ip| {
        TcpStream::connect_timeout(&SocketAddr::new(ip, port), Duration::from_secs(1)).is_err()
    })
}
