//! `pooltime secrets add <collection> [NAME…] [--env FILE:NAME,…]… [--file PATH]…`: put keys
//! typed in (at a hidden prompt, or one line each on stdin), keys from env files, and whole small
//! files into a collection (normally Deploy), using the **owner's own** `bw`. With `BW_SESSION`
//! set, that session is used; without, `add` runs `bw unlock --raw` itself (Touch ID through the
//! desktop app, or the master password at the terminal), keeps the session in memory only and
//! runs `bw lock` when done. With no terminal (run over `pooltime ssh`, the value piped in), it
//! unlocks only through Touch ID, never asking for a password. It is what a move that found
//! keys of the checkout's env files missing from Deploy asks the owner to run on the source
//! machine (`--env`), and what a session runs on the owner's laptop through the tunnel to add a key the owner said yes to.
//!
//! A key is a Login whose password is its value; a value too long for a password
//! ([`PASSWORD_MAX`]) is a Secure Note marked as a key ([`KEY_NOTE_FIELD`]), and one too long for
//! that ([`NOTE_MAX`]) is refused before Bitwarden is unlocked.
//!
//! Values go to `bw` only on its stdin (base64 JSON, as `bw encode` makes), never on argv; what
//! `bw` prints back (the new item, value included) is never shown. An item already in the
//! collection under the same name is left as it is; when its value differs from the one given,
//! that is said, by name only (the two are compared by hash, in memory), and `add` fails once the
//! rest is added.

use std::collections::BTreeMap;
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::json;

use super::bw::{Item, NoValue, CHECKBOX_FIELD, LOGIN, SECURE_NOTE, VALUE_FIELDS};
use super::{
    envfile, file_item_name, valid_name, Secret, FILE_ITEM_MAX, FILE_PREFIX, KEY_NOTE_FIELD,
};

/// The length of `plain` bytes as Bitwarden sends them for an organization's item
/// (AES-256-CBC with HMAC-SHA256): `2.<IV>|<ciphertext>|<MAC>`, each part in padded base64, the
/// ciphertext padded to the next 16 bytes (a whole block more when it ends on one).
const fn encrypted_len(plain: usize) -> usize {
    const fn base64_len(bytes: usize) -> usize {
        bytes.div_ceil(3) * 4
    }
    let ciphertext = (plain / 16 + 1) * 16;
    "2.".len() + base64_len(16) + 1 + base64_len(ciphertext) + 1 + base64_len(32)
}

/// The most bytes whose encrypted form is at most `max` characters.
const fn longest_plain(max: usize) -> usize {
    let mut plain = 0;
    while encrypted_len(plain + 1) <= max {
        plain += 1;
    }
    plain
}

/// The longest value, in bytes, a Login's password holds: Bitwarden's server takes 5,000
/// encrypted characters (`EncryptedStringLength` on `CipherLoginModel.Password`; a custom
/// field's value has the same limit).
pub(crate) const PASSWORD_MAX: usize = longest_plain(5_000);

/// The longest value, in bytes, a Secure Note holds: 10,000 encrypted characters
/// (`EncryptedStringLength` on `CipherRequestModel.Notes`).
pub(crate) const NOTE_MAX: usize = longest_plain(10_000);

/// The most of `bw`'s complaint shown, and of what Bitwarden's server says was wrong.
const COMPLAINT_MAX: usize = 200;
const VALIDATION_MAX: usize = 500;

/// The shortest unbroken run of characters masked in `bw`'s complaint ([`mask_runs`]).
const RUN_MAX: usize = 40;

/// How long one `bw` step may take.
const STEP_TIMEOUT: Duration = Duration::from_secs(120);

/// How long `bw unlock` may take: the owner touches the sensor or types the master password.
const UNLOCK_TIMEOUT: Duration = Duration::from_secs(300);

/// How long `bw unlock` with nobody at a terminal may wait for Touch ID: the owner said yes just
/// before, so is there to touch the sensor. Well under the 2 minutes Claude Code gives a command
/// by default, so the session hears why rather than having its command killed.
const BIOMETRIC_TIMEOUT: Duration = Duration::from_secs(60);

/// What `bw unlock` asks when its biometric unlock isn't there or failed (on stderr).
const PASSWORD_PROMPT: &str = "Master password";

/// What to do when `bw` says it is locked (a stale `BW_SESSION`).
pub const UNLOCK_FIRST: &str = "your Bitwarden is locked: unset BW_SESSION and run this again; \
     pooltime secrets add unlocks it itself (Touch ID or your master password) and locks it \
     when done";

/// What to add.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Spec {
    /// Keys whose values are typed in, in order.
    pub typed: Vec<String>,
    /// Env files (as given, and where they are) and the names to take from each.
    pub env: Vec<(String, PathBuf, Vec<String>)>,
    /// Files (as given, and where they are).
    pub files: Vec<(String, PathBuf)>,
}

/// `FILE:NAME,NAME` (the last `:` splits) into the file and its names.
pub fn parse_env_arg(arg: &str) -> Result<(String, Vec<String>)> {
    let (file, names) = arg
        .rsplit_once(':')
        .ok_or_else(|| anyhow!("--env takes FILE:NAME,NAME…, not {arg:?}"))?;
    let names: Vec<String> = names
        .split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .collect();
    if file.is_empty() || names.is_empty() {
        bail!("--env takes FILE:NAME,NAME…, not {arg:?}");
    }
    if let Some(bad) = names.iter().find(|n| !valid_name(n)) {
        bail!("{bad:?} is not a variable name");
    }
    Ok((file.to_owned(), names))
}

/// `p` with a leading `~/` (or `$HOME/`) as `home`.
pub fn expand(p: &str, home: &Path) -> PathBuf {
    for pre in ["~/", "$HOME/", "${HOME}/"] {
        if let Some(rest) = p.strip_prefix(pre) {
            return home.join(rest);
        }
    }
    PathBuf::from(p)
}

#[derive(Deserialize)]
struct Collection {
    id: String,
    name: String,
    #[serde(default, rename = "organizationId")]
    organization_id: Option<String>,
}

/// A value's hashes, by which values are compared, in memory only: as it is, and without the spaces
/// and line endings at its ends.
#[derive(PartialEq, Eq)]
struct Hashes {
    whole: Vec<u8>,
    trimmed: Vec<u8>,
}

impl Hashes {
    fn of(s: &str) -> Hashes {
        use sha2::{Digest, Sha256};
        let hash = |s: &str| Sha256::digest(s.as_bytes()).to_vec();
        Hashes {
            whole: hash(s),
            trimmed: hash(s.trim()),
        }
    }
}

struct Out {
    ok: bool,
    stdout: String,
    stderr: String,
}

/// The owner's `bw`.
pub struct OwnerBw {
    pub bw: PathBuf,
    pub session: Secret,
    /// pooltime's private `bw` state folder: never pointed at.
    pub private_state: PathBuf,
    /// The session is the owner's `BW_SESSION`, not one `add` unlocked itself.
    pub given: bool,
    /// Where each `bw` step is told to the [`LockWatchdog`], when there is one.
    pub steps: Steps,
}

/// The [`LockWatchdog`]'s pipe: each `bw` step's pid as it starts (`+PID`) and once it has ended
/// (`-PID`), so a watchdog that takes over knows which steps may still be running.
#[derive(Default)]
pub struct Steps(std::sync::Mutex<Option<std::process::ChildStdin>>);

impl Steps {
    fn say(&self, line: String) {
        let mut pipe = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = pipe.as_mut() {
            let _ = p.write_all(line.as_bytes());
        }
    }

    /// Closes the pipe: the watchdog takes over, as it would if this process died.
    fn close(&self) {
        drop(self.0.lock().unwrap_or_else(|e| e.into_inner()).take());
    }
}

/// The owner's `bw` with its own data folder (never pooltime's private one) and no `BW_*` from
/// this environment.
fn owner_cmd(bw: &Path, private_state: &Path) -> Result<Command> {
    let mut cmd = Command::new(bw);
    owner_env(&mut cmd, private_state)?;
    Ok(cmd)
}

/// [`owner_cmd`]'s environment for `cmd`.
fn owner_env(cmd: &mut Command, private_state: &Path) -> Result<()> {
    for (k, _) in std::env::vars_os() {
        let ks = k.to_string_lossy();
        if ks.starts_with("BW_") || ks == super::bw::PASSWORD_ENV {
            cmd.env_remove(&k);
        }
    }
    if std::env::var_os("BITWARDENCLI_APPDATA_DIR")
        .is_some_and(|d| same_dir(Path::new(&d), private_state))
    {
        bail!(
            "BITWARDENCLI_APPDATA_DIR points at pooltime's own Bitwarden folder: unset it, so \
             your own bw is used"
        );
    }
    Ok(())
}

/// What `add` says when, with nobody at a terminal, Bitwarden on `machine` didn't unlock with
/// Touch ID: it never asks for the master password then.
pub fn no_biometric(machine: &str) -> String {
    format!(
        "Bitwarden on {machine} did not unlock with Touch ID (with no terminal, pooltime secrets \
         add unlocks only through the Bitwarden desktop app's biometric unlock, never with a \
         password): unlock Bitwarden on {machine} or run this at its terminal; nothing added"
    )
}

/// How `add` gets at the owner's Bitwarden.
pub enum Access {
    /// The owner's `BW_SESSION`: used as it is, never locked.
    Session(Secret),
    /// `bw unlock` here, with the master password asked on this input; locked when done.
    Unlock(Stdio),
    /// Nobody at a terminal (over `pooltime ssh`): `bw unlock` with nothing on its stdin, which
    /// only Bitwarden's biometric unlock (Touch ID through the desktop app) can answer; locked
    /// when done.
    Biometric,
}

/// Whether stdin and stderr are terminals.
#[derive(Clone, Copy, Debug)]
pub struct Terminal {
    pub stdin: bool,
    pub stderr: bool,
}

/// [`Access::Session`] with `session`; else [`Access::Unlock`] when someone is at a terminal:
/// stdin is one, or (values piped in) stderr is one and `open_tty` opens it. Otherwise
/// [`Access::Biometric`].
pub fn access(
    session: Option<Secret>,
    term: Terminal,
    open_tty: impl FnOnce() -> std::io::Result<std::fs::File>,
) -> Result<Access> {
    if let Some(s) = session {
        return Ok(Access::Session(s));
    }
    if term.stdin {
        return Ok(Access::Unlock(Stdio::inherit()));
    }
    if term.stderr {
        if let Ok(tty) = open_tty() {
            return Ok(Access::Unlock(Stdio::from(tty)));
        }
    }
    Ok(Access::Biometric)
}

/// How to get at Bitwarden ([`access`], checked first, so nothing is asked when it can't be
/// had), then every value ([`entries`]): all read before `bw unlock` starts, so the values on
/// stdin never reach it.
pub fn prepare(
    spec: &Spec,
    home: &Path,
    session: Option<Secret>,
    term: Terminal,
    open_tty: impl FnOnce() -> std::io::Result<std::fs::File>,
    values: Values,
) -> Result<(Access, Vec<Entry>)> {
    let access = access(session, term, open_tty)?;
    Ok((access, entries(spec, home, values)?))
}

/// `bw unlock --raw` on the owner's own `bw`: Touch ID through the desktop app, or the master
/// password asked on `tty` (bw asks on stderr, which is the terminal's). The session key it
/// prints is kept in memory only.
pub fn unlock(bw: &Path, private_state: &Path, tty: Stdio) -> Result<Secret> {
    const HOW: &str = "log in with bw login if you never have, or unlock it yourself (export \
         BW_SESSION=\"$(bw unlock --raw)\") and run this again";
    let mut cmd = owner_cmd(bw, private_state)?;
    cmd.args(["unlock", "--raw"])
        .stdin(tty)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let mut child = crate::util::spawn_retrying(&mut cmd).context("run bw unlock")?;
    let mut pipe = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(p) = pipe.as_mut() {
            let _ = p.read_to_end(&mut b);
        }
        b
    });
    let status =
        crate::util::wait_with_deadline(&mut child, UNLOCK_TIMEOUT, Duration::from_millis(50))
            .context("wait for bw unlock")?;
    let key = Secret::new(
        String::from_utf8_lossy(&reader.join().unwrap_or_default())
            .trim()
            .to_owned(),
    );
    match status {
        None => bail!(
            "bw unlock did not finish within {}s",
            UNLOCK_TIMEOUT.as_secs()
        ),
        Some(s) if !s.success() => bail!("bw unlock failed (bw says why above): {HOW}"),
        Some(_) => {}
    }
    let k = key.expose();
    if k.is_empty() || k.chars().any(char::is_whitespace) {
        bail!("bw unlock ended without giving pooltime a session to use: {HOW}");
    }
    Ok(key)
}

/// `bw unlock --raw` on the owner's own `bw` with nobody at a terminal: only Bitwarden's
/// biometric unlock (Touch ID through the desktop app) can answer it. Its stdin is null, so a
/// password prompt can never read anything (the values were read before, and never reach it);
/// the moment it asks for the master password instead (no biometric unlock there, or it
/// failed), it is stopped, and so is an unanswered Touch ID prompt after [`BIOMETRIC_TIMEOUT`].
/// `BW_NOINTERACTION` stays unset: with it, `bw unlock` skips the desktop app's unlock. What bw
/// says otherwise ("Unlocking with biometrics...") is passed on to stderr.
pub fn unlock_biometric(bw: &Path, private_state: &Path, machine: &str) -> Result<Secret> {
    unlock_biometric_within(bw, private_state, machine, BIOMETRIC_TIMEOUT)
}

fn unlock_biometric_within(
    bw: &Path,
    private_state: &Path,
    machine: &str,
    timeout: Duration,
) -> Result<Secret> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    let failed = || anyhow!(no_biometric(machine));
    let mut cmd = owner_cmd(bw, private_state)?;
    cmd.args(["unlock", "--raw"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = crate::util::spawn_retrying(&mut cmd).context("run bw unlock")?;
    let mut pipe = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(p) = pipe.as_mut() {
            let _ = p.read_to_end(&mut b);
        }
        b
    });
    let asked = Arc::new(AtomicBool::new(false));
    let err = child.stderr.take();
    let seen = asked.clone();
    let watcher = std::thread::spawn(move || {
        let Some(mut err) = err else { return };
        let (mut buf, mut pending) = ([0u8; 512], Vec::new());
        while let Ok(n @ 1..) = err.read(&mut buf) {
            pending.extend_from_slice(&buf[..n]);
            let asks = |b: &[u8]| String::from_utf8_lossy(b).contains(PASSWORD_PROMPT);
            while let Some(at) = pending.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = pending.drain(..=at).collect();
                if asks(&line) {
                    seen.store(true, Ordering::SeqCst);
                    return;
                }
                let _ = std::io::stderr().write_all(&line);
            }
            // A prompt has no line ending: look at the rest too.
            if asks(&pending) {
                seen.store(true, Ordering::SeqCst);
                return;
            }
        }
        let _ = std::io::stderr().write_all(&pending);
    });
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        if let Some(s) = child.try_wait().context("wait for bw unlock")? {
            break Some(s);
        }
        if asked.load(Ordering::SeqCst) || std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let key = Secret::new(
        String::from_utf8_lossy(&reader.join().unwrap_or_default())
            .trim()
            .to_owned(),
    );
    let _ = watcher.join();
    if asked.load(Ordering::SeqCst) {
        return Err(failed());
    }
    match status {
        None => bail!(
            "nobody approved Touch ID on {machine} within {}s: {}",
            timeout.as_secs(),
            no_biometric(machine)
        ),
        Some(s) if !s.success() => return Err(failed()),
        Some(_) => {}
    }
    let k = key.expose();
    if k.is_empty() || k.chars().any(char::is_whitespace) {
        return Err(failed());
    }
    Ok(key)
}

/// `SIGINT` ignored in this process, the previous action restored on drop: a Ctrl-C can't stop
/// `add` between unlocking and locking again. (`bw` is a Node script, and Node resets SIGINT to
/// the default, so the `bw` steps meanwhile run in their own process group instead, out of the
/// terminal's reach: see [`OwnerBw::run`].) Holds `run`'s lock on the process-wide signal
/// actions meanwhile.
struct NoInterrupt {
    old: Option<libc::sigaction>,
    _held: std::sync::MutexGuard<'static, ()>,
}

impl NoInterrupt {
    fn install() -> NoInterrupt {
        let held = super::run::RUNNING
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // SAFETY: SIG_IGN runs no code; `old` receives the previous action, restored on drop.
        let old = unsafe {
            let mut new: libc::sigaction = std::mem::zeroed();
            new.sa_sigaction = libc::SIG_IGN;
            libc::sigemptyset(&mut new.sa_mask);
            let mut old: libc::sigaction = std::mem::zeroed();
            (libc::sigaction(libc::SIGINT, &new, &mut old) == 0).then_some(old)
        };
        NoInterrupt { old, _held: held }
    }
}

impl Drop for NoInterrupt {
    fn drop(&mut self) {
        if let Some(old) = self.old.take() {
            // SAFETY: restores the action `install` replaced.
            unsafe {
                libc::sigaction(libc::SIGINT, &old, std::ptr::null_mut());
            }
        }
    }
}

/// Runs `bw lock` on drop unless taken first: the vault `add` unlocked is locked again even
/// when it panics.
struct LockOnDrop<'a>(Option<&'a OwnerBw>);

impl Drop for LockOnDrop<'_> {
    fn drop(&mut self) {
        if let Some(o) = self.0.take() {
            let _ = o.step(&["lock"], None, &[]);
        }
    }
}

/// A `bw lock` waiting in a process group of its own for this process to end: it takes over
/// when this process dies before its own lock (a dropped `pooltime ssh` channel hangs up, then
/// kills, the whole group the command runs in). It first waits for every `bw` step still running
/// ([`Steps`]: they run in groups of their own, so they outlive this process) to end, for up to
/// [`STEPS_WAIT`], then kills what is left, runs `bw lock`, and checks with `bw status` that the
/// vault is locked (locking once more if not). Stopped on drop, once this process's own lock
/// has run. Best effort: none when it can't be started.
struct LockWatchdog(Option<std::process::Child>);

/// How long the watchdog waits for `bw` steps still running before it kills them, in tenths of
/// a second.
const STEPS_WAIT: u32 = 300;

/// The watchdog: the session key read from the pipe and put in the environment only for `bw lock`
/// and `bw status`, never in an argv or a long-lived process's environment. Then `+PID` and
/// `-PID` lines ([`Steps`]) until this process's end of the pipe closes (on its exit, or its
/// death). `$0` is `bw`, `$1` the wait in tenths of a second. Plain POSIX sh: `/bin/sh` is
/// dash on Debian and Ubuntu, whose `kill` takes no `--` and no `-s` before a process group.
const WATCHDOG: &str = r#"IFS= read -r s
p=' '
while IFS= read -r l; do
  case $l in
    +*) p="$p${l#+} " ;;
    -*) x=${l#-}; case $p in *" $x "*) p="${p%% $x *} ${p#* $x }" ;; esac ;;
  esac
done
n=0
for x in $p; do
  while kill -0 "-$x" 2>/dev/null; do
    if [ "$n" -ge "$1" ]; then kill -9 "-$x" 2>/dev/null; break; fi
    sleep 0.1; n=$((n+1))
  done
done
export BW_SESSION="$s"
"$0" lock >/dev/null 2>&1
"$0" status 2>/dev/null | grep -q '"status":"locked"' || "$0" lock >/dev/null 2>&1
"#;

impl LockWatchdog {
    fn start(owner: &OwnerBw) -> Option<LockWatchdog> {
        Self::start_waiting(owner, STEPS_WAIT)
    }

    fn start_waiting(owner: &OwnerBw, tenths: u32) -> Option<LockWatchdog> {
        Self::start_in(owner, tenths, Path::new("/bin/sh"))
    }

    fn start_in(owner: &OwnerBw, tenths: u32, sh: &Path) -> Option<LockWatchdog> {
        use std::os::unix::process::CommandExt;
        let mut cmd = Command::new(sh);
        owner_env(&mut cmd, &owner.private_state).ok()?;
        cmd.args(["-c", WATCHDOG])
            .arg(&owner.bw)
            .arg(tenths.to_string())
            .env("BW_NOINTERACTION", "true")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        let mut child = crate::util::spawn_retrying(&mut cmd).ok()?;
        let mut pipe = child.stdin.take();
        let key = format!("{}\n", owner.session.expose());
        let fed = pipe
            .as_mut()
            .is_some_and(|p| p.write_all(key.as_bytes()).is_ok());
        let dog = LockWatchdog(Some(child));
        // Not fed: stopped (on drop) before it could lock without the key.
        fed.then(|| {
            *owner.steps.0.lock().unwrap_or_else(|e| e.into_inner()) = pipe;
            dog
        })
    }

    /// Let it lock now, as it would if this process died: when this process's own lock failed.
    /// Waited for on a thread of its own, which this process need not outlive.
    fn lock_now(mut self, owner: &OwnerBw) {
        if let Some(mut child) = self.0.take() {
            owner.steps.close();
            std::thread::spawn(move || child.wait());
        }
    }
}

impl Drop for LockWatchdog {
    fn drop(&mut self) {
        // Stopped while its pipe is still open (closed when the owner goes, after), so it never
        // locks.
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Runs `f` with the owner's `bw`: with the owner's session as it is, or unlocked here by
/// [`unlock`] and locked again afterwards, whether `f` worked, failed or panicked (a Ctrl-C
/// meanwhile stops neither this process nor its `bw` steps), or this process was killed (by
/// [`LockWatchdog`]).
pub fn with_owner<T>(
    bw: PathBuf,
    private_state: PathBuf,
    access: Access,
    out: &mut dyn Write,
    f: impl FnOnce(&OwnerBw, &mut dyn Write) -> Result<T>,
) -> Result<T> {
    let (session, given) = match access {
        Access::Session(s) => (s, true),
        Access::Unlock(tty) => (unlock(&bw, &private_state, tty)?, false),
        Access::Biometric => {
            let machine = crate::plugins::source::local::short_hostname();
            (unlock_biometric(&bw, &private_state, &machine)?, false)
        }
    };
    let owner = OwnerBw {
        bw,
        session,
        private_state,
        given,
        steps: Steps::default(),
    };
    // Declared first, so dropped last: SIGINT stays ignored until the lock is done.
    let _quiet = (!given).then(NoInterrupt::install);
    // Before `lock`, so stopped only after it ran.
    let mut watchdog = if given {
        None
    } else {
        LockWatchdog::start(&owner)
    };
    let mut lock = LockOnDrop((!given).then_some(&owner));
    let r = f(&owner, out);
    if let Some(o) = lock.0.take() {
        // What is said here never hides `r`.
        let _ = match o.step(&["lock"], None, &[]) {
            Ok(_) => writeln!(out, "locked your Bitwarden again"),
            Err(e) => {
                // One more try, which this process doesn't wait for.
                if let Some(w) = watchdog.take() {
                    w.lock_now(o);
                }
                writeln!(out, "{e:#}; run bw lock yourself")
            }
        };
    }
    r
}

impl OwnerBw {
    fn run(&self, args: &[&str], stdin: Option<&[u8]>) -> Result<Out> {
        let mut cmd = owner_cmd(&self.bw, &self.private_state)?;
        cmd.args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd.env("BW_SESSION", self.session.expose())
            .env("BW_NOINTERACTION", "true");
        if !self.given {
            // After `add`'s own unlock: in a process group of its own, so a Ctrl-C at the
            // terminal (sent to the foreground group) can't kill a step before the lock. It
            // never reads the terminal (stdin is piped or null); `bw unlock` stays in the
            // foreground group to ask for the password.
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let step = args.iter().take(2).copied().collect::<Vec<_>>().join(" ");
        let mut child =
            crate::util::spawn_retrying(&mut cmd).with_context(|| format!("run bw {step}"))?;
        let pid = child.id();
        self.steps.say(format!("+{pid}\n"));
        let feed = stdin.map(|b| b.to_vec());
        let mut pipe = child.stdin.take();
        let writer = std::thread::spawn(move || {
            if let (Some(p), Some(b)) = (pipe.as_mut(), feed) {
                let _ = p.write_all(&b);
            }
            drop(pipe);
        });
        let drain = |r: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut b = Vec::new();
                if let Some(mut r) = r {
                    let _ = r.read_to_end(&mut b);
                }
                String::from_utf8_lossy(&b).into_owned()
            })
        };
        let out = drain(child.stdout.take().map(|r| Box::new(r) as _));
        let err = drain(child.stderr.take().map(|r| Box::new(r) as _));
        let status =
            crate::util::wait_with_deadline(&mut child, STEP_TIMEOUT, Duration::from_millis(20));
        // Ended, or no longer followed: either way not the watchdog's to wait for.
        self.steps.say(format!("-{pid}\n"));
        let status = status.with_context(|| format!("wait for bw {step}"))?;
        let _ = writer.join();
        let stdout = out.join().unwrap_or_default();
        let stderr = err.join().unwrap_or_default();
        let Some(status) = status else {
            bail!(
                "bw {step} did not finish within {}s",
                STEP_TIMEOUT.as_secs()
            );
        };
        Ok(Out {
            ok: status.success(),
            stdout,
            stderr,
        })
    }

    /// Runs a step that must succeed; its stdout. `known` values are taken out of `bw`'s
    /// complaint.
    fn step(&self, args: &[&str], stdin: Option<&[u8]>, known: &[&str]) -> Result<String> {
        let out = self.run(args, stdin)?;
        if out.ok {
            return Ok(out.stdout);
        }
        let secrets: Vec<&str> = known
            .iter()
            .copied()
            .chain([self.session.expose()])
            .filter(|v| !v.is_empty())
            .collect();
        let line = complaint(&out.stderr, &secrets);
        let step = args.iter().take(2).copied().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            bail!("bw {step} failed");
        }
        if line.to_ascii_lowercase().contains("locked") {
            if self.given {
                bail!("bw {step} failed ({line}): {UNLOCK_FIRST}");
            }
            bail!(
                "bw {step} failed ({line}): your Bitwarden locked again while adding; run this \
                 again"
            );
        }
        bail!("bw {step} failed ({line})")
    }
}

/// `text` with every run of [`RUN_MAX`] or more characters without white space masked: a value in
/// an encoding not looked for, or a piece of one. Of a run, the names of the fields Bitwarden's
/// server complains of (`"Cipher.Fields[0].Value":`) stay: JSON without spaces is one run. Done
/// before anything is cut, so a cut never leaves a shorter piece.
fn mask_runs(text: &str) -> String {
    // `Cipher.Fields[0].Value`: words, each perhaps with an index.
    let field = |s: &str| {
        s.len() < RUN_MAX
            && s.split('.').all(|part| {
                let word = part.trim_start_matches(|c: char| c.is_ascii_alphabetic());
                let index = word.strip_prefix('[').and_then(|w| w.strip_suffix(']'));
                word.len() < part.len()
                    && (word.is_empty()
                        || index.is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit())))
            })
    };
    text.split_inclusive(char::is_whitespace)
        .map(|part| {
            let run = part.trim_end();
            if run.chars().count() < RUN_MAX {
                return part.to_owned();
            }
            let mut out = String::from("***");
            let quoted: Vec<&str> = run.split('"').collect();
            for w in quoted[1..].windows(2) {
                if w[1].starts_with(':') && field(w[0]) {
                    out.push_str(&format!("\"{}\":***", w[0]));
                }
            }
            out + &part[run.len()..]
        })
        .collect()
}

/// The shortest piece of a value [`mask_pieces`] looks for.
const PIECE_MIN: usize = 10;

/// `text` with every piece of `secret` of [`PIECE_MIN`] characters or more masked, wherever it is
/// broken by white space (an answer that wraps it).
fn mask_pieces(text: &str, secret: &str) -> String {
    let solid: Vec<char> = secret.chars().filter(|c| !c.is_whitespace()).collect();
    let pieces: std::collections::HashSet<&[char]> = solid.windows(PIECE_MIN).collect();
    let (at, shown): (Vec<usize>, Vec<char>) = text
        .char_indices()
        .filter(|(_, c)| !c.is_whitespace())
        .unzip();
    let mut out = String::new();
    // Up to where `text` is copied, and the piece being read, by its first and last byte.
    let (mut done, mut piece): (usize, Option<(usize, usize)>) = (0, None);
    for (i, w) in shown.windows(PIECE_MIN).enumerate() {
        if !pieces.contains(w) {
            continue;
        }
        let last = i + PIECE_MIN - 1;
        let end = at[last] + shown[last].len_utf8();
        piece = Some(match piece {
            Some((from, to)) if at[i] < to => (from, end),
            Some((from, to)) => {
                out += &text[done..from];
                out += "***";
                done = to;
                (at[i], end)
            }
            None => (at[i], end),
        });
    }
    if let Some((from, to)) = piece {
        out += &text[done..from];
        out += "***";
        done = to;
    }
    out + &text[done..]
}

/// `text` without the values `secrets` (as they are, and as JSON has them) and pieces of them
/// ([`mask_pieces`]), credential shapes and unbroken runs ([`mask_runs`]).
fn clean(text: &str, secrets: &[&str]) -> String {
    let mut text = text.to_owned();
    for v in secrets {
        let json = json!(v).to_string();
        text = text.replace(&json[1..json.len() - 1], "<redacted>");
        text = text.replace(v, "<redacted>");
        text = mask_pieces(&text, v);
    }
    mask_runs(&crate::redact::redact(&text, "***"))
}

/// The answer of Bitwarden's server to a request it refuses.
struct Refusal {
    message: String,
    /// The fields it complains of, and what is wrong with each.
    errors: BTreeMap<String, Vec<String>>,
}

impl Refusal {
    /// The refusal the JSON object `answer` is: its message and fields are its own or, as sign-in
    /// answers, its `ErrorModel`'s, each name with a small or a capital first letter. `None`: it
    /// says neither.
    fn of(answer: &serde_json::Value) -> Option<Refusal> {
        use serde_json::Value;
        // The first of the two that says something.
        let get = |v: &Value, small: &str, capital: &str| {
            [small, capital]
                .iter()
                .filter_map(|n| v.get(n))
                .find(|x| !x.is_null() && x.as_str() != Some(""))
                .cloned()
                .unwrap_or_default()
        };
        // One reason, or a list of them.
        let reasons = |v: &Value| -> Vec<String> {
            let one = std::slice::from_ref(v);
            let list = v.as_array().map_or(one, Vec::as_slice);
            list.iter()
                .filter_map(|r| r.as_str().map(str::to_owned))
                .collect()
        };
        let said = |v: &Value| {
            let mut message = get(v, "message", "Message")
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let mut errors = BTreeMap::new();
            match get(v, "validationErrors", "ValidationErrors") {
                Value::Object(fields) => {
                    for (field, why) in &fields {
                        let why = reasons(why);
                        if !why.is_empty() {
                            errors.insert(field.clone(), why);
                        }
                    }
                }
                // Without the fields' names.
                other => {
                    let why = reasons(&other);
                    if !why.is_empty() {
                        message = why.join(" ");
                    }
                }
            }
            let says = !message.trim().is_empty() || !errors.is_empty();
            says.then_some(Refusal { message, errors })
        };
        said(answer).or_else(|| said(&get(answer, "errorModel", "ErrorModel")))
    }
}

/// What of `text` (`bw`'s stderr) is shown, without `secrets` ([`clean`]): its first line, cut
/// short; when it holds a [`Refusal`], what that says instead of the JSON, whose useful part
/// comes late.
fn complaint(text: &str, secrets: &[&str]) -> String {
    let cut = |s: &str, max: usize| s.chars().take(max).collect::<String>();
    let refusal = text.find('{').and_then(|at| {
        // The one JSON value there; what follows it isn't read.
        let mut json = serde_json::Deserializer::from_str(&text[at..]).into_iter();
        let answer: serde_json::Value = json.next()?.ok()?;
        Some((text[..at].trim(), Refusal::of(&answer)?))
    });
    if let Some((before, refusal)) = refusal {
        let errors: Vec<String> = refusal
            .errors
            .iter()
            .map(|(field, why)| {
                let why = clean(&why.join(" "), secrets);
                format!("{}: {why}", clean(field, secrets))
            })
            .collect();
        let why = if errors.is_empty() {
            clean(&refusal.message, secrets)
        } else {
            errors.join("; ")
        };
        let before = cut(&clean(before, secrets), COMPLAINT_MAX);
        return format!("{before} {}", cut(&why, VALIDATION_MAX))
            .trim()
            .to_owned();
    }
    let text = clean(text, secrets);
    let first = text.lines().map(str::trim).find(|l| !l.is_empty());
    cut(first.unwrap_or(""), COMPLAINT_MAX)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let c = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    c(a) == c(b)
}

/// One thing to put in the collection.
pub struct Entry {
    /// The item's name: a variable, or [`file_item_name`].
    name: String,
    /// What the owner is told it is.
    shown: String,
    /// A Login's password, or a Secure Note's notes: a value over [`PASSWORD_MAX`], or a file's
    /// bytes in base64.
    value: Secret,
    file: bool,
}

/// Where the typed keys' values come from.
pub enum Values<'a> {
    /// Asked one by one (`NAME: `, not echoed).
    Prompt(&'a mut dyn FnMut(&str) -> std::io::Result<String>),
    /// One line per name, in order (stdin when it is not a terminal).
    Lines(&'a mut dyn BufRead),
}

/// The typed names are variable names, and no name is given twice (typed or from an env file).
fn check_names(spec: &Spec) -> Result<()> {
    if let Some(bad) = spec.typed.iter().find(|n| !valid_name(n)) {
        bail!("{bad:?} is not a variable name");
    }
    let mut seen = BTreeMap::new();
    let all = spec.env.iter().flat_map(|(_, _, ns)| ns).chain(&spec.typed);
    for n in all {
        if seen.insert(n.as_str(), ()).is_some() {
            bail!("{n} is given twice");
        }
    }
    Ok(())
}

/// A typed value with only its line ending taken off; never empty.
fn typed_value(name: &str, raw: String) -> Result<Secret> {
    let raw = Secret::new(raw);
    let v = raw.expose();
    let v = v.strip_suffix('\n').unwrap_or(v);
    let v = v.strip_suffix('\r').unwrap_or(v);
    if v.is_empty() {
        bail!("no value given for {name}: nothing added");
    }
    Ok(Secret::new(v))
}

/// The typed keys' values, from `values`, in `names`' order.
fn read_typed(names: &[String], values: Values) -> Result<Vec<(String, Secret)>> {
    let mut got = Vec::with_capacity(names.len());
    match values {
        Values::Prompt(ask) => {
            for n in names {
                let raw = ask(n).map_err(|e| anyhow!("can't read {n}: {}", e.kind()))?;
                got.push((n.clone(), typed_value(n, raw)?));
            }
        }
        Values::Lines(r) => {
            for n in names {
                let mut buf = String::new();
                let read = r.read_line(&mut buf);
                let buf = Secret::new(buf);
                if read.map_err(|e| anyhow!("can't read {n} from stdin: {}", e.kind()))? == 0 {
                    bail!(
                        "stdin has no line for {n}: give one value per name, one per line, in \
                         order; nothing added"
                    );
                }
                got.push((n.clone(), typed_value(n, buf.expose().to_owned())?));
            }
            let mut rest = Vec::new();
            r.read_to_end(&mut rest)
                .map_err(|e| anyhow!("can't read stdin: {}", e.kind()))?;
            let rest = Secret::new(String::from_utf8_lossy(&rest).into_owned());
            if !rest.expose().trim().is_empty() {
                bail!(
                    "stdin has more lines than the {} name(s) given: one value per name, in \
                     order; nothing added",
                    names.len()
                );
            }
        }
    }
    Ok(got)
}

/// Every value to add, read before anything is added: env files' keys and files first (so a
/// missing one fails before anything is asked), then the typed keys' values from `values`.
pub fn entries(spec: &Spec, home: &Path, values: Values) -> Result<Vec<Entry>> {
    if spec.typed.is_empty() && spec.env.is_empty() && spec.files.is_empty() {
        bail!("nothing to add: give NAME…, --env FILE:NAME,… or --file PATH");
    }
    check_names(spec)?;
    let mut entries = Vec::new();
    for (shown, path, names) in &spec.env {
        let text = std::fs::read_to_string(path)
            .map_err(|e| anyhow!("can't read {shown}: {}", e.kind()))?;
        let mut values = envfile::values(&text);
        let missing: Vec<&str> = names
            .iter()
            .filter(|n| !values.contains_key(*n))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            bail!("{shown} has no {}", missing.join(", "));
        }
        let unfinished = envfile::unfinished(&text);
        let long: Vec<&str> = names
            .iter()
            .filter(|n| unfinished.contains(*n))
            .map(String::as_str)
            .collect();
        if !long.is_empty() {
            bail!(
                "{} in {shown} goes on past one line (or its quote never closes), and only one \
                 line can be added this way: add it in Bitwarden yourself; nothing added",
                long.join(", ")
            );
        }
        for n in names {
            let value = values.remove(n).expect("checked above");
            if value.expose().is_empty() {
                bail!("{n} is empty in {shown}");
            }
            entries.push(Entry {
                name: n.clone(),
                shown: format!("{n} (from {shown})"),
                value,
                file: false,
            });
        }
    }
    for (shown, path) in &spec.files {
        let meta =
            std::fs::metadata(path).map_err(|e| anyhow!("can't read {shown}: {}", e.kind()))?;
        if !meta.is_file() {
            bail!("{shown} is not a file");
        }
        if meta.len() > FILE_ITEM_MAX {
            bail!(
                "{shown} is {} bytes, over the {FILE_ITEM_MAX} a Bitwarden item holds",
                meta.len()
            );
        }
        let bytes = std::fs::read(path).map_err(|e| anyhow!("can't read {shown}: {}", e.kind()))?;
        let canon_home = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
        let abs = path.canonicalize().unwrap_or_else(|_| path.clone());
        let rel = abs
            .strip_prefix(&canon_home)
            .or_else(|_| path.strip_prefix(home))
            .map_err(|_| anyhow!("{shown} is not in your home folder"))?
            .to_path_buf();
        entries.push(Entry {
            name: file_item_name(&rel),
            shown: format!("file ~/{}", rel.display()),
            value: Secret::new(base64::engine::general_purpose::STANDARD.encode(bytes)),
            file: true,
        });
    }
    if !spec.typed.is_empty() {
        for (name, value) in read_typed(&spec.typed, values)? {
            entries.push(Entry {
                shown: name.clone(),
                name,
                value,
                file: false,
            });
        }
    }
    if let Some((e, n)) = entries
        .iter()
        .map(|e| (e, e.value.expose().len()))
        .find(|(_, n)| *n > NOTE_MAX)
    {
        bail!(
            "{} is {n} bytes long, over the {NOTE_MAX} a Bitwarden item holds: nothing added",
            e.shown
        );
    }
    let mut seen = BTreeMap::new();
    for e in &entries {
        if seen.insert(e.name.clone(), ()).is_some() {
            bail!("{} is given twice", e.shown);
        }
    }
    Ok(entries)
}

/// Why an item no machine reads as a key isn't one, and how to make it one.
fn not_usable(why: NoValue) -> String {
    match why {
        NoValue::Unmarked => format!(
            "it is a note not marked as a key (when its text is the value, give it a checkbox \
             field named {KEY_NOTE_FIELD:?}, ticked"
        ),
        NoValue::Empty => "it is empty (put the value in it".into(),
        NoValue::LineBreak => {
            "its text has a line break inside (make it the value on one line".into()
        }
        NoValue::OtherType => "it is neither a Login nor a Secure Note (make a Login of it".into(),
    }
}

/// Adds each of `entries` the collection lacks. Says what it did, by name only. An error, once
/// the rest is added, when one was not and the collection doesn't hold the same value.
pub fn put(
    owner: &OwnerBw,
    collection: &str,
    entries: &[Entry],
    out: &mut dyn Write,
) -> Result<()> {
    owner.step(&["sync"], None, &[])?;
    let cols: Vec<Collection> =
        serde_json::from_str(owner.step(&["list", "collections"], None, &[])?.trim())
            .map_err(|_| anyhow!("bw list collections printed something unexpected"))?;
    let matching: Vec<&Collection> = cols.iter().filter(|c| c.name == collection).collect();
    let col = match matching[..] {
        [c] => c,
        [] => bail!("your Bitwarden has no collection named {collection:?}"),
        _ => bail!("more than one collection is named {collection:?}: rename one in Bitwarden"),
    };
    let org = col
        .organization_id
        .clone()
        .ok_or_else(|| anyhow!("the {collection} collection belongs to no organization"))?;
    let items: Vec<Item> = serde_json::from_str(
        owner
            .step(&["list", "items", "--collectionid", &col.id], None, &[])?
            .trim(),
    )
    .map_err(|_| anyhow!("bw list items printed something unexpected"))?;
    // Each key and file there, with the hashes of its value, as machines read them.
    let mut have: BTreeMap<&str, Hashes> = BTreeMap::new();
    // The names of items no machine reads as what they are named, and why.
    let mut unusable: BTreeMap<&str, NoValue> = BTreeMap::new();
    for i in &items {
        let own = if i.name.starts_with(FILE_PREFIX) {
            let notes = i.notes.clone();
            notes
                .filter(|n| !n.expose().trim().is_empty())
                .ok_or(NoValue::Empty)
        } else {
            i.own_value()
        };
        match own {
            Ok(v) => {
                have.entry(&i.name)
                    .or_insert_with(|| Hashes::of(v.expose()));
            }
            Err(why) => {
                unusable.entry(&i.name).or_insert(why);
            }
        }
        for f in i.fields.iter().flatten() {
            if let (true, Some(n), Some(v)) = (VALUE_FIELDS.contains(&f.kind), &f.name, &f.value) {
                have.entry(n).or_insert_with(|| Hashes::of(v.expose()));
            }
        }
    }

    let mut added = 0;
    let mut refused: Vec<&str> = Vec::new();
    for e in entries {
        if let Some(there) = have.get(e.name.as_str()) {
            let given = Hashes::of(e.value.expose());
            let spaces = there.trimmed == given.trimmed;
            // A file's base64 is the same whatever is around it; a key's value goes to a command as
            // it is, spaces and all.
            if there.whole == given.whole || (e.file && spaces) {
                writeln!(out, "{} is in {collection} already; left as it is", e.shown)?;
            } else {
                writeln!(
                    out,
                    "{} is in {collection} already, with a different value{}; left as it is \
                     (change it in Bitwarden if that one is stale)",
                    e.shown,
                    if spaces {
                        " (only the spaces or line endings at its ends differ)"
                    } else {
                        ""
                    }
                )?;
                refused.push(&e.shown);
            }
            continue;
        }
        if let Some(why) = unusable.get(e.name.as_str()) {
            writeln!(
                out,
                "{} was not added: {collection} has an item named {} that is not usable: {}, or \
                 rename it and run this again)",
                e.shown,
                e.name,
                not_usable(*why)
            )?;
            refused.push(&e.shown);
            continue;
        }
        let long = !e.file && e.value.expose().len() > PASSWORD_MAX;
        let item = if e.file || long {
            let mark = json!({"name": KEY_NOTE_FIELD, "value": "true", "type": CHECKBOX_FIELD});
            json!({
                "organizationId": org, "collectionIds": [col.id], "folderId": null,
                "type": SECURE_NOTE, "name": e.name, "notes": e.value.expose(), "favorite": false,
                "fields": if long { vec![mark] } else { vec![] }, "secureNote": {"type": 0},
                "reprompt": 0,
            })
        } else {
            json!({
                "organizationId": org, "collectionIds": [col.id], "folderId": null,
                "type": LOGIN, "name": e.name, "notes": null, "favorite": false, "fields": [],
                "login": {"uris": [], "username": null, "password": e.value.expose(), "totp": null},
                "reprompt": 0,
            })
        };
        let encoded = base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(&item)?);
        owner
            .step(
                &["create", "item"],
                Some(encoded.as_bytes()),
                &[e.value.expose(), &encoded],
            )
            .with_context(|| {
                if added == 0 {
                    format!("adding {} (nothing was added)", e.shown)
                } else {
                    format!(
                        "adding {} (the keys listed above as added are in {collection} now; run \
                         this again to add the rest, and those are left as they are)",
                        e.shown
                    )
                }
            })?;
        writeln!(out, "added {} to {collection}", e.shown)?;
        added += 1;
    }
    if added > 0 {
        owner.step(&["sync"], None, &[])?;
    }
    let left = match refused.len() {
        0 => String::new(),
        n => format!(", {n} not added"),
    };
    writeln!(
        out,
        "done: {added} added{left}. Machines read {collection} at once (move a session again if \
         one was waiting for these)."
    )?;
    if !refused.is_empty() {
        bail!(
            "not added to {collection}: {} (why is said above)",
            refused.join(", ")
        );
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A stub of the owner's `bw`: logs its argv and BW_SESSION, keeps what `create item` got
    /// on stdin, lists `collections.json` and `items.json`. `unlock` keeps what it got on stdin
    /// and its BW_NOINTERACTION; it unlocks with "Touch ID" unless `no-biometric` (it asks for
    /// the master password and waits, as bw does) or `touch-id-unanswered` (it waits).
    const STUB: &str = r#"#!/bin/sh
d="$(dirname "$0")"
{ printf 'argv:'; for a in "$@"; do printf ' %s' "$a"; done; printf ' | session=%s\n' "$BW_SESSION"; } >> "$d/log"
ps -o pgid= -p $$ | tr -d ' ' >> "$d/pgids"
case "$1 $2" in
  "sync "*) echo "Syncing complete." ;;
  "list collections") cat "$d/collections.json" ;;
  "list items") if [ -e "$d/locked" ]; then echo "Vault is locked." >&2; exit 1; fi
    if [ -e "$d/slow-step" ]; then sleep 0.3; echo "list items waiting" >> "$d/log"; sleep "$(cat "$d/slow-step")"; echo "list items ended" >> "$d/log"; fi
    cat "$d/items.json" ;;
  "status ") if [ -e "$d/vault-locked" ]; then echo '{"status":"locked"}'; else echo '{"status":"unlocked"}'; fi ;;
  "create item") n=$(ls "$d" | grep -c '^created'); if [ -e "$d/create-fails-at-$n" ]; then cat > /dev/null; if [ -s "$d/create-fails-at-$n" ]; then cat "$d/create-fails-at-$n" >&2; else echo "Something went wrong." >&2; fi; exit 1; fi; cat > "$d/created-$n"; echo '{"id":"new"}' ;;
  "unlock --raw") cat > "$d/unlock-stdin"; printf '%s' "${BW_NOINTERACTION-unset}" > "$d/unlock-nointeraction"
    if [ -e "$d/unlock-fails" ]; then echo "Invalid master password." >&2; exit 1; fi
    if [ -e "$d/no-biometric" ]; then printf '? Master password: [input is hidden] ' >&2; exec sleep 30; fi
    echo "Unlocking with biometrics..." >&2
    if [ -e "$d/touch-id-unanswered" ]; then exec sleep 30; fi
    printf 'UNLOCKED-SESSION-FAKE' ;;
  "lock "*) if [ -e "$d/lock-fails-once" ]; then rm "$d/lock-fails-once"; echo "Lock failed." >&2; exit 1; fi; : > "$d/vault-locked"; echo "Your vault is locked." ;;
  *) echo "unknown" >&2; exit 2 ;;
esac
"#;

    pub(crate) fn stub() -> (tempfile::TempDir, OwnerBw) {
        let t = tempfile::tempdir().unwrap();
        let bw = t.path().join("bw");
        std::fs::write(&bw, STUB).unwrap();
        std::fs::set_permissions(&bw, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(
            t.path().join("collections.json"),
            r#"[{"id":"c-deploy","organizationId":"o-1","name":"Deploy"}]"#,
        )
        .unwrap();
        std::fs::write(
            t.path().join("items.json"),
            r#"[{"name":"HAVE_IT","type":1,"login":{"password":"x"}}]"#,
        )
        .unwrap();
        let owner = OwnerBw {
            bw,
            session: Secret::new("OWNER-SESSION-FAKE"),
            private_state: t.path().join("private"),
            given: true,
            steps: Steps::default(),
        };
        (t, owner)
    }

    /// `entries` then `put`, as the command does.
    fn add(
        owner: &OwnerBw,
        spec: &Spec,
        home: &Path,
        values: Values,
        out: &mut dyn Write,
    ) -> Result<()> {
        let entries = entries(spec, home, values)?;
        put(owner, "Deploy", &entries, out)
    }

    fn no_input() -> std::io::Cursor<Vec<u8>> {
        std::io::Cursor::new(Vec::new())
    }

    #[test]
    fn env_arguments() {
        assert_eq!(
            parse_env_arg("~/.infra.env:A,B").unwrap(),
            (
                "~/.infra.env".to_owned(),
                vec!["A".to_owned(), "B".to_owned()]
            )
        );
        assert!(parse_env_arg("~/.infra.env").is_err());
        assert!(parse_env_arg("f:my-key").is_err());
        let home = Path::new("/home/user");
        assert_eq!(expand("~/.x", home), home.join(".x"));
        assert_eq!(expand("/abs", home), PathBuf::from("/abs"));
    }

    #[test]
    fn adds_keys_and_files_through_stdin_never_argv() {
        let (t, owner) = stub();
        let home = t.path().join("home");
        std::fs::create_dir_all(home.join(".state")).unwrap();
        std::fs::write(
            home.join(".infra.env"),
            "export A_TOKEN=VALUE-A-FAKE\nHAVE_IT=old\nUNRELATED=nope\n",
        )
        .unwrap();
        std::fs::write(home.join(".state/signing.key"), [0u8, 1, 2, 250, 255]).unwrap();
        let spec = Spec {
            typed: vec![],
            env: vec![(
                "~/.infra.env".into(),
                home.join(".infra.env"),
                vec!["A_TOKEN".into(), "HAVE_IT".into()],
            )],
            files: vec![(
                "~/.state/signing.key".into(),
                home.join(".state/signing.key"),
            )],
        };
        let mut out = Vec::new();
        let err = add(
            &owner,
            &spec,
            &home,
            Values::Lines(&mut no_input()),
            &mut out,
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "not added to Deploy: HAVE_IT (from ~/.infra.env) (why is said above)"
        );
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.contains("added A_TOKEN (from ~/.infra.env) to Deploy"),
            "{out}"
        );
        assert!(
            out.contains(
                "HAVE_IT (from ~/.infra.env) is in Deploy already, with a different value"
            ),
            "{out}"
        );
        assert!(!out.contains("old") && !out.contains("\"x\""), "{out}");
        assert!(
            out.contains("added file ~/.state/signing.key to Deploy"),
            "{out}"
        );
        assert!(!out.contains("VALUE-A-FAKE"));
        let log = std::fs::read_to_string(t.path().join("log")).unwrap();
        assert!(!log.contains("VALUE-A-FAKE"), "no value on argv: {log}");
        assert!(!log.contains("UNRELATED"));
        assert!(log.contains("session=OWNER-SESSION-FAKE"));
        assert!(!log
            .lines()
            .any(|l| l.split(" | ").next().unwrap().contains("OWNER-SESSION")));
        let created: Vec<serde_json::Value> = (0..2)
            .map(|n| {
                let b64 = std::fs::read_to_string(t.path().join(format!("created-{n}"))).unwrap();
                let raw = base64::engine::general_purpose::STANDARD
                    .decode(b64.trim())
                    .unwrap();
                serde_json::from_slice(&raw).unwrap()
            })
            .collect();
        assert_eq!(created[0]["name"], "A_TOKEN");
        assert_eq!(created[0]["login"]["password"], "VALUE-A-FAKE");
        assert_eq!(created[0]["collectionIds"][0], "c-deploy");
        assert_eq!(created[0]["organizationId"], "o-1");
        assert_eq!(created[1]["name"], "file:~/.state/signing.key");
        assert_eq!(created[1]["type"], 2);
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(created[1]["notes"].as_str().unwrap())
            .unwrap();
        assert_eq!(bytes, [0u8, 1, 2, 250, 255]);
        assert!(
            !t.path().join("created-2").exists(),
            "HAVE_IT was not added"
        );
    }

    #[test]
    fn an_env_value_past_its_line_adds_nothing() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join(".x.env"),
            "A=1\nKEY=\"first\nsecond\"\nB=2\n",
        )
        .unwrap();
        let read = |names: &str| {
            let spec = Spec {
                env: vec![(
                    "~/.x.env".into(),
                    home.path().join(".x.env"),
                    names.split(',').map(String::from).collect(),
                )],
                ..Default::default()
            };
            entries(&spec, home.path(), Values::Lines(&mut no_input()))
        };
        let err = read("A,KEY").err().expect("refused").to_string();
        assert!(
            err.starts_with("KEY in ~/.x.env goes on past one line"),
            "{err}"
        );
        assert!(!err.contains("first"), "{err}");
        assert_eq!(read("A,B").unwrap().len(), 2);
    }

    #[test]
    fn a_missing_name_adds_nothing() {
        let (t, owner) = stub();
        let home = t.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".x.env"), "A=1\n").unwrap();
        let spec = Spec {
            typed: vec![],
            env: vec![(
                "~/.x.env".into(),
                home.join(".x.env"),
                vec!["A".into(), "B".into()],
            )],
            files: vec![],
        };
        let err = add(
            &owner,
            &spec,
            &home,
            Values::Lines(&mut no_input()),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "~/.x.env has no B");
        assert!(!t.path().join("log").exists(), "bw never ran");
    }

    fn typed(names: &[&str]) -> Spec {
        Spec {
            typed: names.iter().map(|n| (*n).to_owned()).collect(),
            ..Spec::default()
        }
    }

    /// What `create item` got, decoded, in order.
    fn created(t: &Path) -> Vec<serde_json::Value> {
        (0..)
            .map_while(|n| std::fs::read_to_string(t.join(format!("created-{n}"))).ok())
            .map(|b64| {
                let raw = base64::engine::general_purpose::STANDARD
                    .decode(b64.trim())
                    .unwrap();
                serde_json::from_slice(&raw).unwrap()
            })
            .collect()
    }

    #[test]
    fn typed_names_must_be_variables_and_given_once() {
        let home = Path::new("/nonexistent-home");
        let err = |spec: &Spec| {
            entries(spec, home, Values::Lines(&mut no_input()))
                .err()
                .expect("refused")
                .to_string()
        };
        assert_eq!(
            err(&typed(&["my-key"])),
            "\"my-key\" is not a variable name"
        );
        assert_eq!(err(&typed(&["1A"])), "\"1A\" is not a variable name");
        assert_eq!(err(&typed(&["A", "A"])), "A is given twice");
        let mut both = typed(&["A"]);
        both.env
            .push(("~/.x.env".into(), home.join(".x.env"), vec!["A".into()]));
        assert_eq!(err(&both), "A is given twice");
        assert!(err(&Spec::default()).starts_with("nothing to add"));
    }

    #[test]
    fn stdin_lines_are_the_values_in_order_through_stdin_never_argv() {
        let (t, owner) = stub();
        let mut input = std::io::Cursor::new(b"VALUE-A-FAKE\r\nVALUE-B-FAKE".to_vec());
        let mut out = Vec::new();
        add(
            &owner,
            &typed(&["B_TOKEN", "A_TOKEN"]),
            t.path(),
            Values::Lines(&mut input),
            &mut out,
        )
        .unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("added B_TOKEN to Deploy"), "{out}");
        assert!(out.contains("added A_TOKEN to Deploy"), "{out}");
        assert!(!out.contains("VALUE-"), "{out}");
        let c = created(t.path());
        assert_eq!(c.len(), 2);
        assert_eq!(
            (&c[0]["name"], &c[0]["login"]["password"]),
            (&json!("B_TOKEN"), &json!("VALUE-A-FAKE"))
        );
        assert_eq!(
            (&c[1]["name"], &c[1]["login"]["password"]),
            (&json!("A_TOKEN"), &json!("VALUE-B-FAKE"))
        );
        let log = std::fs::read_to_string(t.path().join("log")).unwrap();
        assert!(!log.contains("VALUE-"), "no value on argv: {log}");
    }

    #[test]
    fn a_typed_key_already_there_is_left_as_it_is() {
        let (t, owner) = stub();
        let mut out = Vec::new();
        let mut ask = |_: &str| Ok("VALUE-NEW-FAKE".to_owned());
        let err = add(
            &owner,
            &typed(&["HAVE_IT"]),
            t.path(),
            Values::Prompt(&mut ask),
            &mut out,
        )
        .unwrap_err();
        assert!(err.to_string().starts_with("not added to Deploy: HAVE_IT"));
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.contains("HAVE_IT is in Deploy already, with a different value; left as it is"),
            "{out}"
        );
        assert!(!out.contains("VALUE-NEW-FAKE"), "{out}");
        assert!(created(t.path()).is_empty());
    }

    #[test]
    fn empty_missing_or_extra_lines_add_nothing_and_never_show_a_value() {
        let names = typed(&["A", "B", "C"]);
        for (input, want) in [
            (
                &b"VALUE-1-FAKE\n\nVALUE-3-FAKE\n"[..],
                "no value given for B",
            ),
            (
                &b"VALUE-1-FAKE\n\r\nVALUE-3-FAKE\n"[..],
                "no value given for B",
            ),
            (
                &b"VALUE-1-FAKE\nVALUE-2-FAKE\n"[..],
                "stdin has no line for C",
            ),
            (
                &b"VALUE-1-FAKE\nVALUE-2-FAKE\nVALUE-3-FAKE\nVALUE-4-FAKE\n"[..],
                "stdin has more lines than the 3 name(s) given",
            ),
        ] {
            let mut r = std::io::Cursor::new(input.to_vec());
            let err = entries(
                &names,
                Path::new("/nonexistent-home"),
                Values::Lines(&mut r),
            )
            .err()
            .expect("refused");
            let msg = format!("{err:#} {err:?}");
            assert!(msg.contains(want), "{msg}");
            assert!(!msg.contains("VALUE-"), "{msg}");
        }
        // A trailing blank line is only the end of the input.
        let mut r = std::io::Cursor::new(b"VALUE-1-FAKE\nVALUE-2-FAKE\nVALUE-3-FAKE\n\n".to_vec());
        assert_eq!(
            entries(&names, Path::new("/x"), Values::Lines(&mut r))
                .unwrap()
                .len(),
            3
        );
        let mut ask = |n: &str| {
            Ok(if n == "B" {
                String::new()
            } else {
                "VALUE-FAKE".into()
            })
        };
        let err = entries(&names, Path::new("/x"), Values::Prompt(&mut ask))
            .err()
            .expect("refused");
        assert_eq!(err.to_string(), "no value given for B: nothing added");
    }

    /// Runs `with_owner` on the stub with `session`, `f` adding one typed key.
    fn run_with_owner(
        t: &tempfile::TempDir,
        owner: &OwnerBw,
        session: Option<Secret>,
        fail: bool,
    ) -> (Result<()>, String, String) {
        let access = match session {
            Some(s) => Access::Session(s),
            None => Access::Unlock(Stdio::null()),
        };
        run_access(t, owner, access, fail)
    }

    /// Runs `with_owner` on the stub with `access`, `f` adding one typed key.
    fn run_access(
        t: &tempfile::TempDir,
        owner: &OwnerBw,
        access: Access,
        fail: bool,
    ) -> (Result<()>, String, String) {
        let mut lines = std::io::Cursor::new(b"VALUE-FAKE\n".to_vec());
        let e = entries(&typed(&["NEW_KEY"]), t.path(), Values::Lines(&mut lines)).unwrap();
        let mut out = Vec::new();
        let r = with_owner(
            owner.bw.clone(),
            owner.private_state.clone(),
            access,
            &mut out,
            |o, out| {
                put(o, "Deploy", &e, out)?;
                if fail {
                    bail!("failed after adding");
                }
                Ok(())
            },
        );
        let log = std::fs::read_to_string(t.path().join("log")).unwrap_or_default();
        (r, String::from_utf8(out).unwrap(), log)
    }

    #[test]
    fn without_bw_session_it_unlocks_then_locks_again() {
        let (t, owner) = stub();
        let (r, out, log) = run_with_owner(&t, &owner, None, false);
        r.unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines[0], "argv: unlock --raw | session=", "{log}");
        assert!(
            lines[1..]
                .iter()
                .all(|l| l.ends_with("session=UNLOCKED-SESSION-FAKE")),
            "{log}"
        );
        assert_eq!(
            *lines.last().unwrap(),
            "argv: lock | session=UNLOCKED-SESSION-FAKE"
        );
        assert!(log.contains("argv: create item"), "{log}");
        assert!(out.contains("added NEW_KEY to Deploy"), "{out}");
        assert!(out.ends_with("locked your Bitwarden again\n"), "{out}");
        assert!(!out.contains("UNLOCKED-SESSION-FAKE"), "{out}");
        // `bw unlock` in this process group (the terminal's), every later step in its own.
        let ours = pgids(&t);
        // SAFETY: getpgrp(2) can't fail.
        let here = unsafe { libc::getpgrp() }.to_string();
        assert_eq!(ours[0], here);
        assert_eq!(ours.len(), lines.len());
        assert!(ours[1..].iter().all(|g| *g != here), "{ours:?}");
    }

    /// Each stub run's process group, in order.
    fn pgids(t: &tempfile::TempDir) -> Vec<String> {
        std::fs::read_to_string(t.path().join("pgids"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn it_locks_again_even_when_adding_failed() {
        let (t, owner) = stub();
        let (r, _, log) = run_with_owner(&t, &owner, None, true);
        assert_eq!(r.unwrap_err().to_string(), "failed after adding");
        assert!(
            log.ends_with("argv: lock | session=UNLOCKED-SESSION-FAKE\n"),
            "{log}"
        );
    }

    #[test]
    fn with_bw_session_it_neither_unlocks_nor_locks() {
        let (t, owner) = stub();
        let (r, out, log) =
            run_with_owner(&t, &owner, Some(Secret::new("OWNER-SESSION-FAKE")), false);
        r.unwrap();
        assert!(
            !log.contains("unlock") && !log.contains("argv: lock"),
            "{log}"
        );
        assert!(
            log.lines()
                .all(|l| l.ends_with("session=OWNER-SESSION-FAKE")),
            "{log}"
        );
        assert!(!out.contains("locked"), "{out}");
        // SAFETY: getpgrp(2) can't fail.
        let here = unsafe { libc::getpgrp() }.to_string();
        assert!(pgids(&t).iter().all(|g| *g == here));
    }

    #[test]
    fn a_failed_unlock_adds_nothing_and_locks_nothing() {
        let (t, owner) = stub();
        std::fs::write(t.path().join("unlock-fails"), "").unwrap();
        let (r, _, log) = run_with_owner(&t, &owner, None, false);
        let err = r.unwrap_err().to_string();
        assert!(err.starts_with("bw unlock failed"), "{err}");
        assert_eq!(log, "argv: unlock --raw | session=\n");
    }

    fn no_tty() -> std::io::Result<std::fs::File> {
        Err(std::io::ErrorKind::NotFound.into())
    }

    #[test]
    fn with_no_terminal_it_unlocks_only_with_touch_id() {
        let (t, owner) = stub();
        let none = Terminal {
            stdin: false,
            stderr: false,
        };
        // No terminal to ask on (stderr not one, or /dev/tty not there): Touch ID only.
        for (term, tty_opens) in [
            (none, true),
            (
                Terminal {
                    stdin: false,
                    stderr: true,
                },
                false,
            ),
        ] {
            let open = || {
                if tty_opens {
                    std::fs::File::open("/dev/null")
                } else {
                    no_tty()
                }
            };
            assert!(matches!(access(None, term, open), Ok(Access::Biometric)));
        }
        // A BW_SESSION needs no terminal.
        let mut lines = std::io::Cursor::new(b"VALUE-FAKE\n".to_vec());
        let (a, e) = prepare(
            &typed(&["A"]),
            t.path(),
            Some(Secret::new("OWNER-SESSION-FAKE")),
            none,
            || panic!("opened the terminal"),
            Values::Lines(&mut lines),
        )
        .unwrap();
        assert!(matches!(a, Access::Session(_)));
        assert_eq!(e.len(), 1);
        // At a terminal, or with values piped in and the terminal there, it unlocks there.
        let at = |stdin, stderr| Terminal { stdin, stderr };
        assert!(matches!(
            access(None, at(true, false), || panic!("stdin is the terminal")),
            Ok(Access::Unlock(_))
        ));
        assert!(matches!(
            access(None, at(false, true), || std::fs::File::open("/dev/null")),
            Ok(Access::Unlock(_))
        ));
        // Touch ID answers: added, then locked again, the value never on unlock's stdin, and
        // BW_NOINTERACTION unset for it (with it, bw skips the desktop app's unlock).
        let (r, out, log) = run_access(&t, &owner, Access::Biometric, false);
        r.unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines[0], "argv: unlock --raw | session=", "{log}");
        assert!(log.contains("argv: create item"), "{log}");
        assert_eq!(
            *lines.last().unwrap(),
            "argv: lock | session=UNLOCKED-SESSION-FAKE"
        );
        assert!(out.contains("added NEW_KEY to Deploy"), "{out}");
        assert!(out.ends_with("locked your Bitwarden again\n"), "{out}");
        assert_eq!(read(&t, "unlock-stdin"), "");
        assert_eq!(read(&t, "unlock-nointeraction"), "unset");
        assert_eq!(created(t.path())[0]["login"]["password"], "VALUE-FAKE");
    }

    fn read(t: &tempfile::TempDir, f: &str) -> String {
        std::fs::read_to_string(t.path().join(f)).unwrap()
    }

    #[test]
    fn with_no_terminal_and_no_touch_id_it_fails_clearly_and_never_gives_a_password() {
        let (t, owner) = stub();
        std::fs::write(t.path().join("no-biometric"), "").unwrap();
        let started = std::time::Instant::now();
        let (r, out, log) = run_access(&t, &owner, Access::Biometric, false);
        let err = format!("{:#}", r.unwrap_err());
        // Stopped at the password prompt, not after the stub's 30 s wait.
        assert!(
            started.elapsed() < Duration::from_secs(25),
            "{:?}",
            started.elapsed()
        );
        let host = crate::plugins::source::local::short_hostname();
        assert_eq!(err, no_biometric(&host));
        assert!(
            err.contains(&format!(
                "unlock Bitwarden on {host} or run this at its terminal"
            )),
            "{err}"
        );
        assert!(
            !err.contains("VALUE-FAKE") && !out.contains("VALUE-FAKE"),
            "{err}"
        );
        // bw unlock got nothing on stdin, and nothing else ran: no add, no lock.
        assert_eq!(read(&t, "unlock-stdin"), "");
        assert_eq!(log, "argv: unlock --raw | session=\n");
        assert!(created(t.path()).is_empty());
        // A failed unlock says the same.
        let (t, owner) = stub();
        std::fs::write(t.path().join("unlock-fails"), "").unwrap();
        let (r, _, _) = run_access(&t, &owner, Access::Biometric, false);
        assert_eq!(format!("{:#}", r.unwrap_err()), no_biometric(&host));
    }

    #[test]
    fn a_process_killed_after_its_unlock_still_locks_again() {
        if !crate::test_support::alone(
            "secrets::add::tests::a_process_killed_after_its_unlock_still_locks_again",
        ) {
            return;
        }
        let (t, mut owner) = stub();
        owner.session = Secret::new("UNLOCKED-SESSION-FAKE");
        owner.given = false;
        let mut dog = LockWatchdog::start(&owner).expect("started");
        let child = dog.0.as_mut().unwrap();
        // In a process group of its own, out of reach of a hang-up of this one's.
        // SAFETY: getpgid(2) only reads.
        let pgid = |pid: i32| unsafe { libc::getpgid(pid) };
        assert_eq!(pgid(child.id() as i32), child.id() as i32);
        // The key is in neither its argv nor its environment.
        let ps = std::process::Command::new("ps")
            .args(["eww", "-o", "command=", "-p", &child.id().to_string()])
            .output()
            .unwrap();
        let ps = String::from_utf8_lossy(&ps.stdout);
        assert!(ps.contains("read -r s"), "{ps}");
        assert!(!ps.contains("UNLOCKED-SESSION-FAKE"), "{ps}");
        // This process dies: its end of the pipe closes, and the watchdog locks, then checks.
        owner.steps.close();
        let log = log_until(&t, "argv: status");
        assert_eq!(
            log,
            "argv: lock | session=UNLOCKED-SESSION-FAKE\n\
             argv: status | session=UNLOCKED-SESSION-FAKE\n"
        );
        assert!(t.path().join("vault-locked").exists());
        // Stopped while this process lives: it never locks.
        let (t, mut owner) = stub();
        owner.given = false;
        drop(LockWatchdog::start(&owner).expect("started"));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!t.path().join("log").exists());
    }

    /// The stub's log once it holds `want` (or after 40 s).
    fn log_until(t: &tempfile::TempDir, want: &str) -> String {
        let deadline = std::time::Instant::now() + Duration::from_secs(40);
        loop {
            let log = std::fs::read_to_string(t.path().join("log")).unwrap_or_default();
            if log.contains(want) && log.ends_with('\n') || std::time::Instant::now() > deadline {
                return log;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// `add` killed (SIGKILL, as the fleet's sshd does after its hang-up) while a slow `bw` step
    /// runs: the step, in its own process group, outlives it; the watchdog waits for it to end,
    /// then locks, and `bw status` says locked. The `add` is this test run again.
    #[test]
    fn a_bw_step_that_outlives_a_killed_add_ends_before_the_lock() {
        const CHILD: &str = "POOLTIME_TEST_ADD_KILLED_MIDWAY";
        if let Some(dir) = std::env::var_os(CHILD) {
            let dir = Path::new(&dir);
            let mut lines = std::io::Cursor::new(b"VALUE-FAKE\n".to_vec());
            let e = entries(&typed(&["NEW_KEY"]), dir, Values::Lines(&mut lines)).unwrap();
            let _ = with_owner(
                dir.join("bw"),
                dir.join("private"),
                Access::Unlock(Stdio::null()),
                &mut Vec::new(),
                |o, out| put(o, "Deploy", &e, out),
            );
            panic!("not killed while the slow step ran");
        }
        let (t, _) = stub();
        std::fs::write(t.path().join("slow-step"), "3").unwrap();
        let mut add = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "secrets::add::tests::a_bw_step_that_outlives_a_killed_add_ends_before_the_lock",
                "--nocapture",
            ])
            .env(CHILD, t.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // Logged a moment after it started, so add has told the watchdog by then.
        let log = log_until(&t, "list items waiting");
        assert!(log.contains("list items waiting"), "{log}");
        add.kill().unwrap();
        add.wait().unwrap();
        let log = log_until(&t, "argv: status");
        let at = |s: &str| log.find(s).unwrap_or_else(|| panic!("no {s:?} in {log}"));
        // The step ended, then the lock, then the check: nothing ran over it.
        assert!(at("list items ended") < at("argv: lock"), "{log}");
        assert!(at("argv: lock") < at("argv: status"), "{log}");
        assert!(
            log.ends_with("argv: status | session=UNLOCKED-SESSION-FAKE\n"),
            "{log}"
        );
        assert!(t.path().join("vault-locked").exists(), "{log}");
        assert!(!log.contains("create item"), "{log}");
    }

    /// The shells the watchdog may meet: `/bin/sh` here, and dash and bash where installed
    /// (`/bin/sh` is dash on Debian and Ubuntu, bash on macOS).
    fn shells() -> Vec<&'static Path> {
        ["/bin/sh", "/bin/dash", "/bin/bash"]
            .into_iter()
            .map(Path::new)
            .filter(|p| p.exists())
            .collect()
    }

    /// A step still running after the wait is killed, and the vault locked all the same.
    #[test]
    fn a_step_that_never_ends_is_killed_after_the_wait_then_the_vault_locked() {
        if !crate::test_support::alone("secrets::add::tests::a_step_that_never_ends_is_killed_after_the_wait_then_the_vault_locked") {
            return;
        }
        for sh in shells() {
            let (t, mut owner) = stub();
            std::fs::write(t.path().join("slow-step"), "60").unwrap();
            owner.session = Secret::new("UNLOCKED-SESSION-FAKE");
            owner.given = false;
            let dog = LockWatchdog::start_in(&owner, 10, sh).expect("started");
            let started = std::time::Instant::now();
            let (log, ok) = std::thread::scope(|s| {
                let step = s.spawn(|| owner.run(&["list", "items"], None));
                log_until(&t, "list items waiting");
                // This process "dies" with the step running.
                owner.steps.close();
                let log = log_until(&t, "argv: status");
                // Killed (in its group, the stub's sleep with it), so the step's wait ends.
                (log, step.join().unwrap().unwrap().ok)
            });
            let sh = sh.display();
            assert!(!ok, "{sh}: the step was not killed: {log}");
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "{sh}: {:?}",
                started.elapsed()
            );
            assert!(!log.contains("list items ended"), "{sh}: {log}");
            assert!(
                log.ends_with(
                    "argv: lock | session=UNLOCKED-SESSION-FAKE\n\
                     argv: status | session=UNLOCKED-SESSION-FAKE\n"
                ),
                "{sh}: {log}"
            );
            assert!(t.path().join("vault-locked").exists(), "{sh}");
            drop(dog);
        }
    }

    /// The watchdog waits for a running step to end before it locks, in every shell.
    #[test]
    fn the_watchdog_waits_for_a_running_step_in_every_shell() {
        if !crate::test_support::alone(
            "secrets::add::tests::the_watchdog_waits_for_a_running_step_in_every_shell",
        ) {
            return;
        }
        for sh in shells() {
            let (t, mut owner) = stub();
            std::fs::write(t.path().join("slow-step"), "1").unwrap();
            owner.session = Secret::new("UNLOCKED-SESSION-FAKE");
            owner.given = false;
            let dog = LockWatchdog::start_in(&owner, 300, sh).expect("started");
            let log = std::thread::scope(|s| {
                let step = s.spawn(|| owner.run(&["list", "items"], None));
                log_until(&t, "list items waiting");
                owner.steps.close();
                let log = log_until(&t, "argv: status");
                assert!(step.join().unwrap().unwrap().ok);
                log
            });
            let sh = sh.display();
            let at = |s: &str| {
                log.find(s)
                    .unwrap_or_else(|| panic!("{sh}: no {s:?} in {log}"))
            };
            assert!(at("list items ended") < at("argv: lock"), "{sh}: {log}");
            assert!(t.path().join("vault-locked").exists(), "{sh}");
            drop(dog);
        }
    }

    #[test]
    fn a_failed_lock_is_tried_once_more() {
        if !crate::test_support::alone("secrets::add::tests::a_failed_lock_is_tried_once_more") {
            return;
        }
        let (t, owner) = stub();
        std::fs::write(t.path().join("lock-fails-once"), "").unwrap();
        let (r, out, _) = run_with_owner(&t, &owner, None, false);
        r.unwrap();
        assert!(out.contains("; run bw lock yourself"), "{out}");
        let log = log_until(&t, "argv: status");
        assert!(
            log.ends_with(
                "argv: lock | session=UNLOCKED-SESSION-FAKE\n\
                 argv: lock | session=UNLOCKED-SESSION-FAKE\n\
                 argv: status | session=UNLOCKED-SESSION-FAKE\n"
            ),
            "{log}"
        );
        assert!(t.path().join("vault-locked").exists());
    }

    #[test]
    fn an_unanswered_touch_id_prompt_ends_in_time() {
        let (t, owner) = stub();
        std::fs::write(t.path().join("touch-id-unanswered"), "").unwrap();
        let err = unlock_biometric_within(
            &owner.bw,
            &owner.private_state,
            "laptop",
            Duration::from_secs(1),
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.starts_with("nobody approved Touch ID on laptop within 1s"),
            "{err}"
        );
        assert!(err.ends_with(&no_biometric("laptop")), "{err}");
    }

    #[test]
    fn it_locks_again_after_a_panic_and_ignores_ctrl_c_meanwhile() {
        let (t, owner) = stub();
        let sigint = || {
            // SAFETY: reads the current action only.
            unsafe {
                let mut cur: libc::sigaction = std::mem::zeroed();
                libc::sigaction(libc::SIGINT, std::ptr::null(), &mut cur);
                cur.sa_sigaction
            }
        };
        // Read under run's lock, as below: every change to it is undone before that is let go.
        let before = {
            let _held = super::super::run::RUNNING
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            sigint()
        };
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_owner(
                owner.bw.clone(),
                owner.private_state.clone(),
                Access::Unlock(Stdio::null()),
                &mut Vec::new(),
                |_, _| -> Result<()> {
                    assert_eq!(sigint(), libc::SIG_IGN, "Ctrl-C ignored after the unlock");
                    panic!("a bug while adding")
                },
            )
        }));
        assert!(r.is_err());
        let log = std::fs::read_to_string(t.path().join("log")).unwrap();
        assert!(
            log.ends_with("argv: lock | session=UNLOCKED-SESSION-FAKE\n"),
            "{log}"
        );
        // Restored afterwards (under run's lock, so no other test is changing it meanwhile).
        let _held = super::super::run::RUNNING
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        assert_eq!(sigint(), before);
    }

    /// A writer that always fails.
    struct Broken;

    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_failed_locked_line_never_hides_the_result() {
        let (t, owner) = stub();
        let r = with_owner(
            owner.bw.clone(),
            owner.private_state.clone(),
            Access::Unlock(Stdio::null()),
            &mut Broken,
            |_, _| Ok(7),
        );
        assert_eq!(r.unwrap(), 7);
        let r = with_owner(
            owner.bw.clone(),
            owner.private_state.clone(),
            Access::Unlock(Stdio::null()),
            &mut Broken,
            |_, _| -> Result<()> { bail!("the real failure") },
        );
        assert_eq!(r.unwrap_err().to_string(), "the real failure");
        let log = std::fs::read_to_string(t.path().join("log")).unwrap();
        assert_eq!(log.matches("argv: lock").count(), 2, "{log}");
    }

    #[test]
    fn a_create_that_fails_partway_says_what_is_in_and_to_run_again() {
        let (t, owner) = stub();
        std::fs::write(t.path().join("create-fails-at-1"), "").unwrap();
        let mut lines = std::io::Cursor::new(b"VALUE-A-FAKE\nVALUE-B-FAKE\n".to_vec());
        let mut out = Vec::new();
        let err = add(
            &owner,
            &typed(&["A_TOKEN", "B_TOKEN"]),
            t.path(),
            Values::Lines(&mut lines),
            &mut out,
        )
        .unwrap_err();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("added A_TOKEN to Deploy"), "{out}");
        let msg = format!("{err:#}");
        assert!(
            msg.starts_with(
                "adding B_TOKEN (the keys listed above as added are in Deploy now; run this \
                 again to add the rest"
            ),
            "{msg}"
        );
        assert!(!msg.contains("VALUE-"), "{msg}");
        // Failing at the first one: nothing was added.
        let (t, owner) = stub();
        std::fs::write(t.path().join("create-fails-at-0"), "").unwrap();
        let mut lines = std::io::Cursor::new(b"VALUE-A-FAKE\n".to_vec());
        let err = add(
            &owner,
            &typed(&["A_TOKEN"]),
            t.path(),
            Values::Lines(&mut lines),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").starts_with("adding A_TOKEN (nothing was added)"),
            "{err:#}"
        );
    }

    #[test]
    fn a_locked_vault_says_unset_bw_session_only_for_a_given_session() {
        let (t, mut owner) = stub();
        std::fs::write(t.path().join("locked"), "").unwrap();
        let mut ask = |_: &str| Ok("VALUE-FAKE".to_owned());
        let e = entries(&typed(&["A"]), t.path(), Values::Prompt(&mut ask)).unwrap();
        let err = format!(
            "{:#}",
            put(&owner, "Deploy", &e, &mut Vec::new()).unwrap_err()
        );
        assert!(err.ends_with(UNLOCK_FIRST), "{err}");
        owner.given = false;
        let err = format!(
            "{:#}",
            put(&owner, "Deploy", &e, &mut Vec::new()).unwrap_err()
        );
        assert!(!err.contains("BW_SESSION"), "{err}");
        assert!(
            err.contains("locked again while adding; run this again"),
            "{err}"
        );
    }

    /// A made-up one-line value of `n` bytes that looks like base64, never the same twice in a row.
    pub(crate) fn fake_value(n: usize) -> String {
        const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut x = 0x2545_f491_u32;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                ABC[(x % 64) as usize] as char
            })
            .collect()
    }

    /// The length of a real type 2 encrypted string of `n` bytes: IV, padded ciphertext, MAC.
    fn encrypted(n: usize) -> usize {
        let b64 = |n: usize| {
            base64::engine::general_purpose::STANDARD
                .encode(vec![0u8; n])
                .len()
        };
        // PKCS#7 always pads: a full block more when `n` is a multiple of 16.
        let padded = n + (16 - n % 16);
        format!("2.{:024}|{}|{:044}", 0, "c".repeat(b64(padded)), 0).len()
    }

    #[test]
    fn the_limits_are_the_longest_values_bitwarden_takes_once_encrypted() {
        assert_eq!((PASSWORD_MAX, NOTE_MAX), (3695, 7439));
        assert!(encrypted(PASSWORD_MAX) <= 5000 && encrypted(PASSWORD_MAX + 1) > 5000);
        assert!(encrypted(NOTE_MAX) <= 10_000 && encrypted(NOTE_MAX + 1) > 10_000);
    }

    #[test]
    fn a_value_too_long_for_a_password_goes_into_a_marked_note() {
        let (t, owner) = stub();
        let (short, long, longest) = (
            fake_value(PASSWORD_MAX),
            fake_value(PASSWORD_MAX + 1),
            fake_value(NOTE_MAX),
        );
        let mut input = std::io::Cursor::new(format!("{short}\n{long}\n{longest}\n").into_bytes());
        let mut out = Vec::new();
        add(
            &owner,
            &typed(&["SHORT", "LONG", "LONGEST"]),
            t.path(),
            Values::Lines(&mut input),
            &mut out,
        )
        .unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("added LONGEST to Deploy"), "{out}");
        assert!(out.len() < 1000, "no value shown");
        let c = created(t.path());
        // As it always was.
        assert_eq!(
            c[0],
            json!({
                "organizationId": "o-1", "collectionIds": ["c-deploy"], "folderId": null,
                "type": 1, "name": "SHORT", "notes": null, "favorite": false, "fields": [],
                "login": {"uris": [], "username": null, "password": short, "totp": null},
                "reprompt": 0,
            })
        );
        for (item, name, value) in [(&c[1], "LONG", &long), (&c[2], "LONGEST", &longest)] {
            assert_eq!(item["type"], 2);
            assert_eq!(item["name"], name);
            assert!(item["notes"] == value.as_str(), "{name}'s notes");
            assert_eq!(
                item["fields"],
                json!([{"name": "pooltime-key", "value": "true", "type": 2}])
            );
            assert!(item.get("login").is_none());
        }
        let log = std::fs::read_to_string(t.path().join("log")).unwrap();
        assert!(!log.contains(&long[..40]), "no value on argv");
    }

    #[test]
    fn a_long_value_can_be_typed_piped_or_from_an_env_file() {
        let long = fake_value(5000);
        let home = tempfile::tempdir().unwrap();
        let mut ask = |_: &str| Ok(long.clone());
        let got = entries(&typed(&["K"]), home.path(), Values::Prompt(&mut ask)).unwrap();
        assert!(got[0].value.expose() == long, "typed");

        std::fs::write(home.path().join(".env"), format!("A=1\nK=\"{long}\"\n")).unwrap();
        // `--env <(...)`: the shell gives a pipe, as /dev/fd/N, which can be read only once.
        let (r, mut w) = std::io::pipe().unwrap();
        let text = format!("K={long}\n");
        let writer = std::thread::spawn(move || w.write_all(text.as_bytes()).unwrap());
        use std::os::fd::AsRawFd;
        for file in ["~/.env".to_owned(), format!("/dev/fd/{}", r.as_raw_fd())] {
            let (file, names) = parse_env_arg(&format!("{file}:K")).unwrap();
            let path = expand(&file, home.path());
            let spec = Spec {
                env: vec![(file.clone(), path, names)],
                ..Spec::default()
            };
            let got = entries(&spec, home.path(), Values::Lines(&mut no_input())).unwrap();
            assert!(got[0].value.expose() == long, "{file}");
        }
        writer.join().unwrap();
    }

    #[test]
    fn a_value_too_long_for_a_note_is_refused_before_bitwarden_is_touched() {
        let home = tempfile::tempdir().unwrap();
        let long = fake_value(NOTE_MAX + 1);
        std::fs::write(home.path().join(".env"), format!("FROM_ENV={long}\n")).unwrap();
        let from_env = Spec {
            env: vec![(
                "~/.env".into(),
                home.path().join(".env"),
                vec!["FROM_ENV".into()],
            )],
            ..Spec::default()
        };
        let mut lines = std::io::Cursor::new(format!("ok\n{long}\n").into_bytes());
        for (spec, values, name) in [
            (typed(&["A", "TYPED"]), Values::Lines(&mut lines), "TYPED"),
            (
                from_env,
                Values::Lines(&mut no_input()),
                "FROM_ENV (from ~/.env)",
            ),
        ] {
            // `prepare` runs before `with_owner`, which unlocks.
            let err = prepare(
                &spec,
                home.path(),
                None,
                Terminal {
                    stdin: false,
                    stderr: false,
                },
                || unreachable!("no terminal"),
                values,
            )
            .err()
            .expect("refused");
            let msg = format!("{err:#} {err:?}");
            assert!(msg.starts_with(name), "{msg}");
            assert!(msg.contains("7440 bytes") && msg.contains("7439"), "{msg}");
            assert!(msg.contains("nothing added"), "{msg}");
            assert!(!msg.contains(&long[..12]), "the value is shown");
        }
        // Bytes count, not characters.
        let mut ask = |_: &str| Ok("é".repeat(NOTE_MAX / 2 + 1));
        assert!(entries(&typed(&["K"]), home.path(), Values::Prompt(&mut ask)).is_err());
    }

    #[test]
    fn other_complaints_are_their_first_line_cut_short() {
        let none = r#"Error: 400: {"message":"No permission.","validationErrors":null,"x":{}}"#;
        assert_eq!(
            complaint(&format!("{none}\n at stack\n"), &[]),
            "Error: 400: No permission."
        );
        assert_eq!(complaint("\n Bad thing.\n at stack\n", &[]), "Bad thing.");
        assert_eq!(complaint(&"é ".repeat(300), &[]), "é ".repeat(100));
        assert_eq!(complaint("", &[]), "");
    }

    /// What `add` says of the value `value` for K with `items` in the collection, and whether it
    /// succeeded. OTHER, given after it, is added either way.
    fn said_with(items: serde_json::Value, value: &str) -> (String, bool) {
        let (t, owner) = stub();
        std::fs::write(t.path().join("items.json"), items.to_string()).unwrap();
        let mut out = Vec::new();
        let mut ask = |n: &str| Ok(if n == "K" { value } else { "other-FAKE" }.to_owned());
        let r = add(
            &owner,
            &typed(&["K", "OTHER"]),
            t.path(),
            Values::Prompt(&mut ask),
            &mut out,
        );
        let c = created(t.path());
        assert_eq!(c.len(), 1, "K is left as it is");
        assert_eq!(c[0]["name"], "OTHER");
        if let Err(e) = &r {
            assert_eq!(e.to_string(), "not added to Deploy: K (why is said above)");
        }
        let out = String::from_utf8(out).unwrap();
        let done = if r.is_ok() {
            "done: 1 added."
        } else {
            "done: 1 added, 1 not added."
        };
        assert!(out.contains(done), "{out}");
        (out, r.is_ok())
    }

    fn key_note(notes: serde_json::Value) -> serde_json::Value {
        json!({"name": "K", "type": 2, "notes": notes,
            "fields": [{"name": "pooltime-key", "value": "true", "type": 2}]})
    }

    #[test]
    fn a_long_key_already_there_is_compared_like_any_other() {
        let long = fake_value(5000);
        let note = json!([key_note(long.clone().into())]);
        let (out, ok) = said_with(note.clone(), &long);
        assert!(
            out.starts_with("K is in Deploy already; left as it is\n") && ok,
            "{out}"
        );
        let (out, ok) = said_with(note, &fake_value(5001));
        assert!(
            out.contains("already, with a different value") && !ok,
            "{out}"
        );
    }

    #[test]
    fn spaces_at_the_ends_of_a_value_are_part_of_it() {
        let login = |p: &str| json!([{"name": "K", "type": 1, "login": {"password": p}}]);
        let field = |p: &str| json!([{"name": "x", "type": 2, "fields": [{"name": "K", "value": p, "type": 1}]}]);
        let long = fake_value(5000);
        // As it is there, and as it is given.
        for (items, given) in [
            (json!([key_note(format!("{long} ").into())]), long.as_str()),
            (login(" v-FAKE"), "v-FAKE"),
            (login("v-FAKE"), "v-FAKE "),
            (field("v-FAKE\t"), "v-FAKE"),
        ] {
            let (out, ok) = said_with(items, given);
            assert!(!ok, "{out}");
            assert!(
                out.starts_with("K is in Deploy already, with a different value (only the spaces")
                    && !out.contains("FAKE"),
                "{out}"
            );
        }
        let (out, ok) = said_with(login(" v-FAKE "), " v-FAKE ");
        assert!(ok, "{out}");
        // A line ending too, but in a note, where `run` leaves it out.
        let (out, ok) = said_with(login("v-FAKE\n"), "v-FAKE");
        assert!(
            !ok && out.contains("only the spaces or line endings at its ends"),
            "{out}"
        );
        let (out, ok) = said_with(json!([key_note(format!("{long}\n").into())]), &long);
        assert!(ok, "{out}");
    }

    #[test]
    fn an_item_of_the_same_name_that_no_machine_reads_is_not_said_to_be_the_key() {
        let long = fake_value(5000);
        let note = json!({"name": "K", "type": 2, "notes": long});
        let login =
            |p: serde_json::Value| json!({"name": "K", "type": 1, "login": {"password": p}});
        for (item, why) in [
            (note.clone(), "not marked as a key"),
            (key_note(json!(null)), "is empty"),
            (key_note("\n".into()), "is empty"),
            (key_note(format!("{long}\nmore").into()), "line break"),
            (login(json!(null)), "is empty"),
            (login("".into()), "is empty"),
            (
                json!({"name": "K", "type": 5, "sshKey": {"privateKey": "x-FAKE"}}),
                "neither a Login nor a Secure Note",
            ),
        ] {
            let (out, ok) = said_with(json!([item]), &long);
            assert!(!ok, "{why}: {out}");
            assert!(
                out.starts_with("K was not added: Deploy has an item named K that is not usable"),
                "{out}"
            );
            assert!(out.contains(why) && out.contains("rename it"), "{out}");
            assert!(!out.contains(&long[..12]), "the value is shown");
        }
        // The key itself is there too: that is what is compared, whichever comes first.
        let key = login("v-FAKE".into());
        for items in [json!([note, key]), json!([key, note])] {
            let (out, ok) = said_with(items, "v-FAKE");
            assert!(
                out.starts_with("K is in Deploy already; left") && ok,
                "{out}"
            );
        }
    }

    #[test]
    fn a_checkbox_field_of_the_same_name_is_no_key_and_in_nobodys_way() {
        let (t, owner) = stub();
        std::fs::write(
            t.path().join("items.json"),
            r#"[{"name":"x","type":2,"fields":[{"name":"K","value":"true","type":2}]}]"#,
        )
        .unwrap();
        let mut ask = |_: &str| Ok("v-FAKE".to_owned());
        let mut out = Vec::new();
        add(
            &owner,
            &typed(&["K"]),
            t.path(),
            Values::Prompt(&mut ask),
            &mut out,
        )
        .unwrap();
        assert_eq!(created(t.path()).len(), 1);
    }

    /// What `add` says when `bw create item` fails with `complaint` while adding `value`.
    fn complaint_of(complaint: &str, value: &str) -> String {
        let (t, owner) = stub();
        std::fs::write(t.path().join("create-fails-at-0"), complaint).unwrap();
        let mut ask = |_: &str| Ok(value.to_owned());
        let err = add(
            &owner,
            &typed(&["K"]),
            t.path(),
            Values::Prompt(&mut ask),
            &mut Vec::new(),
        )
        .unwrap_err();
        format!("{err:#}")
    }

    #[test]
    fn an_unbroken_run_of_a_value_is_masked_however_it_is_written() {
        let long = format!("{}+/+/{}", fake_value(150), fake_value(3000));
        let url = long.replace('+', "%2B").replace('/', "%2F");
        let forms = [
            long[..300].to_owned(),
            long.replace('+', "\\u002B"),
            long.replace('/', "\\/"),
            url,
            base64::engine::general_purpose::STANDARD.encode(&long),
            long[100..140].to_owned(),
        ];
        for form in &forms {
            for text in [
                // The server's answer, with and without spaces, and any other complaint.
                format!(
                    r#"Error: 400: {{"message":"x","validationErrors":{{"Cipher.Login.Password":["The field {form} is bad."]}}}}"#
                ),
                format!(
                    r#"Error: 400: {{"message":"x","validationErrors":{{"Cipher.Login.Password":["{form}"],"Cipher.Fields[0].Value":["bad"]}}}}"#
                ),
                // Cut off, so no JSON.
                format!(r#"Error: {{"validationErrors":{{"Cipher.Login.Password":["{form}"#),
                format!(r#"{{"Cipher.Login.Password":["{form}"]}}"#),
                format!("Unexpected {form} in JSON"),
            ] {
                let msg = complaint_of(&text, &long);
                // No 12 characters of what was echoed, wherever a cut would fall.
                for piece in form.as_bytes().as_chunks::<12>().0 {
                    let piece = std::str::from_utf8(piece).unwrap();
                    assert!(!msg.contains(piece), "a piece is shown: {msg}");
                }
                if text.contains("Cipher.Login.Password") {
                    assert!(msg.contains("Cipher.Login.Password"), "{msg}");
                }
            }
        }
    }

    #[test]
    fn a_files_note_is_the_same_whatever_is_around_its_base64() {
        for (around, same) in [
            (["", "\n"], true),
            ([" ", " \n"], true),
            (["QQ", ""], false),
        ] {
            let (t, owner) = stub();
            std::fs::write(t.path().join("f"), "made-up FAKE").unwrap();
            let b64 = base64::engine::general_purpose::STANDARD.encode("made-up FAKE");
            let notes = format!("{}{b64}{}", around[0], around[1]);
            let items = json!([{"name": "file:~/f", "type": 2, "notes": notes}]);
            std::fs::write(t.path().join("items.json"), items.to_string()).unwrap();
            let spec = Spec {
                files: vec![("f".into(), t.path().join("f"))],
                ..typed(&[])
            };
            let r = add(
                &owner,
                &spec,
                t.path(),
                Values::Prompt(&mut |_| unreachable!()),
                &mut Vec::new(),
            );
            assert_eq!(r.is_ok(), same, "{notes:?}");
        }
    }

    #[test]
    fn a_compact_answer_in_another_form_keeps_its_message() {
        let model = r#"{"Message":"Too many requests.","Object":"error"}"#;
        for (body, want) in [
            (
                format!(r#"{{"error":"invalid_grant","ErrorModel":{model}}}"#),
                "Too many requests.",
            ),
            (
                format!(r#"{{"error":"invalid_grant","errorModel":{model}}}"#),
                "Too many requests.",
            ),
            (model.to_owned(), "Too many requests."),
            // Both spellings at once.
            (
                r#"{"Message":"Not this.","message":"Slow down, please.","x":1}"#.to_owned(),
                "Slow down, please.",
            ),
            (
                r#"{"Message":"Invalid.","ValidationErrors":{"Cipher.Name":["Too long."]}}"#.into(),
                "Cipher.Name: Too long.",
            ),
            (
                r#"{"message":"","ErrorModel":{"Message":"Try again later."},"x":"y"}"#.into(),
                "Try again later.",
            ),
            // One name null or empty, the other not.
            (
                r#"{"message":null,"Message":"Too many requests.","x":"y"}"#.into(),
                "Too many requests.",
            ),
            (
                r#"{"message":"","Message":"Too many requests.","x":"y"}"#.into(),
                "Too many requests.",
            ),
            (
                format!(r#"{{"errorModel":null,"ErrorModel":{model}}}"#),
                "Too many requests.",
            ),
            (
                r#"{"message":"Invalid.","validationErrors":null,"ValidationErrors":{"N":["Too long."]}}"#.into(),
                "N: Too long.",
            ),
            // Fields said in another way.
            (
                r#"{"message":"Invalid.","validationErrors":{"N":"Too long.","X":null}}"#.into(),
                "N: Too long.",
            ),
            (
                r#"{"message":"Invalid.","validationErrors":{"N":["Too long.",null],"X":null}}"#.into(),
                "N: Too long.",
            ),
            (
                r#"{"message":"Invalid.","validationErrors":["Notes too long."]}"#.into(),
                "Notes too long.",
            ),
        ] {
            assert_eq!(
                complaint(&format!("Error: 400: {body}\n at stack"), &[]),
                format!("Error: 400: {want}")
            );
        }
        // The value in one, whole or a long piece of it, is still masked.
        let long = fake_value(4000);
        for echoed in [&long[..], &long[..300]] {
            let msg = complaint_of(
                &format!(r#"{{"error":"x","ErrorModel":{{"Message":"Bad {echoed} there"}}}}"#),
                &long,
            );
            assert!(msg.contains("Bad ") && msg.contains(" there"), "{msg}");
            assert!(!msg.contains(&long[..12]), "the value is shown: {msg}");
        }
        // A short piece of it, or all of it broken over lines, in any of the places read.
        let lines: Vec<&str> = long
            .as_bytes()
            .chunks(30)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect();
        for echoed in [long[50..80].to_owned(), lines.join("\n"), lines.join(" ")] {
            for body in [
                json!({"ErrorModel": {"Message": format!("Bad {echoed} there")}}),
                json!({"message": format!("Bad {echoed} there")}),
                json!({"Message": "x", "ValidationErrors": {echoed.clone(): ["Bad there"]}}),
            ] {
                let msg = complaint_of(&format!("Error: {body}"), &long);
                assert!(msg.contains("Bad ") && msg.contains("there"), "{msg}");
                for piece in long.as_bytes().windows(12) {
                    let piece = std::str::from_utf8(piece).unwrap();
                    assert!(!msg.contains(piece), "a piece is shown: {msg}");
                }
            }
        }
        // One that says nothing pooltime knows is masked as any other text.
        let other = format!(r#"{{"error":"{}"}}"#, &long[..60]);
        assert!(!complaint(&other, &[]).contains(&long[..12]));
    }

    #[test]
    fn bitwardens_validation_error_is_shown_whole_without_the_value() {
        let long = format!("{}\"\\", fake_value(4000));
        let escaped = json!(long).to_string();
        let escaped = escaped.trim_matches('"');
        let field =
            "The field Notes exceeds the maximum encrypted value length of 10000 characters.";
        let body = json!({
            "object": "error", "message": "The model state is invalid.",
            "echo": [long, long],
            "validationErrors": {"Cipher.Notes": [field, format!("got {long}")]},
            "exceptionMessage": null, "exceptionStackTrace": "at Some.Stack",
        });
        for body in [
            body.to_string(),
            serde_json::to_string_pretty(&body).unwrap(),
        ] {
            let msg = complaint_of(
                &format!(
                    "CreateCipherError: error in response: status code 400 Bad Request: {body}\n"
                ),
                &long,
            );
            assert!(msg.contains("400 Bad Request"), "{msg}");
            assert!(msg.contains("Cipher.Notes") && msg.contains(field), "{msg}");
            assert!(!msg.contains(&escaped[..12]), "the value is shown: {msg}");
            assert!(!msg.contains("Some.Stack") && msg.len() < 900, "{msg}");
        }
    }
}
