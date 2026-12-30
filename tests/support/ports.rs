//! Loopback ports that stay a test's own. Shared by the integration tests ([`super::procs`]) and
//! the library's unit tests (`crate::test_ports`).
//!
//! "Bind port 0, note the port, close it" gives a port from the range the system hands out to
//! every other `bind(0)` and outgoing connection. Thousands of tests do both at once, each in a
//! process of its own under nextest, so now and then one took the port between the close and its
//! use: a daemon then found it taken, or a test talked to another test's server. These ports are
//! below that range (Linux from 32768, macOS from 49152), and each is held with a file lock until
//! the test's process ends, so no two tests on the machine get the same one.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

const FIRST: u16 = 20_000;
/// Up to 27999: the phone app's tests (`TunnelSessionTest.kt`) take theirs from there on.
const COUNT: u16 = 8_000;

/// The file whose byte `n` is locked by the process that was given port `n`, and the ports this
/// process was given. Never closed, nor opened a second time in this process: closing any
/// descriptor of it would let go of all its locks.
static GIVEN: Mutex<Option<(File, HashSet<u16>)>> = Mutex::new(None);

/// A port nothing listens on, on either loopback, that no other test is given meanwhile.
pub fn reserve() -> u16 {
    let mut given = GIVEN.lock().unwrap_or_else(|e| e.into_inner());
    let (file, mine) = given.get_or_insert_with(|| (lock_file(), HashSet::new()));
    // Tests running side by side have neighbouring pids: start each somewhere else.
    let start = std::process::id().wrapping_mul(7919) % u32::from(COUNT);
    for i in 0..COUNT {
        let port = FIRST + ((start + u32::from(i)) % u32::from(COUNT)) as u16;
        // A process's own locks never refuse it, hence `mine`.
        if !mine.contains(&port) && lock(file, port) && closed(port) {
            mine.insert(port);
            return port;
        }
    }
    panic!("no free port from {FIRST} on");
}

/// One file for all runs of this user, whatever their `TMPDIR` (which serves where `/tmp` can't
/// be written to), and none shared with another user, who couldn't open it.
fn lock_file() -> File {
    // SAFETY: getuid has no preconditions and never fails.
    let name = format!("pooltime-test-ports-{}.lock", unsafe { libc::getuid() });
    let open = |dir: &Path| {
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(&name))
    };
    open(Path::new("/tmp"))
        .or_else(|_| open(&std::env::temp_dir()))
        .unwrap()
}

/// Locks byte `port` of `file` until this process ends. A record lock: one open file serves all
/// ports, and children don't inherit it.
fn lock(file: &File, port: u16) -> bool {
    // SAFETY: a zeroed flock is valid, and it outlives the call; the descriptor is open.
    unsafe {
        let mut l: libc::flock = std::mem::zeroed();
        l.l_type = libc::F_WRLCK as _;
        l.l_whence = libc::SEEK_SET as _;
        l.l_start = port.into();
        l.l_len = 1;
        libc::fcntl(file.as_raw_fd(), libc::F_SETLK, &l) == 0
    }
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
