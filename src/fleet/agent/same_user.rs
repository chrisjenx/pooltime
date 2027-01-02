//! Whether a loopback connection comes from a process of this user.
//!
//! A TCP connection doesn't say who made it, and another user of the machine can connect to
//! `127.0.0.1` too. The kernel knows: on macOS the open sockets of this user's processes (those
//! of other users can't be read, so a match is proof), on Linux the owner of each socket in
//! `/proc/net/tcp`. Anything that can't be told is a no.

use std::net::SocketAddrV4;

/// Whether the connection from `client` to `server`, both on this machine, was made by a process
/// of the user this one runs as. Reads the kernel's tables: call it where blocking is allowed.
pub fn ours(client: SocketAddrV4, server: SocketAddrV4) -> bool {
    imp::ours(client, server)
}

#[cfg(target_os = "macos")]
mod imp {
    use std::net::{Ipv4Addr, SocketAddrV4};

    use libc::{c_int, c_void, pid_t};

    // From <sys/proc_info.h>; the libc crate doesn't have them.
    const PROC_UID_ONLY: u32 = 4;
    const PROC_PIDFDSOCKETINFO: c_int = 3;
    const PROX_FDTYPE_SOCKET: u32 = 2;
    const SOCKINFO_TCP: u32 = 2;
    /// `struct socket_fdinfo`: its size, and where in it `soi_kind` and the TCP `in_sockinfo`
    /// (ports, then addresses) are.
    const SIZE: usize = 792;
    const KIND: usize = 256;
    const FOREIGN_PORT: usize = 264;
    const LOCAL_PORT: usize = 268;
    const FOREIGN_V4: usize = 308;
    const LOCAL_V4: usize = 324;

    /// What `call` writes into a buffer with some room for what appears meanwhile; `call` with
    /// no buffer says how many bytes it needs.
    fn list<T: Copy>(zero: T, call: impl Fn(*mut c_void, c_int) -> c_int) -> Vec<T> {
        let size = std::mem::size_of::<T>();
        let need = usize::try_from(call(std::ptr::null_mut(), 0)).unwrap_or(0);
        if need == 0 {
            return Vec::new();
        }
        let mut out = vec![zero; need / size + 64];
        let room = c_int::try_from(out.len() * size).unwrap_or(0);
        let got = usize::try_from(call(out.as_mut_ptr().cast(), room)).unwrap_or(0);
        out.truncate(got / size);
        out
    }

    pub(super) fn ours(client: SocketAddrV4, server: SocketAddrV4) -> bool {
        // SAFETY: getuid always succeeds; the kernel writes at most `n` bytes at `buf`.
        let pids: Vec<pid_t> = list(0, |buf, n| unsafe {
            libc::proc_listpids(PROC_UID_ONLY, libc::getuid(), buf, n)
        });
        pids.into_iter().any(|pid| {
            let none = libc::proc_fdinfo {
                proc_fd: 0,
                proc_fdtype: 0,
            };
            // SAFETY: as above.
            let fds = list(none, |buf, n| unsafe {
                libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, buf, n)
            });
            fds.iter()
                .filter(|f| f.proc_fdtype == PROX_FDTYPE_SOCKET)
                .any(|f| ends(pid, f.proc_fd) == Some((client, server)))
        })
    }

    /// The two ends, own first, of the TCP socket `fd` of `pid`.
    fn ends(pid: pid_t, fd: i32) -> Option<(SocketAddrV4, SocketAddrV4)> {
        let mut raw = [0u64; SIZE / 8];
        // SAFETY: the buffer is SIZE bytes, aligned as the struct is, and any bytes are valid.
        let n = unsafe {
            libc::proc_pidfdinfo(
                pid,
                fd,
                PROC_PIDFDSOCKETINFO,
                raw.as_mut_ptr().cast(),
                SIZE as c_int,
            )
        };
        if n != SIZE as c_int {
            return None;
        }
        let word = |at: usize| -> [u8; 4] {
            let b = raw[at / 8].to_ne_bytes();
            let i = at % 8;
            [b[i], b[i + 1], b[i + 2], b[i + 3]]
        };
        if u32::from_ne_bytes(word(KIND)) != SOCKINFO_TCP {
            return None;
        }
        // A port in network order is in the first two bytes of its int.
        let end = |ip: usize, port: usize| {
            let p = word(port);
            SocketAddrV4::new(Ipv4Addr::from(word(ip)), u16::from_be_bytes([p[0], p[1]]))
        };
        Some((end(LOCAL_V4, LOCAL_PORT), end(FOREIGN_V4, FOREIGN_PORT)))
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::net::SocketAddrV4;

    pub(super) fn ours(client: SocketAddrV4, server: SocketAddrV4) -> bool {
        // SAFETY: getuid always succeeds.
        let uid = unsafe { libc::getuid() };
        std::fs::read_to_string("/proc/net/tcp")
            .is_ok_and(|t| super::owner(&t, client, server) == Some(uid))
    }
}

/// Who owns the socket from `client` to `server`, in the text of `/proc/net/tcp`.
#[cfg(any(test, not(target_os = "macos")))]
fn owner(table: &str, client: SocketAddrV4, server: SocketAddrV4) -> Option<u32> {
    // An address is its four bytes read as one number of this machine, then the port.
    let hex = |a: SocketAddrV4| {
        let ip = u32::from_ne_bytes(a.ip().octets());
        format!("{ip:08X}:{:04X}", a.port())
    };
    let (client, server) = (hex(client), hex(server));
    table.lines().skip(1).find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        // 01: established. A closed one's owner reads as root's.
        let this = f.get(1) == Some(&client.as_str())
            && f.get(2) == Some(&server.as_str())
            && f.get(3) == Some(&"01");
        this.then(|| f.get(7)?.parse().ok()).flatten()
    })
}

#[cfg(test)]
mod tests {
    use std::net::{SocketAddr, TcpListener, TcpStream};

    use super::*;

    fn v4(a: SocketAddr) -> SocketAddrV4 {
        match a {
            SocketAddr::V4(a) => a,
            SocketAddr::V6(_) => unreachable!(),
        }
    }

    #[test]
    fn a_connection_of_this_process_is_ours_and_no_other_is() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = v4(l.local_addr().unwrap());
        let c = TcpStream::connect(server).unwrap();
        let client = v4(c.local_addr().unwrap());
        assert!(ours(client, server));
        // The other way round is the server's end, open only once it is accepted.
        assert!(!ours(server, client));
        let other = |a: SocketAddrV4| SocketAddrV4::new(*a.ip(), a.port() ^ 1);
        assert!(!ours(other(client), server));
        assert!(!ours(client, other(server)));
        assert!(!ours(
            client,
            SocketAddrV4::new([127, 0, 0, 2].into(), server.port())
        ));
        drop(c);
        assert!(!ours(client, server));
    }

    #[cfg(target_endian = "little")]
    #[test]
    fn the_owner_is_read_from_the_linux_table() {
        let t = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:0D8A 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 11 1
   1: 0100007F:0D8A 0100007F:C001 01 00000000:00000000 00:00000000 00000000  1000        0 12 1
   2: 0100007F:C001 0100007F:0D8A 01 00000000:00000000 00:00000000 00000000  1001        0 13 1
   3: 0100007F:C002 0100007F:0D8A 06 00000000:00000000 00:00000000 00000000     0        0 0 3
";
        let at = |p| SocketAddrV4::new([127, 0, 0, 1].into(), p);
        assert_eq!(owner(t, at(0xC001), at(0x0D8A)), Some(1001));
        assert_eq!(owner(t, at(0x0D8A), at(0xC001)), Some(1000));
        assert_eq!(owner(t, at(0xC002), at(0x0D8A)), None);
        assert_eq!(owner(t, at(0xC003), at(0x0D8A)), None);
    }
}
