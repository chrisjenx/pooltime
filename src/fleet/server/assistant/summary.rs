//! Where each project stands, in two lines a model writes: when they are due, what they are
//! written from, and the runs.
//!
//! A project is written about again only after something they would say changed ([`Facts`]): 60 s
//! after its last change, at most once in 10 minutes and less often the more it had that day,
//! within the profile's own daily cap, and not while the assistant is paused. Nothing here goes by a timer or by who looks, and what a summary changes is no fact, so one never
//! leads to another. One profile's items and sessions go in, on a machine that serves that
//! profile; the two lines that come out are only shown.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use tokio::task::{Id, JoinError, JoinSet};

use super::budget::Daily;
use super::run::{db, Row, Survey, JUDGE_SLACK};
use super::store::{Item, StoredSummary, StoredTry};
use super::{own_folder, repo_project, Assistant, NoSummary, Standing};
use crate::config::ProfilePolicy;
use crate::fleet::proto::{
    capability, summary_text, Command, FleetSession, PrInfo, ProjectSummary, SessionInfo, Snapshot,
    StallKind, SummaryInput, SummaryItem, SummaryPr, SummarySession,
};
use crate::fleet::server::{CallError, FleetState};
use crate::fleet::view::model::{state_group, still_working, work_group, Group};
use crate::util::now_ms;

/// How long a project has to hold still before it is written about, and how long at most that
/// can put it off.
pub(crate) const SETTLE_MS: u64 = 60_000;
const LATEST_MS: u64 = 10 * 60_000;
/// The shortest time between two runs for one project, doubled with every failure up to the
/// longest. A project that had [`OFTEN`] runs today waits three times as long, and after as many
/// more six times.
pub(crate) const EVERY_MS: u64 = 10 * 60_000;
const LONGEST_MS: u64 = 6 * 3_600_000;
const OFTEN: u32 = 6;
/// Runs that may fail over the same facts before only a new change is tried.
const TRIES: u32 = 3;
/// A machine that went away before its run was queued: another try after this.
const RETRY_MS: u64 = 60_000;
/// Two short lines: a run that takes longer than this is lost.
const TIMEOUT: Duration = Duration::from_secs(120);
/// A finished session, and what the assistant answered, count this long.
const RECENT_MS: u64 = 24 * 3_600_000;

const ITEMS: usize = 12;
const SESSIONS: usize = 20;
const HANDLED: usize = 6;
const PRS: usize = 6;

/// A project in a profile.
pub(crate) type Key = (String, String);

/// How the checks of an open pull request stand.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Checks {
    Running,
    /// Passed, or it has none.
    Fine,
    Failed,
}

impl Checks {
    fn of(p: &PrInfo) -> Checks {
        if p.checks_failed > 0 {
            Checks::Failed
        } else if p.checks_pending > 0 {
            Checks::Running
        } else {
            Checks::Fine
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct PrFact {
    /// Merged or closed over open over draft, so that two sessions that know one pull request
    /// from different times don't take turns.
    rank: u8,
    state: String,
    checks: Checks,
}

/// How far a session is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum At {
    Finished,
    /// Neither at work nor finished.
    Still,
    Working,
}

/// What the two lines are about, as far as a change of it would change them. Session text is not
/// in it: a working session rewrites its own line all the time.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Facts {
    /// Of the account on the pool: another one under the same profile name is not written about
    /// from what this one said.
    pooled: bool,
    /// The open items, and which are only to check.
    items: BTreeMap<i64, bool>,
    sessions: BTreeMap<String, At>,
    prs: BTreeMap<String, PrFact>,
}

/// What the server knows of but leaves out: sessions of a machine that is offline, that the
/// owner drives or that are below `shadow`, and their items. Going there is no change.
#[derive(Default)]
struct Hidden {
    sessions: HashSet<String>,
    items: HashSet<i64>,
}

impl Facts {
    /// Whether a session of it is not finished.
    fn live(&self) -> bool {
        self.sessions.values().any(|at| *at != At::Finished)
    }

    /// Whether what was said from `self` may no longer hold at `now`.
    fn moved(&self, now: &Facts, hidden: &Hidden) -> bool {
        let items = now
            .items
            .iter()
            .any(|(id, c)| self.items.get(id) != Some(c))
            || self
                .items
                .keys()
                .any(|id| !now.items.contains_key(id) && !hidden.items.contains(id));
        // One that finished, went, came, or took up or stopped its work. A finished one that is
        // back and only stands there is news only where nothing moved before.
        let sessions = (!self.live() && now.live())
            || now
                .sessions
                .iter()
                .any(|(sid, at)| match self.sessions.get(sid) {
                    None => *at != At::Finished,
                    Some(was) => was != at && (*was, *at) != (At::Finished, At::Still),
                })
            || self.sessions.iter().any(|(sid, was)| {
                *was != At::Finished
                    && !now.sessions.contains_key(sid)
                    && !hidden.sessions.contains(sid)
            });
        // Checks that started again say nothing until they end.
        let prs = now.prs.iter().any(|(k, p)| match self.prs.get(k) {
            None => true,
            Some(was) => {
                was.state != p.state || (p.checks != Checks::Running && was.checks != p.checks)
            }
        });
        self.pooled != now.pooled || items || sessions || prs
    }
}

/// A change that waits to be written about.
struct Pending {
    facts: Facts,
    first: u64,
    last: u64,
    tries: u32,
}

/// One project's clocks (all in Unix ms).
#[derive(Default)]
struct Clock {
    /// What its last summary was written from.
    base: Option<Facts>,
    pending: Option<Pending>,
    not_before: u64,
    fails: u32,
    /// Its runs today.
    today: Daily,
}

impl Clock {
    /// Note how the project stands at `now`; true when a run is due. `busy`: one of its sessions
    /// is being looked at, so more is about to change.
    fn due(&mut self, facts: &Facts, hidden: &Hidden, busy: bool, now: Now) -> bool {
        // A clock set back must not keep it waiting longer than it would from now.
        self.not_before = self
            .not_before
            .min(now.ms.saturating_add(self.wait(now.at)));
        let now = now.ms;
        if !self.stale(facts, hidden) {
            self.pending = None;
            return false;
        }
        match &mut self.pending {
            Some(p) if !p.facts.moved(facts, hidden) => {
                (p.first, p.last) = (p.first.min(now), p.last.min(now));
            }
            Some(p) => {
                p.facts = facts.clone();
                p.first = p.first.min(now);
                p.last = now;
                p.tries = 0;
            }
            None => {
                self.pending = Some(Pending {
                    facts: facts.clone(),
                    first: now,
                    last: now,
                    tries: 0,
                });
            }
        }
        let Some(p) = &self.pending else { return false };
        let latest = now >= p.first.saturating_add(LATEST_MS);
        let still = now >= p.last.saturating_add(SETTLE_MS) && !busy;
        (still || latest) && now >= self.not_before && p.tries < TRIES
    }

    fn stale(&self, facts: &Facts, hidden: &Hidden) -> bool {
        self.base.as_ref().is_none_or(|b| b.moved(facts, hidden))
    }

    /// How long from one run to the next, after those it had by `at`.
    fn wait(&self, at: OffsetDateTime) -> u64 {
        let every = match self.today.on(at) / OFTEN {
            0 => EVERY_MS,
            1 => 3 * EVERY_MS,
            _ => 6 * EVERY_MS,
        };
        match self.fails {
            0 => every,
            n => every.max(EVERY_MS.saturating_mul(1 << n.min(10)).min(LONGEST_MS)),
        }
    }

    fn started(&mut self, now: Now) {
        self.today.ran(now.at);
        self.not_before = now.ms.saturating_add(self.wait(now.at));
        if let Some(p) = &mut self.pending {
            p.tries += 1;
        }
    }

    fn wrote(&mut self, from: Facts) {
        self.base = Some(from);
        self.pending = None;
        self.fails = 0;
    }

    fn failed(&mut self, started: Now) {
        self.fails = self.fails.saturating_add(1);
        self.not_before = started.ms.saturating_add(self.wait(started.at));
    }

    /// The run that `started` never went out.
    fn not_sent(&mut self, started: Now, now: u64) {
        self.today.refund(started.at);
        self.not_before = now.saturating_add(RETRY_MS);
        if let Some(p) = &mut self.pending {
            p.tries = p.tries.saturating_sub(1);
        }
    }

    fn stored(&self, key: &Key) -> StoredTry {
        StoredTry {
            profile: key.0.clone(),
            project: key.1.clone(),
            not_before: self.not_before,
            fails: self.fails,
            day: self.today.kept(),
        }
    }
}

/// A moment by the loop's clock, and the day it counts for.
#[derive(Clone, Copy)]
struct Now {
    ms: u64,
    at: OffsetDateTime,
}

/// What one pass sees of a project, for one account: two that share a profile's name (on the
/// pool on one machine, on its own account on another) are apart.
struct Seen<'a> {
    policy: ProfilePolicy,
    /// The sessions online that are not hidden.
    rows: Vec<&'a Row>,
    /// Those and the offline ones it may be told of.
    known: HashSet<&'a str>,
    items: Vec<&'a Item>,
    /// A decision or a flag is listed under the project, whether the run is told of it or not.
    waits: bool,
    hidden: Hidden,
}

/// How a run ended.
pub(super) enum End {
    Wrote(Standing),
    NotSent,
    Failed,
}

struct Running {
    key: Key,
    facts: Facts,
    started: Now,
}

/// The loop's own state of every project's summary, and the runs in flight.
#[derive(Default)]
pub(crate) struct Summaries {
    clocks: BTreeMap<Key, Clock>,
    loaded: bool,
    pub(super) jobs: JoinSet<End>,
    ids: HashMap<Id, Running>,
    /// One was written since the last pass: views are told once it is marked current.
    fresh: bool,
    /// How far tests moved the clock on.
    #[cfg(test)]
    pub(crate) ahead: u64,
    /// Runs asked of the budget, and prompts put together.
    #[cfg(test)]
    pub(crate) asked: (u32, u32),
}

impl Summaries {
    fn now(&self) -> u64 {
        #[cfg(test)]
        return now_ms() + self.ahead;
        #[cfg(not(test))]
        now_ms()
    }

    /// One pass: note what changed, mark what no longer holds, and start what is due, one run
    /// per profile at a time. `busy` are the sessions a job is looking at.
    pub(super) async fn pass(
        &mut self,
        state: &Arc<FleetState>,
        a: &Arc<Assistant>,
        survey: &Survey,
        busy: &HashSet<String>,
    ) {
        if !self.load(a).await {
            return;
        }
        let moment = Now {
            ms: self.now(),
            at: OffsetDateTime::now_utc(),
        };
        let now = moment.ms;
        let snap = state.snapshot();
        let seen = seen(survey);
        let mut stale = BTreeSet::new();
        let mut due = Vec::new();
        for (key, s) in &seen {
            let facts = s.facts(now);
            let clock = self.clocks.entry(key.clone()).or_default();
            if clock.stale(&facts, &s.hidden) {
                stale.insert(key.clone());
            }
            let level = survey.lookup.project_level(&key.0, &key.1, &s.policy);
            if !level.judges() || (facts.items.is_empty() && !facts.live()) {
                clock.pending = None;
                continue;
            }
            let looked_at = |r: &&Row| busy.contains(&r.session.info.session_id);
            let any_busy = s.rows.iter().any(looked_at);
            if clock.due(&facts, &s.hidden, any_busy, moment) {
                let first = clock.pending.as_ref().map_or(now, |p| p.first);
                due.push(((facts.items.is_empty(), first), key, s, facts));
            }
        }
        let marked = a.mark_standings(|key| stale.contains(key) || !seen.contains_key(key));
        if marked || std::mem::take(&mut self.fresh) {
            state.bump();
        }
        if survey.lookup.paused() {
            return;
        }
        let mut stopped = HashSet::new();
        // Those that need the owner first, then the longest wait.
        due.sort_by_key(|d| d.0);
        for (_, key, s, facts) in due {
            if stopped.contains(&key.0) || self.ids.values().any(|r| r.key.0 == key.0) {
                continue;
            }
            let Some(machine) = machine_for(a, &snap, s) else {
                continue;
            };
            let Some(clock) = self.clocks.get_mut(key) else {
                continue;
            };
            #[cfg(test)]
            {
                self.asked.0 += 1;
            }
            let own = clock.today.on(moment.at);
            match a.take_summary(&s.policy, own, moment.at).await {
                Ok(()) => {}
                Err(NoSummary::Project) => continue,
                Err(NoSummary::Profile(why)) => {
                    tracing::debug!(profile = %key.0, why, "assistant: no summary");
                    stopped.insert(key.0.clone());
                    continue;
                }
            }
            clock.started(moment);
            // Kept before it goes out, so a restart under it doesn't start another.
            keep_try(a, clock.stored(key)).await;
            let same = clock
                .base
                .as_ref()
                .is_some_and(|b| b.pooled == facts.pooled);
            let previous = a.standing(&key.0, &key.1).filter(|_| same);
            #[cfg(test)]
            {
                self.asked.1 += 1;
            }
            let input = s.input(a, key, now, previous.and_then(|p| p.text)).await;
            let job = Job {
                key: key.clone(),
                machine,
                policy: s.policy.clone(),
                input,
                waits: s.waits,
                facts: facts.clone(),
                counted: moment.at,
                read: now_ms(),
            };
            let handle = self.jobs.spawn(job.run(state.clone(), a.clone()));
            let running = Running {
                key: key.clone(),
                facts,
                started: moment,
            };
            self.ids.insert(handle.id(), running);
        }
    }

    pub(super) async fn finish(&mut self, a: &Arc<Assistant>, r: Result<(Id, End), JoinError>) {
        let (id, end) = match r {
            Ok(v) => v,
            Err(e) => (e.id(), End::Failed),
        };
        let Some(run) = self.ids.remove(&id) else {
            return;
        };
        let now = self.now();
        let clock = self.clocks.entry(run.key.clone()).or_default();
        let standing = match end {
            End::Wrote(standing) => {
                clock.wrote(run.facts);
                Some(standing)
            }
            End::NotSent => {
                clock.not_sent(run.started, now);
                None
            }
            End::Failed => {
                clock.failed(run.started);
                None
            }
        };
        keep_try(a, clock.stored(&run.key)).await;
        if let Some(standing) = standing {
            a.keep_standing(run.key, standing);
            self.fresh = true;
        }
    }

    /// The clocks as they were before a restart, once; false while the store can't say.
    async fn load(&mut self, a: &Arc<Assistant>) -> bool {
        if self.loaded {
            return true;
        }
        let kept = db(a, |st| Ok((st.summaries()?, st.summary_tries()?))).await;
        let Ok((kept, tries)) = kept else {
            return false;
        };
        for s in kept {
            let base = s.facts.and_then(|f| serde_json::from_str(&f).ok());
            let clock = self.clocks.entry((s.profile, s.project)).or_default();
            clock.base = base;
        }
        for t in tries {
            let clock = self.clocks.entry((t.profile, t.project)).or_default();
            clock.not_before = t.not_before;
            clock.fails = t.fails;
            clock.today = Daily::of(&t.day).unwrap_or_default();
        }
        self.loaded = true;
        true
    }
}

async fn keep_try(a: &Arc<Assistant>, t: StoredTry) {
    if let Err(e) = db(a, move |st| st.set_summary_try(&t)).await {
        tracing::warn!(error = %e, "assistant: a summary's try was not kept");
    }
}

/// Every project with a session online, with what is its own. Where two accounts under one
/// profile name have it, the one that may be written about, and of two such the pooled one: they
/// show as one project, and what is said of it is about one account only.
fn seen(survey: &Survey) -> BTreeMap<Key, Seen<'_>> {
    // An owner's or a quiet session's text goes nowhere. The pause caps levels at `shadow`, so it
    // never hides one.
    let kept = |r: &Row| !r.driving && r.level.judges();
    let of = |r: &Row| {
        let project = repo_project(&r.session.info.project);
        // One session in a folder of its own is no project: its decisions say where it stands.
        (!project.is_empty() && !own_folder(&project)).then(|| (r.policy.profile.clone(), project))
    };
    let mut all: Vec<(Key, Seen)> = Vec::new();
    for r in &survey.rows {
        let Some(key) = of(r) else { continue };
        let at = all
            .iter()
            .position(|(k, s)| *k == key && s.policy == r.policy)
            .unwrap_or_else(|| {
                let seen = Seen {
                    policy: r.policy.clone(),
                    rows: Vec::new(),
                    known: HashSet::new(),
                    items: Vec::new(),
                    waits: false,
                    hidden: Hidden::default(),
                };
                all.push((key, seen));
                all.len() - 1
            });
        let s = &mut all[at].1;
        s.waits |= r.session.info.needs_you.is_some();
        let sid = &r.session.info.session_id;
        if kept(r) {
            s.rows.push(r);
            s.known.insert(sid);
        } else {
            s.hidden.sessions.insert(sid.clone());
        }
    }
    for r in &survey.offline {
        let key = of(r);
        let sid = &r.session.info.session_id;
        for (k, s) in &mut all {
            s.hidden.sessions.insert(sid.clone());
            if key.as_ref() == Some(k) && s.policy == r.policy && kept(r) {
                s.known.insert(sid);
            }
        }
    }
    // By its session: one that is not known of here is not its own, or of nobody known.
    for i in &survey.open {
        let project = repo_project(&i.project);
        for (k, s) in &mut all {
            if (&k.0, &k.1) != (&i.profile, &project) {
                continue;
            }
            s.waits |= i.waits();
            if s.known.contains(i.session_id.as_str()) {
                s.items.push(i);
            } else {
                s.hidden.items.insert(i.id);
            }
        }
    }
    all.sort_by_key(|(k, s)| {
        let level = survey.lookup.project_level(&k.0, &k.1, &s.policy);
        (level.judges(), !s.rows.is_empty(), s.policy.pooled)
    });
    // The last of a key stays.
    all.into_iter().collect()
}

/// An online machine that serves the project's profile, on the same account, and writes
/// summaries: one that runs its sessions before any other.
fn machine_for(a: &Assistant, snap: &Snapshot, s: &Seen) -> Option<String> {
    let serves = |m: &&crate::fleet::proto::MachineInfo| {
        m.online
            && m.capabilities.iter().any(|c| c == capability::SUMMARISE)
            && m.profiles
                .iter()
                .any(|p| !p.missing && a.cfg().policy(Some(&p.id), p.pooled) == s.policy)
    };
    let of = |name: &str| s.rows.iter().filter(|r| r.session.machine == name).count();
    snap.machines
        .iter()
        .filter(serves)
        .max_by_key(|m| of(&m.name))
        .map(|m| m.name.clone())
}

/// How a session stands, as it is told: one with a flag up that goes on with other work is at it.
fn stands(i: &SessionInfo) -> Group {
    if still_working(i) {
        work_group(i)
    } else {
        state_group(i)
    }
}

fn finished(s: &FleetSession) -> bool {
    state_group(&s.info) == Group::Completed
}

/// Whether a session counts: at work, or finished lately.
fn counts(s: &FleetSession, now: u64) -> bool {
    !finished(s)
        || s.info
            .finished_at
            .is_some_and(|at| at.saturating_add(RECENT_MS) >= now)
}

/// The state of a pull request that is known, and how far along it is.
fn pr_state(p: &PrInfo) -> Option<(u8, &str)> {
    match p.state.as_str() {
        "draft" => Some((0, "draft")),
        "open" => Some((1, "open")),
        "closed" => Some((2, "closed")),
        "merged" => Some((3, "merged")),
        _ => None,
    }
}

fn pr_key(p: &PrInfo) -> String {
    if p.url.is_empty() {
        p.number.to_string()
    } else {
        p.url.clone()
    }
}

impl Seen<'_> {
    fn sessions(&self, now: u64) -> impl Iterator<Item = &FleetSession> {
        let all = self.rows.iter().map(|r| &r.session);
        all.filter(move |s| counts(s, now))
    }

    fn facts(&self, now: u64) -> Facts {
        let mut f = Facts {
            pooled: self.policy.pooled,
            ..Facts::default()
        };
        for i in &self.items {
            // What it answered by itself waits on nobody.
            if i.waits() || i.to_check {
                f.items.insert(i.id, i.to_check);
            }
        }
        for s in self.sessions(now) {
            // A flag stops no work: raising or settling one is no reason to write again.
            let at = match work_group(&s.info) {
                Group::Completed => At::Finished,
                Group::Working => At::Working,
                _ => At::Still,
            };
            f.sessions.insert(s.info.session_id.clone(), at);
            for p in &s.info.prs {
                let Some((rank, state)) = pr_state(p) else {
                    continue;
                };
                let open = rank < 2;
                let fact = PrFact {
                    rank,
                    state: state.to_owned(),
                    checks: if open { Checks::of(p) } else { Checks::Fine },
                };
                let had = f.prs.entry(pr_key(p)).or_insert_with(|| fact.clone());
                if fact > *had {
                    *had = fact;
                }
            }
        }
        f
    }

    async fn input(
        &self,
        a: &Arc<Assistant>,
        key: &Key,
        now: u64,
        previous: Option<ProjectSummary>,
    ) -> SummaryInput {
        let mut items: Vec<Item> = self
            .items
            .iter()
            .filter(|i| i.waits() || i.to_check)
            .map(|i| a.with_text((*i).clone()))
            .collect();
        items.sort_by_key(|i| (i.to_check, i.created_at));
        let more_items = items.len().saturating_sub(ITEMS);
        items.truncate(ITEMS);
        let items = items.iter().map(|i| self.item(i, now)).collect();

        let mut sessions: Vec<&FleetSession> = self.sessions(now).collect();
        let order = |s: &FleetSession| match stands(&s.info) {
            Group::Working => 0,
            Group::NeedsInput => 1,
            Group::Completed => 4,
            Group::Scheduled => 3,
            _ => 2,
        };
        let newest = |s: &FleetSession| std::cmp::Reverse(s.info.finished_at);
        sessions.sort_by_key(|s| (order(s), newest(s)));
        let more_sessions = sessions.len().saturating_sub(SESSIONS);
        sessions.truncate(SESSIONS);
        let mut told = HashSet::new();
        let sessions = sessions.iter().map(|s| session(s, &mut told)).collect();

        let since = now_ms().saturating_sub(RECENT_MS);
        let handled = db(a, move |st| st.handled_since(since)).await;
        let handled = handled
            .unwrap_or_default()
            .into_iter()
            .filter(|i| i.profile == key.0 && repo_project(&i.project) == key.1)
            .filter(|i| self.known.contains(i.session_id.as_str()))
            .map(|i| a.with_text(i))
            .filter_map(|i| {
                let asked = summary_text(i.question.as_deref()?, 100)?;
                let said = summary_text(i.reply.as_deref()?, 60)?;
                Some(format!("{asked} -> {said}"))
            })
            .take(HANDLED)
            .collect();
        SummaryInput {
            items,
            more_items,
            sessions,
            more_sessions,
            handled,
            previous,
        }
    }

    fn item(&self, i: &Item, now: u64) -> SummaryItem {
        let live = self
            .rows
            .iter()
            .map(|r| &r.session.info)
            .find(|s| s.session_id == i.session_id);
        let name = live.map_or(i.name.as_str(), |s| s.name.as_str());
        let of = |t: Option<&String>, max| t.and_then(|t| summary_text(t, max));
        let b = i.brief.as_ref();
        // One that says it needs nothing is told by its question: it does wait.
        let needs = b
            .and_then(|b| of(b.needs.as_ref(), 120))
            .filter(|n| i.to_check || !n.starts_with("Nothing"));
        // A profile that keeps no text has none of it after a restart: the session's own.
        let asked = i.question.as_ref();
        let asked = asked.or_else(|| live.and_then(|s| s.needs.as_ref()));
        SummaryItem {
            session: summary_text(name, 60).unwrap_or_default(),
            stall: stall_name(i.stall),
            waiting_minutes: now.saturating_sub(i.created_at) / 60_000,
            to_check: i.to_check,
            topic: b.and_then(|b| of(b.topic.as_ref(), 40)),
            summary: b.and_then(|b| of(b.summary.as_ref(), 180)),
            question: if needs.is_none() {
                of(asked, 240)
            } else {
                None
            },
            needs,
        }
    }
}

/// Whether a sentence says that nothing waits on the owner. One about something else that waits
/// on nobody ("nothing ships before", "nothing else needs you") does not.
fn denies(sentence: &str) -> bool {
    let low = sentence.to_lowercase();
    low.split([',', ';', ':', '(', ')']).any(|clause| {
        let words: Vec<&str> = clause
            .split(|c: char| !c.is_alphanumeric() && c != '\'')
            .filter(|w| !w.is_empty())
            .collect();
        (0..words.len()).any(|at| {
            if !matches!(words[at], "nothing" | "none" | "no" | "nobody") {
                return false;
            }
            let rest = &words[at + 1..];
            let on = rest
                .iter()
                .position(|w| matches!(*w, "and" | "but" | "yet" | "so"));
            let rest = &rest[..on.unwrap_or(rest.len())];
            let has = |of: &[&str]| rest.iter().any(|w| of.contains(w));
            if has(&["else", "other", "others", "more", "further", "longer"]) {
                return false;
            }
            let yours = has(&["you", "your"]);
            let decide = has(&["decide", "decision", "decisions", "answer", "input"]);
            let waits = [
                "need", "needs", "needed", "wait", "waits", "waiting", "pending", "requires",
                "block", "blocks", "blocked", "blocking", "holds", "holding", "stops", "stopping",
            ];
            let first = rest.iter().take(4).position(|w| waits.contains(w));
            match first {
                Some(n) => yours || decide || n + 1 == rest.len(),
                None => {
                    matches!(rest.first(), Some(&"for") if yours)
                        || (words[at] == "nothing" && rest.first() == Some(&"to") && decide)
                }
            }
        })
    })
}

/// What `sentence` says before it ends in "and nothing waits", as a sentence: only where that is a
/// clause of its own at its very end, and what comes before stands without it.
fn before_denial(sentence: &str) -> Option<String> {
    const LEANS: &[&str] = &[
        "after", "although", "as", "because", "before", "both", "if", "now", "once", "since",
        "though", "until", "when", "while", "with",
    ];
    let joins = ["; ", " and ", " but "].iter();
    let at = joins.filter_map(|j| Some((sentence.rfind(j)?, j.len())));
    let (at, join) = at.max()?;
    let (head, tail) = (&sentence[..at], &sentence[at + join..]);
    let first = |t: &str| {
        t.split_whitespace()
            .next()
            .unwrap_or_default()
            .to_lowercase()
    };
    let denial = ["nothing", "none", "no", "nobody"].contains(&first(tail).as_str());
    let ends = !tail.contains([',', ';', ':', '(', ')']) && denies(tail);
    let whole = head.split_whitespace().count() > 2
        && !LEANS.contains(&first(head).as_str())
        && !denies(head);
    let head = head.trim_end_matches([',', ' ']);
    (denial && ends && whole).then(|| format!("{head}."))
}

/// `s` without the sentences that say nothing waits on the owner, where something does
/// (`waits`): a decision may be there only to be waved through, and still is one.
pub(crate) fn no_denial(s: ProjectSummary, waits: bool) -> ProjectSummary {
    if !waits {
        return s;
    }
    let rid = |text: Option<String>| {
        let text = text?;
        let kept = text
            .split_inclusive(". ")
            .map(str::trim)
            .filter_map(|t| match denies(t) {
                true => before_denial(t),
                false => Some(t.to_owned()),
            });
        let kept: Vec<String> = kept.collect();
        (!kept.is_empty()).then(|| kept.join(" "))
    };
    ProjectSummary {
        overall: rid(s.overall),
        moving: rid(s.moving),
    }
}

fn stall_name(s: StallKind) -> String {
    let v = serde_json::to_value(s).unwrap_or_default();
    v.as_str().unwrap_or_default().to_owned()
}

/// A session as the summary is told of it; a pull request `told` of already is left out.
fn session(s: &FleetSession, told: &mut HashSet<String>) -> SummarySession {
    let i = &s.info;
    let state = match stands(i) {
        Group::Working => "working",
        Group::NeedsInput => "waiting",
        Group::Scheduled => "scheduled",
        Group::Completed => "done",
        _ => "idle",
    };
    let mut prs: Vec<(&PrInfo, u8, &str)> = i
        .prs
        .iter()
        .filter_map(|p| pr_state(p).map(|(rank, state)| (p, rank, state)))
        .filter(|(p, _, _)| told.insert(pr_key(p)))
        .collect();
    // Open ones first; the newest first in each, as the agent lists them.
    prs.sort_by_key(|(_, rank, _)| *rank >= 2);
    let prs = prs.into_iter().take(PRS);
    SummarySession {
        name: summary_text(&i.name, 60).unwrap_or_default(),
        state: state.into(),
        detail: i.detail.as_deref().and_then(|t| summary_text(t, 160)),
        waiting_for: i.waiting_for.as_deref().and_then(|t| summary_text(t, 80)),
        prs: prs
            .map(|(p, rank, state)| SummaryPr {
                number: p.number,
                title: summary_text(&p.title, 60).unwrap_or_default(),
                state: state.into(),
                checks: (rank < 2 && p.checks_passed + p.checks_failed + p.checks_pending > 0)
                    .then(|| match Checks::of(p) {
                        Checks::Running => "running".into(),
                        Checks::Fine => "passed".into(),
                        Checks::Failed => "failed".into(),
                    }),
            })
            .collect(),
    }
}

/// One run, counted already.
struct Job {
    key: Key,
    machine: String,
    policy: ProfilePolicy,
    input: SummaryInput,
    /// A decision or a flag is listed under the project.
    waits: bool,
    facts: Facts,
    counted: OffsetDateTime,
    /// When what it is told was read (Unix ms).
    read: u64,
}

impl Job {
    async fn run(self, state: Arc<FleetState>, a: Arc<Assistant>) -> End {
        let (profile, project) = self.key.clone();
        let timeout = TIMEOUT.min(a.cfg().judge_timeout);
        let command = Command::Summarise {
            profile: profile.clone(),
            project: project.clone(),
            input: self.input,
            model: self.policy.routine_model.clone(),
            timeout_secs: Some(u32::try_from(timeout.as_secs()).unwrap_or(u32::MAX)),
        };
        let result = state
            .call_quietly(&self.machine, command, timeout + JUDGE_SLACK)
            .await;
        let said = match result {
            Err(CallError::Enqueue(_)) => {
                a.refund_summary(&self.policy, self.counted).await;
                return End::NotSent;
            }
            Ok(r) if r.ok => r.summary.and_then(ProjectSummary::tidy),
            _ => None,
        };
        let Some(said) = said else {
            tracing::info!(profile, project, "assistant: summary failed");
            return End::Failed;
        };
        tracing::info!(profile, project, "assistant: summary");
        // With only a denial there is nothing to show, and it would say the same again: the
        // facts show until something changes.
        let text = no_denial(said, self.waits).tidy();
        let keep = StoredSummary {
            profile: profile.clone(),
            project: project.clone(),
            text: text.clone(),
            at: self.read,
            facts: serde_json::to_string(&self.facts).ok(),
        };
        let store_text = self.policy.store_text;
        if let Err(e) = db(&a, move |st| st.set_summary(&keep, store_text)).await {
            tracing::warn!(error = %e, "assistant: summary not stored");
        }
        End::Wrote(Standing {
            text,
            at: self.read,
            stale: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(items: &[i64], sessions: &[(&str, bool)]) -> Facts {
        let at = |live| if live { At::Working } else { At::Finished };
        Facts {
            pooled: true,
            items: items.iter().map(|i| (*i, false)).collect(),
            sessions: sessions
                .iter()
                .map(|(s, l)| (s.to_string(), at(*l)))
                .collect(),
            prs: BTreeMap::new(),
        }
    }

    #[test]
    fn nothing_needs_you_is_not_said_over_something_that_waits() {
        let of = |t: &str| ProjectSummary {
            overall: Some(t.into()),
            moving: None,
        };
        let said = |t: &str, waits| no_denial(of(t), waits).overall;
        let both = "Nothing needs you. The cart is built.";
        assert_eq!(said(both, true).as_deref(), Some("The cart is built."));
        assert_eq!(said(both, false).as_deref(), Some(both));
        assert_eq!(said("Nothing waits on you; the cart is built.", true), None);
        // Whichever sentence, and in other words.
        for no in [
            "No decisions wait on you.",
            "No decision is waiting for you.",
            "None of the designs need you.",
            "Nothing for you to do.",
            "Nothing blocks you.",
            "Nothing is holding you up.",
            "There is nothing to decide.",
            "No input needed.",
        ] {
            let text = format!("The cart is built. {no} The logo is drawn.");
            let left = "The cart is built. The logo is drawn.";
            assert_eq!(said(&text, true).as_deref(), Some(left), "{no}");
            assert_eq!(said(&text, false), Some(text));
        }
        // What a sentence says before that stays.
        for (text, left) in [
            (
                "The cart is built and nothing waits.",
                Some("The cart is built."),
            ),
            (
                "The search is fixed, and nothing is waiting.",
                Some("The search is fixed."),
            ),
            (
                "The cart is built; nothing needs you!",
                Some("The cart is built."),
            ),
            (
                "The logo is drawn and the cart is built, but nothing needs you. All pass.",
                Some("The logo is drawn and the cart is built. All pass."),
            ),
            // Not where more follows, or nothing whole comes before.
            ("The cart is built and nothing waits, so far.", None),
            ("Now that the cart is built, nothing needs you.", None),
            ("Once it is built and nothing waits.", None),
            ("The cart is built, no input needed.", None),
            ("As the cart is built, nothing waits.", None),
            ("Today, nothing needs you.", None),
            ("Nothing waits and nothing needs you.", None),
        ] {
            assert_eq!(said(text, true).as_deref(), left, "{text}");
        }
        // These are no denials.
        for yes in [
            "Nothing ships before the logo is picked. Checkout is built.",
            "The logo waits on you. Nothing else needs you.",
            "The cart no longer needs you; the logo does.",
            "No tests fail. The logo waits for your choice.",
            "Nothing blocks the cart. The logo waits for your choice.",
            "The shop has no search yet and needs your pick.",
        ] {
            assert_eq!(said(yes, true).as_deref(), Some(yes));
        }
    }

    #[test]
    fn a_session_out_of_sight_is_no_change_and_one_that_ended_is() {
        let was = facts(&[1], &[("s1", true), ("s2", true)]);
        let now = facts(&[], &[("s2", true)]);
        let hidden = Hidden {
            sessions: ["s1".to_owned()].into(),
            items: [1].into(),
        };
        assert!(!was.moved(&now, &hidden));
        assert!(was.moved(&now, &Hidden::default()));
        let gone = facts(&[1], &[("s2", true)]);
        assert!(was.moved(&gone, &Hidden::default()));
        let none = Hidden::default();
        let of = |one: At, two: At| Facts {
            sessions: [("s1".to_owned(), one), ("s2".to_owned(), two)].into(),
            ..Facts::default()
        };
        // Taking up its work and stopping are news; a finished one that is back and stands
        // there only where nothing moved.
        use At::{Finished, Still, Working};
        assert!(of(Working, Working).moved(&of(Still, Working), &none));
        assert!(of(Still, Working).moved(&of(Working, Working), &none));
        assert!(of(Finished, Working).moved(&of(Working, Working), &none));
        assert!(!of(Finished, Working).moved(&of(Still, Working), &none));
        assert!(of(Finished, Finished).moved(&of(Still, Finished), &none));
    }

    fn now(ms: u64) -> Now {
        Now {
            ms,
            at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn a_clock_set_back_holds_nothing_up() {
        let (mut c, none) = (Clock::default(), Hidden::default());
        let day = 24 * 3_600_000;
        c.started(now(day));
        c.failed(now(day));
        let f = facts(&[1], &[]);
        assert!(!c.due(&f, &none, false, now(1_000)));
        assert!(!c.due(&f, &none, false, now(1_000 + EVERY_MS)));
        assert!(c.due(&f, &none, false, now(1_000 + 2 * EVERY_MS)));
        // Set back again while it waits to settle.
        c.pending = None;
        c.not_before = 0;
        assert!(!c.due(&f, &none, false, now(day)));
        assert!(!c.due(&f, &none, false, now(5_000)));
        assert!(c.due(&f, &none, false, now(5_000 + SETTLE_MS)));
    }

    #[test]
    fn a_project_that_never_holds_still_is_written_about_all_the_same() {
        let (mut c, none) = (Clock::default(), Hidden::default());
        let first =
            (0..100).find(|n| c.due(&facts(&[*n], &[]), &none, true, now(*n as u64 * 30_000)));
        assert_eq!(
            first,
            Some(20),
            "ten minutes on, though a session is looked at"
        );
    }
}
