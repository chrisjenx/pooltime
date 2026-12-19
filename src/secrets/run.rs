//! `pooltime secrets run`: a command run with deploy keys in its environment, its output masked.

use std::io::{Read, Write};
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Mutex;

use anyhow::{bail, Context, Result};

use super::mask::{self, Masker};
use super::Keys;

/// Runs `cmd` with `keys` (or just the `only` ones) added to this process's environment, its
/// stdin inherited, and its stdout and stderr each passed through a [`Masker`] to ours. Returns
/// its exit code, or 128+signal when a signal ended it. Keys too short to mask are named on
/// stderr first.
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
    let mut child = Command::new(program)
        .args(args)
        .envs(keys.iter().map(|(k, v)| (k, v.expose())))
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("running {program}"))?;
    CHILD.store(child.id() as i32, Ordering::SeqCst);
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

/// One `run` at a time in this process: [`CHILD`] and the signal handlers are process-wide.
static RUNNING: Mutex<()> = Mutex::new(());
/// The running command's pid, or 0.
static CHILD: AtomicI32 = AtomicI32::new(0);

/// `SIGTERM` is passed on to the command. `SIGINT` (Ctrl-C) is not: the terminal already sends it
/// to the command, which shares our process group, so this process only has to outlive it to
/// pass on its last output and its exit code.
extern "C" fn forward(sig: libc::c_int) {
    let pid = CHILD.load(Ordering::SeqCst);
    if sig == libc::SIGTERM && pid > 0 {
        // SAFETY: kill(2) is async-signal-safe.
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
        let mut previous = Vec::new();
        for sig in [libc::SIGINT, libc::SIGTERM] {
            // SAFETY: installing a handler that only reads an atomic and calls kill(2); `old`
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

    #[test]
    fn terminate_is_forwarded_to_the_command() {
        let _running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        CHILD.store(child.id() as i32, Ordering::SeqCst);
        forward(libc::SIGINT);
        assert_eq!(
            child.try_wait().unwrap(),
            None,
            "SIGINT is left to the terminal"
        );
        forward(libc::SIGTERM);
        CHILD.store(0, Ordering::SeqCst);
        assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
    }
}
