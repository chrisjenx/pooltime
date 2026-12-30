//! `pooltime secrets run`: a command run with deploy keys in its environment, its output masked.

use std::io::{Read, Write};
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Mutex;

use anyhow::{bail, Context, Result};

use super::mask::{self, Masker};
use super::Keys;

/// What `pooltime secrets run` exits with when it fails itself (no setup, a `bw` error, an
/// unknown collection or key), as env(1) does.
pub const EXIT_FAILED: i32 = 125;
/// The command was found but couldn't be run (not executable).
pub const EXIT_CANNOT_RUN: i32 = 126;
/// The command was not found.
pub const EXIT_NOT_FOUND: i32 = 127;

/// Runs `cmd` with `keys` (or just the `only` ones) added to this process's environment, its
/// stdin inherited, and its stdout and stderr each passed through a [`Masker`] to ours. Returns
/// its exit code, or 128+signal when a signal ended it; [`EXIT_NOT_FOUND`] or
/// [`EXIT_CANNOT_RUN`] (said on stderr) when it couldn't start. Keys too short to mask are named
/// on stderr first. An error is pooltime's own failure ([`EXIT_FAILED`]).
pub fn run(keys: Keys, only: Option<&[String]>, cmd: &[String]) -> Result<i32> {
    run_to(keys, only, cmd, std::io::stdout(), std::io::stderr())
}

fn run_to<O: Write + Send, E: Write + Send>(
    keys: Keys,
    only: Option<&[String]>,
    cmd: &[String],
    out: O,
    mut err: E,
) -> Result<i32> {
    let (program, args) = cmd.split_first().context("no command to run")?;
    let keys = match only {
        None => keys,
        Some(names) => {
            if let Some(unknown) = names.iter().find(|n| keys.get(n).is_none()) {
                let have: Vec<&str> = keys.names().collect();
                bail!(
                    "no key {unknown} in the collection (it has: {})",
                    have.join(", ")
                );
            }
            let mut all = keys.into_inner();
            all.retain(|name, _| names.contains(name));
            Keys::from(all)
        }
    };
    let short = mask::too_short(&keys);
    if !short.is_empty() {
        let _ = writeln!(
            err,
            "pooltime: not masking {}: shorter than {} characters",
            short.join(", "),
            mask::MIN_LEN
        );
        let _ = err.flush();
    }

    let _running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    let _signals = Forwarding::install();
    let spawned = Command::new(program)
        .args(args)
        .envs(keys.iter().map(|(k, v)| (k, v.expose())))
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => {
            let code = if e.kind() == std::io::ErrorKind::NotFound {
                EXIT_NOT_FOUND
            } else {
                EXIT_CANNOT_RUN
            };
            let _ = writeln!(err, "pooltime: couldn't run {program}: {e}");
            let _ = err.flush();
            return Ok(code);
        }
    };
    started(child.id() as i32);
    let child_out = child.stdout.take().context("the command's stdout")?;
    let child_err = child.stderr.take().context("the command's stderr")?;
    std::thread::scope(|s| {
        s.spawn(|| pipe(child_out, Masker::new(&keys), out));
        s.spawn(|| pipe(child_err, Masker::new(&keys), err));
    });
    let status = child.wait().context("waiting for the command")?;
    Ok(status
        .code()
        .or_else(|| status.signal().map(|sig| 128 + sig))
        .unwrap_or(1))
}

/// Copies `from` to `to` through `masker` until `from` ends. Once `to` fails, the rest is read
/// and dropped, so the command never blocks on a full pipe.
fn pipe(mut from: impl Read, mut masker: Masker, mut to: impl Write) {
    let mut buf = [0u8; 8192];
    let mut writing = true;
    let mut emit = |bytes: &[u8], writing: &mut bool| {
        if *writing && (to.write_all(bytes).is_err() || to.flush().is_err()) {
            *writing = false;
        }
    };
    loop {
        match from.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => emit(&masker.push(&buf[..n]), &mut writing),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    emit(&masker.finish(), &mut writing);
}

/// One `run` at a time in this process: [`CHILD`] and the signal handlers are process-wide
/// (`add` holds it too while it ignores SIGINT).
pub(super) static RUNNING: Mutex<()> = Mutex::new(());
/// The running command's pid, or 0.
static CHILD: AtomicI32 = AtomicI32::new(0);
/// The first signal to pass on that arrived before the command's pid was known, or 0.
static PENDING: AtomicI32 = AtomicI32::new(0);
/// `SIGINT` is passed on too (this process has no controlling terminal).
static FORWARD_INT: AtomicBool = AtomicBool::new(false);

/// Passes `SIGTERM` on to the command, and `SIGINT` too when there is no controlling terminal.
/// With one (even with stdin piped), Ctrl-C already reaches the command, which shares our
/// process group, so passing it on would deliver it twice; this process only has to outlive the
/// command to pass on its last output and its exit code. The first signal that comes before the
/// command's pid is known is kept for [`started`].
extern "C" fn forward(sig: libc::c_int) {
    if sig != libc::SIGTERM && !(sig == libc::SIGINT && FORWARD_INT.load(Ordering::SeqCst)) {
        return;
    }
    let pid = CHILD.load(Ordering::SeqCst);
    if pid > 0 {
        // SAFETY: kill(2) is async-signal-safe.
        unsafe {
            libc::kill(pid, sig);
        }
        return;
    }
    // Kept for `started`; of several, the first.
    let _ = PENDING.compare_exchange(0, sig, Ordering::SeqCst, Ordering::SeqCst);
    // `started` may have stored the pid (and taken what was pending) since the check above.
    let pid = CHILD.load(Ordering::SeqCst);
    if pid > 0 {
        let sig = PENDING.swap(0, Ordering::SeqCst);
        if sig != 0 {
            // SAFETY: kill(2) is async-signal-safe.
            unsafe {
                libc::kill(pid, sig);
            }
        }
    }
}

/// This process has a controlling terminal, whose Ctrl-C reaches the whole foreground process
/// group (stdin may still be a pipe: `echo y | pooltime secrets run …`).
fn has_terminal() -> bool {
    std::fs::File::open("/dev/tty").is_ok()
}

/// Records the command's pid, and passes on a signal that came before it.
fn started(pid: i32) {
    CHILD.store(pid, Ordering::SeqCst);
    let sig = PENDING.swap(0, Ordering::SeqCst);
    if sig != 0 {
        // SAFETY: plain kill(2) of our own child.
        unsafe {
            libc::kill(pid, sig);
        }
    }
}

/// [`forward`] installed for `SIGINT` and `SIGTERM`; the previous actions are restored on drop.
/// (A handler, unlike `SIG_IGN`, is reset to the default in the command when it starts.)
struct Forwarding {
    previous: Vec<(libc::c_int, libc::sigaction)>,
}

impl Forwarding {
    fn install() -> Forwarding {
        CHILD.store(0, Ordering::SeqCst);
        PENDING.store(0, Ordering::SeqCst);
        FORWARD_INT.store(!has_terminal(), Ordering::SeqCst);
        let mut previous = Vec::new();
        for sig in [libc::SIGINT, libc::SIGTERM] {
            // SAFETY: installing a handler that only uses atomics and kill(2); `old`
            // receives the previous action, restored on drop.
            unsafe {
                let mut new: libc::sigaction = std::mem::zeroed();
                new.sa_sigaction = forward as *const () as libc::sighandler_t;
                new.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut new.sa_mask);
                let mut old: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(sig, &new, &mut old) == 0 {
                    previous.push((sig, old));
                }
            }
        }
        Forwarding { previous }
    }
}

impl Drop for Forwarding {
    fn drop(&mut self) {
        CHILD.store(0, Ordering::SeqCst);
        PENDING.store(0, Ordering::SeqCst);
        for (sig, old) in self.previous.drain(..) {
            // SAFETY: restoring the action saved in `install`.
            unsafe {
                libc::sigaction(sig, &old, std::ptr::null_mut());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use super::*;
    use crate::secrets::Secret;

    fn keys(pairs: &[(&str, &str)]) -> Keys {
        Keys::from(
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), Secret::new(*v)))
                .collect::<BTreeMap<_, _>>(),
        )
    }

    fn sh(script: &str) -> Vec<String> {
        vec!["/bin/sh".into(), "-c".into(), script.into()]
    }

    /// A writer the test can read after `run_to` has consumed it.
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Captured {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    /// Runs `script` and returns (exit code, stdout, stderr).
    fn run_sh(keys: Keys, only: Option<&[String]>, script: &str) -> (i32, String, String) {
        let (out, err) = (Captured::default(), Captured::default());
        let code = run_to(keys, only, &sh(script), out.clone(), err.clone()).unwrap();
        (code, out.text(), err.text())
    }

    #[test]
    fn short_values_are_not_masked_but_named() {
        let k = keys(&[("PIN", "123"), ("TOKEN", "xoxb-FAKE")]);
        let (code, out, err) = run_sh(k, None, r#"echo "$PIN $TOKEN""#);
        assert_eq!(code, 0);
        assert_eq!(out, "123 <redacted:TOKEN>\n");
        assert!(err.contains("PIN"), "{err}");
        assert!(!err.contains("123") && !err.contains("TOKEN"), "{err}");
    }

    #[test]
    fn the_command_exit_code_is_passed_through() {
        assert_eq!(run_sh(Keys::default(), None, "exit 3").0, 3);
        assert_eq!(run_sh(Keys::default(), None, "kill -TERM $$").0, 128 + 15);
    }

    #[test]
    fn a_command_that_cant_start_exits_like_env() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("no-such-command");
        let not_exec = dir.path().join("not-executable");
        std::fs::write(&not_exec, "#!/bin/sh\necho hi\n").unwrap();
        for (path, want) in [(&missing, EXIT_NOT_FOUND), (&not_exec, EXIT_CANNOT_RUN)] {
            let err = Captured::default();
            let cmd = [path.display().to_string()];
            let code = run_to(
                Keys::default(),
                None,
                &cmd,
                Captured::default(),
                err.clone(),
            );
            assert_eq!(code.unwrap(), want, "{}", path.display());
            assert!(err.text().contains("couldn't run"), "{}", err.text());
        }
        assert_eq!(
            (EXIT_FAILED, EXIT_CANNOT_RUN, EXIT_NOT_FOUND),
            (125, 126, 127)
        );
        let only = ["NOPE".to_owned()];
        assert!(run_to(
            Keys::default(),
            Some(&only),
            &sh("true"),
            Captured::default(),
            Captured::default()
        )
        .is_err());
    }

    #[test]
    fn only_limits_the_keys_given() {
        let k = keys(&[("A_KEY", "aaaa-FAKE"), ("B_KEY", "bbbb-FAKE")]);
        let only = ["A_KEY".to_owned()];
        let (_, out, _) = run_sh(k.clone(), Some(&only), r#"echo "$A_KEY ${B_KEY-unset}""#);
        assert_eq!(out, "<redacted:A_KEY> unset\n");

        let only = ["NOPE".to_owned()];
        let e = run_to(
            k,
            Some(&only),
            &sh("true"),
            Captured::default(),
            Captured::default(),
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("NOPE"), "{e}");
        assert!(!e.contains("FAKE"), "{e}");
    }

    #[test]
    fn stdout_and_stderr_both_masked() {
        let k = keys(&[("TOKEN", "xoxb-FAKE")]);
        let (code, out, err) = run_sh(
            k,
            None,
            r#"printf 'out %s\n' "$TOKEN"; printf 'err %s\n' "$TOKEN" >&2;
               printf '%s' "$TOKEN" | base64 >&2"#,
        );
        assert_eq!(code, 0);
        assert_eq!(out, "out <redacted:TOKEN>\n");
        assert_eq!(err, "err <redacted:TOKEN>\n<redacted:TOKEN>\n");
    }

    #[test]
    fn a_long_value_reaches_the_command_and_is_masked() {
        // The longest a note holds, printed around the pipe's 8 KiB reads and in pieces.
        let long = crate::secrets::add::tests::fake_value(crate::secrets::add::NOTE_MAX);
        let k = keys(&[("STORE", &long)]);
        let (code, out, err) = run_sh(
            k,
            None,
            r#"[ ${#STORE} -eq 7439 ] || exit 9
               printf 'a %s b %s%s c\n' "$STORE" "$STORE" "$STORE"
               printf '%s' "$STORE" | base64 | tr -d '\n'
               printf '%s' "$STORE" | (dd bs=1000 2>/dev/null) >&2"#,
        );
        assert_eq!(code, 0);
        assert_eq!(
            out,
            "a <redacted:STORE> b <redacted:STORE><redacted:STORE> c\n<redacted:STORE>"
        );
        assert_eq!(err, "<redacted:STORE>");
    }

    #[test]
    fn keys_override_the_parent_environment() {
        let k = keys(&[("PATH", "/nowhere-FAKE")]);
        let (_, out, _) = run_sh(k, None, r#"[ "$PATH" = /nowhere-FAKE ] && echo overridden"#);
        assert_eq!(out, "overridden\n");
    }

    #[test]
    fn nothing_is_written_to_disk() {
        let home = tempfile::tempdir().unwrap();
        let bw = home.path().join(".pooltime/secrets/bw");
        std::fs::create_dir_all(&bw).unwrap();
        let listing = || {
            let mut v: Vec<_> = walk(home.path());
            v.sort();
            v
        };
        let before = listing();
        let k = keys(&[
            ("HOME", home.path().to_str().unwrap()),
            ("TOKEN", "xoxb-FAKE"),
        ]);
        let (code, out, _) = run_sh(k, None, r#"cd "$HOME" && echo "$TOKEN""#);
        assert_eq!((code, out.as_str()), (0, "<redacted:TOKEN>\n"));
        assert_eq!(listing(), before);
    }

    fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                out.extend(walk(&p));
            }
            out.push(p);
        }
        out
    }

    /// A `sleep` child, `CHILD` cleared, and forwarding of SIGINT set to `interrupts`.
    fn sleeper(interrupts: bool) -> std::process::Child {
        CHILD.store(0, Ordering::SeqCst);
        PENDING.store(0, Ordering::SeqCst);
        FORWARD_INT.store(interrupts, Ordering::SeqCst);
        let mut c = std::process::Command::new("/bin/sleep");
        c.arg("30");
        // Tests started with `&` by a script ignore SIGINT, and their children with them.
        // SAFETY: signal(2) is async-signal-safe.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut c, || {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                Ok(())
            });
        }
        c.spawn().unwrap()
    }

    /// The signal that ended `child`, however long that takes; None when it ran to its end.
    fn ended_by(mut child: std::process::Child) -> Option<i32> {
        child.wait().unwrap().signal()
    }

    /// `child` still runs a moment after a signal that must not reach it (then it is killed).
    fn runs_on(mut child: std::process::Child) -> bool {
        std::thread::sleep(std::time::Duration::from_millis(300));
        let on = child.try_wait().unwrap().is_none();
        let _ = child.kill();
        let _ = child.wait();
        on
    }

    #[test]
    fn terminate_is_forwarded_to_the_command() {
        let _running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        let child = sleeper(true);
        started(child.id() as i32);
        forward(libc::SIGTERM);
        assert_eq!(ended_by(child), Some(libc::SIGTERM));
        CHILD.store(0, Ordering::SeqCst);
    }

    #[test]
    fn interrupts_are_forwarded_without_a_terminal() {
        let _running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        let child = sleeper(true);
        started(child.id() as i32);
        forward(libc::SIGINT);
        assert_eq!(ended_by(child), Some(libc::SIGINT));

        // With a terminal, Ctrl-C already reaches the command through the process group.
        let child = sleeper(false);
        started(child.id() as i32);
        forward(libc::SIGINT);
        assert!(runs_on(child));
        CHILD.store(0, Ordering::SeqCst);
    }

    #[test]
    fn a_terminate_before_the_command_started_is_passed_on() {
        let _running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        let child = sleeper(true);
        forward(libc::SIGTERM);
        started(child.id() as i32);
        assert_eq!(ended_by(child), Some(libc::SIGTERM));
        CHILD.store(0, Ordering::SeqCst);
    }

    #[test]
    fn of_two_signals_before_the_command_started_the_first_is_kept() {
        let _running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        let child = sleeper(true);
        forward(libc::SIGTERM);
        forward(libc::SIGINT);
        started(child.id() as i32);
        assert_eq!(ended_by(child), Some(libc::SIGTERM));
        CHILD.store(0, Ordering::SeqCst);
    }
}
