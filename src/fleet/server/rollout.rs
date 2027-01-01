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

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::fleet::proto::{
    update_cause, MachineInfo, MachineLocation, RolloutStatus, UpdateProblem, UpdateState,
    OFFLINE_SINCE_UPDATE, WAS_OFFLINE_AFTER_UPDATE,
};
use crate::version::Version;

pub const FILE: &str = "rollout.json";
/// How long a machine has to be online on the new version before the next one goes.
pub const STEADY_FOR: Duration = Duration::from_secs(60);
/// How long a machine that began its update may be away before that is a failure.
pub const BACK_WITHIN: Duration = Duration::from_secs(10 * 60);
/// How long an update that has begun may take in all (its steps have limits of their own, which
/// add up to 50 minutes in the slowest agents).
pub const DONE_WITHIN: Duration = Duration::from_secs(60 * 60);
/// How long a machine that has the turn may take to begin, unless it says its turns hold it.
pub const BEGIN_WITHIN: Duration = Duration::from_secs(15 * 60);
/// How long one whose try came to nothing (Homebrew doesn't offer the version yet) is passed over
/// the first two times; then twice as long each time, up to [`AGAIN_AT_MOST`].
pub const AGAIN_AFTER: Duration = Duration::from_secs(15 * 60);
pub const AGAIN_AT_MOST: Duration = Duration::from_secs(60 * 60);
/// How long the turn stays with a machine that is told to give it up: by then it has heard, and
/// a check it was in the middle of shows.
pub const YIELD_FOR: Duration = Duration::from_secs(30);
/// What a machine whose own update failed is told begins with this.
pub const OWN_FAILURE: &str = "its update to ";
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
    given_ms: u64,
    /// Told to give the turn up, since then: its running turns hold it, and another is free.
    yields_ms: Option<u64>,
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
    /// It went away in its update, and that is the failure.
    #[serde(default)]
    away: bool,
    /// Since when it has been online on the version after all.
    #[serde(default)]
    up_ms: Option<u64>,
}

/// A machine passed over.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Passed {
    why: String,
    /// When it may have a turn again; `None`: it can't go to this version.
    until_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct State {
    target: String,
    turn: Option<Turn>,
    stopped: Option<Stopped>,
    /// Machines passed over for this target.
    passed: BTreeMap<String, Passed>,
    /// Machines that gave their turn up for another. Each does so once: two that are held by
    /// something else than turns (an SSH connection) would hand it back and forth for ever, and
    /// start their 6-hour limit again each time.
    gave_up: BTreeSet<String>,
    /// How often each machine's try came to nothing.
    tries: BTreeMap<String, u32>,
    /// The last `pooltime fleet update` taken in.
    asked: Option<u64>,
    /// The one this rollout is hurried by, until every machine that can go has gone: also those
    /// whose turn comes after the nudge itself has run out.
    hurry: Option<u64>,
    /// The failures the owner's phone was told of (machine, version): each once, also when it
    /// fails again.
    told: BTreeSet<(String, String)>,
}

/// The rollout of the fleet's version, and where it is kept.
pub struct Rollout {
    path: Option<PathBuf>,
    state: State,
    /// What the last step went by; `None` until the first.
    goal: Option<Goal>,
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
        Rollout {
            path,
            state,
            goal: None,
        }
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
        if self.goal.as_ref() != Some(goal) {
            self.goal = Some(goal.clone());
        }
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
                asked: nudge,
                hurry: nudge,
                told: std::mem::take(&mut s.told),
                ..State::default()
            };
        } else if nudge.is_some() && nudge != s.asked {
            // Asked again: what failed, and what couldn't, may try again.
            s.asked = nudge;
            s.hurry = nudge;
            s.stopped = None;
            s.passed.clear();
            s.tries.clear();
            s.gave_up.clear();
        }
        if let Some(st) = &mut s.stopped {
            // It works there after all (it was slow to come back, or was put right by hand).
            let m = machines.iter().find(|m| m.name == st.machine);
            if !m.is_some_and(|m| m.online && version(m).is_some() && !goal.wants(m)) {
                // Up on the version, then gone: that is what is wrong with it now.
                if st.up_ms.take().is_some() && !m.is_some_and(|m| m.online) {
                    st.away = true;
                    st.why = OFFLINE_SINCE_UPDATE.into();
                }
                return;
            }
            if !over(*st.up_ms.get_or_insert(now_ms), STEADY_FOR, now_ms) {
                return;
            }
            s.stopped = None;
        }
        s.passed
            .retain(|_, p| p.until_ms.is_none_or(|t| now_ms < t));
        let find = |name: &str| machines.iter().find(|m| m.name == name);
        let busy = |m: &MachineInfo| turns.get(&m.name).copied().unwrap_or(0);
        // Who gave the turn up: only a machine that nothing holds takes it.
        let mut yielded = false;
        if let Some(turn) = &mut s.turn {
            let m = find(&turn.machine).filter(|m| m.online);
            // After a restart everyone is away until its first report.
            if m.is_none() && !settled {
                return;
            }
            match judge(turn, goal, m, find(&turn.machine), now_ms) {
                Judged::Going => {
                    let held = turn.began_ms.is_none()
                        && m.and_then(|m| m.update.as_ref())
                            .is_some_and(|u| u.state == UpdateState::Deferred);
                    let free = (turn.yields_ms.is_some() || !s.gave_up.contains(&turn.machine))
                        && machines.iter().any(|m| {
                            m.name != turn.machine
                                && can(m, goal, &s.passed)
                                && busy(m) == 0
                                && !s.gave_up.contains(&m.name)
                        });
                    match turn.yields_ms {
                        // It began after all: the turn is its own.
                        Some(_) if turn.began_ms.is_some() || !free => {
                            turn.yields_ms = None;
                            turn.given_ms = now_ms;
                            return;
                        }
                        // Not while it is away (it may have begun just before), nor once it is
                        // on the version: it has to stay up like any other.
                        Some(t)
                            if m.is_some()
                                && turn.up_ms.is_none()
                                && over(t, YIELD_FOR, now_ms) =>
                        {
                            yielded = true;
                        }
                        Some(_) => return,
                        None => {
                            if held && free {
                                turn.yields_ms = Some(now_ms);
                                // Also when it gets the turn back: being told to wait has
                                // started its 6-hour limit again.
                                s.gave_up.insert(turn.machine.clone());
                            }
                            return;
                        }
                    }
                }
                Judged::Over => {}
                Judged::Later(why) => {
                    let n = s.tries.entry(turn.machine.clone()).or_default();
                    let wait = AGAIN_AFTER * 2u32.pow(n.saturating_sub(1).min(8));
                    *n += 1;
                    let until = now_ms + wait.min(AGAIN_AT_MOST).as_millis() as u64;
                    let until_ms = Some(until);
                    s.passed
                        .insert(turn.machine.clone(), Passed { why, until_ms });
                }
                Judged::Never(why) => {
                    let until_ms = None;
                    s.passed
                        .insert(turn.machine.clone(), Passed { why, until_ms });
                }
                Judged::Failed(why) => {
                    s.stopped = Some(Stopped {
                        machine: turn.machine.clone(),
                        why,
                        away: m.is_none(),
                        up_ms: None,
                    });
                    s.turn = None;
                    return;
                }
            }
            s.turn = None;
        }
        if !settled {
            return;
        }
        let next = machines
            .iter()
            .filter(|m| can(m, goal, &s.passed))
            .filter(|m| !yielded || (busy(m) == 0 && !s.gave_up.contains(&m.name)))
            .min_by_key(|m| (is_local(m), busy(m), m.name.clone()));
        s.turn = next.map(|m| Turn {
            machine: m.name.clone(),
            before: m.update.as_ref().and_then(|u| u.attempt_ms),
            given_ms: now_ms,
            ..Turn::default()
        });
        // Everyone who can go has: one that comes back in a week is not in a hurry.
        if s.turn.is_none() && s.passed.values().all(|p| p.until_ms.is_none()) {
            s.hurry = None;
        }
    }

    /// What `m` is told.
    pub fn told(&self, goal: &Goal, m: &MachineInfo) -> Told {
        let s = &self.state;
        if !goal.wants(m) {
            return Told::Go { hurry: None };
        }
        if let Some(st) = &s.stopped {
            // It runs the version after all: the rest go on once it has stayed up.
            if st.up_ms.is_some() {
                return Told::Wait(format!("{} updates first", st.machine));
            }
            return Told::Wait(if st.machine == m.name {
                let why = match &*st.why {
                    // It hears this, so it is back.
                    OFFLINE_SINCE_UPDATE => WAS_OFFLINE_AFTER_UPDATE.into(),
                    why => update_cause(&s.target, why),
                };
                format!("{OWN_FAILURE}{} failed: {why}", s.target)
            } else {
                format!("the update to {} failed on {}", s.target, st.machine)
            });
        }
        match (&s.turn, s.passed.get(&m.name)) {
            (Some(t), _) if t.machine == m.name && t.yields_ms.is_none() => {
                Told::Go { hurry: s.hurry }
            }
            (Some(t), _) if t.machine == m.name => {
                Told::Wait("its turns hold it, so another machine goes first".into())
            }
            // It says itself why it can't, so it goes on being told where it should be.
            (_, Some(p)) if p.until_ms.is_none() => Told::Go { hurry: None },
            (_, Some(p)) => Told::Wait(format!("tries again soon: {}", p.why)),
            (Some(t), _) => Told::Wait(format!("{} updates first", t.machine)),
            (None, _) => Told::Wait("machines update one at a time".into()),
        }
    }

    /// For `pooltime fleet update` and views.
    pub fn status(&self) -> RolloutStatus {
        let s = &self.state;
        // One that runs the version after all is no failure while it is seen to stay up.
        let (up, stopped) = match &s.stopped {
            Some(x) if x.up_ms.is_some() => (Some(&x.machine), None),
            x => (None, x.as_ref()),
        };
        RolloutStatus {
            target: s.target.clone(),
            turn: s.turn.as_ref().map(|t| &t.machine).or(up).cloned(),
            stopped: stopped.map(|x| x.machine.clone()),
            why: stopped.map(|x| x.why.clone()),
            away: stopped.is_some_and(|x| x.away),
            pinned: self.goal.as_ref().is_some_and(|g| g.pinned),
            passed: s
                .passed
                .iter()
                .map(|(m, p)| (m.clone(), p.why.clone()))
                .collect(),
        }
    }

    /// The failure that holds the update, for screens and the phone alert. `None` too until the
    /// first step: a server that just started doesn't know where machines go.
    pub fn problem(&self, machines: &[MachineInfo]) -> Option<UpdateProblem> {
        let (goal, st) = (self.goal.as_ref()?, self.state.stopped.as_ref()?);
        // Also before the next step sees it.
        let m = machines.iter().find(|m| m.name == st.machine);
        if m.is_some_and(|m| m.online && version(m).is_some() && !goal.wants(m)) {
            return None;
        }
        let waiting = machines
            .iter()
            .filter(|m| m.online && m.name != st.machine && goal.wants(m))
            .filter(|m| {
                m.update
                    .as_ref()
                    .is_some_and(|u| u.auto_update && u.state != UpdateState::Off)
            })
            // Its own reason keeps it where it is.
            .filter(|m| {
                let p = self.state.passed.get(&m.name);
                p.is_none_or(|p| p.until_ms.is_some())
            })
            .map(|m| m.name.clone())
            .collect();
        UpdateProblem::of(&self.status(), machines, waiting)
    }

    /// Whether the owner's phone was told of `p`.
    pub fn was_told(&self, p: &UpdateProblem) -> bool {
        let key = (p.machine.clone(), p.version.clone());
        self.state.told.contains(&key)
    }

    /// The owner's phone was told of `p`: not again.
    pub fn set_told(&mut self, p: &UpdateProblem) {
        let key = (p.machine.clone(), p.version.clone());
        if self.state.told.insert(key) {
            self.save();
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
        for (m, p) in &s.passed {
            if !before.passed.contains_key(m) {
                tracing::warn!(target_version = %s.target, machine = %m, "passed over: {}", p.why);
            }
        }
        let on = |s: &State| s.turn.as_ref().map(|t| t.machine.clone());
        if let Some(m) = on(s).filter(|_| on(s) != on(before)) {
            tracing::info!(target_version = %s.target, machine = %m, "its turn to update");
        }
    }

    pub fn rename_machine(&mut self, old: &str, new: &str) {
        let s = &mut self.state;
        let turn = s.turn.as_mut().map(|t| &mut t.machine);
        let stopped = s.stopped.as_mut().map(|t| &mut t.machine);
        for name in [turn, stopped].into_iter().flatten() {
            if name == old {
                *name = new.to_owned();
            }
        }
        if let Some(p) = s.passed.remove(old) {
            s.passed.insert(new.to_owned(), p);
        }
        if let Some(n) = s.tries.remove(old) {
            s.tries.insert(new.to_owned(), n);
        }
        if s.gave_up.remove(old) {
            s.gave_up.insert(new.to_owned());
        }
        s.told = std::mem::take(&mut s.told)
            .into_iter()
            .map(|(m, v)| (if m == old { new.to_owned() } else { m }, v))
            .collect();
        self.save();
    }

    /// Forget the machines that are not among `live`, those of the fleet: one that was revoked never comes
    /// back to go on. Whether that changes anything.
    pub fn keep_only(&mut self, live: &std::collections::HashSet<String>) -> bool {
        let s = &mut self.state;
        let before = s.clone();
        s.turn = s.turn.take().filter(|t| live.contains(&t.machine));
        s.stopped = s.stopped.take().filter(|t| live.contains(&t.machine));
        s.passed.retain(|m, _| live.contains(m));
        s.tries.retain(|m, _| live.contains(m));
        s.gave_up.retain(|m| live.contains(m));
        s.told.retain(|(m, _)| live.contains(m));
        let changed = *s != before;
        if changed {
            self.save();
        }
        changed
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
fn can(m: &MachineInfo, goal: &Goal, passed: &BTreeMap<String, Passed>) -> bool {
    m.online
        && goal.wants(m)
        && !passed.contains_key(&m.name)
        && m.update
            .as_ref()
            .is_some_and(|u| u.auto_update && u.state != UpdateState::Off)
}

/// A machine the owner works at: it is closed and carried around, so its being away says nothing.
fn is_local(m: &MachineInfo) -> bool {
    m.location == Some(MachineLocation::Local)
}

fn over(since_ms: u64, d: Duration, now_ms: u64) -> bool {
    u128::from(now_ms.saturating_sub(since_ms)) >= d.as_millis()
}

enum Judged {
    Going,
    /// It is on the version, or it was closed before it began.
    Over,
    /// It can't go, which is no failure of the release.
    Never(String),
    /// Nor is this: its try came to nothing, and it may have another.
    Later(String),
    Failed(String),
}

/// How the turn goes: `m` is its machine while online, `known` also while not.
fn judge(
    turn: &mut Turn,
    goal: &Goal,
    m: Option<&MachineInfo>,
    known: Option<&MachineInfo>,
    now_ms: u64,
) -> Judged {
    let Some(m) = m else {
        turn.up_ms = None;
        let away = *turn.away_ms.get_or_insert(now_ms);
        // Closed before it began: it goes when it is back. A remote one is not closed, and its
        // last report may be from just before it began.
        if turn.began_ms.is_none() && known.is_some_and(is_local) {
            return Judged::Over;
        }
        return if over(away, BACK_WITHIN, now_ms) {
            Judged::Failed(if turn.began_ms.is_some() {
                OFFLINE_SINCE_UPDATE.into()
            } else {
                "it went offline when its turn came, maybe in its update".into()
            })
        } else {
            Judged::Going
        };
    };
    turn.away_ms = None;
    if !goal.wants(m) {
        let up = *turn.up_ms.get_or_insert(now_ms);
        return if over(up, STEADY_FOR, now_ms) {
            Judged::Over
        } else {
            Judged::Going
        };
    }
    turn.up_ms = None;
    let Some(u) = &m.update else {
        return Judged::Never("too old to update itself".into());
    };
    if !u.auto_update || u.state == UpdateState::Off {
        return Judged::Never("auto-update is off".into());
    }
    if u.attempt_ms.is_some() && u.attempt_ms != turn.before {
        turn.began_ms.get_or_insert(now_ms);
    }
    let detail = || u.detail.clone().unwrap_or_default();
    let Some(began) = turn.began_ms else {
        return match u.state {
            // About this version, not one it was told before.
            UpdateState::Blocked if u.target.as_deref() == Some(&*goal.version.to_string()) => {
                Judged::Never(detail())
            }
            UpdateState::Deferred => Judged::Going,
            // Told to wait, so it doesn't.
            _ if turn.yields_ms.is_some() => Judged::Going,
            _ if over(turn.given_ms, BEGIN_WITHIN, now_ms) => Judged::Later(match u.state {
                UpdateState::Failed => detail(),
                _ => "it didn't begin its update".into(),
            }),
            _ => Judged::Going,
        };
    };
    match u.state {
        UpdateState::Failed => Judged::Failed(detail()),
        // Installed, and waiting for its turns before it restarts (for hours, if they go on): that
        // time doesn't count. (By the minute: the state is written when it changes.)
        UpdateState::Deferred => {
            if over(began, Duration::from_secs(60), now_ms) {
                turn.began_ms = Some(now_ms);
            }
            Judged::Going
        }
        // Its try is over and didn't get it there.
        UpdateState::Behind if u.result.is_some() && u.result == u.detail => {
            Judged::Later(detail())
        }
        _ if over(began, DONE_WITHIN, now_ms) => Judged::Failed(format!(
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
        // The others are busy too: it keeps the turn, and its 6-hour limit.
        t.turns.insert("a-laptop".into(), 1);
        assert_eq!(t.after(5), ["m2"]);
        // One is free: the turn is given up first, and only then given on.
        t.turns.insert("a-laptop".into(), 0);
        assert!(t.after(5).is_empty());
        assert!(t.after(0).is_empty());
        assert_eq!(t.after(1), ["a-laptop"]);
        // Its check was under way when it was told: it keeps the turn.
        let mut t = T::new();
        t.after(0);
        t.update("m1", UpdateState::Deferred, 1);
        assert!(t.after(1).is_empty());
        t.update("m1", UpdateState::Behind, 2);
        assert_eq!(t.after(1), ["m1"]);
    }

    #[test]
    fn one_whose_try_came_to_nothing_or_never_began_is_tried_again_later() {
        let mut t = T::new();
        t.after(0);
        // Homebrew's tap is behind the release.
        t.update("m1", UpdateState::Behind, 2);
        t.at("m1").update.as_mut().unwrap().result = Some("why".into());
        assert_eq!(t.after(1), ["m2"]);
        let waits = t.r.told(&t.goal, &t.list[1]);
        assert_eq!(waits, Told::Wait("tries again soon: why".into()));
        t.arrives("m2");
        t.after(1);
        assert_eq!(t.after(1), ["a-laptop"]);
        // It never begins, and says why.
        t.update("a-laptop", UpdateState::Failed, 1);
        assert_eq!(t.after(14), ["a-laptop"]);
        assert_eq!(t.after(1), ["m1"]);
        assert_eq!(t.r.status().passed["a-laptop"], "why");
        assert_eq!(t.r.status().stopped, None);
    }

    #[test]
    fn two_held_by_something_else_dont_hand_the_turn_back_and_forth() {
        let mut t = T::new();
        t.list.remove(0);
        // Both have an SSH connection in use: no turns, but they wait all the same.
        let mut handed = Vec::new();
        for _ in 0..200 {
            for m in ["m1", "m2"] {
                let it = t.at(m).clone();
                let go = matches!(t.r.told(&t.goal, &it), Told::Go { .. });
                let state = if go {
                    UpdateState::Deferred
                } else {
                    UpdateState::Current
                };
                t.update(m, state, 1);
            }
            t.after(1);
            let now = t.r.status().turn;
            if handed.last() != Some(&now) {
                handed.push(now);
            }
        }
        assert_eq!(handed, [Some("m1".into()), Some("m2".into())]);
    }

    #[test]
    fn a_pause_of_another_machine_takes_the_turn_away_only_once() {
        let mut t = T::new();
        t.list.remove(0);
        t.turns.insert("m1".into(), 1);
        t.turns.insert("m2".into(), 1);
        t.after(0);
        t.update("m1", UpdateState::Deferred, 1);
        let mut told_to_wait = 0;
        for _ in 0..50 {
            t.after(5);
            // m2 is between two turns for some seconds.
            t.turns.insert("m2".into(), 0);
            if t.after(0).is_empty() {
                told_to_wait += 1;
            }
            t.turns.insert("m2".into(), 1);
            t.now += 20_000;
            assert_eq!(t.after(0), ["m1"]);
        }
        assert_eq!(told_to_wait, 1);
    }

    #[test]
    fn one_that_updated_while_giving_up_still_has_to_stay_up() {
        let mut t = T::new();
        t.after(0);
        t.update("m1", UpdateState::Deferred, 1);
        t.after(1);
        t.at("m1").online = false;
        t.after(2);
        t.at("m1").online = true;
        t.arrives("m1");
        t.after(0);
        assert_eq!(t.r.status().turn.as_deref(), Some("m1"));
        t.after(1);
        assert_eq!(t.r.status().turn.as_deref(), Some("m2"));
    }

    #[test]
    fn giving_up_late_or_going_away_meanwhile() {
        // Held for longer than a machine may take to begin; told to wait, it says "current".
        let mut t = T::new();
        t.turns.insert("m2".into(), 1);
        t.turns.insert("a-laptop".into(), 1);
        t.after(0);
        t.update("m1", UpdateState::Deferred, 1);
        t.after(20);
        t.turns.insert("m2".into(), 0);
        t.after(0);
        t.update("m1", UpdateState::Current, 1);
        t.now += 10_000;
        assert!(t.after(0).is_empty());
        assert_eq!(t.after(1), ["m2"]);
        assert!(t.r.status().passed.is_empty());
        // Away while it gives up: it may have begun, so nobody else goes.
        let mut t = T::new();
        t.after(0);
        t.update("m1", UpdateState::Deferred, 1);
        t.after(1);
        t.at("m1").online = false;
        t.after(5);
        assert_eq!(t.r.status().turn.as_deref(), Some("m1"));
        t.after(10);
        assert!(t
            .r
            .status()
            .why
            .unwrap()
            .starts_with("it went offline when"));
    }

    #[test]
    fn tries_that_come_to_nothing_get_rarer() {
        let mut t = T::new();
        t.list.truncate(2);
        t.list.remove(0);
        let mut tries = 0;
        for _ in 0..6 * 60 {
            if t.after(1) == ["m1"] {
                tries += 1;
                t.update("m1", UpdateState::Behind, 1000 + tries);
                t.at("m1").update.as_mut().unwrap().result = Some("why".into());
            }
        }
        // After 15, 15, 30, 60, 60 … minutes.
        assert!((7..=9).contains(&tries), "{tries}");
    }

    #[test]
    fn an_update_asked_for_by_hand_hurries_only_its_own_machines() {
        let mut t = T::new();
        t.nudge = Some(77);
        t.after(0);
        assert_eq!(t.r.told(&t.goal, &t.list[1]), Told::Go { hurry: Some(77) });
        t.arrives("m1");
        t.after(1);
        assert_eq!(t.r.told(&t.goal, &t.list[1]), Told::Go { hurry: None });
        t.at("a-laptop").online = false;
        t.nudge = None;
        t.arrives("m2");
        for _ in 0..4 {
            t.after(1);
        }
        // The laptop is back days later: nobody is waiting for it.
        t.at("a-laptop").online = true;
        assert_eq!(t.after(5000), ["a-laptop"]);
        assert_eq!(t.r.told(&t.goal, &t.list[0]), Told::Go { hurry: None });
    }

    #[test]
    fn after_a_restart_an_absent_machine_keeps_its_turn_until_it_can_have_reported() {
        let mut t = T::new();
        t.after(0);
        t.at("m1").online = false;
        t.r.step(&t.goal, &t.list, &t.turns, None, false, t.now + 60 * MIN);
        assert_eq!(t.r.status().turn.as_deref(), Some("m1"));
        assert_eq!(t.r.status().stopped, None);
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
        t.after(10);
        assert_eq!(t.r.told(&t.goal, &t.list[1]), Told::Go { hurry: Some(77) });
        t.update("m1", UpdateState::Failed, 3);
        assert!(t.after(1).is_empty());
        t.goal.version = v("2.0.1");
        assert_eq!(t.after(1), ["m1"]);
    }

    /// A machine that was taken out of the fleet holds nobody up, neither after its failure nor in its turn.
    #[test]
    fn a_machine_that_left_the_fleet_holds_no_update_back() {
        for failed in [true, false] {
            let mut t = T::new();
            assert_eq!(t.after(0), ["m1"]);
            if failed {
                t.update("m1", UpdateState::Failed, 2);
                assert!(t.after(1).is_empty());
                assert_eq!(t.r.status().stopped.as_deref(), Some("m1"));
            }
            let live = ["a-laptop", "m2"].map(str::to_owned).into();
            t.list.retain(|m| m.name != "m1");
            assert!(t.r.keep_only(&live));
            assert!(!t.r.keep_only(&live), "once");
            assert_eq!(t.after(0), ["m2"]);
            assert_eq!(t.r.status().stopped, None);
            assert_eq!(t.r.problem(&t.list), None);
        }
    }

    #[test]
    fn a_failure_is_told_with_who_waits_until_it_works_there_after_all() {
        let mut t = T::new();
        t.after(0);
        t.update("m1", UpdateState::Failed, 2);
        t.at("m1").update.as_mut().unwrap().detail =
            Some("2.0.0 did not work here: it exited; still on 1.0.0".into());
        assert_eq!(t.r.problem(&t.list), None);
        t.after(1);
        let p = t.r.problem(&t.list).unwrap();
        assert_eq!(p.reason.as_deref(), Some("it exited"));
        assert_eq!(p.title, "m1: update to 2.0.0 failed");
        assert_eq!(
            p.body,
            "Still on 1.0.0. 2 other machines wait. Run pooltime fleet update to try again, or \
             the next release tries by itself."
        );
        assert!(!t.r.was_told(&p));
        t.r.set_told(&p);
        // Again on the same version: told already. On another: not.
        t.nudge = Some(77);
        t.after(1);
        t.update("m1", UpdateState::Failed, 3);
        t.after(1);
        assert!(t.r.was_told(&t.r.problem(&t.list).unwrap()));
        t.goal.version = v("2.0.1");
        t.after(1);
        assert_eq!(t.r.problem(&t.list), None);
        t.update("m1", UpdateState::Failed, 4);
        t.after(1);
        assert!(!t.r.was_told(&t.r.problem(&t.list).unwrap()));

        // It never came back; then it does, on the version, and stays: the others go on.
        let mut t = T::new();
        t.after(0);
        t.update("m1", UpdateState::Behind, 2);
        t.after(1);
        t.at("m1").online = false;
        t.at("m2").update.as_mut().unwrap().auto_update = false;
        t.after(1);
        t.after(10);
        let p = t.r.problem(&t.list).unwrap();
        assert_eq!(p.title, "m1: offline since its update to 2.0.0");
        assert_eq!(
            p.body,
            "1 other machine waits. Check that it is on, then run pooltime agent doctor on it."
        );
        assert_eq!(p.reason, None);
        // Back on the old one: that is known now.
        t.at("m1").online = true;
        assert!(t.after(5).is_empty());
        let p = t.r.problem(&t.list).unwrap();
        assert_eq!(p.title, "m1: update to 2.0.0 failed");
        assert_eq!(p.still().as_deref(), Some("still on 1.0.0"));
        let why = "it was offline for too long after its update";
        assert_eq!(p.reason.as_deref(), Some(why));
        let told = t.r.told(&t.goal, &t.list[1]);
        let says = format!("its update to 2.0.0 failed: {why}");
        assert_eq!(told, Told::Wait(says));
        // One that is off is not said to wait; and no release tries a pin again.
        t.at("a-laptop").online = false;
        t.goal.pinned = true;
        t.after(0);
        let p = t.r.problem(&t.list).unwrap();
        assert_eq!(
            p.body,
            "Still on 1.0.0. Run pooltime fleet update to try again."
        );
        t.at("a-laptop").online = true;
        t.goal.pinned = false;
        // On the version: no failure any more, though the others still wait a minute.
        t.arrives("m1");
        assert_eq!(t.r.problem(&t.list), None);
        assert!(t.after(0).is_empty());
        assert_eq!(t.r.problem(&t.list), None);
        let st = t.r.status();
        assert_eq!((st.stopped, st.turn.as_deref()), (None, Some("m1")));
        assert_eq!(t.after(1), ["a-laptop"]);
        assert_eq!(t.r.problem(&t.list), None);
    }

    #[test]
    fn one_put_right_that_goes_away_again_is_offline_not_still_on_the_new_version() {
        let mut t = T::new();
        t.after(0);
        t.update("m1", UpdateState::Failed, 2);
        t.after(1);
        t.arrives("m1");
        t.after(0);
        t.at("m1").online = false;
        t.after(0);
        let p = t.r.problem(&t.list).unwrap();
        assert_eq!(p.title, "m1: offline since its update to 2.0.0");
        assert_eq!((p.still(), p.reason), (None, None));
        // The minute starts again.
        t.at("m1").online = true;
        assert!(t.after(5).is_empty());
        assert_eq!(t.after(1), ["m2"]);
    }

    #[test]
    fn who_was_told_survives_a_restart_and_older_state_is_read() {
        let d = tempfile::tempdir().unwrap();
        let old = r#"{"target":"2.0.0","stopped":{"machine":"m1","why":"no"},"tries":{}}"#;
        std::fs::write(d.path().join(FILE), old).unwrap();
        let mut t = T::new();
        t.r = Rollout::open(Some(d.path()));
        assert_eq!(t.r.problem(&t.list), None, "not before the first step");
        t.after(0);
        let p = t.r.problem(&t.list).unwrap();
        assert_eq!(p.title, "m1: update to 2.0.0 failed");
        t.r.set_told(&p);
        assert!(Rollout::open(Some(d.path())).was_told(&p));
    }

    #[test]
    fn one_that_goes_away_after_it_began_fails_and_one_that_never_began_is_passed() {
        // The laptop was closed before it began: nothing failed, and it goes when it is back.
        let mut t = T::new();
        t.arrives("m1");
        t.arrives("m2");
        assert_eq!(t.after(0), ["a-laptop"]);
        t.at("a-laptop").online = false;
        t.after(60);
        assert_eq!(
            t.r.status(),
            RolloutStatus {
                target: "2.0.0".into(),
                ..Default::default()
            }
        );
        // A remote one is gone before the server saw it begin: a release that dies at once.
        let mut t = T::new();
        t.after(0);
        t.at("m1").online = false;
        assert_eq!(t.after(0), ["m1"]);
        assert_eq!(t.after(9), ["m1"]);
        assert!(t.after(1).is_empty());
        assert_eq!(
            t.r.status().why.as_deref(),
            Some("it went offline when its turn came, maybe in its update")
        );
        let mut t = T::new();
        t.after(0);
        t.update("m1", UpdateState::Behind, 2);
        t.after(1);
        t.at("m1").online = false;
        t.after(1);
        t.after(10);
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
        assert_eq!(t.after(59), ["m1"]);
        assert!(t.after(1).is_empty());
        assert!(t.r.status().why.unwrap().starts_with("not done after 60"));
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
        // That was about another version.
        assert_eq!(t.after(1), ["m1"]);
        t.at("m1").update.as_mut().unwrap().target = Some("2.0.0".into());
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
