use super::*;
use crate::fleet::agent::usage::What;

const NOW: u64 = 1_000_000_000;
const MIN: Duration = Duration::from_secs(60);

fn proc(pid: u32, ppid: u32, kind: &str) -> Proc {
    Proc {
        pid,
        ppid,
        start_id: 1,
        started_ms: NOW - 8 * 3600 * 1000,
        what: What {
            kind: kind.into(),
            wrapper: kind == "zsh",
            ..What::default()
        },
        ..Proc::default()
    }
}

fn sessions(servers: &[&str]) -> HashMap<u32, Running> {
    let running = Running {
        session: "s1".into(),
        profile: "mine".into(),
        servers: servers.iter().map(|s| (*s).into()).collect(),
    };
    [(10, running)].into()
}

/// Claude Code (10) running a command (20) with these under it.
fn command(runs: &[&str]) -> Vec<Proc> {
    let mut out = vec![proc(10, 1, "claude"), proc(20, 10, "zsh")];
    out.extend(runs.iter().zip(21..).map(|(k, pid)| proc(pid, 20, k)));
    out
}

/// Looks every minute for `minutes`, the command using `ms_per_min` of processor time.
fn follow(w: &mut Watch, t0: Instant, procs: &[Proc], minutes: u32, ms_per_min: u64) -> Vec<Stuck> {
    let mut procs = procs.to_vec();
    let mut last = Vec::new();
    for m in 0..=minutes {
        last = w.look(&procs, &sessions(&["node"]), t0 + MIN * m, NOW);
        procs[1].child_ns += ms_per_min * 1_000_000;
    }
    last
}

#[test]
fn a_command_that_does_nothing_for_two_hours_is_told_once() {
    let mut w = Watch::default();
    let t0 = Instant::now();
    let procs = command(&["sleep", "gh"]);
    assert_eq!(follow(&mut w, t0, &procs, 119, 0), []);
    let got = follow(&mut w, t0, &procs, 120, 0);
    assert_eq!(got.len(), 1);
    assert_eq!(
        (got[0].session.as_str(), got[0].profile.as_str()),
        ("s1", "mine")
    );
    assert_eq!(got[0].runs, ["gh", "sleep"]);
    let text = got[0].text();
    assert!(
        text.contains("has run for 8h") && text.contains("process 20."),
        "{text}"
    );
    assert!(text.contains("It now runs: gh, sleep."), "{text}");
    w.told(got[0].id);
    assert_eq!(follow(&mut w, t0, &procs, 300, 0), []);
}

#[test]
fn a_slow_poll_is_stuck_and_a_build_is_not() {
    let procs = command(&["sleep"]);
    // `gh` every 30 seconds: some 300 ms a minute, half a percent of a core.
    let polls = follow(&mut Watch::default(), Instant::now(), &procs, 121, 300);
    assert_eq!(polls.len(), 1);
    let builds = follow(&mut Watch::default(), Instant::now(), &procs, 600, 5_000);
    assert_eq!(builds, []);
}

#[test]
fn tunnels_servers_and_commands_of_no_session_are_left_alone() {
    let quiet = |procs: &[Proc]| follow(&mut Watch::default(), Instant::now(), procs, 200, 0);
    assert_eq!(quiet(&command(&["ssh"])), []);
    // It listens on a port.
    assert_eq!(quiet(&command(&["node"])), []);
    let mut other = command(&["sleep"]);
    other[0].pid = 11;
    other[1].ppid = 11;
    assert_eq!(quiet(&other), []);
    // A shell that isn't a command's.
    let mut own = command(&["sleep"]);
    own[1].what.wrapper = false;
    assert_eq!(quiet(&own), []);
}

#[test]
fn a_subshell_is_part_of_its_command() {
    let mut procs = command(&["cut"]);
    procs.push(proc(30, 20, "zsh"));
    let got = follow(&mut Watch::default(), Instant::now(), &procs, 200, 0);
    assert_eq!(got.iter().map(|s| s.id.0).collect::<Vec<_>>(), [20]);
    assert_eq!(got[0].runs, ["cut"]);
}

#[test]
fn what_was_told_outlasts_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    Watch::load(dir.path()).told((20, 1));
    let procs = command(&["sleep"]);
    let mut w = Watch::load(dir.path());
    assert_eq!(follow(&mut w, Instant::now(), &procs, 200, 0), []);
    // The same pid later is another process.
    let mut later = procs.clone();
    later[1].start_id = 2;
    assert_eq!(follow(&mut w, Instant::now(), &later, 200, 0).len(), 1);
}
