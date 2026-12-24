use super::*;
use crate::fleet::agent::usage::What;

const NOW: u64 = 100 * 24 * 3600 * 1000;
const HOUR: u64 = 3600 * 1000;

fn proc(pid: u32, ppid: u32, kind: &str, session: &str) -> Proc {
    Proc {
        pid,
        ppid,
        start_id: u64::from(pid) * 10,
        started_ms: NOW - HOUR,
        what: What {
            kind: kind.into(),
            session: (!session.is_empty()).then(|| session.into()),
            windowless: true,
            wrapper: kind == "zsh",
            ..What::default()
        },
        ..Proc::default()
    }
}

fn sessions() -> Sessions {
    let done = |ago: u64, pinned: bool| SessionNow {
        done_at_ms: Some(NOW - ago),
        pinned,
    };
    Sessions {
        listed: [
            ("live".to_owned(), SessionNow::default()),
            ("done".to_owned(), done(2 * HOUR, false)),
            ("just-done".to_owned(), done(HOUR / 2, false)),
            ("pinned".to_owned(), done(2 * HOUR, true)),
        ]
        .into(),
        gone: ["gone".to_owned()].into(),
    }
}

fn whole(procs: &[Proc]) -> Plan {
    Reaper::default().plan(procs, &sessions(), |_| None, Instant::now(), NOW)
}

fn plan(procs: &[Proc]) -> Vec<(u32, String)> {
    let stops = whole(procs).stops;
    stops.into_iter().map(|s| (s.id.0, s.why)).collect()
}

#[test]
fn an_emulator_goes_once_its_session_is_gone_or_long_done() {
    let procs: Vec<Proc> = ["live", "done", "just-done", "pinned", "gone", "unknown", ""]
        .iter()
        .zip(10..)
        .map(|(s, pid)| proc(pid, 1, "emulator", s))
        .collect();
    let got = plan(&procs);
    assert_eq!(
        got,
        [
            (11, "its session finished over an hour ago".to_owned()),
            (14, "its session is gone".to_owned())
        ]
    );
}

#[test]
fn a_session_is_over_an_hour_after_it_finished_unless_pinned() {
    let at = |done_at_ms, pinned| SessionNow { done_at_ms, pinned }.over(NOW);
    assert!(at(Some(NOW - HOUR), false));
    assert!(!at(Some(NOW - HOUR + 1), false));
    assert!(!at(Some(NOW - 9 * HOUR), true));
    assert!(!at(None, false));
}

#[test]
fn what_may_serve_others_stays_whoever_started_it() {
    let kinds = [
        "gradle daemon",
        "kotlin daemon",
        "adb",
        "postgres",
        "tmux",
        "node",
        "java",
        "zsh",
        "claude",
        "pooltime",
        "chrome",
    ];
    let procs: Vec<Proc> = kinds
        .iter()
        .zip(10..)
        .map(|(k, pid)| proc(pid, 1, k, "gone"))
        .collect();
    assert_eq!(plan(&procs), []);
    // And so does something it runs under.
    let held = [
        proc(5, 1, "emulator", "gone"),
        proc(6, 5, "node", ""),
        proc(7, 6, "adb", ""),
    ];
    assert_eq!(plan(&held), []);
}

#[test]
fn an_emulator_with_a_window_or_under_a_live_session_stays() {
    let mut window = proc(5, 1, "emulator", "gone");
    window.what.windowless = false;
    // `/clear` twice: the session goes on, under an id the listing doesn't tie to this one.
    let held = [
        proc(10, 1, "claude", ""),
        proc(11, 10, "zsh", ""),
        proc(12, 11, "emulator", "gone"),
    ];
    // Its own Claude Code still holds it (an MCP server's browser), finished or not.
    let mut own = held.to_vec();
    own[2].what.session = Some("done".into());
    assert_eq!(plan(&own), []);
    assert_eq!(plan(&[window.clone()]), []);
    assert_eq!(plan(&held), []);
    assert_eq!(
        whole(&[window]).spared[0].2,
        "it has a window someone may be looking at"
    );
    assert_eq!(whole(&held).spared[0].2, "a session still runs it");
}

/// A subshell shows its parent's command line, so one a live session left in the background
/// (`(npm run dev) &`) looks like a command whose Claude Code died.
#[test]
fn a_background_subshell_and_its_server_stay_however_old() {
    let mut shell = proc(5, 1, "zsh", "");
    shell.started_ms = NOW - 50 * HOUR;
    let node = proc(6, 5, "node", "gone");
    assert_eq!(plan(&[shell, node]), []);
}

#[test]
fn a_tree_stops_deepest_first_and_once() {
    let procs = [
        proc(5, 1, "emulator", "gone"),
        proc(6, 5, "crashpad", ""),
        proc(7, 6, "emulator", "gone"),
        proc(8, 1, "node", ""),
    ];
    let mut r = Reaper::default();
    let mut look = || {
        r.plan(&procs, &sessions(), |_| None, Instant::now(), NOW)
            .stops
    };
    let stops = look();
    assert_eq!(stops.len(), 1);
    assert_eq!(stops[0].tree, [(7, 70), (6, 60), (5, 50)]);
    r.done(&stops[0]);
    // One that ignores the signal isn't asked again every minute.
    let again = r.plan(&procs, &sessions(), |_| None, Instant::now(), NOW);
    assert_eq!(again.stops, []);
}

/// `cat` (12) in the shell (11) of a command of the session whose Claude Code is 10.
fn waiting() -> Vec<Proc> {
    let mut cat = proc(12, 11, "cat", "");
    cat.what.waits_for_input = true;
    vec![proc(10, 1, "claude", ""), proc(11, 10, "zsh", ""), cat]
}

/// What a look finds after `cat` has waited for `after`.
fn after(procs: &[Proc], after: Duration, stdin: impl Fn(u32) -> Option<String>) -> usize {
    let mut r = Reaper::default();
    let t0 = Instant::now();
    r.plan(procs, &sessions(), &stdin, t0, NOW);
    r.plan(procs, &sessions(), &stdin, t0 + after, NOW)
        .stops
        .len()
}

#[test]
fn a_filter_on_its_commands_own_input_goes_after_half_an_hour() {
    let same = |_| Some("0x1".to_owned());
    let procs = waiting();
    assert_eq!(after(&procs, BLOCKED_FOR, same), 1);
    assert_eq!(after(&procs, BLOCKED_FOR - Duration::from_secs(1), same), 0);
    // Through a subshell too.
    let mut deeper = waiting();
    deeper[2].ppid = 13;
    deeper.push(proc(13, 11, "zsh", ""));
    assert_eq!(after(&deeper, BLOCKED_FOR, same), 1);
}

#[test]
fn a_filter_something_else_feeds_stays() {
    // A pipeline, or a program that gave it a socket of its own.
    assert_eq!(after(&waiting(), BLOCKED_FOR, |_| None), 0);
    assert_eq!(
        after(&waiting(), BLOCKED_FOR, |pid| Some(pid.to_string())),
        0
    );
    let same = |_| Some("0x1".to_owned());
    // Node's child, sshd's, a person's own shell's.
    for parent in ["node", "sshd", "java"] {
        let mut procs = waiting();
        procs[1].what.kind = parent.into();
        assert_eq!(after(&procs, BLOCKED_FOR, same), 0, "{parent}");
    }
    let mut own = waiting();
    own[1].what.wrapper = false;
    assert_eq!(after(&own, BLOCKED_FOR, same), 0);
}

#[test]
fn a_filter_that_reads_starts_its_wait_over() {
    let same = |_| Some("0x1".to_owned());
    let mut procs = waiting();
    let mut r = Reaper::default();
    let t0 = Instant::now();
    r.plan(&procs, &sessions(), same, t0, NOW);
    procs[2].cpu_ns += 1;
    assert_eq!(
        r.plan(&procs, &sessions(), same, t0 + BLOCKED_FOR, NOW)
            .stops,
        []
    );
    let later = t0 + BLOCKED_FOR * 2;
    assert_eq!(r.plan(&procs, &sessions(), same, later, NOW).stops.len(), 1);
}

#[test]
fn only_the_same_process_is_stopped_and_failures_are_said() {
    let stop = |pid: u32| Stop {
        id: (pid, u64::from(pid) * 10),
        name: "emulator x".into(),
        why: "its session is gone".into(),
        tree: vec![(pid + 1, 0), (pid, u64::from(pid) * 10)],
    };
    // 20's pid now belongs to another process; 5's child's too.
    let there = || {
        let mut other = proc(20, 1, "emulator", "");
        other.start_id = 7;
        vec![proc(5, 1, "emulator", ""), proc(6, 5, "zsh", ""), other]
    };
    let killed = std::cell::RefCell::new(Vec::new());
    let kill = |pid| {
        killed.borrow_mut().push(pid);
        Ok(())
    };
    let d = carry_out(&[stop(5), stop(20)], false, there, kill, NOW);
    assert_eq!(*killed.borrow(), [5]);
    assert_eq!(d.len(), 1);
    assert_eq!(
        (d[0].action, d[0].target.as_str()),
        (Action::Reaped, "pid 5 emulator x")
    );
    // Report mode stops nothing, and the log says what it would have.
    let d = carry_out(&[stop(5)], true, there, |_| panic!("stopped"), NOW);
    assert_eq!(d[0].action, Action::WouldRemove);
    assert!(d[0].logged());
    let refuse = |_| Err(std::io::Error::from_raw_os_error(libc::EPERM));
    assert_eq!(
        carry_out(&[stop(5)], false, there, refuse, NOW)[0].action,
        Action::Failed
    );
    let ended = |_| Err(std::io::Error::from_raw_os_error(libc::ESRCH));
    assert_eq!(
        carry_out(&[stop(5)], false, there, ended, NOW)[0].action,
        Action::Reaped
    );
}

#[test]
fn a_real_child_is_told_to_stop() {
    use std::os::unix::process::ExitStatusExt;
    let mut child = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    terminate(child.id()).unwrap();
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
    assert!(terminate(0).is_err() && terminate(1).is_err());
}
