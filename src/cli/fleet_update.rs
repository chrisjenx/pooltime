//! `pooltime fleet update`: ask the fleet server to update its host and hurry every agent, then
//! follow the machines until they are on the fleet's version
//! (`docs/superpowers/specs/2026-12-19-fleet-update-command-design.md`). What each machine's
//! line says, and when it is all done, is [`Watch`], a pure function of what the server says.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::fleet::proto::{
    MachineInfo, RolloutStatus, SelfUpdateAttempt, ServerUpdate, Snapshot, UpdateProblem,
    UpdateState,
};
use crate::version::Version;

/// A machine missing from the server's list this long (it restarted and the machine hasn't
/// reported since) counts as offline.
pub const MISSING_FOR: Duration = Duration::from_secs(2 * 60);
/// How long nothing may get on ([`Progress`]) before the stragglers are listed: machines go one at
/// a time, so the whole takes as long as there are machines.
pub const GIVE_UP: Duration = Duration::from_secs(20 * 60);
/// The server unreachable this long in a row (it should be back within seconds of a restart).
pub const UNREACHABLE_FOR: Duration = Duration::from_secs(2 * 60);
pub const POLL_EVERY: Duration = Duration::from_secs(3);

/// Where one watched machine stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Machine {
    /// Still on its way; why.
    Waiting(String),
    /// On the target (or past it).
    Done(String),
    /// Not waited for, and not a failure (offline, auto-update off).
    Skipped(String),
    /// It tried and couldn't, or can't.
    Failed(String),
}

impl Machine {
    pub fn finished(&self) -> bool {
        !matches!(self, Machine::Waiting(_))
    }

    pub fn line(&self) -> &str {
        match self {
            Machine::Waiting(s) | Machine::Done(s) | Machine::Skipped(s) | Machine::Failed(s) => s,
        }
    }
}

/// What counts as getting on: a line that was not there before. One that comes back doesn't: a
/// machine that is tried again and again would keep the command waiting for ever.
#[derive(Default)]
pub struct Progress(std::collections::BTreeSet<String>);

impl Progress {
    /// Whether any of these is new.
    pub fn seen<'a>(&mut self, lines: impl Iterator<Item = &'a str>) -> bool {
        let before = self.0.len();
        self.0.extend(lines.map(str::to_owned));
        self.0.len() > before
    }
}

/// Where the server stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Server {
    Waiting(String),
    Done(String),
    Failed(String),
}

/// What is being followed: the machines listed before the update began, and when it began.
pub struct Watch {
    pub machines: Vec<String>,
    /// The nudge the server recorded (unix ms): attempts after it are this update's.
    pub since_ms: u64,
    /// The server was asked to update itself (`updating`/`restarting`).
    pub server_moves: bool,
    /// The machines that were online when it began.
    pub online: std::collections::BTreeSet<String>,
    missing: BTreeMap<String, Instant>,
}

impl Watch {
    pub fn new(machines: Vec<String>, since_ms: u64, server_moves: bool) -> Watch {
        Watch {
            machines,
            since_ms,
            server_moves,
            online: Default::default(),
            missing: BTreeMap::new(),
        }
    }

    /// The server's state from its status.
    pub fn server(&self, st: &ServerUpdate) -> Server {
        let target = st.target.as_deref().unwrap_or("?");
        let at = |v: &str| Version::parse(v);
        let behind = matches!(
            (at(&st.running), st.target.as_deref().and_then(at)),
            (Some(r), Some(t)) if r < t
        );
        if !self.server_moves {
            // It can't move: machines follow its version, but the fleet isn't on the newest.
            return if behind {
                Server::Failed(format!(
                    "server {}: behind {target}, and it can't update itself (see above)",
                    st.running
                ))
            } else {
                Server::Done(format!("server {} ✓", st.running))
            };
        }
        // On the target is done, even after a failed attempt (restarted by hand meanwhile).
        if !behind && st.target.as_deref().and_then(at).is_some() && at(&st.running).is_some() {
            return Server::Done(format!("server {} ✓", st.running));
        }
        if let Some(a) = self.failed_attempt(st) {
            return Server::Failed(format!("server: self-update failed: {}", a.result));
        }
        Server::Waiting(format!("server {} → {target}: updating…", st.running))
    }

    /// This update's self-update of the server, when it failed.
    fn failed_attempt<'a>(&self, st: &'a ServerUpdate) -> Option<&'a SelfUpdateAttempt> {
        st.attempt
            .as_ref()
            .filter(|a| a.at_ms >= self.since_ms && !a.ok)
    }

    /// The version machines go to: the pin; under `latest` the newest release; under `server`
    /// the server's new version when it is moving (agents are told its old one until it
    /// restarts), else its own. A server whose self-update failed keeps running, and telling
    /// agents, its old version: they stay there, so that is what they are waited for.
    pub fn agents_target(&self, st: &ServerUpdate) -> Option<Version> {
        use crate::fleet::proto::TargetPolicy;
        let v = match st.policy {
            TargetPolicy::Pinned => st.agents_target.as_deref(),
            TargetPolicy::Server if !self.server_moves || self.failed_attempt(st).is_some() => {
                st.agents_target.as_deref()
            }
            _ => st.target.as_deref(),
        };
        v.and_then(Version::parse)
    }

    /// Each watched machine's state, from the server's list at `now`.
    pub fn machines(
        &mut self,
        target: Option<&Version>,
        list: &[MachineInfo],
        rollout: Option<&RolloutStatus>,
        now: Instant,
    ) -> Vec<(String, Machine)> {
        let mut out = Vec::new();
        for name in self.machines.clone() {
            let m = list.iter().find(|m| m.name == name);
            let state = match m {
                None => {
                    let since = *self.missing.entry(name.clone()).or_insert(now);
                    if now.duration_since(since) >= MISSING_FOR {
                        Machine::Skipped(format!("{name}: offline (updates when it reports)"))
                    } else {
                        Machine::Waiting(format!("{name}: not reported since the server restarted"))
                    }
                }
                // A restarted server lists a machine as offline until it reports.
                Some(m)
                    if !m.online
                        && self.online.contains(&name)
                        && now.duration_since(*self.missing.entry(name.clone()).or_insert(now))
                            < MISSING_FOR =>
                {
                    let waits = Machine::Waiting(format!("{name}: not connected just now"));
                    in_turn(waits, m, target, rollout)
                }
                Some(m) => {
                    if m.online {
                        self.missing.remove(&name);
                    }
                    in_turn(self.machine(m, target), m, target, rollout)
                }
            };
            out.push((name, state));
        }
        out
    }

    /// How many open `pooltime ssh` connections this update ends, for the owner: all of them
    /// when the server restarts and can't keep them, else those to the machines whose agents
    /// restart. `None` when there are none.
    pub fn ssh_cut(&self, st: &ServerUpdate, snap: &Snapshot) -> Option<String> {
        let relayed = snap.ssh_sessions.len();
        if self.server_moves && !st.keeps_ssh {
            return (relayed > 0).then(|| {
                format!(
                    "this ends every open `pooltime ssh` connection ({relayed}), copies included: \
                     the fleet server's restart cuts them"
                )
            });
        }
        let target = self.agents_target(st);
        let cut: Vec<(&str, usize)> = snap
            .machines
            .iter()
            .filter(|m| matches!(self.machine(m, target.as_ref()), Machine::Waiting(_)))
            .map(|m| {
                // The agent's count is some seconds old (none from an older one), and the server
                // sees only what it relays itself: the larger of the two.
                let seen = snap.ssh_sessions.iter().filter(|s| s.machine == m.name);
                let said = m.ssh_open.unwrap_or(0) as usize;
                (m.name.as_str(), seen.count().max(said))
            })
            .filter(|(_, n)| *n > 0)
            .collect();
        let total: usize = cut.iter().map(|(_, n)| n).sum();
        (total > 0).then(|| {
            let each: Vec<String> = cut.iter().map(|(m, n)| format!("{n} to {m}")).collect();
            format!(
                "this ends {total} open `pooltime ssh` connection{}, copies included: {}",
                if total == 1 { "" } else { "s" },
                each.join(", ")
            )
        })
    }

    fn machine(&self, m: &MachineInfo, target: Option<&Version>) -> Machine {
        let name = &m.name;
        let version = m.pooltime_version.as_deref().and_then(Version::parse);
        if !m.online {
            return Machine::Skipped(format!("{name}: offline (updates when it reports)"));
        }
        let (Some(target), Some(version)) = (target, version.as_ref()) else {
            return Machine::Skipped(format!("{name}: doesn't report its version (an old agent)"));
        };
        if version >= target {
            return Machine::Done(format!("{name}: {version} ✓"));
        }
        let Some(u) = m.update.as_ref() else {
            return Machine::Skipped(format!(
                "{name}: {version}, too old to update itself: update it on the machine"
            ));
        };
        if !u.auto_update || u.state == UpdateState::Off {
            return Machine::Skipped(format!("{name}: {version}, auto-update off"));
        }
        let detail = u.detail.as_deref().unwrap_or("");
        let recent = u.attempt_ms.is_some_and(|t| t >= self.since_ms);
        match u.state {
            UpdateState::Blocked => {
                Machine::Failed(format!("{name}: {version}, can't update: {detail}"))
            }
            UpdateState::Failed if recent => {
                Machine::Failed(format!("{name}: {version}, update failed: {detail}"))
            }
            UpdateState::Deferred => {
                Machine::Waiting(format!("{name}: {version} → {target}: waiting ({detail})"))
            }
            UpdateState::Behind if !detail.is_empty() => {
                Machine::Waiting(format!("{name}: {version} → {target}: {detail}"))
            }
            _ => Machine::Waiting(format!("{name}: {version} → {target}: updating…")),
        }
    }
}

/// What an update that stopped waits for.
pub fn what_next(r: &RolloutStatus) -> Option<String> {
    let release = match r.pinned {
        true => "or another version is pinned",
        false => "or a newer release comes out",
    };
    r.stopped.as_ref().map(|m| {
        format!(
            "nothing more happens until {m} runs {} after all, you run pooltime fleet update \
             again, {release}",
            r.target
        )
    })
}

/// The whole of what went wrong, on one line.
fn problem_line(p: &UpdateProblem) -> String {
    let mut s = p.title();
    if let Some(still) = p.still() {
        s.push_str(&format!(", {still}"));
    }
    if let Some(why) = &p.reason {
        s.push_str(&format!(": {why}"));
    }
    if p.offline {
        s.push_str(&format!("; check that it is on, then {}", p.todo()));
    }
    s
}

/// What `m`'s line says given whose turn it is: one still on its way waits for its turn, or stays
/// where it is because the update stopped.
fn in_turn(
    said: Machine,
    m: &MachineInfo,
    target: Option<&Version>,
    rollout: Option<&RolloutStatus>,
) -> Machine {
    // (The server may not have moved on to this target yet.)
    let about = |r: &&RolloutStatus| target.is_some_and(|t| r.target == t.to_string());
    let Some(r) = rollout.filter(about) else {
        return said;
    };
    let (name, on) = (&m.name, m.pooltime_version.as_deref().unwrap_or("?"));
    // Also one that is offline now: that is how it failed.
    if r.stopped.as_ref() == Some(name) && !matches!(said, Machine::Done(_)) {
        if let Some(p) = UpdateProblem::of(r, std::slice::from_ref(m), Vec::new()) {
            return Machine::Failed(problem_line(&p));
        }
    }
    // Away in its turn: it restarts, or the server will say that it failed.
    if !m.online && r.turn.as_ref() == Some(name) {
        return Machine::Waiting(format!("{name}: offline in its turn, waiting for it"));
    }
    if !matches!(said, Machine::Waiting(_)) {
        return said;
    }
    if let Some(s) = &r.stopped {
        return Machine::Skipped(format!("{name}: stays on {on}, waits for {s}"));
    }
    if let Some(why) = r.passed.get(name) {
        return Machine::Waiting(format!("{name}: {on}, tried again later: {why}"));
    }
    match &r.turn {
        Some(t) if t == name => said,
        Some(t) => Machine::Waiting(format!("{name}: {on}, waits for its turn (now {t})")),
        None => Machine::Waiting(format!("{name}: {on}, waits for its turn")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::{MachineUpdate, SelfUpdateAttempt};

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    fn m(name: &str, version: &str, state: UpdateState) -> MachineInfo {
        MachineInfo {
            name: name.into(),
            online: true,
            pooltime_version: Some(version.into()),
            update: Some(MachineUpdate {
                auto_update: true,
                state,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn an_empty_list_after_the_restart_is_not_done() {
        let mut w = Watch::new(vec!["a".into(), "b".into()], 100, true);
        let t0 = Instant::now();
        let got = w.machines(Some(&v("1.24.0")), &[], None, t0);
        assert!(got.iter().all(|(_, s)| !s.finished()), "{got:?}");
        // One comes back updated, the other never does: offline after a while.
        let list = [m("a", "1.24.0", UpdateState::Updated)];
        let got = w.machines(Some(&v("1.24.0")), &list, None, t0 + MISSING_FOR);
        assert!(matches!(got[0].1, Machine::Done(_)));
        assert!(matches!(&got[1].1, Machine::Skipped(s) if s.contains("offline")));
    }

    #[test]
    fn machine_states() {
        let w = Watch::new(vec![], 100, true);
        let t = v("1.24.0");
        let st = |m: &MachineInfo| w.machine(m, Some(&t));
        // Homebrew overshoot counts.
        assert!(matches!(
            st(&m("a", "1.24.1", UpdateState::Current)),
            Machine::Done(_)
        ));
        assert!(matches!(
            st(&m("a", "1.23.0", UpdateState::Behind)),
            Machine::Waiting(_)
        ));
        // An install in progress says which step runs.
        let mut installing = m("a", "1.23.0", UpdateState::Behind);
        installing.update.as_mut().unwrap().detail =
            Some("running `brew upgrade` (up to 30 min)".into());
        match st(&installing) {
            Machine::Waiting(line) => assert_eq!(
                line,
                "a: 1.23.0 → 1.24.0: running `brew upgrade` (up to 30 min)"
            ),
            _ => panic!("an install in progress is waited for"),
        }
        let mut off = m("a", "1.23.0", UpdateState::Off);
        assert!(matches!(st(&off), Machine::Skipped(_)));
        off.update.as_mut().unwrap().state = UpdateState::Current;
        off.update.as_mut().unwrap().auto_update = false;
        assert!(matches!(st(&off), Machine::Skipped(_)));
        assert!(matches!(
            st(&m("a", "1.23.0", UpdateState::Blocked)),
            Machine::Failed(_)
        ));
        // A failure from before this update is old news: still waiting for this one.
        let mut failed = m("a", "1.23.0", UpdateState::Failed);
        failed.update.as_mut().unwrap().attempt_ms = Some(50);
        assert!(matches!(st(&failed), Machine::Waiting(_)));
        failed.update.as_mut().unwrap().attempt_ms = Some(150);
        assert!(matches!(st(&failed), Machine::Failed(_)));
        let mut old = m("a", "1.10.0", UpdateState::Current);
        old.update = None;
        assert!(matches!(st(&old), Machine::Skipped(_)));
        let mut gone = m("a", "1.23.0", UpdateState::Behind);
        gone.online = false;
        assert!(matches!(st(&gone), Machine::Skipped(_)));
    }

    #[test]
    fn machines_wait_for_their_turn_and_stay_when_it_stopped() {
        let mut w = Watch::new(vec!["a".into(), "b".into()], 100, true);
        let list = [
            m("a", "1.23.0", UpdateState::Behind),
            m("b", "1.23.0", UpdateState::Current),
        ];
        let mut r = RolloutStatus {
            target: "1.24.0".into(),
            turn: Some("a".into()),
            ..Default::default()
        };
        let t = v("1.24.0");
        let mut lines = |r: &RolloutStatus| -> Vec<Machine> {
            w.machines(Some(&t), &list, Some(r), Instant::now())
                .into_iter()
                .map(|x| x.1)
                .collect()
        };
        let got = lines(&r);
        assert_eq!(got[0].line(), "a: 1.23.0 → 1.24.0: updating…");
        assert_eq!(got[1].line(), "b: 1.23.0, waits for its turn (now a)");
        assert!(!got[1].finished());
        r.turn = None;
        r.stopped = Some("a".into());
        r.why = Some("no".into());
        let got = lines(&r);
        assert_eq!(
            got,
            [
                Machine::Failed("a: update to 1.24.0 failed, still on 1.23.0: no".into()),
                Machine::Skipped("b: stays on 1.23.0, waits for a".into()),
            ]
        );
        // Passed over before it stopped: nobody tries it again now.
        r.passed.insert("b".into(), "no".into());
        assert!(matches!(&lines(&r)[1], Machine::Skipped(l) if l.contains("waits for a")));
        r.passed.clear();
        // About the version before: it says nothing about this one yet.
        r.target = "1.23.0".into();
        assert!(!lines(&r)[1].finished());
        r.target = "1.24.0".into();
        // It failed by going offline: still a failure, not a machine nobody waits for.
        let mut away = list[0].clone();
        away.online = false;
        let said = w.machines(Some(&t), &[away], Some(&r), Instant::now());
        let line = "a: update to 1.24.0 failed, still on 1.23.0: no";
        assert_eq!(said[0].1, Machine::Failed(line.into()));
        r.away = true;
        r.why = Some(crate::fleet::proto::OFFLINE_SINCE_UPDATE.into());
        let mut away = list[0].clone();
        away.online = false;
        // As an older server says it.
        r.away = false;
        let said = w.machines(Some(&t), &[away], Some(&r), Instant::now());
        assert_eq!(
            what_next(&r).unwrap(),
            "nothing more happens until a runs 1.24.0 after all, you run pooltime fleet update \
             again, or a newer release comes out"
        );
        let line = "a: offline since its update to 1.24.0; check that it is on, then run \
                    pooltime agent doctor on it";
        assert_eq!(said[0].1, Machine::Failed(line.into()));
    }

    #[test]
    fn a_machine_tried_again_and_again_is_no_progress() {
        let mut p = Progress::default();
        assert!(p.seen(["server", "a: updating"].into_iter()));
        assert!(p.seen(["server", "a: later"].into_iter()));
        for l in ["a: updating", "a: later", "a: updating"] {
            assert!(!p.seen(["server", l].into_iter()));
        }
        assert!(p.seen(["server", "a: done"].into_iter()));
    }

    #[test]
    fn machines_that_were_online_are_waited_for_when_the_restarted_server_lists_them_offline() {
        let mut w = Watch::new(vec!["a".into(), "b".into()], 100, true);
        w.online = ["a".to_owned()].into();
        let mut list = [
            m("a", "1.23.0", UpdateState::Current),
            m("b", "1.23.0", UpdateState::Current),
        ];
        list.iter_mut().for_each(|m| m.online = false);
        let (t, t0) = (v("1.24.0"), Instant::now());
        let got = w.machines(Some(&t), &list, None, t0);
        assert!(!got[0].1.finished() && got[1].1.finished(), "{got:?}");
        let mut r = RolloutStatus {
            target: "1.24.0".into(),
            turn: Some("a".into()),
            ..Default::default()
        };
        // Away in its own turn: the server says when that is a failure.
        let later = t0 + MISSING_FOR;
        assert!(!w.machines(Some(&t), &list, Some(&r), later)[0].1.finished());
        r.turn = None;
        assert!(w.machines(Some(&t), &list, Some(&r), later)[0].1.finished());
    }

    #[test]
    fn it_says_which_ssh_connections_it_ends() {
        use crate::fleet::proto::SshSessionInfo;
        let ssh = |machine: &str| SshSessionInfo {
            machine: machine.into(),
            from: "machine laptop".into(),
            since_ms: 1,
        };
        let mut st = ServerUpdate {
            running: "1.23.0".into(),
            target: Some("1.24.0".into()),
            keeps_ssh: true,
            ..Default::default()
        };
        let mut snap = Snapshot {
            machines: vec![
                // Two the server that serves now relays none of (an earlier one carries them).
                m("a", "1.23.0", UpdateState::Current),
                // An older agent doesn't say.
                m("b", "1.23.0", UpdateState::Current),
                // On the target already: its agent doesn't restart.
                m("c", "1.24.0", UpdateState::Current),
                m("off", "1.23.0", UpdateState::Off),
            ],
            ..Default::default()
        };
        let w = Watch::new(vec![], 0, true);
        assert_eq!(w.ssh_cut(&st, &snap), None);
        snap.machines[0].ssh_open = Some(2);
        snap.machines[2].ssh_open = Some(5);
        snap.machines[3].ssh_open = Some(1);
        snap.ssh_sessions = vec![ssh("b"), ssh("c")];
        assert_eq!(
            w.ssh_cut(&st, &snap).unwrap(),
            "this ends 3 open `pooltime ssh` connections, copies included: 2 to a, 1 to b"
        );
        // One opened since the agent's last report counts.
        snap.machines[0].ssh_open = Some(0);
        snap.ssh_sessions.push(ssh("a"));
        assert!(w.ssh_cut(&st, &snap).unwrap().ends_with("1 to a, 1 to b"));
        snap.ssh_sessions.pop();
        snap.machines[0].ssh_open = Some(2);
        // A server that can't keep them cuts all it relays when it restarts, and only then.
        st.keeps_ssh = false;
        let all = w.ssh_cut(&st, &snap).unwrap();
        assert!(all.contains("every open") && all.contains("(2)"), "{all}");
        st.running = "1.24.0".into();
        st.agents_target = Some("1.24.0".into());
        let w = Watch::new(vec![], 0, false);
        assert!(w.ssh_cut(&st, &snap).unwrap().contains("ends 3 open"));
    }

    #[test]
    fn server_states() {
        let w = Watch::new(vec![], 100, true);
        let mut st = ServerUpdate {
            running: "1.23.1".into(),
            target: Some("1.24.0".into()),
            ..Default::default()
        };
        assert!(matches!(w.server(&st), Server::Waiting(_)));
        // An earlier failed attempt isn't this one's.
        st.attempt = Some(SelfUpdateAttempt {
            at_ms: 50,
            ok: false,
            ..Default::default()
        });
        assert!(matches!(w.server(&st), Server::Waiting(_)));
        st.attempt.as_mut().unwrap().at_ms = 150;
        assert!(matches!(w.server(&st), Server::Failed(_)));
        st.attempt = None;
        st.running = "1.24.0".into();
        assert!(matches!(w.server(&st), Server::Done(_)));
        // Agents follow the server: its new version while it moves, though they are still told
        // its old one.
        st.agents_target = Some("1.23.1".into());
        st.target = Some("1.25.0".into());
        assert_eq!(w.agents_target(&st), Some(v("1.25.0")));
        let still = Watch::new(vec![], 100, false);
        assert_eq!(still.agents_target(&st), Some(v("1.23.1")));
        // A pin is what agents are told.
        st.policy = crate::fleet::proto::TargetPolicy::Pinned;
        st.agents_target = Some("1.24.0".into());
        assert_eq!(w.agents_target(&st), Some(v("1.24.0")));
        // `latest`: the newest release.
        st.policy = crate::fleet::proto::TargetPolicy::Latest;
        st.agents_target = None;
        assert_eq!(still.agents_target(&st), Some(v("1.25.0")));
        // Not moving: done at once when it is on the newest, a failure when it is behind.
        let w = Watch::new(vec![], 100, false);
        st.running = "1.25.0".into();
        assert!(matches!(w.server(&st), Server::Done(_)));
        st.running = "1.24.0".into();
        assert!(matches!(w.server(&st), Server::Failed(_)));
    }

    #[test]
    fn a_failed_server_self_update_keeps_agents_on_its_old_version() {
        // Under `server`, agents are told the version the server runs. Its self-update installed
        // 1.25.0 but it never restarted: agents stay on 1.24.0, so they aren't waited for past it.
        let w = Watch::new(vec![], 100, true);
        let mut st = ServerUpdate {
            running: "1.24.0".into(),
            target: Some("1.25.0".into()),
            agents_target: Some("1.24.0".into()),
            policy: crate::fleet::proto::TargetPolicy::Server,
            attempt: Some(SelfUpdateAttempt {
                at_ms: 150,
                ok: false,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(matches!(w.server(&st), Server::Failed(_)));
        assert_eq!(w.agents_target(&st), Some(v("1.24.0")));
        let on_old = m("a", "1.24.0", UpdateState::Current);
        assert!(matches!(
            w.machine(&on_old, w.agents_target(&st).as_ref()),
            Machine::Done(_)
        ));
        // An earlier failure isn't this update's: agents still head for the new version.
        st.attempt.as_mut().unwrap().at_ms = 50;
        assert_eq!(w.agents_target(&st), Some(v("1.25.0")));
        // Restarted onto the new version by hand during the watch: done, and agents are told it.
        st.running = "1.25.0".into();
        st.agents_target = Some("1.25.0".into());
        assert!(matches!(w.server(&st), Server::Done(_)));
        assert_eq!(w.agents_target(&st), Some(v("1.25.0")));
        st.running = "1.24.0".into();
        st.agents_target = Some("1.24.0".into());
        // A pin is what agents go to, failed self-update or not.
        st.policy = crate::fleet::proto::TargetPolicy::Pinned;
        st.agents_target = Some("1.25.0".into());
        assert_eq!(w.agents_target(&st), Some(v("1.25.0")));
        // `latest` doesn't follow the server: agents go to the newest release regardless.
        st.attempt.as_mut().unwrap().at_ms = 150;
        st.policy = crate::fleet::proto::TargetPolicy::Latest;
        st.agents_target = None;
        assert_eq!(w.agents_target(&st), Some(v("1.25.0")));
    }
}
