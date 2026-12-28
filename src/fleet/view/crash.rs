//! What ended a view that did not end by itself, kept in `logs/view.log`: the terminal shows it
//! once, if at all.

use std::io::Write;
use std::path::{Path, PathBuf};

/// The file, under the pooltime home's `logs/`.
const FILE: &str = "view.log";

/// From here on a panic is written to the log instead of the terminal, where it would land on
/// the view's own screen and go with it. [`explain`] says it once the screen is restored.
pub(super) fn watch(logs: &Path) {
    let logs = logs.to_path_buf();
    std::panic::set_hook(Box::new(move |info| {
        let (location, message) = crate::logging::panic_text(info);
        // Its frames only with RUST_BACKTRACE set.
        let trace = std::backtrace::Backtrace::capture();
        let trace = match trace.status() {
            std::backtrace::BacktraceStatus::Captured => format!("\n{trace}"),
            _ => String::new(),
        };
        let _ = record(&logs, &format!("panic at {location}: {message}{trace}"));
    }));
}

/// `ended`, as what the owner is told when the view's own task panicked, or ended on an error
/// (which is logged here; a panic already is).
pub(super) fn explain<T>(
    logs: &Path,
    ended: Result<T, tokio::task::JoinError>,
) -> anyhow::Result<T> {
    ended.map_err(|e| {
        let said = format!("the view crashed: {e}");
        match file(logs) {
            f if f.exists() => anyhow::anyhow!("{said}\nwritten to {}", f.display()),
            _ => anyhow::anyhow!(said),
        }
    })
}

/// Note an error the view ended on.
pub(super) fn failed(logs: &Path, e: &anyhow::Error) {
    let _ = record(logs, &format!("ended on an error: {e:#}"));
}

fn file(logs: &Path) -> PathBuf {
    logs.join(FILE)
}

fn record(logs: &Path, what: &str) -> std::io::Result<()> {
    crate::fsutil::create_private_dir(logs)?;
    let at = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default();
    let line = format!("{at} pooltime {}: {what}\n", env!("CARGO_PKG_VERSION"));
    // One write: the view's threads may panic together.
    super::relay::private_append(&file(logs))?.write_all(line.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_crash_is_kept_and_the_owner_is_told_where() {
        let home = tempfile::tempdir().unwrap();
        let logs = home.path().join("logs");
        let ended = || async { tokio::spawn(async { panic!("boom") }).await };
        let e = explain::<()>(&logs, ended().await).unwrap_err().to_string();
        assert!(e.contains("the view crashed") && e.contains("boom"), "{e}");
        assert!(!e.contains("written to"), "nothing was: {e}");

        record(&logs, "panic at a.rs:1: boom").unwrap();
        failed(&logs, &anyhow::anyhow!("no terminal"));
        let e = explain::<()>(&logs, ended().await).unwrap_err().to_string();
        assert!(e.contains(&file(&logs).display().to_string()), "{e}");
        let log = std::fs::read_to_string(file(&logs)).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert!(lines[0].ends_with("panic at a.rs:1: boom"), "{log}");
        assert!(
            lines[1].ends_with("ended on an error: no terminal"),
            "{log}"
        );
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(file(&logs)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
