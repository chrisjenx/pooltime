//! One machine first: which machine may go to the fleet's version now
//! (`docs/superpowers/specs/2026-12-25-safe-upgrades-design.md`).
//!
//! Every agent goes to the version its report's answer names, so a new one named to all would
//! put a bad release on every machine at once. Here one machine at a time has the turn; the
//! others are told the version they already run (which older agents understand too) and why they
//! wait. The turn goes on once its machine has run the new version for [`STEADY_FOR`]. The first
//! failure stops it, until the target changes or `pooltime fleet update` is run again.
//!
//! [`Rollout::step`] is a function of what machines report and the time; `rollout.json` in the
//! fleet dir keeps the state, so a restarted server (its own update restarts it) carries on.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::fleet::proto::{MachineInfo, MachineLocation, RolloutStatus, UpdateState};
use crate::version::Version;

pub const FILE: &str = "rollout.json";
/// How long a machine has to be online on the new version before the next one goes.
pub const STEADY_FOR: Duration = Duration::from_secs(60);
/// How long a machine that began its update may be away before that is a failure.
pub const BACK_WITHIN: Duration = Duration::from_secs(10 * 60);
/// How long an update that has begun may take in all (the downloads, the install, the pool's
/// move and running answers have limits of their own, which add up to less).
pub const DONE_WITHIN: Duration = Duration::from_secs(45 * 60);
/// How long a server that just started waits before it gives the first turn, so that it doesn't
/// go to whichever machine happened to report first.
pub const FIRST_AFTER: Duration = Duration::from_secs(60);

/// The machine that may update now.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Turn {
    machine: String,
    /// Its last attempt when it got the turn: another one is this turn's. (Its own clock, so
    /// never compared with the server's.)
    before: Option<u64>,
    /// When the server first saw this turn's attempt.
    began_ms: Option<u64>,
    /// Since when it has been offline, while it is.
    away_ms: Option<u64>,
    /// Since when it has been online on the target.
    up_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Stopped {
    machine: String,
    why: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct State {
    target: String,
    turn: Option<Turn>,
    stopped: Option<Stopped>,
    /// Machines passed over for this target, and why: they can't go there.
    passed: BTreeMap<String, String>,
    /// The `pooltime fleet update` this rollout was asked for by: its machines are hurried, also
    /// when their turn comes after the nudge has run out.
    hurry: Option<u64>,
}

/// The rollout of the fleet's version, and where it is kept.
pub struct Rollout {
    path: Option<PathBuf>,
    state: State,
}

/// The version machines go to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Goal {
    pub version: Version,
    /// Machines newer than it go back to it.
    pub pinned: bool,
}

impl Goal {
    fn wants(&self, m: &MachineInfo) -> bool {
        version(m).is_some_and(|v| v < self.version || (self.pinned && v != self.version))
    }
}

fn version(m: &MachineInfo) -> Option<Version> {
    m.pooltime_version.as_deref().and_then(Version::parse)
}

/// What one machine is told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Told {
    /// Nothing holds it.
    Go {
        hurry: Option<u64>,
    },
    Wait(String),
}

impl Rollout {
    /// The rollout kept in `dir` (`None`: in memory only).
    pub fn open(dir: Option<&Path>) -> Rollout {
        let path = dir.map(|d| d.join(FILE));
        let state = path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Rollout { path, state }
    }

    /// Take in what machines report at `now_ms`. `turns` is each machine's running turns,
    /// `nudge` the last `pooltime fleet update` while it counts, and `settled` whether machines
    /// have had the time to report to this server.
    pub fn step(
        &mut self,
        goal: &Goal,
        machines: &[MachineInfo],
        turns: &BTreeMap<String, usize>,
        nudge: Option<u64>,
        settled: bool,
        now_ms: u64,
    ) {
        let before = self.state.clone();
        self.advance(goal, machines, turns, nudge, settled, now_ms);
        if self.state != before {
            self.said(&before);
            self.save();
        }
    }

    fn advance(
        &mut self,
        goal: &Goal,
        machines: &[MachineInfo],
        turns: &BTreeMap<String, usize>,
        nudge: Option<u64>,
        settled: bool,
        now_ms: u64,
    ) {
        let s = &mut self.state;
        let target = goal.version.to_string();
        if s.target != target {
            *s = State {
                target,
                hurry: nudge,
                ..State::default()
            };
        } else if nudge.is_some() && nudge != s.hurry {
            // Asked again: what failed, and what couldn't, may try again.
            s.hurry = nudge;
            s.stopped = None;
            s.passed.clear();
        }
        if s.stopped.is_some() {
            return;
        }
        let find = |name: &str| machines.iter().find(|m| m.name == name);
        let busy = |m: &MachineInfo| turns.get(&m.name).copied().unwrap_or(0);
        if let Some(turn) = &mut s.turn {
            match judge(turn, goal, find(&turn.machine), now_ms) {
                Judged::Going => {
                    // Its turns hold it: another machine without any goes first.
                    let waits = turn.began_ms.is_none()
                        && find(&turn.machine)
                            .and_then(|m| m.update.as_ref())
                            .is_some_and(|u| u.state == UpdateState::Deferred);
                    let free = machines
                        .iter()
                        .any(|m| m.name != turn.machine && can(m, goal, &s.passed) && busy(m) == 0);
                    if !(waits && free) {
                        return;
                    }
                    s.turn = None;
                }
                Judged::Done => s.turn = None,
                Judged::Passed(why) => {
                    s.passed.insert(turn.machine.clone(), why);
                    s.turn = None;
                }
                Judged::Failed(why) => {
                    s.stopped = Some(Stopped {
                        machine: turn.machine.clone(),
                        why,
                    });
                    s.turn = None;
                    return;
                }
            }
        }
        if !settled {
            return;
        }
        let next = machines
            .iter()
            .filter(|m| can(m, goal, &s.passed))
            .min_by_key(|m| {
                let local = m.location == Some(MachineLocation::Local);
                (local, busy(m), m.name.clone())
            });
        s.turn = next.map(|m| Turn {
            machine: m.name.clone(),
            before: m.update.as_ref().and_then(|u| u.attempt_ms),
            ..Turn::default()
        });
    }

    /// What `m` is told.
    pub fn told(&self, goal: &Goal, m: &MachineInfo) -> Told {
        let s = &self.state;
        if !goal.wants(m) {
            return Told::Go { hurry: s.hurry };
        }
        if let Some(st) = &s.stopped {
            return Told::Wait(if st.machine == m.name {
                format!("its update to {} failed: {}", s.target, st.why)
            } else {
                format!("the update to {} failed on {}", s.target, st.machine)
            });
        }
        match &s.turn {
            Some(t) if t.machine == m.name => Told::Go { hurry: s.hurry },
            // It says itself why it can't, so it goes on being told where it should be.
            _ if s.passed.contains_key(&m.name) => Told::Go { hurry: s.hurry },
            Some(t) => Told::Wait(format!("{} updates first", t.machine)),
            None => Told::Wait("machines update one at a time".into()),
        }
    }

    /// For `pooltime fleet update` and views.
    pub fn status(&self) -> RolloutStatus {
        let s = &self.state;
        RolloutStatus {
            target: s.target.clone(),
            turn: s.turn.as_ref().map(|t| t.machine.clone()),
            stopped: s.stopped.as_ref().map(|x| x.machine.clone()),
            why: s.stopped.as_ref().map(|x| x.why.clone()),
        }
    }

    fn said(&self, before: &State) {
        let s = &self.state;
        if let Some(x) = s.stopped.as_ref().filter(|_| s.stopped != before.stopped) {
            tracing::warn!(
                target_version = %s.target,
                machine = %x.machine,
                "the update stops here: {}",
                x.why
            );
        }
        let on = |s: &State| s.turn.as_ref().map(|t| t.machine.clone());
        if let Some(m) = on(s).filter(|_| on(s) != on(before)) {
            tracing::info!(target_version = %s.target, machine = %m, "its turn to update");
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        let write = serde_json::to_vec_pretty(&self.state)
            .map_err(anyhow::Error::from)
            .and_then(|b| Ok(crate::fsutil::atomic_write_relaxed(path, &b, 0o600)?));
        if let Err(e) = write {
            tracing::warn!("could not save where the update is: {e:#}");
        }
    }
}

/// Whether `m` can have the turn: online, behind, and able to update itself.
fn can(m: &MachineInfo, goal: &Goal, passed: &BTreeMap<String, String>) -> bool {
    m.online
        && goal.wants(m)
        && !passed.contains_key(&m.name)
        && m.update
            .as_ref()
            .is_some_and(|u| u.auto_update && u.state != UpdateState::Off)
}

enum Judged {
    Going,
    Done,
    /// It can't go, which is no failure of the release.
    Passed(String),
    Failed(String),
}

fn judge(turn: &mut Turn, goal: &Goal, m: Option<&MachineInfo>, now_ms: u64) -> Judged {
    let over = |since: Option<u64>, d: Duration| {
        since.is_some_and(|s| u128::from(now_ms.saturating_sub(s)) >= d.as_millis())
    };
    let Some(m) = m.filter(|m| m.online) else {
        turn.up_ms = None;
        let away = *turn.away_ms.get_or_insert(now_ms);
        // It never began (a laptop was closed): the next one goes, and it when it is back.
        if turn.began_ms.is_none() {
            return Judged::Done;
        }
        return if over(Some(away), BACK_WITHIN) {
            Judged::Failed("it has been offline since its update".into())
        } else {
            Judged::Going
        };
    };
    turn.away_ms = None;
    if !goal.wants(m) {
        turn.up_ms.get_or_insert(now_ms);
        return if over(turn.up_ms, STEADY_FOR) {
            Judged::Done
        } else {
            Judged::Going
        };
    }
    turn.up_ms = None;
    let Some(u) = &m.update else {
        return Judged::Passed("too old to update itself".into());
    };
    if u.attempt_ms.is_some() && u.attempt_ms != turn.before {
        turn.began_ms.get_or_insert(now_ms);
    }
    // Installed, and waiting for its turns before it restarts (for hours, if they go on): the
    // time that takes doesn't count.
    if u.state == UpdateState::Deferred && turn.began_ms.is_some() {
        turn.began_ms = Some(now_ms);
    }
    let detail = || u.detail.clone().unwrap_or_default();
    match u.state {
        UpdateState::Blocked => Judged::Passed(detail()),
        UpdateState::Off => Judged::Passed("auto-update is off".into()),
        _ if !u.auto_update => Judged::Passed("auto-update is off".into()),
        UpdateState::Failed if turn.began_ms.is_some() => Judged::Failed(detail()),
        _ if over(turn.began_ms, DONE_WITHIN) => Judged::Failed(format!(
            "not done after {} minutes: {}",
            DONE_WITHIN.as_secs() / 60,
            detail()
        )),
        _ => Judged::Going,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::MachineUpdate;

    const MIN: u64 = 60_000;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    fn m(name: &str, version: &str) -> MachineInfo {
        MachineInfo {
            name: name.into(),
            online: true,
            pooltime_version: Some(version.into()),
            update: Some(MachineUpdate {
                auto_update: true,
                attempt_ms: Some(1),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    /// A fleet whose laptop sorts first by name, and a rollout to 2.0.0.
    struct T {
        r: Rollout,
        goal: Goal,
        list: Vec<MachineInfo>,
        turns: BTreeMap<String, usize>,
        nudge: Option<u64>,
        now: u64,
    }

    impl T {
        fn new() -> T {
            let mut laptop = m("a-laptop", "1.0.0");
            laptop.location = Some(MachineLocation::Local);
            T {
                r: Rollout::open(None),
                goal: Goal {
                    version: v("2.0.0"),
                    pinned: false,
                },
                list: vec![laptop, m("m1", "1.0.0"), m("m2", "1.0.0")],
                turns: BTreeMap::new(),
                nudge: None,
                now: 1_000_000,
            }
        }
        fn at(&mut self, name: &str) -> &mut MachineInfo {
            self.list.iter_mut().find(|m| m.name == name).unwrap()
        }
        fn update(&mut self, name: &str, state: UpdateState, attempt: u64) {
            let u = self.at(name).update.as_mut().unwrap();
            u.state = state;
            u.attempt_ms = Some(attempt);
            u.detail = Some("why".into());
        }
        /// `mins` later: who may update.
        fn after(&mut self, mins: u64) -> Vec<String> {
            self.now += mins * MIN;
            self.r.step(
                &self.goal,
                &self.list,
                &self.turns,
                self.nudge,
                true,
                self.now,
            );
            let go = |m: &&MachineInfo| {
                self.goal.wants(m) && matches!(self.r.told(&self.goal, m), Told::Go { .. })
            };
            self.list
                .iter()
                .filter(go)
                .map(|m| m.name.clone())
                .collect()
        }
        fn arrives(&mut self, name: &str) {
            self.at(name).pooltime_version = Some("2.0.0".into());
        }
    }

    #[test]
    fn remote_machines_go_first_one_by_one_and_the_laptop_last() {
        let mut t = T::new();
        assert_eq!(t.after(0), ["m1"]);
        let waits = t.r.told(&t.goal, &t.list[2]);
        assert_eq!(waits, Told::Wait("m1 updates first".into()));
        t.update("m1", UpdateState::Behind, 2);
        assert_eq!(t.after(5), ["m1"]);
        t.arrives("m1");
        // Online on it, but not for a minute yet: nobody else.
        assert!(t.after(1).is_empty());
        assert_eq!(t.after(1), ["m2"]);
        t.arrives("m2");
        t.after(1);
        assert_eq!(t.after(1), ["a-laptop"]);
        t.arrives("a-laptop");
        t.after(1);
        t.after(1);
        assert_eq!(t.r.status().turn, None);
    }

    #[test]
    fn the_least_busy_goes_first_and_one_held_by_its_turns_lets_another_go() {
        let mut t = T::new();
        t.turns.insert("m1".into(), 3);
        t.turns.insert("m2".into(), 1);
        assert_eq!(t.after(0), ["m2"]);
        t.update("m2", UpdateState::Deferred, 1);
        // The others are busy too, or the laptop is: it keeps the turn, and its 6-hour limit.
        t.turns.insert("a-laptop".into(), 1);
        assert_eq!(t.after(5), ["m2"]);
        t.turns.insert("m1".into(), 0);
        assert_eq!(t.after(5), ["m1"]);
    }

    #[test]
    fn the_first_failure_stops_it_until_asked_again_or_another_version() {
        let mut t = T::new();
        t.after(0);
        // The failure from before its turn doesn't count.
        t.update("m1", UpdateState::Failed, 1);
        assert_eq!(t.after(1), ["m1"]);
        t.update("m1", UpdateState::Failed, 2);
        assert!(t.after(1).is_empty());
        assert_eq!(t.r.status().stopped.as_deref(), Some("m1"));
        let said = |t: &T, i: usize| match t.r.told(&t.goal, &t.list[i]) {
            Told::Wait(w) => w,
            Told::Go { .. } => panic!("goes"),
        };
        assert_eq!(said(&t, 1), "its update to 2.0.0 failed: why");
        assert_eq!(said(&t, 2), "the update to 2.0.0 failed on m1");
        assert!(t.after(600).is_empty());
        // `pooltime fleet update`: m1 again, hurried, also once the nudge itself has run out.
        t.nudge = Some(77);
        assert_eq!(t.after(1), ["m1"]);
        t.nudge = None;
        t.after(40);
        assert_eq!(t.r.told(&t.goal, &t.list[1]), Told::Go { hurry: Some(77) });
        t.update("m1", UpdateState::Failed, 3);
        assert!(t.after(1).is_empty());
        t.goal.version = v("2.0.1");
        assert_eq!(t.after(1), ["m1"]);
    }

    #[test]
    fn one_that_goes_away_after_it_began_fails_and_one_that_never_began_is_passed() {
        let mut t = T::new();
        t.after(0);
        t.at("m1").online = false;
        assert_eq!(t.after(0), ["m2"]);
        t.update("m2", UpdateState::Behind, 2);
        t.after(1);
        t.at("m2").online = false;
        assert_eq!(t.after(1), ["m2"]);
        assert_eq!(t.after(9), ["m2"]);
        t.after(1);
        assert_eq!(
            t.r.status().why.as_deref(),
            Some("it has been offline since its update")
        );
        // One that isn't in the list at all (the server restarted) is away too.
        let mut t = T::new();
        t.after(0);
        t.update("m1", UpdateState::Behind, 2);
        t.after(1);
        t.list.remove(1);
        t.after(1);
        t.after(10);
        assert_eq!(t.r.status().stopped.as_deref(), Some("m1"));
    }

    #[test]
    fn one_that_never_gets_done_fails() {
        let mut t = T::new();
        t.after(0);
        t.update("m1", UpdateState::Behind, 2);
        t.after(1);
        assert_eq!(t.after(44), ["m1"]);
        assert!(t.after(1).is_empty());
        assert!(t.r.status().why.unwrap().starts_with("not done after 45"));
    }

    #[test]
    fn one_that_waits_for_its_turns_after_the_install_has_not_failed() {
        let mut t = T::new();
        t.after(0);
        t.update("m1", UpdateState::Behind, 2);
        t.after(1);
        t.update("m1", UpdateState::Deferred, 2);
        for _ in 0..5 {
            // It keeps the turn: the new version is on its disk already.
            assert_eq!(t.after(60), ["m1"]);
        }
        t.arrives("m1");
        t.after(1);
        assert_eq!(t.after(1), ["m2"]);
    }

    #[test]
    fn those_that_cant_are_passed_over() {
        let mut t = T::new();
        t.at("m2").update.as_mut().unwrap().auto_update = false;
        t.after(0);
        t.update("m1", UpdateState::Blocked, 1);
        // Still told the target, so it keeps saying why it can't.
        assert_eq!(t.after(1), ["a-laptop", "m1"]);
        let mut t = T::new();
        t.at("m1").update = None;
        assert_eq!(t.after(0), ["m2"]);
    }

    #[test]
    fn a_pin_takes_newer_machines_back_one_by_one() {
        let mut t = T::new();
        t.at("m1").pooltime_version = Some("3.0.0".into());
        assert_eq!(t.after(0), ["m2"]);
        t.goal.pinned = true;
        t.arrives("m2");
        t.after(1);
        assert_eq!(t.after(1), ["m1"]);
    }

    #[test]
    fn a_restarted_server_carries_on_and_waits_before_a_first_turn() {
        let d = tempfile::tempdir().unwrap();
        let mut t = T::new();
        t.r = Rollout::open(Some(d.path()));
        t.r.step(&t.goal, &t.list, &t.turns, None, false, t.now);
        assert_eq!(t.r.status().turn, None);
        assert_eq!(
            t.r.told(&t.goal, &t.list[0]),
            Told::Wait("machines update one at a time".into())
        );
        t.after(0);
        assert_eq!(Rollout::open(Some(d.path())).state, t.r.state);
        assert_eq!(t.r.status().turn.as_deref(), Some("m1"));
    }
}
