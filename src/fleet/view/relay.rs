//! The attach relay: a PTY between the user's terminal and `claude attach` (local or over ssh),
//! bytes passed through unchanged except for two keys of ours.

use std::io::{self, Write};
use std::num::NonZeroU16;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::model::{shows_agent_view, strip_ansi};
use crate::util::shell_quote;

pub const DETACH_KEY: u8 = 0x1d;
const LEFT_KEYS: [&[u8]; 2] = [b"\x1b[D", b"\x1bOD"];
const LEFT_WINDOW: Duration = Duration::from_secs(8);
const TAIL_MAX: usize = 4000;
/// `claude attach`'s own key for leaving a session ("ctrl+Z to detach"): it detaches at once
/// from the session's screen, keeping what is typed in the prompt, and never reaches the
/// session itself. In agent view it does not detach; Esc leaves agent view instead.
const CTRL_Z: &[u8] = b"\x1a";
const ESC: &[u8] = b"\x1b";
/// How long `claude attach` gets to leave after Ctrl+Z (it takes about 0.2 s; longer while it
/// is still attaching) before Ctrl+Z is sent once more. It is never hung up or killed after
/// that: a session's attach is only ever left with its own keys, so leaving can never stop
/// or interrupt what the session is doing.
const DETACH_WAIT: Duration = Duration::from_millis(1500);
/// Replies to terminal queries the child sent land after the relay ends; they are dropped
/// until the input has been quiet this long, for at most [`SETTLE_MAX`], instead of being
/// read as typed keys. The terminal answers within milliseconds, so keys typed just after
/// returning are rarely lost.
const SETTLE_QUIET: Duration = Duration::from_millis(40);
const SETTLE_MAX: Duration = Duration::from_millis(150);
/// Modes Claude Code may have set that our own screen does not want: kitty keyboard flags,
/// modifyOtherKeys, bracketed paste, focus reports, mouse reporting, app cursor keys, cursor.
/// Synchronized output (DEC mode 2026): the terminal keeps showing the last frame until the
/// end marker, so switching between the list and a session never shows a blank screen.
pub const SYNC_BEGIN: &[u8] = b"\x1b[?2026h";
pub const SYNC_END: &[u8] = b"\x1b[?2026l";
/// How long a session may take to draw its prompt box before its output is shown anyway.
const HOLD_MAX: Duration = Duration::from_secs(2);
/// A session showing no prompt box (a permission question, a menu) is shown once it has drawn
/// at least [`SHOW_ROWS`] lines and then gone quiet this long, instead of after [`HOLD_MAX`].
const SHOW_IDLE: Duration = Duration::from_millis(120);
const SHOW_ROWS: usize = 4;
/// A session woken from a stop can draw at its old size. For this long after the attach
/// starts, each time the output pauses for [`FIT_SETTLE`] (a frame can arrive in pieces), a
/// prompt box whose rule is not as wide as the screen gets a one-column resize and back, which
/// makes Claude Code redraw at ours ([`MAX_NUDGES`] times at most). A box drawn at our width
/// is shown at once.
const FIT_WATCH: Duration = Duration::from_secs(6);
const FIT_SETTLE: Duration = Duration::from_millis(40);
const MAX_NUDGES: usize = 3;
/// How long the one-column-narrower size is held before the real one is put back.
const NUDGE_HOLD: Duration = Duration::from_millis(60);
/// How long after the real size returns the nudge's redraw stays inside one synchronized frame.
const NUDGE_SETTLE: Duration = Duration::from_millis(200);
/// How often [`warm_ssh`] re-opens a machine's shared connection (it lasts 10 idle minutes).
const WARM_EVERY: Duration = Duration::from_secs(5 * 60);
/// A [`Spare`] younger than this is not used: its shell may not have turned echo off yet.
const SPARE_MIN_AGE: Duration = Duration::from_millis(500);
/// How soon a machine whose spare died gets another.
const SPARE_RETRY: Duration = Duration::from_secs(30);
const RESET_MODES: &[u8] = b"\x1b[<9u\x1b[>4;0m\x1b[?2004l\x1b[?1004l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1015l\x1b[?1l\x1b[?25h\x1b[0m";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// Ctrl+] (or the input closed).
    Detached,
    /// `←` left the session: at an empty prompt at once, else once agent view showed (and Esc
    /// was sent to leave `claude attach`).
    Returned,
    /// The child ended, leaving this last line on screen (for explaining an attach that ended
    /// at once: "No session matching …").
    Exited(String),
}

/// The words of a machine's reported Claude Code command, when each is plain
/// (`[A-Za-z0-9_./=@:+%,-]`, single spaces between) and the first is not an option: an agent must
/// not be able to slip shell syntax or options into what the viewer runs. `env A=1 claude` passes.
pub fn claude_words(claude_cmd: &str) -> Option<Vec<&str>> {
    let plain = |w: &str| {
        w.chars()
            .all(|c| c.is_ascii_alphanumeric() || "_./=@:+%,-".contains(c))
    };
    let words: Vec<&str> = claude_cmd.split(' ').filter(|w| !w.is_empty()).collect();
    let first_ok = words.first().is_some_and(|w| !w.starts_with('-'));
    (first_ok && words.iter().all(|w| plain(w))).then_some(words)
}

/// `ssh [MUX] -t TARGET 'cd CWD 2>/dev/null; CLAUDE attach ID'`, every word quoted: the session's
/// own directory first, since agent view opened in an untrusted directory asks for workspace
/// trust. `mux` is [`ssh_mux_opts`]. None when the command is not plain ([`claude_words`]).
pub fn ssh_argv(
    mux: &[String],
    ssh: &str,
    cwd: &str,
    claude_cmd: &str,
    job_id: &str,
) -> Option<Vec<String>> {
    let cwd = if cwd.is_empty() { "." } else { cwd };
    let claude: Vec<String> = claude_words(claude_cmd)?
        .into_iter()
        .map(shell_quote)
        .collect();
    let remote = format!(
        "cd {} 2>/dev/null; {} attach {}",
        shell_quote(cwd),
        claude.join(" "),
        shell_quote(job_id)
    );
    let mut argv = vec!["ssh".to_string()];
    argv.extend(mux.iter().cloned());
    argv.extend(["-t".into(), "--".into(), ssh.into(), remote]);
    Some(argv)
}

/// Whether a machine's reported ssh target is a plain `[user@]host`: an agent must not be able
/// to slip ssh options (`-oProxyCommand=…`) onto the viewer's machine.
pub fn ssh_target_ok(target: &str) -> bool {
    !target.is_empty()
        && !target.starts_with('-')
        && !target
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\'')
}

/// ssh options that keep one connection per machine open between attaches (`ControlMaster`),
/// so opening a session skips the ssh handshake. Empty when the socket folder can't be made
/// private, which falls back to a fresh connection each time.
pub fn ssh_mux_opts() -> Vec<String> {
    static OPTS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    OPTS.get_or_init(|| {
        // Short and fixed: a control socket's path must fit in 104 bytes.
        let dir = PathBuf::from(format!("/tmp/pooltime-ssh-{}", crate::fsutil::uid()));
        if !crate::fsutil::ensure_private_dir(&dir) {
            return Vec::new();
        }
        [
            "ControlMaster=auto".to_string(),
            format!("ControlPath={}/%C", dir.display()),
            "ControlPersist=10m".into(),
        ]
        .into_iter()
        .flat_map(|o| ["-o".to_string(), o])
        .collect()
    })
    .clone()
}

/// Open the shared ssh connection to `target` in the background, so the first attach there is
/// as quick as the rest. At most once every few minutes per target; failures are ignored (the
/// attach makes its own connection and shows any error).
pub fn warm_ssh(target: &str) {
    if !ssh_target_ok(target) {
        return;
    }
    static WARMED: std::sync::Mutex<Vec<(String, Instant)>> = std::sync::Mutex::new(Vec::new());
    let mux = ssh_mux_opts();
    if mux.is_empty() {
        return;
    }
    {
        let mut warmed = WARMED.lock().unwrap_or_else(|e| e.into_inner());
        warmed.retain(|(_, at)| at.elapsed() < WARM_EVERY);
        if warmed.iter().any(|(t, _)| t == target) {
            return;
        }
        warmed.push((target.to_owned(), Instant::now()));
    }
    let target = target.to_owned();
    std::thread::spawn(move || {
        let _ = Command::new("ssh")
            .args(&mux)
            .args([
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=5",
                "--",
                &target,
                "true",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    });
}

/// `CLAUDE attach ID` run here; None when the command is not plain ([`claude_words`]).
pub fn local_argv(claude_cmd: &str, job_id: &str) -> Option<Vec<String>> {
    let mut argv: Vec<String> = claude_words(claude_cmd)?
        .into_iter()
        .map(String::from)
        .collect();
    argv.extend(["attach".into(), job_id.into()]);
    Some(argv)
}

/// The shell script a [`Spare`] runs: echo off, then a session's folder and id, one per line,
/// become `CLAUDE attach ID` in that folder. Both are read as data, never parsed as shell. None
/// when the command is not plain ([`claude_words`]).
pub fn spare_script(claude_cmd: &str) -> Option<String> {
    let claude: Vec<String> = claude_words(claude_cmd)?
        .into_iter()
        .map(shell_quote)
        .collect();
    Some(format!(
        "stty -echo 2>/dev/null; IFS= read -r d || exit; IFS= read -r id || exit; \
         cd -- \"${{d:-.}}\" 2>/dev/null; exec {} attach \"$id\"",
        claude.join(" ")
    ))
}

/// `ssh [MUX] -o BatchMode=yes -t TARGET "sh -c '<spare_script>'"`: a connection that is up
/// and waiting before any session is chosen. Batch mode: a spare that would need a password or
/// a host key answered just ends (a fresh attach asks the person instead), so nothing typed for
/// the session can ever answer a prompt of ssh's. None when the target or command is not plain.
pub fn spare_argv(mux: &[String], ssh: &str, claude_cmd: &str) -> Option<Vec<String>> {
    if !ssh_target_ok(ssh) {
        return None;
    }
    let remote = format!("sh -c {}", shell_quote(&spare_script(claude_cmd)?));
    let mut argv = vec!["ssh".to_string()];
    argv.extend(mux.iter().cloned());
    argv.extend(["-o", "BatchMode=yes", "-o", "ConnectTimeout=5"].map(String::from));
    argv.extend(["-t".into(), "--".into(), ssh.into(), remote]);
    Some(argv)
}

/// A child in its own PTY: what the relay runs.
pub struct Spawned {
    master: OwnedFd,
    child: Child,
}

/// Start `argv` in a fresh PTY of `size`.
pub fn spawn_pty(
    argv: &[String],
    cwd: Option<&Path>,
    size: Option<libc::winsize>,
) -> io::Result<Spawned> {
    let (master, slave) = open_pty(size)?;
    let child = spawn(argv, cwd, slave)?;
    Ok(Spawned { master, child })
}

/// An ssh connection to a machine, already through its handshake, with a shell waiting to
/// become `claude attach` for whichever session is opened next ([`spare_script`]). Opening a
/// session there then costs only Claude Code's own start-up: `claude agents` is instant
/// because it is already running; this is the nearest the view gets.
pub struct Spare {
    key: String,
    born: Instant,
    run: Option<Spawned>,
}

impl Spare {
    fn spawn(key: String, argv: &[String], size: Option<libc::winsize>) -> io::Result<Spare> {
        Ok(Spare {
            key,
            born: Instant::now(),
            run: Some(spawn_pty(argv, None, size)?),
        })
    }

    fn alive(&mut self) -> bool {
        self.run
            .as_mut()
            .is_some_and(|r| matches!(r.child.try_wait(), Ok(None)))
    }

    /// Hand it the session: whatever it printed so far (login banners) is dropped, the PTY
    /// takes `size`, then the folder and id go in. Fails when either holds a line break.
    pub fn start(
        mut self,
        size: Option<libc::winsize>,
        cwd: &str,
        job_id: &str,
    ) -> io::Result<Spawned> {
        if cwd.contains(['\n', '\r']) || job_id.contains(['\n', '\r']) {
            return Err(io::Error::other("folder or id holds a line break"));
        }
        let run = self.run.take().ok_or_else(|| io::Error::other("spent"))?;
        let m = run.master.as_raw_fd();
        discard_ready(m);
        if let Some(ws) = size {
            // SAFETY: `ws` is a valid winsize for the ioctl.
            unsafe { libc::ioctl(m, libc::TIOCSWINSZ as _, &ws) };
        }
        write_all_fd(m, format!("{cwd}\n{job_id}\n").as_bytes())?;
        Ok(run)
    }
}

impl Drop for Spare {
    fn drop(&mut self) {
        if let Some(mut run) = self.run.take() {
            let _ = run.child.kill();
            let _ = run.child.wait();
        }
    }
}

fn spare_key(ssh: &str, claude_cmd: &str) -> String {
    format!("{ssh}\n{claude_cmd}")
}

struct Spares {
    ready: Vec<Spare>,
    /// When each key last got a spare (spawns are rate-limited by [`SPARE_RETRY`]).
    tried: Vec<(String, Instant)>,
}

static SPARES: std::sync::Mutex<Spares> = std::sync::Mutex::new(Spares {
    ready: Vec::new(),
    tried: Vec::new(),
});

fn spares() -> std::sync::MutexGuard<'static, Spares> {
    SPARES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Keep one [`Spare`] per `(ssh target, Claude Code command)` in `machines` (and none for
/// anything else). Cheap to call on every snapshot. Without a private socket folder for
/// shared connections there are no spares: each would be a full ssh handshake.
pub fn keep_spares(machines: &[(&str, &str)]) {
    let mux = ssh_mux_opts();
    if mux.is_empty() {
        return;
    }
    let mut want: Vec<(String, Vec<String>)> = machines
        .iter()
        .filter_map(|(ssh, cmd)| Some((spare_key(ssh, cmd), spare_argv(&mux, ssh, cmd)?)))
        .collect();
    want.dedup_by(|a, b| a.0 == b.0);
    let mut s = spares();
    let now = Instant::now();
    s.ready
        .retain_mut(|sp| sp.alive() && want.iter().any(|(k, _)| *k == sp.key));
    s.tried
        .retain(|(_, at)| now.duration_since(*at) < SPARE_RETRY);
    for (key, argv) in want {
        if s.ready.iter().any(|sp| sp.key == key) || s.tried.iter().any(|(k, _)| *k == key) {
            continue;
        }
        s.tried.push((key.clone(), now));
        match Spare::spawn(key, &argv, winsize(0)) {
            Ok(sp) => s.ready.push(sp),
            Err(e) => debug_log(&format!("spare not started: {e}")),
        }
    }
}

/// The ready [`Spare`] for this machine, when there is a live one old enough to use.
pub fn take_spare(ssh: &str, claude_cmd: &str) -> Option<Spare> {
    let key = spare_key(ssh, claude_cmd);
    let mut s = spares();
    let i = s.ready.iter().position(|sp| sp.key == key)?;
    if s.ready[i].born.elapsed() < SPARE_MIN_AGE {
        return None;
    }
    let mut sp = s.ready.swap_remove(i);
    sp.alive().then_some(sp)
}

/// Close every [`Spare`] (the view is quitting).
pub fn drop_spares() {
    let ready = std::mem::take(&mut spares().ready);
    drop(ready);
}

/// How an attach starts: a fresh command, or a [`Spare`] handed the session (falling back to
/// `fallback` when the spare can't take it).
pub enum Launch<'a> {
    Fresh {
        argv: &'a [String],
        cwd: Option<&'a Path>,
    },
    Spare {
        spare: Spare,
        cwd: &'a str,
        job_id: &'a str,
        fallback: &'a [String],
    },
}

impl Launch<'_> {
    fn start(self, size: Option<libc::winsize>) -> io::Result<Spawned> {
        match self {
            Launch::Fresh { argv, cwd } => spawn_pty(argv, cwd, size),
            Launch::Spare {
                spare,
                cwd,
                job_id,
                fallback,
            } => spare.start(size, cwd, job_id).or_else(|e| {
                debug_log(&format!("spare unusable ({e}); starting afresh"));
                spawn_pty(fallback, None, size)
            }),
        }
    }
}

/// Ctrl+] as typed: the raw byte, or its kitty keyboard protocol form (`CSI 93;5u`, with any
/// event type) when the session turned that protocol on.
fn is_detach(data: &[u8]) -> bool {
    data.contains(&DETACH_KEY)
        || [&b"\x1b[93;5u"[..], b"\x1b[93;5:1u"]
            .iter()
            .any(|k| data.windows(k.len()).any(|w| w == *k))
}

fn winsize(fd: RawFd) -> Option<libc::winsize> {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    (unsafe { libc::ioctl(fd, libc::TIOCGWINSZ as _, &mut ws) } == 0).then_some(ws)
}

fn open_pty(size: Option<libc::winsize>) -> io::Result<(OwnedFd, OwnedFd)> {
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
    unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    Ok((master, slave))
}

fn spawn(argv: &[String], cwd: Option<&Path>, slave: OwnedFd) -> io::Result<Child> {
    let (prog, args) = argv
        .split_first()
        .ok_or_else(|| io::Error::other("empty command"))?;
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave));
    if let Some(dir) = cwd.filter(|d| d.is_dir()) {
        cmd.current_dir(dir);
    }
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            libc::ioctl(0, libc::TIOCSCTTY as _, 0);
            Ok(())
        });
    }
    cmd.spawn()
}

fn write_all_fd(fd: RawFd, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        // SAFETY: `data` is a valid buffer of the length passed.
        let n = unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) };
        if n < 0 {
            let e = io::Error::last_os_error();
            match e.kind() {
                io::ErrorKind::Interrupted => continue,
                io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                _ => return Err(e),
            }
        }
        data = &data[n as usize..];
    }
    Ok(())
}

fn read_fd(fd: RawFd, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        // SAFETY: `buf` is a valid writable buffer of the length passed.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n >= 0 {
            return Ok(n as usize);
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

fn wait_readable(fds: &mut [libc::pollfd], timeout_ms: i32) {
    // SAFETY: `fds` is a valid array of the length passed. Errors (EINTR) just retry the loop.
    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout_ms) };
}

/// Run `argv` in a fresh PTY, copying `input` to it and its output to `output` until the user
/// detaches, `←` returns to agent view, or the child ends. `size_from` is the terminal whose size
/// the PTY follows (re-read when `winch` is set). `links` is where a remote session's file paths
/// point ([`super::links::rewrite`]).
pub fn run_pty(
    argv: &[String],
    cwd: Option<&Path>,
    io: PtyIo,
    hold: bool,
    links: Option<&str>,
) -> io::Result<End> {
    let run = spawn_pty(argv, cwd, io.size_from.and_then(winsize))?;
    relay(run, io, hold, links)
}

/// [`run_pty`] for a child already started.
fn relay(run: Spawned, io: PtyIo, hold: bool, links: Option<&str>) -> io::Result<End> {
    let Spawned { master, mut child } = run;
    // From here on nothing hangs the child up: should this process die first, the keeper
    // takes the PTY over and asks the child to leave.
    let keeper = Keeper::spawn(master.as_raw_fd());
    let hold_until = hold.then(|| Instant::now() + HOLD_MAX);
    let (end, leave) = match pump(master.as_raw_fd(), io, hold_until, links) {
        Ok((end, leave)) => (Ok(end), leave),
        // Our terminal went away: the session's screen was showing.
        Err(e) => (Err(e), Some(CTRL_Z)),
    };
    // Leaving must not hold up the screen: the child is asked out of the session in the
    // background and its output drained until it goes, however long that takes.
    std::thread::spawn(move || {
        let left = Instant::now();
        let m = master.as_raw_fd();
        if let Some(key) = leave {
            let _ = write_all_fd(m, key);
        }
        if let Some(k) = &keeper {
            k.stand_down();
        }
        if leave == Some(CTRL_Z) && !drain_until(m, &mut child, Some(left + DETACH_WAIT)) {
            // Still attaching when the first one came.
            let _ = write_all_fd(m, CTRL_Z);
        }
        drain_until(m, &mut child, None);
        let _ = child.wait();
        drop(keeper);
        debug_log(&format!(
            "attach child gone {:?} after the relay",
            left.elapsed()
        ));
    });
    end
}

/// Read and drop the child's output until it exits (true) or `deadline` passes.
fn drain_until(m: RawFd, child: &mut Child, deadline: Option<Instant>) -> bool {
    let mut buf = [0u8; 4096];
    loop {
        let left = match deadline {
            Some(d) => match d.checked_duration_since(Instant::now()) {
                Some(left) => left,
                None => return false,
            },
            None => Duration::from_millis(100),
        };
        if matches!(child.try_wait(), Ok(Some(_))) {
            return true;
        }
        let mut p = [libc::pollfd {
            fd: m,
            events: libc::POLLIN,
            revents: 0,
        }];
        wait_readable(&mut p, left.as_millis().clamp(1, 100) as i32);
        if p[0].revents != 0 && !matches!(read_fd(m, &mut buf), Ok(n) if n > 0) {
            return true;
        }
    }
}

/// What a keeper runs: fd 4 is the session's PTY, fd 5 a pipe from the view. A line `-` means
/// the view has already asked the child to leave; the pipe ending without it means the view
/// died with the session open, so the keeper sends Ctrl+Z itself. Either way it then drains
/// the PTY until the child is gone, so the child never gets a hangup.
const KEEPER_SCRIPT: &str =
    "IFS= read -r k <&5; [ \"$k\" = - ] || printf '\\032' >&4; exec cat <&4 >/dev/null 2>&1";

/// A small `sh`, in a session of its own (a closing terminal does not reach it), holding a
/// session's PTY open for as long as the view might not be there to: if the view quits,
/// crashes or loses its terminal while a session is open or still leaving, `claude attach`
/// is asked to leave with its own key instead of being hung up. Killed once the child is gone.
struct Keeper {
    proc: Child,
    /// The view's end of the pipe: closing it (this process dying) wakes the keeper.
    tell: Option<OwnedFd>,
}

impl Keeper {
    fn spawn(master: RawFd) -> Option<Keeper> {
        let mut fds = [0; 2];
        // SAFETY: `fds` has room for the two descriptors pipe returns.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return None;
        }
        // SAFETY: pipe returned two fresh descriptors that nothing else owns.
        let (r, w) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        for fd in [&r, &w] {
            // Only the keeper gets the read end (as fd 5); nothing else spawned gets either.
            unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", KEEPER_SCRIPT])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let read_end = r.as_raw_fd();
        // SAFETY: only async-signal-safe calls between fork and exec.
        unsafe {
            cmd.pre_exec(move || {
                libc::setsid();
                // Above 5 first, so neither copy can land on the other's target.
                let m = libc::fcntl(master, libc::F_DUPFD, 10);
                let p = libc::fcntl(read_end, libc::F_DUPFD, 10);
                if m < 0 || p < 0 || libc::dup2(m, 4) < 0 || libc::dup2(p, 5) < 0 {
                    return Err(io::Error::last_os_error());
                }
                libc::close(m);
                libc::close(p);
                Ok(())
            });
        }
        match cmd.spawn() {
            Ok(proc) => Some(Keeper {
                proc,
                tell: Some(w),
            }),
            Err(e) => {
                debug_log(&format!("no keeper for the attach: {e}"));
                None
            }
        }
    }

    /// The view has asked the child to leave itself.
    fn stand_down(&self) {
        if let Some(t) = &self.tell {
            let _ = write_all_fd(t.as_raw_fd(), b"-\n");
        }
    }
}

impl Drop for Keeper {
    /// Only once the child is gone: the keeper holds nothing else.
    fn drop(&mut self) {
        let _ = self.proc.kill();
        let _ = self.proc.wait();
    }
}

/// Read and drop whatever `fd` already holds, without waiting.
fn discard_ready(fd: RawFd) {
    let mut buf = [0u8; 4096];
    loop {
        let mut p = [libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        }];
        wait_readable(&mut p, 0);
        if p[0].revents & libc::POLLIN == 0 || !matches!(read_fd(fd, &mut buf), Ok(n) if n > 0) {
            return;
        }
    }
}

/// The key that takes `claude attach` out of the session once the relay has returned
/// ([`leave_key`]); None when there is nothing to send (it has gone, or is already leaving).
/// Either way the child is then waited for, never hung up.
type Leave = Option<&'static [u8]>;

/// Ctrl+Z, `claude attach`'s own way out, or Esc when agent view is up (there Ctrl+Z does not
/// detach, and Esc leaves `claude attach`).
fn leave_key(screen: &vt100::Screen) -> &'static [u8] {
    if shows_agent_view(screen.contents().as_bytes()) {
        ESC
    } else {
        CTRL_Z
    }
}

/// The relay's ends: keys come from `input`, the session goes to `output`; `size_from` is the
/// terminal whose size the PTY follows (re-read when `winch` is set).
#[derive(Clone, Copy)]
pub struct PtyIo<'a> {
    pub input: RawFd,
    pub output: RawFd,
    pub size_from: Option<RawFd>,
    pub winch: Option<&'a AtomicBool>,
}

fn pump(
    m: RawFd,
    io: PtyIo,
    hold_until: Option<Instant>,
    links: Option<&str>,
) -> io::Result<(End, Leave)> {
    let PtyIo {
        input,
        output,
        size_from,
        winch,
    } = io;
    let (rows, cols) = size_from
        .and_then(winsize)
        .map_or((24, 80), |w| (w.ws_row, w.ws_col));
    let mut screen = vt100::Parser::new(dim(rows, 24), dim(cols, 80), 0);
    let mut buf = vec![0u8; 65536];
    let mut reveal = Reveal::new(Instant::now(), hold_until);
    let mut nudge = Nudge::default();
    let mut left = LeftWatch::default();
    let mut out = Shown::new(output, hold_until.is_some(), links);
    loop {
        let now = Instant::now();
        if nudge.restore_due(now) {
            if let Some(ws) = size_from.and_then(winsize) {
                set_size(m, &ws);
            }
        }
        if winch.is_some_and(|w| w.swap(false, Ordering::Relaxed)) {
            if let Some(ws) = size_from.and_then(winsize) {
                set_size(m, &ws);
                screen.set_size(dim(ws.ws_row, 24), dim(ws.ws_col, 80));
            }
        }
        let mut fds = [
            libc::pollfd {
                fd: input,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: m,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let busy = reveal.busy() || nudge.busy();
        wait_readable(&mut fds, if busy { 10 } else { 200 });
        let now = Instant::now();
        if reveal.tick(now, screen.screen(), &nudge) {
            if let Some(mut ws) = size_from.and_then(winsize).filter(|w| w.ws_col > 2) {
                // Drawn at another size: narrow by a column and put it back, all inside
                // one synchronized frame, so it redraws at ours.
                ws.ws_col -= 1;
                out.begin()?;
                set_size(m, &ws);
                nudge.start(now);
                debug_log(&format!("attach resize nudge at {}ms", reveal.ms(now)));
            }
        }
        reveal.timeouts(now);
        nudge.expire(now);
        // A partial sequence held back stays for the next read, after our marker.
        out.end_unless(reveal.hold_until.or(nudge.until))?;
        if fds[0].revents != 0 {
            let n = read_fd(input, &mut buf[..1024]).unwrap_or(0);
            if n == 0 {
                return Ok((End::Detached, Some(leave_key(screen.screen()))));
            }
            match typed(&buf[..n], left.pressed(), screen.screen()) {
                Typed::Leave(end, leave) => return Ok((end, leave)),
                Typed::Nothing => continue,
                Typed::Keys { data, left_key } => {
                    if left_key {
                        left.press(Instant::now());
                    }
                    write_all_fd(m, &data)?;
                }
            }
        }
        if fds[1].revents != 0 {
            let n = match read_fd(m, &mut buf) {
                Ok(n) if n > 0 => n,
                _ => return Ok((End::Exited(last_line(screen.screen())), None)),
            };
            let data = &buf[..n];
            out.cap.child(data);
            screen.process(data);
            if left.saw_agent_view(data, Instant::now()) {
                // Agent view is on screen, so the Esc lands there and leaves `claude attach`.
                write_all_fd(m, ESC)?;
                return Ok((End::Returned, None));
            }
            let holding_first = reveal.hold_until.is_some();
            reveal.output(now, screen.screen());
            out.pass(data)?;
            if holding_first {
                out.end_unless(reveal.hold_until.or(nudge.until))?;
            }
        }
    }
}

fn set_size(m: RawFd, ws: &libc::winsize) {
    // SAFETY: `ws` is a valid winsize for the ioctl.
    unsafe { libc::ioctl(m, libc::TIOCSWINSZ as _, ws) };
}

/// When a session is ready to be shown, ending the hold that keeps the list on screen: its
/// prompt box drawn at our width, a screen drawn without one gone quiet, or [`HOLD_MAX`]. Also
/// whether its box needs a resize nudge ([`FIT_WATCH`]).
struct Reveal {
    started: Instant,
    /// Set while the first hold lasts.
    hold_until: Option<Instant>,
    last_out: Option<Instant>,
    /// A screen worth showing without a prompt box is up.
    drawn: bool,
    seen_box: bool,
    /// Whether the box's width was checked since the output last paused.
    fit_checked: bool,
}

impl Reveal {
    fn new(started: Instant, hold_until: Option<Instant>) -> Reveal {
        Reveal {
            started,
            hold_until,
            last_out: None,
            drawn: false,
            seen_box: false,
            fit_checked: true,
        }
    }

    fn ms(&self, t: Instant) -> u128 {
        t.duration_since(self.started).as_millis()
    }

    /// Whether something is due soon, so the relay should wake often.
    fn busy(&self) -> bool {
        self.hold_until.is_some() || !self.fit_checked
    }

    /// Once the output has paused, check the box's width: true when a nudge should start
    /// (drawn at another size, fewer than [`MAX_NUDGES`] so far). A box at any width ends the
    /// first hold.
    fn tick(&mut self, now: Instant, screen: &vt100::Screen, nudge: &Nudge) -> bool {
        let paused = self.last_out.is_some_and(|t| now - t >= FIT_SETTLE);
        if self.fit_checked || !paused || nudge.busy() {
            return false;
        }
        self.fit_checked = true;
        let fits = box_fits(screen);
        if fits.is_some() && self.hold_until.take().is_some() {
            debug_log(&format!(
                "attach shown at {}ms, fits={fits:?}",
                self.ms(now)
            ));
        }
        fits == Some(false) && nudge.count < MAX_NUDGES
    }

    /// End the first hold at [`HOLD_MAX`], or once a screen without a box has gone quiet.
    fn timeouts(&mut self, now: Instant) {
        if self.hold_until.is_some_and(|t| now >= t) {
            self.hold_until = None;
            debug_log(&format!(
                "attach shown at {}ms: no prompt box in time",
                self.ms(now)
            ));
        }
        let quiet = self.last_out.is_some_and(|t| now - t >= SHOW_IDLE);
        if self.hold_until.is_some() && self.drawn && quiet {
            self.hold_until = None;
            debug_log(&format!(
                "attach shown at {}ms: drawn, no prompt box",
                self.ms(now)
            ));
        }
    }

    /// The child wrote and `screen` took it in. A box at our width shows at once; one at
    /// another width waits for the output to pause (it may be a frame still arriving).
    fn output(&mut self, now: Instant, screen: &vt100::Screen) {
        if self.last_out.is_none() {
            debug_log(&format!("attach first output at {}ms", self.ms(now)));
        }
        self.last_out = Some(now);
        self.fit_checked = now - self.started >= FIT_WATCH && self.hold_until.is_none();
        if self.hold_until.is_none() {
            return;
        }
        let fits = box_fits(screen);
        if fits.is_some() && !self.seen_box {
            self.seen_box = true;
            debug_log(&format!(
                "attach prompt box at {}ms, fits={fits:?}",
                self.ms(now)
            ));
        }
        if fits == Some(true) {
            self.hold_until = None;
            debug_log(&format!("attach shown at {}ms", self.ms(now)));
        } else if fits.is_none() {
            self.drawn = drawn_rows(screen) >= SHOW_ROWS;
        }
    }
}

/// A one-column-narrower size held for [`NUDGE_HOLD`], then the real one back; its redraw
/// stays inside one synchronized frame until [`NUDGE_SETTLE`] after that.
#[derive(Default)]
struct Nudge {
    restore_at: Option<Instant>,
    until: Option<Instant>,
    count: usize,
}

impl Nudge {
    fn busy(&self) -> bool {
        self.restore_at.is_some() || self.until.is_some()
    }

    fn start(&mut self, now: Instant) {
        self.until = Some(now + NUDGE_HOLD + NUDGE_SETTLE);
        self.restore_at = Some(now + NUDGE_HOLD);
        self.count += 1;
    }

    /// Whether the real size should go back now (once per nudge).
    fn restore_due(&mut self, now: Instant) -> bool {
        let due = self.restore_at.is_some_and(|t| now >= t);
        if due {
            self.restore_at = None;
        }
        due
    }

    fn expire(&mut self, now: Instant) {
        if self.until.is_some_and(|t| now >= t) {
            self.until = None;
        }
    }
}

/// What a read of typed input does.
#[derive(Debug, PartialEq)]
enum Typed {
    /// The relay ends, the child to be left this way.
    Leave(End, Leave),
    /// Only terminal replies: nothing to send.
    Nothing,
    /// Send `data` to the session; `left_key` when it holds a `←`.
    Keys { data: Vec<u8>, left_key: bool },
}

/// Ctrl+] detaches; `←` alone at an empty prompt returns (our `←` never reaches the session);
/// anything else goes to the session. Once a `←` went to it (`after_left`), terminal replies
/// are dropped: agent view's queries must not arrive as keys.
fn typed(data: &[u8], after_left: bool, screen: &vt100::Screen) -> Typed {
    if is_detach(data) {
        return Typed::Leave(End::Detached, Some(leave_key(screen)));
    }
    let data = if after_left {
        strip_terminal_responses(data)
    } else {
        data.to_vec()
    };
    if data.is_empty() {
        return Typed::Nothing;
    }
    if LEFT_KEYS.contains(&&data[..]) && prompt_is_empty(screen) {
        return Typed::Leave(End::Returned, Some(CTRL_Z));
    }
    let left_key = LEFT_KEYS
        .iter()
        .any(|k| data.windows(k.len()).any(|w| w == *k));
    Typed::Keys { data, left_key }
}

/// After a `←` went to the session: watching its output, for [`LEFT_WINDOW`], for agent view.
#[derive(Default)]
struct LeftWatch {
    at: Option<Instant>,
    tail: Vec<u8>,
}

impl LeftWatch {
    fn pressed(&self) -> bool {
        self.at.is_some()
    }

    fn press(&mut self, now: Instant) {
        self.at = Some(now);
        self.tail.clear();
    }

    /// Take in the session's output; true once agent view shows.
    fn saw_agent_view(&mut self, out: &[u8], now: Instant) -> bool {
        if !self.at.is_some_and(|t| now.duration_since(t) < LEFT_WINDOW) {
            return false;
        }
        self.tail.extend(strip_ansi(out));
        if self.tail.len() > TAIL_MAX {
            self.tail.drain(..self.tail.len() - TAIL_MAX);
        }
        shows_agent_view(&self.tail)
    }
}

/// The session's output on its way to the terminal: file paths pointed at `links`, and, while
/// a synchronized frame of ours is open, the child's own frame markers dropped (they would end
/// ours early).
struct Shown<'a> {
    fd: RawFd,
    holding: bool,
    /// A partial marker held back from the last write.
    carry: Vec<u8>,
    cap: Capture,
    links: Option<&'a str>,
}

impl<'a> Shown<'a> {
    fn new(fd: RawFd, holding: bool, links: Option<&'a str>) -> Shown<'a> {
        Shown {
            fd,
            holding,
            carry: Vec::new(),
            cap: Capture::open(),
            links,
        }
    }

    fn point(&self, b: &[u8]) -> Vec<u8> {
        match self.links {
            Some(base) => super::links::rewrite(b, base),
            None => b.to_vec(),
        }
    }

    /// Open a synchronized frame, unless one is.
    fn begin(&mut self) -> io::Result<()> {
        if !self.holding {
            self.holding = true;
            write_all_fd(self.fd, SYNC_BEGIN)?;
        }
        Ok(())
    }

    /// Close the frame, if one is open and `until` no longer keeps it.
    fn end_unless(&mut self, until: Option<Instant>) -> io::Result<()> {
        if hold_ended(&mut self.holding, until) {
            write_all_fd(self.fd, SYNC_END)?;
        }
        Ok(())
    }

    fn pass(&mut self, out: &[u8]) -> io::Result<()> {
        if self.holding {
            let stripped = strip_split(&mut self.carry, out, &[SYNC_BEGIN, SYNC_END]);
            let shown = self.point(&stripped);
            self.cap.term(&shown);
            write_all_fd(self.fd, &shown)
        } else {
            let held = std::mem::take(&mut self.carry);
            let out = self.point(out);
            self.cap.term(&held);
            self.cap.term(&out);
            write_all_fd(self.fd, &held)?;
            write_all_fd(self.fd, &out)
        }
    }
}

/// Whether a synchronized frame was open and `until` no longer keeps it open; records the close.
fn hold_ended(holding: &mut bool, until: Option<Instant>) -> bool {
    let ended = *holding && until.is_none();
    *holding &= !ended;
    ended
}

/// `carry` then `data` with every `seqs` occurrence removed; a trailing partial match stays in
/// `carry` for the next call.
fn strip_split(carry: &mut Vec<u8>, data: &[u8], seqs: &[&[u8]]) -> Vec<u8> {
    let mut buf = std::mem::take(carry);
    buf.extend_from_slice(data);
    let mut out = Vec::with_capacity(buf.len());
    let mut i = 0;
    'outer: while i < buf.len() {
        if buf[i] == 0x1b {
            for seq in seqs {
                if buf[i..].starts_with(seq) {
                    i += seq.len();
                    continue 'outer;
                }
                if seq.starts_with(&buf[i..]) {
                    carry.extend_from_slice(&buf[i..]);
                    break 'outer;
                }
            }
        }
        out.push(buf[i]);
        i += 1;
    }
    out
}

/// The rows of Claude Code's prompt box: (upper rule, prompt line, lower rule).
fn prompt_box(rows: &[String]) -> Option<(usize, usize)> {
    let lower = rows.iter().rposition(|r| is_rule(r))?;
    let upper = rows[..lower].iter().rposition(|r| is_rule(r))?;
    let prompt = upper + 1;
    (prompt < lower && rows[prompt].trim_start().starts_with('❯')).then_some((prompt, lower))
}

fn screen_rows(screen: &vt100::Screen) -> Vec<String> {
    let (_, cols) = screen.size();
    screen.rows(0, cols.into()).collect()
}

/// Whether the prompt box on screen was drawn at the screen's width: its lower rule (the last
/// rule, under a `❯` line) spans every column. None when there is no such rule. A session
/// drawing at another size leaves a shorter rule, or a wrapped one.
fn box_fits(screen: &vt100::Screen) -> Option<bool> {
    let rows = screen_rows(screen);
    let lower = rows.iter().rposition(|r| is_rule(r))?;
    rows[..lower]
        .iter()
        .any(|r| r.trim_start().starts_with('❯'))
        .then(|| rows[lower].trim_end().chars().count() == usize::from(u16::from(screen.size().1)))
}

/// How many lines of the screen hold something.
fn drawn_rows(screen: &vt100::Screen) -> usize {
    screen_rows(screen)
        .iter()
        .filter(|r| !r.trim().is_empty())
        .count()
}

fn dim(n: u16, default: u16) -> NonZeroU16 {
    NonZeroU16::new(n)
        .or(NonZeroU16::new(default))
        .unwrap_or(NonZeroU16::MIN)
}

/// A horizontal rule of `─`, possibly carrying a label such as the session name
/// (`──── Docs ─`).
fn is_rule(line: &str) -> bool {
    let t = line.trim();
    t.starts_with("───") && t.ends_with('─')
}

/// True when the session's screen shows Claude Code's prompt box with nothing typed in it and
/// the cursor on it: a `❯` line directly under a rule of `─`, a lower rule after it, only blank
/// lines between the `❯` line's text and that rule. Anything else (a dialog, a menu, an
/// overlay, agent view, no box at all) is not confident, so the caller falls back to asking
/// Claude Code to leave.
pub fn prompt_is_empty(screen: &vt100::Screen) -> bool {
    let (_, cols) = screen.size();
    let rows: Vec<String> = screen.rows(0, cols.into()).collect();
    if shows_agent_view(screen.contents().as_bytes()) {
        return false;
    }
    let Some((prompt, lower)) = prompt_box(&rows) else {
        return false;
    };
    // Claude Code hides the terminal cursor and draws its own, so where the real one sits says
    // nothing. Faint text is a placeholder or suggestion, not typed input.
    let typed = |row: usize, from: u16| {
        (from..u16::from(cols)).any(|c| {
            screen
                .cell(row as u16, c)
                .is_some_and(|cell| !cell.contents().trim().is_empty() && !cell.dim())
        })
    };
    let Some(mark) = rows[prompt].find('❯') else {
        return false;
    };
    let after_mark = rows[prompt][..mark].chars().count() as u16 + 1;
    !typed(prompt, after_mark) && (prompt + 1..lower).all(|r| !typed(r, 0))
}

/// `bytes` without terminal replies: DCS and OSC strings (XTVERSION, colour queries), device
/// attributes (`CSI ? .. c`, `CSI > .. c`), cursor reports (`CSI r;c R`), mode reports
/// (`CSI ? .. $ y`) and kitty keyboard flags (`CSI ? .. u`). Keys, including arrows and
/// modified keys, pass through.
pub fn strip_terminal_responses(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != 0x1b {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        match bytes.get(i + 1) {
            Some(b'P' | b']') => {
                // A string ends at ST (`ESC \`) or BEL; one cut short drops the rest.
                let mut j = i + 2;
                while j < bytes.len() && bytes[j] != 0x07 && !bytes[j..].starts_with(b"\x1b\\") {
                    j += 1;
                }
                i = if bytes.get(j) == Some(&0x07) {
                    j + 1
                } else {
                    j + 2
                };
            }
            Some(b'[') => {
                let start = i + 2;
                let mut j = start;
                while j < bytes.len() && (0x20..=0x3f).contains(&bytes[j]) {
                    j += 1;
                }
                let Some(&fin) = bytes.get(j) else {
                    out.extend_from_slice(&bytes[i..]);
                    break;
                };
                let params = &bytes[start..j];
                let private = matches!(params.first(), Some(b'?' | b'>'));
                let reply = match fin {
                    b'c' | b'u' => private,
                    b'y' => private && params.ends_with(b"$"),
                    b'R' => params.iter().all(|c| c.is_ascii_digit() || *c == b';'),
                    _ => false,
                };
                if !reply {
                    out.extend_from_slice(&bytes[i..=j]);
                }
                i = j + 1;
            }
            _ => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    out
}

/// Read and drop what arrives on `fd` until it has been quiet for `quiet`, or `max` passes.
fn discard_input(fd: RawFd, quiet: Duration, max: Duration) {
    let end = Instant::now() + max;
    let mut buf = [0u8; 1024];
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        let mut p = [libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        }];
        wait_readable(&mut p, left.min(quiet).as_millis().max(1) as i32);
        if p[0].revents & libc::POLLIN == 0 {
            return;
        }
        if !matches!(read_fd(fd, &mut buf), Ok(n) if n > 0) {
            return;
        }
    }
}

/// Append a line to the file named by `POOLTIME_VIEW_LOG`, when it is set (attach debugging).
/// `POOLTIME_VIEW_CAPTURE=<path>`: everything an open session sends (`<path>.child`) and what
/// the view passes to the terminal (`<path>.term`), appended, for tracking down display faults.
struct Capture(Option<(std::fs::File, std::fs::File)>);

impl Capture {
    fn open() -> Capture {
        let Some(base) = std::env::var_os("POOLTIME_VIEW_CAPTURE") else {
            return Capture(None);
        };
        let file = |ext: &str| {
            let mut p = base.clone();
            p.push(ext);
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(p)
        };
        Capture(file(".child").and_then(|c| Ok((c, file(".term")?))).ok())
    }

    fn child(&mut self, b: &[u8]) {
        if let Some((c, _)) = &mut self.0 {
            let _ = c.write_all(b);
        }
    }

    fn term(&mut self, b: &[u8]) {
        if let Some((_, t)) = &mut self.0 {
            let _ = t.write_all(b);
        }
    }
}

pub fn debug_log(line: &str) {
    let Some(path) = std::env::var_os("POOLTIME_VIEW_LOG") else {
        return;
    };
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{line}");
    }
}

fn last_line(screen: &vt100::Screen) -> String {
    let (_, cols) = screen.size();
    screen
        .rows(0, cols.into())
        .map(|r| r.trim().to_owned())
        .filter(|r| !r.is_empty())
        .last()
        .unwrap_or_default()
}

static WINCH: AtomicBool = AtomicBool::new(false);

extern "C" fn on_winch(_: libc::c_int) {
    WINCH.store(true, Ordering::Relaxed);
}

/// Drop what the terminal still sends for the session that just ended (replies to its last
/// queries) so it doesn't arrive as keys. Call after the caller's screen is back up, so leaving
/// a session never waits on it.
pub fn settle_input() {
    // SAFETY: isatty has no preconditions.
    if unsafe { libc::isatty(0) } == 1 {
        discard_input(0, SETTLE_QUIET, SETTLE_MAX);
    }
}

/// Attach on the real terminal: raw mode and window-size sync around the relay, everything
/// restored afterwards. The caller runs [`settle_input`] once it has redrawn.
pub fn attach(launch: Launch, links: Option<&str>) -> io::Result<End> {
    // SAFETY: plain termios/sigaction calls on fd 0 with zeroed, then filled, structs.
    let (saved, old_winch) = unsafe {
        let mut saved: libc::termios = std::mem::zeroed();
        let have_tty = libc::tcgetattr(0, &mut saved) == 0;
        if have_tty {
            let mut raw = saved;
            libc::cfmakeraw(&mut raw);
            libc::tcsetattr(0, libc::TCSADRAIN, &raw);
        }
        let mut new: libc::sigaction = std::mem::zeroed();
        new.sa_sigaction = on_winch as extern "C" fn(libc::c_int) as usize;
        let mut old: libc::sigaction = std::mem::zeroed();
        libc::sigaction(libc::SIGWINCH, &new, &mut old);
        (have_tty.then_some(saved), old)
    };
    let started = Instant::now();
    let tty = PtyIo {
        input: 0,
        output: 1,
        size_from: Some(0),
        winch: Some(&WINCH),
    };
    let res = launch
        .start(winsize(0))
        .and_then(|run| relay(run, tty, true, links));
    debug_log(&format!("attach -> {res:?} after {:?}", started.elapsed()));
    // SAFETY: restoring what was saved above.
    unsafe {
        libc::sigaction(libc::SIGWINCH, &old_winch, std::ptr::null_mut());
        if let Some(t) = saved {
            libc::tcsetattr(0, libc::TCSADRAIN, &t);
        }
    }
    let mut out = io::stdout();
    // The caller redraws its own screen and ends this synchronized update.
    let _ = out.write_all(SYNC_BEGIN);
    let _ = out.write_all(b"\x1b[?1049l");
    let _ = out.write_all(RESET_MODES);
    let _ = out.flush();
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    struct Pipe {
        r: OwnedFd,
        w: OwnedFd,
    }

    fn pipe() -> Pipe {
        let mut fds = [0; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        unsafe {
            Pipe {
                r: OwnedFd::from_raw_fd(fds[0]),
                w: OwnedFd::from_raw_fd(fds[1]),
            }
        }
    }

    fn sh(script: &str) -> Vec<String> {
        ["sh", "-c", script].map(String::from).to_vec()
    }

    fn read_until(fd: RawFd, needle: &str) -> String {
        let mut got = Vec::new();
        let mut buf = [0u8; 256];
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end && !String::from_utf8_lossy(&got).contains(needle) {
            let mut p = [libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            }];
            wait_readable(&mut p, 100);
            if p[0].revents != 0 {
                match read_fd(fd, &mut buf) {
                    Ok(n) if n > 0 => got.extend_from_slice(&buf[..n]),
                    _ => break,
                }
            }
        }
        String::from_utf8_lossy(&got).into_owned()
    }

    fn run_in_thread(
        argv: Vec<String>,
        input: RawFd,
        output: RawFd,
    ) -> std::thread::JoinHandle<io::Result<End>> {
        std::thread::spawn(move || run_pty(&argv, None, plain_io(input, output), false, None))
    }

    fn plain_io(input: RawFd, output: RawFd) -> PtyIo<'static> {
        PtyIo {
            input,
            output,
            size_from: None,
            winch: None,
        }
    }

    #[test]
    fn strip_split_removes_markers_even_across_reads() {
        let mut carry = Vec::new();
        let seqs: &[&[u8]] = &[SYNC_BEGIN, SYNC_END];
        let a = strip_split(&mut carry, b"ab\x1b[?2026hcd\x1b[?20", seqs);
        assert_eq!(a, b"abcd");
        assert_eq!(carry, b"\x1b[?20");
        let b = strip_split(&mut carry, b"26lef\x1b[1m", seqs);
        assert_eq!(b, b"ef\x1b[1m");
        assert!(carry.is_empty());
    }

    #[test]
    fn the_session_is_shown_once_its_prompt_box_is_drawn() {
        // The child draws in frames of its own; ours ends only when the box is there.
        let script = format!(
            "printf 'loading\\033[?2026l'; sleep 0.3; printf '\\r\\n{rule}\\r\\n\\342\\235\\257 \\r\\n{rule}\\r\\n'; sleep 0.3; echo DONE; stty raw -echo; head -c 1 >/dev/null",
            rule = "─".repeat(10).replace('─', "\\342\\224\\200")
        );
        let (input, output) = (pipe(), pipe());
        let h = std::thread::spawn({
            let (i, o) = (input.r.as_raw_fd(), output.w.as_raw_fd());
            move || run_pty(&sh(&script), None, plain_io(i, o), true, None)
        });
        let got = read_until(output.r.as_raw_fd(), "DONE");
        write_all_fd(input.w.as_raw_fd(), &[DETACH_KEY]).unwrap();
        h.join().unwrap().unwrap();
        let end = got.find("\x1b[?2026l").expect("hold ended");
        assert!(got.find("loading").unwrap() < end);
        assert!(got.find('❯').unwrap() < end, "ended after the box: {got:?}");
        assert_eq!(
            got.matches("\x1b[?2026l").count(),
            1,
            "the child's marker was dropped"
        );
    }

    #[test]
    fn a_sequence_cut_where_the_hold_ends_stays_whole() {
        let rule = "─".repeat(10).replace('─', "\\342\\224\\200");
        let script = format!(
            "printf '{rule}\\r\\n\\342\\235\\257 \\r\\n{rule}\\r\\n\\033['; sleep 0.3; printf '1mX'; sleep 0.3; echo DONE; stty raw -echo; head -c 1 >/dev/null"
        );
        let (input, output) = (pipe(), pipe());
        let h = std::thread::spawn({
            let (i, o) = (input.r.as_raw_fd(), output.w.as_raw_fd());
            move || run_pty(&sh(&script), None, plain_io(i, o), true, None)
        });
        let got = read_until(output.r.as_raw_fd(), "DONE");
        write_all_fd(input.w.as_raw_fd(), &[DETACH_KEY]).unwrap();
        h.join().unwrap().unwrap();
        let end = got.find("\x1b[?2026l").expect("hold ended");
        let bold = got.find("\x1b[1mX").expect("sequence kept whole");
        assert!(end < bold, "{got:?}");
    }

    #[test]
    fn ctrl_close_bracket_detaches() {
        let (input, output) = (pipe(), pipe());
        let h = run_in_thread(
            sh("stty raw -echo; echo UP; head -c 1 >/dev/null"),
            input.r.as_raw_fd(),
            output.w.as_raw_fd(),
        );
        assert!(read_until(output.r.as_raw_fd(), "UP").contains("UP"));
        write_all_fd(input.w.as_raw_fd(), &[DETACH_KEY]).unwrap();
        assert_eq!(h.join().unwrap().unwrap(), End::Detached);
    }

    #[test]
    fn input_reaches_the_child_and_exit_ends_the_relay() {
        let (input, output) = (pipe(), pipe());
        let h = run_in_thread(
            sh("read x; echo got:$x"),
            input.r.as_raw_fd(),
            output.w.as_raw_fd(),
        );
        write_all_fd(input.w.as_raw_fd(), b"hi\n").unwrap();
        assert!(read_until(output.r.as_raw_fd(), "got:hi").contains("got:hi"));
        assert_eq!(h.join().unwrap().unwrap(), End::Exited("got:hi".into()));
    }

    #[test]
    fn left_arrow_into_agent_view_sends_escape_and_hides_the_frame() {
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let script = format!(
            "stty raw -echo; echo READY; dd bs=3 count=1 >/dev/null 2>&1; \
             printf '\\033[2Jenter \\033[2mto\\033[0m   return'; \
             dd bs=1 count=1 2>/dev/null | od -An -tx1 > {}",
            got.display()
        );
        let (input, output) = (pipe(), pipe());
        let h = run_in_thread(sh(&script), input.r.as_raw_fd(), output.w.as_raw_fd());
        read_until(output.r.as_raw_fd(), "READY");
        write_all_fd(input.w.as_raw_fd(), b"\x1b[D").unwrap();
        assert_eq!(h.join().unwrap().unwrap(), End::Returned);
        drop(output.w);
        let mut rest = String::new();
        std::fs::File::from(output.r)
            .read_to_string(&mut rest)
            .unwrap();
        assert!(!rest.contains("return"), "frame leaked: {rest:?}");
        for _ in 0..50 {
            if std::fs::read_to_string(&got).is_ok_and(|s| s.contains("1b")) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!(
            "the child never saw Esc: {:?}",
            std::fs::read_to_string(&got)
        );
    }

    #[test]
    fn returning_does_not_wait_for_the_child() {
        let script = "stty raw -echo; echo READY; dd bs=3 count=1 >/dev/null 2>&1; \
                      printf 'enter to return'; dd bs=1 count=1 >/dev/null 2>&1; sleep 5";
        let (input, output) = (pipe(), pipe());
        let h = run_in_thread(sh(script), input.r.as_raw_fd(), output.w.as_raw_fd());
        read_until(output.r.as_raw_fd(), "READY");
        let t = Instant::now();
        write_all_fd(input.w.as_raw_fd(), b"\x1b[D").unwrap();
        assert_eq!(h.join().unwrap().unwrap(), End::Returned);
        assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    }

    fn screen_of(bytes: &str) -> vt100::Parser {
        let mut p = vt100::Parser::new(dim(12, 12), dim(40, 40), 0);
        p.process(bytes.as_bytes());
        p
    }

    const RULE: &str = "────────────────────────────────────────";

    /// A Claude Code screen: output, prompt box with `inside` lines, status line; the cursor is
    /// left on the box's `row`-th line.
    fn session(inside: &[&str], cursor_line: usize) -> String {
        let mut s = format!("\x1b[2J\x1b[Hsome output\r\n\r\n{RULE}\r\n");
        for (i, l) in inside.iter().enumerate() {
            let lead = if i == 0 { "❯ " } else { "  " };
            s.push_str(&format!("{lead}{l}\r\n"));
        }
        s.push_str(&format!("{RULE}\r\n  ? for shortcuts"));
        // The prompt line is row 4 (1-based).
        s.push_str(&format!("\x1b[{};3H", 4 + cursor_line));
        s
    }

    #[test]
    fn empty_prompt_is_detected_wherever_the_cursor_was_left() {
        assert!(prompt_is_empty(screen_of(&session(&[""], 0)).screen()));
        assert!(prompt_is_empty(
            screen_of(&session(&["  ", ""], 0)).screen()
        ));
        // Claude Code parks the hidden cursor elsewhere after redrawing its status line.
        assert!(prompt_is_empty(screen_of(&session(&[""], 3)).screen()));
    }

    #[test]
    fn a_faint_suggestion_is_still_an_empty_prompt() {
        let s = session(&["\x1b[2mtry: run the tests\x1b[22m"], 0);
        assert!(prompt_is_empty(screen_of(&s).screen()), "{s:?}");
    }

    #[test]
    fn a_rule_labelled_with_the_session_name_still_frames_the_prompt() {
        let labelled = format!("{} Docs: tidy README ─", &RULE[..20 * '─'.len_utf8()]);
        let s = session(&[""], 0).replacen(RULE, &labelled, 1);
        assert!(prompt_is_empty(screen_of(&s).screen()), "{s}");
    }

    #[test]
    fn typed_text_is_not_an_empty_prompt() {
        assert!(!prompt_is_empty(
            screen_of(&session(&["fix the bug"], 0)).screen()
        ));
        assert!(!prompt_is_empty(
            screen_of(&session(&["first line", "second line"], 1)).screen()
        ));
        assert!(!prompt_is_empty(
            screen_of(&session(&["", "second line"], 0)).screen()
        ));
    }

    #[test]
    fn dialogs_and_agent_view_are_not_an_empty_prompt() {
        let dialog = format!(
            "\x1b[2J\x1b[HBash command\r\n  ls\r\n{RULE}\r\n Do you want to proceed?\r\n ❯ 1. Yes\r\n   2. No"
        );
        assert!(!prompt_is_empty(screen_of(&dialog).screen()));
        let agent =
            format!("\x1b[2J\x1b[H  Sessions\r\n{RULE}\r\n❯ \r\n{RULE}\r\n  enter to return");
        assert!(!prompt_is_empty(screen_of(&agent).screen()));
        assert!(!prompt_is_empty(screen_of("plain text").screen()));
    }

    #[test]
    fn left_arrow_at_an_empty_prompt_returns_at_once_and_never_hangs_up() {
        let dir = tempfile::tempdir().unwrap();
        let (got, alive) = (dir.path().join("got"), dir.path().join("alive"));
        let draw = session(&[""], 0)
            .replace('\x1b', "\\033")
            .replace("\r\n", "\\r\\n");
        // This child ignores Ctrl+Z, as an attach still attaching would; it reads two keys,
        // then lives on a while.
        let script = format!(
            "stty raw -echo; printf '{draw}'; printf '\\033%s\\033[10;1HREADY\\033%s' 7 8; \
             dd bs=1 count=2 2>/dev/null | od -An -tx1 > {}; sleep 1; echo yes > {}",
            got.display(),
            alive.display()
        );
        let (input, output) = (pipe(), pipe());
        let h = run_in_thread(sh(&script), input.r.as_raw_fd(), output.w.as_raw_fd());
        read_until(output.r.as_raw_fd(), "READY");
        let t = Instant::now();
        write_all_fd(input.w.as_raw_fd(), b"\x1b[D").unwrap();
        assert_eq!(h.join().unwrap().unwrap(), End::Returned);
        assert!(
            t.elapsed() < Duration::from_millis(500),
            "{:?}",
            t.elapsed()
        );
        // Afterwards it gets Ctrl+Z, and as it stayed, Ctrl+Z once more: never `←` or an Esc
        // that could reach the session, and no hangup however long it stays.
        for _ in 0..40 {
            if alive.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let bytes = std::fs::read_to_string(&got).unwrap();
        assert_eq!(bytes.split_whitespace().collect::<Vec<_>>(), ["1a", "1a"]);
        assert!(alive.exists(), "the child was hung up");
    }

    /// A child that writes the first byte it reads, in hex, to a file, then exits.
    fn first_key_to(got: &Path, ready_draw: &str) -> Vec<String> {
        sh(&format!(
            "stty raw -echo; printf '{ready_draw}'; printf '\\033%s\\033[10;1HREADY\\033%s' 7 8; \
             dd bs=1 count=1 2>/dev/null | od -An -tx1 > {}; sleep 0.2",
            got.display()
        ))
    }

    fn wait_for_file(got: &Path) -> String {
        for _ in 0..30 {
            if let Ok(s) = std::fs::read_to_string(got).map(|s| s.trim().to_owned()) {
                if !s.is_empty() {
                    return s;
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("nothing written to {got:?}");
    }

    #[test]
    fn a_session_that_leaves_on_ctrl_z_gets_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let draw = session(&[""], 0)
            .replace('\x1b', "\\033")
            .replace("\r\n", "\\r\\n");
        let (input, output) = (pipe(), pipe());
        let h = run_in_thread(
            first_key_to(&got, &draw),
            input.r.as_raw_fd(),
            output.w.as_raw_fd(),
        );
        read_until(output.r.as_raw_fd(), "READY");
        write_all_fd(input.w.as_raw_fd(), b"\x1b[D").unwrap();
        assert_eq!(h.join().unwrap().unwrap(), End::Returned);
        assert_eq!(wait_for_file(&got), "1a");
    }

    #[test]
    fn ctrl_close_bracket_asks_the_session_to_detach() {
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let (input, output) = (pipe(), pipe());
        let h = run_in_thread(
            first_key_to(&got, ""),
            input.r.as_raw_fd(),
            output.w.as_raw_fd(),
        );
        read_until(output.r.as_raw_fd(), "READY");
        let t = Instant::now();
        write_all_fd(input.w.as_raw_fd(), &[DETACH_KEY]).unwrap();
        assert_eq!(h.join().unwrap().unwrap(), End::Detached);
        assert!(t.elapsed() < Duration::from_millis(500));
        assert_eq!(wait_for_file(&got), "1a");
    }

    /// `n` rule characters, as `printf` octal escapes.
    fn rule(n: usize) -> String {
        "\\342\\224\\200".repeat(n)
    }

    /// `rule_cols` wide rules around an empty prompt, on a PTY `cols` wide that reports each
    /// SIGWINCH; what the relay passed on, until DONE.
    fn run_box(cols: u16, rule_cols: usize) -> String {
        let r = rule(rule_cols);
        run_drawing(
            cols,
            &format!("printf '{r}\\r\\n\\342\\235\\257 \\r\\n{r}\\r\\n'"),
        )
    }

    fn run_drawing(cols: u16, draw: &str) -> String {
        let script = format!(
            "trap 'printf WINCH' WINCH; {draw}; \
             i=0; while [ $i -lt 12 ]; do sleep 0.1; i=$((i+1)); done; echo DONE; stty raw -echo; head -c 1 >/dev/null"
        );
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        ws.ws_row = 20;
        ws.ws_col = cols;
        let (size_m, _size_s) = open_pty(Some(ws)).unwrap();
        let (input, output) = (pipe(), pipe());
        let h = std::thread::spawn({
            let (i, o, z) = (
                input.r.as_raw_fd(),
                output.w.as_raw_fd(),
                size_m.as_raw_fd(),
            );
            move || {
                let io = PtyIo {
                    input: i,
                    output: o,
                    size_from: Some(z),
                    winch: None,
                };
                run_pty(&sh(&script), None, io, true, None)
            }
        });
        let got = read_until(output.r.as_raw_fd(), "DONE");
        write_all_fd(input.w.as_raw_fd(), &[DETACH_KEY]).unwrap();
        h.join().unwrap().unwrap();
        got
    }

    #[test]
    fn a_box_drawn_at_our_size_is_shown_without_a_resize() {
        let got = run_box(30, 30);
        assert!(!got.contains("WINCH"), "{got:?}");
        assert_eq!(got.matches("\x1b[?2026l").count(), 1, "{got:?}");
    }

    #[test]
    fn a_box_arriving_in_pieces_is_not_taken_for_another_size() {
        let (a, b) = (rule(30), rule(12));
        let got = run_drawing(
            30,
            &format!(
                "printf '{a}\\r\\n\\342\\235\\257 \\r\\n{b}'; sleep 0.01; printf '{}\\r\\n'",
                rule(18)
            ),
        );
        assert!(!got.contains("WINCH"), "{got:?}");
    }

    #[test]
    fn a_box_drawn_at_another_size_gets_a_resize_inside_the_held_frame() {
        let got = run_box(30, 20);
        assert!(got.contains("WINCH"), "{got:?}");
        // The misfit frame never shows: the hold runs on until the resize has settled.
        let end = got.find("\x1b[?2026l").expect("hold ended");
        assert!(got.find("WINCH").unwrap() < end, "{got:?}");
    }

    #[test]
    fn a_screen_without_a_prompt_box_is_shown_once_it_settles() {
        let script = "printf 'Bash command\\r\\n  ls\\r\\nDo you want to proceed?\\r\\n1. Yes\\r\\n2. No\\r\\n'; \
                      sleep 1; echo DONE; stty raw -echo; head -c 1 >/dev/null";
        let (input, output) = (pipe(), pipe());
        let h = std::thread::spawn({
            let (i, o) = (input.r.as_raw_fd(), output.w.as_raw_fd());
            move || run_pty(&sh(script), None, plain_io(i, o), true, None)
        });
        let got = read_until(output.r.as_raw_fd(), "DONE");
        write_all_fd(input.w.as_raw_fd(), &[DETACH_KEY]).unwrap();
        h.join().unwrap().unwrap();
        let end = got.find("\x1b[?2026l").expect("hold ended");
        assert!(
            end < got.find("DONE").unwrap(),
            "shown before HOLD_MAX: {got:?}"
        );
    }

    #[test]
    fn a_box_fits_when_its_rule_spans_the_screen() {
        let full = session(&[""], 0);
        assert_eq!(box_fits(screen_of(&full).screen()), Some(true));
        let short = full.replace(RULE, &RULE[..30 * '─'.len_utf8()]);
        assert_eq!(box_fits(screen_of(&short).screen()), Some(false));
        // Drawn wider than the screen, the rule wraps and its last row is short.
        let wide = full.replace(RULE, &format!("{RULE}{}", &RULE[..10 * '─'.len_utf8()]));
        assert_eq!(box_fits(screen_of(&wide).screen()), Some(false));
        assert_eq!(box_fits(screen_of("plain text").screen()), None);
    }

    fn held(t0: Instant) -> Reveal {
        Reveal::new(t0, Some(t0 + HOLD_MAX))
    }

    #[test]
    fn reveal_shows_a_box_at_our_width_at_once() {
        let t0 = Instant::now();
        let mut r = held(t0);
        r.output(t0, screen_of(&session(&[""], 0)).screen());
        assert_eq!(r.hold_until, None);
        // Within the watch window the width is checked again once the output pauses.
        assert!(r.busy());
        let fits = r.tick(
            t0 + FIT_SETTLE,
            screen_of(&session(&[""], 0)).screen(),
            &Nudge::default(),
        );
        assert!(!fits);
        assert!(!r.busy());
    }

    #[test]
    fn reveal_nudges_a_misfit_box_once_the_output_pauses() {
        let t0 = Instant::now();
        let short = session(&[""], 0).replace(RULE, &RULE[..30 * '─'.len_utf8()]);
        let screen = screen_of(&short);
        let mut r = held(t0);
        r.output(t0, screen.screen());
        assert!(
            r.hold_until.is_some(),
            "a misfit box may be a frame still arriving"
        );
        let none = Nudge::default();
        assert!(!r.tick(t0 + FIT_SETTLE / 2, screen.screen(), &none));
        assert!(r.tick(t0 + FIT_SETTLE, screen.screen(), &none));
        assert_eq!(
            r.hold_until, None,
            "the nudge's own frame holds it from here"
        );
        // Checked once per pause.
        assert!(!r.tick(t0 + FIT_SETTLE * 2, screen.screen(), &none));
        // Not while a nudge runs, and not past the limit.
        let mut busy = Nudge::default();
        busy.start(t0);
        r.output(t0 + FIT_SETTLE * 3, screen.screen());
        assert!(!r.tick(t0 + FIT_SETTLE * 5, screen.screen(), &busy));
        let spent = Nudge {
            count: MAX_NUDGES,
            ..Nudge::default()
        };
        assert!(!r.tick(t0 + FIT_SETTLE * 5, screen.screen(), &spent));
    }

    #[test]
    fn reveal_stops_watching_the_width_after_a_while() {
        let t0 = Instant::now();
        let mut r = Reveal::new(t0, None);
        r.output(t0 + FIT_WATCH, screen_of("x").screen());
        assert!(!r.busy());
    }

    #[test]
    fn reveal_shows_a_screen_without_a_box_once_it_is_quiet() {
        let t0 = Instant::now();
        let dialog =
            "\x1b[2J\x1b[HBash command\r\n  ls\r\nDo you want to proceed?\r\n 1. Yes\r\n 2. No";
        let mut r = held(t0);
        r.output(t0, screen_of(dialog).screen());
        r.timeouts(t0 + SHOW_IDLE / 2);
        assert!(r.hold_until.is_some());
        r.timeouts(t0 + SHOW_IDLE);
        assert_eq!(r.hold_until, None);
        // "Attaching…" alone is not a screen to show.
        let mut r = held(t0);
        r.output(t0, screen_of("Attaching…").screen());
        r.timeouts(t0 + SHOW_IDLE * 3);
        assert!(r.hold_until.is_some());
        r.timeouts(t0 + HOLD_MAX);
        assert_eq!(r.hold_until, None);
    }

    #[test]
    fn a_nudge_restores_the_size_once_then_lets_the_frame_go() {
        let t0 = Instant::now();
        let mut n = Nudge::default();
        assert!(!n.busy());
        n.start(t0);
        assert!(n.busy());
        assert!(!n.restore_due(t0));
        assert!(n.restore_due(t0 + NUDGE_HOLD));
        assert!(!n.restore_due(t0 + NUDGE_HOLD * 2));
        n.expire(t0 + NUDGE_HOLD);
        assert!(n.until.is_some());
        n.expire(t0 + NUDGE_HOLD + NUDGE_SETTLE);
        assert!(!n.busy());
        assert_eq!(n.count, 1);
    }

    #[test]
    fn typed_keys_detach_return_or_go_to_the_session() {
        let empty = screen_of(&session(&[""], 0));
        let busy = screen_of(&session(&["fix the bug"], 0));
        assert_eq!(
            typed(b"\x1d", false, empty.screen()),
            Typed::Leave(End::Detached, Some(CTRL_Z))
        );
        assert_eq!(
            typed(b"\x1b[93;5u", true, busy.screen()),
            Typed::Leave(End::Detached, Some(CTRL_Z))
        );
        // In agent view Ctrl+Z does not detach; Esc leaves it.
        let agent = screen_of(&format!(
            "\x1b[2J\x1b[H  Sessions\r\n{RULE}\r\n  enter to return"
        ));
        assert_eq!(
            typed(b"\x1d", false, agent.screen()),
            Typed::Leave(End::Detached, Some(ESC))
        );
        assert_eq!(
            typed(b"\x1b[D", false, empty.screen()),
            Typed::Leave(End::Returned, Some(CTRL_Z))
        );
        assert_eq!(
            typed(b"\x1bOD", false, busy.screen()),
            Typed::Keys {
                data: b"\x1bOD".to_vec(),
                left_key: true
            }
        );
        assert_eq!(
            typed(b"hi", false, empty.screen()),
            Typed::Keys {
                data: b"hi".to_vec(),
                left_key: false
            }
        );
    }

    #[test]
    fn typed_drops_terminal_replies_once_left_was_pressed() {
        let s = screen_of("x");
        let reply = b"\x1b[?62;4c";
        assert_eq!(typed(reply, true, s.screen()), Typed::Nothing);
        assert_eq!(
            typed(reply, false, s.screen()),
            Typed::Keys {
                data: reply.to_vec(),
                left_key: false
            }
        );
        assert_eq!(
            typed(b"a\x1b[24;80R", true, s.screen()),
            Typed::Keys {
                data: b"a".to_vec(),
                left_key: false
            }
        );
    }

    #[test]
    fn left_watch_sees_agent_view_only_after_a_left_and_for_a_while() {
        let t0 = Instant::now();
        let footer = b"\x1b[2J  enter \x1b[2mto\x1b[0m return";
        let mut w = LeftWatch::default();
        assert!(!w.pressed());
        assert!(!w.saw_agent_view(footer, t0));
        w.press(t0);
        assert!(w.pressed());
        assert!(!w.saw_agent_view(b"enter t", t0));
        assert!(w.saw_agent_view(b"o return", t0), "across reads");
        let mut late = LeftWatch::default();
        late.press(t0);
        assert!(!late.saw_agent_view(footer, t0 + LEFT_WINDOW));
        let mut long = LeftWatch::default();
        long.press(t0);
        long.saw_agent_view(&vec![b'x'; TAIL_MAX * 2], t0);
        assert_eq!(long.tail.len(), TAIL_MAX);
    }

    fn read_all(r: OwnedFd) -> Vec<u8> {
        let mut got = Vec::new();
        std::fs::File::from(r).read_to_end(&mut got).unwrap();
        got
    }

    #[test]
    fn shown_output_drops_the_childs_markers_while_held() {
        let p = pipe();
        let mut out = Shown::new(p.w.as_raw_fd(), true, None);
        out.pass(b"a\x1b[?2026lb\x1b[?20").unwrap();
        out.end_unless(Some(Instant::now())).unwrap();
        out.end_unless(None).unwrap();
        out.end_unless(None).unwrap();
        // Unheld, a marker cut across reads is passed on whole.
        out.pass(b"26hc").unwrap();
        out.begin().unwrap();
        out.begin().unwrap();
        drop(out);
        drop(p.w);
        assert_eq!(read_all(p.r), b"ab\x1b[?2026l\x1b[?2026hc\x1b[?2026h");
    }

    /// A PTY whose child writes the first key it gets, in hex, to `got`, then exits.
    fn key_recorder(got: &Path) -> Spawned {
        let script = format!(
            "stty raw -echo; echo READY; head -c 1 | od -An -tx1 > {}",
            got.display()
        );
        spawn_pty(&sh(&script), None, None).unwrap()
    }

    #[test]
    fn a_keeper_asks_the_child_to_leave_when_the_view_dies() {
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let mut run = key_recorder(&got);
        read_until(run.master.as_raw_fd(), "READY");
        let mut k = Keeper::spawn(run.master.as_raw_fd()).unwrap();
        // Closing the view's end is what the view dying does.
        drop(k.tell.take());
        assert_eq!(wait_for_file(&got), "1a");
        assert!(run.child.wait().unwrap().success());
        // With the child gone, the keeper ends by itself.
        drop(run.master);
        assert!(k.proc.wait().is_ok());
    }

    #[test]
    fn a_keeper_that_stood_down_sends_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let mut run = key_recorder(&got);
        read_until(run.master.as_raw_fd(), "READY");
        let mut k = Keeper::spawn(run.master.as_raw_fd()).unwrap();
        k.stand_down();
        drop(k.tell.take());
        std::thread::sleep(Duration::from_millis(500));
        assert!(!got.exists() || std::fs::read_to_string(&got).unwrap().trim().is_empty());
        write_all_fd(run.master.as_raw_fd(), b"x").unwrap();
        assert_eq!(wait_for_file(&got), "78");
        assert!(run.child.wait().unwrap().success());
    }

    #[test]
    fn a_spare_becomes_attach_in_the_sessions_folder() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("it's a dir");
        std::fs::create_dir(&folder).unwrap();
        for f in ["attach", "job-1"] {
            std::fs::write(folder.join(f), "").unwrap();
        }
        // `ls attach ID` lists both files only when run inside the folder.
        let script = spare_script("ls").unwrap();
        let spare = Spare::spawn("k".into(), &sh(&script), None).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let run = spare
            .start(None, folder.to_str().unwrap(), "job-1")
            .unwrap();
        let got = read_until(run.master.as_raw_fd(), "job-1");
        assert!(got.contains("attach") && got.contains("job-1"), "{got:?}");
        assert!(!got.contains("No such file"), "{got:?}");
    }

    #[test]
    fn a_spare_reads_the_id_as_data() {
        let dir = tempfile::tempdir().unwrap();
        let script = spare_script("echo").unwrap();
        let spare = Spare::spawn("k".into(), &sh(&script), None).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let marker = dir.path().join("pwned");
        let id = format!("$(touch {}) `id`", marker.display());
        let run = spare.start(None, "", &id).unwrap();
        let got = read_until(run.master.as_raw_fd(), "id`");
        assert!(got.contains(&format!("attach {id}")), "{got:?}");
        assert!(!marker.exists());
    }

    #[test]
    fn a_spare_refuses_line_breaks() {
        for (cwd, id) in [("/a\nb", "j"), ("/a", "j\rk")] {
            let spare = Spare::spawn("k".into(), &sh("cat"), None).unwrap();
            assert!(spare.start(None, cwd, id).is_err());
        }
    }

    #[test]
    fn spare_commands_are_built_for_ssh() {
        let argv = spare_argv(&[], "me@mini-1", "env A=1 claude").unwrap();
        assert_eq!(
            argv[..8],
            [
                "ssh",
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=5",
                "-t",
                "--",
                "me@mini-1"
            ]
        );
        assert!(argv[8].starts_with("sh -c '"), "{}", argv[8]);
        assert!(
            argv[8].contains(r#"exec '\''env'\'' '\''A=1'\'' '\''claude'\'' attach "$id""#),
            "{}",
            argv[8]
        );
        assert_eq!(spare_argv(&[], "-oProxyCommand=x", "claude"), None);
        assert_eq!(spare_argv(&[], "h", "claude; id"), None);
    }

    #[test]
    fn settling_stops_once_the_input_is_quiet() {
        let p = pipe();
        write_all_fd(p.w.as_raw_fd(), b"\x1b[?62;4c").unwrap();
        let t = Instant::now();
        discard_input(p.r.as_raw_fd(), SETTLE_QUIET, Duration::from_secs(2));
        assert!(
            t.elapsed() < Duration::from_millis(500),
            "{:?}",
            t.elapsed()
        );
        write_all_fd(p.w.as_raw_fd(), b"k").unwrap();
        let mut buf = [0u8; 8];
        assert_eq!(
            read_fd(p.r.as_raw_fd(), &mut buf).unwrap(),
            1,
            "only the reply went"
        );
    }

    #[test]
    fn terminal_replies_are_dropped_and_keys_kept() {
        let strip = |b: &[u8]| String::from_utf8(strip_terminal_responses(b)).unwrap();
        assert_eq!(strip(b"\x1bP>|iTerm2 3.7.97501\x1b\\"), "");
        assert_eq!(strip(b"a\x1b[?62;4;22cb"), "ab");
        assert_eq!(strip(b"\x1b[>0;95;0c"), "");
        assert_eq!(strip(b"\x1b[24;80R"), "");
        assert_eq!(strip(b"\x1b[?0u"), "");
        assert_eq!(strip(b"\x1b[?2026;2$y"), "");
        assert_eq!(strip(b"\x1b]11;rgb:0000/0000/0000\x07x"), "x");
        assert_eq!(strip(b"\x1b]11;rgb:0/0/0\x1b\\x"), "x");
        assert_eq!(strip(b"\x1bP>|cut off"), "");
        // Keys survive: arrows, modified arrows, Alt+letter, plain text.
        for keys in ["\x1b[D", "\x1b[1;3A", "\x1bb", "hello", "\x1bOD", "\x1b[3~"] {
            assert_eq!(strip(keys.as_bytes()), keys);
        }
        assert_eq!(strip(b"\x1b[?25"), "\x1b[?25");
    }

    #[test]
    fn commands_are_built_for_local_and_ssh() {
        assert_eq!(
            local_argv("env A=1 claude", "ab12").unwrap(),
            ["env", "A=1", "claude", "attach", "ab12"]
        );
        assert_eq!(
            ssh_argv(&[], "me@mini", "/r/it's here", "claude", "ab12").unwrap(),
            [
                "ssh",
                "-t",
                "--",
                "me@mini",
                "cd '/r/it'\\''s here' 2>/dev/null; 'claude' attach 'ab12'"
            ]
        );
        assert!(ssh_argv(&[], "h", "", "c", "j").unwrap()[4].starts_with("cd '.' "));
        let mux = vec!["-o".to_string(), "ControlMaster=auto".into()];
        assert_eq!(
            ssh_argv(&mux, "h", "/r", "c", "j").unwrap()[..6],
            ["ssh", "-o", "ControlMaster=auto", "-t", "--", "h"]
        );
        let cmd = "env CLAUDE_CONFIG_DIR=/Users/me/.claude-fleet /opt/bin/claude";
        assert!(ssh_argv(&[], "h", "/r", cmd, "j").unwrap()[4].ends_with(
            "; 'env' 'CLAUDE_CONFIG_DIR=/Users/me/.claude-fleet' '/opt/bin/claude' attach 'j'"
        ));
    }

    #[test]
    fn only_plain_claude_commands_are_run() {
        assert_eq!(claude_words("  claude  --x "), Some(vec!["claude", "--x"]));
        for bad in [
            "",
            "  ",
            "-oops claude",
            "claude; rm -rf /",
            "claude $(id)",
            "claude `id`",
            "claude\nid",
            "claude\tx",
            "claude > /tmp/x",
            "it's",
            "~/bin/claude",
        ] {
            assert_eq!(claude_words(bad), None, "{bad:?}");
            assert_eq!(local_argv(bad, "j"), None, "{bad:?}");
            assert_eq!(ssh_argv(&[], "h", "/r", bad, "j"), None, "{bad:?}");
        }
    }

    #[test]
    fn only_plain_ssh_targets_are_used() {
        assert!(ssh_target_ok("me@mini-1.local"));
        assert!(ssh_target_ok("mini"));
        for bad in ["", "-oProxyCommand=sh", "a b", "x\nProxyCommand", "h'; rm"] {
            assert!(!ssh_target_ok(bad), "{bad:?}");
        }
    }

    #[test]
    fn ctrl_close_bracket_detaches_raw_or_kitty_encoded() {
        assert!(is_detach(b"ab\x1dcd"));
        assert!(is_detach(b"\x1b[93;5u"));
        assert!(is_detach(b"x\x1b[93;5:1u"));
        assert!(!is_detach(b"\x1b[93u"));
        assert!(!is_detach(b"plain"));
    }
}
