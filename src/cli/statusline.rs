//! `pooltime statusline [--wrap <profile-id>]`: the status line segment (spec §4, §16).
//!
//! Plain `pooltime statusline` prints the segment from the daemon's cache
//! ([`crate::claude_code::statusline::read_segment`]). With `--wrap` (what `connect --statusline`
//! installs) it reads Claude Code's stdin JSON, runs the profile's original `statusLine` command
//! (`sh -c`, same stdin, stdout captured, stderr dropped) and appends ` · <segment>` to its output.
//!
//! The segment is computed alongside the original command and must be ready within [`BUDGET`]
//! of starting; otherwise (or if it fails) the original output is printed alone. The original
//! itself may take up to [`ORIGINAL_TIMEOUT`]; past that its process group is killed and the
//! segment is printed alone. The status line never errors loudly: every path exits 0.

use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::Value;
use time::OffsetDateTime;

use crate::claude_code::remote;
use crate::claude_code::snapshot::{self, SnapshotState};
use crate::claude_code::statusline::read_segment;
use crate::config::Paths;

/// Time pooltime's own work (the segment) may take.
pub const BUDGET: Duration = Duration::from_millis(150);
/// Longest the user's original command may run before it is killed.
pub const ORIGINAL_TIMEOUT: Duration = Duration::from_secs(5);
const SEP: &str = " · ";

/// Run the command; always `0`.
pub fn run(paths: &Paths, wrap: Option<String>) -> i32 {
    let out = match wrap {
        None => {
            let mut s = segment_for(paths, DEFAULT_PROFILE, None);
            s.push('\n');
            s.into_bytes()
        }
        Some(id) => {
            let mut stdin = Vec::new();
            let _ = std::io::stdin().read_to_end(&mut stdin);
            let prior = prior_statusline(paths, &id);
            let session = session_id(&stdin);
            let paths = paths.clone();
            wrap_with(
                &stdin,
                &prior,
                move || segment_for(&paths, &id, session.as_deref()),
                BUDGET,
                ORIGINAL_TIMEOUT,
            )
        }
    };
    let mut so = std::io::stdout().lock();
    let _ = so.write_all(&out);
    let _ = so.flush();
    0
}

/// The profile a bare `pooltime statusline` speaks for.
const DEFAULT_PROFILE: &str = "default";
/// Between the pool segment and the assistant's clause.
const CLAUSE_SEP: &str = " │ ";

/// Claude Code's `session_id` from its stdin JSON; `None` when there is none or it is not JSON.
fn session_id(stdin: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(stdin).ok()?;
    v.get("session_id")?.as_str().map(str::to_string)
}

/// What this status line adds: the pool segment, then (` │ `) the assistant's clause for `profile`
/// and `session_id` when there is one. The clause reads one small file; a missing, stale or
/// unreadable one is no clause, never an error.
fn segment_for(paths: &Paths, profile: &str, session_id: Option<&str>) -> String {
    // A profile pointed at a pool on another machine reports that pool, from the cache a
    // background probe keeps (this process makes no network call).
    let mut out = match remote::record_for(paths, profile).filter(remote::still_points_there) {
        Some(r) => {
            remote::maybe_spawn_probe(paths, std::time::SystemTime::now());
            remote::segment(
                &remote::read_health_cache(paths),
                &r.base_url,
                OffsetDateTime::now_utc().unix_timestamp(),
            )
        }
        None => read_segment(paths),
    };
    let clause = crate::fleet::agent::status_cache::clause(
        &paths.fleet_dir(),
        profile,
        session_id,
        OffsetDateTime::now_utc(),
    );
    if let Some(c) = clause {
        out.push_str(CLAUSE_SEP);
        out.push_str(&c);
    }
    out
}

/// The profile's original `statusLine` from its snapshot, else the one fleet config sync brought
/// (`<fleet dir>/statusline-prior-<id>.json`, on a machine whose profile has no snapshot); `null`
/// when there is none (or an id that cannot name one).
fn prior_statusline(paths: &Paths, id: &str) -> Value {
    let Some(path) = snapshot::snapshot_path_for_id(paths, id) else {
        return Value::Null;
    };
    match snapshot::read(&path) {
        SnapshotState::Present(s) if !s.statusline_prior.is_null() => s.statusline_prior,
        _ => std::fs::read(crate::fleet::agent::sync::prior_fallback(
            &paths.fleet_dir(),
            id,
        ))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .filter(|v: &Value| !crate::claude_code::statusline::is_wrapper(v, id))
        .unwrap_or(Value::Null),
    }
}

/// The shell command of a `{"type":"command","command":"..."}` status line.
fn command_of(prior: &Value) -> Option<&str> {
    (prior.get("type").and_then(Value::as_str) == Some("command"))
        .then(|| prior.get("command")?.as_str())
        .flatten()
        .filter(|c| !c.trim().is_empty())
}

/// Run `sh -c command` (in its own process group) with `stdin`, returning its stdout (whatever it
/// printed, even when it failed). `None` if it could not be started, or if it has not exited and
/// closed its output within `timeout`: then the whole group is killed. stderr is discarded.
fn run_original(command: &str, stdin: &[u8], timeout: Duration) -> Option<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(command)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let pid = child.id() as libc::pid_t;
    // Writer and reader threads, so a command that prints before reading cannot deadlock us and
    // a hung one cannot hold us past the deadline. Neither is joined: after a kill they end on
    // the broken pipes.
    let (mut input, mut output) = (child.stdin.take()?, child.stdout.take()?);
    let bytes = stdin.to_vec();
    std::thread::spawn(move || {
        let _ = input.write_all(&bytes);
    });
    let (out_tx, out_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = output.read_to_end(&mut buf);
        let _ = out_tx.send(buf);
    });
    let (exit_tx, exit_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = exit_tx.send(child.wait());
    });
    let left = || deadline.saturating_duration_since(Instant::now());
    let done = exit_rx.recv_timeout(left()).is_ok();
    let out = if done {
        out_rx.recv_timeout(left()).ok()
    } else {
        None
    };
    if out.is_none() {
        // SAFETY: plain kill(2) on the group we created; a stale group id fails harmlessly.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    out
}

/// The wrapper's output: the original status line (from `prior`, fed `stdin`) with ` · ` and the
/// segment appended. `segment` runs on its own thread while the original runs; if it has not
/// answered within `budget` of starting (or panicked), the original output is returned alone.
/// One trailing newline of the original is kept after the segment. No original command, no
/// output from it, or an original that ran past `original_timeout` (killed): the segment alone
/// (newline-terminated).
pub fn wrap_with(
    stdin: &[u8],
    prior: &Value,
    segment: impl FnOnce() -> String + Send + 'static,
    budget: Duration,
    original_timeout: Duration,
) -> Vec<u8> {
    let started = Instant::now();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(segment());
    });
    let original = command_of(prior)
        .and_then(|c| run_original(c, stdin, original_timeout))
        .unwrap_or_default();
    let segment = rx
        .recv_timeout(budget.saturating_sub(started.elapsed()))
        .ok();
    compose(original, segment)
}

fn compose(original: Vec<u8>, segment: Option<String>) -> Vec<u8> {
    let Some(segment) = segment else {
        return original;
    };
    let (body, newline) = match original.strip_suffix(b"\n") {
        Some(b) => (b, true),
        None => (original.as_slice(), false),
    };
    if body.is_empty() {
        return format!("{segment}\n").into_bytes();
    }
    let mut out = body.to_vec();
    out.extend_from_slice(SEP.as_bytes());
    out.extend_from_slice(segment.as_bytes());
    if newline {
        out.push(b'\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cmd(c: &str) -> Value {
        json!({"type": "command", "command": c, "padding": 0})
    }

    fn seg() -> String {
        "pool 6/8 · 7d 59% used · ⚠ 2 need login".into()
    }

    /// Budget for tests about composition, not timing: an instant segment is always in, however
    /// slowly a loaded machine spawns the original command.
    const SEGMENT_READY: Duration = ORIGINAL_TIMEOUT;

    #[test]
    fn wrap_appends_segment_to_original_output() {
        // `cat` proves the original sees Claude Code's stdin bytes.
        let out = wrap_with(
            b"{\"model\":\"x\"}\n",
            &cmd("cat"),
            seg,
            SEGMENT_READY,
            ORIGINAL_TIMEOUT,
        );
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "{\"model\":\"x\"} · pool 6/8 · 7d 59% used · ⚠ 2 need login\n"
        );
        // No trailing newline in, none out; stderr never reaches the output.
        let out = wrap_with(
            b"",
            &cmd("printf orig; echo noise >&2"),
            seg,
            SEGMENT_READY,
            ORIGINAL_TIMEOUT,
        );
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "orig · pool 6/8 · 7d 59% used · ⚠ 2 need login"
        );
        // A failing original still has its stdout shown.
        let out = wrap_with(
            b"",
            &cmd("echo partial; exit 3"),
            seg,
            SEGMENT_READY,
            ORIGINAL_TIMEOUT,
        );
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "partial · pool 6/8 · 7d 59% used · ⚠ 2 need login\n"
        );
        // No prior (or nothing printed): the segment alone.
        for prior in [Value::Null, cmd("true"), json!({"type": "static"})] {
            let out = wrap_with(b"{}", &prior, seg, SEGMENT_READY, ORIGINAL_TIMEOUT);
            assert_eq!(String::from_utf8(out).unwrap(), format!("{}\n", seg()));
        }
    }

    #[test]
    fn budget_exceeded_prints_original_only() {
        // The segment cannot finish during the call: it waits on a channel opened only after.
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let slow = move || {
            let _ = rx.recv();
            seg()
        };
        let t = Instant::now();
        let out = wrap_with(b"{}", &cmd("echo orig"), slow, BUDGET, ORIGINAL_TIMEOUT);
        drop(tx);
        assert_eq!(out, b"orig\n");
        // Hang guard only: the call never waits for the segment past its budget.
        assert!(t.elapsed() < ORIGINAL_TIMEOUT, "{:?}", t.elapsed());
    }

    #[test]
    fn hung_original_is_killed_and_segment_printed_alone() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("late");
        // Prints something, then hangs (a background grandchild holds the pipe too).
        let c = format!(
            "printf partial; (sleep 30; touch '{}') & sleep 30",
            marker.display()
        );
        let t = Instant::now();
        let out = wrap_with(
            b"{}",
            &cmd(&c),
            seg,
            SEGMENT_READY,
            Duration::from_millis(300),
        );
        assert_eq!(String::from_utf8(out).unwrap(), format!("{}\n", seg()));
        // Hang guard only (the original would run 30 s if it were not killed).
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
        // The whole group is gone: the grandchild never gets to run on. Signal delivery is
        // asynchronous, so poll for it rather than sleeping a fixed time.
        let gone = || {
            Command::new("pgrep")
                .args(["-f", &marker.to_string_lossy()])
                .output()
                .unwrap()
                .stdout
                .is_empty()
        };
        let until = Instant::now() + Duration::from_secs(5);
        while !gone() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(gone(), "grandchild still running");
    }

    /// Paths under a temp home with a fresh pool cache and, optionally, an assistant cache.
    fn home_with(assistant: Option<&crate::fleet::proto::MachineAssistant>) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let now = OffsetDateTime::now_utc();
        std::fs::create_dir_all(&paths.run).unwrap();
        std::fs::write(
            crate::claude_code::statusline::cache_path(&paths),
            json!({
                "written_at": now.unix_timestamp(),
                "pool": {"available": 6, "total": 8},
                "seven_day_used": 0.59,
                "seven_day_left": 0.41,
                "counts": {"needs_login": 0, "expiring_today": 0},
            })
            .to_string(),
        )
        .unwrap();
        if assistant.is_some() {
            std::fs::create_dir_all(paths.fleet_dir()).unwrap();
            crate::fleet::agent::status_cache::write(&paths.fleet_dir(), assistant, now).unwrap();
        }
        dir
    }

    fn one_needs_you() -> crate::fleet::proto::MachineAssistant {
        use crate::config::{Care, Level};
        use crate::fleet::proto::{MachineAssistant, SessionSetting};
        MachineAssistant {
            needs_you: [("default".to_string(), 1)].into(),
            paused: false,
            sessions: [(
                "s1".to_string(),
                SessionSetting {
                    level: Level::Shadow,
                    care: Care::Strict,
                },
            )]
            .into(),
        }
    }

    #[test]
    fn wrapped_status_line_gets_the_clause_after_the_pool_segment() {
        let dir = home_with(Some(&one_needs_you()));
        let paths = Paths::under(dir.path());
        let stdin = br#"{"session_id":"s1","model":"x"}"#;
        let session = session_id(stdin);
        assert_eq!(session.as_deref(), Some("s1"));
        let out = wrap_with(
            stdin,
            &cmd("cat"),
            move || segment_for(&paths, "default", session.as_deref()),
            SEGMENT_READY,
            ORIGINAL_TIMEOUT,
        );
        let out = String::from_utf8(out).unwrap();
        let plain = out.replace("\u{1b}[33m", "").replace("\u{1b}[0m", "");
        assert_eq!(
            plain,
            "{\"session_id\":\"s1\",\"model\":\"x\"} · pool 6/8 · 7d 59% used │ ✻ 1 need you · shadow · strict"
        );
    }

    #[test]
    fn no_cache_or_a_corrupt_one_leaves_the_line_as_it_was() {
        let dir = home_with(None);
        let paths = Paths::under(dir.path());
        let before = segment_for(&paths, "default", Some("s1"));
        assert_eq!(before, "pool 6/8 · 7d 59% used");
        // A file full of garbage adds nothing, prints nothing about itself.
        std::fs::create_dir_all(paths.fleet_dir()).unwrap();
        let file = crate::fleet::agent::status_cache::path(&paths.fleet_dir());
        for bytes in [&b"{"[..], b"\xff\xfe", b"{\"written_at\":1}"] {
            std::fs::write(&file, bytes).unwrap();
            assert_eq!(segment_for(&paths, "default", Some("s1")), before);
        }
    }

    #[test]
    fn bare_statusline_speaks_for_the_default_profile_and_work_for_its_own() {
        let mut a = one_needs_you();
        a.needs_you.insert("claude-work".into(), 4);
        let dir = home_with(Some(&a));
        let paths = Paths::under(dir.path());
        let strip = |s: String| s.replace("\u{1b}[33m", "").replace("\u{1b}[0m", "");
        assert_eq!(
            strip(segment_for(&paths, DEFAULT_PROFILE, None)),
            "pool 6/8 · 7d 59% used │ ✻ 1 need you"
        );
        assert_eq!(
            strip(segment_for(&paths, "claude-work", Some("s1"))),
            "pool 6/8 · 7d 59% used │ ✻ 4 need you · shadow · strict"
        );
    }

    #[test]
    fn session_id_comes_from_the_stdin_json() {
        assert_eq!(
            session_id(br#"{"session_id":"abc"}"#).as_deref(),
            Some("abc")
        );
        assert_eq!(session_id(br#"{"session_id":3}"#), None);
        assert_eq!(session_id(br#"{}"#), None);
        assert_eq!(session_id(b"not json"), None);
        assert_eq!(session_id(b""), None);
    }

    #[test]
    fn missing_snapshot_is_no_prior() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        assert!(prior_statusline(&paths, "nope").is_null());
        assert!(prior_statusline(&paths, "../x").is_null());
    }

    #[test]
    fn without_a_snapshot_prior_the_synced_one_is_run() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let synced = crate::fleet::agent::sync::prior_fallback(&paths.fleet_dir(), "p");
        std::fs::create_dir_all(synced.parent().unwrap()).unwrap();
        std::fs::write(&synced, cmd("echo fleet").to_string()).unwrap();
        assert_eq!(prior_statusline(&paths, "p"), cmd("echo fleet"));
        // A snapshot's own prior comes first.
        let snap = snapshot::snapshot_path_for_id(&paths, "p").unwrap();
        std::fs::create_dir_all(snap.parent().unwrap()).unwrap();
        std::fs::write(
            &snap,
            json!({"managed": true, "prior": {}, "statusline_prior": cmd("echo mine")}).to_string(),
        )
        .unwrap();
        assert_eq!(prior_statusline(&paths, "p"), cmd("echo mine"));
        // A snapshot without one still takes the synced prior; the wrapper itself never.
        std::fs::write(
            &snap,
            json!({"managed": true, "prior": {}, "statusline_prior": null}).to_string(),
        )
        .unwrap();
        assert_eq!(prior_statusline(&paths, "p"), cmd("echo fleet"));
        std::fs::write(
            &synced,
            cmd("/usr/local/bin/pooltime statusline --wrap p").to_string(),
        )
        .unwrap();
        assert!(prior_statusline(&paths, "p").is_null());
    }
}
