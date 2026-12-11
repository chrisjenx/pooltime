//! `host.presence`: how long the keyboard and mouse of the machine the host runs on have been
//! idle. macOS only (`ioreg`'s `HIDIdleTime`); unknown elsewhere.

use std::time::Duration;

/// Seconds since the last keyboard/mouse input, from `ioreg -c IOHIDSystem` output.
pub fn parse_hid_idle(ioreg: &str) -> Option<u64> {
    ioreg.lines().find_map(|l| {
        let rest = l.split("\"HIDIdleTime\"").nth(1)?;
        let ns: u64 = rest.trim_start().strip_prefix('=')?.trim().parse().ok()?;
        Some(ns / 1_000_000_000)
    })
}

/// This machine's input idle time; `None` when unknown (not macOS, headless, `ioreg` failed).
pub async fn idle_secs() -> Option<u64> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let mut cmd = tokio::process::Command::new("/usr/sbin/ioreg");
    cmd.args(["-c", "IOHIDSystem", "-d", "4"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(3), cmd.output())
        .await
        .ok()?
        .ok()?;
    parse_hid_idle(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_nanoseconds_as_seconds() {
        let out = "+-o IOHIDSystem  <class IOHIDSystem>\n    | |   \"HIDIdleTime\" = 7240083458\n    | |   \"Other\" = 1\n";
        assert_eq!(parse_hid_idle(out), Some(7));
        assert_eq!(parse_hid_idle("    \"HIDIdleTime\" = 999"), Some(0));
        assert_eq!(parse_hid_idle("nothing here"), None);
        assert_eq!(parse_hid_idle("\"HIDIdleTime\" = soon"), None);
    }
}
