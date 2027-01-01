//! The view ended from outside: its terminal window closed (`SIGHUP`) or it was told to stop
//! (`SIGTERM`). It ends as when it is quit, so a dismissal still held is sent.

use std::io;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use tokio::signal::unix::{signal, SignalKind};

static ENDING: AtomicBool = AtomicBool::new(false);
/// Whether keys come from standard input: a terminal when the view started, that can be polled.
/// (Else crossterm reads `/dev/tty`, which can't be everywhere.)
static ON_STDIN: AtomicBool = AtomicBool::new(false);

/// How long the view has to end by itself after a signal: longer than it waits for the server.
const END_WITHIN: Duration = Duration::from_secs(8);

/// Seconds it may take beyond [`END_WITHIN`], for what it still sends.
static MORE: AtomicU64 = AtomicU64::new(0);

/// The end of the view waits up to `more` for something on its way: a signal gives it that long too.
pub(super) fn allow(more: Duration) {
    MORE.store(more.as_secs(), Ordering::Relaxed);
}

/// Set once the view is to end.
pub(super) fn flag() -> &'static AtomicBool {
    &ENDING
}

/// From here on `SIGHUP` and `SIGTERM` set [`flag`] instead of ending the process at once. A
/// second one, or a view that hasn't ended in time, still does.
pub(super) fn watch() -> io::Result<()> {
    // SAFETY: isatty has no preconditions.
    let tty = unsafe { libc::isatty(0) } == 1;
    ON_STDIN.store(tty && !hung(Duration::ZERO), Ordering::Relaxed);
    let mut hup = signal(SignalKind::hangup())?;
    let mut term = signal(SignalKind::terminate())?;
    tokio::spawn(async move {
        let mut next = async || {
            tokio::select! {
                _ = hup.recv() => libc::SIGHUP,
                _ = term.recv() => libc::SIGTERM,
            }
        };
        let first = next().await;
        ENDING.store(true, Ordering::Relaxed);
        // A closing terminal hangs up more than once (its shell passes it on): only a stop counts.
        let again = async { while next().await != libc::SIGTERM {} };
        let late = async {
            let _ = tokio::time::timeout(END_WITHIN, free_a_read()).await;
            tokio::time::sleep(Duration::from_secs(MORE.load(Ordering::Relaxed))).await;
        };
        tokio::select! {
            _ = again => {}
            _ = late => {}
        }
        std::process::exit(128 + first);
    });
    Ok(())
}

/// Once the terminal is gone, let a read of crossterm's that is in the middle of it return: it
/// takes the end of input for "try again" and would never look at [`flag`]. With an empty pipe in
/// the terminal's place there is nothing to read instead. Never ends itself.
async fn free_a_read() {
    if ON_STDIN.load(Ordering::Relaxed) {
        // The signal may come before the terminal goes.
        while !hung(Duration::ZERO) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if let Ok((empty, writer)) = crate::fleet::attach::pty::cloexec_pipe() {
            // SAFETY: plain calls on a descriptor owned here.
            unsafe {
                libc::fcntl(empty.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK);
                libc::dup2(empty.as_raw_fd(), 0);
            }
            // Closed, reading would give the end of input again.
            std::mem::forget(writer);
        }
    }
    std::future::pending().await
}

/// What waiting for the keyboard gave.
#[derive(Debug, PartialEq)]
pub(super) enum Input {
    Ready,
    Quiet,
    /// The terminal is gone, or a signal said to stop.
    Ended,
}

/// Wait up to `wait` for an event. crossterm never returns from reading a terminal that is gone
/// (it takes the end of input for "try again"), so that is looked for before it is asked.
pub(super) fn input(wait: Duration) -> io::Result<Input> {
    if gone(Duration::ZERO) {
        return Ok(Input::Ended);
    }
    if crossterm::event::poll(Duration::ZERO)? {
        return Ok(Input::Ready);
    }
    if wait.is_zero() {
        return Ok(Input::Quiet);
    }
    let ready = if ON_STDIN.load(Ordering::Relaxed) {
        if gone(wait) {
            return Ok(Input::Ended);
        }
        crossterm::event::poll(Duration::ZERO)?
    } else {
        crossterm::event::poll(wait)?
    };
    Ok(if ready { Input::Ready } else { Input::Quiet })
}

/// Whether the view was ended from outside: an error on its terminal is no fault of its own then.
pub(super) fn ended() -> bool {
    gone(Duration::ZERO)
}

/// Whether the view is to end, waiting up to `wait` for that or for something typed.
fn gone(wait: Duration) -> bool {
    let hung = ON_STDIN.load(Ordering::Relaxed) && hung(wait);
    ENDING.load(Ordering::Relaxed) || hung
}

/// Whether the terminal on standard input is gone, waiting up to `wait` for that or for something
/// typed. macOS takes it from the view once the shell it runs in has ended, and then says the
/// descriptor is no good rather than hung up.
fn hung(wait: Duration) -> bool {
    let mut fd = libc::pollfd {
        fd: 0,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one pollfd, and its count.
    let n = unsafe { libc::poll(&mut fd, 1, wait.as_millis() as libc::c_int) };
    n > 0 && fd.revents & (libc::POLLHUP | libc::POLLNVAL | libc::POLLERR) != 0
}
