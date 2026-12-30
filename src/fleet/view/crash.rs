//! What ended a view that did not end by itself, kept in `logs/view.log`: the terminal shows it
//! once, if at all.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// The file, under the pooltime home's `logs/`.
const FILE: &str = "view.log";

/// Whether a panic of this view is in the log.
static PANICKED: AtomicBool = AtomicBool::new(false);

/// From here on a panic is written to the log instead of the terminal, where it would land on
/// the view's own screen and go with it. [`explain`] and [`behind`] say it once the screen is
/// restored.
pub(super) fn watch(logs: &Path) {
    let logs = logs.to_path_buf();
    std::panic::set_hook(Box::new(move |info| {
        let (location, message) = crate::logging::panic_text(info);
        if record(&logs, &format!("panic at {location}: {message}")).is_ok() {
            PANICKED.store(true, Ordering::Relaxed);
        }
    }));
}

/// `ended`, with what the owner is told when the view's own task panicked.
pub(super) fn explain<T>(
    logs: &Path,
    ended: Result<T, tokio::task::JoinError>,
) -> anyhow::Result<T> {
    ended.map_err(|e| told(logs, &e, PANICKED.load(Ordering::Relaxed)))
}

fn told(logs: &Path, e: &tokio::task::JoinError, written: bool) -> anyhow::Error {
    let said = format!("the view crashed: {e}");
    if written {
        anyhow::anyhow!("{said}\nwritten to {}", file(logs).display())
    } else {
        anyhow::anyhow!(said)
    }
}

/// What to say when something beside the view's own task panicked while it ran on.
pub(super) fn behind(logs: &Path) -> Option<String> {
    let at = file(logs);
    PANICKED.load(Ordering::Relaxed).then(|| {
        format!(
            "pooltime: a part of the view crashed while it ran: see {}",
            at.display()
        )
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
        let e = tokio::spawn(async { panic!("boom") }).await.unwrap_err();
        let said = told(&logs, &e, false).to_string();
        assert!(said.contains("the view crashed") && said.contains("boom"));
        assert!(!said.contains("written to"), "nothing was: {said}");
        let said = told(&logs, &e, true).to_string();
        assert!(said.contains(&file(&logs).display().to_string()), "{said}");

        record(&logs, "panic at a.rs:1: boom").unwrap();
        failed(&logs, &anyhow::anyhow!("no terminal"));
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
