//! Small helpers shared across modules: wall-clock stamps, shell quoting, random hex ids,
//! human-readable sizes and durations, and waiting on a child process with a deadline.

use std::process::{Child, ExitStatus};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rand::RngExt;

/// `t` as Unix milliseconds (0 before the epoch, saturating far after it).
pub fn unix_ms(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Now as Unix milliseconds.
pub fn now_ms() -> u64 {
    unix_ms(SystemTime::now())
}

/// Now as Unix seconds.
pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// POSIX single-quoting: `s` as one `sh` word.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The variable that gives a child UTF-8 text when `env` names no locale, as under launchd: there
/// a script's `${bar:0:3}` cuts bytes, not characters. `None` when a locale is set, whatever it
/// is. Only `LC_CTYPE`: sorting, dates and messages stay as they were.
pub fn utf8_locale(
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<(&'static str, &'static str)> {
    // An empty value counts as unset (POSIX).
    let set = |k| env(k).is_some_and(|v| !v.is_empty());
    if ["LC_ALL", "LC_CTYPE", "LANG"].into_iter().any(set) {
        return None;
    }
    // Every macOS has en_US.UTF-8 and older ones no C.UTF-8; a small Linux has only C.UTF-8.
    let locale = if cfg!(target_os = "macos") {
        "en_US.UTF-8"
    } else {
        "C.UTF-8"
    };
    Some(("LC_CTYPE", locale))
}

/// `bytes` random bytes as lowercase hex.
pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::rng().fill(&mut buf[..]);
    hex::encode(buf)
}

/// Coarse duration: `3d`, `5h`, `12m`, `40s`.
pub fn human_duration(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m", s / 60),
        3600..=86_399 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86_400),
    }
}

/// `1536 MiB` → `1.5 GB` (binary units, short labels). `whole_from_100` drops the decimal from
/// 100 of a unit up (`123 GB`, not `123.4 GB`).
pub fn human_bytes(n: u64, whole_from_100: bool) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else if whole_from_100 && v >= 100.0 {
        format!("{v:.0} {}", UNITS[unit])
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}

/// Wait for `child`, checking every `poll`. `Ok(None)` when it outlived `timeout`; it is then
/// killed and reaped.
pub fn wait_with_deadline(
    child: &mut Child,
    timeout: Duration,
    poll: Duration,
) -> std::io::Result<Option<ExitStatus>> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        std::thread::sleep(poll);
    }
}

/// Spawn attempts on `ETXTBSY` before giving up.
const SPAWN_TRIES: u32 = 5;

/// `cmd.spawn()`, retried briefly on `ExecutableFileBusy` (`ETXTBSY`): a program file that was
/// just written (an install, a test shim) can still be open for writing in a child another
/// thread is forking at that moment (rust-lang/rust#114554).
pub fn spawn_retrying(cmd: &mut std::process::Command) -> std::io::Result<std::process::Child> {
    let mut tries = 1;
    loop {
        match cmd.spawn() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < SPAWN_TRIES => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(20 * u64::from(tries)));
            }
            r => return r,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quote_escapes_single_quotes() {
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
    }

    #[test]
    fn human_bytes_keeps_both_styles() {
        assert_eq!(human_bytes(512, false), "512 B");
        assert_eq!(human_bytes(1536 << 20, false), "1.5 GB");
        assert_eq!(human_bytes(200 << 30, false), "200.0 GB");
        assert_eq!(human_bytes(200 << 30, true), "200 GB");
        assert_eq!(human_bytes(1536 << 20, true), "1.5 GB");
    }

    #[test]
    fn utf8_locale_only_when_none_is_set() {
        let with = |k: &'static str, v: &'static str| {
            utf8_locale(move |n| (n == k).then(|| std::ffi::OsString::from(v)))
        };
        let (k, v) = utf8_locale(|_| None).unwrap();
        assert_eq!(k, "LC_CTYPE");
        assert!(v.ends_with(".UTF-8"));
        assert!(with("LANG", "").is_some());
        for k in ["LC_ALL", "LC_CTYPE", "LANG"] {
            assert_eq!(with(k, "C"), None, "{k}");
        }
    }

    #[test]
    fn random_hex_is_twice_the_bytes() {
        let h = random_hex(16);
        assert_eq!(h.len(), 32);
        assert!(h.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn a_slow_child_is_killed_at_the_deadline() {
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        let t = Instant::now();
        let r = wait_with_deadline(
            &mut child,
            Duration::from_millis(100),
            Duration::from_millis(10),
        );
        assert!(matches!(r, Ok(None)));
        assert!(t.elapsed() < Duration::from_secs(3));
        let mut quick = std::process::Command::new("true").spawn().unwrap();
        let r = wait_with_deadline(
            &mut quick,
            Duration::from_secs(5),
            Duration::from_millis(10),
        );
        assert!(r.unwrap().unwrap().success());
    }
}
