//! What the launcher does when something happens, without doing any of it: [`Machine::on`] takes
//! an event and the time, and answers with what is to be done.
//!
//! Workers go one way: started on standby, told to be active, gone. At most one is active, and
//! the next is only told once the last has exited, since they share the agent's lock and port.

use std::time::{Duration, Instant};

use super::proto::{FromWorker, ToWorker};
use super::slots::Slots;
use crate::version::Version;

pub type Id = u64;

#[derive(Clone, Debug)]
pub struct Timing {
    /// How long a version may take to be ready on standby, while the server answers.
    pub boot: Duration,
    /// How long a version on trial may go without an accepted report, while the server answers.
    pub trial: Duration,
    /// A worker that exits sooner than this counts as crashed at its start.
    pub quick: Duration,
    /// How many of those in a row end a version.
    pub crashes: u32,
    /// How long a worker told to end, or that said it exits, may take before it is killed.
    pub end: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            boot: Duration::from_secs(60),
            trial: Duration::from_secs(180),
            quick: Duration::from_secs(60),
            crashes: 5,
            end: Duration::from_secs(10),
        }
    }
}

/// The pause before the `n`th start in a row (from 1).
fn backoff(n: u32) -> Duration {
    let secs = [0, 0, 1, 2, 4, 8, 15, 30];
    Duration::from_secs(secs[(n as usize).min(secs.len() - 1)])
}

/// A clock never moves on by more than this at once: a machine that slept was not waiting.
const STEP: Duration = Duration::from_secs(5);

/// How a worker ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exit {
    /// It says nothing against its version: a clean exit or a SIGTERM (the machine is shutting
    /// down: systemd tells every process of a unit), or [`super::NOT_ITS_FAULT`].
    pub blameless: bool,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Said(Id, FromWorker),
    Exited(Id, Exit),
    /// The launcher is told to stop.
    Stop,
    /// Time passed.
    Tick,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Do {
    Start(Id, String),
    Tell(Id, ToWorker),
    Term(Id),
    Kill(Id),
    /// [`Machine::slots`] changed.
    Save,
    /// Everything has ended.
    Quit,
}

#[derive(Debug)]
struct Worker {
    id: Id,
    version: String,
    active: bool,
    since: Instant,
    ready: bool,
    heard: bool,
    /// Whether the server answers, as it last said.
    answers: Option<bool>,
    /// To be killed then.
    ends: Option<Instant>,
    /// It said it hands over.
    switches: bool,
}

#[derive(Debug)]
pub struct Machine {
    timing: Timing,
    pub slots: Slots,
    workers: Vec<Worker>,
    next: Id,
    /// What is left of the clock of the version that boots, or is on trial.
    left: Duration,
    last: Instant,
    /// Not before then: the active worker, and the one that waits to take over again.
    start_at: Option<Instant>,
    standby_at: Option<Instant>,
    /// Quick exits in a row, and those of them that speak against the version.
    exits: u32,
    crashes: u32,
    stopping: bool,
    out: Vec<Do>,
}

impl Machine {
    /// Start with `slots`. A version on trial (the machine restarted) starts its trial again.
    pub fn new(slots: Slots, timing: Timing, now: Instant) -> (Machine, Vec<Do>) {
        let mut m = Machine {
            left: timing.trial,
            timing,
            slots,
            workers: Vec::new(),
            next: 1,
            last: now,
            start_at: None,
            standby_at: None,
            exits: 0,
            crashes: 0,
            stopping: false,
            out: Vec::new(),
        };
        m.settle(now);
        let out = std::mem::take(&mut m.out);
        (m, out)
    }

    pub fn on(&mut self, ev: Event, now: Instant) -> Vec<Do> {
        self.clock(now);
        match ev {
            Event::Said(id, msg) => self.said(id, msg, now),
            Event::Exited(id, exit) => self.exited(id, exit, now),
            Event::Stop => self.stop(now),
            Event::Tick => {}
        }
        self.settle(now);
        std::mem::take(&mut self.out)
    }

    /// The active worker: its id, version, and whether the server heard it.
    pub fn active(&self) -> Option<(Id, &str, bool)> {
        self.workers
            .iter()
            .find(|w| w.active)
            .map(|w| (w.id, w.version.as_str(), w.heard))
    }

    /// Something waits for the time to pass.
    pub fn waits(&self) -> bool {
        self.slots.trial.is_some()
            || self.start_at.is_some()
            || self.workers.iter().any(|w| w.ends.is_some() || !w.active)
    }

    fn worker(&mut self, id: Id) -> Option<&mut Worker> {
        self.workers.iter_mut().find(|w| w.id == id)
    }

    /// The version waiting to be switched to.
    fn candidate(&self) -> Option<&Worker> {
        // One of the current version waited to take over again, in a trial that is over.
        let standby =
            |w: &&Worker| !w.active && w.ends.is_none() && w.version != self.slots.current;
        if self.slots.trial.is_some() {
            return None;
        }
        self.workers.iter().find(standby)
    }

    /// Whether the server answers, says the worker that isn't being tested.
    fn answers(&self) -> Option<bool> {
        let judge_active = self.slots.trial.is_none();
        self.workers
            .iter()
            .find(|w| w.active == judge_active && w.ends.is_none())
            .and_then(|w| w.answers)
    }

    fn clock(&mut self, now: Instant) {
        let step = now.saturating_duration_since(self.last).min(STEP);
        self.last = now;
        if self.stopping {
            return;
        }
        if self.slots.trial.is_some() {
            if self.answers() != Some(true) {
                return;
            }
            self.left = self.left.saturating_sub(step);
            if self.left.is_zero() {
                let secs = self.timing.trial.as_secs();
                self.go_back(
                    format!("the fleet server took no report from it within {secs} seconds"),
                    now,
                );
            }
        } else if let Some((id, false)) = self.candidate().map(|c| (c.id, c.ready)) {
            if self.answers() == Some(false) {
                return;
            }
            self.left = self.left.saturating_sub(step);
            if self.left.is_zero() {
                let secs = self.timing.boot.as_secs();
                self.end(id, now);
                self.reject(id, format!("it was not ready within {secs} seconds"));
            }
        }
    }

    fn said(&mut self, id: Id, msg: FromWorker, now: Instant) {
        let candidate = self.candidate().map(|c| c.id);
        let Some(w) = self.worker(id).filter(|w| w.ends.is_none() || w.switches) else {
            return;
        };
        let active = w.active;
        match msg {
            FromWorker::Heard => {
                w.heard = true;
                w.answers = Some(true);
                if active && self.slots.trial.is_some() {
                    self.pass(now);
                }
            }
            FromWorker::Answers => w.answers = Some(true),
            FromWorker::Silent => w.answers = Some(false),
            FromWorker::Ready(v) => {
                w.ready = true;
                w.answers = Some(true);
                let version = w.version.clone();
                if candidate != Some(id) {
                    return;
                }
                if v != version {
                    self.end(id, now);
                    self.reject(id, format!("the program says it is {v}"));
                } else {
                    tracing::info!(%version, "launcher: ready on standby");
                    self.tell_active(ToWorker::Ready(version));
                }
            }
            FromWorker::Try(v) if active => self.try_version(id, v, now),
            FromWorker::Switch if active => {
                if self.candidate().is_some_and(|c| c.ready) {
                    let end = now + self.timing.end;
                    let w = self.worker(id).expect("found above");
                    w.switches = true;
                    w.ends = Some(end);
                }
            }
            FromWorker::Try(_) | FromWorker::Switch => {}
        }
    }

    fn try_version(&mut self, id: Id, v: String, now: Instant) {
        let fail = |why: &str| Do::Tell(id, ToWorker::Failed(v.clone(), why.into()));
        if self.slots.trial.is_some() {
            self.out.push(fail("another version is on trial"));
            return;
        }
        if v == self.slots.current {
            self.out.push(fail("it runs already"));
            return;
        }
        if let Some((cid, version, ready)) =
            self.candidate().map(|c| (c.id, c.version.clone(), c.ready))
        {
            if version == v {
                if ready {
                    self.out.push(Do::Tell(id, ToWorker::Ready(v)));
                }
                return;
            }
            self.end(cid, now);
        }
        tracing::info!(version = %v, "launcher: starting it on standby");
        // Asked for again: it gets another chance.
        self.slots.refused.remove(&v);
        self.left = self.timing.boot;
        self.start(v, false, now);
    }

    fn exited(&mut self, id: Id, exit: Exit, now: Instant) {
        let candidate = self.candidate().map(|c| c.id);
        let Some(i) = self.workers.iter().position(|w| w.id == id) else {
            return;
        };
        let w = self.workers.remove(i);
        if self.stopping {
            return;
        }
        if !w.active {
            if candidate == Some(id) {
                let why = format!("it exited on standby ({})", exit.text);
                if exit.blameless {
                    self.tell_active(ToWorker::Failed(w.version, why));
                } else {
                    self.reject_version(w.version, why);
                }
            } else if w.ends.is_none() {
                // The one to go back to: another takes its place.
                self.standby_at = Some(now + Duration::from_secs(5));
            }
            return;
        }
        if w.switches {
            if let Some(v) = self.candidate().filter(|c| c.ready).map(|c| &c.version) {
                tracing::info!(from = %w.version, to = %v, "launcher: switching, on trial");
                self.slots.trial = Some(v.clone());
                self.left = self.timing.trial;
                self.fresh();
                self.out.push(Do::Save);
                return;
            }
        }
        // Told to end: what follows was decided then.
        if w.ends.is_some() && !w.switches {
            return;
        }
        tracing::warn!(version = %w.version, "launcher: the agent exited ({})", exit.text);
        // Waiting to be switched to by a worker that is gone: the next one asks again.
        if let Some(c) = candidate {
            self.end(c, now);
        }
        let quick = now.saturating_duration_since(w.since) < self.timing.quick;
        if !quick {
            self.fresh();
        }
        self.exits += 1;
        self.crashes = match quick && !exit.blameless {
            true => self.crashes + 1,
            false => 0,
        };
        if self.slots.trial.is_some() {
            if !exit.blameless || self.exits >= self.timing.crashes {
                self.go_back(format!("it exited ({})", exit.text), now);
                return;
            }
        } else if self.crashes >= self.timing.crashes {
            if let Some(p) = self.slots.previous.take() {
                let why = format!(
                    "it exited {} times in a row right after its start (last: {})",
                    self.crashes, exit.text
                );
                tracing::error!(version = %w.version, to = %p, "launcher: going back: {why}");
                let bad = std::mem::replace(&mut self.slots.current, p);
                self.slots.refused.insert(bad, why);
                self.fresh();
                self.out.push(Do::Save);
                return;
            }
        }
        // One that was told to leave may be ahead of the same word to the launcher.
        let pause = backoff(self.exits).max(Duration::from_secs(exit.blameless.into()));
        self.start_at = Some(now + pause);
    }

    fn fresh(&mut self) {
        self.exits = 0;
        self.crashes = 0;
        self.start_at = None;
        self.standby_at = None;
    }

    fn pass(&mut self, now: Instant) {
        let Some(v) = self.slots.trial.take() else {
            return;
        };
        tracing::info!(version = %v, "launcher: the server heard it; the trial is passed");
        // What didn't work before it no longer matters.
        let new = Version::parse(&v);
        self.slots
            .refused
            .retain(|r, _| Version::parse(r).is_some_and(|r| Some(&r) > new.as_ref()));
        let before = std::mem::replace(&mut self.slots.current, v);
        self.slots.previous = Some(before);
        self.end_standbys(now);
        self.out.push(Do::Save);
    }

    /// The version on trial failed: the one before it is the agent again.
    fn go_back(&mut self, why: String, now: Instant) {
        let Some(v) = self.slots.trial.take() else {
            return;
        };
        tracing::error!(version = %v, to = %self.slots.current, "launcher: going back: {why}");
        self.slots.refused.insert(v, why);
        self.fresh();
        if let Some((id, ..)) = self.active() {
            self.end(id, now);
        }
        self.out.push(Do::Save);
    }

    /// The standby worker `id` can't take over.
    fn reject(&mut self, id: Id, why: String) {
        if let Some(v) = self.worker(id).map(|w| w.version.clone()) {
            self.reject_version(v, why);
        }
    }

    fn reject_version(&mut self, v: String, why: String) {
        tracing::error!(version = %v, "launcher: it can't take over: {why}");
        self.slots.refused.insert(v.clone(), why.clone());
        self.out.push(Do::Save);
        self.tell_active(ToWorker::Failed(v, why));
    }

    fn tell_active(&mut self, msg: ToWorker) {
        if let Some((id, ..)) = self.active() {
            self.out.push(Do::Tell(id, msg));
        }
    }

    fn end(&mut self, id: Id, now: Instant) {
        let at = now + self.timing.end;
        if let Some(w) = self.worker(id).filter(|w| w.ends.is_none()) {
            w.ends = Some(at);
            self.out.push(Do::Term(id));
        }
    }

    fn end_standbys(&mut self, now: Instant) {
        let ids: Vec<Id> = self
            .workers
            .iter()
            .filter(|w| !w.active)
            .map(|w| w.id)
            .collect();
        for id in ids {
            self.end(id, now);
        }
    }

    fn stop(&mut self, now: Instant) {
        if self.stopping {
            // Asked twice: at once.
            for w in &self.workers {
                self.out.push(Do::Kill(w.id));
            }
            return;
        }
        self.stopping = true;
        let ids: Vec<Id> = self.workers.iter().map(|w| w.id).collect();
        for id in ids {
            self.end(id, now);
        }
    }

    fn start(&mut self, version: String, active: bool, now: Instant) {
        let id = self.next;
        self.next += 1;
        self.out.push(Do::Start(id, version.clone()));
        if active {
            self.out.push(Do::Tell(id, ToWorker::Active));
        }
        self.workers.push(Worker {
            id,
            version,
            active,
            since: now,
            ready: false,
            heard: false,
            answers: None,
            ends: None,
            switches: false,
        });
    }

    /// Bring what runs in line with what should.
    fn settle(&mut self, now: Instant) {
        for w in &mut self.workers {
            if w.ends.is_some_and(|at| now >= at) {
                w.ends = Some(now + self.timing.end);
                self.out.push(Do::Kill(w.id));
            }
        }
        if self.stopping {
            if self.workers.is_empty() {
                self.out.push(Do::Quit);
            }
            return;
        }
        let due = |at: Option<Instant>| at.is_none_or(|at| now >= at);
        if self.active().is_none() && due(self.start_at) {
            self.start_at = None;
            let v = self.slots.trial.as_ref().unwrap_or(&self.slots.current);
            let waiting = self
                .workers
                .iter_mut()
                .find(|w| w.version == *v && w.ends.is_none());
            match waiting {
                Some(w) => {
                    w.active = true;
                    w.since = now;
                    let id = w.id;
                    self.out.push(Do::Tell(id, ToWorker::Active));
                }
                None => {
                    let v = v.clone();
                    self.start(v, true, now);
                }
            }
        }
        let back = self.workers.iter().any(|w| !w.active && w.ends.is_none());
        if self.slots.trial.is_some() && !back && due(self.standby_at) {
            self.standby_at = None;
            let v = self.slots.current.clone();
            self.start(v, false, now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rig {
        m: Machine,
        now: Instant,
        /// Everything done, in words.
        did: Vec<String>,
    }

    fn word(d: &Do) -> String {
        match d {
            Do::Start(i, v) => format!("start {i} {v}"),
            Do::Tell(i, m) => format!("tell {i} {}", m.line().trim()),
            Do::Term(i) => format!("term {i}"),
            Do::Kill(i) => format!("kill {i}"),
            Do::Save => "save".into(),
            Do::Quit => "quit".into(),
        }
    }

    impl Rig {
        fn new(slots: Slots) -> (Rig, Vec<String>) {
            let now = Instant::now();
            let (m, out) = Machine::new(slots, Timing::default(), now);
            let did: Vec<String> = out.iter().map(word).collect();
            (
                Rig {
                    m,
                    now,
                    did: did.clone(),
                },
                did,
            )
        }
        fn on(&mut self, ev: Event) -> Vec<String> {
            let out: Vec<String> = self.m.on(ev, self.now).iter().map(word).collect();
            self.did.extend(out.clone());
            out
        }
        fn said(&mut self, id: Id, m: FromWorker) -> Vec<String> {
            self.on(Event::Said(id, m))
        }
        fn exit(&mut self, id: Id, blameless: bool) -> Vec<String> {
            self.on(Event::Exited(
                id,
                Exit {
                    blameless,
                    text: "code 1".into(),
                },
            ))
        }
        /// Let `secs` pass, a second at a time.
        fn wait(&mut self, secs: u64) -> Vec<String> {
            let mut out = Vec::new();
            for _ in 0..secs {
                self.now += Duration::from_secs(1);
                out.extend(self.on(Event::Tick));
            }
            out
        }
    }

    fn at(current: &str, previous: Option<&str>) -> Slots {
        Slots {
            current: current.into(),
            previous: previous.map(Into::into),
            ..Default::default()
        }
    }

    /// 1 runs version `1`; 2 of version `2` is on trial, and 3 waits to take over again.
    fn on_trial() -> Rig {
        let (mut r, _) = Rig::new(at("1", None));
        r.wait(100);
        r.said(1, FromWorker::Heard);
        assert_eq!(r.said(1, FromWorker::Try("2".into())), ["start 2 2"]);
        assert_eq!(r.said(2, FromWorker::Ready("2".into())), ["tell 1 ready 2"]);
        assert_eq!(r.said(1, FromWorker::Switch), [""; 0]);
        // Only once the old one is gone.
        assert_eq!(r.exit(1, true), ["save", "tell 2 active", "start 3 1"]);
        assert_eq!(r.m.slots.trial.as_deref(), Some("2"));
        assert_eq!(r.m.slots.current, "1");
        r
    }

    #[test]
    fn a_version_the_server_hears_replaces_the_old_one() {
        let mut r = on_trial();
        r.said(3, FromWorker::Ready("1".into()));
        assert_eq!(r.said(2, FromWorker::Heard), ["term 3", "save"]);
        assert_eq!(r.m.slots, at("2", Some("1")));
        assert_eq!(r.exit(3, true), [""; 0]);
        assert_eq!(r.wait(1000), [""; 0]);
        assert!(!r.m.waits());
    }

    #[test]
    fn a_version_that_crashes_on_trial_is_replaced_at_once() {
        let mut r = on_trial();
        r.said(3, FromWorker::Ready("1".into()));
        assert_eq!(r.exit(2, false), ["save", "tell 3 active"]);
        assert_eq!(r.m.slots.current, "1");
        assert_eq!(r.m.slots.trial, None);
        assert!(r.m.slots.refused["2"].contains("code 1"));
    }

    #[test]
    fn a_version_the_server_does_not_hear_is_replaced_after_three_minutes() {
        let mut r = on_trial();
        // Nobody knows yet whether the server answers.
        assert_eq!(r.wait(500), [""; 0]);
        r.said(3, FromWorker::Ready("1".into()));
        assert_eq!(r.wait(100), [""; 0]);
        r.said(3, FromWorker::Silent);
        assert_eq!(r.wait(1000), [""; 0]);
        r.said(3, FromWorker::Answers);
        assert_eq!(r.wait(79), [""; 0]);
        assert_eq!(r.wait(1), ["term 2", "save"]);
        // It hangs: killed, and only then the old one takes over.
        assert_eq!(r.wait(10), ["kill 2"]);
        assert_eq!(r.exit(2, false), ["tell 3 active"]);
        assert_eq!(r.m.slots.refused.len(), 1);
    }

    #[test]
    fn the_good_version_is_never_refused() {
        let mut r = on_trial();
        r.said(3, FromWorker::Ready("1".into()));
        assert_eq!(r.wait(180), ["term 2", "save"]);
        // The old one goes while the new one is still ending.
        assert_eq!(r.exit(3, false), [""; 0]);
        assert_eq!(r.exit(2, false), ["start 4 1", "tell 4 active"]);
        assert_eq!(r.m.slots.refused.keys().collect::<Vec<_>>(), ["2"]);
    }

    #[test]
    fn a_passed_trial_forgets_older_failures() {
        let mut slots = at("1.70.0", None);
        for v in ["1.71.0", "1.73.0"] {
            slots.refused.insert(v.into(), "x".into());
        }
        slots.trial = Some("1.72.0".into());
        let (mut r, _) = Rig::new(slots);
        r.said(1, FromWorker::Heard);
        assert_eq!(r.m.slots.refused.keys().collect::<Vec<_>>(), ["1.73.0"]);
    }

    #[test]
    fn a_machine_that_slept_was_not_waiting() {
        let mut r = on_trial();
        r.said(3, FromWorker::Ready("1".into()));
        r.now += Duration::from_secs(3600);
        assert_eq!(r.on(Event::Tick), [""; 0]);
        assert_eq!(r.said(2, FromWorker::Heard), ["term 3", "save"]);
    }

    #[test]
    fn the_one_to_go_back_to_is_kept_there() {
        let mut r = on_trial();
        assert_eq!(r.exit(3, false), [""; 0]);
        assert_eq!(r.wait(5), ["start 4 1"]);
        // Gone at the moment it is needed: started afresh.
        assert_eq!(r.exit(4, false), [""; 0]);
        assert_eq!(r.exit(2, false), ["save", "start 5 1", "tell 5 active"]);
    }

    #[test]
    fn a_shutdown_in_a_trial_says_nothing_about_the_version() {
        // systemd tells the worker too, and its exit may come first.
        let mut r = on_trial();
        assert_eq!(r.exit(2, true), [""; 0]);
        assert_eq!(r.on(Event::Stop), ["term 3"]);
        assert_eq!(r.exit(3, true), ["quit"]);
        assert_eq!(r.m.slots.trial.as_deref(), Some("2"));
        // Started again: a fresh trial.
        let (mut r, did) = Rig::new(r.m.slots);
        assert_eq!(did, ["start 1 2", "tell 1 active", "start 2 1"]);
        r.said(2, FromWorker::Ready("1".into()));
        assert_eq!(r.wait(179), [""; 0]);
        assert_eq!(r.wait(1), ["term 1", "save"]);
        assert_eq!(r.exit(1, true), ["tell 2 active"]);
    }

    #[test]
    fn a_version_that_keeps_leaving_cleanly_fails_its_trial_too() {
        let mut r = on_trial();
        let mut id = 2;
        for _ in 0..4 {
            assert_eq!(r.exit(id, true), [""; 0]);
            let did = r.wait(5);
            id = r.m.active().unwrap().0;
            assert_eq!(did, [format!("start {id} 2"), format!("tell {id} active")]);
        }
        assert_eq!(r.exit(id, true), ["save", "tell 3 active"]);
    }

    #[test]
    fn a_version_that_cannot_stand_by_never_takes_over() {
        let (mut r, _) = Rig::new(at("1", None));
        r.said(1, FromWorker::Try("2".into()));
        assert_eq!(
            r.exit(2, false),
            ["save", "tell 1 failed 2 it exited on standby (code 1)"]
        );
        assert!(r.m.slots.refused.contains_key("2"));
        assert_eq!(r.m.active(), Some((1, "1", false)));
        // Asked for again: another chance. This one hangs, while the server is away for a time.
        assert_eq!(r.said(1, FromWorker::Try("2".into())), ["start 3 2"]);
        assert!(r.m.slots.refused.is_empty());
        r.said(1, FromWorker::Silent);
        assert_eq!(r.wait(500), [""; 0]);
        r.said(1, FromWorker::Heard);
        assert_eq!(r.wait(59), [""; 0]);
        assert_eq!(
            r.wait(1),
            [
                "term 3",
                "save",
                "tell 1 failed 2 it was not ready within 60 seconds"
            ]
        );
        assert_eq!(r.exit(3, true), [""; 0]);
        // One that is another version than it should be.
        r.said(1, FromWorker::Try("2".into()));
        let did = r.said(4, FromWorker::Ready("1".into()));
        assert_eq!(did[2], "tell 1 failed 2 the program says it is 1");
        // One that is told to leave with the machine isn't refused.
        r.said(1, FromWorker::Try("5".into()));
        assert_eq!(r.exit(5, true).len(), 1);
        assert!(!r.m.slots.refused.contains_key("5"));
    }

    #[test]
    fn a_ready_version_waits_until_the_agent_hands_over() {
        let (mut r, _) = Rig::new(at("1", None));
        r.said(1, FromWorker::Try("2".into()));
        assert_eq!(r.said(1, FromWorker::Switch), [""; 0], "not ready yet");
        r.said(2, FromWorker::Ready("2".into()));
        assert_eq!(r.wait(7200), [""; 0]);
        // Asked again after a wait: still there.
        assert_eq!(r.said(1, FromWorker::Try("2".into())), ["tell 1 ready 2"]);
        // Another version instead.
        assert_eq!(
            r.said(1, FromWorker::Try("3".into())),
            ["term 2", "start 3 3"]
        );
        assert_eq!(
            r.said(1, FromWorker::Try("1".into())),
            ["tell 1 failed 1 it runs already"]
        );
        r.said(3, FromWorker::Ready("3".into()));
        // The agent crashes: its own version runs again, and asks again.
        assert_eq!(r.exit(1, false)[0], "term 3");
        assert_eq!(r.did.last().unwrap(), "tell 4 active");
        assert_eq!(r.m.active().unwrap().1, "1");
    }

    #[test]
    fn an_agent_that_says_it_leaves_and_stays_is_killed() {
        let (mut r, _) = Rig::new(at("1", None));
        r.said(1, FromWorker::Try("2".into()));
        r.said(2, FromWorker::Ready("2".into()));
        r.said(1, FromWorker::Switch);
        assert_eq!(r.wait(10), ["kill 1"]);
        assert_eq!(r.exit(1, false), ["save", "tell 2 active", "start 3 1"]);
    }

    #[test]
    fn a_version_that_keeps_crashing_later_goes_back() {
        let (mut r, _) = Rig::new(at("2", Some("1")));
        r.said(1, FromWorker::Heard);
        r.wait(61);
        // One that ran for a while is only started again.
        let mut last = r.exit(1, false);
        for n in 2..=6 {
            r.wait(10);
            let (id, v, _) = r.m.active().unwrap();
            assert_eq!((id, v), (n, "2"));
            last = r.exit(id, false);
        }
        assert_eq!(last, ["save", "start 7 1", "tell 7 active"]);
        assert_eq!(r.m.slots.current, "1");
        assert_eq!(r.m.slots.previous, None);
        assert!(r.m.slots.refused["2"].contains("5 times"));
        // Nothing to go back to: tried for ever, ever more slowly.
        for _ in 0..20 {
            let id = r.m.active().unwrap().0;
            r.exit(id, false);
            r.wait(30);
        }
        assert_eq!(r.m.active().unwrap().1, "1");
    }

    #[test]
    fn what_is_not_the_versions_fault_never_goes_back() {
        let (mut r, _) = Rig::new(at("2", Some("1")));
        for _ in 0..20 {
            let id = r.m.active().unwrap().0;
            r.exit(id, true);
            r.wait(30);
        }
        assert_eq!(r.m.slots, at("2", Some("1")));
    }

    #[test]
    fn stopping_waits_for_the_agent_and_twice_is_at_once() {
        let (mut r, _) = Rig::new(at("1", None));
        assert_eq!(r.on(Event::Stop), ["term 1"]);
        assert_eq!(r.on(Event::Stop), ["kill 1"]);
        assert_eq!(r.exit(1, false), ["quit"]);
        let (mut r, _) = Rig::new(at("1", None));
        r.on(Event::Stop);
        assert_eq!(r.wait(10), ["kill 1"]);
    }
}
