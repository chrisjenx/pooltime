//! Test-only helpers shared by unit tests.

use std::sync::Once;

use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::Interest;
use tracing::{Event, Metadata, Subscriber};

/// Global fallback subscriber that records nothing but never lets a callsite be cached as
/// disabled.
///
/// Tracing caches a per-callsite `Interest` process-wide. Log-capture tests install a
/// thread-local subscriber with `with_default`, but when another test thread hits the same
/// callsite while it has no subscriber (or races the dispatcher registration), the callsite is
/// cached as `never` and the capturing test silently misses its events. `Interest::sometimes()`
/// forces every callsite to consult the current thread's dispatcher on each call instead.
struct AlwaysAsk;

impl Subscriber for AlwaysAsk {
    fn register_callsite(&self, _: &'static Metadata<'static>) -> Interest {
        Interest::sometimes()
    }
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        false
    }
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn event(&self, _: &Event<'_>) {}
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

/// Install [`AlwaysAsk`] as the process-global default subscriber, once per test binary.
///
/// Call this at the start of every test that uses `tracing::subscriber::with_default` to capture
/// output, and before anything that might install a different global subscriber (the first
/// global install wins; later ones are ignored).
pub(crate) fn ensure_callsites_stay_enabled() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = tracing::subscriber::set_global_default(AlwaysAsk);
    });
}

/// Whether the calling test, `name` (its path in this crate), has this process for itself. If not,
/// it is run again in one of its own, and must pass there: `if !alone("a::tests::b") { return; }`.
///
/// For tests in which something must see a pipe close, or take a port that was just let go. Under
/// `cargo test` the tests share one process, and a child another test starts has a copy of what is
/// open until it runs its program. On macOS, where a pipe is made and marked close-on-exec in two
/// steps, one started in between keeps it for as long as it lives.
pub(crate) fn alone(name: &str) -> bool {
    const ALONE: &str = "POOLTIME_TEST_ALONE";
    if std::env::var_os(ALONE).is_some_and(|n| n == name) {
        return true;
    }
    // To a file: a pipe of this process could be held open just the same.
    let said = tempfile::NamedTempFile::new().unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env(ALONE, name)
        .stdin(std::process::Stdio::null())
        .stdout(said.as_file().try_clone().unwrap())
        .stderr(said.as_file().try_clone().unwrap())
        .status()
        .unwrap();
    let said = String::from_utf8_lossy(&std::fs::read(said.path()).unwrap()).into_owned();
    assert!(
        status.success() && said.contains("1 passed"),
        "{name} in a process of its own: {status}\n{said}"
    );
    false
}

/// How long the calling thread has run on a processor so far. What it waits for, and what else the
/// machine does meanwhile, doesn't count.
pub(crate) fn worked() -> std::time::Duration {
    let mut at = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: writes to the one timespec it is given.
    let r = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut at) };
    assert_eq!(r, 0);
    std::time::Duration::new(at.tv_sec as u64, at.tv_nsec as u32)
}
