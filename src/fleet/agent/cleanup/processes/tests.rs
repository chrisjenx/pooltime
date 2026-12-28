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
        ..Sessions::default()
    }
}

/// Shuts down no simulator.
fn keep(device: &str) -> std::io::Result<()> {
    panic!("shut down {device}")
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
        device: None,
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
    let d = carry_out(&[stop(5), stop(20)], false, there, kill, keep, NOW);
    assert_eq!(*killed.borrow(), [5]);
    assert_eq!(d.len(), 1);
    assert_eq!(
        (d[0].action, d[0].target.as_str()),
        (Action::Reaped, "pid 5 emulator x")
    );
    // Report mode stops nothing, and the log says what it would have.
    let d = carry_out(&[stop(5)], true, there, |_| panic!("stopped"), keep, NOW);
    assert_eq!(d[0].action, Action::WouldRemove);
    assert!(d[0].logged());
    let refuse = |_| Err(std::io::Error::from_raw_os_error(libc::EPERM));
    assert_eq!(
        carry_out(&[stop(5)], false, there, refuse, keep, NOW)[0].action,
        Action::Failed
    );
    let ended = |_| Err(std::io::Error::from_raw_os_error(libc::ESRCH));
    assert_eq!(
        carry_out(&[stop(5)], false, there, ended, keep, NOW)[0].action,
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

/// Simulator `D` with an app under it, booted by the first of `users`.
fn simulator(users: &[&str], app_age_ms: u64) -> (Vec<Proc>, Sessions) {
    let mut sim = proc(50, 1, "ios simulator", users.first().unwrap_or(&""));
    sim.what.device = Some("D".into());
    let mut app = proc(51, 50, "ios simulator", "done");
    app.what.installed_app = true;
    app.started_ms = NOW - app_age_ms;
    let mut u = Users::default();
    u.booted = users.first().map(|b| (*b).to_owned());
    u.others = users.iter().skip(1).map(|o| (*o).to_owned()).collect();
    u.folders = ["/g/app".to_owned()].into();
    let sessions = Sessions {
        simulators: [("D".to_owned(), u)].into(),
        ..sessions()
    };
    (vec![sim, app], sessions)
}

fn judge(procs: &[Proc], sessions: &Sessions) -> Plan {
    Reaper::default().plan(procs, sessions, |_| None, Instant::now(), NOW)
}

#[test]
fn a_simulator_goes_once_every_session_that_used_it_is_over() {
    let why = |users: &[&str]| {
        let (procs, sessions) = simulator(users, 2 * HOUR);
        let plan = judge(&procs, &sessions);
        let stops: Vec<_> = plan.stops.iter().map(|s| (s.id.0, &*s.why)).collect();
        let spared: Vec<_> = plan.spared.iter().map(|s| (s.0 .0, s.2)).collect();
        // One word on the simulator, none on what runs in it.
        assert_eq!(stops.len() + spared.len(), 1);
        assert!(plan.stops.iter().all(|s| s.device.as_deref() == Some("D")));
        match stops.first() {
            Some((50, why)) => format!("stop: {why}"),
            _ => spared[0].1.to_owned(),
        }
    };
    assert_eq!(why(&["gone"]), "stop: its session is gone");
    assert_eq!(
        why(&["done", "gone"]),
        "stop: every session that used it is gone or long finished"
    );
    assert_eq!(why(&["gone", "live"]), "its session isn't finished");
    assert_eq!(why(&["pinned", "done"]), "its session is pinned");
    assert_eq!(why(&["gone", "elsewhere"]), "its session may still be here");
    assert_eq!(why(&[]), "no session known");
}

#[test]
fn a_simulator_someone_may_be_using_stays() {
    let spared = |procs: &[Proc], sessions: &Sessions| {
        let plan = judge(procs, sessions);
        assert_eq!(plan.stops, []);
        plan.spared[0].2
    };
    // A session that shares it only ran short commands, which nobody saw.
    let (procs, sessions) = simulator(&["gone"], HOUR / 2);
    assert_eq!(
        spared(&procs, &sessions),
        "an app was started in it less than an hour ago"
    );
    let (mut procs, mut sessions) = simulator(&["gone"], 2 * HOUR);
    let users = sessions.simulators.get_mut("D").unwrap();
    users.unnamed.insert(7);
    assert_eq!(spared(&procs, &sessions), "a session not known yet uses it");
    let users = sessions.simulators.get_mut("D").unwrap();
    users.unnamed.clear();
    sessions.busy.insert("/g/app".into());
    assert_eq!(
        spared(&procs, &sessions),
        "a session of its project may use it"
    );
    let users = sessions.simulators.get_mut("D").unwrap();
    users.folders.clear();
    assert_eq!(spared(&procs, &sessions), "its project isn't known");
    // Its session known by its own word alone, not yet noted.
    sessions.simulators.clear();
    assert_eq!(spared(&procs, &sessions), "no session known");
    procs.push(proc(60, 1, "Simulator", ""));
    assert_eq!(
        spared(&procs, &sessions),
        "it has a window someone may be looking at"
    );
}

#[test]
fn a_simulator_is_shut_down_not_killed() {
    let (procs, sessions) = simulator(&["gone"], 2 * HOUR);
    let stops = judge(&procs, &sessions).stops;
    let asked = std::cell::RefCell::new(Vec::new());
    let shut = |d: &str| {
        asked.borrow_mut().push(d.to_owned());
        Ok(())
    };
    let none = |_| panic!("killed");
    let d = carry_out(&stops, false, || procs.clone(), none, shut, NOW);
    assert_eq!(d[0].action, Action::Reaped);
    let d = carry_out(&stops, true, || procs.clone(), none, shut, NOW);
    assert_eq!(d[0].action, Action::WouldRemove);
    assert_eq!(*asked.borrow(), ["D"]);
    let fails = |_: &str| Err(std::io::Error::other("no"));
    let d = carry_out(&stops, false, || procs.clone(), none, fails, NOW);
    assert_eq!(d[0].action, Action::Failed);
}

#[test]
fn a_simulator_that_did_not_shut_down_is_tried_again_later() {
    let (procs, sessions) = simulator(&["gone"], 2 * HOUR);
    let mut r = Reaper::default();
    let t0 = Instant::now();
    let stops = |r: &mut Reaper, at| r.plan(&procs, &sessions, |_| None, t0 + at, NOW).stops;
    let first = stops(&mut r, Duration::ZERO);
    r.failed(&first[0], t0);
    assert_eq!(stops(&mut r, EVERY), []);
    assert_eq!(stops(&mut r, RETRY_AFTER).len(), 1);
}

#[test]
fn one_simulator_is_shut_down_a_pass() {
    let (mut procs, mut sessions) = simulator(&["gone"], 2 * HOUR);
    let mut other = procs[0].clone();
    other.pid = 70;
    other.what.device = Some("E".into());
    procs.push(other);
    procs.push(proc(80, 1, "emulator", "gone"));
    let users = sessions.simulators["D"].clone();
    sessions.simulators.insert("E".into(), users);
    let stops = judge(&procs, &sessions).stops;
    assert_eq!(stops.iter().map(|s| s.id.0).collect::<Vec<_>>(), [50, 80]);
}

/// No process has a pid this high.
const SHELL: u32 = 5_000_000;

/// A shell with parent 1 that waits for a file in `folder`, and its pause number `n`.
fn lost_shell(folder: &Path, n: u32) -> Vec<Proc> {
    let mut shell = proc(SHELL, 1, "sh", "live");
    shell.what.waits_in = Some(folder.to_owned());
    vec![shell, proc(100 + n, SHELL, "sleep", "live")]
}

/// The pids stopped over 31 looks, `gap` apart, of what `look` gives.
fn over_looks(gap: Duration, look: impl Fn(u32) -> Vec<Proc>) -> Vec<u32> {
    looked_over(|_| true, gap, look)
}

/// The same with `feeds_nobody` for [`Reaper::feeds_nobody`].
fn looked_over(
    feeds_nobody: fn(u32) -> bool,
    gap: Duration,
    look: impl Fn(u32) -> Vec<Proc>,
) -> Vec<u32> {
    let mut reaper = Reaper {
        feeds_nobody,
        ..Reaper::default()
    };
    let start = Instant::now();
    let mut stopped = Vec::new();
    for n in 0..=30 {
        let plan = reaper.plan(&look(n), &sessions(), |_| None, start + gap * n, NOW);
        assert!(n == 30 || plan.stops.is_empty(), "stopped at look {n}");
        stopped.extend(plan.stops.iter().map(|s| s.id.0));
    }
    stopped
}

const MINUTE: Duration = Duration::from_secs(60);

#[test]
fn a_shell_left_waiting_in_a_folder_that_is_gone_goes_after_half_an_hour() {
    let temp = tempfile::tempdir().unwrap();
    let gone = temp.path().join(".tmpAbC123");
    assert_eq!(over_looks(MINUTE, |n| lost_shell(&gone, n)), [SHELL]);
    // Some looks find the next pause half started, the last one ending, or nothing.
    let got = over_looks(MINUTE, |n| {
        let mut procs = lost_shell(&gone, n);
        match n % 6 {
            0 => procs[1].what.kind = "bash".into(),
            1 => procs[1].what.kind = "unnamed".into(),
            2 => drop(procs.pop()),
            _ => {}
        }
        procs
    });
    assert_eq!(got, [SHELL]);
    // macOS hides the environment of its shells.
    let got = over_looks(MINUTE, |n| {
        let mut procs = lost_shell(&gone, n);
        procs[0].what.session = None;
        procs[0].cwd = Some("/Users/me/app/.claude/worktrees/fix".into());
        procs
    });
    assert_eq!(got, [SHELL]);
}

#[test]
fn a_waiting_shell_stays_when_its_file_may_come_or_it_does_more() {
    let temp = tempfile::tempdir().unwrap();
    let gone = temp.path().join(".tmpAbC123");
    let spared = |what: &str, change: &dyn Fn(u32, &mut Vec<Proc>)| {
        let got = over_looks(MINUTE, |n| {
            let mut procs = lost_shell(&gone, n);
            change(n, &mut procs);
            procs
        });
        assert!(got.is_empty(), "{what}");
    };
    spared("its folder is there", &|_, p| {
        p[0].what.waits_in = Some(temp.path().to_owned());
    });
    spared("the volume is away", &|_, p| {
        p[0].what.waits_in = Some(temp.path().join("away/.tmpAbC123"));
    });
    spared("what started it runs", &|_, p| {
        p[0].ppid = 5;
        p.push(proc(5, 1, "cargo", "live"));
    });
    spared("no session's", &|_, p| p[0].what.session = None);
    spared("a session's own command", &|_, p| p[0].what.wrapper = true);
    spared("something works under it", &|_, p| {
        p.push(proc(50, SHELL, "rsync", "live"));
    });
    spared("it worked a while ago", &|n, p| {
        if n == 10 {
            p.push(proc(50, SHELL, "rsync", "live"));
        }
    });
    spared("one long sleep", &|_, p| {
        p[1] = proc(100, SHELL, "sleep", "live")
    });
    spared("a script under it", &|_, p| {
        p[1] = proc(100, SHELL, "bash", "live")
    });
    spared("it was never seen to pause", &|_, p| p.truncate(1));
    spared("it waits for nothing known", &|_, p| {
        p[0].what.waits_in = None
    });
    // What it writes to can't be told: there is no such process.
    let real = Reaper::default().feeds_nobody;
    assert!(looked_over(real, MINUTE, |n| lost_shell(&gone, n)).is_empty());
    // Looks that don't follow each other say nothing of the time between.
    assert!(over_looks(5 * MINUTE, |n| lost_shell(&gone, n)).is_empty());
}

/// A shell of [`left_waiting`]'s, stopped when dropped, before its folder goes.
struct Left {
    pid: u32,
    _temp: tempfile::TempDir,
}

impl Drop for Left {
    fn drop(&mut self) {
        // SAFETY: a plain kill of the shell this test started, which ends only by it.
        unsafe { libc::kill(self.pid as libc::pid_t, libc::SIGKILL) };
    }
}

/// A real shell with nobody over it that waits for a file in a folder that isn't there, and
/// writes to `output`.
fn left_waiting(output: &str) -> Left {
    use std::process::{Command, Stdio};
    let temp = tempfile::Builder::new()
        .prefix("look-")
        .tempdir_in("/tmp")
        .unwrap();
    let cwd = temp.path().join(".claude/worktrees/fix");
    std::fs::create_dir_all(&cwd).unwrap();
    let file = temp.path().join(".tmpAbC123/go");
    let wait = format!("while [ ! -e {} ]; do sleep 0.01; done", file.display());
    // The limit ends it by itself should this test be killed, or panic before it knows the pid.
    let own = "ulimit -t 60; echo $$ > pid.new; mv pid.new pid; exec /bin/sh -c \"$1\"";
    let start = format!("/bin/sh -c '{own}' sh \"$1\" 2>/dev/null {output} &");
    // The shell between ends, and leaves it to nobody.
    let ok = Command::new("/bin/sh")
        .args(["-c", &start, "sh", &wait])
        .current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let since = Instant::now();
    let pid = loop {
        match std::fs::read_to_string(cwd.join("pid")) {
            Ok(pid) => break pid,
            Err(e) if since.elapsed() > Duration::from_secs(20) => panic!("{e}"),
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    };
    Left {
        pid: pid.trim().parse().unwrap(),
        _temp: temp,
    }
}

/// Whether [`Reaper::plan`] stops `left` in looks a minute apart, which pass quickly here.
fn is_stopped(left: &Left) -> bool {
    let mut eyes = crate::fleet::agent::usage::Eyes::default();
    let mut reaper = Reaper::default();
    let start = Instant::now();
    let mut n = 0;
    // Time enough for a busy machine, where the same pause may be seen twice.
    while start.elapsed() < Duration::from_secs(30) {
        let mut procs = eyes.look();
        procs.retain(|p| p.pid == left.pid || p.ppid == left.pid);
        // The user's systemd takes it in on Linux; it isn't among these.
        let shell = procs.iter_mut().find(|p| p.pid == left.pid);
        shell.expect("it runs").ppid = 1;
        let plan = reaper.plan(&procs, &sessions(), |_| None, start + MINUTE * n, NOW);
        if let Some(stop) = plan.stops.first() {
            assert_eq!(stop.id.0, left.pid);
            assert!(n >= 30, "after {n} minutes");
            return true;
        }
        let seen = reaper.lost.values().next();
        if seen.is_some_and(|l| l.last - l.since >= LOST_FOR && l.pauses >= LOST_LOOKS) {
            // Everything holds but what it writes to.
            return false;
        }
        n += 1;
        std::thread::sleep(Duration::from_millis(40));
    }
    panic!("not found waiting in {n} looks");
}

#[test]
fn a_real_shell_left_waiting_is_stopped() {
    assert!(is_stopped(&left_waiting("> /dev/null")));
}

/// `(wait) | ./serve`: the server reads from it, and may end when it does.
#[test]
fn a_real_shell_that_feeds_another_program_stays() {
    assert!(!is_stopped(&left_waiting("| cat")));
}
