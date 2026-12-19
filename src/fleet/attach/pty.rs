//! Spawning a child on a PTY, for the attach relay (a local `claude attach`, or ssh) and for
//! the agent's attach streams. Descriptors are made and children spawned under one lock
//! ([`FD_LOCK`]) because spawns race in threads.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};

/// Held (written) while descriptors are made and marked close-on-exec, and (read) while a
/// child is spawned, so no child can inherit one in between: an ssh that becomes the shared
/// connection's master lives on in the background, and would keep a PTY or a keeper's pipe
/// open. (macOS has no `pipe2`/`O_CLOEXEC` for these.)
static FD_LOCK: std::sync::RwLock<()> = std::sync::RwLock::new(());

fn set_cloexec(fd: &OwnedFd) {
    // SAFETY: plain fcntl on a descriptor we own.
    unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
}

/// A pipe whose ends are close-on-exec from the start (for every child spawned here).
pub fn cloexec_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let _g = FD_LOCK.write().unwrap_or_else(|e| e.into_inner());
    let mut fds = [0; 2];
    // SAFETY: `fds` has room for the two descriptors pipe returns.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: pipe returned two fresh descriptors that nothing else owns.
    let (r, w) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    set_cloexec(&r);
    set_cloexec(&w);
    Ok((r, w))
}

/// Spawn `cmd` while no descriptor is being made ([`FD_LOCK`]). The child keeps only its
/// stdio and `keep`: anything else it got from this process is closed as it execs. On macOS
/// `Command::spawn` makes its own exec-status pipe in two steps too, outside any lock of ours,
/// and reads it until the child execs; a child forked by another spawn in between would hold
/// that pipe open, and the first spawn would wait for that child to end (a session: forever).
/// So would anything another thread made meanwhile (a `Stdio::piped` waiting for its end).
pub fn spawn_locked(cmd: &mut Command, keep: &'static [RawFd]) -> io::Result<Child> {
    let max = fd_limit();
    // SAFETY: only async-signal-safe calls (fcntl) between fork and exec; runs after any
    // `pre_exec` the caller added, so descriptors it moved into `keep` are left alone.
    unsafe {
        cmd.pre_exec(move || {
            close_on_exec_from(3, max, keep);
            Ok(())
        });
    }
    let _g = FD_LOCK.read().unwrap_or_else(|e| e.into_inner());
    cmd.spawn()
}

/// One past the highest descriptor a child could have been handed (capped: descriptors are
/// numbered from the lowest free, so this many are never all open).
fn fd_limit() -> RawFd {
    // SAFETY: plain query.
    let n = unsafe { libc::getdtablesize() };
    n.clamp(256, 1 << 16)
}

/// Mark every descriptor in `from..max` but `keep` close-on-exec. Between fork and exec: only
/// fcntl, and only where the flag is missing (macOS forbids some changes to guarded ones).
fn close_on_exec_from(from: RawFd, max: RawFd, keep: &[RawFd]) {
    for fd in from..max {
        if keep.contains(&fd) {
            continue;
        }
        // SAFETY: fcntl on a number that may not be open just fails with EBADF.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0 && flags & libc::FD_CLOEXEC == 0 {
                libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
            }
        }
    }
}

/// A PTY (master, slave) of `size`, both close-on-exec.
pub fn open_pty(size: Option<libc::winsize>) -> io::Result<(OwnedFd, OwnedFd)> {
    let _g = FD_LOCK.write().unwrap_or_else(|e| e.into_inner());
    let (mut master, mut slave) = (0, 0);
    let ws = size.as_ref().map_or(std::ptr::null(), |w| w as *const _);
    // SAFETY: both out-pointers are valid; the winsize is only read.
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            ws as *mut _,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openpty returned two fresh descriptors that nothing else owns.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    // The child gets the slave as its stdio (copies without the flag).
    set_cloexec(&master);
    set_cloexec(&slave);
    Ok((master, slave))
}

/// Run the prepared `cmd` with `slave` as its stdio and controlling terminal, in a session of
/// its own. The caller has set its args, environment and working directory.
pub fn spawn_in_pty(cmd: &mut Command, slave: OwnedFd) -> io::Result<Child> {
    cmd.stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave));
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            libc::ioctl(0, libc::TIOCSCTTY as _, 0);
            Ok(())
        });
    }
    spawn_locked(cmd, &[])
}

pub fn winsize(cols: u16, rows: u16) -> libc::winsize {
    libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

/// Resize the PTY whose master is `master` (its child gets SIGWINCH).
pub fn set_size(master: RawFd, cols: u16, rows: u16) {
    let ws = winsize(cols, rows);
    // SAFETY: `ws` is a valid winsize for the ioctl.
    unsafe { libc::ioctl(master, libc::TIOCSWINSZ as _, &ws) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::fd::AsFd;

    fn read_to_end(master: &OwnedFd) -> String {
        let mut f = std::fs::File::from(master.as_fd().try_clone_to_owned().unwrap());
        let mut out = Vec::new();
        let mut buf = [0u8; 256];
        // The master reads EIO once the child (the last slave holder) is gone.
        while let Ok(n) = f.read(&mut buf) {
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    #[test]
    fn pty_child_sees_its_size_and_tty() {
        let (master, slave) = open_pty(Some(winsize(100, 30))).unwrap();
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "stty size; tty -s && echo tty"]);
        let mut child = spawn_in_pty(&mut cmd, slave).unwrap();
        // `cmd` still holds the slave as stdio; release it so the master sees the end.
        drop(cmd);
        let out = read_to_end(&master);
        child.wait().unwrap();
        assert!(out.contains("30 100"), "{out:?}");
        assert!(out.contains("tty"), "{out:?}");
    }

    #[test]
    fn set_size_reaches_the_child() {
        let (master, slave) = open_pty(Some(winsize(80, 24))).unwrap();
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "read x; stty size"]);
        let mut child = spawn_in_pty(&mut cmd, slave).unwrap();
        drop(cmd);
        set_size(master.as_raw_fd(), 120, 40);
        // SAFETY: writing a line to a PTY master we own.
        unsafe { libc::write(master.as_raw_fd(), b"\n".as_ptr().cast(), 1) };
        let out = read_to_end(&master);
        child.wait().unwrap();
        assert!(out.contains("40 120"), "{out:?}");
    }
}
