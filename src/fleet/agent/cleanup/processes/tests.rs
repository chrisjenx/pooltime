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

fn plan(procs: &[Proc]) -> Vec<(u32, String)> {
    Reaper::default()
        .plan(procs, &sessions(), |_| true, Instant::now(), NOW)
        .into_iter()
        .map(|s| (s.id.0, s.why))
        .collect()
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
fn a_tree_stops_deepest_first_and_once() {
    let procs = [
        proc(5, 1, "emulator", "gone"),
        proc(6, 5, "crashpad", ""),
        proc(7, 6, "emulator", "gone"),
        proc(8, 1, "node", ""),
    ];
    let mut r = Reaper::default();
    let stops = r.plan(&procs, &sessions(), |_| true, Instant::now(), NOW);
    assert_eq!(stops.len(), 1);
    assert_eq!(stops[0].tree, [(7, 70), (6, 60), (5, 50)]);
    r.done(&stops[0]);
    // One that ignores the signal isn't asked again every minute.
    assert_eq!(
        r.plan(&procs, &sessions(), |_| true, Instant::now(), NOW),
        []
    );
}

#[test]
fn a_filter_waiting_for_input_goes_after_half_an_hour_without_progress() {
    let mut cat = proc(5, 4, "cat", "live");
    cat.what.waits_for_input = true;
    let mut r = Reaper::default();
    let t0 = Instant::now();
    let at = |r: &mut Reaper, cat: &Proc, after: Duration, socket: bool| {
        r.plan(
            std::slice::from_ref(cat),
            &sessions(),
            |_| socket,
            t0 + after,
            NOW,
        )
        .len()
    };
    assert_eq!(at(&mut r, &cat, Duration::ZERO, true), 0);
    assert_eq!(
        at(&mut r, &cat, BLOCKED_FOR - Duration::from_secs(1), true),
        0
    );
    // In a pipeline it waits for the command before it.
    assert_eq!(at(&mut r, &cat, BLOCKED_FOR, false), 0);
    assert_eq!(at(&mut r, &cat, BLOCKED_FOR, true), 1);
    // It read something: the wait starts over.
    cat.cpu_ns += 1;
    assert_eq!(at(&mut r, &cat, BLOCKED_FOR, true), 0);
    assert_eq!(at(&mut r, &cat, BLOCKED_FOR * 2, true), 1);
}

#[test]
fn a_command_whose_claude_code_died_goes_after_a_day() {
    let wrapper = |ppid: u32, age: u64| {
        let mut p = proc(5, ppid, "zsh", "");
        p.what.wrapper = true;
        p.started_ms = NOW - age;
        p
    };
    assert_eq!(plan(&[wrapper(1, 25 * HOUR)]).len(), 1);
    assert_eq!(plan(&[wrapper(1, 23 * HOUR)]), []);
    // Its Claude Code still runs: that session's to stop.
    assert_eq!(plan(&[wrapper(4, 25 * HOUR)]), []);
    // A tunnel it keeps is somebody's still.
    assert_eq!(plan(&[wrapper(1, 25 * HOUR), proc(6, 5, "ssh", "")]), []);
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
    // Report mode stops nothing.
    let d = carry_out(&[stop(5)], true, there, |_| panic!("stopped"), NOW);
    assert_eq!(d[0].action, Action::WouldRemove);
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
