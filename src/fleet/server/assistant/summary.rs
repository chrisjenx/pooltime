//! Where each project stands, in two lines a model writes: when they are due, what they are
//! written from, and the runs.
//!
//! A project is written about again only after something they would say changed ([`Facts`]): 60 s
//! after its last change, at most once in 10 minutes, within the profile's own daily cap. Nothing
//! here goes by a timer or by who looks, and what a summary changes is no fact, so one never
//! leads to another. One profile's items and sessions go in, on a machine that serves that
//! profile; the two lines that come out are only shown.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use tokio::task::{Id, JoinError, JoinSet};

use super::run::{db, Row, Survey, JUDGE_SLACK};
use super::store::{Item, StoredSummary};
use super::{repo_project, Assistant, Standing};
use crate::config::ProfilePolicy;
use crate::fleet::proto::{
    capability, summary_text, Command, FleetSession, PrInfo, ProjectSummary, Snapshot, StallKind,
    SummaryInput, SummaryItem, SummaryPr, SummarySession,
};
use crate::fleet::server::{CallError, FleetState};
use crate::fleet::view::model::{state_group, Group};
use crate::util::now_ms;

/// How long a project has to hold still before it is written about, and how long at most that
/// can put it off.
pub(crate) const SETTLE_MS: u64 = 60_000;
const LATEST_MS: u64 = 10 * 60_000;
/// The shortest time between two runs for one project, doubled with every failure up to the
/// longest.
pub(crate) const EVERY_MS: u64 = 10 * 60_000;
const LONGEST_MS: u64 = 6 * 3_600_000;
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

/// What the two lines are about, as far as a change of it would change them. Session text is not
/// in it: a working session rewrites its own line all the time.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Facts {
    /// The open items, and which are only to check.
    items: BTreeMap<i64, bool>,
    /// The sessions, and which are not finished.
    sessions: BTreeMap<String, bool>,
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
    /// Whether what was said from `self` may no longer hold at `now`.
    fn moved(&self, now: &Facts, hidden: &Hidden) -> bool {
        let live = |f: &Facts| f.sessions.values().any(|l| *l);
        let items = now
            .items
            .iter()
            .any(|(id, c)| self.items.get(id) != Some(c))
            || self
                .items
                .keys()
                .any(|id| !now.items.contains_key(id) && !hidden.items.contains(id));
        // One that finished or went, or a new one. A finished one that goes on is news only
        // where nothing moved before.
        let sessions = (!live(self) && live(now))
            || now
                .sessions
                .iter()
                .any(|(sid, l)| match self.sessions.get(sid) {
                    None => *l,
                    Some(was) => *was && !*l,
                })
            || self.sessions.iter().any(|(sid, was)| {
                *was && !now.sessions.contains_key(sid) && !hidden.sessions.contains(sid)
            });
        // Checks that started again say nothing until they end.
        let prs = now.prs.iter().any(|(k, p)| match self.prs.get(k) {
            None => true,
            Some(was) => {
                was.state != p.state || (p.checks != Checks::Running && was.checks != p.checks)
            }
        });
        items || sessions || prs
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
}

impl Clock {
    /// Note how the project stands at `now`; true when a run is due. `busy`: one of its sessions
    /// is being looked at, so more is about to change.
    fn due(&mut self, facts: &Facts, hidden: &Hidden, busy: bool, now: u64) -> bool {
        if !self.stale(facts, hidden) {
            self.pending = None;
            return false;
        }
        match &mut self.pending {
            Some(p) if !p.facts.moved(facts, hidden) => {}
            Some(p) => {
                p.facts = facts.clone();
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

    fn started(&mut self, now: u64) {
        self.not_before = now.saturating_add(EVERY_MS);
        if let Some(p) = &mut self.pending {
            p.tries += 1;
        }
    }

    fn wrote(&mut self, from: Facts) {
        self.base = Some(from);
        self.pending = None;
        self.fails = 0;
    }

    fn failed(&mut self, started: u64) {
        self.fails = self.fails.saturating_add(1);
        let wait = EVERY_MS.saturating_mul(1 << self.fails.min(10));
        self.not_before = started.saturating_add(wait.min(LONGEST_MS));
    }

    /// The run never went out.
    fn not_sent(&mut self, now: u64) {
        self.not_before = now.saturating_add(RETRY_MS);
        if let Some(p) = &mut self.pending {
            p.tries = p.tries.saturating_sub(1);
        }
    }
}

/// What one pass sees of a project.
struct Seen<'a> {
    /// Of the strictest of its sessions, should they differ.
    policy: ProfilePolicy,
    rows: Vec<&'a Row>,
    items: Vec<&'a Item>,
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
    /// By the loop's clock.
    started: u64,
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
        let now = self.now();
        let snap = state.snapshot();
        let seen = seen(survey, &snap);
        let mut stale = BTreeSet::new();
        let mut due = Vec::new();
        for (key, s) in &seen {
            let facts = s.facts(now);
            let clock = self.clocks.entry(key.clone()).or_default();
            if clock.stale(&facts, &s.hidden) {
                stale.insert(key.clone());
            }
            let level = survey.lookup.project_level(&key.0, &key.1, &s.policy);
            let live = facts.sessions.values().any(|l| *l);
            if !level.judges() || (facts.items.is_empty() && !live) {
                clock.pending = None;
                continue;
            }
            let looked_at = |r: &&Row| busy.contains(&r.session.info.session_id);
            let any_busy = s.rows.iter().any(looked_at);
            if clock.due(&facts, &s.hidden, any_busy, now) {
                let first = clock.pending.as_ref().map_or(now, |p| p.first);
                due.push(((facts.items.is_empty(), first), key, s, facts));
            }
        }
        let marked = a.mark_standings(|key| stale.contains(key) || !seen.contains_key(key));
        if marked || std::mem::take(&mut self.fresh) {
            state.bump();
        }
        // Those that need the owner first, then the longest wait.
        due.sort_by_key(|d| d.0);
        for (_, key, s, facts) in due {
            if self.ids.values().any(|r| r.key.0 == key.0) {
                continue;
            }
            let Some(machine) = machine_for(&snap, s) else {
                continue;
            };
            let input = s.input(a, key, now).await;
            let at = OffsetDateTime::now_utc();
            if let Err(why) = a.take_summary(&s.policy, at).await {
                tracing::debug!(profile = %key.0, why, "assistant: no summary");
                continue;
            }
            if let Some(c) = self.clocks.get_mut(key) {
                c.started(now);
            }
            let job = Job {
                key: key.clone(),
                machine,
                policy: s.policy.clone(),
                input,
                facts: facts.clone(),
                counted: at,
                read: now_ms(),
            };
            let handle = self.jobs.spawn(job.run(state.clone(), a.clone()));
            let running = Running {
                key: key.clone(),
                facts,
                started: now,
            };
            self.ids.insert(handle.id(), running);
        }
    }

    pub(super) fn finish(&mut self, a: &Assistant, r: Result<(Id, End), JoinError>) {
        let (id, end) = match r {
            Ok(v) => v,
            Err(e) => (e.id(), End::Failed),
        };
        let Some(run) = self.ids.remove(&id) else {
            return;
        };
        let now = self.now();
        let clock = self.clocks.entry(run.key.clone()).or_default();
        match end {
            End::Wrote(standing) => {
                clock.wrote(run.facts);
                a.keep_standing(run.key, standing);
                self.fresh = true;
            }
            End::NotSent => clock.not_sent(now),
            End::Failed => clock.failed(run.started),
        }
    }

    /// The clocks as they were before a restart, once; false while the store can't say.
    async fn load(&mut self, a: &Arc<Assistant>) -> bool {
        if self.loaded {
            return true;
        }
        let Ok(kept) = db(a, |st| st.summaries()).await else {
            return false;
        };
        let now = self.now();
        for s in kept {
            let clock = Clock {
                base: s.facts.and_then(|f| serde_json::from_str(&f).ok()),
                not_before: s.at.min(now).saturating_add(EVERY_MS),
                ..Clock::default()
            };
            self.clocks.insert((s.profile, s.project), clock);
        }
        self.loaded = true;
        true
    }
}

/// The projects with a session online, each with what is its own: by profile first.
fn seen<'a>(survey: &'a Survey, snap: &Snapshot) -> BTreeMap<Key, Seen<'a>> {
    let mut out: BTreeMap<Key, Seen<'a>> = BTreeMap::new();
    let mut left_out: HashSet<&str> = HashSet::new();
    for r in &survey.rows {
        let project = repo_project(&r.session.info.project);
        if project.is_empty() {
            continue;
        }
        let key = (r.policy.profile.clone(), project);
        let s = out.entry(key).or_insert_with(|| Seen {
            policy: r.policy.clone(),
            rows: Vec::new(),
            items: Vec::new(),
            hidden: Hidden::default(),
        });
        s.policy.store_text &= r.policy.store_text;
        s.policy.max_level = s.policy.max_level.min(r.policy.max_level);
        // The pause caps levels at `shadow`, so it never hides one.
        if r.driving || !r.level.judges() {
            let sid = &r.session.info.session_id;
            left_out.insert(sid);
            s.hidden.sessions.insert(sid.clone());
        } else {
            s.rows.push(r);
        }
    }
    for i in &survey.open {
        let key = (i.profile.clone(), repo_project(&i.project));
        if let Some(s) = out.get_mut(&key) {
            if left_out.contains(i.session_id.as_str()) {
                s.hidden.items.insert(i.id);
            } else {
                s.items.push(i);
            }
        }
    }
    let offline = snap.offline_sessions.iter();
    let offline: Vec<String> = offline.map(|s| s.info.session_id.clone()).collect();
    for s in out.values_mut() {
        s.hidden.sessions.extend(offline.iter().cloned());
    }
    out
}

/// An online machine that serves the project's profile, on the same account, and writes
/// summaries: one that runs its sessions before any other.
fn machine_for(snap: &Snapshot, s: &Seen) -> Option<String> {
    let serves = |m: &&crate::fleet::proto::MachineInfo| {
        m.online
            && m.capabilities.iter().any(|c| c == capability::SUMMARISE)
            && m.profiles
                .iter()
                .any(|p| p.id == s.policy.profile && !p.missing && p.pooled == s.policy.pooled)
    };
    let of = |name: &str| s.rows.iter().filter(|r| r.session.machine == name).count();
    snap.machines
        .iter()
        .filter(serves)
        .max_by_key(|m| of(&m.name))
        .map(|m| m.name.clone())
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
        let mut f = Facts::default();
        for i in &self.items {
            // What it answered by itself waits on nobody.
            if i.waits() || i.to_check {
                f.items.insert(i.id, i.to_check);
            }
        }
        for s in self.sessions(now) {
            f.sessions.insert(s.info.session_id.clone(), !finished(s));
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

    async fn input(&self, a: &Arc<Assistant>, key: &Key, now: u64) -> SummaryInput {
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
        let order = |s: &FleetSession| match state_group(&s.info) {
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
            .filter(|i| !self.hidden.sessions.contains(&i.session_id))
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
            previous: a.standing(&key.0, &key.1).and_then(|s| s.text),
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

/// `s` without a first sentence that says nothing waits on the owner, where something does
/// (`waits`): a decision may be there only to be waved through, and still is one.
fn no_denial(mut s: ProjectSummary, waits: bool) -> ProjectSummary {
    let Some(text) = s.overall.as_deref().filter(|_| waits) else {
        return s;
    };
    let low = text.to_lowercase();
    let denies = ["nothing needs", "nothing waits", "nothing is waiting"];
    if denies.iter().any(|d| low.starts_with(d)) {
        s.overall = text.split_once(". ").map(|(_, rest)| rest.to_owned());
    }
    s
}

fn stall_name(s: StallKind) -> String {
    let v = serde_json::to_value(s).unwrap_or_default();
    v.as_str().unwrap_or_default().to_owned()
}

/// A session as the summary is told of it; a pull request `told` of already is left out.
fn session(s: &FleetSession, told: &mut HashSet<String>) -> SummarySession {
    let i = &s.info;
    let state = match state_group(i) {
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
    facts: Facts,
    counted: OffsetDateTime,
    /// When what it is told was read (Unix ms).
    read: u64,
}

impl Job {
    async fn run(self, state: Arc<FleetState>, a: Arc<Assistant>) -> End {
        let (profile, project) = self.key.clone();
        let waits = self.input.items.iter().any(|i| !i.to_check);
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
            Ok(r) if r.ok => r.summary.and_then(|s| no_denial(s.tidy()?, waits).tidy()),
            _ => None,
        };
        let Some(text) = said else {
            tracing::info!(profile, project, "assistant: summary failed");
            return End::Failed;
        };
        tracing::info!(profile, project, "assistant: summary");
        let keep = StoredSummary {
            profile: profile.clone(),
            project: project.clone(),
            text: Some(text.clone()),
            at: self.read,
            facts: serde_json::to_string(&self.facts).ok(),
        };
        let store_text = self.policy.store_text;
        if let Err(e) = db(&a, move |st| st.set_summary(&keep, store_text)).await {
            tracing::warn!(error = %e, "assistant: summary not stored");
        }
        End::Wrote(Standing {
            text: Some(text),
            at: self.read,
            stale: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(items: &[i64], sessions: &[(&str, bool)]) -> Facts {
        Facts {
            items: items.iter().map(|i| (*i, false)).collect(),
            sessions: sessions.iter().map(|(s, l)| (s.to_string(), *l)).collect(),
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
        let other = "Nothing ships before the logo is picked. Checkout is built.";
        assert_eq!(said(other, true).as_deref(), Some(other));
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
        // A finished one that goes on is news only where nothing moved.
        let none = Hidden::default();
        let one = facts(&[], &[("s1", false), ("s2", true)]);
        assert!(!one.moved(&facts(&[], &[("s1", true), ("s2", true)]), &none));
        let still = facts(&[], &[("s1", false)]);
        assert!(still.moved(&facts(&[], &[("s1", true)]), &none));
    }

    #[test]
    fn a_project_that_never_holds_still_is_written_about_all_the_same() {
        let (mut c, none) = (Clock::default(), Hidden::default());
        let first = (0..100).find(|n| c.due(&facts(&[*n], &[]), &none, true, *n as u64 * 30_000));
        assert_eq!(
            first,
            Some(20),
            "ten minutes on, though a session is looked at"
        );
    }
}
