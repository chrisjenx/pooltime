//! The attach relay: a PTY between the user's terminal and `claude attach` (local or over ssh),
//! bytes passed through unchanged except for two keys of ours.

use std::io::{self, Write};
use std::num::NonZeroU16;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
// The tests below make descriptors themselves.
#[cfg(test)]
use std::os::fd::FromRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use unicode_width::UnicodeWidthStr;

use super::escapes::{
    early_query, pieces, reply_kind, whole_len, without_screen_switches, Queries, Replies,
};
use super::links::Target;
use super::marks::{Mark, Piece, Scanner};
use super::relink::Relink;
use crate::fleet::attach::pty::{cloexec_pipe, open_pty, spawn_in_pty, spawn_locked};
use crate::util::shell_quote;

pub const DETACH_KEY: u8 = 0x1d;
const LEFT_KEYS: [&[u8]; 2] = [b"\x1b[D", b"\x1bOD"];
const LEFT_WINDOW: Duration = Duration::from_secs(8);
/// Terminal replies that no query of the session's asked for are dropped from typed input until
/// the session first writes (it has asked nothing yet, so any reply is a late one to the view's
/// own queries, or a previous session's), for this long after that, and for [`LEFT_REPLIES`]
/// after a `←` went to the session; at other times typed input goes through
/// unchanged, so keys that look like replies (modified F3 is a cursor position report) reach
/// the session ([`Replies`]).
const START_REPLIES: Duration = Duration::from_millis(300);
const LEFT_REPLIES: Duration = Duration::from_secs(1);
/// `claude attach`'s own key for leaving a session ("ctrl+Z to detach"): it detaches at once
/// from the session's screen, keeping what is typed in the prompt, and never reaches the
/// session itself. In agent view it does not detach; Esc leaves agent view instead.
const CTRL_Z: &[u8] = b"\x1a";
const ESC: &[u8] = b"\x1b";
/// After the relay returns, `claude attach` is asked to leave with its own key for the screen
/// it shows ([`leave_key`]), once it has drawn one (a key typed before it set raw mode is
/// taken by the terminal driver and lost). The key goes again every [`RESEND_EVERY`] while it
/// stays, for [`RESEND_FOR`]; then every [`RESEND_SLOW`] until [`RESEND_STOP`], after which it
/// is left running, detached, its output drained. It is never signalled or killed: leaving
/// can never stop or interrupt what the session is doing.
const RESEND_EVERY: Duration = Duration::from_secs(2);
const RESEND_FOR: Duration = Duration::from_secs(30);
const RESEND_SLOW: Duration = Duration::from_secs(30);
const RESEND_STOP: Duration = Duration::from_secs(10 * 60);
/// A child that has drawn nothing this long after leaving gets its key anyway.
const READY_WAIT: Duration = Duration::from_secs(5);
/// What was typed right before the click that left goes to the child first, for at most this
/// long; its leave key follows after [`LAST_GAP`], so it is read as a key of its own.
const LAST_FOR: Duration = Duration::from_secs(2);
const LAST_GAP: Duration = Duration::from_millis(100);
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
/// The same while the view shows its own opening screen meanwhile ([`Hold::interstitial`]):
/// nothing half-drawn shows in the meantime, so a slow session can take longer.
const HOLD_LONG: Duration = Duration::from_secs(8);
/// A session ready this soon after the attach starts is shown without an opening screen.
const INTERSTITIAL_AFTER: Duration = Duration::from_millis(100);
/// How often the opening screen is redrawn (its spinner and elapsed time).
const INTERSTITIAL_EVERY: Duration = Duration::from_millis(80);
/// Most of a session's output held back while it is not shown yet; past this it is shown.
const PENDING_MAX: usize = 8 << 20;
/// A session that has drawn a screen without a prompt box (a dialog) that never goes quiet
/// is shown after this, instead of waiting out [`HOLD_LONG`].
const DRAWN_MAX: Duration = Duration::from_secs(3);
/// After a session replaced the opening screen, an Esc for a while still means "go back":
/// it was likely pressed at the opening screen, and must not reach the session.
const REVEAL_GRACE: Duration = Duration::from_millis(300);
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
/// Longer in tests, whose child must get to run in it on a machine busy with other tests.
const NUDGE_SETTLE: Duration = Duration::from_millis(if cfg!(test) { 1500 } else { 200 });
/// How often [`warm_ssh`] re-opens a machine's shared connection (it lasts 10 idle minutes).
const WARM_EVERY: Duration = Duration::from_secs(5 * 60);
/// A [`Spare`] younger than this is not used: its shell may not have turned echo off yet.
const SPARE_MIN_AGE: Duration = Duration::from_millis(500);
/// How soon a machine whose spare died early gets another; doubled for each early death in a
/// row, up to [`SPARE_RETRY_MAX`]. A spare refused by ssh (a password or host key needed) is
/// not retried until the view restarts or the machine's settings change.
const SPARE_RETRY: Duration = Duration::from_secs(30);
const SPARE_RETRY_MAX: Duration = Duration::from_secs(30 * 60);
/// A spare that lived this long died of something else (sleep, network), not its setup.
const SPARE_HEALTHY: Duration = Duration::from_secs(60);
/// Longest session folder a spare is handed.
const SPARE_CWD_MAX: usize = 1024;
/// A gap this much longer in wall-clock time than in monotonic time means the machine slept:
/// shared connections are then presumed dead and closed, and spares replaced.
const SLEPT: Duration = Duration::from_secs(30);
/// What a session may have turned on in the terminal, off: also its word of a switch to a light or dark
/// look (2031), which the view would take for the start of a key and wait for the rest of.
const RESET_MODES: &[u8] = b"\x1b[<9u\x1b[>4;0m\x1b[?2004l\x1b[?1004l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1015l\x1b[?2031l\x1b[?1l\x1b[?25h\x1b[0m";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// Ctrl+] (or the input closed).
    Detached,
    /// `←` left the session: at an empty prompt at once, else once agent view showed (and Esc
    /// was sent to leave `claude attach`).
    Returned,
    /// A link to the session with this id was clicked ([`super::clicks::session_of`]).
    Open(String),
    /// The child ended, leaving this last line on screen (for explaining an attach that ended
    /// at once: "No session matching …").
    Exited(String),
    /// The attach helper ended saying why ([`super::marks::Mark::Fail`]): the link to the
    /// session's machine could not be got back in time, or the machine said it can't go on.
    Ended(String),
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
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    // Short and fixed: a control socket's path must fit in 104 bytes.
    let dir =
        DIR.get_or_init(|| PathBuf::from(format!("/tmp/pooltime-ssh-{}", crate::fsutil::uid())));
    mux_opts_in(dir)
}

/// [`ssh_mux_opts`] with the sockets in `dir`, made again (private) when it is gone: the
/// system's temp cleanup may remove it while a view runs.
fn mux_opts_in(dir: &Path) -> Vec<String> {
    if !crate::fsutil::ensure_private_dir(dir) {
        return Vec::new();
    }
    // Keepalives: a connection lost to sleep or a network change is noticed in about
    // 20 s, ending everything on it (spares included) instead of hanging for hours.
    [
        "ControlMaster=auto".to_string(),
        format!("ControlPath={}/%C", dir.display()),
        "ControlPersist=10m".into(),
        "ServerAliveInterval=10".into(),
        "ServerAliveCountMax=2".into(),
    ]
    .into_iter()
    .flat_map(|o| ["-o".to_string(), o])
    .collect()
}

/// A way to copy a pasted image to a session's machine.
#[derive(Clone, Debug, PartialEq)]
pub enum ImageRoute {
    /// Through the fleet server, as the session itself is opened: `EXE ssh MACHINE`. Works from
    /// anywhere the view does.
    Fleet { exe: PathBuf, machine: String },
    /// Straight to the machine's own ssh target, over the shared connection: often a name only
    /// its own network knows.
    Direct { mux: Vec<String>, target: String },
}

impl ImageRoute {
    /// The command that runs the shell `script` there (it never asks anything); `None` when the
    /// machine's name or target is not plain.
    fn command(&self, script: &str) -> Option<Command> {
        let remote = format!("sh -c {}", shell_quote(script));
        match self {
            ImageRoute::Fleet { exe, machine } => {
                if !crate::fleet::server::auth::valid_name(machine) {
                    return None;
                }
                let mut cmd = Command::new(exe);
                cmd.args(["ssh", machine, "--", &remote]);
                Some(cmd)
            }
            ImageRoute::Direct { mux, target } => {
                if !ssh_target_ok(target) {
                    return None;
                }
                let mut cmd = Command::new("ssh");
                cmd.args(mux)
                    .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=5", "--"])
                    .args([target, &remote]);
                Some(cmd)
            }
        }
    }
}

/// How long one [`ImageRoute`] may take: a large screenshot over a slow uplink.
const SEND_WITHIN: Duration = Duration::from_secs(60);

/// The PNG at `png` copied to a private folder in the temp dir of the session's machine, by the
/// first of `routes` that works; its path there, or why the first one failed.
pub fn send_image(routes: &[ImageRoute], png: &Path) -> Result<String, String> {
    let name = format!("{}.png", crate::util::random_hex(8));
    let script = send_script(&name);
    let mut why = None;
    for route in routes {
        let Some(cmd) = route.command(&script) else {
            continue;
        };
        match send_by(cmd, png, &name, SEND_WITHIN) {
            Ok(path) => return Ok(path),
            Err(e) => {
                debug_log(&format!("image not sent by {route:?}: {e}"));
                why.get_or_insert(e);
            }
        }
    }
    Err(why.unwrap_or_else(|| "there is no way to send files there".to_owned()))
}

/// Run `cmd` with the PNG as its stdin; the path it printed, which must be `name`'s.
fn send_by(mut cmd: Command, png: &Path, name: &str, within: Duration) -> Result<String, String> {
    let file = std::fs::File::open(png).map_err(|e| e.to_string())?;
    cmd.stdin(file)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn_locked(&mut cmd, &[]).map_err(|e| e.to_string())?;
    let until = Instant::now() + within;
    while child.try_wait().map_err(|e| e.to_string())?.is_none() {
        if Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("no answer in {} s", within.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let path = String::from_utf8_lossy(&out.stdout).into_owned();
    if out.status.success()
        && path.starts_with('/')
        && path.ends_with(name)
        && !path.chars().any(char::is_control)
    {
        return Ok(path);
    }
    let said = String::from_utf8_lossy(&out.stderr);
    let last = said.lines().map(str::trim).rfind(|l| !l.is_empty());
    let last: String = last
        .unwrap_or("the copy failed")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    Err(last)
}

/// The shell script [`send_image`] runs there: the PNG on its stdin saved as `name` in a
/// private folder of the temp dir, and that file's path printed.
fn send_script(name: &str) -> String {
    format!(
        "d=\"${{TMPDIR:-/tmp}}\"; d=\"${{d%/}}/pooltime-pasted\"; \
         mkdir -p \"$d\" && chmod 700 \"$d\" && cat > \"$d/{name}\" && printf %s \"$d/{name}\""
    )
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
        let mut cmd = Command::new("ssh");
        cmd.args(&mux)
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
            .stderr(Stdio::null());
        if let Ok(mut c) = spawn_locked(&mut cmd, &[]) {
            let _ = c.wait();
        }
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

/// `EXE view attach-pty --machine=MACHINE (--session=ID | --spare)`: the running binary's own
/// helper, opening a session through the fleet server ([`super::attach_pty`]). Each value is
/// joined to its option, so one starting with `-` can't be taken for an option. Nothing secret
/// on its command line: it reads the server and token from `view.toml`.
pub fn attach_argv(exe: &Path, machine: &str, session: Option<&str>) -> Vec<String> {
    let mut argv = vec![
        exe.to_string_lossy().into_owned(),
        "view".into(),
        "attach-pty".into(),
        format!("--machine={machine}"),
    ];
    argv.push(match session {
        Some(id) => format!("--session={id}"),
        None => "--spare".into(),
    });
    argv
}

/// A child in its own PTY: what the relay runs.
pub struct Spawned {
    master: OwnedFd,
    child: Child,
    /// The token of the attach helper's marks ([`super::marks`]); none for anything else.
    marks: Option<String>,
}

/// Start `argv` in a fresh PTY of `size`. The attach helper ([`attach_argv`]) is given a token
/// for its marks.
pub fn spawn_pty(
    argv: &[String],
    cwd: Option<&Path>,
    size: Option<libc::winsize>,
) -> io::Result<Spawned> {
    let (master, slave) = open_pty(size)?;
    let marks = is_helper(argv).then(super::marks::new_token);
    let child = spawn(argv, cwd, slave, marks.as_deref())?;
    Ok(Spawned {
        master,
        child,
        marks,
    })
}

/// Whether `argv` runs the attach helper ([`attach_argv`]).
fn is_helper(argv: &[String]) -> bool {
    argv.get(1..3)
        .is_some_and(|w| w[0] == "view" && w[1] == "attach-pty")
}

/// What a [`Spare`] is handed when a session is opened on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handoff {
    /// An ssh spare ([`spare_script`]): the session's folder and job id, one per line.
    Ssh,
    /// An `attach-pty --spare` helper ([`attach_argv`]): the session id, one line.
    Attach,
}

/// A spare the view wants kept: `argv` run in a PTY, known by `key` ([`take_spare`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpareWant {
    pub key: String,
    pub argv: Vec<String>,
    pub handoff: Handoff,
}

/// The ssh spare for `(ssh target, Claude Code command)`; None when either is not plain.
pub fn ssh_spare_want(mux: &[String], ssh: &str, claude_cmd: &str) -> Option<SpareWant> {
    Some(SpareWant {
        key: spare_key(ssh, claude_cmd),
        argv: spare_argv(mux, ssh, claude_cmd)?,
        handoff: Handoff::Ssh,
    })
}

/// The spare that opens sessions on `machine` through the fleet server.
pub fn attach_spare_want(exe: &Path, machine: &str) -> SpareWant {
    SpareWant {
        key: attach_spare_key(machine),
        argv: attach_argv(exe, machine, None),
        handoff: Handoff::Attach,
    }
}

/// A connection to a machine, already through its handshake, waiting to become `claude attach`
/// for whichever session is opened next: an ssh one with a shell waiting ([`spare_script`]), or
/// the helper's link through the fleet server ([`attach_argv`]). Opening a session there then
/// costs only Claude Code's own start-up: `claude agents` is instant because it is already
/// running; this is the nearest the view gets.
pub struct Spare {
    key: String,
    born: Instant,
    run: Option<Spawned>,
    handoff: Handoff,
}

impl Spare {
    fn spawn(
        key: String,
        argv: &[String],
        handoff: Handoff,
        size: Option<libc::winsize>,
    ) -> io::Result<Spare> {
        Ok(Spare {
            key,
            born: Instant::now(),
            run: Some(spawn_pty(argv, None, size)?),
            handoff,
        })
    }

    fn alive(&mut self) -> bool {
        self.run
            .as_mut()
            .is_some_and(|r| matches!(r.child.try_wait(), Ok(None)))
    }

    /// Hand it the session: whatever it printed so far (login banners) is dropped, the PTY
    /// takes `size`, then what its [`Handoff`] takes goes in: the folder and job id (ssh), or
    /// the session id (attach). Fails (the spare is closed) when the folder or job id holds a
    /// control character or the folder is over [`SPARE_CWD_MAX`] bytes (ssh), the session id
    /// is not plain (attach), or the spare has died.
    pub fn start(
        mut self,
        size: Option<libc::winsize>,
        cwd: &str,
        job_id: &str,
        session_id: &str,
    ) -> io::Result<Spawned> {
        let handoff = match self.handoff {
            Handoff::Ssh => {
                let control = |t: &str| t.chars().any(char::is_control);
                if control(cwd) || control(job_id) || cwd.len() > SPARE_CWD_MAX {
                    return Err(io::Error::other("folder or id not plain"));
                }
                format!("{cwd}\n{job_id}\n")
            }
            Handoff::Attach => {
                if !crate::fleet::attach::frame::plain_session_id(session_id) {
                    return Err(io::Error::other("session id not plain"));
                }
                format!("{session_id}\n")
            }
        };
        if !self.alive() {
            return Err(io::Error::other("spare is gone"));
        }
        let mut run = self.run.take().ok_or_else(|| io::Error::other("spent"))?;
        let m = run.master.as_raw_fd();
        discard_ready(m);
        if let Some(ws) = size {
            // SAFETY: `ws` is a valid winsize for the ioctl.
            unsafe { libc::ioctl(m, libc::TIOCSWINSZ as _, &ws) };
        }
        if let Err(e) = write_all_fd(m, handoff.as_bytes()) {
            // Never handed a session: closing it is safe, and leaves no zombie.
            let _ = run.child.kill();
            let _ = run.child.wait();
            return Err(e);
        }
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

/// The key of an ssh [`Spare`]: its target and Claude Code command.
pub fn spare_key(ssh: &str, claude_cmd: &str) -> String {
    format!("{ssh}\n{claude_cmd}")
}

/// The key of a [`Spare`] opening sessions on `machine` through the fleet server.
pub fn attach_spare_key(machine: &str) -> String {
    format!("attach\n{machine}")
}

/// How a machine's spares have fared, for spacing out new ones.
#[derive(Clone, Debug, Default, PartialEq)]
struct Tries {
    /// Early deaths in a row.
    fails: u32,
    /// No new spare before this.
    next: Option<Instant>,
    /// ssh refused it: no more spares for this key.
    refused: bool,
}

impl Tries {
    fn may_spawn(&self, now: Instant) -> bool {
        !self.refused && self.next.is_none_or(|t| now >= t)
    }

    /// A spare (handed sessions by `handoff`) died at `now` after `lived`, having printed
    /// `said`. Only ssh's own refusals stop it for good; an attach spare just backs off.
    fn died(&mut self, now: Instant, lived: Duration, said: &str, handoff: Handoff) {
        let refused = [
            "Permission denied",
            "Host key verification failed",
            "HOST IDENTIFICATION",
        ];
        if handoff == Handoff::Ssh && refused.iter().any(|r| said.contains(r)) {
            self.refused = true;
            return;
        }
        if lived >= SPARE_HEALTHY {
            self.fails = 0;
        } else {
            self.fails += 1;
        }
        let wait = SPARE_RETRY
            .saturating_mul(1 << (self.fails.saturating_sub(1)).min(10))
            .min(SPARE_RETRY_MAX);
        self.next = Some(
            now + if self.fails == 0 {
                Duration::ZERO
            } else {
                wait
            },
        );
    }
}

struct Spares {
    ready: Vec<Spare>,
    tries: std::collections::HashMap<String, Tries>,
    /// Monotonic and wall-clock time at the last call, to notice the machine sleeping.
    clock: Option<(Instant, std::time::SystemTime)>,
}

static SPARES: std::sync::Mutex<Option<Spares>> = std::sync::Mutex::new(None);

fn with_spares<T>(f: impl FnOnce(&mut Spares) -> T) -> T {
    let mut g = SPARES.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(|| Spares {
        ready: Vec::new(),
        tries: std::collections::HashMap::new(),
        clock: None,
    }))
}

/// Whether the machine slept between two readings of (monotonic, wall-clock) time.
fn slept(then: (Instant, std::time::SystemTime), now: (Instant, std::time::SystemTime)) -> bool {
    let mono = now.0.duration_since(then.0);
    let wall = now.1.duration_since(then.1).unwrap_or_default();
    wall > mono + SLEPT
}

/// Close the shared connection to `target` (`ssh -O exit`), in the background.
fn close_mux(mux: &[String], target: &str) {
    let mut cmd = Command::new("ssh");
    cmd.args(mux)
        .args(["-O", "exit", "--", target])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    std::thread::spawn(move || {
        if let Ok(mut c) = spawn_locked(&mut cmd, &[]) {
            let _ = c.wait();
        }
    });
}

/// Keep one [`Spare`] per wanted key (and none for anything else). Cheap to call on every
/// snapshot. Callers want ssh spares only when there are shared connections ([`ssh_mux_opts`]
/// not empty): without them each would be a full ssh handshake. `ssh_targets`: the machines
/// whose shared ssh connections are kept open ([`warm_ssh`]), closed after a sleep.
pub fn keep_spares(wants: &[SpareWant], ssh_targets: &[String]) {
    let mut want: Vec<&SpareWant> = wants.iter().collect();
    want.dedup_by(|a, b| a.key == b.key);
    let now = Instant::now();
    with_spares(|s| {
        let clock = (now, std::time::SystemTime::now());
        if s.clock.is_some_and(|then| slept(then, clock)) {
            // After a sleep the connections are dead but don't know it yet: anything opened
            // on them would hang. Close them and start over.
            debug_log("slept: closing shared connections and spares");
            s.ready.clear();
            // Only ours: with no options, `ssh -O exit` would reach the user's own master.
            let mux = ssh_mux_opts();
            for ssh in ssh_targets.iter().filter(|_| !mux.is_empty()) {
                close_mux(&mux, ssh);
            }
            s.clock = Some(clock);
            return;
        }
        s.clock = Some(clock);
        let mut kept = Vec::new();
        for mut sp in std::mem::take(&mut s.ready) {
            let wanted = want.iter().any(|w| w.key == sp.key);
            if sp.alive() {
                if wanted {
                    kept.push(sp);
                }
                continue;
            }
            let said = sp.run.as_ref().map(|r| read_ready(r.master.as_raw_fd()));
            let said = String::from_utf8_lossy(&said.unwrap_or_default()).into_owned();
            debug_log(&format!("spare died after {:?}", sp.born.elapsed()));
            s.tries.entry(sp.key.clone()).or_default().died(
                now,
                sp.born.elapsed(),
                &said,
                sp.handoff,
            );
        }
        s.ready = kept;
        for w in want {
            let tries = s.tries.entry(w.key.clone()).or_default();
            if s.ready.iter().any(|sp| sp.key == w.key) || !tries.may_spawn(now) {
                continue;
            }
            match Spare::spawn(w.key.clone(), &w.argv, w.handoff, winsize(0)) {
                Ok(sp) => s.ready.push(sp),
                Err(e) => debug_log(&format!("spare not started: {e}")),
            }
        }
    });
}

/// The ready [`Spare`] under `key` ([`spare_key`], [`attach_spare_key`]), when there is a
/// live one old enough to use.
pub fn take_spare(key: &str) -> Option<Spare> {
    with_spares(|s| {
        let i = s.ready.iter().position(|sp| sp.key == key)?;
        if s.ready[i].born.elapsed() < SPARE_MIN_AGE {
            return None;
        }
        let mut sp = s.ready.swap_remove(i);
        if let Some(t) = s.tries.get_mut(key) {
            t.fails = 0;
        }
        sp.alive().then_some(sp)
    })
}

/// Close every [`Spare`] (the view is quitting).
pub fn drop_spares() {
    let ready = with_spares(|s| std::mem::take(&mut s.ready));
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
        session_id: &'a str,
        fallback: &'a [String],
    },
}

impl<'a> Launch<'a> {
    /// The child, and for a spare the command to open the session afresh with.
    fn start(self, size: Option<libc::winsize>) -> io::Result<(Spawned, Option<&'a [String]>)> {
        match self {
            Launch::Fresh { argv, cwd } => Ok((spawn_pty(argv, cwd, size)?, None)),
            Launch::Spare {
                spare,
                cwd,
                job_id,
                session_id,
                fallback,
            } => match spare.start(size, cwd, job_id, session_id) {
                Ok(run) => Ok((run, Some(fallback))),
                Err(e) => {
                    debug_log(&format!("spare unusable ({e}); starting afresh"));
                    Ok((spawn_pty(fallback, None, size)?, None))
                }
            },
        }
    }
}

/// Typed `data` with its keys as they are without Caps Lock and Num Lock, which the kitty keyboard
/// protocol reports with every key (`CSI 93;69u` is Ctrl+] with Caps Lock on): for telling what a key is.
fn unlocked(data: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    const LOCKS: u32 = 64 | 128;
    if !data.windows(2).any(|w| w == b"\x1b[") {
        return data.into();
    }
    let mut out = Vec::with_capacity(data.len());
    for p in pieces(data) {
        let key = p.strip_prefix(b"\x1b[").and_then(|p| {
            let (last, params) = p.split_last()?;
            let params = std::str::from_utf8(params).ok()?;
            let (key, rest) = params.split_once(';')?;
            let end = rest.find([':', ';']).unwrap_or(rest.len());
            let mods = rest[..end].parse::<u32>().ok()?.checked_sub(1)?;
            let plain = mods & !LOCKS;
            let is_key = matches!(last, b'u' | b'~' | b'A'..=b'H' | b'P'..=b'S');
            (is_key && plain != mods).then_some((key, plain, &rest[end..], *last))
        });
        match key {
            // `CSI 1;1D` is `CSI D`.
            Some(("1", 0, "", last)) => out.extend_from_slice(&[0x1b, b'[', last]),
            Some((key, mods, rest, last)) => {
                out.extend_from_slice(format!("\x1b[{key};{}{rest}", mods + 1).as_bytes());
                out.push(last);
            }
            None => out.extend_from_slice(p),
        }
    }
    out.into()
}

/// Ctrl+] as typed: the raw byte, its kitty keyboard protocol form (`CSI 93;5u`, with any
/// event type) when the session turned that protocol on, or its modifyOtherKeys form.
fn is_detach(data: &[u8]) -> bool {
    let keys: [&[u8]; 3] = [b"\x1b[93;5u", b"\x1b[93;5:1u", b"\x1b[27;5;93~"];
    let typed = unlocked(data);
    data.contains(&DETACH_KEY) || keys.iter().any(|k| typed.windows(k.len()).any(|w| w == *k))
}

fn winsize(fd: RawFd) -> Option<libc::winsize> {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    (unsafe { libc::ioctl(fd, libc::TIOCGWINSZ as _, &mut ws) } == 0).then_some(ws)
}

fn spawn(
    argv: &[String],
    cwd: Option<&Path>,
    slave: OwnedFd,
    marks: Option<&str>,
) -> io::Result<Child> {
    let (prog, args) = argv
        .split_first()
        .ok_or_else(|| io::Error::other("empty command"))?;
    let mut cmd = Command::new(prog);
    cmd.args(args);
    match marks {
        Some(token) => cmd.env(super::marks::ENV, token),
        None => cmd.env_remove(super::marks::ENV),
    };
    if let Some(dir) = cwd.filter(|d| d.is_dir()) {
        cmd.current_dir(dir);
    }
    spawn_in_pty(&mut cmd, slave)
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

/// Write what of `data` a terminal that is ready takes, without waiting for more room. Its
/// descriptor is made non-blocking only meanwhile: the [`Keeper`] shares that.
fn write_ready(fd: RawFd, data: &[u8]) -> io::Result<usize> {
    // SAFETY: fcntl on an open descriptor; `data` is a valid buffer of the length passed.
    let (n, e) = unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
        let n = libc::write(fd, data.as_ptr().cast(), data.len());
        let e = io::Error::last_os_error();
        libc::fcntl(fd, libc::F_SETFL, flags);
        (n, e)
    };
    match e.kind() {
        _ if n >= 0 => Ok(n as usize),
        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock => Ok(0),
        _ => Err(e),
    }
}

/// What goes between the view and the session beyond what is read and written at once.
#[derive(Default)]
struct Between {
    /// What it wrote while something was sent to it, still to be shown.
    ahead: Vec<u8>,
    /// What it has not taken yet, as it reads nothing.
    unsent: Vec<u8>,
    /// Something typed was lost as too much: so is all after it, until what waits is gone.
    full: bool,
}

/// How long a session that takes nothing and says nothing is waited for, before the view goes on
/// and sends the rest as it is taken.
const TAKES_NOTHING: Duration = Duration::from_millis(500);
/// The most that is kept for it. What is typed beyond that is lost, as in any terminal.
const UNSENT_MAX: usize = 4 << 20;

/// Write `data` to the session, keeping what it writes meanwhile in `it.ahead`: one that is
/// writing itself reads nothing until that is taken, and would wait for us as we for it. What one that
/// reads nothing at all doesn't take stays in `it.unsent`, so that keys of the view's own are still read.
fn send(m: RawFd, data: &[u8], it: &mut Between) -> io::Result<()> {
    // One that already takes nothing isn't waited for again: a paste comes in many small reads, and `ctrl+]`
    // stands behind them.
    let patience = match it.unsent.is_empty() {
        true => TAKES_NOTHING,
        false => Duration::ZERO,
    };
    it.full &= !it.unsent.is_empty();
    it.full |= it.unsent.len() + data.len() > UNSENT_MAX;
    if !it.full {
        it.unsent.extend_from_slice(data);
    }
    push_on(m, it, patience)
}

/// Send on what is in `it.unsent`, until nothing was taken or said for `patience`.
fn push_on(m: RawFd, it: &mut Between, patience: Duration) -> io::Result<()> {
    let mut buf = [0u8; 16 * 1024];
    let (began, mut done, mut last) = (Instant::now(), 0, Instant::now());
    while done < it.unsent.len() {
        // It has ended: what it said last is still to be read, and that says how.
        let Ok(n) = write_ready(m, &it.unsent[done..]) else {
            it.unsent.clear();
            return Ok(());
        };
        done += n;
        if n > 0 {
            last = Instant::now();
            continue;
        }
        let mut fds = [libc::pollfd {
            fd: m,
            events: libc::POLLIN | libc::POLLOUT,
            revents: 0,
        }];
        wait_readable(&mut fds, 20.min(patience.as_millis() as i32));
        if fds[0].revents & libc::POLLIN != 0 {
            match read_fd(m, &mut buf) {
                Ok(n) if n > 0 => it.ahead.extend_from_slice(&buf[..n]),
                // It ended, as the loop finds too.
                _ => {
                    it.unsent.clear();
                    return Ok(());
                }
            }
            last = Instant::now();
        }
        // Also one that writes on and on is not waited for long.
        if last.elapsed() >= patience || began.elapsed() >= patience * 4 {
            break;
        }
    }
    it.unsent.drain(..done);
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
/// point ([`super::relink::Relink`]).
pub fn run_pty(
    argv: &[String],
    cwd: Option<&Path>,
    io: PtyIo,
    hold: bool,
    links: Option<&Target>,
) -> io::Result<End> {
    let run = spawn_pty(argv, cwd, io.size())?;
    let hold = hold.then_some(Hold {
        lead: b"",
        on_view_screen: false,
        interstitial: None,
    });
    relay(run, io, hold, links, "")
}

/// Where a session is while it is being opened, for the opening screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Nothing from it yet (ssh, `claude attach` starting).
    Connecting,
    /// It is drawing, not ready to be shown yet.
    Attaching,
    /// It drew at another size and is redrawing at ours.
    Fitting,
}

/// What the opening screen shows: how long the session has been opening, and where it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Waiting {
    pub since: Duration,
    pub phase: Phase,
}

/// Draws the view's opening screen on the terminal.
pub type Interstitial<'a> = &'a mut dyn FnMut(&Waiting) -> io::Result<()>;

/// How a session is first shown: its output is held back until it is ready (its prompt box
/// drawn at our width, a screen without one gone quiet, or a time limit), then shown in one
/// synchronized frame after `lead`. Meanwhile `interstitial` (if any) draws the view's own
/// opening screen, from [`INTERSTITIAL_AFTER`] on.
pub struct Hold<'a> {
    pub lead: &'static [u8],
    /// The terminal stays on the view's alternate screen and the session's own switches between
    /// screens are dropped: what it writes off its screen (Claude Code's "Waking session …"
    /// before it switches, "Session … has exited" after it leaves) never reaches the shell's
    /// screen or scrollback.
    pub on_view_screen: bool,
    pub interstitial: Option<Interstitial<'a>>,
}

/// When the opening screen is due: only once the session has been opening for
/// [`INTERSTITIAL_AFTER`] without being shown, then every [`INTERSTITIAL_EVERY`].
struct Opening {
    started: Instant,
    drawn: Option<Instant>,
}

impl Opening {
    fn new(started: Instant) -> Opening {
        Opening {
            started,
            drawn: None,
        }
    }

    /// Whether to draw it now, while the session is not shown yet.
    fn due(&mut self, now: Instant) -> bool {
        let due = now.duration_since(self.started) >= INTERSTITIAL_AFTER
            && self
                .drawn
                .is_none_or(|t| now.duration_since(t) >= INTERSTITIAL_EVERY);
        if due {
            self.drawn = Some(now);
        }
        due
    }

    fn waiting(&self, now: Instant, phase: Phase) -> Waiting {
        Waiting {
            since: now.duration_since(self.started),
            phase,
        }
    }
}

/// What typed input does around the opening screen: while it is up only Esc (go back) and
/// terminal replies count, and for [`REVEAL_GRACE`] after the session replaced it an Esc
/// still goes back instead of reaching the session.
#[derive(Default)]
struct Gate {
    drawn: bool,
    grace_until: Option<Instant>,
    revealed: bool,
}

#[derive(Debug, PartialEq)]
enum Gated {
    /// Go back to the list.
    Cancel,
    /// Only the terminal replies in it go on.
    Replies,
    /// It goes on as usual.
    Pass,
}

impl Gate {
    /// The opening screen was drawn.
    fn drew(&mut self) {
        self.drawn = true;
    }

    /// The session is shown (from `now`); once.
    fn shown(&mut self, now: Instant) {
        if !std::mem::replace(&mut self.revealed, true) && self.drawn {
            self.grace_until = Some(now + REVEAL_GRACE);
        }
    }

    /// What `data`, typed at `now`, does; `waiting`: the session was not shown yet when the
    /// relay started waiting for it.
    fn judge(&self, data: &[u8], waiting: bool, now: Instant) -> Gated {
        let grace = self.grace_until.is_some_and(|t| now < t);
        if !(waiting || grace) {
            Gated::Pass
        } else if has_esc(data) {
            Gated::Cancel
        } else if waiting {
            Gated::Replies
        } else {
            Gated::Pass
        }
    }
}

/// Whether typed `data` holds an Esc press: a lone ESC (at the end, before another ESC, or
/// before a plain key, as Esc then a key quickly), or its kitty keyboard form. An ESC that
/// starts a sequence (an arrow, a reply) is not one; nor is a trailing ESC after a reply (the
/// next reply's start).
fn has_esc(data: &[u8]) -> bool {
    let mut after_reply = false;
    for p in pieces(data) {
        if p[0] != 0x1b {
            after_reply = false;
            continue;
        }
        if p == ESC {
            return !after_reply;
        }
        if p.starts_with(b"\x1b[27u") || p.starts_with(b"\x1b[27;") && p.ends_with(b"u") {
            return true;
        }
        match p[1] {
            b'[' | b'O' | b']' | b'P' | b'_' => {}
            // ESC ESC is parsed as one piece; ESC and a plain key is Esc then the key.
            _ => return true,
        }
        after_reply = reply_kind(p).is_some();
    }
    false
}

/// Only the terminal replies in `keys`.
fn only_replies(keys: &[u8]) -> Vec<u8> {
    pieces(keys)
        .filter(|p| p[0] == 0x1b && reply_kind(p).is_some())
        .flatten()
        .copied()
        .collect()
}

/// [`run_pty`] for a child already started. `session` names it for [`reap_stuck`].
fn relay(
    run: Spawned,
    io: PtyIo,
    hold: Option<Hold>,
    links: Option<&Target>,
    session: &str,
) -> io::Result<End> {
    let Spawned {
        master,
        mut child,
        marks,
    } = run;
    // From here on nothing hangs the child up: should this process die first, the keeper
    // takes the PTY over and asks the child to leave.
    let mut keeper = Keeper::spawn(master.as_raw_fd(), child.id());
    let (rows, cols) = io.size().map_or((24, 80), |w| (w.ws_row, w.ws_col));
    let mut screen = vt100::Parser::new(dim(rows, 24), dim(cols, 80), 0);
    let mut notice = None;
    let mut last = Vec::new();
    let mut it = Between::default();
    let res = pump(
        master.as_raw_fd(),
        io,
        hold,
        links,
        marks.as_deref(),
        &mut screen,
        keeper.as_mut(),
        &mut notice,
        &mut last,
        &mut it,
    );
    let (end, sent) = match res {
        Ok((end, sent)) => (Ok(end), sent),
        // Our terminal went away; the child still has to be asked out.
        Err(e) => (Err(e), false),
    };
    // Left while the helper's link was down: there is no `claude attach` to ask out, so the
    // helper is hung up (its terminal closed), which ends its stream.
    let unlinked = notice.is_some_and(|n| !n.back);
    // What it has not taken yet was typed for it: it goes before what is typed with leaving.
    if !unlinked {
        last.splice(0..0, it.unsent.drain(..));
    }
    let gone = matches!(end, Ok(End::Exited(_) | End::Ended(_)));
    let flags = Leaving::register(session);
    // Leaving must not hold up the screen: the child is asked out of the session in the
    // background and its output drained until it goes.
    if unlinked {
        flags.hangup.store(true, Ordering::Relaxed);
    }
    std::thread::spawn(move || {
        let left = Instant::now();
        let mut leaver = Leaver::new(left, sent);
        let m = master.as_raw_fd();
        let mut buf = [0u8; 4096];
        let hung_up = loop {
            if matches!(child.try_wait(), Ok(Some(_))) {
                break false;
            }
            if flags.hangup.load(Ordering::Relaxed) {
                break true;
            }
            let to_write = if last.is_empty() { 0 } else { libc::POLLOUT };
            let mut p = [libc::pollfd {
                fd: m,
                events: libc::POLLIN | to_write,
                revents: 0,
            }];
            wait_readable(&mut p, 100);
            if p[0].revents & to_write != 0 {
                match write_ready(m, &last) {
                    Ok(n) => drop(last.drain(..n)),
                    Err(_) => last.clear(),
                }
                if last.is_empty() {
                    leaver.next = Instant::now() + LAST_GAP;
                }
            }
            if p[0].revents & !to_write != 0 {
                match read_fd(m, &mut buf) {
                    Ok(n) if n > 0 => screen.process(&buf[..n]),
                    // The child closed its terminal: it is going.
                    _ => break false,
                }
            }
            if gone {
                continue;
            }
            if let Some(k) = keeper.as_mut() {
                k.hint(screen.screen());
            }
            let now = Instant::now();
            if !last.is_empty() {
                if now - left < LAST_FOR {
                    continue;
                }
                last.clear();
            }
            if let Some(key) = leaver.due(now, screen.screen()) {
                // Never waits: a session that reads nothing has no room, and the key is sent again.
                let _ = write_ready(m, key);
            }
            flags.stuck.store(leaver.stuck(now), Ordering::Relaxed);
        };
        // A stuck attach of a session being opened again is hung up (closing its terminal,
        // never a kill); the keeper first, as it holds the terminal too.
        drop(keeper);
        drop(master);
        let _ = child.wait();
        flags.done();
        debug_log(&format!(
            "attach child gone {:?} after the relay (hung up: {hung_up})",
            left.elapsed()
        ));
    });
    end
}

/// When to send the key that takes `claude attach` out of the session, after the relay.
struct Leaver {
    left: Instant,
    next: Instant,
    sent: u32,
}

impl Leaver {
    /// `sent`: the relay already sent one (the Esc that leaves agent view).
    fn new(left: Instant, sent: bool) -> Leaver {
        Leaver {
            left,
            next: if sent { left + RESEND_EVERY } else { left },
            sent: u32::from(sent),
        }
    }

    /// The key to send now, if one is due: once the child has drawn a screen (or after
    /// [`READY_WAIT`]), chosen for that screen.
    fn due(&mut self, now: Instant, screen: &vt100::Screen) -> Option<&'static [u8]> {
        let since = now - self.left;
        if now < self.next || since >= RESEND_STOP {
            return None;
        }
        if !drew_a_screen(screen) && since < READY_WAIT {
            return None;
        }
        self.sent += 1;
        let gap = if since < RESEND_FOR {
            RESEND_EVERY
        } else {
            RESEND_SLOW
        };
        self.next = now + gap;
        Some(leave_key(screen))
    }

    /// Still there after the quick resends: it may be hung up if its session is reopened.
    fn stuck(&self, now: Instant) -> bool {
        now - self.left >= RESEND_FOR
    }
}

/// Whether `claude attach` has drawn something beyond its "Attaching…" line (it has set raw
/// mode by then, so a key reaches it).
fn drew_a_screen(screen: &vt100::Screen) -> bool {
    agent_view_on(screen) || box_fits(screen).is_some() || drawn_rows(screen) >= SHOW_ROWS
}

/// A session's attaches still leaving in the background.
struct Leaving {
    session: String,
    flags: std::sync::Arc<LeaveFlags>,
}

#[derive(Default)]
struct LeaveFlags {
    stuck: AtomicBool,
    hangup: AtomicBool,
    gone: AtomicBool,
}

impl LeaveFlags {
    fn done(&self) {
        self.gone.store(true, Ordering::Relaxed);
    }
}

static LEAVING: std::sync::Mutex<Vec<Leaving>> = std::sync::Mutex::new(Vec::new());

impl Leaving {
    fn register(session: &str) -> std::sync::Arc<LeaveFlags> {
        let flags = std::sync::Arc::new(LeaveFlags::default());
        let mut all = LEAVING.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|l| !l.flags.gone.load(Ordering::Relaxed));
        if !session.is_empty() {
            all.push(Leaving {
                session: session.to_owned(),
                flags: flags.clone(),
            });
        }
        flags
    }
}

/// Before `session` is opened again: hang up its earlier attaches that never left (past
/// [`RESEND_FOR`]), so they do not pile up. Attaches still leaving normally are left alone.
pub fn reap_stuck(session: &str) {
    let all = LEAVING.lock().unwrap_or_else(|e| e.into_inner());
    for l in all.iter().filter(|l| l.session == session) {
        if l.flags.stuck.load(Ordering::Relaxed) {
            l.flags.hangup.store(true, Ordering::Relaxed);
        }
    }
}

/// What a keeper runs (`$1`: the child's pid): fd 4 is the session's PTY, fd 5 a pipe from
/// the view, which sends `z` or `e` whenever the key that takes the child out changes (Esc
/// while agent view is up). The pipe ending means the view is gone: the keeper then drains
/// the PTY (so the child never gets a hangup) and sends that key every 2 s while the child
/// stays, Esc at most twice (a third could reach a session), for at most 80 s.
const KEEPER_SCRIPT: &str = "k=z; while IFS= read -r l <&5; do k=$l; done; \
    cat <&4 >/dev/null 2>&1 & i=0; \
    while kill -0 \"$1\" 2>/dev/null && [ $i -lt 40 ]; do \
    if [ \"$k\" != e ]; then printf '\\032' >&4; elif [ $i -lt 2 ]; then printf '\\033' >&4; fi; \
    sleep 2; i=$((i+1)); done; wait";

/// A small `sh`, in a session of its own (a closing terminal does not reach it), holding a
/// session's PTY open for as long as the view might not be there to: if the view quits,
/// crashes or loses its terminal while a session is open or still leaving, `claude attach`
/// is asked to leave with its own key instead of being hung up. Killed once the child is gone.
struct Keeper {
    proc: Child,
    /// The view's end of the pipe: closing it (this process dying) wakes the keeper.
    tell: Option<OwnedFd>,
    /// Whether the keeper was last told agent view is up.
    agent_view: bool,
}

impl Keeper {
    fn spawn(master: RawFd, child: u32) -> Option<Keeper> {
        let (r, w) = cloexec_pipe().ok()?;
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", KEEPER_SCRIPT, "keeper", &child.to_string()])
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
        match spawn_locked(&mut cmd, &[4, 5]) {
            Ok(proc) => Some(Keeper {
                proc,
                tell: Some(w),
                agent_view: false,
            }),
            Err(e) => {
                debug_log(&format!("no keeper for the attach: {e}"));
                None
            }
        }
    }

    /// Tell the keeper which key would take the child out of `screen`, when that changed.
    fn hint(&mut self, screen: &vt100::Screen) {
        let agent_view = agent_view_on(screen);
        if agent_view != self.agent_view {
            self.agent_view = agent_view;
            if let Some(t) = &self.tell {
                let _ = write_all_fd(t.as_raw_fd(), if agent_view { b"e\n" } else { b"z\n" });
            }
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

/// Whatever `fd` already holds (up to 64 KiB), without waiting.
fn read_ready(fd: RawFd) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    while out.len() < 65536 {
        let mut p = [libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        }];
        wait_readable(&mut p, 0);
        if p[0].revents & libc::POLLIN == 0 {
            break;
        }
        match read_fd(fd, &mut buf) {
            Ok(n) if n > 0 => out.extend_from_slice(&buf[..n]),
            _ => break,
        }
    }
    out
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

/// Ctrl+Z, `claude attach`'s own way out, or Esc when agent view is up (there Ctrl+Z suspends
/// `claude attach` instead, and Esc leaves it).
fn leave_key(screen: &vt100::Screen) -> &'static [u8] {
    if agent_view_on(screen) {
        ESC
    } else {
        CTRL_Z
    }
}

/// Whether `claude attach` shows agent view, judged by its fixed layout only, never by text
/// that a session's transcript could hold: its footer (`enter to return · …`) as the screen's
/// last line, or its header (`New sessions: …`) beside the logo at the top.
fn agent_view_on(screen: &vt100::Screen) -> bool {
    let rows = screen_rows(screen);
    let squeeze = |r: &str| -> String {
        r.chars()
            .filter(|c| !c.is_whitespace())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let footer = rows
        .iter()
        .rev()
        .find(|r| !r.trim().is_empty())
        .is_some_and(|r| squeeze(r).starts_with("entertoreturn"));
    let header = rows.iter().take(5).any(|r| {
        let t = r.trim_start();
        (t.starts_with('▐') || t.starts_with('▝')) && squeeze(r).contains("newsessions:")
    });
    footer || header
}

/// The relay's ends: keys come from `input`, the session goes to `output`; `size_from` is the
/// terminal whose size the PTY follows (re-read when `winch` is set).
#[derive(Clone, Copy)]
pub struct PtyIo<'a> {
    pub input: RawFd,
    pub output: RawFd,
    pub size_from: Option<RawFd>,
    pub winch: Option<&'a AtomicBool>,
    /// Leave the session when set: the view is ending ([`super::ending`]).
    pub ending: Option<&'a AtomicBool>,
    /// Ctrl+V in a session on another machine, whose Claude Code reads that machine's
    /// clipboard: starts putting the view's clipboard image there; `None` (no image) lets the
    /// key through.
    pub paste: Option<PasteImage<'a>>,
    /// Opens a link clicked in a session on another machine ([`super::clicks`]); None leaves
    /// every click to the session but one on a link of pooltime's own.
    pub open: Option<OpenLink<'a>>,
    /// The ids links name the open session by: a click on one does nothing.
    pub own: &'a [String],
    /// What sessions told their owner, for the bottom row.
    pub news: Option<super::news::Line<'a>>,
    /// A row of the view's own over the session, which gets the rows under it.
    pub top: Option<super::top_row::Line<'a>>,
}

impl PtyIo<'_> {
    /// The size that the session is to have.
    fn size(&self) -> Option<libc::winsize> {
        let mut ws = self.size_from.and_then(winsize)?;
        if self.top.is_some() && ws.ws_row > 1 {
            ws.ws_ypixel -= ws.ws_ypixel / ws.ws_row;
            ws.ws_row -= 1;
        }
        Some(ws)
    }
}

/// See [`PtyIo::open`].
pub type OpenLink<'a> = &'a (dyn Fn(&str) + Sync);

/// Open `url` in the browser here, without waiting for it.
fn open_here(url: &str) {
    debug_log("opening a clicked link");
    let url = url.to_owned();
    std::thread::spawn(move || crate::cli::client::open_browser(&url));
}

/// See [`PtyIo::paste`].
pub type PasteImage<'a> = &'a (dyn Fn() -> Option<Sending> + Sync);

/// An image on its way to the session's machine.
pub struct Sending {
    pub machine: String,
    /// Its path there, or why it did not get there; once.
    pub done: std::sync::mpsc::Receiver<Result<String, String>>,
}

/// The line over the session's bottom row about a pasted image: on its way, or why it failed
/// (for [`PASTE_FAILED_FOR`]). The session keeps drawing under it.
enum PasteNote {
    Sending {
        since: Instant,
        sending: Sending,
        drawn: Option<Instant>,
    },
    Failed {
        text: String,
        until: Instant,
        drawn: Option<Instant>,
    },
}

/// How long a failed paste says why.
const PASTE_FAILED_FOR: Duration = Duration::from_secs(8);

impl PasteNote {
    fn sending_now(now: Instant, sending: Sending) -> PasteNote {
        PasteNote::Sending {
            since: now,
            sending,
            drawn: None,
        }
    }

    fn sending(&self) -> bool {
        matches!(self, PasteNote::Sending { .. })
    }

    /// Whether it is to be drawn (again) now.
    fn due(&mut self, now: Instant) -> bool {
        let (PasteNote::Sending { drawn, .. } | PasteNote::Failed { drawn, .. }) = self;
        let due = drawn.is_none_or(|t| now.duration_since(t) >= NOTICE_EVERY);
        if due {
            *drawn = Some(now);
        }
        due
    }

    fn text(&self, now: Instant) -> String {
        match self {
            PasteNote::Sending { since, sending, .. } => {
                let since = now.duration_since(*since);
                let spin = super::model::spinner((since.as_millis() / 80) as u64);
                let secs = match since.as_secs() {
                    0 => String::new(),
                    s => format!(" {s}s"),
                };
                format!(
                    "{spin} sending your image to {}…{secs} · esc cancels",
                    sending.machine
                )
            }
            PasteNote::Failed { text, .. } => text.clone(),
        }
    }
}

/// `text` in the view's amber on the bottom row of a screen of `rows` x `cols`, leaving the
/// cursor and colours as they were.
fn bottom_line(text: &str, rows: u16, cols: u16) -> Vec<u8> {
    let room = usize::from(cols).saturating_sub(2);
    let text = super::news::cut(text, room);
    let (r, g, b) = match super::ui::AMBER {
        ratatui::style::Color::Rgb(r, g, b) => (r, g, b),
        _ => (255, 193, 7),
    };
    format!("\x1b7\x1b[{rows};1H\x1b[0m\x1b[2K\x1b[38;2;{r};{g};{b}m  {text}\x1b[0m\x1b8")
        .into_bytes()
}

/// The session's own bottom row, drawn again where [`bottom_line`] was.
fn own_bottom_line(screen: &vt100::Screen) -> Vec<u8> {
    let (rows, cols) = screen.size();
    let last = usize::from(rows.get()).saturating_sub(1);
    let row = screen.rows_formatted(0, cols.get()).nth(last);
    let mut out = format!("\x1b7\x1b[{};1H\x1b[0m\x1b[2K", rows.get()).into_bytes();
    out.extend(row.unwrap_or_default().into_bytes());
    out.extend_from_slice(b"\x1b[0m\x1b8");
    out
}

/// Esc or Ctrl+C pressed on its own, raw or in its kitty keyboard form.
fn is_cancel(data: &[u8]) -> bool {
    let data = &*unlocked(data);
    [
        &b"\x1b"[..],
        b"\x1b[27u",
        b"\x1b[27;1u",
        b"\x1b[27;1:1u",
        b"\x03",
        b"\x1b[99;5u",
        b"\x1b[99;5:1u",
        b"\x1b[27;5;99~",
    ]
    .contains(&data)
}

/// Drop what was typed from the first Enter on: the image it was to go with isn't coming. A
/// newline (Alt+Enter) and pasted text, which may go over several reads, stay.
fn drop_from_enter(held: &mut Vec<Vec<u8>>) {
    let all = held.concat();
    let mut pasted = false;
    let first = (0..all.len()).find(|&i| {
        let rest = &all[i..];
        if rest.starts_with(b"\x1b[200~") {
            pasted = true;
        } else if rest.starts_with(b"\x1b[201~") {
            pasted = false;
        }
        let enter = (all[i] == b'\r' && (i == 0 || all[i - 1] != 0x1b))
            || rest.starts_with(b"\x1b[13u")
            || rest.starts_with(b"\x1b[13;1");
        enter && !pasted
    });
    let Some(mut left) = first else {
        return;
    };
    for read in held.iter_mut() {
        read.truncate(left);
        left -= read.len();
    }
    held.retain(|r| !r.is_empty());
}

/// Ctrl+V pressed on its own: the raw byte, or its kitty keyboard or modifyOtherKeys form.
fn is_ctrl_v(data: &[u8]) -> bool {
    let data = &*unlocked(data);
    [
        &b"\x16"[..],
        b"\x1b[118;5u",
        b"\x1b[118;5:1u",
        b"\x1b[27;5;118~",
    ]
    .contains(&data)
}

/// `path` typed into the session as a bracketed paste, the way a terminal pastes text: Claude
/// Code takes a pasted image file's path as the image.
fn pasted_path(path: &str) -> Vec<u8> {
    [&b"\x1b[200~"[..], path.as_bytes(), b"\x1b[201~"].concat()
}

/// The relay loop: until the user leaves or the child ends. Returns how it ended and whether
/// a leave key (the Esc that leaves agent view) was already sent. `marks`: the attach helper's
/// token ([`super::marks`]). While the helper says its link is down, the session's screen
/// stays with `notice` over it and nothing typed goes on but the ways out (`Ctrl+]`, `←` at
/// an empty prompt); the attach it then gets back is held and shown afresh, as an opening is.
/// `last`: what the child is still to get before it is asked out.
#[allow(clippy::too_many_arguments)]
fn pump(
    m: RawFd,
    io: PtyIo,
    hold: Option<Hold>,
    links: Option<&Target>,
    marks: Option<&str>,
    screen: &mut vt100::Parser,
    mut keeper: Option<&mut Keeper>,
    notice: &mut Option<Notice>,
    last: &mut Vec<u8>,
    it: &mut Between,
) -> io::Result<(End, bool)> {
    let PtyIo {
        input,
        output,
        size_from: _,
        winch,
        ending,
        paste,
        open,
        own,
        news,
        top,
    } = io;
    let mut news = news.map(super::news::Bottom::new);
    let mut buf = vec![0u8; 65536];
    let started = Instant::now();
    let (lead, on_view_screen, mut interstitial) = match hold {
        Some(h) => (Some(h.lead), h.on_view_screen, h.interstitial),
        None => (None, false, None),
    };
    let hold_for = if interstitial.is_some() {
        HOLD_LONG
    } else {
        HOLD_MAX
    };
    let mut reveal = Reveal::new(started, lead.map(|_| started + hold_for));
    let mut opening = Opening::new(started);
    let mut nudge = Nudge::default();
    let mut left = LeftWatch::default();
    let mut out = Shown::new(output, lead, links);
    out.on_view_screen = on_view_screen;
    let (rows, cols) = screen.screen().size();
    out.resize(rows, cols)?;
    if let Some(line) = top {
        out.under(super::top_row::TopRow::new(line, rows.get(), cols.get()))?;
    }
    let mut queries = Queries::default();
    let mut replies = Replies::new();
    let mut gate = Gate::default();
    let mut marks = marks.map(Scanner::new);
    // The helper's last word, before it ends.
    let mut ended: Option<String> = None;
    // An attach got back after the link went is held until it is ready.
    let mut reattach = false;
    let mut pasting: Option<PasteNote> = None;
    let mut clicks = super::clicks::Clicks::default();
    // What was typed while an image was on its way, read by read: it goes on after the image, so
    // an Enter never sends the prompt without it.
    let mut held: Vec<Vec<u8>> = Vec::new();
    // The image those were typed after is not on the session's screen: it never came.
    let mut no_image = false;
    loop {
        if ending.is_some_and(|e| e.load(Ordering::Relaxed)) {
            return Ok((End::Detached, false));
        }
        let now = Instant::now();
        if !out.waiting() {
            gate.shown(now);
            // The opening screen is for the first hold only.
            interstitial = None;
        }
        shown_again(&out, &mut reattach, notice, &reveal, now);
        let unlinked = notice.as_ref().is_some_and(|n| !n.back);
        // Judged as of now: keys typed at the opening screen and read in the pass that shows
        // the session are still the opening screen's.
        let waiting = out.waiting();
        if waiting {
            // Replies cut across reads are put together while nothing typed but them goes on.
            replies.expect(now + START_REPLIES);
        }
        if nudge.restore_due(now) {
            if let Some(ws) = io.size() {
                set_size(m, &ws);
            }
        }
        if winch.is_some_and(|w| w.swap(false, Ordering::Relaxed)) {
            if let Some(ws) = io.size() {
                set_size(m, &ws);
                let (rows, cols) = (dim(ws.ws_row, 24), dim(ws.ws_col, 80));
                screen.set_size(rows, cols);
                out.resize(rows, cols)?;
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
        let mut wait = if busy { 10 } else { 200 };
        if notice.is_some() || pasting.is_some() {
            wait = wait.min(NOTICE_EVERY.as_millis() as i32);
        }
        if news.as_ref().is_some_and(super::news::Bottom::waits) {
            wait = wait.min(NOTICE_EVERY.as_millis() as i32);
        }
        if let Some(due) = replies.due() {
            let ms = due.saturating_duration_since(Instant::now()).as_millis();
            wait = wait.min(ms.max(1) as i32);
        }
        if !it.unsent.is_empty() {
            push_on(m, it, Duration::ZERO)?;
            wait = wait.min(20);
            fds[1].events |= libc::POLLOUT;
        }
        if !it.ahead.is_empty() {
            wait = 0;
        }
        wait_readable(&mut fds, wait);
        let now = Instant::now();
        // An unfinished sequence typed in that waited long enough (a lone Esc) goes on, unless
        // the link is down.
        if let Some(keys) = replies.flush(now, &queries).filter(|_| !unlinked) {
            match soften(gate.judge(&keys, waiting || out.waiting(), now), reattach) {
                Gated::Cancel => return Ok((End::Returned, false)),
                Gated::Replies => send(m, &only_replies(&keys), it)?,
                Gated::Pass => send(m, &keys, it)?,
            }
        }
        // While the link is down a held frame stays held: what the attach that went drew is
        // never shown half done.
        if !unlinked && reveal.tick(now, screen.screen(), &nudge) {
            if let Some(mut ws) = io.size().filter(|w| w.ws_col > 2) {
                // Drawn at another size: narrow by a column and put it back, all inside
                // one synchronized frame, so it redraws at ours.
                ws.ws_col -= 1;
                out.begin()?;
                set_size(m, &ws);
                nudge.start(now);
                debug_log(&format!("attach resize nudge at {}ms", reveal.ms(now)));
            }
        }
        if !unlinked {
            reveal.timeouts(now);
        }
        nudge.expire(now);
        // A partial sequence held back stays for the next read, after our marker.
        out.end_unless(reveal.hold_until.or(nudge.until))?;
        if let Some(draw) = interstitial.as_mut().filter(|_| out.waiting()) {
            if opening.due(now) {
                let phase = if nudge.busy() {
                    Phase::Fitting
                } else if reveal.last_out.is_some() {
                    Phase::Attaching
                } else {
                    Phase::Connecting
                };
                draw(&opening.waiting(now, phase))?;
                gate.drew();
            }
        }
        shown_again(&out, &mut reattach, notice, &reveal, now);
        // Never over the opening screen: that session was not shown yet.
        if let Some(n) = notice.as_mut().filter(|_| !out.waiting() || reattach) {
            if n.due(now) {
                let (rows, cols) = screen.screen().size();
                out.overlay(&n.bytes(now, rows.get(), cols.get()))?;
            }
        }
        // Nothing is pasted, nor said, while the link is down: its own notice is up.
        if notice.is_none() && !out.waiting() {
            let (rows, cols) = screen.screen().size();
            let result = match pasting.as_ref() {
                Some(PasteNote::Sending { sending, .. }) => match sending.done.try_recv() {
                    Err(std::sync::mpsc::TryRecvError::Empty) => None,
                    Err(_) => Some(Err("the copy stopped".to_owned())),
                    Ok(r) => Some(r.map_err(|e| format!("{}: {e}", sending.machine))),
                },
                _ => None,
            };
            match result {
                Some(Ok(path)) => {
                    debug_log("pasted a clipboard image on the session's machine");
                    pasting = None;
                    no_image = false;
                    out.overlay(&own_bottom_line(screen.screen()))?;
                    send(m, &pasted_path(&path), it)?;
                }
                Some(Err(why)) => {
                    drop_from_enter(&mut held);
                    no_image = true;
                    pasting = Some(PasteNote::Failed {
                        text: format!("couldn't paste your image on {why}"),
                        until: now + PASTE_FAILED_FOR,
                        drawn: None,
                    });
                }
                None => {}
            }
            if matches!(&pasting, Some(PasteNote::Failed { until, .. }) if now >= *until) {
                pasting = None;
                out.overlay(&own_bottom_line(screen.screen()))?;
            }
            // What was typed meanwhile, straight to the session: its screen doesn't show what
            // went just before, so a `←` in it is not judged by the screen, but for one typed
            // first when no image came.
            if !held.is_empty() && !pasting.as_ref().is_some_and(PasteNote::sending) {
                let mut reads = std::mem::take(&mut held).into_iter();
                while let Some(keys) = reads.next() {
                    if let Some(sending) = paste.filter(|_| is_ctrl_v(&keys)).and_then(|p| p()) {
                        pasting = Some(PasteNote::sending_now(now, sending));
                        held = reads.collect();
                        break;
                    }
                    let first = std::mem::take(&mut no_image);
                    match typed(replies.input(&keys, now, &queries), screen.screen()) {
                        Typed::Leave(end) if first => return Ok((end, false)),
                        Typed::Nothing => {}
                        Typed::Leave(_) => {
                            left.press(now);
                            send(m, &keys, it)?;
                        }
                        Typed::Keys { data, left_key } => {
                            if left_key {
                                left.press(now);
                            }
                            send(m, &data, it)?;
                        }
                    }
                }
            }
            if let Some(p) = pasting.as_mut() {
                if p.due(now) {
                    out.overlay(&bottom_line(&p.text(now), rows.get(), cols.get()))?;
                }
            }
        }
        if let Some(b) = news.as_mut() {
            if out.waiting() || notice.is_some() || pasting.is_some() {
                b.hidden();
            } else if !out.mid_frame(now) {
                let (rows, cols) = screen.screen().size();
                match b.turn(now, (rows.get(), cols.get())) {
                    Some(Ok(bytes)) => out.overlay(&bytes)?,
                    Some(Err(())) => out.overlay(&own_bottom_line(screen.screen()))?,
                    None => {}
                }
            }
        }
        out.top_due(now)?;
        // Not while an attach got back is still out of sight: those are dropped.
        let sending = pasting.as_ref().is_some_and(PasteNote::sending);
        let hold_keys = sending && !unlinked && !reattach;
        if fds[0].revents != 0 {
            let mut n = read_fd(input, &mut buf[..1024]).unwrap_or(0);
            if let Some(top) = out.top.as_mut().filter(|_| n > 0) {
                let got = top.up(&buf[..n], &queries, now);
                // Not at the opening screen, which has no such row.
                if got.clicked && !out.waiting() {
                    if !unlinked && !hold_keys {
                        *last = replies.input(&got.data, now, &queries);
                    }
                    return Ok((End::Returned, false));
                }
                if got.data.is_empty() {
                    continue;
                }
                n = got.data.len();
                buf[..n].copy_from_slice(&got.data);
            }
            if let Some(b) = news.as_mut() {
                b.typed(&buf[..n], now);
            }
            if n == 0 || is_detach(&buf[..n]) {
                return Ok((End::Detached, false));
            }
            if hold_keys {
                if is_cancel(&buf[..n]) {
                    debug_log("sending the clipboard image was cancelled");
                    pasting = None;
                    out.overlay(&own_bottom_line(screen.screen()))?;
                    drop_from_enter(&mut held);
                    no_image = true;
                } else {
                    super::presence::touch();
                    held.push(buf[..n].to_vec());
                }
                continue;
            }
            let gated = soften(
                gate.judge(&buf[..n], waiting || out.waiting(), now),
                reattach,
            );
            if gated == Gated::Cancel {
                // Esc at the opening screen (or just after it gave way) goes back to the list.
                debug_log(&format!("attach cancelled at {}ms", reveal.ms(now)));
                return Ok((End::Returned, false));
            }
            if unlinked {
                // Nothing to send it to: dropped (the notice says so), never sent later.
                if let Typed::Leave(end) = typed(buf[..n].to_vec(), screen.screen()) {
                    return Ok((end, false));
                }
                continue;
            }
            let mut keys = replies.input(&buf[..n], now, &queries);
            if gated == Gated::Replies {
                // Nothing typed acts on a screen not shown yet.
                keys = only_replies(&keys);
            }
            match typed(keys, screen.screen()) {
                Typed::Leave(end) => return Ok((end, false)),
                Typed::Nothing => continue,
                Typed::Keys { mut data, left_key } => {
                    // Only when it was typed: the bytes go on unchanged.
                    if gated != Gated::Replies {
                        super::presence::touch();
                    }
                    if let Some(sending) = paste.filter(|_| is_ctrl_v(&data)).and_then(|p| p()) {
                        pasting = Some(PasteNote::sending_now(now, sending));
                        continue;
                    }
                    if gated == Gated::Pass {
                        use super::clicks::{is_own, session_of};
                        let judged = clicks.input(&data, now, |r, c| {
                            out.url_at(r, c).filter(|u| open.is_some() || is_own(u))
                        });
                        for (url, before) in &judged.open {
                            if let Some(id) = session_of(url) {
                                if own.iter().any(|o| o == id) {
                                    continue;
                                }
                                // What came before the click goes to the session first (the end
                                // of a paste, say); what came after it goes nowhere.
                                *last = judged.pass[..*before].to_vec();
                                return Ok((End::Open(id.to_owned()), false));
                            }
                            if let Some(open) = open.filter(|_| !is_own(url)) {
                                open(url);
                            }
                        }
                        data = judged.pass;
                        if data.is_empty() {
                            continue;
                        }
                    }
                    if left_key {
                        left.press(now);
                        replies.expect(now + LEFT_REPLIES);
                    }
                    send(m, &data, it)?;
                }
            }
        }
        if fds[1].revents & !libc::POLLOUT != 0 || !it.ahead.is_empty() {
            let first = it.ahead.len().min(buf.len());
            let got = match first {
                0 => read_fd(m, &mut buf),
                n => {
                    buf[..n].copy_from_slice(&it.ahead[..n]);
                    it.ahead.drain(..n);
                    Ok(n)
                }
            };
            let n = match got {
                Ok(n) if n > 0 => n,
                _ => {
                    let last = last_line(screen.screen());
                    let end = match ended.take() {
                        Some(why) => End::Ended(why),
                        // The attach got back ended before it was shown: say what it said.
                        None if reattach && !last.is_empty() => End::Ended(last),
                        None => End::Exited(last),
                    };
                    return Ok((end, false));
                }
            };
            let pieces = match marks.as_mut() {
                Some(sc) => sc.scan(&buf[..n]),
                None => vec![Piece::Data(buf[..n].to_vec())],
            };
            for piece in pieces {
                let data = match piece {
                    Piece::Data(d) => d,
                    Piece::Mark(Mark::Lost { machine }) => {
                        debug_log(&format!("attach link lost at {}ms", reveal.ms(now)));
                        *notice = Some(Notice::new(now, machine));
                        // Nor do keys that waited for an image go to what the session asks by
                        // then. The image itself still comes.
                        held.clear();
                        // Nor the rest of a paste: without its start it would be typed.
                        it.unsent.clear();
                        continue;
                    }
                    Piece::Mark(Mark::Back) => {
                        debug_log(&format!("attach link back at {}ms", reveal.ms(now)));
                        // Still opening: the opening goes on, with the new attach's output.
                        let first = out.waiting() && !reattach;
                        let (rows, cols) = screen.screen().size();
                        *screen = vt100::Parser::new(rows, cols, 0);
                        let hold = if first { hold_for } else { HOLD_MAX };
                        reveal = Reveal::new(now, Some(now + hold));
                        left = LeftWatch::default();
                        queries = Queries::default();
                        replies = Replies::new();
                        clicks = super::clicks::Clicks::default();
                        match lead.filter(|_| first) {
                            Some(lead) => out.rehold(lead),
                            None => out.rehold(&[RESET_MODES, REATTACH_LEAD].concat()),
                        }
                        reattach = !first;
                        match notice.as_mut().filter(|_| reattach) {
                            Some(n) => n.reattaching(),
                            None => *notice = None,
                        }
                        continue;
                    }
                    Piece::Mark(Mark::Fail { message }) => {
                        ended = Some(message);
                        continue;
                    }
                };
                let data = &data[..];
                out.cap.child(data);
                queries.saw(data, now);
                replies.session_wrote(now, START_REPLIES);
                screen.process(data);
                if let Some(k) = keeper.as_deref_mut() {
                    k.hint(screen.screen());
                }
                if left.saw_agent_view(screen.screen(), Instant::now()) {
                    // Agent view is on screen, so the Esc lands there and leaves `claude attach`.
                    send(m, ESC, it)?;
                    return Ok((End::Returned, true));
                }
                let holding_first = reveal.hold_until.is_some();
                reveal.output(now, screen.screen());
                out.pass(data)?;
                if let Some(b) = news.as_mut() {
                    b.wrote();
                }
                if holding_first {
                    out.end_unless(reveal.hold_until.or(nudge.until))?;
                }
            }
        }
    }
}

/// Once an attach got back after a lost link is shown, the notice goes (the frame that showed
/// it drew over it).
fn shown_again(
    out: &Shown,
    reattach: &mut bool,
    notice: &mut Option<Notice>,
    reveal: &Reveal,
    now: Instant,
) {
    if *reattach && !out.waiting() {
        *reattach = false;
        // A notice the link going again since put up stays.
        if notice.as_ref().is_some_and(|n| n.back) {
            *notice = None;
        }
        debug_log(&format!("reattached session shown at {}ms", reveal.ms(now)));
    }
}

/// Esc while an attach got back after a lost link is held: dropped like other keys, never a
/// way back to the list (it was likely meant for the session).
fn soften(gated: Gated, reattach: bool) -> Gated {
    if reattach && gated == Gated::Cancel {
        Gated::Replies
    } else {
        gated
    }
}

/// How often [`Notice`] is redrawn (its spinner and seconds).
const NOTICE_EVERY: Duration = Duration::from_millis(100);
/// What an attach got back after a lost link is drawn on, after [`RESET_MODES`] (the modes the
/// attach that went had set; the new one sets its own): no scroll region, a clear screen.
const REATTACH_LEAD: &[u8] = b"\x1b[r\x1b[H\x1b[2J";

/// The line over a session's screen while its attach helper gets the link back, in the view's
/// own words and colour for a lost connection: on the bottom row, which the session's redraw
/// replaces.
struct Notice {
    since: Instant,
    machine: String,
    /// A new attach is drawing: it is about to be shown.
    back: bool,
    drawn: Option<Instant>,
}

impl Notice {
    fn new(now: Instant, machine: String) -> Notice {
        Notice {
            since: now,
            machine,
            back: false,
            drawn: None,
        }
    }

    fn reattaching(&mut self) {
        self.back = true;
        self.drawn = None;
    }

    /// Whether it is to be drawn again now.
    fn due(&mut self, now: Instant) -> bool {
        let due = self
            .drawn
            .is_none_or(|t| now.duration_since(t) >= NOTICE_EVERY);
        if due {
            self.drawn = Some(now);
        }
        due
    }

    /// In `room` columns: how to leave stays longest, then that keys are lost.
    fn text(&self, now: Instant, room: usize) -> String {
        let since = now.duration_since(self.since);
        let spin = super::model::spinner((since.as_millis() / 80) as u64);
        let m = &self.machine;
        if self.back {
            return format!("{spin} reattaching on {m}…");
        }
        let secs = since.as_secs();
        let secs = if secs >= 1 {
            format!(" {secs}s")
        } else {
            String::new()
        };
        let lead = format!("{spin} reconnecting to {m}…{secs}");
        let all = format!("{lead} · keys typed now are dropped · ctrl+] leaves");
        if all.width() <= room {
            return all;
        }
        let keys = " · keys are dropped · ctrl+] leaves";
        let short = format!("{spin} reconnecting…{keys}");
        if let Some(t) = [format!("{lead}{keys}"), short]
            .into_iter()
            .find(|t| t.width() <= room)
        {
            return t;
        }
        let leave = " · ctrl+] leaves";
        let lead = super::news::cut(&lead, room.saturating_sub(leave.width()));
        format!("{lead}{leave}")
    }

    /// It drawn on a screen of `rows` x `cols`, leaving the cursor and colours as they were.
    fn bytes(&self, now: Instant, rows: u16, cols: u16) -> Vec<u8> {
        bottom_line(
            &self.text(now, usize::from(cols).saturating_sub(2)),
            rows,
            cols,
        )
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
        // A screen without a box that keeps changing (an animated dialog) is no start-up.
        let long = now - self.started >= DRAWN_MAX;
        if self.hold_until.is_some() && self.drawn && (quiet || long) {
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
    /// The relay ends; the child is then asked out ([`Leaver`]).
    Leave(End),
    /// Only terminal replies: nothing to send.
    Nothing,
    /// Send `data` to the session; `left_key` when it holds a `←`.
    Keys { data: Vec<u8>, left_key: bool },
}

/// Ctrl+] detaches; `←` alone at an empty prompt returns (our `←` never reaches the session);
/// anything else goes to the session. `data` is what [`Replies`] let through.
fn typed(data: Vec<u8>, screen: &vt100::Screen) -> Typed {
    if is_detach(&data) {
        return Typed::Leave(End::Detached);
    }
    if data.is_empty() {
        return Typed::Nothing;
    }
    let keys = unlocked(&data);
    if LEFT_KEYS.contains(&&keys[..]) && prompt_is_empty(screen) {
        return Typed::Leave(End::Returned);
    }
    let left_key = LEFT_KEYS
        .iter()
        .any(|k| keys.windows(k.len()).any(|w| w == *k));
    drop(keys);
    Typed::Keys { data, left_key }
}

/// After a `←` went to the session: watching its screen, for [`LEFT_WINDOW`], for agent view.
#[derive(Default)]
struct LeftWatch {
    at: Option<Instant>,
}

impl LeftWatch {
    fn press(&mut self, now: Instant) {
        self.at = Some(now);
    }

    /// True once agent view shows, within the window after a `←`.
    fn saw_agent_view(&self, screen: &vt100::Screen, now: Instant) -> bool {
        self.at.is_some_and(|t| now.duration_since(t) < LEFT_WINDOW) && agent_view_on(screen)
    }
}

/// The session's output on its way to the terminal: file paths pointed at `links`, and, while
/// a synchronized frame of ours is open, the child's own frame markers dropped (they would end
/// ours early). Only whole escape sequences and UTF-8 characters are passed on: a read that
/// ends inside one keeps that tail for the next, so a marker of ours always lands between
/// two (inside one, the terminal would cut it short and print the rest as text).
struct Shown<'a> {
    fd: RawFd,
    holding: bool,
    /// While the session is not shown yet: our frame's start and its output so far, written
    /// all at once when the first hold ends.
    pending: Option<Vec<u8>>,
    /// An unfinished escape sequence or UTF-8 character held back from the last read.
    carry: Vec<u8>,
    cap: Capture,
    links: Option<Relink>,
    /// See [`Hold::on_view_screen`].
    on_view_screen: bool,
    /// Since when the child is inside a synchronized frame of its own.
    frame: Option<Instant>,
    /// The view's own row over it.
    top: Option<super::top_row::TopRow<'a>>,
}

/// How long a frame the child began is waited for: one that isn't ended by then never is.
const FRAME_MAX: Duration = Duration::from_secs(1);

impl<'a> Shown<'a> {
    /// `hold`: the session is not shown until the first hold ends, then after these bytes.
    fn new(fd: RawFd, hold: Option<&[u8]>, links: Option<&Target>) -> Shown<'a> {
        Shown {
            fd,
            holding: hold.is_some(),
            pending: hold.map(|lead| [SYNC_BEGIN, lead].concat()),
            carry: Vec::new(),
            cap: Capture::open(),
            links: links.map(|t| Relink::new(t.clone(), dim(24, 24), dim(80, 80))),
            on_view_screen: false,
            frame: None,
            top: None,
        }
    }

    /// Show the session under `top` from now on.
    fn under(&mut self, mut top: super::top_row::TopRow<'a>) -> io::Result<()> {
        let begin = top.begin();
        self.top = Some(top);
        self.between(&begin)
    }

    /// Write `bytes` of our own between two of the session's, in whatever frame is open.
    fn between(&mut self, bytes: &[u8]) -> io::Result<()> {
        match self.pending.as_mut() {
            Some(p) => p.extend_from_slice(bytes),
            None => write_all_fd(self.fd, bytes)?,
        }
        Ok(())
    }

    /// Draw the row over the session again when it says something else.
    fn top_due(&mut self, now: Instant) -> io::Result<()> {
        if self.waiting() || self.mid_frame(now) {
            return Ok(());
        }
        match self.top.as_mut().and_then(|t| t.due(now)) {
            Some(row) => self.between(&row),
            None => Ok(()),
        }
    }

    /// Whether the child is in the middle of a frame: what is drawn into it would end it early,
    /// and show it half done.
    fn mid_frame(&self, now: Instant) -> bool {
        (self.frame).is_some_and(|t| now.saturating_duration_since(t) < FRAME_MAX)
    }

    fn point(&mut self, b: &[u8]) -> Vec<u8> {
        match self.links.as_mut() {
            Some(r) => r.apply(b),
            None => b.to_vec(),
        }
    }

    /// What the cell at `row`, `col` links to ([`Relink::url_at`]).
    fn url_at(&self, row: u16, col: u16) -> Option<String> {
        self.links.as_ref()?.url_at(row, col)
    }

    /// The session's size.
    fn resize(&mut self, rows: NonZeroU16, cols: NonZeroU16) -> io::Result<()> {
        if let Some(r) = self.links.as_mut() {
            r.resize(rows, cols);
        }
        match self.top.as_mut().map(|t| t.resize(rows.get(), cols.get())) {
            Some(row) => self.between(&row),
            None => Ok(()),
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

    /// Close the frame, if one is open and `until` no longer keeps it; the first time, with
    /// all the session's output so far.
    fn end_unless(&mut self, until: Option<Instant>) -> io::Result<()> {
        if hold_ended(&mut self.holding, until) {
            let mut frame = self.pending.take().unwrap_or_default();
            frame.extend_from_slice(SYNC_END);
            write_all_fd(self.fd, &frame)?;
        }
        Ok(())
    }

    /// Whether the session is not shown yet.
    fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    /// Hold the session back again, as at the start, to be shown after `lead`: a new attach is
    /// drawing in place of one whose link went. What was held of the old one is dropped.
    fn rehold(&mut self, lead: &[u8]) {
        let mut pending = [SYNC_BEGIN, lead].concat();
        if let Some(t) = self.top.as_mut() {
            pending.extend(t.begin());
        }
        self.pending = Some(pending);
        self.holding = true;
        self.frame = None;
        self.carry.clear();
        if let Some(r) = self.links.as_mut() {
            r.restart();
        }
    }

    /// Draw `bytes` of our own over what is on the terminal now (not into a frame held back),
    /// in a synchronized update of its own unless one of ours is open.
    fn overlay(&mut self, bytes: &[u8]) -> io::Result<()> {
        let moved = self.top.as_mut().map(|t| t.over(bytes));
        let bytes = moved.as_deref().unwrap_or(bytes);
        if self.holding && self.pending.is_none() {
            write_all_fd(self.fd, bytes)
        } else {
            write_all_fd(self.fd, &[SYNC_BEGIN, bytes, SYNC_END].concat())
        }
    }

    fn pass(&mut self, out: &[u8]) -> io::Result<()> {
        let mut buf = std::mem::take(&mut self.carry);
        buf.extend_from_slice(out);
        let whole = whole_len(&buf);
        // An unfinished sequence this long is no frame's (a huge OSC, say): pass it on.
        if buf.len() - whole <= CARRY_MAX {
            self.carry = buf.split_off(whole);
        }
        self.show(buf)
    }

    fn show(&mut self, buf: Vec<u8>) -> io::Result<()> {
        if buf.is_empty() {
            return Ok(());
        }
        for p in pieces(&buf) {
            match p {
                SYNC_BEGIN => self.frame = Some(Instant::now()),
                SYNC_END => self.frame = None,
                _ => {}
            }
        }
        let buf = if self.on_view_screen {
            without_screen_switches(&buf)
        } else {
            buf
        };
        let shown = if self.holding {
            // After: the child's markers say when its frame is whole.
            strip_seqs(&self.point(&buf), &[SYNC_BEGIN, SYNC_END])
        } else {
            self.point(&buf)
        };
        let shown = match self.top.as_mut() {
            Some(t) => t.down(&shown),
            None => shown,
        };
        self.cap.term(&shown);
        if let Some(p) = self.pending.as_mut() {
            // Queries whose answer does not depend on the screen go to the terminal now: the
            // session's start-up may wait on them, and late replies would arrive as keys.
            let mut early = Vec::new();
            for piece in pieces(&shown) {
                if piece[0] == 0x1b && early_query(piece) {
                    early.extend_from_slice(piece);
                } else {
                    p.extend_from_slice(piece);
                }
            }
            if !early.is_empty() {
                write_all_fd(self.fd, &early)?;
            }
            if p.len() > PENDING_MAX {
                // Too much to hold back: show it, and the rest as it comes.
                let p = self.pending.take().unwrap_or_default();
                self.holding = false;
                write_all_fd(self.fd, &[&p[..], SYNC_END].concat())?;
            }
            return Ok(());
        }
        write_all_fd(self.fd, &shown)
    }
}

/// Longest unfinished escape sequence [`Shown`] holds back for the next read.
const CARRY_MAX: usize = 64 * 1024;

/// Whether a synchronized frame was open and `until` no longer keeps it open; records the close.
fn hold_ended(holding: &mut bool, until: Option<Instant>) -> bool {
    let ended = *holding && until.is_none();
    *holding &= !ended;
    ended
}

/// `data` with every `seqs` occurrence removed.
fn strip_seqs(data: &[u8], seqs: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    'outer: while i < data.len() {
        if data[i] == 0x1b {
            for seq in seqs {
                if data[i..].starts_with(seq) {
                    i += seq.len();
                    continue 'outer;
                }
            }
        }
        out.push(data[i]);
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
    if agent_view_on(screen) {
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
            private_append(Path::new(&p))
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

/// Open `path` for appending, created readable by this user only (it can hold session text).
pub(super) fn private_append(path: &Path) -> io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
}

pub fn debug_log(line: &str) {
    let Some(path) = std::env::var_os("POOLTIME_VIEW_LOG") else {
        return;
    };
    if let Ok(mut f) = private_append(Path::new(&path)) {
        let _ = writeln!(f, "{line}");
    }
}

/// The last line written, whole: a line the terminal wrapped is on several rows.
fn last_line(screen: &vt100::Screen) -> String {
    let (_, cols) = screen.size();
    let mut last = String::new();
    let mut line = String::new();
    for (row, text) in (0..).zip(screen.rows(0, cols.into())) {
        line.push_str(&text);
        if screen.row_wrapped(row) {
            continue;
        }
        if !line.trim().is_empty() {
            last = line.trim().to_owned();
        }
        line.clear();
    }
    // The bottom row can be one that wrapped.
    match line.trim() {
        "" => last,
        cut => cut.to_owned(),
    }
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
/// While the session is not shown yet, `interstitial` draws the view's opening screen. `own`:
/// see [`PtyIo::own`]; `top`: see [`PtyIo::top`].
#[allow(clippy::too_many_arguments)]
pub fn attach(
    launch: Launch,
    session: &str,
    links: Option<&Target>,
    own: &[String],
    paste: Option<PasteImage>,
    news: Option<super::news::Line>,
    clicked: &(dyn Fn(&str) -> bool + Sync),
    top: Option<super::top_row::Line>,
    mut interstitial: Option<Interstitial>,
) -> io::Result<End> {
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
    let room = |w: libc::winsize| w.ws_row >= super::top_row::LEAST;
    let top = top.filter(|_| winsize(0).is_none_or(room));
    // What isn't taken by `clicked` opens as it is.
    let open = |url: &str| {
        if !clicked(url) {
            open_here(url);
        }
    };
    let tty = PtyIo {
        input: 0,
        output: 1,
        size_from: Some(0),
        winch: Some(&WINCH),
        ending: Some(super::ending::flag()),
        paste,
        open: crate::cli::client::may_open_browser().then_some(&open as OpenLink),
        own,
        news,
        top,
    };
    let size = tty.size();
    let res = launch
        .start(size)
        .and_then(|(run, fallback)| {
            let res = relay(
                run,
                tty,
                Some(opening_hold(&mut interstitial)),
                links,
                session,
            );
            match (fallback, &res) {
                // A spare that died just before it was used ends at once with nothing drawn:
                // open the session afresh instead of reporting it could not be opened.
                (Some(argv), Ok(End::Exited(text)))
                    if text.is_empty() && started.elapsed() < Duration::from_secs(3) =>
                {
                    debug_log("spare ended at once; starting afresh");
                    Err(argv)
                }
                _ => Ok(res),
            }
            .or_else(|argv| {
                spawn_pty(argv, None, size).map(|run| {
                    relay(
                        run,
                        tty,
                        Some(opening_hold(&mut interstitial)),
                        links,
                        session,
                    )
                })
            })
        })
        .and_then(|r| r);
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
    if top.is_some() {
        // All of the screen scrolls again.
        let _ = out.write_all(b"\x1b[?6l\x1b[r");
    }
    let _ = out.write_all(b"\x1b[?1049l");
    let _ = out.write_all(RESET_MODES);
    let _ = out.flush();
    res
}

/// The first hold of an attach on the real terminal: the session shows on the view's alternate
/// screen, never the shell's ([`Hold::on_view_screen`]), with the cursor it hides on its own.
fn opening_hold<'a, 'b>(interstitial: &'a mut Option<Interstitial<'b>>) -> Hold<'a> {
    Hold {
        lead: b"\x1b[?25h",
        on_view_screen: true,
        interstitial: interstitial.as_mut().map(|d| &mut **d as Interstitial<'a>),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Pipe {
        r: OwnedFd,
        w: OwnedFd,
    }

    /// Close-on-exec, like every descriptor the relay makes: a plain one would be inherited
    /// by the children other tests start meanwhile, and its end never seen while they live.
    fn pipe() -> Pipe {
        let (r, w) = cloexec_pipe().unwrap();
        Pipe { r, w }
    }

    /// How long any one step of a test may wait before it fails instead of hanging.
    const LIMIT: Duration = Duration::from_secs(60);

    /// What `h` returned; fails the test when it has not finished within [`LIMIT`].
    fn joined<T>(h: std::thread::JoinHandle<T>) -> T {
        let end = Instant::now() + LIMIT;
        while !h.is_finished() {
            assert!(
                Instant::now() < end,
                "a test thread ({:?}) was still running after {LIMIT:?}",
                h.thread().name()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        h.join().unwrap()
    }

    /// How `child` ended; fails the test (killing it) when it is still running after [`LIMIT`].
    fn exited(child: &mut Child) -> std::process::ExitStatus {
        let end = Instant::now() + LIMIT;
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                return status;
            }
            if Instant::now() >= end {
                let _ = child.kill();
                let _ = child.wait();
                panic!("child {} was still running after {LIMIT:?}", child.id());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// One read of `fd` (0 at its end); fails the test when nothing comes within [`LIMIT`].
    fn read_within(fd: RawFd, buf: &mut [u8]) -> io::Result<usize> {
        let end = Instant::now() + LIMIT;
        loop {
            let mut p = [libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            }];
            wait_readable(&mut p, 100);
            if p[0].revents != 0 {
                return read_fd(fd, buf);
            }
            assert!(Instant::now() < end, "nothing to read after {LIMIT:?}");
        }
    }

    fn sh(script: &str) -> Vec<String> {
        ["sh", "-c", script].map(String::from).to_vec()
    }

    fn read_until(fd: RawFd, needle: &str) -> String {
        let mut got = Vec::new();
        let mut buf = [0u8; 256];
        let end = Instant::now() + Duration::from_secs(30);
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
        let got = String::from_utf8_lossy(&got).into_owned();
        assert!(
            got.contains(needle) || Instant::now() < end,
            "{needle:?} did not come within 30 s; got {got:?}"
        );
        got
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
            ending: None,
            paste: None,
            open: None,
            own: &[],
            news: None,
            top: None,
        }
    }

    /// The view is ending: the session is left at once, whatever it shows.
    #[test]
    fn a_view_that_ends_leaves_its_session() {
        static ENDING: AtomicBool = AtomicBool::new(false);
        let (keys, shown) = (pipe(), pipe());
        let io = PtyIo {
            ending: Some(&ENDING),
            ..plain_io(keys.r.as_raw_fd(), shown.w.as_raw_fd())
        };
        let h = std::thread::spawn(move || {
            let argv = ["sleep".to_owned(), "30".to_owned()];
            run_pty(&argv, None, io, false, None)
        });
        std::thread::sleep(Duration::from_millis(100));
        assert!(!h.is_finished());
        ENDING.store(true, Ordering::Relaxed);
        assert_eq!(joined(h).unwrap(), End::Detached);
    }

    #[test]
    fn strip_seqs_removes_markers() {
        let seqs: &[&[u8]] = &[SYNC_BEGIN, SYNC_END];
        let got = strip_seqs(b"ab\x1b[?2026hcd\x1b[?2026lef\x1b[1m", seqs);
        assert_eq!(got, b"abcdef\x1b[1m");
    }

    /// Something like a Claude Code frame: a synchronized frame of its own, cursor moves and
    /// erases, truecolour and 256-colour SGR, a title OSC, UTF-8 rules and separators.
    const FRAME: &str =
        "\x1b[?2026h\x1b[2K\x1b[1A\x1b[2K\x1b[G\x1b[38;2;136;136;136m──────\x1b[39m\r\n\
        \x1b[38;5;246m❯\x1b[39m \x1b[7m \x1b[27m\r\n\x1b]0;✳ demo\x07\
        \x1b[38;2;136;136;136mPR #15\x1b[39m · 1 shell · \x1b[1C↓ to manage\x1b[K\
        \x1b[1;80H\x1b[38;2;136;136;136m7d 16% used\x1b[39m\x1b[?2026l";

    fn screen_text(bytes: &[u8]) -> String {
        let mut p = vt100::Parser::new(dim(6, 6), dim(80, 80), 0);
        p.process(bytes);
        p.screen().contents()
    }

    /// The end of `claude attach`'s first frame (Claude Code 2.1.346, as captured): the cursor
    /// parked on the prompt line, paste and mouse reporting turned on, terminal queries, then
    /// its cursor block drawn where the cursor was parked.
    const ATTACH_TAIL: &[u8] = b"\x1b[40;1H\x1b[38;3H\x1b(B\x0f\x1b[?2004h\x1b[?1000h\x1b[?1002h\
        \x1b[?1003h\x1b[?1006h\x1b[>0q\x1b[c\x1b[H\r\x1b[2C\x1b[37B\x1b[7m \x1b[27m";

    /// The prompt line once `bytes` follow an empty prompt.
    fn prompt_row(bytes: &[u8]) -> String {
        let mut p = vt100::Parser::new(dim(40, 40), dim(120, 120), 0);
        p.process("\x1b[38;1H❯ ".as_bytes());
        p.process(bytes);
        p.screen().contents_between(37, 0, 37, 120)
    }

    #[test]
    fn mode_settings_after_a_frame_never_show_up_in_the_prompt() {
        // With a marker of ours inside `ESC[?1006h`, the terminal printed the rest at the
        // parked cursor, and the cursor block covered its first character: `▮006h`.
        let want = prompt_row(ATTACH_TAIL);
        assert_eq!(want.trim_end(), "❯");
        for holding in [false, true] {
            for cut in 0..=ATTACH_TAIL.len() {
                let p = pipe();
                let mut out = Shown::new(p.w.as_raw_fd(), holding.then_some(&b""[..]), None);
                out.pass(&ATTACH_TAIL[..cut]).unwrap();
                // The first hold ends, or a nudge's frame begins, between the two reads.
                if holding {
                    out.end_unless(None).unwrap();
                } else {
                    out.begin().unwrap();
                }
                out.pass(&ATTACH_TAIL[cut..]).unwrap();
                out.end_unless(None).unwrap();
                drop(out);
                drop(p.w);
                let got = read_all(p.r);
                assert_eq!(prompt_row(&got), want, "cut at {cut}, holding {holding}");
            }
        }
    }

    #[test]
    fn our_markers_never_land_inside_a_sequence_or_character() {
        let frame = FRAME.as_bytes();
        let want = screen_text(frame);
        for holding in [false, true] {
            for cut in 0..=frame.len() {
                let p = pipe();
                let mut out = Shown::new(p.w.as_raw_fd(), holding.then_some(&b""[..]), None);
                out.pass(&frame[..cut]).unwrap();
                // A hold ends (or a nudge starts) between the two reads.
                if holding {
                    out.end_unless(None).unwrap();
                } else {
                    out.begin().unwrap();
                }
                out.pass(&frame[cut..]).unwrap();
                out.end_unless(None).unwrap();
                drop(out);
                drop(p.w);
                let got = read_all(p.r);
                assert_eq!(screen_text(&got), want, "cut at {cut}, holding {holding}");
                let mut rest = got.clone();
                for m in [SYNC_BEGIN, SYNC_END] {
                    rest = strip_seqs(&rest, &[m]);
                }
                assert_eq!(
                    rest,
                    strip_seqs(frame, &[SYNC_BEGIN, SYNC_END]),
                    "cut at {cut}, holding {holding}: {:?}",
                    String::from_utf8_lossy(&got)
                );
                // Each of our markers sits where the frame was whole.
                let mut at = 0;
                while let Some(p) = got[at..]
                    .windows(SYNC_END.len())
                    .position(|w| w == SYNC_BEGIN || w == SYNC_END)
                {
                    let before = &got[..at + p];
                    assert_eq!(whole_len(before), before.len(), "cut at {cut}");
                    at += p + SYNC_END.len();
                }
            }
        }
    }

    #[test]
    fn the_session_is_shown_once_its_prompt_box_is_drawn() {
        // The child draws in frames of its own; ours ends only when the box is there. Each
        // step waits for the last to be seen, never for a time.
        let dir = tempfile::tempdir().unwrap();
        let shown = dir.path().join("shown");
        let script = format!(
            "printf 'loading\\033[?2026l'; {}; {}; {}; echo DONE",
            wait_for(&dir.path().join("go")),
            box_draw(),
            wait_for(&shown)
        );
        let ((in_r, in_w), (out_r, out_w)) = (cloexec_pipe().unwrap(), cloexec_pipe().unwrap());
        let (i, o) = (in_r.as_raw_fd(), out_w.as_raw_fd());
        let h = std::thread::spawn(move || run_pty(&sh(&script), None, plain_io(i, o), true, None));
        std::fs::write(dir.path().join("go"), "").unwrap();
        let mut got = String::new();
        let mut buf = [0u8; 4096];
        while !got.contains("DONE") {
            let n = read_within(out_r.as_raw_fd(), &mut buf).unwrap();
            assert!(n > 0, "{got:?}");
            got.push_str(&String::from_utf8_lossy(&buf[..n]));
            if got.contains("\x1b[?2026l") {
                let _ = std::fs::write(&shown, "");
            }
        }
        joined(h).unwrap();
        drop((in_r, in_w, out_w));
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
        // The rest of the sequence comes only once the hold has ended (`shown`), never after
        // a time: on a busy machine a sleep can outlast the hold or fall inside it.
        let dir = tempfile::tempdir().unwrap();
        let shown = dir.path().join("shown");
        let rule = "─".repeat(10).replace('─', "\\342\\224\\200");
        let script = format!(
            "printf '{rule}\\r\\n\\342\\235\\257 \\r\\n{rule}\\r\\n\\033['; {}; printf '1mX'; echo DONE; sleep 2",
            wait_for(&shown)
        );
        let (input, output) = (pipe(), pipe());
        let h = std::thread::spawn({
            let (i, o) = (input.r.as_raw_fd(), output.w.as_raw_fd());
            move || run_pty(&sh(&script), None, plain_io(i, o), true, None)
        });
        let mut got = read_until(output.r.as_raw_fd(), "\x1b[?2026l");
        std::fs::write(&shown, "").unwrap();
        got += &read_until(output.r.as_raw_fd(), "DONE");
        write_all_fd(input.w.as_raw_fd(), &[DETACH_KEY]).unwrap();
        joined(h).unwrap();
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
        assert_eq!(joined(h).unwrap(), End::Detached);
    }

    /// What the session gets and the terminal shows when ctrl+v, then `keys`, are typed with
    /// `image` as what sending the clipboard's image comes to (`None`: there is none).
    fn ctrl_v_then(
        image: Option<Result<&'static str, &'static str>>,
        keys: &[&[u8]],
        want: &[u8],
        until: &str,
    ) -> (Vec<u8>, String) {
        // Read whole, so anything sent besides `want` shows.
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let script = format!(
            "stty raw -echo; echo READY; dd bs=1 count={} of={got} 2>/dev/null; echo DONE; \
             (sleep 0.3; kill $$) & cat >> {got}",
            want.len(),
            got = got.display()
        );
        let (input, output) = (pipe(), pipe());
        // The image gets there (or fails) only once the relay has read every key.
        let typed = std::sync::Arc::new(AtomicBool::new(false));
        let all_typed = typed.clone();
        let paste = move || {
            let image = image?;
            let (tx, done) = std::sync::mpsc::channel();
            let typed = typed.clone();
            std::thread::spawn(move || {
                wait_until(|| typed.load(Ordering::Relaxed));
                let _ = tx.send(image.map(str::to_owned).map_err(str::to_owned));
            });
            Some(Sending {
                machine: "mini".into(),
                done,
            })
        };
        let h = std::thread::spawn({
            let (i, o) = (input.r.as_raw_fd(), output.w.as_raw_fd());
            move || {
                let io = PtyIo {
                    paste: Some(&paste),
                    ..plain_io(i, o)
                };
                run_pty(&sh(&script), None, io, false, None)
            }
        });
        read_until(output.r.as_raw_fd(), "READY");
        for k in [&[&b"\x16"[..]], keys].concat() {
            write_all_fd(input.w.as_raw_fd(), k).unwrap();
            // Each key in a read of its own.
            wait_until(|| {
                let mut left: libc::c_int = 0;
                // SAFETY: FIONREAD writes one int, for a pipe that is open.
                unsafe { libc::ioctl(input.r.as_raw_fd(), libc::FIONREAD as _, &mut left) };
                left == 0
            });
        }
        all_typed.store(true, Ordering::Relaxed);
        let shown = read_until(output.r.as_raw_fd(), until);
        joined(h).unwrap();
        (std::fs::read(&got).unwrap(), shown)
    }

    #[test]
    fn ctrl_v_pastes_the_image_sent_to_the_sessions_machine_or_passes_through() {
        assert!(is_ctrl_v(b"\x16") && is_ctrl_v(b"\x1b[118;5u") && is_ctrl_v(b"\x1b[27;5;118~"));
        assert!(!is_ctrl_v(b"v") && !is_ctrl_v(b"\x16\x16") && !is_ctrl_v(b"\x1b[118;5:3u"));
        // Enter typed while the image is on its way goes after it.
        let want = b"\x1b[200~/tmp/x/a.png\x1b[201~\r";
        let sent = Some(Ok("/tmp/x/a.png"));
        let (got, shown) = ctrl_v_then(sent, &[b"\r"], want, "DONE");
        assert_eq!(got, want);
        assert!(shown.contains("sending your image to mini"), "{shown:?}");
        // So does a `←`, which at an empty prompt would leave the session.
        let want = b"\x1b[200~/tmp/x/a.png\x1b[201~hi\x1b[D";
        let (got, _) = ctrl_v_then(sent, &[b"hi", b"\x1b[D"], want, "DONE");
        assert_eq!(got, want);
        let (got, shown) = ctrl_v_then(None, &[b"\r"], b"\x16\r", "DONE");
        assert_eq!(got, b"\x16\r");
        assert!(!shown.contains("image"), "{shown:?}");
    }

    #[test]
    fn a_clicked_link_opens_here_and_other_clicks_reach_the_session() {
        let want = b"\x1b[<0;40;1M\x1b[<0;40;1m";
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let script = format!(
            "stty raw -echo; printf 'see docs/a.md READY'; head -c {} > {}; echo DONE; sleep 0.2",
            want.len(),
            got.display()
        );
        let target = super::super::links::Links::fixed("http://127.0.0.1:9/t")
            .target("mini", "s-1", "/Users/me/app")
            .unwrap();
        let opened = std::sync::Mutex::new(Vec::new());
        let open = |url: &str| opened.lock().unwrap().push(url.to_owned());
        let (input, output) = (pipe(), pipe());
        let (i, o) = (input.r.as_raw_fd(), output.w.as_raw_fd());
        std::thread::scope(|s| {
            let (open, target) = (&open, &target);
            let h = s.spawn(move || {
                let io = PtyIo {
                    open: Some(open),
                    ..plain_io(i, o)
                };
                run_pty(&sh(&script), None, io, false, Some(target))
            });
            read_until(output.r.as_raw_fd(), "READY");
            write_all_fd(input.w.as_raw_fd(), b"\x1b[<0;7;1M\x1b[<0;7;1m").unwrap();
            std::thread::sleep(Duration::from_millis(50));
            write_all_fd(input.w.as_raw_fd(), want).unwrap();
            read_until(output.r.as_raw_fd(), "DONE");
            h.join().unwrap().unwrap();
        });
        assert_eq!(std::fs::read(&got).unwrap(), want);
        let opened = opened.into_inner().unwrap();
        assert_eq!(opened.len(), 1);
        assert!(opened[0].ends_with("docs/a.md"), "{opened:?}");
    }

    /// Types `keys`, in which `CLICK` is a click on the session's own link to `url`: how the
    /// relay ended, and the first `n` bytes the session got.
    fn type_at_link(
        url: &str,
        open: Option<OpenLink>,
        keys: &str,
        n: usize,
    ) -> (io::Result<End>, String) {
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let script = format!(
            "stty raw -echo; printf '\\033]8;;{url}\\033\\\\the login\\033]8;;\\033\\\\ READY'; \
             head -c {n} > {}; echo DONE; sleep 0.2",
            got.display()
        );
        let target = super::super::links::Links::fixed("http://127.0.0.1:9/t")
            .target("mini", "s-1", "/Users/me/app")
            .unwrap();
        let (input, output) = (pipe(), pipe());
        let (i, o) = (input.r.as_raw_fd(), output.w.as_raw_fd());
        let end = std::thread::scope(|s| {
            let target = &target;
            let h = s.spawn(move || {
                let io = PtyIo {
                    open,
                    own: &["me".to_owned(), "me-before".to_owned()],
                    ..plain_io(i, o)
                };
                run_pty(&sh(&script), None, io, false, Some(target))
            });
            read_until(output.r.as_raw_fd(), "READY");
            let keys = keys.replace("CLICK", "\x1b[<0;3;1M\x1b[<0;3;1m");
            write_all_fd(input.w.as_raw_fd(), keys.as_bytes()).unwrap();
            h.join().unwrap()
        });
        wait_until(|| std::fs::read(&got).is_ok_and(|b| b.len() == n));
        (end, std::fs::read_to_string(&got).unwrap())
    }

    #[test]
    fn a_click_on_a_link_to_a_session_leaves_for_it() {
        let opened = std::sync::Mutex::new(Vec::new());
        let browser = |url: &str| opened.lock().unwrap().push(url.to_owned());
        for open in [None, Some(&browser as OpenLink)] {
            let (end, got) = type_at_link("pooltime://session/0a1b-2c", open, "CLICKhi", 2);
            assert_eq!(end.unwrap(), End::Open("0a1b-2c".into()));
            // Only the Ctrl+Z that asks `claude attach` out, as on the way back to the list.
            assert_eq!(got, "\x1a\x1a");
        }
        // Any other link of pooltime's own does nothing, nor does one to this session: what is
        // typed around it still goes on.
        for url in [
            "pooltime://session/a?b",
            "pooltime://join/abc",
            "pooltime://session/me",
            "pooltime://session/me-before",
        ] {
            for open in [None, Some(&browser as OpenLink)] {
                let (end, got) = type_at_link(url, open, "aCLICKbc", 3);
                assert!(matches!(end.unwrap(), End::Exited(_)), "{url}");
                assert_eq!(got, "abc", "{url}");
            }
        }
        assert!(opened.lock().unwrap().is_empty(), "never a browser");
        // A web link with no browser to open it in stays the session's, as before.
        let (_, got) = type_at_link("https://example.com/a", None, "CLICK", 3);
        assert_eq!(got, "\x1b[<");
    }

    #[test]
    fn what_was_typed_before_the_click_reaches_the_session_before_it_is_left() {
        // The end of a paste too: the key that leaves must not land inside it.
        for before in ["hi", "\x1b[200~some text\x1b[201~"] {
            let keys = format!("{before}CLICKmore");
            let n = before.len() + 1;
            let (end, got) = type_at_link("pooltime://session/0a1b-2c", None, &keys, n);
            assert_eq!(end.unwrap(), End::Open("0a1b-2c".into()));
            assert_eq!(got, format!("{before}\x1a"));
        }
    }

    /// Left while a paste still waits for a session that reads nothing: once it reads, it gets all of it and
    /// what was typed after it, before the key that takes it out.
    #[test]
    fn what_still_waits_when_a_session_is_left_reaches_it_all_the_same() {
        let dir = tempfile::tempdir().unwrap();
        let (go, got) = (dir.path().join("go"), dir.path().join("got"));
        // More than a pty holds, on Linux too.
        let n = 100_000;
        let script = format!(
            "stty raw -echo; printf READY; while [ ! -e {go} ]; do sleep 0.05; done; \
             head -c {n} | tr -cd '\\r' | wc -c > {got}.part; mv {got}.part {got}; sleep 1",
            go = go.display(),
            got = got.display(),
        );
        let run = spawn_pty(&sh(&script), None, None).unwrap();
        let (input, output) = (pipe(), pipe());
        let (i, o) = (input.r.as_raw_fd(), output.w.as_raw_fd());
        let h = std::thread::spawn(move || relay(run, plain_io(i, o), None, None, ""));
        let out = collect(output.r);
        wait_until(|| text_of(&out).contains("READY"));
        let mut paste = vec![b'x'; n - 1];
        paste.push(b'\r');
        write_all_fd(input.w.as_raw_fd(), &paste).unwrap();
        // Well past the wait for one that takes nothing, so the key is read by itself.
        std::thread::sleep(Duration::from_secs(2));
        write_all_fd(input.w.as_raw_fd(), b"\x1d").unwrap();
        assert!(matches!(joined(h).unwrap(), End::Detached));
        std::fs::write(&go, "").unwrap();
        assert_eq!(wait_for_file(&got).trim(), "1", "the Enter at its end");
    }

    /// A session that takes no input doesn't hold up leaving it, nor the thread that asks it out.
    #[test]
    fn a_session_that_takes_no_input_is_written_to_without_waiting() {
        let run = spawn_pty(&sh("stty raw -echo; printf READY; sleep 30"), None, None).unwrap();
        let m = run.master.as_raw_fd();
        read_until(m, "READY");
        // SAFETY: fcntl on an open descriptor.
        let blocking = || unsafe { libc::fcntl(m, libc::F_GETFL) } & libc::O_NONBLOCK == 0;
        assert!(blocking());
        let t = Instant::now();
        let data = [b'x'; 1 << 20];
        let mut taken = 0;
        for _ in 0..8 {
            taken += write_ready(m, &data).unwrap();
        }
        assert!(taken > 0 && taken < data.len(), "{taken}");
        assert!(t.elapsed() < Duration::from_secs(10));
        assert!(blocking(), "again, for the keeper");
        let mut child = run.child;
        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn an_image_that_cannot_be_sent_says_why_and_the_prompt_is_not_sent_without_it() {
        let why = "couldn't paste your image on mini: no route";
        let keys: [&[u8]; 3] = [b"look", b"\r", b"more"];
        let (got, _) = ctrl_v_then(Some(Err("no route")), &keys, b"look", why);
        assert_eq!(got, b"look");
    }

    #[test]
    fn esc_cancels_an_image_on_its_way() {
        let keys: [&[u8]; 3] = [b"hi\r", b"\x1b", b"!"];
        let (got, shown) = ctrl_v_then(Some(Ok("/tmp/x/a.png")), &keys, b"hi!", "DONE");
        assert_eq!(got, b"hi!", "neither the Esc nor the Enter before it");
        assert!(shown.contains("esc cancels"), "{shown:?}");
    }

    #[test]
    fn only_an_enter_and_what_follows_it_is_dropped() {
        let cut = |reads: &[&[u8]]| {
            let mut held: Vec<Vec<u8>> = reads.iter().map(|r| r.to_vec()).collect();
            drop_from_enter(&mut held);
            held.concat()
        };
        assert_eq!(cut(&[b"a", b"\x1b\r", b"b"]), b"a\x1b\rb");
        assert_eq!(cut(&[b"a", b"\x1b[13;2u", b"b"]), b"a\x1b[13;2ub");
        assert_eq!(cut(&[b"a", b"\x1b[13u", b"b"]), b"a");
        let pasted: &[u8] = b"\x1b[200~x\ry\x1b[201~";
        assert_eq!(cut(&[pasted, b"z\rq"]), [pasted, b"z"].concat());
        // A long paste comes in several reads; an Enter may come in the last one.
        let reads: [&[u8]; 3] = [b"\x1b[200~x\r", b"y\rz", b"w\x1b[201~\r"];
        assert_eq!(cut(&reads), b"\x1b[200~x\ry\rzw\x1b[201~");
    }

    #[test]
    fn an_image_goes_by_the_first_route_that_works() {
        let tmp = tempfile::tempdir().unwrap();
        let png = tmp.path().join("a.png");
        std::fs::write(&png, b"\x89PNGdata").unwrap();
        // Stands in for `pooltime`: runs the command after `ssh mini --` here.
        let exe = |name: &str, body: &str| {
            let p = tmp.path().join(name);
            crate::test_scripts::script(&p, format!("#!/bin/sh\n{body}\n"));
            ImageRoute::Fleet {
                exe: p,
                machine: "mini".into(),
            }
        };
        let tmpdir = tmp.path().display();
        let good = exe(
            "good",
            &format!(
                "[ \"$1 $2 $3\" = 'ssh mini --' ] || exit 1; export TMPDIR={tmpdir}; eval \"$4\""
            ),
        );
        let bad = exe("bad", "echo 'machine is offline' >&2; exit 255");
        let path = send_image(&[bad.clone(), good], &png).unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"\x89PNGdata");
        let odd = ImageRoute::Direct {
            mux: Vec::new(),
            target: "-oProxyCommand=x".into(),
        };
        assert_eq!(
            send_image(&[bad, odd], &png),
            Err("machine is offline".into())
        );
        assert!(send_image(&[], &png).is_err());
        let mut slow = Command::new("sleep");
        slow.arg("5");
        let e = send_by(slow, &png, "x.png", Duration::from_millis(50)).unwrap_err();
        assert!(e.starts_with("no answer"), "{e}");
    }

    #[test]
    fn the_image_lands_in_a_private_folder_and_its_path_comes_back() {
        let tmp = tempfile::tempdir().unwrap();
        let out = Command::new("sh")
            .args(["-c", &send_script("ab12.png")])
            .env("TMPDIR", format!("{}/", tmp.path().display()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .and_then(|mut c| {
                c.stdin.take().unwrap().write_all(b"\x89PNGdata")?;
                c.wait_with_output()
            })
            .unwrap();
        let path = String::from_utf8(out.stdout).unwrap();
        let want = tmp.path().join("pooltime-pasted/ab12.png");
        assert_eq!(path, want.display().to_string());
        assert_eq!(std::fs::read(&want).unwrap(), b"\x89PNGdata");
        let mode = std::fs::metadata(want.parent().unwrap())
            .unwrap()
            .permissions();
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
            0o700
        );
    }

    #[test]
    fn what_a_session_that_did_not_open_said_is_whole_however_narrow_the_terminal() {
        let said = "Couldn't wake aaaa1111 — Workspace not trusted. \
                    /Users/me/app/.claude/worktrees/fix could not be resolved on disk.";
        for cols in [20, 41, 80, 90, 113, 114, 115, 200] {
            for (before, after) in [("", ""), ("Waking session aaaa1111…\r\n", "\r\n")] {
                let mut p = vt100::Parser::new(dim(12, 12), dim(cols, 80), 0);
                p.process(format!("{before}{said}{after}").as_bytes());
                assert_eq!(last_line(p.screen()), said, "{cols} columns");
            }
        }
        let mut p = vt100::Parser::new(dim(2, 2), dim(10, 10), 0);
        p.process(b"0123456789abcdefghijKLMNOPQRST");
        assert_eq!(
            last_line(p.screen()),
            "abcdefghijKLMNOPQRST",
            "its top has scrolled off"
        );
        assert_eq!(
            last_line(vt100::Parser::new(dim(5, 5), dim(5, 5), 0).screen()),
            ""
        );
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
        assert_eq!(joined(h).unwrap(), End::Exited("got:hi".into()));
    }

    #[test]
    fn a_reply_the_session_asked_for_reaches_it_whole_and_a_stray_one_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let reply: &[u8] = b"\x1b]11;rgb:8888/8888/8888\x1b\\";
        let want = [reply, b"ok"].concat();
        let go = dir.path().join("go");
        // The session writes nothing (so asks nothing) until `go` exists.
        let script = format!(
            "stty raw -echo; {}; \
             printf 'ASKED\\033]11;?\\033\\\\'; head -c {} > {}; sleep 0.2",
            wait_for(&go),
            want.len(),
            got.display()
        );
        let (input, output) = (pipe(), pipe());
        let h = run_in_thread(sh(&script), input.r.as_raw_fd(), output.w.as_raw_fd());
        let w = input.w.as_raw_fd();
        // Late replies to queries sent before the hand-off: stray however long it took.
        write_all_fd(w, b"\x1b[?1u\x1b]10;rgb:ffff/ffff/ffff\x07").unwrap();
        std::fs::write(&go, "").unwrap();
        read_until(output.r.as_raw_fd(), "ASKED");
        write_all_fd(w, &reply[..9]).unwrap();
        std::thread::sleep(Duration::from_millis(10));
        write_all_fd(w, &reply[9..]).unwrap();
        write_all_fd(w, b"ok").unwrap();
        wait_until(|| std::fs::read(&got).is_ok_and(|b| b.len() >= want.len()));
        assert_eq!(std::fs::read(&got).unwrap(), want);
        joined(h).unwrap();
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
        assert_eq!(joined(h).unwrap(), End::Returned);
        drop(output.w);
        let rest = String::from_utf8_lossy(&read_all(output.r)).into_owned();
        assert!(!rest.contains("return"), "frame leaked: {rest:?}");
        assert_eq!(wait_for_file(&got), "1b", "the child sees Esc");
    }

    #[test]
    fn returning_does_not_wait_for_the_child() {
        let dir = tempfile::tempdir().unwrap();
        let returned = dir.path().join("returned");
        let script = format!(
            "stty raw -echo; echo READY; dd bs=3 count=1 >/dev/null 2>&1; \
             printf 'enter to return'; dd bs=1 count=1 >/dev/null 2>&1; {}",
            wait_for(&returned)
        );
        let (input, output) = (pipe(), pipe());
        let h = run_in_thread(sh(&script), input.r.as_raw_fd(), output.w.as_raw_fd());
        read_until(output.r.as_raw_fd(), "READY");
        write_all_fd(input.w.as_raw_fd(), b"\x1b[D").unwrap();
        // The child ends only after this.
        assert_eq!(joined(h).unwrap(), End::Returned);
        std::fs::write(&returned, "").unwrap();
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
        // This child ignores Ctrl+Z, as an attach that missed it would; it reads two keys,
        // then lives on until the relay has returned.
        let returned = dir.path().join("returned");
        let script = format!(
            "stty raw -echo; printf '{draw}'; printf '\\033%s\\033[10;1HREADY\\033%s' 7 8; \
             dd bs=1 count=2 2>/dev/null | od -An -tx1 > {}; {}; echo yes > {}",
            got.display(),
            wait_for(&returned),
            alive.display()
        );
        let (input, output) = (pipe(), pipe());
        let h = run_in_thread(sh(&script), input.r.as_raw_fd(), output.w.as_raw_fd());
        read_until(output.r.as_raw_fd(), "READY");
        write_all_fd(input.w.as_raw_fd(), b"\x1b[D").unwrap();
        assert_eq!(joined(h).unwrap(), End::Returned);
        std::fs::write(&returned, "").unwrap();
        // Afterwards it gets Ctrl+Z, and as it stayed, Ctrl+Z again: never `←` or an Esc
        // that could reach the session, and no hangup however long it stays.
        wait_until(|| alive.exists());
        let bytes = std::fs::read_to_string(&got).unwrap();
        assert_eq!(bytes.split_whitespace().collect::<Vec<_>>(), ["1a", "1a"]);
    }

    /// Wait up to 30 s for `ready`.
    fn wait_until(mut ready: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(30);
        while !ready() {
            assert!(Instant::now() < end, "timed out");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// A child that writes the first byte it reads, in hex, to a file, then does `then` and
    /// exits.
    fn first_key_to(got: &Path, ready_draw: &str, then: &str) -> Vec<String> {
        sh(&format!(
            "stty raw -echo; printf '{ready_draw}'; printf '\\033%s\\033[10;1HREADY\\033%s' 7 8; \
             dd bs=1 count=1 2>/dev/null | od -An -tx1 > {}; {then}",
            got.display()
        ))
    }

    fn wait_for_file(got: &Path) -> String {
        let read = || std::fs::read_to_string(got).map(|s| s.trim().to_owned());
        wait_until(|| read().is_ok_and(|s| !s.is_empty()));
        read().unwrap()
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
            first_key_to(&got, &draw, "sleep 0.2"),
            input.r.as_raw_fd(),
            output.w.as_raw_fd(),
        );
        read_until(output.r.as_raw_fd(), "READY");
        write_all_fd(input.w.as_raw_fd(), b"\x1b[D").unwrap();
        assert_eq!(joined(h).unwrap(), End::Returned);
        assert_eq!(wait_for_file(&got), "1a");
    }

    #[test]
    fn ctrl_close_bracket_asks_the_session_to_detach() {
        let dir = tempfile::tempdir().unwrap();
        let (got, detached) = (dir.path().join("got"), dir.path().join("detached"));
        let (input, output) = (pipe(), pipe());
        let draw = session(&["typed text"], 0)
            .replace('\x1b', "\\033")
            .replace("\r\n", "\\r\\n");
        let h = run_in_thread(
            first_key_to(&got, &draw, &wait_for(&detached)),
            input.r.as_raw_fd(),
            output.w.as_raw_fd(),
        );
        read_until(output.r.as_raw_fd(), "READY");
        write_all_fd(input.w.as_raw_fd(), &[DETACH_KEY]).unwrap();
        // The child ends only after this.
        assert_eq!(joined(h).unwrap(), End::Detached);
        std::fs::write(&detached, "").unwrap();
        assert_eq!(wait_for_file(&got), "1a");
    }

    /// `n` rule characters, as `printf` octal escapes.
    fn rule(n: usize) -> String {
        "\\342\\224\\200".repeat(n)
    }

    /// `rule_cols` wide rules around an empty prompt, on a PTY `cols` wide that reports each
    /// SIGWINCH; what the relay passed on, until `until`.
    fn run_box(cols: u16, rule_cols: usize, until: &str) -> String {
        let r = rule(rule_cols);
        run_drawing(
            cols,
            &format!("printf '{r}\\r\\n\\342\\235\\257 \\r\\n{r}\\r\\n'"),
            until,
        )
    }

    fn run_drawing(cols: u16, draw: &str, until: &str) -> String {
        // A signal ends `wait` at once, where a `sleep` in front would hold its trap back.
        let script = format!(
            "trap 'printf WINCH' WINCH; {draw}; \
             sleep 1.2 & while kill -0 $! 2>/dev/null; do wait $!; done; echo DONE; sleep 2"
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
                    ending: None,
                    paste: None,
                    open: None,
                    own: &[],
                    news: None,
                    top: None,
                };
                // As the view opens a session: with an opening screen up meanwhile, a slow start
                // doesn't end the hold.
                let hold = Hold {
                    lead: b"",
                    on_view_screen: false,
                    interstitial: Some(&mut |_| Ok(())),
                };
                relay(
                    spawn_pty(&sh(&script), None, Some(ws))?,
                    io,
                    Some(hold),
                    None,
                    "",
                )
            }
        });
        let got = read_until(output.r.as_raw_fd(), until);
        write_all_fd(input.w.as_raw_fd(), &[DETACH_KEY]).unwrap();
        joined(h).unwrap();
        got
    }

    #[test]
    fn a_box_drawn_at_our_size_is_shown_without_a_resize() {
        let got = run_box(30, 30, "DONE");
        assert!(!got.contains("WINCH"), "{got:?}");
        assert_eq!(got.matches("\x1b[?2026l").count(), 1, "{got:?}");
    }

    #[test]
    fn a_colour_cut_where_the_hold_ends_is_not_split_by_our_marker() {
        // The box completes the screen (the hold ends right after that read), and the status
        // line under it arrives with its truecolour SGR cut across two reads.
        let r = rule(30);
        let got = run_drawing(
            30,
            &format!(
                "printf '{r}\\r\\n\\342\\235\\257 \\r\\n{r}\\r\\n\\033[38;2;136;'; \
                 sleep 0.3; printf '136;136mPR #15 \\302\\267 1 shell'"
            ),
            "DONE",
        );
        assert!(
            got.contains("\x1b[38;2;136;136;136mPR #15 · 1 shell"),
            "{got:?}"
        );
        assert_eq!(got.matches("\x1b[?2026l").count(), 1, "{got:?}");
    }

    #[test]
    fn a_box_arriving_in_pieces_is_not_taken_for_another_size() {
        // The lower rule cut short by a read boundary looks misfit until the rest comes;
        // the width is only judged once the output has paused.
        let t0 = Instant::now();
        let full = session(&[""], 0);
        let cut_at = full.rfind(RULE).unwrap() + 10 * '─'.len_utf8();
        let mut screen = vt100::Parser::new(dim(12, 12), dim(40, 40), 0);
        screen.process(&full.as_bytes()[..cut_at]);
        let mut r = held(t0);
        r.output(t0, screen.screen());
        assert!(r.hold_until.is_some());
        screen.process(&full.as_bytes()[cut_at..]);
        r.output(t0 + FIT_SETTLE / 4, screen.screen());
        assert_eq!(r.hold_until, None, "shown once whole");
        let none = Nudge::default();
        assert!(
            !r.tick(t0 + FIT_SETTLE * 2, screen.screen(), &none),
            "no nudge"
        );
    }

    #[test]
    fn a_box_drawn_at_another_size_gets_a_resize_inside_the_held_frame() {
        let got = run_box(30, 20, "\x1b[?2026l");
        assert!(got.contains("WINCH"), "{got:?}");
        // The misfit frame never shows: the hold runs on until the resize has settled.
        let end = got.find("\x1b[?2026l").expect("hold ended");
        assert!(got.find("WINCH").unwrap() < end, "{got:?}");
    }

    #[test]
    fn a_screen_without_a_prompt_box_is_shown_once_it_settles() {
        let script = "printf 'Bash command\\r\\n  ls\\r\\nDo you want to proceed?\\r\\n1. Yes\\r\\n2. No\\r\\n'; \
                      sleep 1; echo DONE; sleep 2";
        let (input, output) = (pipe(), pipe());
        let h = std::thread::spawn({
            let (i, o) = (input.r.as_raw_fd(), output.w.as_raw_fd());
            move || run_pty(&sh(script), None, plain_io(i, o), true, None)
        });
        let got = read_until(output.r.as_raw_fd(), "DONE");
        write_all_fd(input.w.as_raw_fd(), &[DETACH_KEY]).unwrap();
        joined(h).unwrap();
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
    fn a_dialog_that_never_goes_quiet_is_shown_without_waiting_out_the_long_hold() {
        let t0 = Instant::now();
        let dialog =
            "\x1b[2J\x1b[HBash command\r\n  ls\r\nDo you want to proceed?\r\n 1. Yes\r\n 2. No";
        let mut r = Reveal::new(t0, Some(t0 + HOLD_LONG));
        let mut t = t0;
        // It redraws (a spinner) more often than it would ever be quiet.
        while t < t0 + DRAWN_MAX {
            r.output(t, screen_of(dialog).screen());
            r.timeouts(t);
            assert!(r.hold_until.is_some());
            t += SHOW_IDLE / 2;
        }
        r.output(t, screen_of(dialog).screen());
        r.timeouts(t);
        assert_eq!(r.hold_until, None);
        // Still starting ("Attaching…"): the long hold stands.
        let mut r = Reveal::new(t0, Some(t0 + HOLD_LONG));
        r.output(t0, screen_of("Attaching…").screen());
        r.timeouts(t0 + DRAWN_MAX * 2);
        assert!(r.hold_until.is_some());
    }

    #[test]
    fn the_gate_takes_esc_as_going_back_around_the_opening_screen_only() {
        let t0 = Instant::now();
        let mut g = Gate::default();
        for esc in [
            &b"\x1b"[..],
            b"\x1b\x1b",
            b"\x1bx",
            b"x\x1b",
            b"\x1b[27u",
            b"\x1b[27;1:1u",
        ] {
            assert_eq!(g.judge(esc, true, t0), Gated::Cancel, "{esc:?}");
            assert_eq!(g.judge(esc, false, t0), Gated::Pass, "{esc:?}");
        }
        for not in [
            &b"\r"[..],
            b"\x1b[B",
            b"\x1bOA",
            b"\x1b[<65;1;1M",
            b"\x1b[?62;22c",
            b"\x1b]11;rgb:0/0/0\x1b\\",
            // A reply, then the start of the next.
            b"\x1b[?62;22c\x1b",
        ] {
            assert_eq!(g.judge(not, true, t0), Gated::Replies, "{not:?}");
        }
        assert_eq!(
            only_replies(b"\r\x1b[B\x1b[?62;22ck\x1b]11;rgb:0/0/0\x07"),
            b"\x1b[?62;22c\x1b]11;rgb:0/0/0\x07"
        );
        // Shown without an opening screen: no grace.
        let mut quick = Gate::default();
        quick.shown(t0);
        assert_eq!(quick.judge(ESC, false, t0), Gated::Pass);
        // Shown after one: an Esc goes back for a while, other keys go on.
        g.drew();
        g.shown(t0);
        g.shown(t0 + REVEAL_GRACE);
        assert_eq!(g.judge(ESC, false, t0 + REVEAL_GRACE / 2), Gated::Cancel);
        assert_eq!(g.judge(b"k", false, t0 + REVEAL_GRACE / 2), Gated::Pass);
        assert_eq!(g.judge(ESC, false, t0 + REVEAL_GRACE), Gated::Pass);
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
            typed(b"\x1d".to_vec(), empty.screen()),
            Typed::Leave(End::Detached)
        );
        assert_eq!(
            typed(b"\x1b[93;5u".to_vec(), busy.screen()),
            Typed::Leave(End::Detached)
        );
        assert_eq!(
            typed(b"\x1b[D".to_vec(), empty.screen()),
            Typed::Leave(End::Returned)
        );
        assert_eq!(
            typed(b"\x1bOD".to_vec(), busy.screen()),
            Typed::Keys {
                data: b"\x1bOD".to_vec(),
                left_key: true
            }
        );
        assert_eq!(
            typed(b"hi".to_vec(), empty.screen()),
            Typed::Keys {
                data: b"hi".to_vec(),
                left_key: false
            }
        );
    }

    /// Agent view as `claude attach` draws it (logo, header, rows, prompt, footer).
    fn agent_view() -> String {
        format!(
            "\x1b[2J\x1b[H ▐▛███▛█   Claude Code\r\n▝▜██████▀  New sessions: Opus · ~/demo\r\n\
             \r\n  Working\r\n❯ ✻ docs   ok\r\n\x1b[9;1H{RULE}\r\n❯ describe a task\r\n{RULE}\r\n\
               enter to return · space to reply"
        )
    }

    #[test]
    fn left_watch_sees_agent_view_only_after_a_left_and_for_a_while() {
        let t0 = Instant::now();
        let agent = screen_of(&agent_view());
        let mut w = LeftWatch::default();
        assert!(!w.saw_agent_view(agent.screen(), t0));
        w.press(t0);
        assert!(w.saw_agent_view(agent.screen(), t0));
        assert!(!w.saw_agent_view(agent.screen(), t0 + LEFT_WINDOW));
        let said = screen_of(&format!(
            "{}\x1b[1;1H⏺ Done. Press Enter to return to the menu.",
            session(&[""], 0)
        ));
        assert!(!w.saw_agent_view(said.screen(), t0), "transcript text");
    }

    #[test]
    fn agent_view_is_known_by_its_layout_not_by_what_a_session_says() {
        let agent = screen_of(&agent_view());
        assert!(agent_view_on(agent.screen()));
        assert_eq!(leave_key(agent.screen()), ESC);
        // Its first-run screen has the header before any footer.
        let header = screen_of("\x1b[2J\x1b[H ▐▛███▛█   Claude Code\r\n▝▜██████▀  New sessions: x");
        assert!(agent_view_on(header.screen()));
        // A session whose transcript says the same words is a session: Ctrl+Z.
        for said in [
            "⏺ Done. Press Enter to return to the menu.",
            "New sessions: none yet. Enter to return.",
        ] {
            let s = screen_of(&format!("{}\x1b[1;1H{said}", session(&[""], 0)));
            assert!(!agent_view_on(s.screen()), "{said}");
            assert_eq!(leave_key(s.screen()), CTRL_Z, "{said}");
            assert!(prompt_is_empty(s.screen()), "{said}");
        }
    }

    #[test]
    fn a_leaver_waits_for_a_drawn_screen_then_resends_until_it_gives_up() {
        let t0 = Instant::now();
        let attaching = screen_of("\x1b[2J\x1b[HAttaching…");
        let drawn = screen_of(&session(&[""], 0));
        let mut l = Leaver::new(t0, false);
        // A key before `claude attach` has drawn (set raw mode) would be lost.
        assert_eq!(l.due(t0, attaching.screen()), None);
        assert_eq!(l.due(t0 + READY_WAIT, attaching.screen()), Some(CTRL_Z));
        let mut l = Leaver::new(t0, false);
        assert_eq!(l.due(t0, drawn.screen()), Some(CTRL_Z));
        assert_eq!(l.due(t0 + RESEND_EVERY / 2, drawn.screen()), None);
        assert_eq!(l.due(t0 + RESEND_EVERY, drawn.screen()), Some(CTRL_Z));
        // In agent view the key is Esc.
        let agent = screen_of(&agent_view());
        assert_eq!(l.due(t0 + RESEND_EVERY * 2, agent.screen()), Some(ESC));
        assert!(!l.stuck(t0 + RESEND_FOR / 2));
        assert!(l.stuck(t0 + RESEND_FOR));
        // Slower after the quick resends, and none after the last.
        let late = t0 + RESEND_FOR + Duration::from_secs(1);
        assert_eq!(l.due(late, drawn.screen()), Some(CTRL_Z));
        assert_eq!(l.due(late + RESEND_EVERY, drawn.screen()), None);
        assert_eq!(l.due(late + RESEND_SLOW, drawn.screen()), Some(CTRL_Z));
        assert_eq!(l.due(t0 + RESEND_STOP, drawn.screen()), None);
        // After the Esc that left agent view, the first resend waits.
        let mut l = Leaver::new(t0, true);
        assert_eq!(l.due(t0, drawn.screen()), None);
        assert_eq!(l.due(t0 + RESEND_EVERY, drawn.screen()), Some(CTRL_Z));
    }

    #[test]
    fn only_a_stuck_attach_is_hung_up_when_its_session_is_opened_again() {
        let stuck = Leaving::register("m/stuck-1");
        let leaving = Leaving::register("m/stuck-1");
        let other = Leaving::register("m/other-1");
        stuck.stuck.store(true, Ordering::Relaxed);
        other.stuck.store(true, Ordering::Relaxed);
        reap_stuck("m/stuck-1");
        assert!(stuck.hangup.load(Ordering::Relaxed));
        assert!(!leaving.hangup.load(Ordering::Relaxed));
        assert!(!other.hangup.load(Ordering::Relaxed));
        for f in [stuck, leaving, other] {
            f.done();
        }
    }

    /// All `r` holds, to its end; fails the test when a read waits over [`LIMIT`].
    fn read_all(r: OwnedFd) -> Vec<u8> {
        let mut got = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match read_within(r.as_raw_fd(), &mut buf).unwrap() {
                0 => return got,
                n => got.extend_from_slice(&buf[..n]),
            }
        }
    }

    #[test]
    fn the_opening_screen_waits_for_a_slow_session_then_animates() {
        let t0 = Instant::now();
        let mut o = Opening::new(t0);
        assert!(!o.due(t0));
        assert!(
            !o.due(t0 + INTERSTITIAL_AFTER / 2),
            "a quick open shows none"
        );
        let first = t0 + INTERSTITIAL_AFTER;
        assert!(o.due(first));
        assert!(!o.due(first + INTERSTITIAL_EVERY / 2));
        assert!(o.due(first + INTERSTITIAL_EVERY));
        let w = o.waiting(first + INTERSTITIAL_EVERY, Phase::Attaching);
        assert_eq!(w.since, INTERSTITIAL_AFTER + INTERSTITIAL_EVERY);
        assert_eq!(w.phase, Phase::Attaching);
    }

    /// A remote session's path cut by a read is linked once the rest is there, and nothing of it
    /// waits for that. A local session's output (no links) is never held back or changed.
    #[test]
    fn a_path_cut_between_reads_is_linked_whole() {
        let p = pipe();
        let target = Target {
            base: Some("http://127.0.0.1:9/t/mini/s".into()),
            cwd: "/Users/me/app".into(),
        };
        let mut out = Shown::new(p.w.as_raw_fd(), None, Some(&target));
        out.pass(b"see /Users/me/no").unwrap();
        out.pass(b"tes.md \xe2\x80").unwrap();
        out.pass(b"\xa6 and").unwrap();
        out.pass(b" more").unwrap();
        drop(out);
        drop(p.w);
        assert_eq!(
            String::from_utf8(read_all(p.r)).unwrap(),
            "see /Users/me/notes.md \x1b[?2026h\x1b[1;5H\x1b[0m\
             \x1b]8;id=pt0;http://127.0.0.1:9/t/mini/s/Users/me/notes.md\x1b\\/Users/me/notes.md\
             \x1b]8;;\x1b\\\x1b[1;24H\x1b[0m\x1b[?2026l… and more"
        );

        let p = pipe();
        let mut out = Shown::new(p.w.as_raw_fd(), None, None);
        let raw = b"see /Users/me/no\x1b]8;;file:///Users/me/x.md\x1b\\x\x1b]8;;\x1b\\ docs/a.md";
        out.pass(&raw[..16]).unwrap();
        out.pass(&raw[16..]).unwrap();
        drop(out);
        drop(p.w);
        assert_eq!(
            read_all(p.r),
            raw.to_vec(),
            "a local session's links stay as they are"
        );
    }

    /// While a session is held back its frames' ends still say when to link, but no marker of
    /// theirs or of the links ends our own frame; an attach got back starts on a clear screen.
    #[test]
    fn a_held_session_is_linked_inside_our_frame() {
        let p = pipe();
        let target = Target {
            base: Some("http://127.0.0.1:9/t/mini/s".into()),
            cwd: "/Users/me/app".into(),
        };
        let mut out = Shown::new(p.w.as_raw_fd(), Some(b"<lead>"), Some(&target));
        out.pass(b"\x1b[?2026h/tmp/a").unwrap();
        out.pass(b".md\x1b[?2026l").unwrap();
        out.pass(b"\r\n/tmp/b.md").unwrap();
        out.end_unless(None).unwrap();
        out.rehold(b"<again>");
        out.pass(b"/tmp/a.md").unwrap();
        out.end_unless(None).unwrap();
        drop(out);
        drop(p.w);
        let got = String::from_utf8(read_all(p.r)).unwrap();
        let (first, again) = got.split_once("<again>").unwrap();
        assert_eq!(first.matches("\x1b[?2026h").count(), 2, "{first:?}");
        assert_eq!(first.matches("\x1b[?2026l").count(), 1, "{first:?}");
        assert_eq!(first.matches("\x1b]8;id=").count(), 2, "{first:?}");
        assert!(
            again.starts_with("/tmp/a.md\x1b[1;1H\x1b[0m\x1b]8;id=pt0;"),
            "linked anew: {again:?}"
        );
        assert!(again.ends_with("\x1b[?2026l"));
    }

    /// End to end through a PTY: a path the child prints and then stops on is shown with nothing
    /// more from the child (it waits until the path was seen) or the user.
    #[test]
    fn an_unfinished_path_reaches_the_terminal_without_more_output() {
        let target = Target {
            base: Some("http://127.0.0.1:9/t/mini/s".into()),
            cwd: "/Users/me/app".into(),
        };
        let dir = tempfile::tempdir().unwrap();
        let seen = dir.path().join("seen");
        let script = format!(
            "printf 'go\\n'; sleep 0.3; printf 'see /Users/x/no'; {}",
            wait_for(&seen)
        );
        let ((in_r, in_w), (out_r, out_w)) = (cloexec_pipe().unwrap(), cloexec_pipe().unwrap());
        let (i, o) = (in_r.as_raw_fd(), out_w.as_raw_fd());
        let h = std::thread::spawn(move || {
            run_pty(&sh(&script), None, plain_io(i, o), false, Some(&target))
        });
        let got = read_until(out_r.as_raw_fd(), "/Users/x/no");
        assert!(got.contains("see /Users/x/no"), "{got:?}");
        std::fs::write(&seen, "").unwrap();
        drop(in_w);
        let _ = joined(h);
    }

    /// The ssh socket folder is made again when it disappears under a running view.
    #[test]
    fn the_ssh_socket_folder_is_made_again_when_gone() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("mux");
        let opts = mux_opts_in(&dir);
        assert!(opts.contains(&format!("ControlPath={}/%C", dir.display())));
        std::fs::remove_dir(&dir).unwrap();
        assert_eq!(mux_opts_in(&dir), opts);
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn a_held_session_is_shown_in_one_frame_once_ready() {
        let p = pipe();
        let mut out = Shown::new(p.w.as_raw_fd(), Some(b"<lead>"), None);
        assert!(out.waiting());
        out.pass(b"\x1b[?1049hAttaching\xe2\x80").unwrap();
        out.pass(b"\xa6\x1b[?2026h frame\x1b[?2026l").unwrap();
        // A nudge's frame begins while it waits: still one frame.
        out.begin().unwrap();
        out.end_unless(Some(Instant::now())).unwrap();
        assert!(out.waiting());
        out.end_unless(None).unwrap();
        assert!(!out.waiting());
        out.pass(b"live").unwrap();
        drop(out);
        drop(p.w);
        assert_eq!(
            String::from_utf8(read_all(p.r)).unwrap(),
            "\x1b[?2026h<lead>\x1b[?1049hAttaching… frame\x1b[?2026llive"
        );
    }

    #[test]
    fn a_held_session_with_too_much_output_is_shown_anyway() {
        let p = pipe();
        let r = std::thread::spawn({
            let r = p.r;
            move || read_all(r)
        });
        let mut out = Shown::new(p.w.as_raw_fd(), Some(b""), None);
        let chunk = vec![b'x'; 1 << 20];
        while out.waiting() {
            out.pass(&chunk).unwrap();
        }
        out.end_unless(None).unwrap();
        out.pass(b"y").unwrap();
        drop(out);
        drop(p.w);
        let got = joined(r);
        assert!(got.starts_with(SYNC_BEGIN));
        assert_eq!(got.matches_bytes(SYNC_END), 1);
        assert!(got.ends_with(b"xxx\x1b[?2026ly"));
    }

    /// A child like the attach helper, given a token for its marks.
    fn spawn_marked(script: &str) -> Spawned {
        let token = crate::fleet::view::marks::new_token();
        let (master, slave) = open_pty(None).unwrap();
        let child = spawn(&sh(script), None, slave, Some(&token)).unwrap();
        Spawned {
            master,
            child,
            marks: Some(token),
        }
    }

    /// The script's `printf` of mark `body` (`lost;mini-1`, `back`, `fail;why`).
    fn mark_printf(body: &str) -> String {
        format!("printf '\\033_pooltime-attach;%s;{body}\\033\\\\' \"$POOLTIME_ATTACH_MARKS\"")
    }

    /// Everything `fd` gets, as it comes.
    fn collect(fd: OwnedFd) -> std::sync::Arc<std::sync::Mutex<Vec<u8>>> {
        let got = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = got.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = read_fd(fd.as_raw_fd(), &mut buf) {
                if n == 0 {
                    break;
                }
                sink.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
        got
    }

    fn text_of(got: &std::sync::Mutex<Vec<u8>>) -> String {
        String::from_utf8_lossy(&got.lock().unwrap()).into_owned()
    }

    /// The link goes while the session is shown: its screen stays with the notice over it,
    /// keys typed meanwhile go nowhere, and the attach got back is shown afresh in one frame
    /// (modes reset, screen cleared) once its prompt box is drawn; then keys reach it again.
    /// No mark ever reaches the terminal.
    #[test]
    fn a_lost_link_keeps_the_screen_and_shows_the_attach_got_back_afresh() {
        let dir = tempfile::tempdir().unwrap();
        let (go, got) = (dir.path().join("go"), dir.path().join("got"));
        let r = rule(80);
        let script = format!(
            "stty raw -echo; printf 'old screen\\r\\n'; {lost}; \
             {go}; \
             {back}; printf 'NEW\\r\\n{r}\\r\\n\\342\\235\\257 \\r\\n{r}\\r\\n'; \
             head -c 3 > {got}; sleep 0.2",
            lost = mark_printf("lost;mini-1"),
            back = mark_printf("back"),
            go = wait_for(&go),
            got = got.display(),
        );
        let run = spawn_marked(&script);
        let (input, output) = (pipe(), pipe());
        let (i, o) = (input.r.as_raw_fd(), output.w.as_raw_fd());
        let h = std::thread::spawn(move || relay(run, plain_io(i, o), None, None, ""));
        let out = collect(output.r);
        wait_until(|| text_of(&out).contains("reconnecting to mini-1…"));
        let notice = text_of(&out);
        assert!(notice.contains("keys typed now are dropped"), "{notice:?}");
        assert!(notice.contains("\x1b[38;2;255;193;7m"), "{notice:?}");
        // Typed at the lost link: never sent, not even once it is back.
        write_all_fd(input.w.as_raw_fd(), b"xyz").unwrap();
        std::thread::sleep(Duration::from_millis(300));
        std::fs::write(&go, "").unwrap();
        wait_until(|| text_of(&out).contains("NEW"));
        write_all_fd(input.w.as_raw_fd(), b"abc").unwrap();
        assert_eq!(wait_for_file(&got), "abc");
        assert!(matches!(joined(h).unwrap(), End::Exited(_)));
        let all = text_of(&out);
        assert!(!all.contains("pooltime-attach"), "{all:?}");
        let new = all.find("NEW").unwrap();
        let frame = all[..new].rfind("\x1b[?2026h").unwrap();
        let lead = String::from_utf8([RESET_MODES, REATTACH_LEAD].concat()).unwrap();
        assert!(
            all[frame..new].starts_with(&format!("\x1b[?2026h{lead}")),
            "{all:?}"
        );
        assert!(all[new..].contains("\x1b[?2026l"), "{all:?}");
        // The old screen was not drawn again.
        assert_eq!(all.matches("old screen").count(), 1, "{all:?}");
    }

    /// An image on its way when the link goes is pasted once it is back; what was typed behind it is not
    /// sent to what the session asks by then.
    #[test]
    fn a_lost_link_keeps_the_image_and_drops_the_keys_behind_it() {
        let dir = tempfile::tempdir().unwrap();
        let (go, got) = (dir.path().join("go"), dir.path().join("got"));
        let (back, show) = (dir.path().join("back"), dir.path().join("show"));
        let image = String::from_utf8(pasted_path("/tmp/x/a.png").to_vec()).unwrap();
        let r = rule(80);
        let script = format!(
            "stty raw -echo; echo READY; {go}; {lost}; {wait_back}; \
             {is_back}; {wait_show}; \
             printf 'NEW\\r\\n{r}\\r\\n\\342\\235\\257 \\r\\n{r}\\r\\n'; \
             head -c {n} > {got}.part; mv {got}.part {got}; sleep 0.2",
            n = image.len() + 3,
            wait_show = wait_for(&show),
            lost = mark_printf("lost;mini-1"),
            is_back = mark_printf("back"),
            go = wait_for(&go),
            wait_back = wait_for(&back),
            got = got.display(),
        );
        let run = spawn_marked(&script);
        let (input, output) = (pipe(), pipe());
        let (i, o) = (input.r.as_raw_fd(), output.w.as_raw_fd());
        let (tx, done) = std::sync::mpsc::channel();
        let done = std::sync::Mutex::new(Some(done));
        let h = std::thread::spawn(move || {
            let paste = || {
                let done = done.lock().unwrap().take()?;
                Some(Sending {
                    machine: "mini-1".into(),
                    done,
                })
            };
            let io = PtyIo {
                paste: Some(&paste),
                ..plain_io(i, o)
            };
            relay(run, io, None, None, "")
        });
        let out = collect(output.r);
        wait_until(|| text_of(&out).contains("READY"));
        write_all_fd(input.w.as_raw_fd(), b"\x16").unwrap();
        wait_until(|| text_of(&out).contains("sending your image"));
        write_all_fd(input.w.as_raw_fd(), b"go\r").unwrap();
        std::thread::sleep(Duration::from_millis(300));
        std::fs::write(&go, "").unwrap();
        wait_until(|| text_of(&out).contains("reconnecting to mini-1…"));
        std::fs::write(&back, "").unwrap();
        wait_until(|| text_of(&out).contains("reattaching on mini-1"));
        write_all_fd(input.w.as_raw_fd(), b"yes\r").unwrap();
        std::thread::sleep(Duration::from_millis(300));
        std::fs::write(&show, "").unwrap();
        wait_until(|| text_of(&out).contains("NEW"));
        tx.send(Ok("/tmp/x/a.png".into())).ok();
        write_all_fd(input.w.as_raw_fd(), b"abc").unwrap();
        assert_eq!(wait_for_file(&got), format!("{image}abc"));
        assert!(matches!(joined(h).unwrap(), End::Exited(_)));
    }

    /// A session that writes a lot before it reads on gets a long paste whole, and is shown whole:
    /// neither waits for the other.
    #[test]
    fn a_long_paste_and_a_long_answer_pass_each_other() {
        let n = 300_000;
        let run = spawn_pty(
            &sh(&format!(
                "stty raw -echo; printf READY; dd bs=1 count=1 2>/dev/null >&2; \
                 head -c {n} /dev/zero | tr '\\0' y; head -c {n} | tr -d '\\n' | wc -c; sleep 30"
            )),
            None,
            None,
        )
        .unwrap();
        let (m, mut child) = (run.master, run.child);
        let fd = m.as_raw_fd();
        read_until(fd, "READY");
        let (tx, sent) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut it = Between::default();
            let mut r = send(m.as_raw_fd(), &vec![b'x'; n + 1], &mut it);
            while r.is_ok() && !it.unsent.is_empty() {
                r = push_on(m.as_raw_fd(), &mut it, TAKES_NOTHING);
            }
            let _ = tx.send((r.is_ok(), it.ahead, m));
        });
        let got = sent.recv_timeout(Duration::from_secs(60));
        if got.is_err() {
            child.kill().unwrap();
        }
        let (ok, mut ahead, m) = got.expect("they wait for each other");
        assert!(ok);
        let mut buf = [0u8; 4096];
        while !String::from_utf8_lossy(&ahead).contains(&n.to_string()) {
            let got = read_fd(m.as_raw_fd(), &mut buf).unwrap();
            assert!(got > 0);
            ahead.extend_from_slice(&buf[..got]);
        }
        assert_eq!(ahead.iter().filter(|b| **b == b'y').count(), n);
        child.kill().unwrap();
        child.wait().unwrap();
    }

    /// A session whose program reads nothing doesn't hold up the view: more than its terminal takes is
    /// typed, and `ctrl+]` still leaves. What it reads later it gets whole.
    #[test]
    fn a_session_that_reads_nothing_can_be_left_and_gets_all_of_it_later() {
        let n = 300_000;
        let dir = tempfile::tempdir().unwrap();
        let go = dir.path().join("go");
        let run = spawn_pty(
            &sh(&format!(
                "stty raw -echo; printf READY; while [ ! -e {} ]; do sleep 0.05; done; \
                 head -c {n} | wc -c; sleep 30",
                go.display()
            )),
            None,
            None,
        )
        .unwrap();
        let (m, mut child) = (run.master, run.child);
        let fd = m.as_raw_fd();
        read_until(fd, "READY");
        let (tx, sent) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut it = Between::default();
            let r = send(m.as_raw_fd(), &vec![b'x'; n], &mut it);
            let _ = tx.send((r.is_ok(), it, m));
        });
        let got = sent.recv_timeout(Duration::from_secs(60));
        if got.is_err() {
            child.kill().unwrap();
        }
        let (ok, mut it, m) = got.expect("the view waits for a session that reads nothing");
        assert!(ok && !it.unsent.is_empty());
        std::fs::write(&go, "").unwrap();
        while !String::from_utf8_lossy(&it.ahead).contains(&n.to_string()) {
            push_on(m.as_raw_fd(), &mut it, Duration::from_millis(50)).unwrap();
            if it.unsent.is_empty() {
                let mut buf = [0u8; 4096];
                let got = read_fd(m.as_raw_fd(), &mut buf).unwrap();
                assert!(got > 0);
                it.ahead.extend_from_slice(&buf[..got]);
            }
        }
        child.kill().unwrap();
        child.wait().unwrap();
    }

    /// A pasted text comes in small reads: only the first waits for a program that takes nothing, so `ctrl+]`
    /// after it is read at once. One that writes on and reads nothing is not waited for either.
    #[test]
    fn a_program_that_reads_nothing_is_waited_for_once_and_not_for_long() {
        for writes in ["sleep 60", "while :; do printf .; sleep 0.1; done"] {
            let script = format!("stty raw -echo; printf READY; {writes}");
            let run = spawn_pty(&sh(&script), None, None).unwrap();
            let (m, mut child) = (run.master, run.child);
            read_until(m.as_raw_fd(), "READY");
            let (tx, sent) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let mut it = Between::default();
                send(m.as_raw_fd(), &[b'x'; 100_000], &mut it).unwrap();
                let began = Instant::now();
                for _ in 0..50 {
                    send(m.as_raw_fd(), &[b'x'; 1024], &mut it).unwrap();
                }
                let _ = tx.send(began.elapsed());
            });
            let got = sent.recv_timeout(Duration::from_secs(20));
            child.kill().unwrap();
            child.wait().unwrap();
            let took = got.expect(writes);
            assert!(took < Duration::from_secs(5), "{writes}: {took:?}");
        }
    }

    /// It ends with input it never took: what it said last is still read, and that is no error.
    #[test]
    fn a_program_that_ends_with_input_unsent_keeps_its_last_words() {
        let dir = tempfile::tempdir().unwrap();
        let go = dir.path().join("go");
        let script = format!(
            "stty raw -echo; printf READY; while [ ! -e {} ]; do sleep 0.05; done; printf BYE",
            go.display()
        );
        let run = spawn_pty(&sh(&script), None, None).unwrap();
        let (m, mut child) = (run.master, run.child);
        read_until(m.as_raw_fd(), "READY");
        let mut it = Between::default();
        send(m.as_raw_fd(), &[b'x'; 100_000], &mut it).unwrap();
        assert!(!it.unsent.is_empty());
        std::fs::write(&go, "").unwrap();
        if !String::from_utf8_lossy(&it.ahead).contains("BYE") {
            read_until(m.as_raw_fd(), "BYE");
        }
        std::thread::sleep(Duration::from_millis(500));
        push_on(m.as_raw_fd(), &mut it, Duration::ZERO).unwrap();
        child.wait().unwrap();
    }

    /// The link goes again while the attach got back is still held: that half-drawn frame is
    /// never shown (not even after the usual hold), the notice stays, and keys still go
    /// nowhere until an attach is shown.
    #[test]
    fn a_link_lost_again_while_reattaching_keeps_the_frame_held_and_the_notice_up() {
        let dir = tempfile::tempdir().unwrap();
        let (go, got) = (dir.path().join("go"), dir.path().join("got"));
        let again = dir.path().join("again");
        let r = rule(80);
        let script = format!(
            "stty raw -echo; printf 'old screen\\r\\n'; {lost}; sleep 0.2; \
             {back}; printf 'PARTIAL'; \
             {again}; {lost}; \
             {go}; \
             {back}; printf 'NEW\\r\\n{r}\\r\\n\\342\\235\\257 \\r\\n{r}\\r\\n'; \
             head -c 3 > {got}; sleep 0.2",
            lost = mark_printf("lost;mini-1"),
            back = mark_printf("back"),
            go = wait_for(&go),
            got = got.display(),
            again = wait_for(&again),
        );
        let run = spawn_marked(&script);
        let (input, output) = (pipe(), pipe());
        let (i, o) = (input.r.as_raw_fd(), output.w.as_raw_fd());
        let h = std::thread::spawn(move || relay(run, plain_io(i, o), None, None, ""));
        let out = collect(output.r);
        wait_until(|| text_of(&out).contains("reattaching on mini-1"));
        std::fs::write(&again, "").unwrap();
        wait_until(|| {
            let t = text_of(&out);
            t.rfind("reconnecting to mini-1") > t.rfind("reattaching on")
        });
        // Past the hold a reattach gets when its link stays up.
        std::thread::sleep(HOLD_MAX + Duration::from_millis(700));
        let mid = text_of(&out);
        assert!(!mid.contains("PARTIAL"), "{mid:?}");
        let last = mid.rfind("reconnecting to mini-1").unwrap();
        assert!(mid.rfind("reattaching on").unwrap() < last, "{mid:?}");
        write_all_fd(input.w.as_raw_fd(), b"xyz").unwrap();
        std::thread::sleep(Duration::from_millis(300));
        std::fs::write(&go, "").unwrap();
        wait_until(|| text_of(&out).contains("NEW"));
        write_all_fd(input.w.as_raw_fd(), b"abc").unwrap();
        assert_eq!(wait_for_file(&got), "abc");
        assert!(matches!(joined(h).unwrap(), End::Exited(_)));
        assert!(!text_of(&out).contains("PARTIAL"));
    }

    /// Another session's news comes up on the bottom row under what the session goes on drawing,
    /// and the session's own row is back once it was seen elsewhere.
    #[test]
    fn news_is_on_the_bottom_row_until_it_is_seen() {
        use super::super::model::ProfileFilter;
        use super::super::news::{Board, Line};
        use crate::fleet::proto::{FleetSession, SessionInfo, SessionNews, Snapshot};
        let dir = tempfile::tempdir().unwrap();
        let (go, end) = (dir.path().join("go"), dir.path().join("end"));
        let script = format!(
            "stty raw -echo; printf 'top\\033[24;1Hown row\\033[1;1H'; {}; \
             printf '\\033[24;1Hown again\\033[1;1H'; {}",
            wait_for(&go),
            wait_for(&end),
        );
        let board = Board::default();
        let list = |seen| Snapshot {
            sessions: vec![FleetSession {
                machine: "mini-1".into(),
                info: SessionInfo {
                    session_id: "s1".into(),
                    name: "photo upload".into(),
                    news: Some(SessionNews {
                        text: "The build is up".into(),
                        at: 5,
                        seen,
                    }),
                    ..Default::default()
                },
                offline_since: None,
                placement: None,
            }],
            ..Default::default()
        };
        let run = spawn_pty(&sh(&script), None, None).unwrap();
        let (input, output) = (pipe(), pipe());
        let (i, o) = (input.r.as_raw_fd(), output.w.as_raw_fd());
        let of = board.clone();
        let h = std::thread::spawn(move || {
            let io = PtyIo {
                news: Some(Line {
                    board: &of,
                    profile: &ProfileFilter::All,
                    own: "other",
                }),
                ..plain_io(i, o)
            };
            relay(run, io, None, None, "")
        });
        let out = collect(output.r);
        let bottom = || {
            let mut p = vt100::Parser::new(dim(24, 24), dim(80, 80), 0);
            p.process(&out.lock().unwrap());
            let row = p.screen().rows(0, 80).nth(23).unwrap_or_default();
            row.trim_end().to_owned()
        };
        wait_until(|| bottom() == "own row");
        board.listed(&list(false), Instant::now());
        wait_until(|| bottom().ends_with("photo upload  The build is up"));
        std::fs::write(&go, "").unwrap();
        wait_until(|| text_of(&out).contains("own again"));
        wait_until(|| bottom().ends_with("photo upload  The build is up"));
        board.listed(&list(true), Instant::now());
        wait_until(|| bottom() == "own again");
        std::fs::write(&end, "").unwrap();
        joined(h).unwrap();
    }

    /// The view's own row stands over the session, which has one row less, also after a resize, and a
    /// click on it leaves the session.
    #[test]
    fn a_row_of_the_views_own_stands_over_the_session() {
        static WINCH: AtomicBool = AtomicBool::new(false);
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let ws = |ws_row, ws_col| libc::winsize {
            ws_row,
            ws_col,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let (terminal, _slave) = open_pty(Some(ws(10, 40))).unwrap();
        let script = format!(
            "stty raw -echo; printf '\\033[2J\\033[H'; stty size; printf '\\033[9;1Hlowest\\033[2;1H'; \
             trap 'printf \"\\033[2J\\033[H\"; stty size' WINCH; \
             dd bs=1 count=9 of={} 2>/dev/null; while :; do sleep 0.1; done",
            got.display()
        );
        let says = std::sync::Arc::new(std::sync::Mutex::new("2 to answer"));
        let (input, output) = (pipe(), pipe());
        let (i, o) = (input.r.as_raw_fd(), output.w.as_raw_fd());
        let (of, size) = (says.clone(), terminal.as_raw_fd());
        let h = std::thread::spawn(move || {
            let line = |cols: u16| {
                let width = usize::from(cols);
                format!("{:<width$}", *of.lock().unwrap()).into_bytes()
            };
            let io = PtyIo {
                size_from: Some(size),
                winch: Some(&WINCH),
                top: Some(&line),
                ..plain_io(i, o)
            };
            run_pty(&sh(&script), None, io, false, None)
        });
        let out = collect(output.r);
        let rows = |tall: u16| {
            let mut p = vt100::Parser::new(dim(tall, 24), dim(40, 80), 0);
            p.process(&out.lock().unwrap());
            let all = p.screen().rows(0, 40);
            all.map(|r| r.trim_end().to_owned()).collect::<Vec<_>>()
        };
        wait_until(|| rows(10)[9] == "lowest");
        assert_eq!(rows(10)[..2], ["2 to answer", "9 40"]);
        *says.lock().unwrap() = "3 to answer";
        wait_until(|| rows(10)[0] == "3 to answer");
        assert_eq!(rows(10)[1], "9 40");
        // The mouse, a row further up for the session.
        write_all_fd(input.w.as_raw_fd(), b"\x1b[<0;3;4M").unwrap();
        wait_until(|| std::fs::read(&got).is_ok_and(|g| g == b"\x1b[<0;3;3M"));
        set_size(terminal.as_raw_fd(), &ws(14, 40));
        WINCH.store(true, Ordering::Relaxed);
        wait_until(|| rows(14)[1] == "13 40");
        assert_eq!(rows(14)[0], "3 to answer");
        write_all_fd(input.w.as_raw_fd(), b"\x1b[<0;30;1M").unwrap();
        assert_eq!(joined(h).unwrap(), End::Returned);
    }

    /// Held back at first it comes with the session, and once more with an attach got back.
    #[test]
    fn the_views_row_comes_with_the_session() {
        let out = pipe();
        let line = |_: u16| b"the row".to_vec();
        let mut s = Shown::new(out.w.as_raw_fd(), Some(b"\x1b[?25h"), None);
        s.under(super::super::top_row::TopRow::new(&line, 5, 20))
            .unwrap();
        s.pass(b"\x1b[2J\x1b[Hsession").unwrap();
        s.top_due(Instant::now()).unwrap();
        s.end_unless(None).unwrap();
        s.rehold(&[RESET_MODES, REATTACH_LEAD].concat());
        s.pass(b"\x1b[Hagain").unwrap();
        s.end_unless(None).unwrap();
        s.overlay(&bottom_line("ours", 5, 20)).unwrap();
        let got = collect(out.r);
        drop(out.w);
        let rows = |n: usize| {
            let all = got.lock().unwrap().clone();
            let ends = all.windows(SYNC_END.len()).enumerate();
            let ends = ends.filter(|(_, w)| *w == SYNC_END).map(|(i, _)| i);
            let mut p = vt100::Parser::new(dim(6, 6), dim(20, 20), 0);
            p.process(&all[..ends.clone().nth(n)?]);
            let all = p.screen().rows(0, 20);
            Some(all.map(|r| r.trim().to_owned()).collect::<Vec<_>>())
        };
        wait_until(|| rows(2).is_some());
        assert_eq!(rows(0).unwrap()[..2], ["the row", "session"]);
        assert_eq!(rows(1).unwrap()[..2], ["the row", "again"]);
        assert_eq!(rows(2).unwrap()[5], "ours");
    }

    /// Nothing is drawn into a frame of the session's that came in part.
    #[test]
    fn a_frame_is_open_from_its_start_to_its_end_and_not_for_ever() {
        let out = pipe();
        let mut s = Shown::new(out.w.as_raw_fd(), None, None);
        let now = Instant::now;
        assert!(!s.mid_frame(now()));
        s.pass(b"a\x1b[?2026l\x1b[?2026hb\x1b[?20").unwrap();
        assert!(s.mid_frame(now()));
        assert!(!s.mid_frame(now() + FRAME_MAX));
        s.pass(b"26").unwrap();
        assert!(s.mid_frame(now()));
        s.pass(b"lc").unwrap();
        assert!(!s.mid_frame(now()));
        s.pass(b"\x1b[?2026hd\x1b[?2026l").unwrap();
        assert!(!s.mid_frame(now()));
    }

    /// The helper gives up: its reason comes back as how the attach ended.
    #[test]
    fn a_helper_that_gives_up_says_why() {
        let script = format!(
            "printf 'screen\\r\\n'; {}; {}; printf 'gave up\\r\\n'",
            mark_printf("lost;mini-1"),
            mark_printf("fail;lost the connection to mini-1")
        );
        let run = spawn_marked(&script);
        let (input, output) = (pipe(), pipe());
        let (i, o) = (input.r.as_raw_fd(), output.w.as_raw_fd());
        let h = std::thread::spawn(move || relay(run, plain_io(i, o), None, None, ""));
        let _out = collect(output.r);
        assert_eq!(
            joined(h).unwrap(),
            End::Ended("lost the connection to mini-1".into())
        );
    }

    /// Leaving while the link is down: nothing there to ask out, so the helper is hung up.
    #[test]
    fn leaving_while_the_link_is_down_hangs_the_helper_up() {
        let dir = tempfile::tempdir().unwrap();
        let hup = dir.path().join("hup");
        let script = format!(
            "trap 'echo hup > {}; exit 1' HUP; stty raw -echo; printf 'screen\\r\\n'; {}; \
             while [ -d {} ]; do sleep 0.05; done",
            hup.display(),
            mark_printf("lost;mini-1"),
            dir.path().display()
        );
        let run = spawn_marked(&script);
        let (input, output) = (pipe(), pipe());
        let (i, o) = (input.r.as_raw_fd(), output.w.as_raw_fd());
        let h = std::thread::spawn(move || relay(run, plain_io(i, o), None, None, ""));
        let out = collect(output.r);
        wait_until(|| text_of(&out).contains("reconnecting to"));
        write_all_fd(input.w.as_raw_fd(), &[DETACH_KEY]).unwrap();
        assert_eq!(joined(h).unwrap(), End::Detached);
        assert_eq!(wait_for_file(&hup), "hup");
    }

    /// The marks' APC strings are nothing to the screen model (the relay's leaving thread
    /// feeds it what the helper still writes).
    #[test]
    fn a_mark_leaves_the_screen_model_alone() {
        let mark = crate::fleet::view::marks::encode(
            &crate::fleet::view::marks::new_token(),
            &Mark::Lost {
                machine: "m".into(),
            },
        );
        let mut p = vt100::Parser::new(dim(5, 5), dim(20, 20), 0);
        p.process(b"ab");
        p.process(&mark);
        p.process(b"cd");
        assert_eq!(p.screen().contents(), "abcd");
    }

    #[test]
    fn the_notice_fits_the_screen_and_says_what_happens() {
        let t0 = Instant::now();
        let mut n = Notice::new(t0, "mini-1".into());
        let later = t0 + Duration::from_secs(12);
        let text = n.text(later, 120);
        assert!(
            text.ends_with(
                "reconnecting to mini-1… 12s · keys typed now are dropped · ctrl+] leaves"
            ),
            "{text}"
        );
        // How to leave is the last thing to go.
        for room in [24, 40, 50, 60, 70] {
            let text = n.text(later, room);
            assert!(text.width() <= room, "{room}: {text}");
            assert!(text.ends_with(" · ctrl+] leaves"), "{room}: {text}");
            assert_eq!(
                text.contains("keys are dropped"),
                room > 48,
                "{room}: {text}"
            );
        }
        let b = String::from_utf8(n.bytes(later, 30, 20)).unwrap();
        assert!(b.starts_with("\x1b7\x1b[30;1H"), "{b:?}");
        assert!(b.ends_with("\x1b[0m\x1b8"), "{b:?}");
        let shown = b
            .split("m  ")
            .nth(1)
            .unwrap()
            .trim_end_matches("\x1b[0m\x1b8");
        assert_eq!(shown.chars().count(), 18, "{shown:?}");
        assert!(n.due(later) && !n.due(later + Duration::from_millis(50)));
        n.reattaching();
        assert!(n.text(later, 80).ends_with("reattaching on mini-1…"));
        assert!(n.due(later));
    }

    #[test]
    fn only_the_attach_helper_gets_a_token() {
        assert!(is_helper(&attach_argv(
            Path::new("/bin/pooltime"),
            "m",
            Some("s")
        )));
        assert!(is_helper(&attach_argv(
            Path::new("/bin/pooltime"),
            "m",
            None
        )));
        assert!(!is_helper(&sh("true")));
        assert!(!is_helper(&["ssh".into(), "-t".into(), "host".into()]));
    }

    trait CountBytes {
        fn matches_bytes(&self, needle: &[u8]) -> usize;
    }

    impl CountBytes for Vec<u8> {
        fn matches_bytes(&self, needle: &[u8]) -> usize {
            self.windows(needle.len()).filter(|w| *w == needle).count()
        }
    }

    /// Run `script` held until it ends (or Esc ends the relay), with an opening screen that
    /// sends what it was asked to show to `step`, which runs on the test's thread and may type
    /// keys. Once the session is shown, `dir/shown` is created and `after_shown` typed.
    /// Returns how it ended, what the opening screen showed, and what reached the terminal.
    fn run_opening(
        script: &str,
        dir: &Path,
        after_shown: &'static [u8],
        mut step: impl FnMut(&Waiting, RawFd),
    ) -> (io::Result<End>, Vec<Waiting>, String) {
        // Close-on-exec, so only the relay holds the terminal's end: it ends when the relay does.
        let ((in_r, in_w), (out_r, out_w)) = (cloexec_pipe().unwrap(), cloexec_pipe().unwrap());
        let (i, o, keys) = (in_r.as_raw_fd(), out_w.as_raw_fd(), in_w.as_raw_fd());
        let shown = dir.join("shown");
        let reader = std::thread::spawn(move || {
            let mut got = Vec::new();
            let mut buf = [0u8; 4096];
            let mut marked = false;
            while let Ok(n) = read_within(out_r.as_raw_fd(), &mut buf) {
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
                if !marked && got.windows(SYNC_END.len()).any(|w| w == SYNC_END) {
                    marked = true;
                    let _ = write_all_fd(keys, after_shown);
                    std::fs::write(&shown, "").unwrap();
                }
            }
            got
        });
        let (tx, rx) = std::sync::mpsc::channel();
        let script = script.to_owned();
        let h = std::thread::spawn(move || {
            let mut draw = |w: &Waiting| -> io::Result<()> {
                let _ = tx.send(*w);
                Ok(())
            };
            let run = spawn_pty(&sh(&script), None, None).unwrap();
            let hold = Hold {
                lead: b"<lead>",
                on_view_screen: false,
                interstitial: Some(&mut draw),
            };
            relay(run, plain_io(i, o), Some(hold), None, "")
        });
        let mut seen = Vec::new();
        for w in rx {
            step(&w, keys);
            seen.push(w);
        }
        let end = joined(h);
        drop((in_r, out_w));
        let got = String::from_utf8_lossy(&joined(reader)).into_owned();
        drop(in_w);
        (end, seen, got)
    }

    /// Shell that waits for `f` to exist, or for its folder to go: a test that is over takes that
    /// with it, and the shell would wait for ever.
    fn wait_for(f: &Path) -> String {
        let dir = f.parent().unwrap().display();
        format!(
            "while [ -d {dir} ] && [ ! -e {} ]; do sleep 0.01; done",
            f.display()
        )
    }

    #[test]
    fn a_waiting_shell_ends_with_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let argv = sh(&format!("echo up; {}", wait_for(&dir.path().join("never"))));
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..]).stdout(Stdio::piped());
        let mut child = spawn_locked(&mut cmd, &[]).unwrap();
        let mut up = [0; 3];
        std::io::Read::read_exact(child.stdout.as_mut().unwrap(), &mut up).unwrap();
        assert!(child.try_wait().unwrap().is_none(), "it waits");
        drop(dir);
        assert!(exited(&mut child).success());
    }

    /// An empty prompt box, as `printf` escapes.
    fn box_draw() -> String {
        let rule = "─".repeat(10).replace('─', "\\342\\224\\200");
        format!("printf '\\r\\n{rule}\\r\\n\\342\\235\\257 \\r\\n{rule}\\r\\n'")
    }

    #[test]
    fn a_slow_session_shows_the_opening_screen_then_itself_in_one_frame() {
        let dir = tempfile::tempdir().unwrap();
        let (go1, go2) = (dir.path().join("go1"), dir.path().join("go2"));
        // It draws only once the opening screen is up, its box once that saw it drawing, and
        // it ends only once shown.
        let script = format!(
            "{}; printf 'Attaching'; {}; {}; {}",
            wait_for(&go1),
            wait_for(&go2),
            box_draw(),
            wait_for(&dir.path().join("shown"))
        );
        let (end, seen, got) = run_opening(&script, dir.path(), b"", |w, _| {
            let go = match w.phase {
                Phase::Connecting => &go1,
                _ => &go2,
            };
            let _ = std::fs::write(go, "");
        });
        assert!(matches!(end.unwrap(), End::Exited(_)));
        assert!(seen.iter().all(|w| w.since >= INTERSTITIAL_AFTER));
        assert_eq!(seen[0].phase, Phase::Connecting);
        assert!(seen.iter().any(|w| w.phase == Phase::Attaching), "{seen:?}");
        // Nothing before the frame; the frame holds what came before the box.
        assert!(got.starts_with("\x1b[?2026h<lead>Attaching"), "{got:?}");
        let end = got.find("\x1b[?2026l").expect("shown");
        assert!(got.find('❯').unwrap() < end, "{got:?}");
    }

    /// Claude Code 2.1.353 opening a sleeping session, then the session ending: the lines it
    /// writes before switching to the alternate screen, and after leaving it, are on the main
    /// screen. Through the relay, none of them may reach the terminal's main screen (the shell's
    /// screen and scrollback): only the view's alternate screen.
    #[test]
    fn claude_codes_lines_off_its_screen_never_reach_the_shells_screen() {
        let dir = tempfile::tempdir().unwrap();
        let shown = dir.path().join("shown");
        let script = format!(
            "printf 'Waking session job-a\\342\\200\\246\\r\\n'; \
             printf '\\033[?1049h\\033[2J\\033[H\\r\\n  Attaching\\342\\200\\246\\r\\n'; {}; {}; \
             printf '\\033[?1049lSession job-a has exited, run claude attach job-a.\\r\\n'",
            box_draw(),
            wait_for(&shown)
        );
        let ((in_r, in_w), (out_r, out_w)) = (cloexec_pipe().unwrap(), cloexec_pipe().unwrap());
        let (i, o) = (in_r.as_raw_fd(), out_w.as_raw_fd());
        let h = std::thread::spawn(move || {
            let run = spawn_pty(&sh(&script), None, None).unwrap();
            relay(run, plain_io(i, o), Some(opening_hold(&mut None)), None, "")
        });
        let mut got = Vec::new();
        let mut buf = [0u8; 4096];
        let mut marked = false;
        let give_up = Instant::now() + Duration::from_secs(30);
        loop {
            let done = h.is_finished();
            let mut p = [libc::pollfd {
                fd: out_r.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            }];
            wait_readable(&mut p, 50);
            if p[0].revents == 0 {
                // Everything the relay wrote before it ended has been read.
                if done {
                    break;
                }
                assert!(
                    Instant::now() < give_up,
                    "{:?}",
                    String::from_utf8_lossy(&got)
                );
                continue;
            }
            let n = read_fd(out_r.as_raw_fd(), &mut buf).unwrap();
            got.extend_from_slice(&buf[..n]);
            if !marked && got.windows(SYNC_END.len()).any(|w| w == SYNC_END) {
                marked = true;
                std::fs::write(&shown, "").unwrap();
            }
        }
        let end = joined(h).unwrap();
        drop((in_r, in_w, out_w));
        assert!(
            matches!(end, End::Exited(ref t) if t.contains("has exited")),
            "{end:?}"
        );
        assert!(String::from_utf8_lossy(&got).contains('❯'), "never shown");
        // The user's terminal: the shell's screen, the view on the alternate screen, the
        // session, then back to the shell as `attach` and the view leave.
        let mut term = vt100::Parser::new(dim(12, 12), dim(60, 60), 0);
        term.process(b"$ pooltime view\r\n\x1b[?1049h");
        term.process(&got);
        term.process(b"\x1b[?1049l");
        assert!(!term.screen().alternate_screen());
        assert_eq!(term.screen().contents().trim_end(), "$ pooltime view");
    }

    /// A session that records the first key it gets in `dir/got` (hex), drawing `draw` first
    /// once `dir/go` exists.
    fn recording(dir: &Path, draw: &str) -> String {
        format!(
            "stty raw -echo; printf 'Attaching'; {}; {draw}; \
             dd bs=1 count=1 2>/dev/null | od -An -tx1 > {}; sleep 0.5",
            wait_for(&dir.join("go")),
            dir.join("got").display()
        )
    }

    #[test]
    fn esc_while_opening_goes_back_and_never_reaches_the_session() {
        // Esc alone, twice in one read, followed by a key, or in its kitty form.
        for esc in [&b"\x1b"[..], b"\x1b\x1b", b"\x1bx", b"\x1b[27u"] {
            let dir = tempfile::tempdir().unwrap();
            let go = dir.path().join("go");
            let mut sent = false;
            // Four lines drawn: the key that takes it out goes at once.
            let lines = "printf 'a\\r\\nb\\r\\nc\\r\\nd'";
            let (end, seen, got) =
                run_opening(&recording(dir.path(), lines), dir.path(), b"", |_, keys| {
                    if !std::mem::replace(&mut sent, true) {
                        write_all_fd(keys, esc).unwrap();
                        std::fs::write(&go, "").unwrap();
                    }
                });
            assert_eq!(end.unwrap(), End::Returned, "{esc:?}");
            assert!(!seen.is_empty());
            assert!(!got.contains("Attaching"), "{got:?}");
            // The session gets only the key that takes it out (Ctrl+Z), never the Esc.
            let first = wait_for_file(&dir.path().join("got"));
            assert_eq!(first, "1a", "{esc:?}");
        }
    }

    #[test]
    fn esc_as_the_session_is_shown_still_goes_back() {
        // The box and the Esc race: read before, with, or after the frame that shows the
        // session, the Esc goes back and never reaches it.
        let dir = tempfile::tempdir().unwrap();
        let go = dir.path().join("go");
        let mut sent = false;
        let (end, _, _) = run_opening(
            &recording(dir.path(), &box_draw()),
            dir.path(),
            b"",
            |_, keys| {
                if !std::mem::replace(&mut sent, true) {
                    std::fs::write(&go, "").unwrap();
                    write_all_fd(keys, ESC).unwrap();
                }
            },
        );
        assert_eq!(end.unwrap(), End::Returned);
        assert_eq!(wait_for_file(&dir.path().join("got")), "1a");
    }

    #[test]
    fn keys_at_the_opening_screen_do_nothing_and_keys_after_it_go_on() {
        let dir = tempfile::tempdir().unwrap();
        let go = dir.path().join("go");
        let mut sent = false;
        let (end, _, _) = run_opening(
            &recording(dir.path(), &box_draw()),
            dir.path(),
            b"k",
            |_, keys| {
                if !std::mem::replace(&mut sent, true) {
                    // Enter, an arrow and a wheel step on an unseen screen.
                    write_all_fd(keys, b"\r\x1b[B\x1b[<65;1;1M").unwrap();
                    std::thread::sleep(Duration::from_millis(50));
                    std::fs::write(&go, "").unwrap();
                }
            },
        );
        assert!(matches!(end.unwrap(), End::Exited(_)));
        assert_eq!(wait_for_file(&dir.path().join("got")), "6b");
    }

    #[test]
    fn the_sessions_start_up_queries_reach_the_terminal_while_it_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let replies: &[u8] = b"\x1b[?62;22c\x1b]11;rgb:0/0/0\x1b\\";
        // Asks, waits until the terminal answered (shown as `go`), then draws its box.
        let script = format!(
            "stty raw -echo; printf 'Attaching\\033[c\\033]11;?\\033\\\\\\033[6n'; \
             dd bs=1 count={} 2>/dev/null > {}; touch {}; {}; {}",
            replies.len(),
            dir.path().join("answer").display(),
            dir.path().join("go").display(),
            box_draw(),
            wait_for(&dir.path().join("shown"))
        );
        let ((in_r, in_w), (out_r, out_w)) = (cloexec_pipe().unwrap(), cloexec_pipe().unwrap());
        let (i, o) = (in_r.as_raw_fd(), out_w.as_raw_fd());
        let h = std::thread::spawn(move || run_pty(&sh(&script), None, plain_io(i, o), true, None));
        // The terminal sees the position-free queries before anything else, and answers.
        let mut got = Vec::new();
        let mut buf = [0u8; 4096];
        // Until the query came at all: more with it fails below, instead of waiting for more.
        while got.matches_bytes(b"\x1b]11;?\x1b\\") == 0 {
            let n = read_within(out_r.as_raw_fd(), &mut buf).unwrap();
            assert!(n > 0, "{got:?}");
            got.extend_from_slice(&buf[..n]);
        }
        assert_eq!(got, b"\x1b[c\x1b]11;?\x1b\\");
        write_all_fd(in_w.as_raw_fd(), replies).unwrap();
        wait_until(|| dir.path().join("go").exists());
        // The session asked, so its replies reach it, though nothing typed would yet.
        assert_eq!(std::fs::read(dir.path().join("answer")).unwrap(), replies);
        while !got.windows(SYNC_END.len()).any(|w| w == SYNC_END) {
            let n = read_within(out_r.as_raw_fd(), &mut buf).unwrap();
            assert!(n > 0, "{got:?}");
            got.extend_from_slice(&buf[..n]);
        }
        std::fs::write(dir.path().join("shown"), "").unwrap();
        joined(h).unwrap();
        drop((in_r, out_w, in_w));
        let got = String::from_utf8_lossy(&got).into_owned();
        // The cursor position query waits for the frame, with the screen it asks about.
        assert!(got.contains("\x1b[?2026hAttaching\x1b[6n"), "{got:?}");
    }

    #[test]
    fn shown_output_drops_the_childs_markers_while_held() {
        let p = pipe();
        let mut out = Shown::new(p.w.as_raw_fd(), Some(b"<lead>"), None);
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
        // Held, it is shown all at once when the hold ends, after the lead.
        assert_eq!(
            read_all(p.r),
            b"\x1b[?2026h<lead>ab\x1b[?2026l\x1b[?2026hc\x1b[?2026h"
        );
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
        let mut k = Keeper::spawn(run.master.as_raw_fd(), run.child.id()).unwrap();
        // Closing the view's end is what the view dying does.
        drop(k.tell.take());
        assert_eq!(wait_for_file(&got), "1a");
        assert!(exited(&mut run.child).success());
        // With the child gone, the keeper ends by itself.
        drop(run.master);
        exited(&mut k.proc);
    }

    #[test]
    fn a_keeper_sends_esc_while_agent_view_is_up() {
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let mut run = key_recorder(&got);
        read_until(run.master.as_raw_fd(), "READY");
        let mut k = Keeper::spawn(run.master.as_raw_fd(), run.child.id()).unwrap();
        k.hint(screen_of(&agent_view()).screen());
        drop(k.tell.take());
        assert_eq!(wait_for_file(&got), "1b");
        assert!(exited(&mut run.child).success());
    }

    #[test]
    fn a_keeper_does_nothing_while_the_view_lives() {
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let mut run = key_recorder(&got);
        read_until(run.master.as_raw_fd(), "READY");
        let k = Keeper::spawn(run.master.as_raw_fd(), run.child.id()).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert!(!got.exists() || std::fs::read_to_string(&got).unwrap().trim().is_empty());
        write_all_fd(run.master.as_raw_fd(), b"x").unwrap();
        assert_eq!(wait_for_file(&got), "78");
        assert!(exited(&mut run.child).success());
        drop(k);
    }

    /// A spare running `claude_cmd` locally (no ssh), up and waiting once this returns.
    fn local_spare(claude_cmd: &str) -> Spare {
        let script = spare_script(claude_cmd).unwrap().replacen(
            "stty -echo 2>/dev/null; ",
            "stty -echo 2>/dev/null; echo SPAREUP; ",
            1,
        );
        let spare = Spare::spawn("k".into(), &sh(&script), Handoff::Ssh, None).unwrap();
        let m = spare.run.as_ref().unwrap().master.as_raw_fd();
        read_until(m, "SPAREUP");
        spare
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
        let spare = local_spare("ls");
        let run = spare
            .start(None, folder.to_str().unwrap(), "job-1", "s-1")
            .unwrap();
        let got = read_until(run.master.as_raw_fd(), "job-1");
        assert!(got.contains("attach") && got.contains("job-1"), "{got:?}");
        assert!(!got.contains("No such file"), "{got:?}");
    }

    #[test]
    fn a_spare_reads_the_id_as_data() {
        let dir = tempfile::tempdir().unwrap();
        let spare = local_spare("echo");
        let marker = dir.path().join("pwned");
        let id = format!("$(touch {}) `id`", marker.display());
        let run = spare.start(None, "", &id, "s-1").unwrap();
        let got = read_until(run.master.as_raw_fd(), "id`");
        assert!(got.contains(&format!("attach {id}")), "{got:?}");
        assert!(!marker.exists());
    }

    #[test]
    fn a_spare_refuses_control_characters_and_long_folders() {
        let long = "/a".repeat(SPARE_CWD_MAX);
        for (cwd, id) in [
            ("/a\nb", "j"),
            ("/a", "j\rk"),
            ("/a\x1b[2J", "j"),
            ("/a", "j\x07"),
            (long.as_str(), "j"),
        ] {
            let spare = Spare::spawn("k".into(), &sh("cat"), Handoff::Ssh, None).unwrap();
            assert!(spare.start(None, cwd, id, "s-1").is_err(), "{cwd:?} {id:?}");
        }
    }

    #[test]
    fn a_dead_spare_is_refused_and_leaves_no_zombie() {
        let mut spare = Spare::spawn("k".into(), &sh("exit 0"), Handoff::Ssh, None).unwrap();
        wait_until(|| !spare.alive());
        assert!(spare.start(None, "/a", "j", "s-1").is_err());
    }

    #[test]
    fn attach_spare_hands_over_the_session_id() {
        let child = sh("stty -echo; echo SPAREUP; read l; echo got:$l");
        let spare = Spare::spawn("k".into(), &child, Handoff::Attach, None).unwrap();
        read_until(spare.run.as_ref().unwrap().master.as_raw_fd(), "SPAREUP");
        let run = spare.start(None, "/Users/me/app", "job-1", "s-1").unwrap();
        let got = read_until(run.master.as_raw_fd(), "got:s-1");
        assert!(!got.contains("job-1"), "{got:?}");
        // The id is checked first: one that is not plain never reaches the helper.
        for id in ["", "s 1", "s-1\n/x", "$(id)"] {
            let spare = Spare::spawn("k".into(), &sh("cat"), Handoff::Attach, None).unwrap();
            assert!(spare.start(None, "/a", "j", id).is_err(), "{id:?}");
        }
        // An ssh spare still gets the folder and job id.
        let child = sh("stty -echo; echo SPAREUP; read d; read j; echo got:$d:$j");
        let spare = Spare::spawn("k".into(), &child, Handoff::Ssh, None).unwrap();
        read_until(spare.run.as_ref().unwrap().master.as_raw_fd(), "SPAREUP");
        let run = spare.start(None, "/Users/me/app", "job-1", "s-1").unwrap();
        let got = read_until(run.master.as_raw_fd(), "job-1");
        assert!(got.contains("got:/Users/me/app:job-1"), "{got:?}");
    }

    #[test]
    fn attach_commands_run_the_helper() {
        let exe = Path::new("/Users/me/bin/pooltime");
        let base = [
            "/Users/me/bin/pooltime",
            "view",
            "attach-pty",
            "--machine=mini-1",
        ];
        let with = |tail: &[&str]| -> Vec<String> {
            base.iter().chain(tail).map(|w| w.to_string()).collect()
        };
        assert_eq!(
            attach_argv(exe, "mini-1", Some("s-1")),
            with(&["--session=s-1"])
        );
        // Each value is joined to its option: one starting with `-` is never taken for one.
        assert_eq!(
            attach_argv(exe, "-m", Some("-x1"))[3..],
            ["--machine=-m", "--session=-x1"]
        );
        assert_eq!(attach_argv(exe, "mini-1", None), with(&["--spare"]));
        assert!(!attach_argv(exe, "mini-1", None)
            .iter()
            .any(|w| w.contains("give-up")));
        let want = attach_spare_want(exe, "mini-1");
        assert_eq!(want.key, "attach\nmini-1");
        assert_eq!(want.argv, with(&["--spare"]));
        assert_eq!(want.handoff, Handoff::Attach);
        assert_ne!(want.key, spare_key("mini-1", "claude"));
    }

    #[test]
    fn leave_key_reaches_the_attach_helper_when_the_relay_input_ends() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let got = dir.path().join("got");
        let args = dir.path().join("args");
        let draw = session(&[""], 0)
            .replace('\x1b', "\\033")
            .replace("\r\n", "\\r\\n");
        // Stands in for `pooltime view attach-pty`: what it is asked, then the first key it
        // gets (what it would forward to the remote session), recorded.
        let helper = dir.path().join("pooltime");
        std::fs::write(
            &helper,
            format!(
                "#!/bin/sh\necho \"$*\" > {}\nstty raw -echo; printf '{draw}'; \
                 printf '\\033%s\\033[10;1HREADY\\033%s' 7 8; \
                 dd bs=1 count=1 2>/dev/null | od -An -tx1 > {}; sleep 0.2\n",
                args.display(),
                got.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let argv = attach_argv(&helper, "mini-1", Some("s-1"));
        let (input, output) = (pipe(), pipe());
        let h = run_in_thread(argv, input.r.as_raw_fd(), output.w.as_raw_fd());
        read_until(output.r.as_raw_fd(), "READY");
        // The relay's input ends (the view's terminal is gone).
        drop(input.w);
        assert_eq!(joined(h).unwrap(), End::Detached);
        assert_eq!(wait_for_file(&got), "1a");
        assert_eq!(
            std::fs::read_to_string(&args).unwrap().trim(),
            "view attach-pty --machine=mini-1 --session=s-1"
        );
    }

    #[test]
    fn a_child_keeps_nothing_another_thread_made_without_close_on_exec() {
        // Made the plain way, as std's own spawn does on macOS (and a racing thread might).
        let mut fds = [0; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let (r, w) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        let mut run = spawn_pty(&sh("echo UP; sleep 120"), None, None).unwrap();
        read_until(run.master.as_raw_fd(), "UP");
        drop(w);
        // Its end comes at once: the long-lived child holds no copy.
        let mut p = [libc::pollfd {
            fd: r.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        wait_readable(&mut p, 10_000);
        let mut buf = [0u8; 1];
        let ended = p[0].revents != 0 && matches!(read_fd(r.as_raw_fd(), &mut buf), Ok(0));
        let _ = run.child.kill();
        let _ = run.child.wait();
        assert!(ended, "the child kept the pipe open");
    }

    #[test]
    fn spares_back_off_and_stop_when_ssh_refuses() {
        let t0 = Instant::now();
        let mut t = Tries::default();
        assert!(t.may_spawn(t0));
        t.died(
            t0,
            Duration::from_secs(1),
            "Connection refused",
            Handoff::Ssh,
        );
        assert!(!t.may_spawn(t0 + SPARE_RETRY / 2));
        assert!(t.may_spawn(t0 + SPARE_RETRY));
        t.died(t0, Duration::from_secs(1), "", Handoff::Ssh);
        assert!(!t.may_spawn(t0 + SPARE_RETRY));
        assert!(t.may_spawn(t0 + SPARE_RETRY * 2));
        for _ in 0..20 {
            t.died(t0, Duration::from_secs(1), "", Handoff::Ssh);
        }
        assert!(t.may_spawn(t0 + SPARE_RETRY_MAX), "capped");
        // One that lived a while died of something else: a new one at once.
        t.died(t0, SPARE_HEALTHY, "", Handoff::Ssh);
        assert!(t.may_spawn(t0));
        // A password or host key prompt: no more until the view restarts.
        let denied = "me@mini-1: Permission denied (publickey).";
        // The helper's own words are not ssh's: an attach spare saying so only backs off.
        let mut a = Tries::default();
        a.died(t0, Duration::from_secs(1), denied, Handoff::Attach);
        assert!(!a.refused);
        assert!(a.may_spawn(t0 + SPARE_RETRY));
        t.died(t0, Duration::from_secs(1), denied, Handoff::Ssh);
        assert!(!t.may_spawn(t0 + SPARE_RETRY_MAX * 10));
    }

    #[test]
    fn a_wall_clock_jump_means_the_machine_slept() {
        let (m, w) = (Instant::now(), std::time::SystemTime::now());
        let later = (m + Duration::from_secs(5), w + Duration::from_secs(5));
        assert!(!slept((m, w), later));
        let woke = (
            m + Duration::from_secs(5),
            w + Duration::from_secs(5) + SLEPT * 2,
        );
        assert!(slept((m, w), woke));
    }

    #[test]
    fn the_debug_log_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("log");
        private_append(&p).unwrap();
        let mode = std::fs::metadata(&p).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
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
        let (t, at_most) = (Instant::now(), Duration::from_secs(30));
        discard_input(p.r.as_raw_fd(), SETTLE_QUIET, at_most);
        assert!(t.elapsed() < at_most, "{:?}", t.elapsed());
        write_all_fd(p.w.as_raw_fd(), b"k").unwrap();
        let mut buf = [0u8; 8];
        assert_eq!(
            read_fd(p.r.as_raw_fd(), &mut buf).unwrap(),
            1,
            "only the reply went"
        );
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
        assert!(
            is_detach(b"\x1b[27;5;93~"),
            "modifyOtherKeys, as tmux sends it"
        );
        assert!(is_detach(b"\x1b[93;69u"), "with Caps Lock on");
        assert!(is_detach(b"ab\x1b[93;133:1u"), "with Num Lock on");
        assert!(!is_detach(b"\x1b[93;65u"), "a plain ] with Caps Lock on");
    }

    #[test]
    fn keys_are_known_with_caps_lock_or_num_lock_on() {
        let empty = screen_of(&session(&[""], 0));
        assert!(prompt_is_empty(empty.screen()));
        for left in ["\x1b[D", "\x1b[1;65D", "\x1b[1;129D", "\x1b[1;193D"] {
            let got = typed(left.as_bytes().to_vec(), empty.screen());
            assert_eq!(got, Typed::Leave(End::Returned), "{left:?}");
        }
        // With Alt it is another key, and goes on as it came.
        for other in ["\x1b[1;3D", "\x1b[1;67D", "\x1b[200~\x1b[1;65x\x1b[201~"] {
            let data = other.as_bytes().to_vec();
            let want = Typed::Keys {
                data: data.clone(),
                left_key: false,
            };
            assert_eq!(typed(data, empty.screen()), want, "{other:?}");
        }
        assert!(is_ctrl_v(b"\x1b[118;69u") && is_cancel(b"\x1b[27;129u"));
    }

    #[test]
    fn leaving_a_session_turns_off_what_the_view_can_not_read() {
        // Claude Code asks to be told of a switch to a light or dark look.
        let off = String::from_utf8_lossy(RESET_MODES);
        for mode in [1000, 1002, 1003, 1004, 1006, 2004, 2031] {
            assert!(off.contains(&format!("\x1b[?{mode}l")), "{mode}");
        }
    }
}
