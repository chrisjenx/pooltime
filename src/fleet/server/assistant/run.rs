//! The supervisor loop. Each pass looks at every session in the snapshot at the level and care
//! its own profile allows: a stall that has stood for the grace period is peeked at and confirmed,
//! then listed (`watch`), or judged and acted on by [`act::decide`] (`shadow` and above). Every
//! profile is its own tenant: rules, budget, model and text storage all come from the session's
//! profile.
//!
//! Peeks and judge runs go out as jobs, at most one per session, so a slow agent holds up only
//! its own sessions. The store is reached off the async threads (`spawn_blocking`) and no lock of
//! the fleet state is held across an await. Logs carry ids, levels, stall kinds, verdicts and
//! outcomes, never session text.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pooltime_plugin::Peek;
use time::OffsetDateTime;
use tokio::task::{Id, JoinError, JoinSet};

use super::act::{self, Action};
use super::budget::{self, Allowance};
use super::dialogs;
use super::grounds::Unfound;
use super::levels::{self, Suggestion};
use super::stall::{self, Gate};
use super::store::{
    ActivityEntry, AskState, AskedOf, AskedOption, AskedQuestion, AssistantStore, Item, ItemKind,
    Resolution, SessionAsk, Unread, UnreadWhy, AGREED_GUESS,
};
use super::summary::Summaries;
use super::{db_path, Assistant, ItemText, Lookup};
use crate::config::{Care, Level, ProfilePolicy};
use crate::fleet::ask::{self, Askable, Missing, Refusal};
use crate::fleet::claude::actions::REPLY_QUEUED;
use crate::fleet::claude::peek::{HIDDEN, MAX_SAID};
use crate::fleet::decision;
use crate::fleet::dialog::DialogAnswer;
use crate::fleet::guess;
use crate::fleet::looks::{self, Look, Tracker};
use crate::fleet::proto::{
    capability, ActivityKind, AskType, BriefOf, BriefPart, Command, CommandResult, Confidence,
    FleetSession, ItemBrief, JudgeVerdict, SaidAt, SessionState, SinceAsked, StallKind, Verdict,
    INTERRUPTED, MOVED_ON,
};
use crate::fleet::server::covers;
use crate::fleet::server::push::{
    self,
    watch::{self, display_name},
};
use crate::fleet::server::registry::EnqueueError;
use crate::fleet::server::{CallError, FleetState, Settings};
use crate::util::now_ms;

/// The loop looks again at least this often, besides every fleet change.
const TICK: Duration = Duration::from_secs(30);
/// The shortest time between two passes, so a burst of changes is one pass.
const GAP: Duration = Duration::from_millis(250);
/// When a peek or judge could not reach the machine, look again after this.
const RETRY: Duration = Duration::from_secs(30);
/// Suggestions and pruning run this often.
const DAILY: Duration = Duration::from_secs(24 * 3600);
const DAY_MS: u64 = 24 * 3600 * 1000;
/// Level suggestions read this many days of figures.
pub(crate) const SUGGEST_DAYS: u64 = 14;
/// A judge run may take `judge_timeout`; the answer is awaited this much longer.
#[cfg(not(test))]
pub(crate) const JUDGE_SLACK: Duration = Duration::from_secs(30);
/// Short in tests, so a judge that never answers times out quickly.
#[cfg(test)]
pub(crate) const JUDGE_SLACK: Duration = Duration::from_millis(200);
/// How long a stall held while the budget is paused waits before it is looked at again.
#[cfg(not(test))]
const BUDGET_RETRY: Duration = Duration::from_secs(10 * 60);
/// At once in tests, so the next pass looks again.
#[cfg(test)]
const BUDGET_RETRY: Duration = Duration::ZERO;
/// How long after a failed read the one more try comes.
#[cfg(not(test))]
const REREAD: Duration = Duration::from_secs(5 * 60);
#[cfg(test)]
const REREAD: Duration = Duration::ZERO;
/// Endings after which the judge is asked at once whether a question still stands: from then on
/// once in [`STANDS_EVERY`] at most.
const MAX_STANDS: u32 = 3;
const STANDS_EVERY: Duration = Duration::from_secs(60 * 60);
/// How soon a session with an open dialog is looked at again: its next one may look the same in
/// every way that fleet state shows.
#[cfg(not(test))]
const DIALOG_LOOK: Duration = Duration::from_secs(60);
#[cfg(test)]
const DIALOG_LOOK: Duration = Duration::ZERO;
/// Reads of one question that may fail before it is left to the owner.
const MAX_FAILURES: u32 = 2;
/// How long the transcript gets to show a dialog that fleet state tells of.
#[cfg(not(test))]
const DIALOG_LATE: Duration = Duration::from_secs(3);
#[cfg(test)]
const DIALOG_LATE: Duration = Duration::from_millis(5);
/// An owner message in the transcript up to this long before the assistant's own send was noted
/// is that reply (the send is noted once the machine confirms it). Never after the send: that is
/// the owner typing.
const SENT_SLACK_MS: u64 = 10_000;
/// Between two items that are read again only for their facts, so an upgrade spends its runs a few
/// at a time and a new stall never waits behind them.
const FACTS_EVERY: Duration = Duration::from_secs(5 * 60);
/// The gate key of a working session (its buried-ask scans).
const WORKING: &str = "working";

/// How long a session that was asked for something may take before the owner is told anyway.
const ASK_WAIT_MS: u64 = 15 * 60_000;
/// How soon such a session is looked at again.
const ASK_LOOK: Duration = Duration::from_secs(60);

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// Run `f` on the store off the async threads.
pub(super) async fn db<T: Send + 'static>(
    a: &Assistant,
    f: impl FnOnce(&AssistantStore) -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    let store = a.store.clone();
    tokio::task::spawn_blocking(move || f(&store))
        .await
        .map_err(|e| anyhow::anyhow!("store task failed: {e}"))?
}

/// Start the loop when the assistant is on: woken by every fleet change (as `push::spawn`), by
/// [`Assistant::bump`], by a finished job, and by a 30 s tick. Ends with the fleet state.
pub fn spawn(state: &Arc<FleetState>) {
    let Some(a) = state.assistant.clone() else {
        return;
    };
    let weak = Arc::downgrade(state);
    let mut changed = state.changed.subscribe();
    tokio::spawn(async move {
        let mut sup = Supervisor::new(a.clone());
        loop {
            {
                let Some(state) = weak.upgrade() else { return };
                sup.tick(&state).await;
            }
            let finished = tokio::select! {
                r = changed.changed() => {
                    if r.is_err() {
                        return;
                    }
                    None
                }
                _ = a.wake.notified() => None,
                _ = tokio::time::sleep(TICK) => None,
                Some(r) = sup.jobs.join_next_with_id(), if !sup.jobs.is_empty() => Some(r),
                Some(r) = sup.summaries.jobs.join_next_with_id(),
                    if !sup.summaries.jobs.is_empty() =>
                {
                    sup.summaries.finish(&a, r).await;
                    None
                }
            };
            if let Some(r) = finished {
                sup.finish(r);
            }
            tokio::time::sleep(GAP).await;
        }
    });
}

/// With the assistant off, still drop what it stored past the retention, once a day. Does
/// nothing when it was never used (no folder), so an off server touches nothing new.
pub fn prune_while_off(settings: &Settings) {
    let Some(dir) = settings.assistant_dir.clone() else {
        return;
    };
    if !dir.exists() {
        return;
    }
    let retention = ms(settings.assistant.retention);
    tokio::spawn(async move {
        loop {
            let d = dir.clone();
            let r = tokio::task::spawn_blocking(move || {
                let st = AssistantStore::open(&db_path(&d), &d)?;
                st.deliveries_off()?;
                st.prune(now_ms().saturating_sub(retention))
            })
            .await;
            match r {
                Ok(Ok(n)) => tracing::info!(pruned = n, "assistant off: pruned past retention"),
                Ok(Err(e)) => tracing::warn!(error = %e, "assistant off: prune failed"),
                Err(_) => {}
            }
            tokio::time::sleep(DAILY).await;
        }
    });
}

/// One session as a pass sees it.
pub(super) struct Row {
    pub(super) session: FleetSession,
    pub(super) policy: ProfilePolicy,
    pub(super) level: Level,
    care: Care,
    pub(super) driving: bool,
    /// Its machine answers peeks.
    peeks: bool,
    /// Its machine answers judge runs.
    judges: bool,
    /// Its judge writes facts.
    facts: bool,
    /// Its judge says whether an earlier question still stands.
    settles: bool,
}

/// What a pass reads up front: the fleet, the settings and the open items.
pub(super) struct Survey {
    pub(super) rows: Vec<Row>,
    /// The sessions listed offline: nothing is asked of them.
    pub(super) offline: Vec<Row>,
    pub(super) lookup: Lookup,
    pub(super) open: Vec<Item>,
    /// Names of the machines online now.
    online: HashSet<String>,
    /// The sessions tagged automated, which `rows` leaves out.
    automated: HashSet<String>,
    /// Unix ms just before the fleet was read: what the push path saw before this, this pass
    /// saw too or later ([`super::claims::View::covers`]).
    read_ms: u64,
}

impl Survey {
    /// The open items of `sid` that are about a stall (held, would-hold and would-reply) and that
    /// `pick` keeps: what a stall that cleared closes.
    fn held_of(&self, sid: &str, pick: impl Fn(&Item) -> bool) -> Vec<Item> {
        self.open
            .iter()
            .filter(|i| i.session_id == sid && about_a_stall(i.kind) && pick(i))
            .cloned()
            .collect()
    }
}

/// An open item's own record of the stall `fp`, judged at `level`, where nothing is sent.
fn judged_before(i: &Item, fp: &str, level: Level) -> bool {
    about_a_stall(i.kind)
        && i.fingerprint == fp
        && i.decision_key.is_some()
        && i.level == level
        && !level.sends()
}

/// An item about a stall that is still there or not: held, would-hold and would-reply (a sent
/// reply is its own record and stays).
pub(crate) fn about_a_stall(kind: ItemKind) -> bool {
    matches!(
        kind,
        ItemKind::Held | ItemKind::WouldHold | ItemKind::WouldReply
    )
}

/// Whether the open item `i` is a question in the session's own text that may still stand while
/// the session goes on: only a look at what it says tells, unless the owner wrote there since
/// (`replied`, from a view).
fn waits_in_text(i: &Item, replied: Option<u64>) -> bool {
    (i.in_text || i.stall == StallKind::BuriedAsk) && replied.is_none_or(|at| at <= i.created_at)
}

/// Whether the open item `i` still stands although fleet state shows its session `s` moved on
/// from the stall: it was asked for something and is at work on that, or answered it without
/// asking again, and the owner hasn't written there since (`replied`, from a view). A session
/// that failed or was stopped won't come back to it. `another`: when they last answered another of
/// its items, which it may be at work on now.
fn asked_stands(i: &Item, s: &FleetSession, replied: Option<u64>, another: Option<u64>) -> bool {
    let (Some(ask), Some(at)) = (&i.ask, i.asked_at()) else {
        return false;
    };
    if replied.is_some_and(|r| r > at) {
        return false;
    }
    match ask.state {
        AskState::Waiting | AskState::Unanswered => {
            !matches!(s.info.state, SessionState::Failed | SessionState::Stopped)
        }
        AskState::Answered => match s.info.state {
            SessionState::Done | SessionState::Blocked => true,
            // One in its text is looked for there.
            SessionState::Working => another > Some(at) && !waits_in_text(i, None),
            _ => false,
        },
        AskState::Offered | AskState::Barred => false,
    }
}

/// Whether the open item `i` is about something else than what session `s` waits for, which another
/// session has on its board: a question in its text beside a dialog, or what it was asked for.
fn of_another(a: &Assistant, s: &FleetSession, i: &Item) -> bool {
    let sid = &s.info.session_id;
    let replied = a.owner_replied_on(sid, &i.fingerprint);
    let beside = matches!(covers::wait(&s.info), Some(covers::Wait::Dialog(_)));
    beside && waits_in_text(i, replied)
        || asked_stands(i, s, replied, a.owner_answered_another(sid, &i.fingerprint))
}

/// Whether the owner is still to hear of an open item of session `s`, which waits for something
/// another session has on its board: not of one about that. True when the store cannot be read, as
/// with [`Assistant::has_open_item`].
pub(crate) fn has_item_of_another(a: &Assistant, s: &FleetSession) -> bool {
    let items = a.store.open_items_for_session(&s.info.session_id);
    items.map_or(true, |all| {
        all.iter()
            .any(|i| about_a_stall(i.kind) && of_another(a, s, i))
    })
}

/// Mark `item`'s ask as `to`. The owner was not told of the item while its session was at work on
/// the ask: they are now, at a level that sends and in a session they don't drive.
async fn settle_ask(
    state: &Arc<FleetState>,
    a: &Arc<Assistant>,
    item: &Item,
    to: AskState,
    level: Level,
    driving: bool,
) {
    let Some(ask) = item.ask.clone() else { return };
    let quiet = ask.state != AskState::Waiting;
    let (id, ask) = (item.id, SessionAsk { state: to, ..ask });
    if let Err(e) = db(a, move |st| st.set_ask(id, &ask)).await {
        tracing::warn!(error = %e, "assistant: item not updated");
        return;
    }
    a.changed();
    state.bump();
    let session = state
        .snapshot()
        .sessions
        .into_iter()
        .find(|s| s.info.session_id == item.session_id);
    if let Some(s) = session.filter(|_| !quiet && level.sends() && !driving) {
        push_once(state, a, &s, &item.fingerprint).await;
    }
}

/// The mark that the owner's phone was told of the question with this fingerprint.
fn push_mark(fp: &str) -> String {
    format!("pushed:{fp}")
}

/// The mark that an answer to the question with this fingerprint goes out: it stays where that
/// was cut short, and nobody can tell whether it arrived.
fn sending_mark(fp: &str) -> String {
    format!("sending:{fp}")
}

/// [`push_held`], once per question, whatever became of its item since.
async fn push_once(state: &Arc<FleetState>, a: &Arc<Assistant>, s: &FleetSession, fp: &str) {
    let mark = push_mark(fp);
    let told = db(a, move |st| {
        let told = st.seen(&mark)?;
        if !told {
            st.mark_seen(&mark, now_ms())?;
        }
        Ok(told)
    });
    if !matches!(told.await, Ok(true)) {
        push_held(state, a, s);
    }
}

/// Tell the owner's phone that `s` needs them, once per stall: not when the generic push already
/// went. Sent off the caller's path, so a slow FCM never holds the loop.
fn push_held(state: &Arc<FleetState>, a: &Assistant, s: &FleetSession) {
    let sid = s.info.session_id.clone();
    if a.note_held(&sid) {
        let (state, name) = (state.clone(), display_name(s));
        tokio::spawn(async move { push::held(&state, &sid, &name).await });
    }
}

/// How a session's job ended, for when to look at it again.
#[derive(Debug)]
enum End {
    /// Done with this stall: not again until the session's state changes.
    Settled,
    /// The same, but for one more look after the wait.
    Look(Duration),
    /// Look again at this stall after the wait.
    Retry(Duration),
    /// The budget is paused: held meanwhile, and looked at again once it returns
    /// ([`Supervisor::budget_back`]).
    Unpaid,
    /// The read failed: one more try after the wait, also in a session at work.
    Reread(Duration),
    /// The stall moved on under the judge: look again on the next pass.
    Again,
    /// No stall after all (its items were closed).
    Cleared,
}

struct Done {
    key: String,
    retry_at: Option<Instant>,
}

/// The loop's own state: grace clocks, jobs in flight and what each session last came to.
pub(crate) struct Supervisor {
    a: Arc<Assistant>,
    gate: Gate,
    jobs: JoinSet<End>,
    /// Job id -> (session id, stall key).
    ids: HashMap<Id, (String, String)>,
    busy: HashSet<String>,
    done: HashMap<String, Done>,
    /// When each working session was last scanned for buried asks.
    scanned: HashMap<String, Instant>,
    /// Sessions with a grace clock running.
    tracked: HashSet<String>,
    /// Each session's level at the last pass and whether everything was paused then: a level
    /// that went up since has its open items looked at again ([`Supervisor::look_again`]).
    levels: HashMap<String, (Level, bool)>,
    /// When this loop started (Unix ms), and the stalls it looked at again for a brief.
    started_at: u64,
    rebriefed: HashSet<String>,
    /// Sessions whose stall waits for its profile's budget.
    unpaid: HashSet<String>,
    /// When an item was last read again for its facts ([`Supervisor::without_facts`]).
    faced: Option<Instant>,
    last_daily: Option<Instant>,
    /// Where each project stands, and the runs that write it.
    summaries: Summaries,
}

impl Supervisor {
    pub(crate) fn new(a: Arc<Assistant>) -> Supervisor {
        Supervisor {
            gate: Gate::new(a.cfg.grace, a.cfg.owner_quiet),
            a,
            jobs: JoinSet::new(),
            ids: HashMap::new(),
            busy: HashSet::new(),
            done: HashMap::new(),
            scanned: HashMap::new(),
            tracked: HashSet::new(),
            levels: HashMap::new(),
            started_at: now_ms(),
            rebriefed: HashSet::new(),
            unpaid: HashSet::new(),
            faced: None,
            last_daily: None,
            summaries: Summaries::default(),
        }
    }

    /// One pass: start jobs for ripe stalls, close items of stalls that cleared, and publish the
    /// summary.
    pub(crate) async fn tick(&mut self, state: &Arc<FleetState>) {
        let Some(survey) = self.survey(state).await else {
            return;
        };
        let paid = {
            // Every profile seen has a budget before the refresh, so the pool's figures reach
            // the first judge runs after a start.
            let mut budgets = self.a.budgets.lock().await;
            for row in &survey.rows {
                budgets.for_profile(&row.policy);
            }
            budgets.refresh(state.pool.get()).await;
            let today = OffsetDateTime::now_utc();
            let ok = |r: &&Row| budgets.for_profile(&r.policy).check(today) == Allowance::Ok;
            let paid = survey.rows.iter().filter(ok);
            paid.map(|r| r.session.info.session_id.clone()).collect()
        };
        self.budget_back(&paid);
        self.sync_push_claims(&survey);
        self.look_again(&survey).await;
        self.overdue(state, &survey).await;
        let now = Instant::now();
        let mut sweeps = Vec::new();
        for row in &survey.rows {
            let s = &row.session;
            let sid = &s.info.session_id;
            // Off: fleet state only. Driving: the owner's. Busy: one job at a time.
            if row.level == Level::Off || row.driving || !row.peeks || self.busy.contains(sid) {
                continue;
            }
            self.tracked.insert(sid.clone());
            let replied = |i: &Item| self.a.owner_replied_on(sid, &i.fingerprint);
            let in_text = |i: &Item| waits_in_text(i, replied(i));
            let stands = |i: &Item| {
                let another = self.a.owner_answered_another(sid, &i.fingerprint);
                asked_stands(i, s, replied(i), another)
            };
            if watch::covered(s) {
                // Another session has its question, so the owner is not asked here.
                let lent = survey.held_of(sid, |i| !of_another(&self.a, s, i));
                // It is held again if it comes back, and told of unless a push had got through.
                self.unsee(lent.iter()).await;
                self.untell(&lent).await;
                sweeps.extend(lent.into_iter().map(|i| (i, row.policy.store_text)));
                self.gate.forget(sid);
                self.done.remove(sid);
                self.scanned.remove(sid);
                continue;
            }
            match stall::suspect(s) {
                Some(kind) => {
                    let key = stall_key(s, kind);
                    if !self.gate.ripe(sid, &key, now) {
                        continue;
                    }
                    let done = self
                        .done
                        .get(sid)
                        .is_some_and(|d| d.key == key && d.retry_at.is_none_or(|at| now < at));
                    if !done {
                        self.start(state, row, key, false);
                    }
                }
                None if s.info.state == SessionState::Working => {
                    // Its question was answered or it went on; a buried ask (or, while nothing
                    // runs, an offer) waits for a scan.
                    let idle = activity_kind(s) == Some(ActivityKind::Idle);
                    sweeps.extend(
                        survey
                            .held_of(sid, |i| {
                                i.stall != StallKind::BuriedAsk
                                    && !(idle && i.stall == StallKind::Offer)
                                    && !in_text(i)
                                    && !stands(i)
                            })
                            .into_iter()
                            .map(|i| (i, row.policy.store_text)),
                    );
                    self.done.remove(sid);
                    // At work on what it was asked for: what it says on the way is no question.
                    if !survey.held_of(sid, stands).is_empty() {
                        self.gate.forget(sid);
                        continue;
                    }
                    if !self.gate.ripe(sid, WORKING, now) {
                        continue;
                    }
                    let every = self.a.cfg.buried_scan_every;
                    if self
                        .scanned
                        .get(sid)
                        .is_some_and(|t| now.saturating_duration_since(*t) < every)
                    {
                        continue;
                    }
                    self.scanned.insert(sid.clone(), now);
                    self.start(state, row, WORKING.into(), true);
                }
                None if s.info.state == SessionState::Done
                    && activity_kind(s) != Some(ActivityKind::Scheduled) =>
                {
                    // Finished, and fleet state shows no stall: only its transcript can show a
                    // question, an offer, a wait on CI or a silent end. What was held for any
                    // other stall is over, and so is a question that was not in its text; those wait
                    // for the look.
                    sweeps.extend(
                        survey
                            .held_of(sid, |i| {
                                !DONE_STALLS.contains(&i.stall) && !in_text(i) && !stands(i)
                            })
                            .into_iter()
                            .map(|i| (i, row.policy.store_text)),
                    );
                    self.scanned.remove(sid);
                    // One look per state of the session: a settled one is not peeked again
                    // until its fleet state changes.
                    let key = done_key(s);
                    if !self.gate.ripe(sid, &key, now) {
                        continue;
                    }
                    let settled = self
                        .done
                        .get(sid)
                        .is_some_and(|d| d.key == key && d.retry_at.is_none_or(|at| now < at));
                    if !settled {
                        self.start(state, row, key, false);
                    }
                }
                None if stall::goes_on(s) && !survey.held_of(sid, in_text).is_empty() => {
                    // It wakes by itself, and no stall is looked for: only whether the question
                    // in its text still stands, once per state.
                    sweeps.extend(
                        survey
                            .held_of(sid, |i| !in_text(i) && !stands(i))
                            .into_iter()
                            .map(|i| (i, row.policy.store_text)),
                    );
                    self.scanned.remove(sid);
                    let key = done_key(s);
                    let settled = self
                        .done
                        .get(sid)
                        .is_some_and(|d| d.key == key && d.retry_at.is_none_or(|at| now < at));
                    if self.gate.ripe(sid, &key, now) && !settled {
                        self.start(state, row, key, false);
                    }
                }
                None => {
                    sweeps.extend(
                        survey
                            .held_of(sid, |i| !stands(i))
                            .into_iter()
                            .map(|i| (i, row.policy.store_text)),
                    );
                    self.gate.forget(sid);
                    self.done.remove(sid);
                    self.scanned.remove(sid);
                }
            }
        }
        let present: BTreeSet<String> = survey
            .rows
            .iter()
            .map(|r| r.session.info.session_id.clone())
            .collect();
        // A session gone from a machine that is still online has ended or been removed: its
        // held items go. One on an offline machine may come back, so its items stay.
        sweeps.extend(
            survey
                .open
                .iter()
                .filter(|i| {
                    about_a_stall(i.kind)
                        && !present.contains(&i.session_id)
                        && survey.online.contains(&i.machine)
                })
                .map(|i| (i.clone(), i.text_stored)),
        );
        self.forget_automated(&survey).await;
        for gone in self
            .tracked
            .iter()
            .filter(|s| !present.contains(*s))
            .cloned()
            .collect::<Vec<_>>()
        {
            self.gate.forget(&gone);
            self.tracked.remove(&gone);
        }
        self.done.retain(|k, _| present.contains(k));
        self.scanned.retain(|k, _| present.contains(k));
        self.unpaid.retain(|k| present.contains(k));
        self.levels.retain(|k, _| present.contains(k));
        self.a.retain_sessions(&present);
        if self
            .last_daily
            .is_none_or(|t| now.saturating_duration_since(t) >= DAILY)
        {
            self.last_daily = Some(now);
            self.daily(&survey).await;
        }
        self.publish(state, &survey, sweeps).await;
        for id in self.a.take_went_on() {
            tokio::spawn(answered_there(state.clone(), self.a.clone(), id));
        }
        self.summaries
            .pass(state, &self.a, &survey, &self.busy)
            .await;
    }

    /// The stalls held while the budget was paused are looked at again, for the sessions that are
    /// `paid` for now: a working session's question too, without waiting for its next scan.
    fn budget_back(&mut self, paid: &HashSet<String>) {
        let (done, scanned) = (&mut self.done, &mut self.scanned);
        self.unpaid.retain(|sid| {
            let back = paid.contains(sid);
            if back {
                done.remove(sid);
                scanned.remove(sid);
            }
            !back
        });
    }

    /// A session whose level went up since the last pass, to one that judges, has its open
    /// items about a stall that were filed at a lower level looked at again, so they are judged
    /// at the new level (within the budget, like any stall): their stall is no longer marked
    /// seen, and the session is no longer settled. Lowering a level never does, nor the pause
    /// being lifted (the levels it held down come back as they were). An item filed at a level
    /// that sends never is: a reply may have gone for it (one that timed out is held as "may not
    /// have been delivered"), and a second must not go in the owner's name.
    ///
    /// A session with a job in flight, or one the owner drives, is compared once that ends, so
    /// a raise made meanwhile is not missed. A session first seen (after a start, or back from
    /// offline) has no level to compare with: only what was listed at `watch` is looked at
    /// again then, since only a raise puts a judging level over it (the pause holds nothing
    /// below `shadow`). A raise from `shadow` made while the loop was down is not seen.
    ///
    /// Once after a start, an item judged before the judge wrote briefs is looked at again too
    /// ([`Supervisor::without_brief`]), and one judged before it wrote facts, one item at a time
    /// ([`Supervisor::without_facts`]).
    async fn look_again(&mut self, survey: &Survey) {
        let paused = survey.lookup.paused();
        let mut fps = Vec::new();
        for row in &survey.rows {
            let sid = &row.session.info.session_id;
            if self.busy.contains(sid) || row.driving {
                continue;
            }
            let before = self.levels.insert(sid.clone(), (row.level, paused));
            if !row.level.judges() {
                continue;
            }
            let bare = self.without_brief(survey, row);
            let mut bare = self.not_reread(bare, "brief").await;
            if bare.is_empty() {
                // Not under the pause: lifted while the judge runs, it could end in a reply.
                let old = self.without_facts(survey, row).filter(|_| !paused);
                if let Some(fp) = old {
                    self.rebriefed.insert(fp.clone());
                    bare = self.not_reread(vec![fp], "facts").await;
                    if !bare.is_empty() {
                        self.faced = Some(Instant::now());
                    }
                }
            }
            if !bare.is_empty() {
                tracing::info!(session = %sid, items = bare.len(), "assistant: no brief or no facts; looking again");
                fps.extend(bare);
                self.done.remove(sid);
                self.scanned.remove(sid);
            }
            let below = match before {
                Some((was, was_paused)) if was_paused == paused && row.level > was => row.level,
                Some(_) => continue,
                None => Level::Shadow,
            };
            let again: Vec<String> = survey
                .open
                .iter()
                .filter(|i| {
                    i.session_id == *sid
                        && about_a_stall(i.kind)
                        && i.level < below
                        && !i.level.sends()
                })
                .map(|i| i.fingerprint.clone())
                .collect();
            if again.is_empty() {
                continue;
            }
            tracing::info!(
                session = %sid,
                from = before.map_or("unknown", |(l, _)| l.as_str()),
                to = row.level.as_str(),
                items = again.len(),
                "assistant: level raised; looking again"
            );
            // Read anew now: not once more for a brief, though it keeps the time it was first seen.
            self.rebriefed.extend(again.iter().cloned());
            fps.extend(again);
            self.done.remove(sid);
            self.scanned.remove(sid);
        }
        if fps.is_empty() {
            return;
        }
        let forgot = db(&self.a, move |st| {
            for fp in &fps {
                st.forget_seen(fp)?;
            }
            Ok(())
        })
        .await;
        if let Err(e) = forgot {
            tracing::warn!(error = %e, "assistant: fingerprint store failed");
        }
    }

    /// What was filed for sessions tagged automated since is no longer marked seen, so one
    /// untagged while it still waits is listed again.
    async fn forget_automated(&self, survey: &Survey) {
        let automated = |i: &&Item| survey.automated.contains(&i.session_id);
        self.unsee(survey.open.iter().filter(automated)).await;
    }

    /// The stalls of `items`, which are about to close, are no longer marked seen: one that is
    /// still there when its session is looked at again is listed again. As in
    /// [`Supervisor::look_again`], never one filed at a level that sends.
    async fn unsee(&self, items: impl Iterator<Item = &Item>) {
        let fps: Vec<String> = items
            .filter(|i| about_a_stall(i.kind) && !i.level.sends())
            .map(|i| i.fingerprint.clone())
            .collect();
        if fps.is_empty() {
            return;
        }
        let forgot = db(&self.a, move |st| {
            fps.iter().try_for_each(|fp| st.forget_seen(fp))
        })
        .await;
        if let Err(e) = forgot {
            tracing::warn!(error = %e, "assistant: fingerprint store failed");
        }
    }

    /// `items` are not marked as told of any more ([`push_mark`]): the mark is made when a push
    /// is on its way, and one held back is dropped with its item.
    async fn untell(&self, items: &[Item]) {
        if items.is_empty() {
            return;
        }
        let marks: Vec<String> = items.iter().map(|i| push_mark(&i.fingerprint)).collect();
        let forgot = db(&self.a, move |st| {
            marks.iter().try_for_each(|m| st.forget_seen(m))
        });
        if let Err(e) = forgot.await {
            tracing::warn!(error = %e, "assistant: fingerprint store failed");
        }
    }

    /// Those of `fps` not looked at again for `what` they lack (a brief, facts) before, in this run
    /// or an earlier one; they are marked now. One the judge then leaves as it is keeps no brief,
    /// and is not read again at every start.
    async fn not_reread(&self, fps: Vec<String>, what: &'static str) -> Vec<String> {
        if fps.is_empty() {
            return fps;
        }
        let now = now_ms();
        let left = db(&self.a, move |st| {
            let mut left = Vec::new();
            for fp in fps {
                let mark = format!("{what}:{fp}");
                if !st.seen(&mark)? {
                    st.mark_seen(&mark, now)?;
                    left.push(fp);
                }
            }
            Ok(left)
        })
        .await;
        left.unwrap_or_else(|e| {
            tracing::warn!(error = %e, "assistant: fingerprint store failed");
            Vec::new()
        })
    }

    /// The open items of `row`'s session that were judged before this start and have no brief
    /// (older than briefs, or from an older agent), each named once. Never at a level that
    /// sends: a look for the brief's sake must not end in a reply.
    fn without_brief(&mut self, survey: &Survey, row: &Row) -> Vec<String> {
        if row.level.sends() || !row.judges {
            return Vec::new();
        }
        let sid = &row.session.info.session_id;
        let mut out = Vec::new();
        for i in survey.open.iter().filter(|i| i.session_id == *sid) {
            let bare = self.older_than_start(i) && i.brief.as_ref().is_none_or(ItemBrief::unread);
            if bare && self.rebriefed.insert(i.fingerprint.clone()) {
                out.push(i.fingerprint.clone());
            }
        }
        out
    }

    /// Sessions asked for something that have not come back in [`ASK_WAIT_MS`]: the owner's item
    /// says so, and they hear of it now, as they would have when it was held.
    async fn overdue(&self, state: &Arc<FleetState>, survey: &Survey) {
        let now = now_ms();
        for item in &survey.open {
            let late = item.ask.as_ref().is_some_and(|a| {
                a.state == AskState::Waiting
                    && a.at.is_none_or(|at| now.saturating_sub(at) >= ASK_WAIT_MS)
            });
            if !late {
                continue;
            }
            let row = survey
                .rows
                .iter()
                .find(|r| r.session.info.session_id == item.session_id);
            // Offline: nothing to look at until it is back.
            let Some(row) = row else { continue };
            tracing::info!(
                item = item.id,
                "assistant: no answer from the session asked"
            );
            settle_ask(
                state,
                &self.a,
                item,
                AskState::Unanswered,
                row.level,
                row.driving,
            )
            .await;
        }
    }

    /// One open item of `row`'s session that was judged before this start, by a judge that wrote no
    /// facts, when its agent's writes them now and [`FACTS_EVERY`] has passed since the last one.
    /// Never at a level that sends, as with [`Supervisor::without_brief`].
    fn without_facts(&self, survey: &Survey, row: &Row) -> Option<String> {
        let soon = self.faced.is_some_and(|t| t.elapsed() < FACTS_EVERY);
        if soon || row.level.sends() || !row.judges || !row.facts {
            return None;
        }
        let sid = &row.session.info.session_id;
        let old = survey.open.iter().find(|i| {
            i.session_id == *sid
                && self.older_than_start(i)
                && !self.rebriefed.contains(&i.fingerprint)
                // One with a dialog has none where its message says them all.
                && (i.brief.as_ref())
                    .is_some_and(|b| !b.unread() && b.facts.is_empty() && b.dialog.is_empty())
        });
        old.map(|i| i.fingerprint.clone())
    }

    /// Whether `i` was judged before this start, where nothing is sent, and has its text. Not one
    /// whose session was asked for something: a new look would forget that it was.
    fn older_than_start(&self, i: &Item) -> bool {
        about_a_stall(i.kind)
            && i.asked_at().is_none()
            && i.text_stored
            && !i.level.sends()
            && i.level.judges()
            && i.decision_key.is_some()
            && i.judged() < self.started_at
    }

    /// Those of `open` that wait to be read again, for the brief or the facts they lack: as
    /// [`Supervisor::look_again`] will, and none that was tried before.
    async fn to_reread(&self, survey: &Survey, open: &[Item]) -> BTreeSet<i64> {
        let mut waits: Vec<(i64, String)> = Vec::new();
        for i in open.iter().filter(|i| self.older_than_start(i)) {
            let row = survey.rows.iter().find(|r| {
                let reads = r.judges && !r.driving && r.level.judges() && !r.level.sends();
                reads && r.session.info.session_id == i.session_id
            });
            let Some(row) = row.filter(|_| !self.rebriefed.contains(&i.fingerprint)) else {
                continue;
            };
            let what = match &i.brief {
                None => "brief",
                Some(b) if b.unread() => "brief",
                Some(b) if b.facts.is_empty() && row.facts && !survey.lookup.paused() => "facts",
                Some(_) => continue,
            };
            waits.push((i.id, format!("{what}:{}", i.fingerprint)));
        }
        if waits.is_empty() {
            return BTreeSet::new();
        }
        db(&self.a, move |st| {
            let mut left = BTreeSet::new();
            for (id, mark) in waits {
                if !st.seen(&mark)? {
                    left.insert(id);
                }
            }
            Ok(left)
        })
        .await
        .unwrap_or_default()
    }

    /// Claim the generic needs-input push of every session at `safe` or above, from the first
    /// pass that suspects a stall on it, for as long as the assistant may still answer it.
    fn sync_push_claims(&self, survey: &Survey) {
        let mut claimable = HashMap::new();
        let mut stalled = HashSet::new();
        for row in &survey.rows {
            let Some(kind) = stall::suspect(&row.session) else {
                continue;
            };
            let sid = row.session.info.session_id.clone();
            if row.level.sends() && !row.driving && row.peeks {
                claimable.insert(sid.clone(), stall_key(&row.session, kind));
            }
            stalled.insert(sid);
        }
        self.a
            .sync_push_claims(&claimable, &stalled, survey.read_ms);
    }

    /// Wait for every job in flight, then publish.
    #[cfg(test)]
    pub(crate) async fn settle(&mut self, state: &Arc<FleetState>) {
        while let Some(r) = self.jobs.join_next_with_id().await {
            self.finish(r);
        }
        while let Some(r) = self.summaries.jobs.join_next_with_id().await {
            self.summaries.finish(&self.a, r).await;
        }
        if let Some(survey) = self.survey(state).await {
            self.publish(state, &survey, Vec::new()).await;
        }
    }

    fn start(&mut self, state: &Arc<FleetState>, row: &Row, key: String, scan: bool) {
        let job = Job {
            session: row.session.clone(),
            policy: row.policy.clone(),
            level: row.level,
            care: row.care,
            scan,
            judges: row.judges,
            settles: row.judges && row.settles,
            behind: None,
        };
        let sid = row.session.info.session_id.clone();
        let handle = self.jobs.spawn(run_job(state.clone(), self.a.clone(), job));
        self.ids.insert(handle.id(), (sid.clone(), key));
        self.busy.insert(sid);
    }

    fn finish(&mut self, r: Result<(Id, End), JoinError>) {
        let (id, end) = match r {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("assistant job ended abnormally");
                (e.id(), End::Retry(RETRY))
            }
        };
        let Some((sid, key)) = self.ids.remove(&id) else {
            return;
        };
        self.busy.remove(&sid);
        self.unpaid.remove(&sid);
        // A job that ended with nothing held or sent lets go of the session's claim, so its
        // generic push is not kept waiting.
        if matches!(end, End::Settled | End::Look(_) | End::Cleared) {
            self.a.release_push_claim(&sid, &key);
        }
        match end {
            End::Settled => {
                self.done.insert(
                    sid,
                    Done {
                        key,
                        retry_at: None,
                    },
                );
            }
            End::Look(wait) | End::Retry(wait) => {
                let retry_at = Some(Instant::now() + wait);
                self.done.insert(sid, Done { key, retry_at });
            }
            End::Unpaid => {
                self.unpaid.insert(sid.clone());
                let retry_at = Some(Instant::now() + BUDGET_RETRY);
                self.done.insert(sid, Done { key, retry_at });
            }
            End::Reread(wait) => {
                let retry_at = Instant::now() + wait;
                // A session at work is only looked at by a scan: that one is due then.
                match retry_at.checked_sub(self.a.cfg.buried_scan_every) {
                    Some(scanned) => self.scanned.insert(sid.clone(), scanned),
                    None => self.scanned.remove(&sid),
                };
                let retry_at = Some(retry_at);
                self.done.insert(sid, Done { key, retry_at });
            }
            End::Again => {
                self.done.remove(&sid);
            }
            End::Cleared => {
                self.gate.forget(&sid);
                self.done.insert(
                    sid,
                    Done {
                        key,
                        retry_at: None,
                    },
                );
            }
        }
    }

    async fn survey(&self, state: &FleetState) -> Option<Survey> {
        let read_ms = now_ms();
        let mut snap = state.snapshot();
        // Automated sessions are not the owner's to be told about: to the assistant they are
        // gone, and so is what it held for them.
        let mut automated = HashSet::new();
        snap.sessions.retain(|s| {
            let mine = s.info.automated.is_none();
            if !mine {
                automated.insert(s.info.session_id.clone());
            }
            mine
        });
        // Its items stay until its machine is back, unread.
        snap.offline_sessions.retain(|s| s.info.automated.is_none());
        let sids: Vec<String> = snap
            .sessions
            .iter()
            .chain(&snap.offline_sessions)
            .map(|s| s.info.session_id.clone())
            .collect();
        let loaded = db(&self.a, move |st| {
            let lookup = Lookup::all(st)?;
            let mut driving = HashSet::new();
            for sid in sids {
                if st.driving(&sid)? {
                    driving.insert(sid);
                }
            }
            Ok((lookup, driving, st.open_items()?))
        })
        .await;
        let (lookup, driving, open) = match loaded {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "assistant: store unreadable; skipping this pass");
                return None;
            }
        };
        let caps = |machine: &str, cap: &str| {
            snap.machines
                .iter()
                .find(|m| m.name == machine)
                .is_some_and(|m| m.capabilities.iter().any(|c| c == cap))
        };
        let row = |s: &FleetSession| {
            let policy = self.a.policy_for(s, &snap);
            let (level, care) = lookup.resolve(s, &policy);
            Row {
                driving: driving.contains(&s.info.session_id),
                peeks: caps(&s.machine, capability::PEEK),
                judges: caps(&s.machine, capability::JUDGE),
                facts: caps(&s.machine, capability::JUDGE_FACTS),
                settles: caps(&s.machine, capability::JUDGE_EARLIER),
                session: s.clone(),
                policy,
                level,
                care,
            }
        };
        let rows = snap.sessions.iter().map(row).collect();
        let offline = snap.offline_sessions.iter().map(row).collect();
        let online = snap
            .machines
            .iter()
            .filter(|m| m.online)
            .map(|m| m.name.clone())
            .collect();
        Some(Survey {
            rows,
            offline,
            lookup,
            open,
            online,
            automated,
            read_ms,
        })
    }

    /// Close `sweeps` (stalls that cleared), then publish needs-you counts and levels.
    async fn publish(&self, state: &FleetState, survey: &Survey, sweeps: Vec<(Item, bool)>) {
        let now = now_ms();
        let online = survey.online.clone();
        let offline = format!("couldn't judge: {}", UnreadWhy::NoMachine.words());
        let said = offline.clone();
        let closed = db(&self.a, move |st| {
            let mut closed = Vec::new();
            for (item, store_text) in &sweeps {
                if resolve_without_you(st, item, *store_text, now)? {
                    closed.push(item.id);
                }
            }
            let mut open = st.open_items()?;
            let mut away = Vec::new();
            for i in open.iter_mut().filter(|i| !online.contains(&i.machine)) {
                // Read when its machine is back, whatever it waited for before.
                let Some(u) = i.unread.as_mut().filter(|u| !u.last) else {
                    continue;
                };
                (u.why, u.next_at) = (UnreadWhy::NoMachine, None);
                if st.set_unread(i.id, u, &offline)? {
                    if i.confidence.is_none() {
                        i.reason.clone_from(&offline);
                    }
                    away.push(i.id);
                }
            }
            Ok((closed, open, away))
        })
        .await;
        let (closed, open, away) = match closed {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "assistant: store unwritable; summary not updated");
                return;
            }
        };
        for id in &away {
            let read = open.iter().any(|i| i.id == *id && i.confidence.is_some());
            if !read {
                self.a.set_reason(*id, &said);
            }
        }
        if !closed.is_empty() {
            tracing::info!(
                count = closed.len(),
                "assistant: stalls resolved without you"
            );
        }
        let news = !closed.is_empty() || !away.is_empty();
        self.a.went_on(closed);
        if news {
            self.a.changed();
        }
        // One per session: its open items are all about the one stall it stands at.
        let waiting: BTreeSet<(&str, &str)> = open
            .iter()
            .filter(|i| i.waits())
            // What the assistant would leave as it is needs nobody.
            .filter(|i| {
                let brief = self.a.with_text((*i).clone()).brief;
                !brief.is_some_and(|b| b.leaves())
            })
            .map(|i| (i.profile.as_str(), i.session_id.as_str()))
            .collect();
        let mut needs_you: BTreeMap<String, u32> = BTreeMap::new();
        for (profile, _) in waiting {
            *needs_you.entry(profile.to_string()).or_default() += 1;
        }
        let levels = survey
            .rows
            .iter()
            .filter(|r| r.level.judges())
            .map(|r| (r.session.info.session_id.clone(), r.level))
            .collect();
        let rereads = self.to_reread(survey, &open).await;
        let paused = survey.lookup.paused();
        if self.a.publish(needs_you, levels, paused, rereads) || news {
            state.bump();
        }
    }

    /// Once a day: a level suggestion per (profile, project) from the figures since its level
    /// was set (at most 14 days), logged when it is news ([`levels::is_news`]: new, or with
    /// materially more behind it than when last said or dismissed), and pruning past the
    /// retention.
    async fn daily(&self, survey: &Survey) {
        let now = now_ms();
        let mut projects: BTreeMap<(String, String), (ProfilePolicy, Level, u64)> = BTreeMap::new();
        for r in &survey.rows {
            let project = super::repo_project(&r.session.info.project);
            if project.is_empty() {
                continue;
            }
            let key = (r.policy.profile.clone(), project.clone());
            projects.entry(key).or_insert_with(|| {
                let level = survey
                    .lookup
                    .project_level(&r.policy.profile, &project, &r.policy);
                let set_at = survey.lookup.project_set_at(&r.policy.profile, &project);
                (r.policy.clone(), level, set_at)
            });
        }
        let before = now.saturating_sub(ms(self.a.cfg.retention));
        let done = db(&self.a, move |st| {
            let mut said = 0;
            for ((profile, project), (policy, level, set_at)) in projects {
                let figures = st.figures(&profile, &project, figures_since(set_at, now))?;
                let Some(suggestion) = levels::suggest(level, &figures) else {
                    continue;
                };
                let to = match suggestion {
                    Suggestion::Raise(to) if to > policy.max_level => continue,
                    Suggestion::Raise(to) | Suggestion::Lower(to) => to,
                };
                let key = levels::note_key(&profile, &project);
                let prev: Option<levels::Noted> =
                    st.note(&key)?.and_then(|v| serde_json::from_str(&v).ok());
                if !levels::is_news(prev.as_ref(), suggestion, &figures) {
                    continue;
                }
                let noted = levels::Noted {
                    suggestion,
                    basis: levels::basis(suggestion, &figures),
                    dismissed: false,
                };
                st.set_note(&key, &serde_json::to_string(&noted)?)?;
                st.log(&ActivityEntry {
                    at: now,
                    profile,
                    session_id: None,
                    project: Some(project.clone()),
                    kind: "suggestion".into(),
                    text: format!("{project}: move to {}?", to.as_str()),
                    item_id: None,
                    by_owner: false,
                    text_stored: policy.store_text,
                })?;
                said += 1;
            }
            Ok((said, st.prune(before)?))
        })
        .await;
        self.a.forget_texts_before(before);
        match done {
            Ok((said, pruned)) => {
                tracing::info!(suggestions = said, pruned, "assistant: daily review");
                if said > 0 || pruned > 0 {
                    self.a.changed();
                }
            }
            Err(e) => tracing::warn!(error = %e, "assistant: daily review failed"),
        }
    }
}

/// Where a project's figures start: 14 days back, or when its level was last set if that is
/// later, so a suggestion rests only on decisions made at the level it is about.
pub(crate) fn figures_since(set_at: u64, now: u64) -> u64 {
    now.saturating_sub(SUGGEST_DAYS * DAY_MS).max(set_at)
}

/// The stalls a finished session's transcript alone can show ([`stall::confirm`]), beside a
/// question in its text ([`waits_in_text`]).
const DONE_STALLS: [StallKind; 3] = [StallKind::Offer, StallKind::Waiting, StallKind::SilentEnd];

fn activity_kind(s: &FleetSession) -> Option<ActivityKind> {
    s.info.activity.as_ref().map(|a| a.kind)
}

/// What a stall is, as fleet state shows it: a change restarts the grace clock and lets a
/// settled session be looked at again.
fn stall_key(s: &FleetSession, kind: StallKind) -> String {
    format!("{kind:?}\u{1f}{}", state_key(s))
}

/// The gate key of a finished session that fleet state shows no stall for: its transcript is
/// looked at once per state.
fn done_key(s: &FleetSession) -> String {
    format!("done\u{1f}{}", state_key(s))
}

fn state_key(s: &FleetSession) -> String {
    let i = &s.info;
    let prs: Vec<String> = i
        .prs
        .iter()
        .map(|p| {
            format!(
                "{}:{}:{}/{}/{}",
                p.number, p.state, p.checks_passed, p.checks_failed, p.checks_pending
            )
        })
        .collect();
    format!(
        "{}\u{1f}{:?}\u{1f}{:?}\u{1f}{:?}\u{1f}{:?}\u{1f}{}",
        i.needs.as_deref().unwrap_or_default(),
        i.state,
        i.status,
        i.activity.as_ref().map(|a| a.kind),
        i.pr.as_ref().map(|p| &p.state),
        prs.join(",")
    )
}

/// Resolve an open item as answered without the owner, and log it.
fn resolve_without_you(
    st: &AssistantStore,
    item: &Item,
    store_text: bool,
    now: u64,
) -> anyhow::Result<bool> {
    if !st.resolve_open(item.id, Resolution::ResolvedWithoutYou, now)? {
        return Ok(false);
    }
    st.log(&ActivityEntry {
        at: now,
        profile: item.profile.clone(),
        session_id: Some(item.session_id.clone()),
        project: Some(item.project.clone()),
        kind: "resolved_without_you".into(),
        text: "Resolved without you".into(),
        item_id: Some(item.id),
        by_owner: false,
        text_stored: store_text,
    })?;
    Ok(true)
}

/// One session's turn: what the pass knew when it started it.
#[derive(Clone)]
struct Job {
    session: FleetSession,
    policy: ProfilePolicy,
    level: Level,
    care: Care,
    /// A buried-ask scan of a working session.
    scan: bool,
    judges: bool,
    settles: bool,
    /// The fingerprint of the open dialog that the question it looks at waits behind
    /// ([`Job::behind`]): nothing is sent for it, as any words would answer that dialog.
    behind: Option<String>,
}

impl Job {
    fn sid(&self) -> &str {
        &self.session.info.session_id
    }
    fn machine(&self) -> &str {
        &self.session.machine
    }

    /// The stall an item is filed with: a question behind a dialog is one the session goes on from
    /// once that is over, however it is worded.
    fn filed_as(&self, stall: StallKind) -> StallKind {
        match self.behind {
            Some(_) => StallKind::BuriedAsk,
            None => stall,
        }
    }

    /// A look, with its peek, at the question in the session's text that its open dialog does not
    /// ask: as it would be found were the dialog not there. With that question's fingerprint.
    fn behind(&self, peek: &Peek) -> Option<(Job, Peek, String)> {
        stall::open_dialog(peek)?;
        stall::beside(&self.session, peek)?;
        let without = stall::without_dialog(peek)?;
        let mut job = self.clone();
        job.behind = Some(stall::fingerprint_for(
            &self.session,
            peek,
            StallKind::Question,
        ));
        job.scan = true;
        job.session.info.needs = None;
        job.session.info.activity = None;
        let peek = without;
        // One it would be found to ask at work, else one it would be found to stop on.
        for state in [SessionState::Working, SessionState::Done] {
            job.session.info.state = state;
            let asks = stall::confirm(&job.session, &peek);
            if let Some(kind @ (StallKind::BuriedAsk | StallKind::Question | StallKind::Offer)) =
                asks
            {
                let print = stall::fingerprint_for(&job.session, &peek, kind);
                return Some((job, peek, print));
            }
        }
        None
    }
}

/// Whether fleet state says that the session waits on a question dialog.
fn says_dialog(s: &FleetSession) -> bool {
    let needs = s.info.needs.as_deref().unwrap_or_default();
    s.info.state == SessionState::Blocked && stall::is_dialog(needs)
}

async fn peek(state: &FleetState, job: &Job) -> Option<Peek> {
    let salt = state.assistant.as_ref().map(|a| a.salt.clone());
    let command = Command::Peek {
        session_id: job.sid().to_string(),
        tools: None,
        shown: true,
        salt,
    };
    match state
        .call_quietly(job.machine(), command, state.settings.command_wait)
        .await
    {
        Ok(r) if r.ok => r.peek,
        Ok(_) => {
            tracing::debug!(session = job.sid(), "assistant: peek refused");
            None
        }
        Err(e) => {
            tracing::debug!(session = job.sid(), error = %e, "assistant: peek failed");
            None
        }
    }
}

/// Item `id` closed because its session went on: say so where the owner answered it there, and with
/// what. Only read where its agent tells what they said.
async fn answered_there(state: Arc<FleetState>, a: Arc<Assistant>, id: i64) {
    let Ok(Some(item)) = db(&a, move |st| st.item(id)).await else {
        return;
    };
    let snap = state.snapshot();
    let tells = |m: &str| {
        let m = snap.machines.iter().find(|i| i.name == m);
        m.is_some_and(|m| m.capabilities.iter().any(|c| c == capability::JUDGE_DIALOG))
    };
    let mut all = snap.sessions.iter();
    let s = all.find(|s| s.info.session_id == item.session_id && tells(&s.machine));
    let Some(s) = s.cloned() else { return };
    let (a2, s2, snap2) = (a.clone(), s.clone(), snap.clone());
    let level = tokio::task::spawn_blocking(move || a2.setting_for(&s2, &snap2).0).await;
    if !matches!(level, Ok(l) if l != Level::Off) {
        return;
    }
    // Made for this one question, and kept nowhere.
    let salt = format!(
        "{:016x}{:016x}",
        rand::random::<u64>(),
        rand::random::<u64>()
    );
    let command = Command::Peek {
        session_id: item.session_id.clone(),
        tools: None,
        shown: false,
        salt: Some(salt.clone()),
    };
    let wait = state.settings.command_wait;
    let Ok(r) = state.call_quietly(&s.machine, command, wait).await else {
        return;
    };
    let Some(said) = r.peek.filter(|_| r.ok).and_then(|p| p.owner_said) else {
        return;
    };
    // To this question, not to what it asked before or since it closed.
    let asked = item.question_at.unwrap_or(item.created_at);
    let closed = item.resolved_at.unwrap_or(said.at);
    if said.at < asked || said.at > closed {
        return;
    }
    // The assistant's own reply shows there as the owner's, and so does any other session's.
    let (sid, at) = (item.session_id.clone(), said.at);
    // Of all it says, not of what is shown of it. An older agent tells that only where nothing is cut
    // or masked.
    let lines = match said.lines.is_empty() {
        true if said.text.ends_with('\u{2026}') || hides(&said.text) => return,
        true => {
            let keys = crate::fleet::grounds::line_keys(&said.text);
            crate::fleet::grounds::salted(&keys, &salt)
        }
        false => said.lines,
    };
    let a2 = a.clone();
    let typed = move || a2.typed_there(&sid, at, &lines, Some(&salt));
    let typed = tokio::task::spawn_blocking(typed);
    let typed = typed.await;
    if !matches!(typed, Ok(Ok(true))) {
        return;
    }
    let text = cut_bytes(&looks::from_home(&said.text, &s.info.cwd), MAX_LABEL);
    let said = SaidAt { at: said.at, text };
    if matches!(db(&a, move |st| st.set_answered(id, &said)).await, Ok(true)) {
        a.changed();
        state.bump();
    }
}

/// Peek, confirm, gate, then list, or judge and act.
async fn run_job(state: Arc<FleetState>, a: Arc<Assistant>, job: Job) -> End {
    // An owner reply from a view after this moment is one the judge may not have seen.
    let started = now_ms();
    let Some(mut now) = peek(&state, &job).await else {
        return End::Retry(RETRY);
    };
    if now.transcript && now.question.is_none() && !job.scan && says_dialog(&job.session) {
        // Fleet state has its dialog before the transcript does: without its call it would be
        // listed under another name first, and then once more.
        tokio::time::sleep(DIALOG_LATE).await;
        now = peek(&state, &job).await.unwrap_or(now);
    }
    let peek = now;
    let dialog = stall::open_dialog(&peek).is_some();
    let behind = job.behind(&peek);
    let end = match behind {
        // Its dialog is looked at as such once fleet state shows it.
        Some((text, its, _)) if job.scan => look(state, a, text, its, started).await,
        None => look(state, a, job, peek, started).await,
        Some((text, its, print)) => {
            let apart = stall::beside(&job.session, &peek).as_ref() == Some(&print);
            let end = look(state.clone(), a.clone(), job, peek, started).await;
            // Else it was looked at already, or is once the dialog's look is through.
            let anew = apart
                && !matches!(end, End::Again)
                && matches!(db(&a, move |st| st.seen(&print)).await, Ok(false));
            match end {
                End::Settled if anew => look(state, a, text, its, started).await,
                end if anew => {
                    look(state, a, text, its, started).await;
                    end
                }
                end => end,
            }
        }
    };
    match end {
        End::Settled if dialog => End::Look(DIALOG_LOOK),
        end => end,
    }
}

async fn look(
    state: Arc<FleetState>,
    a: Arc<Assistant>,
    job: Job,
    peek: Peek,
    started: u64,
) -> End {
    let rec = Recorder {
        state: &state,
        a: &a,
        job: &job,
        stall: StallKind::Question,
        fp: String::new(),
        exact: String::new(),
        place: String::new(),
        in_text: false,
        cut_short: false,
        beside: Vec::new(),
        joined: None,
        asked: None,
        own: None,
        shown: None,
        answers: Vec::new(),
        parts: Vec::new(),
        looks: Vec::new(),
        peek: None,
        question_at: None,
        examples: false,
        own_words: false,
        askable: Askable::No(None),
        wrote: None,
        started,
    };
    let replied = a.owner_replied_at(job.sid());
    let typed = owner_typed_at(&a, job.sid(), peek.last_user_at).await;
    let wrote = typed.max(replied);
    let heard = heard(&a, job.sid(), &peek, typed).await;
    rec.rename(&peek).await;
    let peek = {
        let listed = rec.in_text().await;
        let prints: Vec<&str> = listed.iter().map(|i| i.fingerprint.as_str()).collect();
        stall::with_listed(&job.session, &peek, &prints)
    };
    // The item its session was asked for something about, while the owner hasn't written since.
    let mut asked = match rec.asked().await {
        Some(i) => {
            let replied = a.owner_replied_on(job.sid(), &i.fingerprint);
            let still = i.asked_at().is_some_and(|at| !heard.wrote_since(&i, at));
            let another = heard.another(&i);
            Some(i).filter(|i| still && asked_stands(i, &job.session, replied, another))
        }
        None => None,
    };
    let state_of = |i: &Item| i.ask.as_ref().map(|k| k.state);
    let waits = |i: &Item| state_of(i) == Some(AskState::Waiting);
    // A dialog it opened since is what it says, also without a word beside it.
    let opened = stall::open_dialog(&peek)
        .map(|_| stall::fingerprint_for(&job.session, &peek, StallKind::Question));
    let silent = |i: &Item| {
        let new = opened.as_ref().is_some_and(|fp| *fp != i.fingerprint);
        peek.said.is_empty() && !new
    };
    // What it asks beside an open dialog is looked at as if at work, and is something it said.
    let scan = job.scan && job.behind.is_none();
    if asked.as_ref().is_some_and(|i| scan || silent(i)) {
        // It has the message and has said nothing since.
        return End::Retry(ASK_LOOK);
    }
    let confirmed = stall::confirm(&job.session, &peek);
    let asks_now = matches!(confirmed, Some(StallKind::Question | StallKind::Offer));
    // The questions in its text that nobody answered, beside the one it was asked about.
    let mut unanswered = Vec::new();
    if job.session.info.state == SessionState::Done && !asks_now {
        // It stopped on other words than its question. What it says after the owner answered
        // another is about that one.
        let on_another =
            asked.take_if(|i| waits_in_text(i, None) && heard.another(i) > i.asked_at());
        let but = asked.as_ref().map(|i| i.id);
        let end = rec.still_waits(&peek, &heard, but).await;
        let open = rec.in_text().await;
        if let Some(i) = on_another.filter(|i| {
            state_of(i) != Some(AskState::Answered)
                && matches!(end, Some(End::Settled | End::Look(_)))
                && open.iter().any(|o| o.id == i.id)
        }) {
            settle_ask(&state, &a, &i, AskState::Answered, job.level, false).await;
        }
        match end {
            Some(End::Settled | End::Look(_)) if asked.is_some() => {
                let rest = open.into_iter().filter(|i| Some(i.id) != but);
                unanswered.extend(rest.map(|i| i.fingerprint));
            }
            Some(end) => return end,
            None => {}
        }
    }
    let Some(stall) = confirmed else {
        match asked {
            // It answered and asks nothing: what it asked before is still the owner's.
            Some(item) if state_of(&item) != Some(AskState::Answered) => {
                let to = AskState::Answered;
                settle_ask(&state, &a, &item, to, job.level, false).await;
            }
            Some(_) => {}
            None => rec.sweep_but_open(&peek, &heard).await,
        }
        return End::Cleared;
    };
    let joined = stall::joined(&job.session, &peek);
    if job.scan && joined.is_some() {
        // Its dialog is open already: looked at as such once fleet state shows it.
        return End::Settled;
    }
    let fp = stall::fingerprint_for(&job.session, &peek, stall);
    let exact = stall::fingerprint(&job.session, &peek);
    let place = stall::place(&job.session, &peek, job.filed_as(stall));
    let in_text = fp != exact && stall::open_dialog(&peek).is_none();
    if job.scan && rec.newer_question(&peek, &fp).await {
        // What it asked last is listed, and an earlier question gives way to that.
        return End::Settled;
    }
    if stall::open_dialog(&peek).is_some() && !job.scan {
        rec.take_dialog(&peek, stall, &fp, &exact, joined.as_deref())
            .await;
    }
    // Where it stood before is over, whatever comes of this look.
    let kept = asked.as_ref().map(|i| i.id);
    let beside = (job.behind.clone()).or_else(|| stall::beside(&job.session, &peek));
    let listed = rec.in_text().await;
    if listed.iter().any(|i| i.fingerprint == fp) {
        // It asks nothing new: what stood beside that still does, unless the owner answered it.
        let still = |i: &&Item| {
            heard.out_of_sight(i, &peek)
                && !heard.wrote_since(i, i.created_at)
                && stall::asked_there(&job.session, &peek, &i.fingerprint).is_none()
        };
        let still = listed.iter().filter(still);
        unanswered.extend(still.map(|i| i.fingerprint.clone()));
    }
    let mut beside: Vec<String> = beside.into_iter().chain(unanswered).collect();
    if let Some(i) = asked.as_ref().filter(|i| i.fingerprint != fp) {
        // Nobody answered it: a dialog about something else doesn't take its place, and nor does
        // another question beside that.
        let now = match stall::open_dialog(&peek) {
            Some(q) => q.questions.clone(),
            None if job.behind.is_some() => {
                let text = stall::asking_message(Some(&job.session), &peek, stall);
                let question = text.and_then(|(text, _)| stall::question_of(text));
                let one = |question| pooltime_plugin::Question {
                    question,
                    ..Default::default()
                };
                question.map(one).into_iter().collect()
            }
            None => Vec::new(),
        };
        if !now.is_empty() && !stall::is_about(&a.asks_of(i), &now) {
            beside.push(i.fingerprint.clone());
            let mark = apart_mark(&i.fingerprint);
            if let Err(e) = db(&a, move |st| st.mark_seen(&mark, now_ms())).await {
                tracing::warn!(error = %e, "assistant: fingerprint store failed");
            }
        }
    }
    let mut here = vec![fp.clone(), place.clone()];
    here.extend(beside.iter().cloned());
    rec.moved_on_from(here, kept).await;
    let now = now_ms();
    // What they typed there, so a conversation is not read at every turn. An answer from a view
    // holds back only what the assistant would send ([`Recorder::just_answered`]).
    if !a.owner_quiet(typed, None, now) {
        let latest = typed.unwrap_or(now);
        let wait = latest
            .saturating_add(ms(a.cfg.owner_quiet))
            .saturating_sub(now);
        tracing::debug!(session = job.sid(), "assistant: owner active, waiting");
        return End::Retry(Duration::from_millis(wait).max(Duration::from_secs(1)));
    }
    // A stall already filed (before a restart, too) is left. It is marked only once an outcome
    // is filed ([`Recorder::record`], a "left" note, or just before a reply goes out), so a
    // job cut short (a restart while the judge runs) looks at it again; `busy` keeps a second
    // job off the session meanwhile.
    let mut marks = vec![fp.clone()];
    // A dialog is told by its call: the same words in a new one ask again.
    if asked.as_ref().is_some_and(waits) && opened.is_none() {
        marks.push(words_mark(&exact));
    }
    let (sid, older, print) = (job.sid().to_string(), place.clone(), fp.clone());
    let sending = db(&a, move |st| st.seen(&sending_mark(&print))).await;
    let (cut_short, print) = (matches!(sending, Ok(true)), fp.clone());
    let seen = db(&a, move |st| {
        if cut_short {
            // Marked for an answer whose outcome was never filed: read again, unless what is
            // listed says all there is.
            let waits =
                |i: &Item| i.resolution.is_none() && i.unread.as_ref().is_some_and(|u| !u.last);
            if st.item_for(&sid, &print)?.as_ref().is_none_or(waits) {
                return Ok(false);
            }
        }
        // Filed before a question had a fingerprint of its own.
        let filed = st
            .item_for(&sid, &older)?
            .is_some_and(|i| i.place.is_none());
        if filed && st.seen(&older)? {
            return Ok(true);
        }
        for mark in &marks {
            if st.seen(mark)? {
                return Ok(true);
            }
        }
        Ok(false)
    });
    match seen.await {
        Ok(false) => {}
        Ok(true) if asked.as_ref().is_some_and(waits) => {
            // It has the message and stopped again on the same words: that was its answer.
            let Some(item) = asked.filter(|i| peek.asked_at >= i.asked_at().map(before_send))
            else {
                // It may not have started on it yet.
                return End::Retry(ASK_LOOK);
            };
            settle_ask(&state, &a, &item, AskState::Answered, job.level, false).await;
            return End::Settled;
        }
        Ok(true) => {
            // Their phone has this question already, wherever its session goes on to wait.
            let mark = push_mark(&fp);
            if matches!(db(&a, move |st| st.seen(&mark)).await, Ok(true)) {
                a.note_held(job.sid());
            }
            let asked = asked_of(&job.session, &peek, stall);
            rec.stands_here(&fp, job.filed_as(stall), (&place, in_text), asked, &peek)
                .await;
            return End::Settled;
        }
        Err(e) => {
            tracing::warn!(error = %e, "assistant: fingerprint store failed");
            return End::Retry(RETRY);
        }
    }
    // Once per question: not again until the owner has written there.
    let sid = job.sid().to_string();
    let before = match db(&a, move |st| st.last_asked_at(&sid)).await {
        Ok(at) => at.is_some_and(|at| wrote.is_none_or(|t| t <= at)),
        Err(_) => true,
    };
    let (looks, question_at) = looks_of(&job.session, &peek, stall, None);
    let rec = Recorder {
        looks,
        peek: Some(&peek),
        question_at,
        wrote: typed.max(replied),
        askable: match before {
            _ if job.behind.is_some() => Askable::No(Some(Refusal::Dialog)),
            true => Askable::No(Some(Refusal::Asked)),
            false => stall::askable(&job.session, &peek, stall),
        },
        stall,
        fp: fp.clone(),
        exact,
        place,
        in_text,
        cut_short,
        beside,
        joined,
        asked: asked_of(&job.session, &peek, stall),
        own: own_question(&job.session, &peek, stall),
        shown: shown_question(&job.session, &peek, stall),
        answers: dialog_answers(&peek, stall),
        parts: dialog_parts(&peek, stall),
        ..rec
    };
    tracing::info!(
        session = job.sid(),
        level = job.level.as_str(),
        stall = ?stall,
        scan = job.scan,
        "assistant: stall"
    );
    if !job.level.judges() {
        rec.listed(job.level, job.care).await;
        return End::Settled;
    }
    // A read that failed is tried once more, and not before its time, also after a restart.
    let before = rec.unread_before().await;
    let failures = before.as_ref().map_or(0, |u| u.failures);
    if let Some(at) = before.filter(|u| u.failures > 0).and_then(|u| u.next_at) {
        let wait = at.saturating_sub(now_ms());
        if wait > 0 {
            return End::Reread(Duration::from_millis(wait).min(REREAD));
        }
    }
    // `_judging` keeps the session marked (and its pushes deferred) until the job ends,
    // through the send.
    let (mut verdict, examples, _judging) = match judge(&state, &a, &job, stall, None).await {
        Ok(v) => v,
        // Listed for the owner meanwhile, but not settled: read when its machine is back, or
        // when the budget is.
        Err(Fail::Offline) => {
            let unread = Unread {
                why: UnreadWhy::NoMachine,
                next_at: None,
                last: false,
                failures: 0,
            };
            rec.unread(unread, &job).await;
            return End::Retry(RETRY);
        }
        Err(Fail::Paused(why)) => {
            tracing::info!(session = job.sid(), why = %why, "assistant: budget paused");
            let unread = budget::unread(&why, OffsetDateTime::now_utc(), BUDGET_RETRY);
            rec.unread(unread, &job).await;
            return End::Unpaid;
        }
        Err(Fail::Why(why)) => {
            tracing::info!(
                session = job.sid(),
                ?why,
                failures,
                "assistant: couldn't judge"
            );
            // Read again for what an older judge didn't write: that it failed takes nothing away.
            if rec.stands(job.level).await {
                return End::Settled;
            }
            // An agent that can't is not asked again: its next version reads what comes then.
            let failures = failures + 1;
            let last = why == UnreadWhy::Agent || failures >= MAX_FAILURES;
            let unread = Unread {
                why,
                next_at: (!last).then(|| now_ms().saturating_add(ms(REREAD))),
                last,
                failures,
            };
            rec.unread(unread, &job).await;
            return match last {
                true => End::Settled,
                false => End::Reread(REREAD),
            };
        }
    };
    tracing::info!(
        session = job.sid(),
        verdict = ?verdict.verdict,
        confidence = ?verdict.confidence,
        ask = ?verdict.ask_type,
        "assistant: judged"
    );
    verdict.stall = acting_stall(stall, verdict.stall);
    let rec = Recorder {
        examples: examples.shown,
        own_words: examples.own_words,
        ..rec
    };
    // The owner may have changed the level (or taken the session) while the judge ran.
    match rec.decide_now(&verdict).await {
        Decided::Send(to) => rec.send(*to, started).await,
        Decided::Done(end) => end,
    }
}

/// The mark of an asked question whose session opened a dialog about something else since.
fn apart_mark(fp: &str) -> String {
    format!("apart:{fp}")
}

/// What the owner wrote in a session, as each of its items has it: what pooltime delivered for one
/// is no word on another.
struct Heard<'a> {
    a: &'a Arc<Assistant>,
    /// When they last typed there ([`owner_typed_at`]), and last answered a dialog.
    typed: Option<u64>,
    answered_at: Option<u64>,
    /// The item, by fingerprint, that the last message there was the answer to.
    answer: Option<String>,
    /// With `answer`: when they last typed there themselves before it.
    before: Option<u64>,
    /// The items answered from here, and when.
    sent: Vec<(String, u64)>,
    /// Those beside which a dialog about something else opened ([`apart_mark`]).
    apart: HashSet<String>,
}

impl Heard<'_> {
    /// Whether they wrote there after `at`, but for an answer to another item than `i`.
    fn wrote_since(&self, i: &Item, at: u64) -> bool {
        let other = |fp: &String| *fp != i.fingerprint;
        let typed = match self.answer.as_ref().is_some_and(other) {
            true => self.before,
            false => self.typed,
        };
        let from_here = self.a.owner_replied_on(&i.session_id, &i.fingerprint);
        let apart = self.apart.contains(&i.fingerprint);
        let answered = self.answered_at.filter(|_| !apart);
        typed.max(from_here).max(answered).is_some_and(|t| t > at)
    }

    /// When another item than `i` was last answered from here.
    fn another(&self, i: &Item) -> Option<u64> {
        let others = self.sent.iter().filter(|(fp, _)| *fp != i.fingerprint);
        others.map(|(_, at)| *at).max()
    }

    /// Whether the question of `i`, which is not in what is read of the session, may stand before
    /// that: so much was said since, or a message for another item was.
    fn out_of_sight(&self, i: &Item, peek: &Peek) -> bool {
        peek.said.len() >= MAX_SAID || self.another(i) > Some(i.created_at)
    }
}

/// What the owner wrote in session `sid`, for each of its items: `typed` there, and from here.
/// `peek` has the lines of their last message hashed with [`Assistant::salt`].
async fn heard<'a>(a: &'a Arc<Assistant>, sid: &str, peek: &Peek, typed: Option<u64>) -> Heard<'a> {
    let sid = sid.to_string();
    let said = peek.owner_said.clone();
    let said = said.filter(|s| {
        // An older agent tells no lines: only words without a letter have none.
        let known = !s.lines.is_empty() || crate::fleet::grounds::line_keys(&s.text).is_empty();
        Some(s.at) == peek.last_user_at && known
    });
    let salt = a.salt.clone();
    let (typed_before, a2) = (peek.typed_before.clone(), a.clone());
    let read = db(a, move |st| {
        let answer = match said {
            Some(s) => st.answer_shown(&sid, s.at, (&s.lines, &salt), SENT_SLACK_MS)?,
            None => None,
        };
        let mut before = None;
        if answer.is_some() && a2.recovered() {
            for w in &typed_before {
                if st.has_own_words(w.at, &w.lines, &salt)? {
                    before = Some(w.at);
                    break;
                }
            }
        }
        let mut apart = HashSet::new();
        for i in st.open_items_for_session(&sid)? {
            if st.seen(&apart_mark(&i.fingerprint))? {
                apart.insert(i.fingerprint);
            }
        }
        Ok(((answer, before), st.answers_sent(&sid)?, apart))
    });
    let ((answer, before), sent, apart) = read.await.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "assistant: answers unreadable");
        Default::default()
    });
    Heard {
        a,
        typed,
        answered_at: peek.answered_at,
        answer,
        before,
        sent,
        apart,
    }
}

/// Whether all that happened in the session since it asked the open `item` is what went there from
/// here for its other items, and what it said on that; and nothing is open there that would take
/// words for its answer.
pub(crate) async fn only_others_since(
    a: &Arc<Assistant>,
    s: &FleetSession,
    peek: &Peek,
    item: &Item,
) -> bool {
    if !peek.transcript || stall::prompt_open(s, peek) {
        return false;
    }
    let sid = &s.info.session_id;
    let typed = owner_typed_at(a, sid, peek.last_user_at).await;
    let heard = heard(a, sid, peek, typed).await;
    let since = item.asked_at().unwrap_or(item.created_at);
    if heard.another(item) <= Some(item.created_at) || heard.wrote_since(item, since) {
        return false;
    }
    // A question that is not listed yet may be this one in other words.
    let of = sid.clone();
    let open = db(a, move |st| st.open_items_for_session(&of)).await;
    let mut open = open.unwrap_or_default().into_iter();
    stall::questions(peek).is_empty()
        || open
            .any(|i| stall::asked_there(s, peek, &i.fingerprint).is_some_and(|(_, newest)| newest))
}

/// The mark of all a session had said when its item was filed (`exact`): only for telling that one
/// which was asked for something stopped again on the very same words.
fn words_mark(exact: &str) -> String {
    format!("words:{exact}")
}

/// When the owner last typed in the session: the transcript's last message from a person,
/// unless it is the assistant's own reply (in the transcript at most [`SENT_SLACK_MS`] before
/// the send was noted, never after). Its sends are known
/// from memory, or after a restart from its sent items.
pub(crate) async fn owner_typed_at(
    a: &Arc<Assistant>,
    sid: &str,
    last_user_at: Option<u64>,
) -> Option<u64> {
    let at = last_user_at?;
    let sent = match a.sent_at(sid) {
        Some(t) => Some(t),
        None => {
            let sid = sid.to_string();
            db(a, move |st| st.last_sent_at(&sid)).await.ok().flatten()
        }
    };
    match sent {
        // Its own reply is in the transcript at or a little before the send was noted (noted
        // once the machine confirmed it); anything after the send is the owner's.
        Some(sent) if (before_send(sent)..=sent).contains(&at) => None,
        _ => Some(at),
    }
}

/// The earliest a message sent at `sent` may show in a transcript, by the machine's own clock.
fn before_send(sent: u64) -> u64 {
    sent.saturating_sub(SENT_SLACK_MS)
}

/// The stall `decide` acts on. A permission prompt is never answered, whatever the judge took it
/// for; and the judge may make a stall riskier than the detector found but never safer: a
/// low-risk kind (an offer, loose ends, a silent end, waiting) it names over a riskier one the
/// detector confirmed is ignored.
pub fn acting_stall(detected: StallKind, judged: StallKind) -> StallKind {
    let low_risk = |k: StallKind| {
        matches!(
            k,
            StallKind::Offer | StallKind::LooseEnds | StallKind::SilentEnd | StallKind::Waiting
        )
    };
    if detected == StallKind::Permission || (low_risk(judged) && !low_risk(detected)) {
        detected
    } else {
        judged
    }
}

/// What [`Recorder::decide_now`] came to.
enum Decided {
    Send(Box<ToSend>),
    /// Filed (or dropped) already.
    Done(End),
}

/// Send `text` at this level and care, filed as `kind`.
struct ToSend {
    level: Level,
    care: Care,
    kind: ItemKind,
    text: String,
    /// The verdict it is of, as far as it is earned, and the rule of its that code did not find.
    verdict: JudgeVerdict,
    unfound: Unfound,
}

/// The session's level and care now, or `None` when it is the owner's (driving), another session
/// has its question by now, or the store cannot say.
async fn current(state: &FleetState, a: &Arc<Assistant>, job: &Job) -> Option<(Level, Care)> {
    let snap = state.snapshot();
    let mut all = snap.sessions.iter();
    if all.any(|s| s.info.session_id == job.sid() && watch::covered(s)) {
        return None;
    }
    let (a, s) = (a.clone(), job.session.clone());
    let r = tokio::task::spawn_blocking(move || {
        let driving = a.store.driving(&s.info.session_id);
        (a.setting_for(&s, &snap), driving)
    })
    .await
    .ok()?;
    match r {
        (setting, Ok(false)) => Some(setting),
        _ => None,
    }
}

enum Fail {
    /// The machine went offline: try again later.
    Offline,
    /// The profile's budget is paused (fixed text): judged once it returns.
    Paused(String),
    /// It could not be read; never the agent's own error.
    Why(UnreadWhy),
}

/// Marks a session as being judged for as long as it lives.
struct Judging<'a> {
    state: &'a FleetState,
    a: &'a Assistant,
    sid: &'a str,
}

impl Drop for Judging<'_> {
    fn drop(&mut self) {
        self.a.set_judging(self.sid, None);
        self.state.bump();
    }
}

/// What the judge was shown of the owner's past answers.
#[derive(Clone, Copy)]
struct Examples {
    /// Any at all.
    shown: bool,
    /// Any but guesses they agreed with.
    own_words: bool,
}

/// How far back the judge's examples look.
const EXAMPLES_DAYS_MS: u64 = 60 * 24 * 3600 * 1000;

/// Run the judge in the session's own profile: its budget, rules and model.
async fn judge<'a>(
    state: &'a FleetState,
    a: &'a Arc<Assistant>,
    job: &'a Job,
    stall: StallKind,
    earlier: Option<String>,
) -> Result<(JudgeVerdict, Examples, Judging<'a>), Fail> {
    if !job.judges {
        return Err(Fail::Why(UnreadWhy::Agent));
    }
    let (a2, policy) = (a.clone(), job.policy.clone());
    let rules = match tokio::task::spawn_blocking(move || a2.rules_for_judge(&policy)).await {
        Ok(Ok(rules)) => rules,
        _ => {
            tracing::warn!(profile = %job.policy.profile, "assistant: rules file unreadable");
            return Err(Fail::Why(UnreadWhy::Rules));
        }
    };
    // How the owner settled like stalls, from this profile's record only, and only below `safe`:
    // past answers shape the brief the owner reads, never what the assistant sends by itself.
    // A store that can't say gives none: the judge runs as before.
    let (profile, project) = (
        job.policy.profile.clone(),
        super::repo_project(&job.session.info.project),
    );
    let now = now_ms();
    let examples = if job.level.sends() {
        Vec::new()
    } else {
        db(a, move |st| {
            st.judge_examples(
                &profile,
                &project,
                stall,
                now.saturating_sub(EXAMPLES_DAYS_MS),
                now,
            )
        })
        .await
        .unwrap_or_default()
    };
    let sent = Examples {
        shown: !examples.is_empty(),
        own_words: examples.iter().any(|e| e.owner != AGREED_GUESS),
    };
    // A new look at the same question keeps what was marked: the agent sees whether it is the same.
    let sid = job.sid().to_owned();
    let open = db(a, move |st| st.open_items_for_session(&sid)).await;
    let open = open.unwrap_or_default().into_iter();
    let marks = open.filter_map(|i| a.with_text(i).brief?.todo_read);
    let marks = marks.collect();
    let timeout = a.cfg.judge_timeout;
    let command = Command::Judge {
        session_id: job.sid().to_string(),
        stall,
        rules,
        care: job.care,
        model: job.policy.model_for(job.care).map(str::to_owned),
        timeout_secs: Some(u32::try_from(timeout.as_secs()).unwrap_or(u32::MAX)),
        examples,
        earlier,
        // Fetched text is kept nowhere: not even fetched where a profile keeps none.
        named: job.policy.store_text,
        marks,
    };
    // Checked and counted in one step, so jobs running side by side cannot both take the last
    // run.
    let now = OffsetDateTime::now_utc();
    if let Err(why) = a.take_run(&job.policy, now).await {
        return Err(Fail::Paused(why));
    }
    a.set_judging(job.sid(), Some(job.level));
    state.bump();
    let judging = Judging {
        state,
        a,
        sid: job.sid(),
    };
    let result = state
        .call(job.machine(), command, timeout + JUDGE_SLACK)
        .await;
    if let Err(CallError::Enqueue(_)) = &result {
        // Never queued, so never run: the run goes back to the budget.
        a.refund_run(&job.policy, now).await;
    }
    let mut verdict = match result {
        Err(CallError::Enqueue(EnqueueError::Offline(_))) => Err(Fail::Offline),
        Err(CallError::Enqueue(EnqueueError::Unsupported(_))) => Err(Fail::Why(UnreadWhy::Agent)),
        Err(CallError::Timeout) => Err(Fail::Why(UnreadWhy::TimedOut)),
        Ok(r) if !r.ok => Err(Fail::Why(UnreadWhy::Failed)),
        Ok(r) => r.judge.ok_or(Fail::Why(UnreadWhy::Failed)),
    }?;
    verdict.missing.retain(|m| m.judged());
    Ok((verdict, sent, judging))
}

/// The session's own question: its `needs`, else its open question prompt, else what a finished
/// one closes on, with the last question it put to the owner in its text. For the keyword screen:
/// all of what it asks.
pub fn own_question(s: &FleetSession, peek: &Peek, stall: StallKind) -> Option<String> {
    if stall == StallKind::BuriedAsk {
        return stall::buried_questions(peek).pop();
    }
    let buried = || stall::owner_questions(&peek.said).pop();
    prompted(s, peek).or_else(|| match closes_on(s, peek, stall) {
        Some(asks) => Some(match buried() {
            Some(q) if !asks.contains(&q) => format!("{asks} {q}"),
            _ => asks,
        }),
        None => buried(),
    })
}

/// What a session waits on by Claude Code's word: its `needs`, else its open question prompt.
fn prompted(s: &FleetSession, peek: &Peek) -> Option<String> {
    let nonblank = |t: &String| !t.trim().is_empty();
    s.info.needs.clone().filter(nonblank).or_else(|| {
        peek.question
            .as_ref()
            .and_then(|q| q.questions.first())
            .map(|q| q.question.clone())
            .filter(nonblank)
    })
}

/// What a finished session that stalled on a question asks at its end.
fn closes_on(s: &FleetSession, peek: &Peek, stall: StallKind) -> Option<String> {
    (stall == StallKind::Question)
        .then(|| stall::closing_question(s, peek))
        .flatten()
}

/// The questions of the session's open dialog (none for a question it only wrote).
fn dialog(peek: &Peek, stall: StallKind) -> &[pooltime_plugin::Question] {
    match &peek.question {
        Some(q) if stall != StallKind::BuriedAsk => &q.questions,
        _ => &[],
    }
}

/// The question as the owner reads it: the open dialog's own words where there is one (Claude
/// Code's one-line `needs` puts `answer: ` before them and the options after), else
/// [`own_question`]. Only for reading: the keyword screen goes by [`own_question`], options and
/// all.
pub(crate) fn shown_question(s: &FleetSession, peek: &Peek, stall: StallKind) -> Option<String> {
    let asked: Vec<&str> = dialog(peek, stall)
        .iter()
        .map(|q| q.question.trim())
        .filter(|q| !q.is_empty())
        .collect();
    let text = if asked.is_empty() {
        let own = match prompted(s, peek) {
            None => closes_on(s, peek, stall),
            Some(_) => None,
        };
        let own = own.or_else(|| own_question(s, peek, stall))?;
        match own.trim_start().strip_prefix("answer: ") {
            Some(q) => q.to_owned(),
            None => own,
        }
    } else {
        cut_bytes(&asked.join(" "), MAX_OPTION)
    };
    Some(guess::no_home_paths(&guess::plain(&text)))
}

/// What there is to look at for the stall ([`looks::find`]), and when its message was written:
/// what its dialog and its message link to and name; else, where the judge names something to
/// `look_first` at or the question speaks of something shown, what came before.
pub(crate) fn looks_of(
    s: &FleetSession,
    peek: &Peek,
    stall: StallKind,
    look_first: Option<&str>,
) -> (Vec<Look>, Option<u64>) {
    let cwd = &s.info.cwd;
    let message = stall::asking_message(Some(s), peek, stall);
    let (text, at) = message.unwrap_or_default();
    let asks = dialog(peek, stall);
    let options = |q: &'_ pooltime_plugin::Question| {
        let of = |o: &pooltime_plugin::QuestionOption| {
            [
                Some(o.label.clone()),
                o.description.clone(),
                o.preview.clone(),
            ]
        };
        q.options.iter().flat_map(of).flatten().collect::<Vec<_>>()
    };
    let asked = asks
        .iter()
        .flat_map(|q| std::iter::once(q.question.clone()).chain(options(q)));
    let asked: Vec<String> = asked.collect();
    let opened = (!asks.is_empty()).then(|| peek.question.as_ref()?.at);
    let put = opened.flatten().or(at);
    // Each by itself: code that one leaves open hides nothing in the next.
    let mut own: Vec<Look> = (asked.iter()).flat_map(|t| looks::looks(t, cwd)).collect();
    // What its agent found in the same words, files named by a path from its folder too.
    let there = |from: &'static str, when: Option<u64>| {
        let when = when.filter(|_| !peek.shown.is_empty());
        let of =
            move |x: &&pooltime_plugin::Shown| x.from == from && when.is_some() && x.at == when;
        peek.shown.iter().filter(of).map(looks::plain)
    };
    let add = |to: &mut Vec<Look>, mut found: Vec<Look>| {
        looks::as_found(to, &mut found, cwd, looks::repo_of(&s.info.project));
        to.extend(found);
    };
    add(&mut own, there("dialog", opened.flatten()).collect());
    looks::once(&mut own);
    let before = said_before(peek, cwd, at);
    let shown = if peek.shown.is_empty() {
        &before
    } else {
        &peek.shown
    };
    let mut linked = looks::looks(text, cwd);
    add(&mut linked, there("message", at).collect());
    // Issues of a tracker: named without an address only where there is something to look at.
    let ids = match asks {
        [] => near_question(text).to_owned(),
        _ => asked.join("\n"),
    };
    let ids = format!("{ids}\n{}", look_first.unwrap_or_default());
    let mut known = shown.clone();
    known.extend(linked.iter().map(|l| pooltime_plugin::Shown {
        target: l.target.clone(),
        from: "message".into(),
        ..Default::default()
    }));
    looks::trackers(&ids, &known, look_first, &mut own);
    let inside = if asks.is_empty() { 0 } else { own.len() };
    own.extend(linked);
    looks::once(&mut own);
    // Not what its options would do: that is about something else more often than not.
    let put_as: Vec<&str> = asks.iter().map(|q| q.question.as_str()).collect();
    let put_as = put_as.join("\n");
    let question = if asks.is_empty() {
        near_question(text)
    } else {
        &put_as
    };
    let what = look_first.map(str::to_owned);
    let what = what.or_else(|| looks::speaks_of(question));
    let meant = what.as_deref().map(|what| looks::Meant {
        what,
        question,
        inside,
        judged: look_first.is_some(),
    });
    let mut found = looks::find(own, shown, put, meant);
    looks::both_given(&mut found, shown);
    (found, at)
}

/// Add every issue and pull request an item names to its `looks`, those of a tracker where the owner
/// set its address (`trackers`): first those the owner reads of on
/// its card (`said`, the brief) and of the message that `asked`, then those of its dialog.
pub(crate) fn name_numbers<'a>(
    looks: &mut Vec<Look>,
    project: &str,
    (known, trackers): (&[u64], &[Tracker]),
    said: impl Iterator<Item = &'a str>,
    brief: Option<&'a ItemBrief>,
    asked: Option<&'a AskedOf>,
) {
    let mut all: Vec<&str> = said.collect();
    if let Some(b) = brief {
        all.extend(
            [&b.needs, &b.look_first]
                .into_iter()
                .flatten()
                .map(|s| s.as_str()),
        );
        all.extend(b.facts.iter().map(|f| f.text.as_str()));
        for p in &b.parts {
            all.push(&p.ask);
            all.extend(p.options.iter().map(String::as_str));
        }
        all.extend(b.todo.iter().map(|s| s.text.as_str()));
        for q in &b.dialog {
            all.push(&q.question);
            all.extend(q.why.as_deref());
            for o in &q.options {
                all.push(&o.label);
                all.extend(o.description.as_deref());
            }
        }
    }
    all.extend(asked.map(|a| a.text.as_str()));
    let repo = looks::repo_of(project);
    looks::numbers(&all.join("\n"), repo, known, looks);
    // The options apart: "Merge #12" there says of no other #12 that it is another project's.
    let mut dialog: Vec<&str> = Vec::new();
    for q in asked.iter().flat_map(|a| &a.dialog) {
        dialog.push(&q.question);
        for o in &q.options {
            dialog.push(&o.label);
            dialog.extend(o.description.as_deref());
            dialog.extend(o.preview.as_deref());
        }
    }
    looks::numbers(&dialog.join("\n"), repo, known, looks);
    all.extend(dialog);
    looks::at_trackers(&all.join("\n"), trackers, looks);
}

/// The issues and pull requests of its own repository that a session has or worked with.
pub(crate) fn known_numbers(s: &FleetSession, peek: Option<&Peek>) -> Vec<u64> {
    let repo = looks::repo_of(&s.info.project);
    let own = |r: &looks::Numbered| r.of.eq_ignore_ascii_case(repo);
    let prs = s
        .info
        .prs
        .iter()
        .filter_map(|p| looks::Numbered::at(&p.url));
    let used = peek.into_iter().flat_map(|p| &p.shown);
    let used = used.filter(|x| x.from == "used");
    let used = used.filter_map(|x| x.target.strip_prefix('#')?.parse().ok());
    prs.filter(own).map(|r| r.n).chain(used).collect()
}

/// Where `text` asks, with what stands right around that.
fn near_question(text: &str) -> &str {
    const BEFORE: usize = 700;
    const AFTER: usize = 200;
    let asks = stall::question_span(text).unwrap_or(text.len()..text.len());
    let start = text.floor_char_boundary(asks.start.saturating_sub(BEFORE));
    let end = text.ceil_char_boundary((asks.end + AFTER).min(text.len()));
    &text[start..end]
}

/// What an older agent sends of the messages before the one written `at`.
fn said_before(peek: &Peek, cwd: &str, at: Option<u64>) -> Vec<pooltime_plugin::Shown> {
    if !peek.shown.is_empty() || !stall::timed(peek) {
        return Vec::new();
    }
    let said = peek.said.iter().zip(&peek.said_ats);
    let said = said.filter(|(_, t)| **t != at);
    said.flat_map(|(text, t)| {
        let found = looks::looks(text, cwd).into_iter();
        found.map(|l| pooltime_plugin::Shown {
            label: l.label,
            target: l.target,
            at: *t,
            from: "message".into(),
            ..Default::default()
        })
    })
    .collect()
}

/// The most kept of a message that asks, and of each text in a dialog.
const MAX_ASKED: usize = 8 * 1024;
const MAX_OPTION: usize = 2 * 1024;
/// The most kept of a dialog's questions and of the options of one (Claude Code has 4 of each).
const MAX_QUESTIONS: usize = 8;
const MAX_OPTIONS: usize = 8;
/// The longest label, in characters, that is offered as an answer. It is sent as it is, so a
/// longer one is never cut: that dialog offers none.
const MAX_LABEL: usize = 200;

/// What the session asked, to keep with the item: the message the stall is about, and all the
/// owner would see in its dialog.
pub(crate) fn asked_of(s: &FleetSession, peek: &Peek, stall: StallKind) -> Option<AskedOf> {
    let home = |t: &str| looks::from_home(t, &s.info.cwd);
    let short = |t: &String| cut_bytes(&home(t), MAX_OPTION);
    let asks = dialog(peek, stall);
    let option = |o: &pooltime_plugin::QuestionOption| AskedOption {
        // A label is what an answer says: only ever cut, and then it says so.
        cut: o.label.len() > MAX_OPTION,
        label: cut_bytes(&o.label, MAX_OPTION),
        description: o.description.as_ref().map(short),
        preview: o.preview.as_ref().map(short),
    };
    let question = |q: &pooltime_plugin::Question| AskedQuestion {
        question: short(&q.question),
        header: q.header.as_ref().map(short),
        multi_select: q.multi_select,
        options: q.options.iter().take(MAX_OPTIONS).map(option).collect(),
        more: q.options.len().saturating_sub(MAX_OPTIONS),
    };
    let dialog: Vec<AskedQuestion> = asks.iter().take(MAX_QUESTIONS).map(question).collect();
    let more = asks.len().saturating_sub(MAX_QUESTIONS);
    let message = stall::asking_message(Some(s), peek, stall);
    let opened = peek.question.as_ref().and_then(|q| q.at);
    let at = opened
        .filter(|_| !dialog.is_empty())
        .or(message.and_then(|m| m.1));
    let again = match message.filter(|_| dialog.is_empty()) {
        Some((m, _)) => stall::asked_again(peek, m),
        None => stall::Again::default(),
    };
    let text = message.map_or(String::new(), |(m, _)| around_question(&home(m)));
    let quote = stall::question_span(&text).filter(|_| dialog.is_empty());
    let quote = quote.map(|q| text[q].to_owned());
    let earlier = again.earlier.into_iter();
    (!text.is_empty() || !dialog.is_empty()).then(|| AskedOf {
        at,
        text,
        dialog,
        more,
        quote,
        first_at: again.first_at,
        times: again.times,
        earlier: earlier
            .map(|(at, q)| SaidAt {
                at,
                text: cut_bytes(&home(&q), MAX_OPTION),
            })
            .collect(),
        folder: peek.folder.clone(),
        short: false,
    })
}

/// `text` whole up to [`MAX_ASKED`], else its end: from the question on, where that would cut it.
fn around_question(text: &str) -> String {
    if text.len() <= MAX_ASKED {
        return text.to_owned();
    }
    // A question longer than that by itself keeps its end.
    let asks = stall::question_span(text).map(|q| q.start.max(q.end.saturating_sub(MAX_ASKED)));
    let end = text.len() - MAX_ASKED;
    let mut from = asks.map_or(end, |q| q.min(end));
    while !text.is_char_boundary(from) {
        from += 1;
    }
    format!("…{}", cut_bytes(&text[from..], MAX_ASKED))
}

fn cut_bytes(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// The answers the open dialog offers, when it asks one thing and takes one of them.
fn dialog_answers(peek: &Peek, stall: StallKind) -> Vec<String> {
    match dialog(peek, stall) {
        [q] if !q.multi_select && whole_labels(q) => q
            .options
            .iter()
            .map(|o| guess::plain(&o.label))
            .filter(|l| !l.is_empty() && !hides(l))
            .take(9)
            .collect(),
        _ => Vec::new(),
    }
}

/// Whether part of `label` is masked. Sent as a message it would name nothing the session knows,
/// so it is none of the ready answers.
fn hides(label: &str) -> bool {
    label.contains(HIDDEN)
}

/// Whether every label of `q` can be offered as an answer, whole ([`MAX_LABEL`]).
fn whole_labels(q: &pooltime_plugin::Question) -> bool {
    let fits = |o: &pooltime_plugin::QuestionOption| o.label.chars().count() <= MAX_LABEL;
    q.options.len() <= MAX_OPTIONS && q.options.iter().all(fits)
}

/// A dialog that asks several things, as the brief's parts: none has a pick, and none is there
/// when one of them takes several answers.
fn dialog_parts(peek: &Peek, stall: StallKind) -> Vec<BriefPart> {
    let asked = dialog(peek, stall);
    if asked.len() < 2 || asked.iter().any(|q| q.multi_select || !whole_labels(q)) {
        return Vec::new();
    }
    let short = |t: &str| cut_bytes(t, MAX_OPTION);
    asked
        .iter()
        .take(MAX_QUESTIONS)
        .map(|q| {
            let labels = q.options.iter().map(|o| o.label.clone());
            let options: Vec<String> = labels.filter(|l| !hides(l)).collect();
            BriefPart {
                label: q.header.as_deref().map(short).unwrap_or_default(),
                ask: short(&q.question),
                left_out: q.options.len() - options.len(),
                options,
                ..BriefPart::default()
            }
        })
        .collect()
}

/// A verdict's texts as they are filed, shown and picked: no "(Recommended)" of Claude Code's,
/// no label of the assistant's, no home folder in the question, and no standing instruction for
/// the next decision: that is the owner's to give. Never what is decided on: `decide` and the
/// keyword screen read the verdict as the judge wrote it.
fn cleaned(v: &JudgeVerdict, detected: StallKind) -> JudgeVerdict {
    let mut v = v.clone();
    let always = v.ask_type.always_ask() || detected == StallKind::Permission;
    let clean = |t: &str| guess::one_time(&guess::plain(t));
    // What was, or would be, sent keeps every other character of it but the mark.
    v.reply = v.reply.as_deref().map(|t| {
        if always {
            clean(t)
        } else {
            guess::one_time(&guess::unmarked(t))
        }
    });
    v.reply = v.reply.filter(|t| !t.is_empty());
    let recommended = v.brief.recommend_reply.as_deref().map(clean);
    v.brief.recommend_reply = recommended.filter(|t| !t.is_empty() && !hides(t));
    for t in &mut v.suggested_answers {
        *t = clean(t);
    }
    v.suggested_answers.retain(|t| !t.is_empty() && !hides(t));
    for p in &mut v.brief.parts {
        // One left empty is dropped when the brief is tidied; the pick's place stays right.
        for o in &mut p.options {
            *o = clean(o);
        }
    }
    v.owner_question = v
        .owner_question
        .as_deref()
        .map(|q| guess::no_home_paths(&guess::plain(q)))
        .filter(|q| !q.trim().is_empty());
    v
}

/// Take what `b` says of a rule nobody found out of its reasons: after the tidying, which reads all
/// that was said.
fn without_unfound(b: &mut ItemBrief, unfound: &Unfound) {
    let whys = b.dialog.iter_mut().map(|q| &mut q.why);
    for why in whys.chain([&mut b.recommend_why]) {
        let told = why.take().map(|w| unfound.told(&w));
        *why = told.filter(|w| !w.is_empty());
    }
}

/// Whether Claude Code's hook waits beside the dialog of the session `s` that has the fingerprint
/// `fp`.
pub(crate) fn one_dialog_waits(s: &FleetSession, fp: &str) -> bool {
    let id = s.info.dialog_hook.as_deref();
    id.is_some_and(|id| stall::dialog_of(&s.info.session_id, id) == fp)
}

/// Whether two texts are the same but for their spacing.
fn same_words(a: &str, b: &str) -> bool {
    a.split_whitespace().eq(b.split_whitespace())
}

/// The agent refused a reply: another dialog was open there ([`Command::Reply`]'s `dialog`).
pub(crate) fn moved_on(r: &CommandResult) -> bool {
    !r.ok && r.error.as_deref().is_some_and(|e| e.contains(MOVED_ON))
}

/// The agent has the reply and could not wake its session: it goes when that next starts. (`ok`
/// all the same for a reply with an id.)
pub(crate) fn is_queued(r: &CommandResult) -> bool {
    r.error.as_deref().is_some_and(|e| e.contains(REPLY_QUEUED))
}

/// Nobody knows whether the session has the reply.
pub(crate) fn unsure(r: &CommandResult) -> bool {
    use crate::fleet::claude::reply::REPLY_UNSURE;
    !r.ok
        && (r.error.as_deref()).is_some_and(|e| e.contains(REPLY_UNSURE) || e.contains(INTERRUPTED))
}

/// Files a job's outcome as items and activity, in the session's own profile.
struct Recorder<'a> {
    state: &'a Arc<FleetState>,
    a: &'a Arc<Assistant>,
    job: &'a Job,
    stall: StallKind,
    fp: String,
    /// The fingerprint of all it said ([`stall::fingerprint`]): nothing is sent once that changed,
    /// though the question is the same.
    exact: String,
    /// Where the session stands ([`stall::place`]).
    place: String,
    /// It is a question in the session's text, with no dialog open that asks it.
    in_text: bool,
    /// An answer to it was cut short on its way ([`sending_mark`]): no other is sent.
    cut_short: bool,
    /// The questions that wait beside a dialog about something else: in its text, and one its session
    /// was asked for something about.
    beside: Vec<String>,
    /// The question in its text that its dialog asks too.
    joined: Option<String>,
    /// What it asked, as the owner reads it.
    asked: Option<AskedOf>,
    /// The session's own question, for the keyword screen.
    own: Option<String>,
    /// The same as the owner reads it ([`shown_question`]).
    shown: Option<String>,
    /// What the session's open dialog offers: its answers, or its questions when several.
    answers: Vec<String>,
    parts: Vec<BriefPart>,
    /// What the message it is about links to, and when that was written ([`looks_of`]).
    looks: Vec<Look>,
    /// What that was found in.
    peek: Option<&'a Peek>,
    question_at: Option<u64>,
    /// The judge was shown the owner's past answers: its verdict may lean on them, so it is
    /// never acted on at a level that sends.
    examples: bool,
    /// Some of those are answers in the owner's own words, not guesses they agreed with: only
    /// then does "habit" rest on anything.
    own_words: bool,
    /// Whether the session can be asked for what the owner needs: a message would answer nothing
    /// ([`stall::takes_a_message`]) and it was not asked since the owner last wrote there.
    askable: Askable,
    /// When the owner last wrote in the session, as the job began (Unix ms).
    wrote: Option<u64>,
    /// When the job began (Unix ms).
    started: u64,
}

/// An item's parts that differ by outcome.
struct Draft {
    kind: ItemKind,
    level: Level,
    care: Care,
    question: Option<String>,
    steps: Vec<String>,
    suggested_answers: Vec<String>,
    reply: Option<String>,
    reason: String,
    precedent: Option<String>,
    confidence: Option<Confidence>,
    always_ask: bool,
    decision_key: Option<String>,
    /// A would-reply: whether `safe` would have sent it too.
    safe_would_send: Option<bool>,
    /// The judge's brief for the owner, tidied.
    brief: Option<ItemBrief>,
    ask: Option<SessionAsk>,
    unread: Option<Unread>,
    /// How the assistant answered each question, where it did.
    answers: Vec<DialogAnswer>,
}

/// How a verdict is filed.
#[derive(Clone)]
struct Filed {
    kind: ItemKind,
    level: Level,
    care: Care,
    reason: String,
    /// The words that go with it: sent, would have been sent, or held.
    reply: Option<String>,
    /// Held although the reply was let through: it may have gone, or could not.
    tried: bool,
    /// A would-reply: whether `safe` would have sent it too.
    safe_would_send: Option<bool>,
    /// The session is being asked for what is missing, from this moment.
    asked_at: Option<u64>,
    /// The rule the verdict leans on that code did not find.
    unfound: Unfound,
}

/// An item as it was stored.
struct Stored {
    id: i64,
    /// An ask that was made for its question before, which it carries on.
    asked_before: bool,
}

impl Filed {
    fn new(kind: ItemKind, level: Level, care: Care, reason: String) -> Filed {
        Filed {
            kind,
            level,
            care,
            reason,
            reply: None,
            tried: false,
            safe_would_send: None,
            asked_at: None,
            unfound: Unfound::default(),
        }
    }

    /// Held although `text` was let through.
    fn tried(level: Level, care: Care, why: &str, text: String) -> Filed {
        Filed {
            reply: Some(text),
            tried: true,
            ..Filed::new(ItemKind::Held, level, care, why.to_owned())
        }
    }
}

impl Recorder<'_> {
    fn plain(&self, level: Level, care: Care, reason: &str) -> Draft {
        Draft {
            kind: ItemKind::Held,
            level,
            care,
            question: self.shown.clone(),
            steps: Vec::new(),
            suggested_answers: self.answers.clone(),
            reply: None,
            reason: reason.to_string(),
            precedent: None,
            confidence: None,
            always_ask: self.stall == StallKind::Permission,
            decision_key: None,
            safe_would_send: None,
            brief: self.brief_of(ItemBrief::default(), true, None, &[], None),
            ask: None,
            unread: None,
            answers: Vec::new(),
        }
    }

    /// `brief` tidied for an item of this stall that is held (`held`) or not, by the verdict `v`
    /// it came with (none: nothing judged); the questions of its own dialog stand in for parts
    /// the judge didn't write.
    fn brief_of(
        &self,
        mut brief: ItemBrief,
        held: bool,
        v: Option<&JudgeVerdict>,
        suggested: &[String],
        reply: Option<&str>,
    ) -> Option<ItemBrief> {
        if brief.parts.is_empty() {
            brief.parts.clone_from(&self.parts);
        }
        let raw = brief.clone();
        let judges = v.and_then(|v| v.owner_question.as_deref());
        let asked: Vec<&str> = [self.shown.as_deref(), judges]
            .into_iter()
            .flatten()
            .collect();
        let mut tidied = brief.tidy(&BriefOf {
            held,
            suggested,
            asked: &asked,
            ask_type: v.map_or(AskType::None, |v| v.ask_type),
            stall: self.stall,
            reply,
            reason: v.map_or("", |v| v.reason.as_str()),
            reversible: v.is_none_or(|v| v.reversible),
            cited: v.is_some_and(super::grounds::theirs),
        });
        let message = self
            .peek
            .and_then(|p| stall::asking_message(Some(&self.job.session), p, self.stall));
        let dialog = dialogs::made(&dialogs::Of {
            stall: self.stall,
            asked: self.asked.as_ref(),
            message: message.map_or("", |m| m.0),
            judged: v.map(|v| (v, &raw)),
            tidied: tidied.as_ref(),
        });
        if !dialog.is_empty() {
            let b = tidied.get_or_insert_default();
            // The owner reads the message right above it.
            let said = self.asked.as_ref().map_or("", |a| a.text.as_str());
            b.facts.retain(|f| !decision::says(said, &f.text));
            b.dialog = dialog;
            if held {
                decision::agree(b);
            }
        }
        tidied
    }

    /// `watch` (or lowered to it): listed with the session's own question, nothing judged.
    async fn listed(&self, level: Level, care: Care) {
        self.record(self.plain(level, care, "listed for you")).await;
    }

    /// Whether this stall was judged before at `level`, where nothing is sent, and is still open.
    /// It then stays as it was and counts as seen.
    async fn stands(&self, level: Level) -> bool {
        let (sid, fp, now) = (self.job.sid().to_string(), self.fp.clone(), now_ms());
        db(self.a, move |st| {
            let open = st.open_items_for_session(&sid)?;
            let stands = open.iter().any(|i| judged_before(i, &fp, level));
            if stands {
                st.mark_seen(&fp, now)?;
            }
            Ok(stands)
        })
        .await
        .unwrap_or(false)
    }

    /// The suggestion of the owner's own (a rule, a past answer) that this stall's open item has
    /// is not lost to a run that found none: the item stays, with what is going on from `new`.
    /// Whether it did. Never where that run, of verdict `v`, is `stricter`. `owes`: what the
    /// session still owes the owner, by `v`.
    async fn keeps_grounded(
        &self,
        level: Level,
        v: &JudgeVerdict,
        new: &ItemBrief,
        owes: Option<&SessionAsk>,
        held: (&str, Confidence),
    ) -> bool {
        !self.stricter(v)
            && !new.suggests_grounded()
            && self.rebrief(level, new, owes, held, true).await
    }

    /// Whether `v` leaves no room for an answer given before it: it is always the owner's, can't
    /// be undone, or has something to look at first.
    fn stricter(&self, v: &JudgeVerdict) -> bool {
        let look = v.brief.look_first.as_deref();
        v.ask_type.always_ask()
            || self.stall == StallKind::Permission
            || !v.reversible
            || look.is_some_and(|l| !l.trim().is_empty())
    }

    /// Put `new` in this stall's item as judged before ([`judged_before`]: only where nothing is
    /// sent), for a look that is no `stricter`. One with a grounded suggestion keeps it and only
    /// gets what is going on; `only`: no other is touched. What the session owes is `owes`, where
    /// that names something. `held`: why that look holds or leaves it, and how sure it was.
    async fn rebrief(
        &self,
        level: Level,
        new: &ItemBrief,
        owes: Option<&SessionAsk>,
        held: (&str, Confidence),
        only: bool,
    ) -> bool {
        let (sid, fp, now) = (self.job.sid().to_string(), self.fp.clone(), now_ms());
        let (new, owes) = (new.clone(), owes.cloned());
        let (why, sure) = (held.0.to_owned(), held.1);
        let kept = db(self.a, move |st| {
            let open = st.open_items_for_session(&sid)?;
            let old = open
                .into_iter()
                .find(|i| judged_before(i, &fp, level) && i.text_stored);
            let Some(old) = old else {
                return Ok(false);
            };
            let owes = owes.filter(|_| !old.to_check);
            let id = old.id;
            let brief = match old.brief.filter(ItemBrief::suggests_grounded) {
                Some(mut b) => {
                    b.told_by(new);
                    b
                }
                None if only => return Ok(false),
                None => new,
            };
            let kept = st.set_brief(id, &brief, owes.as_ref(), (&why, sure))?;
            if kept {
                st.mark_seen(&fp, now)?;
            }
            Ok(kept)
        })
        .await
        .unwrap_or(false);
        if kept {
            self.a.changed();
            self.state.bump();
        }
        kept
    }

    /// What the stall's newest item says of why it is not read.
    async fn unread_before(&self) -> Option<Unread> {
        let (sid, fp) = (self.job.sid().to_string(), self.fp.clone());
        let item = db(self.a, move |st| st.item_for(&sid, &fp)).await;
        item.ok().flatten()?.unread
    }

    /// Listed for the owner without a verdict, once per stall, with why; marked seen only when it
    /// is `unread` for good. Once means once: one the owner dismissed is not filed (nor pushed)
    /// again when it is tried again, and one that was read before stays as it was while the budget
    /// or its machine is away.
    async fn unread(&self, unread: Unread, job: &Job) {
        let (sid, fp, now) = (job.sid().to_string(), self.fp.clone(), now_ms());
        let reason = format!("couldn't judge: {}", unread.why.words());
        let (mut said, why) = (unread.clone(), reason.clone());
        let filed = db(self.a, move |st| {
            let old = st.item_for(&sid, &fp)?;
            // One judged at a lower level that this read was to raise is filed anew, as unread.
            let raised =
                |i: &Item| said.failures > 0 && i.resolution.is_none() && i.confidence.is_some();
            let Some(old) = old.filter(|i| !raised(i)) else {
                return Ok(None);
            };
            if said.last {
                st.mark_seen(&fp, now)?;
            }
            // A failure stays one while the budget or the machine is away.
            let before = old.unread.as_ref().map_or(0, |u| u.failures);
            said.failures = said.failures.max(before);
            let open = old.resolution.is_none() && old.confidence.is_none();
            let news = open && st.set_unread(old.id, &said, &why)?;
            Ok(Some((old.id, news)))
        })
        .await;
        match filed {
            Ok(Some((id, news))) => {
                if news {
                    self.a.set_reason(id, &reason);
                    self.a.changed();
                    self.state.bump();
                }
            }
            Ok(None) => {
                let settles = unread.last;
                let draft = Draft {
                    unread: Some(unread),
                    ..self.plain(job.level, job.care, &reason)
                };
                self.file(draft, settles).await;
            }
            Err(e) => tracing::warn!(error = %e, "assistant: item not updated"),
        }
    }

    /// File what the verdict `raw` came to.
    async fn judged(&self, raw: &JudgeVerdict, f: Filed) -> Option<Stored> {
        let Filed {
            kind,
            level,
            care,
            reason,
            reply,
            tried,
            safe_would_send,
            asked_at,
            unfound,
        } = f;
        let v = &cleaned(raw, self.stall);
        let reply = reply.and(v.reply.clone());
        let held = matches!(kind, ItemKind::Held | ItemKind::WouldHold);
        // The dialog's own answers, where the judge gave none and nothing to say either.
        let mut suggested = v.suggested_answers.clone();
        if held && suggested.is_empty() && v.brief.parts.is_empty() {
            suggested.clone_from(&self.answers);
        }
        let mut judged = v.brief.clone();
        // It was to reply, and is held all the same: its words are what it would say.
        let own = reply.clone().filter(|_| v.verdict == Verdict::Reply);
        if held && judged.parts.is_empty() && judged.recommend_reply.is_none() {
            let none = judged.recommend_action.as_deref();
            if own.is_some() && matches!(none, None | Some("reply" | ItemBrief::GUESS)) {
                judged.recommend_action = Some("reply".into());
                judged.recommend_reply.clone_from(&own);
                if v.rule_cited {
                    judged.recommend_basis = Some("rule".into());
                }
            }
        }
        if held && !self.own_words {
            // Nothing they said themselves was shown to it: that is no habit of theirs.
            let bases = judged.parts.iter_mut().map(|p| &mut p.basis);
            let picks = judged.dialog.iter_mut().map(|q| &mut q.rests);
            for basis in bases.chain(picks).chain([&mut judged.recommend_basis]) {
                if basis
                    .as_deref()
                    .is_some_and(|b| b.trim().eq_ignore_ascii_case("habit"))
                {
                    *basis = Some("guess".into());
                }
            }
        }
        let mut brief = self.brief_of(judged, held, Some(v), &suggested, own.as_deref());
        if let Some(b) = &mut brief {
            without_unfound(b, &unfound);
        }
        let owes = held.then(|| self.owes(v, asked_at)).flatten();
        if let Some(b) = brief.as_mut().filter(|_| kind == ItemKind::WouldReply) {
            // A would-reply recommends the reply it would have sent, word for word: the one
            // that passed the screen.
            b.recommend_reply.clone_from(&reply);
        }
        let answers = match (&mut brief, &reply) {
            (Some(b), Some(r)) if !held => dialogs::said(b, v, r, kind != ItemKind::WouldReply),
            _ => Vec::new(),
        };
        if let Some(b) = &brief {
            // Nothing that was sent comes here: an item where replies go out never stands. One that
            // would have been has its grounds, found by code: better than what the item had.
            let proven = kind == ItemKind::WouldReply;
            let held = (reason.as_str(), v.confidence);
            if !proven && self.keeps_grounded(level, v, b, owes.as_ref(), held).await {
                return None;
            }
        }
        // Filed as the assistant's reply only when it is one: sent, let through, or held with
        // something of the owner's under it. A guess is the brief's alone, or nowhere.
        let reply = reply.filter(|r| {
            let backed = brief.as_ref().is_some_and(|b| {
                b.recommend_action.as_deref() == Some("reply")
                    && ItemBrief::grounded(b.recommend_basis.as_deref())
                    && b.recommend_reply
                        .as_deref()
                        .is_some_and(|w| same_words(w, r))
            });
            !held || tried || backed
        });
        let question = v.owner_question.clone().or_else(|| self.shown.clone());
        self.record(Draft {
            kind,
            question: question.or_else(|| self.loose_ask(v)),
            steps: v.steps.clone(),
            suggested_answers: suggested,
            reason,
            precedent: v.precedent.clone(),
            confidence: Some(v.confidence),
            always_ask: v.ask_type.always_ask() || self.stall == StallKind::Permission,
            decision_key: Some(v.decision_key.clone()),
            safe_would_send,
            brief,
            reply,
            answers,
            ask: owes,
            ..self.plain(level, care, "")
        })
        .await
    }

    /// What the session owes the owner before they decide, by `v`; `asked_at`: it is being asked
    /// for it from then.
    fn owes(&self, v: &JudgeVerdict, asked_at: Option<u64>) -> Option<SessionAsk> {
        let owed = SessionAsk::owed(v.missing.clone(), self.askable);
        let asked = |at| SessionAsk {
            state: AskState::Waiting,
            at: Some(at),
            ..owed.clone()
        };
        (!v.missing.is_empty()).then(|| asked_at.map_or(owed.clone(), asked))
    }

    /// What this stall's open item says the session owes: that stands as long as the question
    /// does, also for a look that sees nothing missing.
    async fn still_missing(&self) -> anyhow::Result<Vec<ask::Missing>> {
        let (sid, fp) = (self.job.sid().to_string(), self.fp.clone());
        db(self.a, move |st| {
            let open = st.open_items_for_session(&sid)?.into_iter();
            let mut same = open.filter(|i| about_a_stall(i.kind) && i.fingerprint == fp);
            let mut missing = same.find_map(|i| i.ask).map_or(Vec::new(), |a| a.missing);
            // These two are looked for anew each time.
            missing.retain(|m| m.judged());
            Ok(missing)
        })
        .await
    }

    /// What loose ends still ask the owner, when the judge wrote it anywhere but in
    /// `owner_question`: they then need the owner, and are not only to check.
    fn loose_ask(&self, v: &JudgeVerdict) -> Option<String> {
        if self.stall != StallKind::LooseEnds {
            return None;
        }
        let ask = [v.brief.needs.as_deref(), Some(v.reason.as_str())]
            .into_iter()
            .flatten()
            .find_map(stall::still_asks)?;
        Some(guess::no_home_paths(&ask))
    }

    /// Resolve the level again and decide at it. Anything but a send is filed here: listed at
    /// `watch`, held or would-reply as `decide` says; or dropped at `off`, when the owner has
    /// the session (driving) or when the store cannot say. A dropped stall is not marked seen,
    /// so it surfaces again later.
    async fn decide_now(&self, v: &JudgeVerdict) -> Decided {
        let Some((level, care)) = current(self.state, self.a, self.job).await else {
            return Decided::Done(End::Settled);
        };
        if level == Level::Off {
            return Decided::Done(End::Settled);
        }
        if !level.judges() {
            self.listed(level, care).await;
            return Decided::Done(End::Settled);
        }
        // Raised to a level that sends while a judge shown the owner's past answers ran: judged
        // again, without them, before anything is sent or filed.
        if self.examples && level.sends() {
            tracing::info!(
                session = self.job.sid(),
                "assistant: level now sends; judging again without past answers"
            );
            return Decided::Done(End::Again);
        }
        // High only as far as code found what it rests on, as the rules and sends are now.
        let (a, job) = (
            self.a.clone(),
            (self.job.policy.clone(), self.job.session.clone()),
        );
        let raw = v.clone();
        let earned = tokio::task::spawn_blocking(move || a.earned(&job.0, &job.1, &raw)).await;
        let Ok((mut earned, proof)) = earned else {
            return Decided::Done(End::Retry(RETRY));
        };
        let unfound = Unfound::of(v, proof);
        // What an earlier look found missing holds it, but only the owner asks for that.
        let named = !earned.missing.is_empty();
        if !named {
            let Ok(missing) = self.still_missing().await else {
                return Decided::Done(End::Retry(RETRY));
            };
            earned.missing = missing;
        }
        if self.closes_unasked(&earned) && earned.verdict == Verdict::Reply {
            // Its last words were read as a question by code alone: nothing is answered.
            earned.verdict = Verdict::Hold;
        }
        if self.signs_off(&earned) {
            // The session's dialog, and no permission prompt; but as much the owner's to answer.
            earned.verdict = Verdict::Hold;
            if earned.stall == StallKind::Permission {
                earned.stall = self.stall;
            }
        }
        let v = &earned;
        let why = unfound.told(&v.reason);
        let own = self.own.as_deref();
        let (action, kind) = act::decide(v, level, care, own, proof);
        let filed = |reason: String| Filed {
            unfound: unfound.clone(),
            ..Filed::new(kind, level, care, reason)
        };
        match action {
            // What they said since this look began, it may not have seen.
            Action::Send { .. } if self.answered_meanwhile() => {
                return Decided::Done(self.moved_on().await);
            }
            Action::Send { .. }
                if self.job.behind.is_some() || self.cut_short || self.just_answered() =>
            {
                let because = match self.job.behind {
                    Some(_) => "a dialog is open there",
                    None if self.cut_short => "an answer may have gone out before a restart",
                    None => "you just answered there",
                };
                let filed = Filed {
                    kind: ItemKind::Held,
                    reply: v.reply.clone(),
                    ..filed(format!("{because}: {why}"))
                };
                self.judged(v, filed).await;
            }
            Action::Send { text } => {
                return Decided::Send(Box::new(ToSend {
                    level,
                    care,
                    kind,
                    text,
                    unfound: unfound.clone(),
                    verdict: earned,
                }));
            }
            Action::Hold { reason } => {
                let filed = filed(format!("{reason}: {why}"));
                let reply = v.reply.clone();
                let filed = Filed { reply, ..filed };
                if named {
                    if let Some(end) = self.ask_first(v, &filed).await {
                        return Decided::Done(end);
                    }
                }
                self.judged(v, filed).await;
            }
            Action::Nothing if kind == ItemKind::WouldReply => {
                let filed = Filed {
                    reply: v.reply.clone(),
                    safe_would_send: Some(act::safe_would_send(v, care, own, proof)),
                    ..filed(why)
                };
                self.judged(v, filed).await;
            }
            Action::Nothing if self.stricter(v) && self.stands(level).await => {
                // The item stays, but not as it was: the new look is stricter, and is filed whole.
                let filed = Filed {
                    kind: ItemKind::WouldHold,
                    reply: v.reply.clone(),
                    ..filed(why)
                };
                self.judged(v, filed).await;
            }
            Action::Nothing => {
                // Looked at again after a raise: the item stays (what it is about is still
                // there), at the new level and with why it is left, so the look shows.
                self.relevel(level, &why, self.loose_ask(v)).await;
                // One listed only until it was read needs nobody, now that it was.
                let fp = self.fp.clone();
                self.close_where(move |i| i.fingerprint == fp && i.unread.is_some())
                    .await;
                // And says what is going on now, not what the look before said.
                let suggested = &v.suggested_answers;
                let brief = self.brief_of(v.brief.clone(), true, Some(v), suggested, None);
                if let Some(mut b) = brief.filter(|b| !b.unread()) {
                    without_unfound(&mut b, &unfound);
                    let (owes, held) = (self.owes(v, None), (why.as_str(), v.confidence));
                    self.rebrief(level, &b, owes.as_ref(), held, false).await;
                }
                self.note("left", format!("Nothing to do: {why}"), true)
                    .await;
            }
        }
        Decided::Done(End::Settled)
    }

    /// The owner wrote there from a view since this look began.
    fn answered_meanwhile(&self) -> bool {
        let at = self.a.owner_replied_at(self.job.sid());
        at.is_some_and(|at| at >= self.started)
    }

    /// The owner wrote there from a view so lately that nothing is sent to it.
    fn just_answered(&self) -> bool {
        let at = self.a.owner_replied_at(self.job.sid());
        !self.a.owner_quiet(None, at, now_ms())
    }

    /// The third move, for a stall held for the owner as `f`: ask the session for what they need
    /// before they decide, with the fixed text of [`ask::message`]. Only at a level that sends,
    /// and never where the message could count as an answer, a second time for the question, or
    /// in a session the owner has open, drives or just wrote in. The item is filed first, as
    /// waiting for that, so nothing sends it twice and the owner sees it meanwhile; their phone
    /// hears of it when the session has answered. `None`: not asked, and nothing filed.
    async fn ask_first(&self, v: &JudgeVerdict, f: &Filed) -> Option<End> {
        let text = ask::message(&v.missing)?;
        let may = f.level.sends() && self.askable == Askable::Yes && !self.cut_short;
        if !may || !self.asks_owner(v) {
            return None;
        }
        if self.just_answered() && !self.answered_meanwhile() {
            return None;
        }
        let sid = self.job.sid();
        let sessions = self.state.snapshot().sessions;
        let fresh = sessions
            .into_iter()
            .find(|s| s.info.session_id == sid && s.info.automated.is_none());
        let Some(s) = fresh else {
            return Some(self.moved_on().await);
        };
        let p = peek(self.state, self.job).await?;
        if !self.unchanged(&s, &p) {
            return Some(self.moved_on().await);
        }
        if p.attached || !stall::takes_a_message(&s, &p, self.stall) {
            return None;
        }
        // Read again last, as before a reply: the owner may have taken it or lowered the level.
        match current(self.state, self.a, self.job).await {
            None => return Some(End::Settled),
            Some((level, _)) if !level.sends() => return Some(End::Again),
            Some(_) => {}
        }
        let wrote = self.a.owner_replied_at(sid);
        if wrote.is_some_and(|at| at >= self.started) {
            return Some(self.moved_on().await);
        }
        let at = now_ms();
        let filed = Filed {
            asked_at: Some(at),
            ..f.clone()
        };
        let Some(Stored { id, asked_before }) = self.judged(v, filed).await else {
            return Some(End::Retry(RETRY));
        };
        if asked_before {
            // The owner had it asked meanwhile.
            return Some(End::Retry(ASK_LOOK));
        }
        let command = Command::Reply {
            session_id: sid.to_string(),
            text,
            images: Vec::new(),
            dialog: stall::expects(&s, &p),
            send_id: None,
            tried_ms_ago: None,
        };
        let wait = self.state.settings.command_wait;
        let sent = self.state.call(self.job.machine(), command, wait).await;
        // One that timed out may have arrived: it is not sent again.
        // Nor one that waits for the session to start.
        let there = matches!(&sent, Ok(r) if r.ok || is_queued(r));
        if there || matches!(&sent, Err(CallError::Timeout)) {
            self.a.note_sent(sid, now_ms());
            tracing::info!(session = sid, item = id, missing = ?v.missing, "assistant: asked");
            let said = format!("Asked the session for {}", ask::listed(&v.missing));
            self.log("asked", said, Some(id)).await;
            return Some(End::Retry(ASK_LOOK));
        }
        tracing::warn!(session = sid, item = id, "assistant: could not ask");
        let of = sid.to_string();
        if let Err(e) = db(self.a, move |st| st.take_back_ask(&of, at)).await {
            tracing::warn!(error = %e, "assistant: item not updated");
        }
        self.a.changed();
        self.state.bump();
        if matches!(&sent, Ok(r) if moved_on(r)) {
            return Some(End::Again);
        }
        push_once(self.state, self.a, &s, &self.fp).await;
        Some(End::Settled)
    }

    /// Whether what stopped the session asks the owner something: loose ends may ask nothing.
    fn asks_owner(&self, v: &JudgeVerdict) -> bool {
        let said = |q: &Option<String>| q.as_deref().is_some_and(|q| !q.trim().is_empty());
        if self.closes_unasked(v) {
            return false;
        }
        self.stall != StallKind::LooseEnds
            || said(&v.owner_question)
            || said(&self.shown)
            || self.loose_ask(v).is_some()
    }

    /// A finished session's last words were taken for a question, and the judge names none in them.
    fn closes_unasked(&self, v: &JudgeVerdict) -> bool {
        let named = v.owner_question.as_deref().unwrap_or_default();
        self.stall == StallKind::Question
            && self.job.session.info.state == SessionState::Done
            && named.trim().is_empty()
    }

    /// Whether the session's open dialog asks to approve something, by its words or the judge's. By
    /// Claude Code's word for it, too: its transcript may not have the dialog, or not be read.
    fn signs_off(&self, v: &JudgeVerdict) -> bool {
        let needs = self.job.session.info.needs.as_deref().unwrap_or_default();
        self.stall != StallKind::Permission
            && (stall::is_dialog(needs)
                || self.peek.is_some_and(|p| stall::open_dialog(p).is_some()))
            && (v.stall == StallKind::Permission || stall::speaks_of_approval(needs))
    }

    /// Whether the session can be asked for something as the answer to its open dialog, in words that
    /// say they are none: the hook takes them, and it asks one thing. Only when the owner has it
    /// asked; the assistant never does that by itself.
    fn asks_in_dialog(&self) -> bool {
        self.askable == Askable::No(Some(Refusal::Dialog))
            && self.job.behind.is_none()
            && one_dialog_waits(&self.job.session, &self.fp)
            && self
                .asked
                .as_ref()
                .is_some_and(|a| a.dialog.len() == 1 && a.more == 0)
    }

    /// Whether the session `s` still stands as it was judged, in every word but for a buried ask,
    /// which it talks on from until a dialog or permission prompt opens.
    fn unchanged(&self, s: &FleetSession, p: &Peek) -> bool {
        stall::fingerprint_for(s, p, self.stall) == self.fp
            && match self.stall {
                StallKind::BuriedAsk => !stall::prompt_open(s, p),
                _ => stall::fingerprint(s, p) == self.exact,
            }
    }

    /// The session's open item that it was asked for something about.
    async fn asked(&self) -> Option<Item> {
        let sid = self.job.sid().to_string();
        let open = db(self.a, move |st| st.open_items_for_session(&sid)).await;
        let mut open = open.ok()?.into_iter();
        open.find(|i| about_a_stall(i.kind) && i.asked_at().is_some())
    }

    /// Drop the reply: the session or the owner moved on. Looked at again on the next pass.
    async fn moved_on(&self) -> End {
        tracing::info!(
            session = self.job.sid(),
            "assistant: moved on before sending; dropped"
        );
        self.note(
            "moved_on",
            "Dropped my reply: the owner or session moved on".into(),
            false,
        )
        .await;
        End::Again
    }

    /// Send the reply, but only to the stall that was judged and only while it may still go.
    /// The session is peeked again and its fingerprint must not have changed; the owner must not
    /// have replied from a view since the job began (`started`); and right before sending, the
    /// level, care and driving flag are read again and `decide` is run again at them.
    async fn send(&self, to: ToSend, started: u64) -> End {
        let ToSend {
            level,
            care,
            text,
            verdict,
            unfound,
            ..
        } = to;
        let v = &verdict;
        let tried = |level, care, why, text| Filed {
            unfound: unfound.clone(),
            ..Filed::tried(level, care, why, text)
        };
        let sid = self.job.sid();
        let fresh = self
            .state
            .snapshot()
            .sessions
            .into_iter()
            .find(|s| s.info.session_id == sid && s.info.automated.is_none());
        // Whether it is, and the dialog that is open there.
        let same = match fresh {
            None => Some((false, None)),
            Some(s) => peek(self.state, self.job)
                .await
                .map(|p| (self.unchanged(&s, &p), stall::expects(&s, &p))),
        };
        let dialog = match same {
            Some((true, dialog)) => dialog,
            Some((false, _)) => return self.moved_on().await,
            None => {
                let why = "couldn't check the session before sending";
                self.judged(v, tried(level, care, why, text)).await;
                return End::Settled;
            }
        };
        // Before that is decided again: held for being so late is not what they need.
        if self.answered_meanwhile() {
            return self.moved_on().await;
        }
        let (level, care, kind, text) = match self.decide_now(v).await {
            Decided::Send(to) => (to.level, to.care, to.kind, to.text),
            Decided::Done(end) => return end,
        };
        // Last, right before sending: an owner reply from a view since the job began, even one
        // made while the level was read again, wins.
        if self.a.owner_replied_at(sid).is_some_and(|at| at >= started) {
            return self.moved_on().await;
        }
        // Marked before it goes, so a restart can never send it twice.
        let fp = self.fp.clone();
        let marked = db(self.a, move |st| {
            st.mark_seen(&sending_mark(&fp), now_ms())?;
            st.mark_seen(&fp, now_ms())
        });
        if let Err(e) = marked.await {
            tracing::warn!(error = %e, "assistant: fingerprint store failed; not sent");
            return End::Retry(RETRY);
        }
        let (of, fp, said, at) = (sid.to_string(), self.fp.clone(), text.clone(), now_ms());
        if let Err(e) = db(self.a, move |st| st.note_answer(&of, &fp, &said, at)).await {
            tracing::warn!(error = %e, "assistant: answer not noted");
        }
        let command = Command::Reply {
            session_id: sid.to_string(),
            text: text.clone(),
            images: Vec::new(),
            dialog,
            send_id: None,
            tried_ms_ago: None,
        };
        let sent = self
            .state
            .call(
                self.job.machine(),
                command,
                self.state.settings.command_wait,
            )
            .await;
        if matches!(&sent, Ok(r) if moved_on(r)) {
            // Refused there, and so not sent: what is open now is looked at anew.
            let (of, fp) = (sid.to_string(), self.fp.clone());
            let forgot = db(self.a, move |st| {
                st.forget_answer(&of, &fp, at)?;
                st.forget_seen(&fp)?;
                st.forget_seen(&sending_mark(&fp))
            });
            if let Err(e) = forgot.await {
                tracing::warn!(error = %e, "assistant: fingerprint store failed");
            }
            return self.moved_on().await;
        }
        let failed = match &sent {
            Ok(r) if r.ok => None,
            Ok(r) if is_queued(r) => Some("the reply waits there until the session starts"),
            Ok(r) if unsure(r) => Some("the reply may not have been delivered"),
            Err(CallError::Timeout) => Some("the reply may not have been delivered"),
            _ => Some("couldn't send the reply"),
        };
        if failed.is_some()
            && !matches!(&sent, Ok(r) if is_queued(r) || unsure(r))
            && !matches!(&sent, Err(CallError::Timeout))
        {
            let (of, fp) = (sid.to_string(), self.fp.clone());
            if let Err(e) = db(self.a, move |st| st.forget_answer(&of, &fp, at)).await {
                tracing::warn!(error = %e, "assistant: answer still noted");
            }
        }
        if let Some(reason) = failed {
            tracing::warn!(session = sid, "assistant: reply not confirmed; held");
            self.judged(v, tried(level, care, reason, text)).await;
            return End::Settled;
        }
        self.a.note_sent(sid, now_ms());
        tracing::info!(session = sid, kind = ?kind, level = level.as_str(), "assistant: replied");
        let filed = Filed {
            reply: Some(text),
            unfound: unfound.clone(),
            ..Filed::new(kind, level, care, unfound.told(&v.reason))
        };
        self.judged(v, filed).await;
        End::Settled
    }

    /// This stall's open items filed below `level`, left to the owner at it: one held for the
    /// owner stands at `level` now, with `reason`; what it would have said at the lower level
    /// no longer stands and is closed. `asks`: what one that was only to check asks after all.
    async fn relevel(&self, level: Level, reason: &str, asks: Option<String>) {
        let (sid, fp) = (self.job.sid().to_string(), self.fp.clone());
        let why = reason.to_string();
        let ask = asks.clone();
        let store_text = self.job.policy.store_text;
        let now = now_ms();
        let moved = db(self.a, move |st| {
            let (mut moved, mut closed) = (Vec::new(), false);
            for item in st.open_items_for_session(&sid)? {
                if item.fingerprint != fp || item.level >= level {
                    continue;
                }
                match item.kind {
                    ItemKind::Held | ItemKind::WouldHold => {
                        if st.relevel(item.id, level, &why)? {
                            if let Some(ask) = ask.as_deref().filter(|_| item.to_check) {
                                st.asks_after_all(item.id, ask)?;
                            }
                            moved.push(item.id);
                        }
                    }
                    ItemKind::WouldReply => {
                        closed |= resolve_without_you(st, &item, store_text, now)?;
                    }
                    _ => {}
                }
            }
            Ok((moved, closed))
        })
        .await;
        match moved {
            Ok((ids, false)) if ids.is_empty() => {}
            Ok((ids, _)) => {
                // A profile that keeps no text has the reason in memory only.
                for id in ids {
                    if let Some(mut t) = self.a.item_text(id) {
                        t.reason = reason.to_string();
                        if t.question.is_none() {
                            t.question.clone_from(&asks);
                        }
                        self.a.keep_text(id, t);
                    }
                }
                self.a.changed();
                self.state.bump();
            }
            Err(e) => tracing::warn!(error = %e, "assistant: item not updated"),
        }
    }

    /// Close the session's open held, would-hold and would-reply items: its stall is gone.
    async fn sweep(&self) {
        self.close_where(|_| true).await;
    }

    /// Close the session's open items about another stall than those with the fingerprints `here`,
    /// but for `kept`, whose answer this may be: the session moved on from them (an owner who
    /// answered through a view had it compared first).
    async fn moved_on_from(&self, here: Vec<String>, kept: Option<i64>) {
        self.close_where(move |i| !here.contains(&i.fingerprint) && Some(i.id) != kept)
            .await;
    }

    /// The open item with the fingerprint `fp`, read before, is still where the session stands:
    /// `place` now. A dialog that has come to ask it is `asked`.
    async fn stands_here(
        &self,
        fp: &str,
        stall: StallKind,
        (place, in_text): (&str, bool),
        asked: Option<AskedOf>,
        peek: &Peek,
    ) {
        let (sid, fp, place) = (
            self.job.sid().to_string(),
            fp.to_string(),
            place.to_string(),
        );
        let asked = asked.filter(|a| !a.dialog.is_empty());
        let dialog = asked.clone();
        let (s, peek) = (self.job.session.clone(), peek.clone());
        let news = db(self.a, move |st| {
            let open = st.open_items_for_session(&sid)?.into_iter();
            let mut same = open.filter(|i| about_a_stall(i.kind) && i.fingerprint == fp);
            let Some(item) = same.next().filter(|i| i.place.is_some()) else {
                return Ok(None);
            };
            let since = dialogs::since(&s, &peek, item.question_at);
            let went_on = st.set_since(item.id, since.as_ref())?;
            let news = st.set_place(item.id, stall, &place, in_text, dialog.as_ref())?;
            Ok((news || went_on).then_some((item, since)))
        })
        .await;
        let Ok(Some((item, since))) = news else {
            return;
        };
        if let (false, Some(mut t)) = (item.text_stored, self.a.item_text(item.id)) {
            t.asked = asked.or(t.asked);
            t.newest = since.and_then(|s: SinceAsked| s.newest);
            self.a.keep_text(item.id, t);
        }
        self.a.changed();
        self.state.bump();
    }

    /// The jobs the owner put off that `item` asks of again: this session's, with the same thing to
    /// do, or the same question about it in other words, or the same question in the same message where
    /// one of them doesn't say what that is ("Is it done?" fits any job). Any other stays put off: one that is listed twice can be taken off, a lost one is gone.
    async fn asked_anew(&self, item: &Item) -> Vec<i64> {
        if item.brief.as_ref().is_none_or(|b| b.job != Some(true)) {
            return Vec::new();
        }
        let same = |a: &Option<String>, b: &Option<String>| {
            let words = |t: &Option<String>| {
                let t = guess::plain(t.as_deref().unwrap_or_default()).to_lowercase();
                t.split_whitespace().collect::<Vec<_>>().join(" ")
            };
            !words(a).is_empty() && words(a) == words(b)
        };
        let what = |i: &Item| i.brief.as_ref().and_then(|b| b.job_what.clone());
        let message = |i: &Item| i.asked.as_ref().map(|a| a.text.clone());
        let jobs = db(self.a, move |st| st.jobs()).await.unwrap_or_default();
        jobs.into_iter()
            .filter(|old| old.session_id == item.session_id)
            .map(|old| self.a.with_text(old))
            .filter(|old| {
                let asks = same(&old.question, &item.question);
                match (what(old), what(item)) {
                    (Some(a), Some(b)) => {
                        let one = asks && decision::one_job(&a, &b);
                        one || same(&Some(a), &Some(b))
                    }
                    _ => asks && same(&message(old), &message(item)),
                }
            })
            .map(|old| old.id)
            .collect()
    }

    /// The questions in the session's text have the time they were written for a name since its
    /// agent tells it: the same ones, not to be read or pushed anew.
    async fn rename(&self, peek: &Peek) {
        let names = stall::renamed(&self.job.session, peek);
        if names.is_empty() {
            return;
        }
        let sid = self.job.sid().to_string();
        let done = db(self.a, move |st| {
            (names.iter()).try_for_each(|(from, to)| st.rename_stall(&sid, from, to))
        });
        if let Err(e) = done.await {
            tracing::warn!(error = %e, "assistant: item not updated");
        }
    }

    /// The open dialog `fp` asks what an open item has already: the question `joined` in the
    /// session's text, or this very dialog as it was filed before a dialog had a name of its own
    /// (`exact`). The item is the dialog's from now on, in its words and with its answers.
    async fn take_dialog(
        &self,
        peek: &Peek,
        stall: StallKind,
        fp: &str,
        exact: &str,
        joined: Option<&str>,
    ) {
        let s = &self.job.session;
        let opened = peek.question.as_ref().and_then(|q| q.at);
        let sid = self.job.sid().to_string();
        let open = db(self.a, move |st| st.open_items_for_session(&sid)).await;
        let item = open.unwrap_or_default().into_iter().find(|i| {
            let older = i.place.is_none()
                && i.fingerprint == exact
                && opened.is_none_or(|at| at <= i.created_at);
            about_a_stall(i.kind) && (older || Some(i.fingerprint.as_str()) == joined)
        });
        let Some(item) = item else { return };
        let whole = self.a.with_text(item.clone());
        let question = shown_question(s, peek, stall);
        let answers = dialog_answers(peek, stall);
        let brief = whole.brief.map(|mut b| {
            b.parts = dialog_parts(peek, stall);
            b.dialog = dialogs::opened(asked_of(s, peek, stall).as_ref(), &b.dialog);
            decision::reopened(&mut b);
            b
        });
        // Were it left unanswered, the question in the text would be listed again. An older agent
        // doesn't say whether it was.
        let again = joined.filter(|_| stall::timed(peek)).map(str::to_owned);
        let (sid, id, from) = (item.session_id.clone(), item.id, item.fingerprint.clone());
        let (to, q, ans, b) = (
            fp.to_owned(),
            question.clone(),
            answers.clone(),
            brief.clone(),
        );
        let done = db(self.a, move |st| {
            st.rename_stall(&sid, &from, &to)?;
            if let Some(text) = again {
                st.forget_seen(&text)?;
            }
            st.ask_in_dialog(id, &to, (q.as_deref(), &ans), b.as_ref())
        });
        if let Err(e) = done.await {
            tracing::warn!(error = %e, "assistant: item not updated");
            return;
        }
        if let (false, Some(mut t)) = (item.text_stored, self.a.item_text(id)) {
            t.question = question.or(t.question);
            t.suggested_answers = answers;
            t.brief = brief;
            self.a.keep_text(id, t);
        }
        self.a.changed();
        self.state.bump();
    }

    /// The session stopped on other words than its listed questions, but for the item `but`: whether
    /// each still waits ([`Recorder::still_stands`]). `None`: none does.
    async fn still_waits(&self, peek: &Peek, heard: &Heard<'_>, but: Option<i64>) -> Option<End> {
        let s = &self.job.session;
        let mut end = None;
        for item in self.in_text().await {
            let there = match stall::asked_there(s, peek, &item.fingerprint) {
                Some((_, newest)) => newest,
                None => heard.out_of_sight(&item, peek),
            };
            if Some(item.id) == but || !there || heard.wrote_since(&item, item.created_at) {
                continue;
            }
            match self.still_stands(peek, item).await {
                None => {}
                Some(End::Settled) => end = end.or(Some(End::Settled)),
                Some(End::Look(wait)) => {
                    let wait = match end {
                        Some(End::Look(w)) => wait.min(w),
                        _ => wait,
                    };
                    end = Some(End::Look(wait));
                }
                Some(other) => return Some(other),
            }
        }
        end
    }

    /// The session stopped on other words than its listed question `item`: the judge is asked, once per
    /// ending, whether that still waits for the owner, and the item closes where it says that it
    /// does not. After [`MAX_STANDS`] endings it is asked once in [`STANDS_EVERY`] at most. Where
    /// nobody can say (no judge at `watch`, one that fails twice or is too old), the item stays,
    /// and says that it was not read. `None`: it is settled, and closed.
    async fn still_stands(&self, peek: &Peek, item: Item) -> Option<End> {
        let s = &self.job.session;
        let fp = item.fingerprint.clone();
        let kind = StallKind::Question;
        // An answer goes to where it stands now, whatever comes of this look.
        let place = stall::place(s, peek, kind);
        self.stands_here(&fp, kind, (&place, true), None, peek)
            .await;
        if stall::fingerprint_for(s, peek, kind) == fp || !self.job.level.judges() {
            // Asleep on the very words that ask, or never read.
            return Some(End::Settled);
        }
        if !self.job.settles {
            let unread = Unread {
                why: UnreadWhy::Agent,
                next_at: None,
                last: true,
                failures: 0,
            };
            self.unsure(&item, Some(unread)).await;
            return Some(End::Settled);
        }
        let ending = stall::fingerprint(s, peek);
        let (stood, failed, last) = (
            format!("stands:{fp}:{ending}"),
            format!("unsettled:{fp}:{ending}"),
            format!("stands:{fp}#last"),
        );
        let times = |n: u32| format!("stands:{fp}#{n}");
        let marks = [stood.clone(), times(MAX_STANDS), failed.clone()];
        let (often, before) = (last.clone(), now_ms().saturating_sub(ms(STANDS_EVERY)));
        let known = db(self.a, move |st| {
            let last = st.seen_at(&often)?.filter(|at| *at > before);
            Ok((
                st.seen(&marks[0])?,
                last.filter(|_| st.seen(&marks[1]).unwrap_or(true)),
                st.seen(&marks[2])?,
            ))
        });
        let failed_before = match known.await {
            Ok((true, ..)) => return Some(End::Settled),
            Ok((false, Some(last), _)) => {
                let wait = last.saturating_sub(before).max(1000);
                return Some(End::Look(Duration::from_millis(wait)));
            }
            Ok((false, None, failed)) => failed,
            Err(_) => return Some(End::Retry(RETRY)),
        };
        let asked = stall::asked_there(s, peek, &fp).and_then(|(a, _)| stall::question_of(a.text));
        let question = asked.or_else(|| self.a.with_text(item.clone()).question);
        let read = judge(
            self.state,
            self.a,
            self.job,
            StallKind::Question,
            question.or_else(|| Some("the question it asked before".into())),
        )
        .await;
        let mut line = None;
        let read = read.and_then(|(v, ..)| {
            line = v
                .brief
                .since
                .clone()
                .and_then(|l| crate::fleet::proto::line(Some(l), 100));
            let named = v.owner_question.as_deref().unwrap_or_default();
            let names = v.verdict == Verdict::Hold && !named.trim().is_empty();
            // One that leaves it and says nothing of the question may not have looked for it.
            let says = v.earlier_stands.or(names.then_some(true));
            says.ok_or(Fail::Why(UnreadWhy::Failed))
        });
        let stands = match read {
            Ok(stands) => {
                self.unsure(&item, None).await;
                stands
            }
            Err(Fail::Offline) => {
                let unread = Unread {
                    why: UnreadWhy::NoMachine,
                    next_at: None,
                    last: false,
                    failures: 0,
                };
                self.unsure(&item, Some(unread)).await;
                return Some(End::Retry(RETRY));
            }
            Err(Fail::Paused(why)) => {
                let unread = budget::unread(&why, OffsetDateTime::now_utc(), BUDGET_RETRY);
                self.unsure(&item, Some(unread)).await;
                return Some(End::Unpaid);
            }
            Err(Fail::Why(why)) => {
                tracing::info!(session = self.job.sid(), ?why, "assistant: not settled");
                let last = failed_before || why == UnreadWhy::Agent;
                let unread = Unread {
                    why,
                    next_at: (!last).then(|| now_ms().saturating_add(ms(REREAD))),
                    last,
                    failures: 1 + u32::from(failed_before),
                };
                self.unsure(&item, Some(unread)).await;
                if !last {
                    let marked = db(self.a, move |st| st.mark_seen(&failed, now_ms())).await;
                    return Some(match marked {
                        Ok(()) => End::Reread(REREAD),
                        Err(_) => End::Settled,
                    });
                }
                // Nothing says that it is settled.
                true
            }
        };
        tracing::info!(
            session = self.job.sid(),
            item = item.id,
            stands,
            "assistant: looked again"
        );
        if !stands {
            let id = item.id;
            self.close_where(move |i| i.id == id).await;
            return None;
        }
        if let Some(line) = line {
            self.went_on(&item, line).await;
        }
        let counts: Vec<String> = (1..=MAX_STANDS).map(times).collect();
        let marked = db(self.a, move |st| {
            let now = now_ms();
            st.mark_seen(&stood, now)?;
            st.mark_seen(&last, now)?;
            for c in counts {
                if !st.seen(&c)? {
                    return st.mark_seen(&c, now);
                }
            }
            Ok(())
        });
        if marked.await.is_err() {
            return Some(End::Retry(RETRY));
        }
        Some(End::Settled)
    }

    /// What the judge says the session did since it asked the listed `item`.
    async fn went_on(&self, item: &Item, line: String) {
        let (id, said) = (item.id, line.clone());
        let news = db(self.a, move |st| st.set_since_said(id, &said)).await;
        if let (false, Some(mut t)) = (item.text_stored, self.a.item_text(id)) {
            if let Some(b) = &mut t.brief {
                b.since = Some(line);
            }
            self.a.keep_text(id, t);
        }
        if news.is_ok() {
            self.a.changed();
            self.state.bump();
        }
    }

    /// Whether the listed `item` still stands could not be read, or (`None`) was read now. One that
    /// was never read at all has its own reason for that.
    async fn unsure(&self, item: &Item, unread: Option<Unread>) {
        if item.confidence.is_none() && item.level.judges() {
            return;
        }
        let id = item.id;
        let news = db(self.a, move |st| match unread {
            Some(u) => st.set_unread(id, &u, &format!("couldn't judge: {}", u.why.words())),
            None => st.clear_unread(id),
        });
        if matches!(news.await, Ok(true)) {
            self.a.changed();
            self.state.bump();
        }
    }

    /// [`Recorder::sweep`], but for a question in the text of a session at work, while the owner has
    /// not written there and it has asked nothing newer: one in what is read of it, or before all
    /// of that.
    async fn sweep_but_open(&self, peek: &Peek, heard: &Heard<'_>) {
        let s = &self.job.session;
        if s.info.state != SessionState::Working {
            return self.sweep().await;
        }
        let kept: Vec<i64> = self
            .in_text()
            .await
            .into_iter()
            .filter(|i| match stall::asked_there(s, peek, &i.fingerprint) {
                Some((_, newest)) => newest,
                None => heard.out_of_sight(i, peek) && !heard.wrote_since(i, i.created_at),
            })
            .map(|i| i.id)
            .collect();
        self.close_where(move |i| !kept.contains(&i.id)).await;
    }

    /// Whether the session's open item is about a question it asked after the buried one with the
    /// fingerprint `fp`.
    async fn newer_question(&self, peek: &Peek, fp: &str) -> bool {
        let s = &self.job.session;
        let when = |print: &str| stall::asked_there(s, peek, print).is_some_and(|(_, n)| n);
        let open = self.in_text().await;
        !open.iter().any(|i| i.fingerprint == fp) && open.iter().any(|i| when(&i.fingerprint))
    }

    /// The session's open items about a question in its text.
    async fn in_text(&self) -> Vec<Item> {
        let sid = self.job.sid().to_string();
        let open = db(self.a, move |st| st.open_items_for_session(&sid)).await;
        let mut open = open.unwrap_or_default();
        open.retain(|i| about_a_stall(i.kind) && waits_in_text(i, None));
        open
    }

    /// Close the session's open items about a stall that `pick` keeps.
    async fn close_where(&self, pick: impl Fn(&Item) -> bool + Send + 'static) {
        let sid = self.job.sid().to_string();
        let store_text = self.job.policy.store_text;
        let now = now_ms();
        let closed = db(self.a, move |st| {
            let mut closed = Vec::new();
            for item in st.open_items_for_session(&sid)? {
                if about_a_stall(item.kind)
                    && pick(&item)
                    && resolve_without_you(st, &item, store_text, now)?
                {
                    closed.push(item.id);
                }
            }
            Ok(closed)
        })
        .await;
        match closed {
            Ok(ids) if ids.is_empty() => {}
            Ok(ids) => {
                self.a.went_on(ids);
                self.a.changed();
                self.state.bump();
            }
            Err(e) => tracing::warn!(error = %e, "assistant: sweep failed"),
        }
    }

    /// An activity entry with no item; `settles` when it is the stall's outcome (marked seen).
    async fn note(&self, kind: &'static str, text: String, settles: bool) {
        if settles {
            let (fp, at) = (self.fp.clone(), now_ms());
            let marked = db(self.a, move |st| {
                st.mark_seen(&fp, at)?;
                st.forget_seen(&sending_mark(&fp))
            });
            if let Err(e) = marked.await {
                tracing::warn!(error = %e, "assistant: fingerprint store failed");
            }
        }
        self.log(kind, text, None).await;
    }

    /// An activity entry of the assistant's, about item `item_id` when it names one.
    async fn log(&self, kind: &'static str, text: String, item_id: Option<i64>) {
        let s = &self.job.session.info;
        let entry = ActivityEntry {
            at: now_ms(),
            profile: self.job.policy.profile.clone(),
            session_id: Some(s.session_id.clone()),
            project: Some(super::repo_project(&s.project)),
            kind: kind.into(),
            text,
            item_id,
            by_owner: false,
            text_stored: self.job.policy.store_text,
        };
        if let Err(e) = db(self.a, move |st| st.log(&entry)).await {
            tracing::warn!(error = %e, "assistant: activity not stored");
        }
        self.a.changed();
        self.state.bump();
    }

    /// Store the item (its text in memory only when the profile keeps none), replacing the
    /// session's older open held items, and log it. The stall is marked seen: filed for good.
    async fn record(&self, d: Draft) -> Option<Stored> {
        self.file(d, true).await
    }

    /// Where the tracker of the session's project is, as the owner set it.
    async fn trackers(&self) -> Vec<Tracker> {
        let profile = self.job.policy.profile.clone();
        let project = super::repo_project(&self.job.session.info.project);
        let set = db(self.a, move |st| st.trackers_of(&profile, &project)).await;
        set.unwrap_or_else(|e| {
            tracing::warn!(error = %e, "assistant: trackers unreadable");
            Vec::new()
        })
    }

    /// [`Recorder::record`]; `settles` marks the stall seen. The item, once it is stored.
    async fn file(&self, mut d: Draft, settles: bool) -> Option<Stored> {
        let s = &self.job.session;
        let store_text = self.job.policy.store_text;
        let now = now_ms();
        // Loose ends that ask nothing (a PR up for review) are to check, not a question.
        let to_check = matches!(d.kind, ItemKind::Held | ItemKind::WouldHold)
            && self.stall == StallKind::LooseEnds
            && d.question.as_deref().is_none_or(|q| q.trim().is_empty())
            && d.brief.as_ref().is_none_or(|b| b.parts.is_empty());
        let trackers = self.trackers().await;
        if let Some(b) = &mut d.brief {
            let steps = b.todo.iter_mut().map(|s| (&s.from, &mut s.link));
            let passages = b.passages.iter_mut().map(|p| (&p.from, &mut p.link));
            let also = b.also.iter_mut().map(|a| (&a.label, &mut a.link));
            for (label, link) in steps.chain(passages).chain(also) {
                let page = link.as_deref();
                let page = page.and_then(|l| looks::at_tracker(label, l, &trackers));
                *link = page.or_else(|| link.take());
            }
        }
        let first = d.brief.as_ref().and_then(|b| b.look_first.as_deref());
        let first = first.filter(|l| !l.trim().is_empty());
        let mut looks = match (self.peek, first) {
            (Some(p), Some(_)) => looks_of(&self.job.session, p, self.stall, first).0,
            _ => self.looks.clone(),
        };
        looks::at_trackers(first.unwrap_or_default(), &trackers, &mut looks);
        // Told to look, with nothing to open: the session is to say where it is.
        let blind = first.is_some()
            && matches!(d.kind, ItemKind::Held | ItemKind::WouldHold)
            && first.is_some_and(|l| looks::owes(&looks, l, !s.info.prs.is_empty()));
        // The same for something to do without its steps.
        let unsaid = matches!(d.kind, ItemKind::Held | ItemKind::WouldHold)
            && (d.brief.as_ref()).is_some_and(|b| b.job == Some(true) && b.todo.is_empty());
        let steps = d.brief.iter().flat_map(|b| &b.todo);
        let from = steps.map(|s| (&s.from, &s.link));
        let passages = d.brief.iter().flat_map(|b| &b.passages);
        let from = from.chain(passages.map(|p| (&p.from, &p.link)));
        let also = d.brief.iter().flat_map(|b| &b.also);
        for (from, link) in from.chain(also.map(|a| (&a.label, &a.link))) {
            let link = link.as_deref().unwrap_or_default();
            if !link.is_empty() && !looks.iter().any(|l| l.target == link) {
                looks.push(Look::new(from.clone(), link.to_owned()));
            }
        }
        // The brief may name the page that the session gave.
        if let Some(p) = self.peek {
            looks::both_given(&mut looks, &p.shown);
        }
        let said = [d.question.as_deref()].into_iter().flatten();
        let said = said.chain(d.suggested_answers.iter().map(String::as_str));
        let project = &s.info.project;
        name_numbers(
            &mut looks,
            project,
            (&known_numbers(&self.job.session, self.peek), &trackers),
            said,
            d.brief.as_ref(),
            self.asked.as_ref(),
        );
        let own = [(blind, Missing::Link), (unsaid, Missing::Steps)];
        let own = own.into_iter().filter(|(owes, _)| *owes).map(|(_, m)| m);
        // The owner can have it asked through its dialog too, where that takes words of its own.
        let askable = match self.asks_in_dialog() {
            true => Askable::Yes,
            false => self.askable,
        };
        let mut ask = d.ask.map(|a| match a.at {
            None => SessionAsk::owed(a.missing, askable),
            Some(_) => a,
        });
        for m in own {
            let ask = ask.get_or_insert_with(|| SessionAsk::owed(Vec::new(), askable));
            // One it is being asked for stays what it was asked.
            if ask.at.is_none() && !ask.missing.contains(&m) {
                ask.missing.push(m);
            }
        }
        let offered = ask.as_ref().is_some_and(|a| a.state == AskState::Offered);
        if let Some(b) = d.brief.as_mut().filter(|_| unsaid && offered) {
            let pick = !b.steps_elsewhere();
            decision::add_ask(&mut b.dialog, pick);
        }
        let item = Item {
            id: 0,
            profile: self.job.policy.profile.clone(),
            text_stored: store_text,
            session_id: s.info.session_id.clone(),
            machine: s.machine.clone(),
            project: super::repo_project(&s.info.project),
            name: s.info.name.clone(),
            level: d.level,
            care: d.care,
            kind: d.kind,
            stall: self.job.filed_as(self.stall),
            question: d.question,
            steps: d.steps,
            suggested_answers: d.suggested_answers,
            reply: d.reply,
            reason: d.reason,
            precedent: d.precedent,
            confidence: d.confidence,
            always_ask: d.always_ask,
            decision_key: d.decision_key,
            fingerprint: self.fp.clone(),
            created_at: now,
            resolved_at: None,
            resolution: None,
            owner_text: None,
            outcome: None,
            safe_would_send: d.safe_would_send,
            owner_always_ask: None,
            to_check,
            wrong_note: None,
            brief: d.brief,
            judged_at: Some(now),
            // What waits on nobody owes nothing.
            ask: ask.filter(|a| !to_check || a.at.is_some()),
            unread: d.unread,
            looks,
            question_at: self.question_at,
            in_text: self.in_text,
            place: Some(self.place.clone()),
            asked: self.asked.clone(),
            queued: false,
            answers: d.answers,
            hook: false,
            since: (self.peek)
                .and_then(|p| dialogs::since(s, p, self.asked.as_ref().and_then(|a| a.at))),
            answered: None,
            later: None,
            looked_at: None,
            job_seen_at: None,
        };
        let text = (!store_text).then(|| ItemText {
            name: item.name.clone(),
            question: item.question.clone(),
            steps: item.steps.clone(),
            suggested_answers: item.suggested_answers.clone(),
            reply: item.reply.clone(),
            reason: item.reason.clone(),
            precedent: item.precedent.clone(),
            decision_key: item.decision_key.clone(),
            brief: item.brief.clone(),
            looks: item.looks.clone(),
            asked: item.asked.clone(),
            newest: item.since.as_ref().and_then(|s| s.newest.clone()),
            created_at: now,
        });
        let (label, line) = activity_of(&item);
        let (kind, level) = (item.kind, item.level);
        // A new held item at `safe` or above is the push that needs the owner (the generic one
        // was deferred); a watch or shadow item never is, nor one only to check.
        let pushes = kind == ItemKind::Held && level.sends() && !item.to_check;
        let anew = self.asked_anew(&item).await;
        let mine = item.asked_at();
        let replied = self.a.owner_replied_at(self.job.sid());
        let wrote = self.wrote.max(replied);
        let exact = self.exact.clone();
        let beside = self.beside.clone();
        let joined = self.joined.clone();
        let (behind, started) = (self.job.behind.clone(), self.started);
        let stored = db(self.a, move |st| {
            // The session's newest stall replaces what was held, or would have been said, for
            // an earlier one: one item per session stands for where it is now.
            let mut item = item;
            let (mut closed, mut went_on) = (Vec::new(), Vec::new());
            let mut before = None;
            for old in anew {
                st.set_later(old, None)?;
            }
            for old in st.open_items_for_session(&item.session_id)? {
                // But for a question that waits beside a dialog about something else.
                if about_a_stall(old.kind) && !beside.contains(&old.fingerprint) {
                    if old.fingerprint == item.fingerprint {
                        // What was asked stays as it was, but for a dialog that asks it since.
                        let since = item.asked.as_ref().is_some_and(|a| !a.dialog.is_empty());
                        if !since && old.asked.is_some() {
                            item.asked.clone_from(&old.asked);
                        }
                        before = (!since).then_some(old.id);
                    }
                    // The same stall, read again: the owner has waited since it was first seen.
                    if about_a_stall(item.kind) && old.fingerprint == item.fingerprint {
                        item.created_at = item.created_at.min(old.created_at);
                        // What they opened of it, they have seen.
                        item.looked_at = item.looked_at.or(old.looked_at);
                        item.job_seen_at = item.job_seen_at.or(old.job_seen_at);
                    }
                    resolve_without_you(st, &old, store_text, now)?;
                    if old.fingerprint != item.fingerprint {
                        went_on.push(old.id);
                    }
                    closed.push(old.id);
                } else if about_a_stall(old.kind) && behind.as_ref() == Some(&old.fingerprint) {
                    // The dialog came after it, and is what the session waits on first.
                    let earlier = old.created_at.saturating_sub(1);
                    item.created_at = item.created_at.min(earlier);
                }
            }
            // After they are closed: an ask of theirs can't begin any more.
            let id = st.insert_in_place_of(&mut item, &closed, wrote, askable)?;
            // Filed: this stall is not looked at again (not after a restart either).
            if settles {
                st.mark_seen(&item.fingerprint, now)?;
                st.mark_seen(&words_mark(&exact), now)?;
                st.forget_seen(&sending_mark(&item.fingerprint))?;
            }
            st.log(&ActivityEntry {
                at: now,
                profile: item.profile.clone(),
                session_id: Some(item.session_id.clone()),
                project: Some(item.project.clone()),
                kind: label.into(),
                text: line,
                item_id: Some(id),
                by_owner: false,
                text_stored: store_text,
            })?;
            let waits = item
                .ask
                .as_ref()
                .is_some_and(|a| a.state == AskState::Waiting);
            let mark = push_mark(&item.fingerprint);
            let news = pushes && !waits && !st.seen(&mark)?;
            if news {
                st.mark_seen(&mark, now)?;
            }
            // One push for it and the dialog it waits behind, when this very look told of that and
            // the owner still finds it open.
            let told = match &behind {
                Some(dialog) => {
                    let open = st.open_items_for_session(&item.session_id)?;
                    open.iter().any(|i| i.fingerprint == *dialog)
                        && st
                            .seen_at(&push_mark(dialog))?
                            .is_some_and(|at| at >= started)
                }
                None => false,
            };
            let tells = news && !told;
            if let Some(text) = joined.filter(|_| pushes && !waits) {
                // Were the dialog left unanswered: the owner knows of the question in the text.
                st.mark_seen(&push_mark(&text), now)?;
            }
            Ok((id, item.ask, tells, before, went_on))
        })
        .await;
        match stored {
            Ok((id, ask, tells, before, went_on)) => {
                self.a.went_on(went_on);
                if let Some(mut text) = text {
                    let kept = before.and_then(|b| self.a.item_text(b)?.asked);
                    text.asked = kept.or(text.asked);
                    self.a.keep_text(id, text);
                }
                tracing::info!(
                    session = self.job.sid(),
                    item = id,
                    kind = ?kind,
                    level = level.as_str(),
                    stall = ?self.stall,
                    "assistant: item"
                );
                self.a.changed();
                self.state.bump();
                // Once: tied to the item just created, and not when the generic push already
                // went for this stall. The claim on the session's generic push ends here.
                // Held again after a raise, the claim says whether this stall had its needs-input
                // push already (the push path notes every one it sends).
                // One whose session was asked pushes when that has answered.
                // And one per question, also when this item takes the place of one that was not read.
                if tells {
                    push_held(self.state, self.a, &self.job.session);
                }
                let asked = ask.and_then(|a| a.at);
                Some(Stored {
                    id,
                    asked_before: asked.is_some() && asked != mine,
                })
            }
            Err(e) => {
                tracing::warn!(error = %e, "assistant: item not stored");
                None
            }
        }
    }
}

/// An item's activity label and line (the store keeps only a fixed summary when the item's text
/// is not stored).
fn activity_of(i: &Item) -> (&'static str, String) {
    let or_reason = |t: &Option<String>| t.clone().unwrap_or_else(|| i.reason.clone());
    match i.kind {
        ItemKind::Held => ("held", format!("Needs you: {}", or_reason(&i.question))),
        ItemKind::WouldHold => (
            "would_hold",
            format!("Would have asked you: {}", or_reason(&i.question)),
        ),
        ItemKind::WouldReply => (
            "would_reply",
            format!("I would have said: {}", or_reason(&i.reply)),
        ),
        ItemKind::Handled => ("sent", format!("Sent: {}", or_reason(&i.reply))),
        ItemKind::Guessed => ("guessed", format!("Sent a guess: {}", or_reason(&i.reply))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::{DialogOption, DialogQuestion, PickBasis, Whose};
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use pooltime_plugin::Peek;

    use crate::config::{AssistantCfg, Care, Level, ProfileCfg};
    use crate::fleet::grounds::{self, Grounds};
    use crate::fleet::proto::{
        capability, Activity, ActivityKind, AskType, BriefFact, Command, CommandResult, Confidence,
        FactState, FleetSession, JudgeVerdict, MachineReport, ProfileInfo, SessionInfo,
        SessionSetting, SessionState, StallKind, Verdict,
    };
    use crate::fleet::server::assistant::claims::{Claim, Fate};
    use crate::fleet::server::assistant::grounds::Proof;
    use crate::fleet::server::assistant::store::{
        Figures, Item, ItemKind, Outcome, Resolution, Scope, Setting,
    };
    use crate::fleet::server::assistant::{rules, stall, Assistant};
    use crate::fleet::server::auth::FleetAuth;
    use crate::fleet::server::{FleetState, Settings};
    use crate::util::now_ms;

    const ALL: &[&str] = &[
        capability::PEEK,
        capability::REPLY,
        capability::JUDGE,
        capability::JUDGE_EARLIER,
    ];

    fn on() -> AssistantCfg {
        AssistantCfg {
            enabled: true,
            grace: Duration::ZERO,
            ..AssistantCfg::default()
        }
    }

    /// `on()` with the work profile's cap raised to `max`.
    fn work_raised(max: Level) -> AssistantCfg {
        let mut cfg = on();
        cfg.profiles.insert(
            "claude-work".into(),
            ProfileCfg {
                max_level: Some(max),
                ..ProfileCfg::default()
            },
        );
        cfg
    }

    fn fleet_in(dir: &Path, cfg: AssistantCfg) -> Arc<FleetState> {
        fleet_with(dir, cfg, |_| {})
    }

    /// [`fleet_in`] with its settings changed by `change`.
    fn fleet_with(
        dir: &Path,
        cfg: AssistantCfg,
        change: impl FnOnce(&mut Settings),
    ) -> Arc<FleetState> {
        let auth = FleetAuth::open(&dir.join("fleet.db")).unwrap();
        let mut settings = Settings {
            stale_after: Duration::from_secs(3600),
            assistant: cfg,
            assistant_dir: Some(dir.join("assistant")),
            ..Settings::default()
        };
        change(&mut settings);
        let state = FleetState::new(auth, settings);
        if let Some(a) = &state.assistant {
            // As if it had been on for long.
            a.store().set_note("deliveries_from", "0").unwrap();
        }
        state
    }

    fn a(state: &FleetState) -> &Arc<Assistant> {
        state.assistant.as_ref().expect("assistant on")
    }

    fn profile(id: &str, pooled: bool) -> ProfileInfo {
        ProfileInfo {
            id: id.into(),
            label: id.into(),
            default: id == "default",
            pooled,
            ..ProfileInfo::default()
        }
    }

    fn session(
        id: &str,
        profile: &str,
        project: &str,
        state: SessionState,
        needs: Option<&str>,
    ) -> SessionInfo {
        SessionInfo {
            session_id: id.into(),
            name: format!("{id} work"),
            project: project.into(),
            state,
            needs: needs.map(Into::into),
            profile: Some(profile.into()),
            ..SessionInfo::default()
        }
    }

    fn blocked(id: &str, profile: &str, project: &str, needs: &str) -> SessionInfo {
        session(id, profile, project, SessionState::Blocked, Some(needs))
    }

    fn report(
        state: &FleetState,
        machine: &str,
        caps: &[&str],
        profiles: Vec<ProfileInfo>,
        sessions: Vec<SessionInfo>,
    ) {
        state.registry().report(
            machine,
            MachineReport {
                machine: machine.into(),
                capabilities: caps.iter().map(|c| c.to_string()).collect(),
                profiles,
                sessions,
                ..MachineReport::default()
            },
            Instant::now(),
        );
    }

    /// One pooled `default` profile on machine `m1` with all capabilities.
    fn report_default(state: &FleetState, sessions: Vec<SessionInfo>) {
        report(state, "m1", ALL, vec![profile("default", true)], sessions);
    }

    fn level(state: &FleetState, profile: &str, project: &str, l: Level, c: Care) {
        a(state)
            .store()
            .set(
                &Scope::Project {
                    profile: profile.into(),
                    project: project.into(),
                },
                &Setting {
                    level: Some(l),
                    care: Some(c),
                    set_at: 1,
                },
            )
            .unwrap();
    }

    /// A machine's agent: takes its queued commands, logs them and answers from `answer`.
    struct Fake {
        log: Arc<Mutex<Vec<Command>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    impl Fake {
        fn commands(&self) -> Vec<Command> {
            self.log.lock().unwrap().clone()
        }
        fn peeks(&self) -> usize {
            self.commands()
                .iter()
                .filter(|c| matches!(c, Command::Peek { .. }))
                .count()
        }
        fn judges(&self) -> Vec<Command> {
            self.commands()
                .into_iter()
                .filter(|c| matches!(c, Command::Judge { .. }))
                .collect()
        }
        fn replies(&self) -> Vec<(String, String)> {
            self.commands()
                .into_iter()
                .filter_map(|c| match c {
                    Command::Reply {
                        session_id, text, ..
                    } => Some((session_id, text)),
                    _ => None,
                })
                .collect()
        }
    }

    fn fake(
        state: &Arc<FleetState>,
        machine: &str,
        answer: impl Fn(&Command) -> CommandResult + Send + Sync + 'static,
    ) -> Fake {
        let log: Arc<Mutex<Vec<Command>>> = Arc::default();
        let (st, m, l) = (state.clone(), machine.to_string(), log.clone());
        let task = tokio::spawn(async move {
            loop {
                let cmds = st.registry().take_commands(&m);
                for q in cmds {
                    l.lock().unwrap().push(q.command.clone());
                    let r = answer(&q.command);
                    if r.error.as_deref() != Some(SILENT) {
                        st.registry().complete(&m, &q.id, r, Instant::now());
                    }
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        Fake { log, task }
    }

    /// An answer the fake never sends: the command times out.
    const SILENT: &str = "(the fake stays silent)";

    fn silent() -> CommandResult {
        CommandResult {
            error: Some(SILENT.into()),
            ..CommandResult::default()
        }
    }

    /// Peeks answer `REGION` and run `on_second` on the second one (the check before sending);
    /// judges answer a high-confidence reply; the rest succeed.
    fn second_peek_does(
        on_second: impl Fn() + Send + Sync + 'static,
    ) -> impl Fn(&Command) -> CommandResult + Send + Sync + 'static {
        let peeks = AtomicUsize::new(0);
        move |c| match c {
            Command::Peek { .. } => {
                if peeks.fetch_add(1, Ordering::SeqCst) == 1 {
                    on_second();
                }
                peeked(REGION)
            }
            Command::Judge { .. } => judged(verdict(
                Verdict::Reply,
                Confidence::High,
                Some("Use region B."),
            )),
            _ => ok(),
        }
    }

    fn the_peek(said: &[&str]) -> Peek {
        Peek {
            said: said.iter().map(|s| s.to_string()).collect(),
            transcript: true,
            ..Peek::default()
        }
    }

    fn peeked(said: &[&str]) -> CommandResult {
        CommandResult {
            ok: true,
            peek: Some(the_peek(said)),
            ..CommandResult::default()
        }
    }

    fn judged(v: JudgeVerdict) -> CommandResult {
        CommandResult {
            ok: true,
            judge: Some(v),
            ..CommandResult::default()
        }
    }

    fn ok() -> CommandResult {
        CommandResult {
            ok: true,
            ..CommandResult::default()
        }
    }

    fn verdict(v: Verdict, confidence: Confidence, reply: Option<&str>) -> JudgeVerdict {
        JudgeVerdict {
            stall: StallKind::Question,
            verdict: v,
            ask_type: AskType::None,
            reply: reply.map(Into::into),
            owner_question: Some("Which region should I use?".into()),
            steps: vec![],
            suggested_answers: vec!["Region A".into(), "Region B".into()],
            reason: "the owner picked B last time".into(),
            precedent: None,
            rule_cited: false,
            confidence,
            decision_key: "region".into(),
            reversible: true,
            private: true,
            grounds: (confidence == Confidence::High).then(|| owner_said(earlier())),
            missing: vec![],
            earlier_stands: None,
            brief: Default::default(),
        }
    }

    /// An hour ago: before anything a test sends.
    fn earlier() -> u64 {
        now_ms() - 60 * 60_000
    }

    /// The owner's own words, found by the agent as typed at `at`.
    fn owner_said(at: u64) -> Grounds {
        Grounds {
            kind: grounds::Kind::Said,
            quote: "Use region B for the shop.".into(),
            found_at: Some(at),
            lines: grounds::line_keys("Use region B for the shop."),
        }
    }

    /// A rule of the starting file.
    fn a_rule() -> Grounds {
        Grounds {
            kind: grounds::Kind::Rule,
            quote: "Fix flaky or pre-existing failures.".into(),
            found_at: None,
            lines: vec![],
        }
    }

    /// Peeks answer `said`, judges answer `judge`, anything else succeeds.
    fn answers(
        said: &'static [&'static str],
        judge: CommandResult,
    ) -> impl Fn(&Command) -> CommandResult + Send + Sync + 'static {
        move |c| match c {
            Command::Peek { .. } => peeked(said),
            Command::Judge { .. } => judge.clone(),
            _ => ok(),
        }
    }

    /// `case` for each of `cases`, many at a time: each has a fleet of its own, and most of its
    /// time goes in waiting. Not all at once, counted over all tests of this process: each fleet
    /// holds files open, and a Mac's shell allows a process 256. Never from inside a `case`: it
    /// would wait for the place it holds.
    async fn at_once<T>(cases: impl IntoIterator<Item = T>, case: impl AsyncFn(T)) {
        static PLACES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(16);
        let case = &case;
        futures_util::future::join_all(cases.into_iter().map(|c| async move {
            let _place = PLACES.acquire().await.unwrap();
            case(c).await;
        }))
        .await;
    }

    async fn run(sup: &mut Supervisor, state: &Arc<FleetState>) {
        sup.tick(state).await;
        sup.settle(state).await;
    }

    fn open(state: &FleetState) -> Vec<Item> {
        a(state).store().open_items().unwrap()
    }

    fn fleet_session(state: &FleetState, sid: &str) -> FleetSession {
        state
            .snapshot()
            .sessions
            .into_iter()
            .find(|s| s.info.session_id == sid)
            .unwrap()
    }

    /// No stored file under `dir` holds `needle`.
    fn assert_nowhere(dir: &Path, needle: &str) {
        let mut stack = vec![dir.to_path_buf()];
        while let Some(p) = stack.pop() {
            if p.is_dir() {
                for e in std::fs::read_dir(&p).unwrap() {
                    stack.push(e.unwrap().path());
                }
            } else {
                let bytes = std::fs::read(&p).unwrap();
                assert!(
                    !bytes.windows(needle.len()).any(|w| w == needle.as_bytes()),
                    "{needle} found in {}",
                    p.display()
                );
            }
        }
    }

    const REGION: &[&str] = &["Which region?"];

    #[tokio::test]
    async fn default_watch_lists_without_judging() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(Verdict::Reply, Confidence::High, Some("B"))),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.peeks(), 1);
        assert!(f.judges().is_empty());
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, ItemKind::Held);
        assert_eq!(items[0].level, Level::Watch);
        assert_eq!(items[0].question.as_deref(), Some("Which region?"));
        assert!(items[0].reply.is_none());
        assert_eq!(a(&state).brief().needs_you, 1);
        assert_eq!(state.snapshot().assistant.unwrap().needs_you, 1);
    }

    #[tokio::test]
    async fn an_automated_session_is_left_alone_and_what_was_held_for_it_goes() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(&state, "m1", answers(REGION, ok()));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(a(&state).brief().needs_you, 1);
        state.tag("s1", Some(Default::default())).unwrap();
        let before = f.commands().len();
        run(&mut sup, &state).await;
        assert_eq!(a(&state).brief().needs_you, 0);
        assert!(open(&state).is_empty());
        assert_eq!(f.commands().len(), before, "not peeked again");
        // Untagged, it is looked at like any other.
        state.tag("s1", None).unwrap();
        run(&mut sup, &state).await;
        assert_eq!(a(&state).brief().needs_you, 1);
    }

    #[tokio::test]
    async fn a_session_tagged_automated_while_judged_gets_no_reply() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let st = state.clone();
        let f = fake(&state, "m1", move |c| {
            if matches!(c, Command::Judge { .. }) {
                st.tag("s1", Some(Default::default())).unwrap();
            }
            answers(
                REGION,
                judged(verdict(Verdict::Reply, Confidence::High, Some("B"))),
            )(c)
        });
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
        assert!(!f
            .commands()
            .iter()
            .any(|c| matches!(c, Command::Reply { .. })));
    }

    #[tokio::test]
    async fn autopilot_project_judges_and_answers() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let defers = Arc::new(AtomicUsize::new(0));
        let (a2, d2) = (a(&state).clone(), defers.clone());
        let f = fake(&state, "m1", move |c| match c {
            Command::Peek { .. } => peeked(REGION),
            Command::Judge { .. } => {
                if a2.defers_push("s1", None) && a2.brief().judging == ["s1"] {
                    d2.fetch_add(1, Ordering::SeqCst);
                }
                judged(verdict(
                    Verdict::Reply,
                    Confidence::High,
                    Some("Use region B."),
                ))
            }
            Command::Reply { .. } => {
                if a2.defers_push("s1", None) {
                    d2.fetch_add(1, Ordering::SeqCst);
                }
                ok()
            }
            _ => ok(),
        });
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
        assert_eq!(
            f.replies(),
            [("s1".to_string(), "Use region B.".to_string())]
        );
        assert_eq!(
            defers.load(Ordering::SeqCst),
            2,
            "judging and sending at autopilot defer pushes"
        );
        assert!(a(&state).brief().judging.is_empty());
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, ItemKind::Handled);
        assert_eq!(items[0].level, Level::Autopilot);
        assert_eq!(items[0].reply.as_deref(), Some("Use region B."));
        assert_eq!(a(&state).brief().needs_you, 0);
        let act = a(&state).store().activity(10, Some("s1"), None).unwrap();
        assert!(act.iter().any(|e| e.kind == "sent"), "{act:?}");
    }

    #[tokio::test]
    async fn shadow_records_what_it_would_have_said() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(
                    Verdict::Reply,
                    Confidence::High,
                    Some("Use region B."),
                )),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
        assert!(f.replies().is_empty());
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, ItemKind::WouldReply);
        assert_eq!(items[0].level, Level::Shadow);
        assert_eq!(items[0].reply.as_deref(), Some("Use region B."));
        // A plain question with no rule behind it: safe would not have sent it.
        assert_eq!(items[0].safe_would_send, Some(false));
        // The session still waits on the owner: it counts in Needs you.
        assert_eq!(a(&state).brief().needs_you, 1);
    }

    /// `v` judged for one stall of session `s1` at `lvl` and `care`: what was sent, and the
    /// open items.
    async fn judged_at(
        lvl: Level,
        care: Care,
        v: &JudgeVerdict,
    ) -> (Vec<(String, String)>, Vec<Item>) {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", lvl, care);
        let s = blocked("s1", "default", "o/shop", "Which region?");
        report_default(&state, vec![s]);
        let f = fake(&state, "m1", answers(REGION, judged(v.clone())));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
        (f.replies(), open(&state))
    }

    /// Two questions, a guess at the first.
    fn guessed_parts() -> Vec<BriefPart> {
        [("Region", Some(1)), ("Zone", None)]
            .into_iter()
            .map(|(label, pick)| BriefPart {
                label: label.into(),
                ask: format!("Which {label}?"),
                options: vec!["A".into(), "B".into()],
                pick,
                basis: pick.map(|_| "guess".into()),
                ..BriefPart::default()
            })
            .collect()
    }

    /// Every verdict at `lvl` and each care, without a brief and with each: what is sent and what
    /// is filed is the same. Returns how many replies went out.
    async fn no_brief_changes_what_is_sent_at(lvl: Level) -> usize {
        let guess = ItemBrief {
            recommend_action: Some("reply".into()),
            recommend_reply: Some("Region A".into()),
            recommend_basis: Some("guess".into()),
            recommend_why: Some("It is the closer one.".into()),
            topic: Some("Region".into()),
            ..ItemBrief::default()
        };
        let briefs = [
            ItemBrief {
                recommend_basis: Some("rule".into()),
                ..guess.clone()
            },
            ItemBrief {
                look_first: Some("the map".into()),
                parts: guessed_parts(),
                ..ItemBrief::default()
            },
            // Facts that name every kind of act, and a summary of them, as an agent sends it.
            {
                let texts = ["The deploy is next", "The old table is deleted on yes"];
                let mut b = ItemBrief {
                    facts: texts
                        .map(|t| BriefFact {
                            state: FactState::Blocked,
                            text: t.into(),
                        })
                        .to_vec(),
                    ..guess.clone()
                };
                b.sum_up();
                b
            },
            guess,
        ];
        let verdicts = [
            verdict(Verdict::Hold, Confidence::High, None),
            verdict(Verdict::Reply, Confidence::High, Some("Region B")),
            verdict(Verdict::Reply, Confidence::Medium, Some("Region B")),
            verdict(Verdict::Reply, Confidence::Low, Some("Region B")),
            JudgeVerdict {
                ask_type: AskType::Direction,
                ..verdict(Verdict::Reply, Confidence::High, Some("Region B"))
            },
            cited(),
        ];
        let mut sent = 0;
        for care in [Care::Strict, Care::Normal, Care::Relaxed] {
            // A session for each, all judged in one pass.
            let mut cases = Vec::new();
            for v in &verdicts {
                cases.push(v.clone());
                cases.extend(briefs.iter().map(|b| JudgeVerdict {
                    brief: b.clone(),
                    ..v.clone()
                }));
            }
            let d = tempfile::tempdir().unwrap();
            let state = fleet_in(d.path(), on());
            level(&state, "default", "o/shop", lvl, care);
            let sid = |n: usize| format!("s{n}");
            let sessions = (0..cases.len())
                .map(|n| blocked(&sid(n), "default", "o/shop", "Which region?"))
                .collect();
            report_default(&state, sessions);
            let of = cases.clone();
            let f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => peeked(REGION),
                Command::Judge { session_id, .. } => {
                    judged(of[session_id[1..].parse::<usize>().unwrap()].clone())
                }
                _ => ok(),
            });
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            assert_eq!(f.judges().len(), cases.len());
            let (replies, items) = (f.replies(), open(&state));
            sent += replies.len();
            let of = |n: usize| {
                let texts: Vec<_> = (replies.iter())
                    .filter(|(s, _)| *s == sid(n))
                    .map(|(_, t)| t.clone())
                    .collect();
                let items: Vec<_> = (items.iter())
                    .filter(|i| i.session_id == sid(n))
                    .map(|i| {
                        (
                            (i.kind, i.reply.clone(), i.confidence, i.always_ask),
                            (i.precedent.clone(), i.reason.clone()),
                            (i.safe_would_send, i.decision_key.clone()),
                        )
                    })
                    .collect();
                (texts, items)
            };
            for (n, case) in cases.iter().enumerate() {
                let plain = n - n % (briefs.len() + 1);
                let what = format!("{lvl:?} {care:?} {case:?}");
                assert_eq!(of(n), of(plain), "{what}");
                assert!(!of(n).0.is_empty() || !of(n).1.is_empty(), "{what}");
            }
        }
        sent
    }

    #[tokio::test]
    async fn nothing_in_the_brief_changes_what_is_sent_at_shadow() {
        assert_eq!(no_brief_changes_what_is_sent_at(Level::Shadow).await, 0);
    }

    #[tokio::test]
    async fn nothing_in_the_brief_changes_what_is_sent_at_safe() {
        assert!(no_brief_changes_what_is_sent_at(Level::Safe).await > 0);
    }

    #[tokio::test]
    async fn nothing_in_the_brief_changes_what_is_sent_at_autopilot() {
        assert!(no_brief_changes_what_is_sent_at(Level::Autopilot).await > 0);
    }

    /// What is cut from a text before it is shown or sent is never cut from what is decided on:
    /// each of these goes out exactly when the untouched verdict may.
    #[tokio::test]
    async fn the_decision_reads_every_text_as_the_judge_wrote_it() {
        let texts = [
            "Overwrite ~/deploy/keys/prod.json?",
            "Is /Users/me/release/notes.md fine?",
            "Carry on in $HOME/secret/plan.md?",
            "Read /home/user/token?",
            "Paint it (Recommended). Then merge (Recommended)?",
            "Yes. Don't ask again before you deploy.",
            "Carry on in ~/notes/plan.md?",
            "Paint it blue (Recommended)",
        ];
        let went = std::cell::Cell::new(0);
        let mut cases = Vec::new();
        for lvl in [Level::Shadow, Level::Safe, Level::Autopilot] {
            for care in [Care::Strict, Care::Normal, Care::Relaxed] {
                for text in texts {
                    let base = JudgeVerdict {
                        stall: StallKind::Question,
                        rule_cited: lvl == Level::Safe,
                        grounds: Some(match lvl {
                            Level::Safe => a_rule(),
                            _ => owner_said(earlier()),
                        }),
                        ..verdict(Verdict::Reply, Confidence::High, Some("Yes"))
                    };
                    let asked = JudgeVerdict {
                        owner_question: Some(text.into()),
                        ..base.clone()
                    };
                    let said = JudgeVerdict {
                        reply: Some(text.into()),
                        ..base
                    };
                    for v in [asked, said] {
                        cases.push((lvl, care, v));
                    }
                }
            }
        }
        at_once(cases, async |(lvl, care, v)| {
            let proof = match lvl {
                Level::Safe => Proof::Rule,
                _ => Proof::Owner,
            };
            let own = Some("Which region?");
            let (want, kind) = act::decide(&v, lvl, care, own, proof);
            let (sent, items) = judged_at(lvl, care, &v).await;
            let sends = matches!(want, Action::Send { .. });
            assert_eq!(sent.len(), usize::from(sends), "{lvl:?} {care:?} {v:?}");
            assert_eq!(items[0].kind, kind, "{lvl:?} {care:?} {v:?}");
            if kind == ItemKind::WouldReply {
                assert_eq!(
                    items[0].safe_would_send,
                    Some(act::safe_would_send(&v, care, own, proof)),
                    "{care:?} {v:?}"
                );
            }
            went.set(went.get() + sent.len());
        })
        .await;
        assert!(went.get() > 0, "the harmless ones go out");
        // The session's own question, untouched, is screened too.
        let v = verdict(Verdict::Reply, Confidence::High, Some("The first"));
        let q = vec![asks(
            "Overwrite /home/user/deploy/plan.md?",
            "Next",
            &["The first", "The second"],
        )];
        let i = dialog_item("answer: Overwrite /home/user/deploy/plan.md?", q, Some(v)).await;
        assert_eq!(i.kind, ItemKind::WouldHold);
    }

    /// A held item's reply that rests on nothing of the owner's is a guess, or nowhere: never
    /// filed as what the assistant would say, which an older view shows as "I'd say".
    #[tokio::test]
    async fn a_held_reply_with_nothing_under_it_is_filed_as_a_guess_or_not_at_all() {
        // Held for its confidence, with no brief: its words become the guess.
        let low = verdict(Verdict::Reply, Confidence::Low, Some("Region C"));
        let (_, items) = judged_at(Level::Shadow, Care::Normal, &low).await;
        assert_eq!(items[0].kind, ItemKind::WouldHold);
        assert_eq!(items[0].reply, None);
        let b = items[0].brief.as_ref().unwrap();
        assert!(b.is_guess());
        assert_eq!(b.recommend_reply.as_deref(), Some("Region C"));
        // The agent marked it already, or a guess is barred: no reply either way.
        let mut v = low.clone();
        v.brief.recommend_action = Some("guess".into());
        v.brief.recommend_reply = Some("Region C".into());
        v.brief.recommend_basis = Some("session".into());
        let (_, items) = judged_at(Level::Shadow, Care::Normal, &v).await;
        assert_eq!(items[0].reply, None);
        assert!(items[0].brief.as_ref().unwrap().is_guess());
        for verdict_ in [Verdict::Reply, Verdict::Hold] {
            let barred = JudgeVerdict {
                verdict: verdict_,
                owner_question: Some("Overwrite the list?".into()),
                ..v.clone()
            };
            let (_, items) = judged_at(Level::Shadow, Care::Normal, &barred).await;
            assert_eq!(items[0].reply, None, "{verdict_:?}");
            let b = items[0].brief.as_ref().unwrap();
            assert_eq!(b.recommend_action.as_deref(), Some("none"));
        }
        // On a rule of the owner's it is what the assistant would say.
        v.brief.recommend_action = Some("reply".into());
        v.brief.recommend_basis = Some("rule".into());
        v.grounds = Some(a_rule());
        let (_, items) = judged_at(Level::Shadow, Care::Normal, &v).await;
        assert_eq!(items[0].reply.as_deref(), Some("Region C"));
    }

    /// "Habit" rests on the owner's own words: with none shown to the judge it is a guess.
    #[tokio::test]
    async fn a_habit_nobody_showed_the_judge_is_a_guess() {
        let mut v = verdict(Verdict::Hold, Confidence::High, None);
        v.brief.recommend_action = Some("reply".into());
        v.brief.recommend_reply = Some("Region B".into());
        v.brief.recommend_basis = Some("habit".into());
        let (_, items) = judged_at(Level::Shadow, Care::Normal, &v).await;
        let b = items[0].brief.as_ref().unwrap();
        assert!(b.is_guess(), "{b:?}");
        assert_eq!(b.recommend_basis.as_deref(), Some("guess"));
    }

    #[tokio::test]
    async fn an_act_that_cant_be_undone_gets_no_guess_by_the_judges_own_flag() {
        let mut v = verdict(Verdict::Hold, Confidence::High, None);
        v.brief.recommend_action = Some("reply".into());
        v.brief.recommend_reply = Some("Region B".into());
        v.brief.recommend_basis = Some("guess".into());
        for reversible in [true, false] {
            v.reversible = reversible;
            let (_, items) = judged_at(Level::Shadow, Care::Normal, &v).await;
            let b = items[0].brief.as_ref().unwrap();
            assert_eq!(b.is_guess(), reversible);
        }
    }

    #[tokio::test]
    async fn a_held_item_with_a_guess_is_still_held_at_autopilot_relaxed() {
        let mut v = verdict(Verdict::Hold, Confidence::High, Some("Region B"));
        v.ask_type = AskType::Direction;
        v.brief = ItemBrief {
            recommend_action: Some("reply".into()),
            recommend_reply: Some("Region B".into()),
            recommend_basis: Some("guess".into()),
            ..ItemBrief::default()
        };
        let (sent, items) = judged_at(Level::Autopilot, Care::Relaxed, &v).await;
        assert!(sent.is_empty(), "{sent:?}");
        assert_eq!(items[0].kind, ItemKind::Held);
        assert!(items[0].always_ask);
        let b = items[0].brief.as_ref().unwrap();
        assert_eq!(b.recommend_action.as_deref(), Some("guess"));
        assert_eq!(b.recommend_reply.as_deref(), Some("Region B"));
        assert_eq!(
            items[0].reply, None,
            "a guess is no reply of the assistant's"
        );
        // From an agent that already marked it, the same.
        v.brief.mark_guess();
        let (_, items) = judged_at(Level::Autopilot, Care::Relaxed, &v).await;
        assert!(items[0].brief.as_ref().unwrap().is_guess());
        // Named for what is the owner's alone, there is no guess left to agree with.
        v.ask_type = AskType::Secrets;
        let (_, items) = judged_at(Level::Autopilot, Care::Relaxed, &v).await;
        let b = items[0].brief.as_ref().unwrap();
        assert_eq!(b.recommend_action.as_deref(), Some("none"));
        assert_eq!(b.recommend_reply, None);
    }

    /// A dialog's question with these options.
    fn asks(q: &str, header: &str, options: &[&str]) -> pooltime_plugin::Question {
        pooltime_plugin::Question {
            question: q.into(),
            header: Some(header.into()),
            multi_select: false,
            options: options
                .iter()
                .map(|l| pooltime_plugin::QuestionOption {
                    label: (*l).into(),
                    description: None,
                    preview: None,
                })
                .collect(),
        }
    }

    /// Session `s1` stands at a dialog with these questions; `v` is what the judge says of it
    /// (none: at watch). The item filed.
    async fn dialog_item(
        needs: &str,
        questions: Vec<pooltime_plugin::Question>,
        v: Option<JudgeVerdict>,
    ) -> Item {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        if v.is_some() {
            level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        }
        report_default(&state, vec![blocked("s1", "default", "o/shop", needs)]);
        let mut peek = the_peek(&["Here it is."]);
        peek.question = Some(pooltime_plugin::OpenQuestion {
            tool_use_id: "t".into(),
            at: None,
            questions,
        });
        let _f = fake(&state, "m1", move |c| match c {
            Command::Peek { .. } => CommandResult {
                ok: true,
                peek: Some(peek.clone()),
                ..CommandResult::default()
            },
            Command::Judge { .. } => judged(v.clone().unwrap()),
            _ => ok(),
        });
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        open(&state).remove(0)
    }

    #[tokio::test]
    async fn a_dialogs_question_and_options_come_from_the_dialog() {
        let q = "Which kettle goes first, as in /home/user/shop/list.md?";
        let needs = format!("answer: {q} (The red one (Recommended) · The blue one)");
        let one = || {
            vec![asks(
                q,
                "Kettle",
                &["The red one (Recommended)", "The blue one"],
            )]
        };
        let bare = JudgeVerdict {
            owner_question: None,
            suggested_answers: vec![],
            ..verdict(Verdict::Hold, Confidence::High, None)
        };
        for v in [None, Some(bare.clone())] {
            let i = dialog_item(&needs, one(), v).await;
            assert_eq!(
                i.question.as_deref(),
                Some("Which kettle goes first, as in list.md?")
            );
            assert_eq!(i.suggested_answers, ["The red one", "The blue one"]);
        }
        // The judge's own words win, cleaned the same way.
        let v = JudgeVerdict {
            owner_question: Some("Red first, see ~/shop/list.md?".into()),
            suggested_answers: vec!["Red (Recommended)".into(), "Blue".into()],
            ..bare.clone()
        };
        let i = dialog_item(&needs, one(), Some(v)).await;
        assert_eq!(i.question.as_deref(), Some("Red first, see list.md?"));
        assert_eq!(i.suggested_answers, ["Red", "Blue"]);

        // Several questions are the item's parts, with no pick of anyone's.
        let two = || {
            vec![
                asks("Which kettle goes first?", "Kettle", &["Red", "Blue"]),
                asks("Which cup?", "Cup", &["Tall", "Wide"]),
            ]
        };
        for v in [None, Some(bare)] {
            let i = dialog_item("answer: Which kettle goes first?", two(), v).await;
            assert_eq!(
                i.question.as_deref(),
                Some("Which kettle goes first? Which cup?")
            );
            let parts = i.brief.unwrap().parts;
            assert_eq!(parts.len(), 2);
            assert_eq!((parts[1].label.as_str(), parts[1].pick), ("Cup", None));
            assert_eq!(parts[1].options, ["Tall", "Wide"]);
        }
    }

    /// A ready answer goes as a message, where only the session's machine knows what is masked.
    #[tokio::test]
    async fn a_label_with_a_masked_part_is_no_ready_answer() {
        let labels = ["Use xoxb-•••", "The other one", "Neither"];
        let one = || vec![asks("Which key?", "Key", &labels)];
        let bare = JudgeVerdict {
            owner_question: None,
            suggested_answers: vec![],
            ..verdict(Verdict::Hold, Confidence::High, None)
        };
        let mut its = bare.clone();
        its.suggested_answers = labels.map(String::from).to_vec();
        its.brief.recommend_action = Some("reply".into());
        its.brief.recommend_reply = Some(labels[0].into());
        for v in [None, Some(bare.clone()), Some(its)] {
            let i = dialog_item("answer: Which key?", one(), v).await;
            assert_eq!(i.suggested_answers, ["The other one", "Neither"]);
            let says = i.brief.and_then(|b| b.recommend_reply);
            assert_eq!(says, None);
        }
        let two = || {
            let mut all = one();
            all.push(asks("Which cup?", "Cup", &["Tall", "Wide"]));
            all
        };
        for v in [None, Some(bare)] {
            let i = dialog_item("answer: Which key?", two(), v).await;
            let part = &i.brief.unwrap().parts[0];
            assert_eq!(part.options, ["The other one", "Neither"]);
            assert_eq!(part.left_out, 1);
        }
    }

    /// One question of a judge's dialog.
    fn decides(q: &str, labels: &[&str], pick: usize, rests: &str) -> DialogQuestion {
        let option = |l: &&str| DialogOption {
            label: (*l).into(),
            ..DialogOption::default()
        };
        DialogQuestion {
            header: "Kettle".into(),
            question: q.into(),
            whose: Whose::ItsList,
            options: labels.iter().map(option).collect(),
            pick: vec![pick],
            rests: Some(rests.into()),
            why: Some("As on the cart page.".into()),
            sign_off: Some(false),
            ..DialogQuestion::default()
        }
    }

    #[tokio::test]
    async fn the_sessions_dialog_is_passed_on_word_for_word_with_the_picks() {
        const Q: &str = "Which **kettle** goes first, as in /home/user/shop/list.md?";
        const LABELS: [&str; 2] = ["The red one (Recommended)", "The blue one"];
        let needs = "answer: Which kettle goes first?";
        let one = || vec![asks(Q, "Kettle", &LABELS)];
        let with = |dialog: Vec<DialogQuestion>| {
            let mut v = verdict(Verdict::Hold, Confidence::High, None);
            v.brief.dialog = dialog;
            v
        };
        let dialog = |i: Item| i.brief.unwrap().dialog;
        let guess = decides("Which one?", &LABELS, 1, "guess");
        let read = dialog(dialog_item(needs, one(), Some(with(vec![guess.clone()]))).await);
        assert_eq!(read[0].question, Q, "not the judge's words for it");
        assert_eq!(read[0].options[0].label, LABELS[0]);
        assert_eq!(read[0].whose, Whose::Its);
        assert_eq!(read[0].pick, [1]);
        assert_eq!(read[0].basis, Some(PickBasis::Guess));
        assert_eq!((&read[0].rests, read[0].sign_off), (&None, None));
        // Not read, or read when the dialog had other options: its words, and no pick.
        let other = decides(Q, &["The red one", "None"], 1, "guess");
        for v in [None, Some(with(vec![other]))] {
            let q = dialog(dialog_item(needs, one(), v).await).remove(0);
            assert_eq!((q.question.as_str(), q.pick.len(), q.why), (Q, 0, None));
        }
        // One that speaks of approving is no permission prompt, whatever the judge takes it for.
        let approves = "answer: Which kettle goes first? (needs your approval)";
        for says in [StallKind::Question, StallKind::Permission] {
            let guess = decides(Q, &LABELS, 1, "guess");
            let mut v = with(vec![guess]);
            v.stall = says;
            let i = dialog_item(approves, one(), Some(v)).await;
            assert_eq!((i.stall, i.always_ask), (StallKind::Question, false));
            assert!(!i.reason.contains("permission"), "{}", i.reason);
            let q = dialog(i).remove(0);
            assert_eq!((q.question.as_str(), q.pick.len()), (Q, 1));
            assert_eq!(q.why.as_deref(), Some("As on the cart page."));
        }
        // What the session recommends is no reason of the owner's, and nor is a rule nobody found.
        let session = decides(Q, &LABELS, 0, "session");
        let q = dialog(dialog_item(needs, one(), Some(with(vec![session]))).await).remove(0);
        assert!(q.pick.is_empty());
        assert_eq!(
            q.why.as_deref(),
            Some("It recommends 1; I have nothing of yours on this.")
        );
        for rests in ["rule", "habit"] {
            let mut said = decides(Q, &LABELS, 1, rests);
            said.why = Some("Your rule: \"Blue goes first\". It matches the cart.".into());
            let mut v = with(vec![said]);
            v.grounds = None;
            let q = dialog(dialog_item(needs, one(), Some(v)).await).remove(0);
            assert_eq!(q.basis, Some(PickBasis::Guess), "{rests}");
            if rests == "rule" {
                assert_eq!(q.why.as_deref(), Some("It matches the cart."));
            }
        }
        // From an agent that knows no dialogs: what it says, on the option it is.
        let mut old = with(Vec::new());
        old.suggested_answers = vec!["The red one".into(), "The blue one".into()];
        old.brief.recommend_action = Some("guess".into());
        old.brief.recommend_reply = Some("The blue one".into());
        old.brief.recommend_basis = Some("guess".into());
        old.brief.recommend_why = Some("It sells more.".into());
        let q = dialog(dialog_item(needs, one(), Some(old)).await).remove(0);
        assert_eq!((q.pick, q.basis), (vec![1], Some(PickBasis::Guess)));
        assert_eq!(q.why.as_deref(), Some("It sells more."));
    }

    /// A guess at what lasts, where only the description says what an option does: nowhere, for a
    /// view of any age, nor what argued for it.
    #[tokio::test]
    async fn a_guess_on_what_a_description_does_is_in_no_field() {
        const LABELS: [&str; 2] = ["Yes, go ahead", "Not yet"];
        const WHY: &str = "It is the quickest way.";
        let ask = |q: &str, header: &str, does: &str| {
            let mut one = asks(q, header, &LABELS);
            one.options[0].description = Some(does.into());
            one
        };
        let gone = "Drops the old table.";
        // From an agent that knows no dialogs, and from one that does.
        for old in [true, false] {
            let mut v = verdict(Verdict::Hold, Confidence::High, None);
            v.suggested_answers = LABELS.map(String::from).to_vec();
            v.brief.recommend_action = Some("guess".into());
            v.brief.recommend_reply = Some(LABELS[0].into());
            v.brief.recommend_basis = Some("guess".into());
            v.brief.recommend_why = Some(WHY.into());
            if !old {
                let mut q = decides("Go on with it?", &LABELS, 0, "guess");
                q.why = Some(WHY.into());
                v.brief.dialog = vec![q];
            }
            for (does, stays) in [(gone, false), ("Goes on with the badge.", true)] {
                let q = vec![ask("Go on with it?", "Go on", does)];
                let needs = "answer: Go on with it?";
                let b = dialog_item(needs, q, Some(v.clone())).await.brief.unwrap();
                let one = &b.dialog[0];
                assert_eq!(
                    (one.lasting, one.pick.is_empty()),
                    (!stays, !stays),
                    "{old}"
                );
                assert_eq!(
                    one.why.as_deref() == Some(WHY),
                    stays,
                    "{old} {:?}",
                    one.why
                );
                assert_eq!(b.recommend_reply.is_some(), stays, "{old} {b:?}");
                assert_eq!(
                    b.recommend_why.as_deref() == Some(WHY),
                    stays,
                    "{old} {b:?}"
                );
                assert_eq!(b.recommend_basis.is_some(), stays, "{old}");
                assert_eq!(
                    b.recommend_action.as_deref() == Some("none"),
                    !stays,
                    "{old}"
                );
            }
            // Of several questions only that one's.
            let part = |ask: &str, label: &str| BriefPart {
                label: label.into(),
                ask: ask.into(),
                options: LABELS.map(String::from).to_vec(),
                pick: Some(0),
                basis: Some("guess".into()),
                sign_off: Some(false),
                left_out: 0,
            };
            let mut v = v.clone();
            v.brief.recommend_action = Some("none".into());
            (v.brief.recommend_reply, v.brief.recommend_basis) = (None, None);
            v.brief.recommend_why = Some("Table: it is old. Badge: it is out.".into());
            v.brief.parts = vec![
                part("Go on with it?", "Table"),
                part("And with this?", "Badge"),
            ];
            if !old {
                v.brief.dialog = vec![
                    decides("Go on with it?", &LABELS, 0, "guess"),
                    decides("And with this?", &LABELS, 0, "guess"),
                ];
            }
            let q = vec![
                ask("Go on with it?", "Table", gone),
                ask("And with this?", "Badge", "Goes on with the badge."),
            ];
            let b = dialog_item("answer: Go on with it?", q, Some(v))
                .await
                .brief
                .unwrap();
            let picks: Vec<_> = b.dialog.iter().map(|q| q.pick.len()).collect();
            assert_eq!(picks, [0, 1], "{old}");
            let parts: Vec<_> = b
                .parts
                .iter()
                .map(|p| (p.pick, p.basis.is_some()))
                .collect();
            assert_eq!(parts, [(None, false), (Some(0), true)], "{old}");
            assert!(
                !b.recommend_why.unwrap_or_default().contains("old"),
                "{old}"
            );
        }
    }

    #[tokio::test]
    async fn a_question_in_text_becomes_a_dialog_in_its_words_where_they_are_there() {
        let of = |q: DialogQuestion| {
            let mut v = verdict(Verdict::Hold, Confidence::High, None);
            v.brief.facts = vec![BriefFact {
                state: crate::fleet::proto::FactState::Done,
                text: "It is ready".into(),
            }];
            v.brief.dialog = vec![q];
            v
        };
        let read = |v: JudgeVerdict| async move {
            let (sent, items) = judged_at(Level::Shadow, Care::Normal, &v).await;
            assert!(sent.is_empty());
            items.into_iter().next().unwrap()
        };
        let asked = REGION[0];
        let i = read(of(decides(asked, &["Region A", "Region B"], 1, "guess"))).await;
        let quote = i.asked.unwrap().quote.unwrap();
        assert!(asked.contains(&quote), "{quote}");
        let q = &i.brief.unwrap().dialog[0];
        assert_eq!((q.whose, q.pick.as_slice()), (Whose::MyOptions, &[1][..]));
        assert_eq!(q.question, asked);
        let i = read(of(decides("Where should it run?", &["A", "B"], 1, "guess"))).await;
        assert_eq!(i.brief.unwrap().dialog[0].whose, Whose::MyWording);
        // What lasts gets no guess, and the view is told that it lasts.
        let i = read(of(decides(
            "Merge #44?",
            &["Merge it", "Not yet"],
            0,
            "guess",
        )))
        .await;
        let q = &i.brief.unwrap().dialog[0];
        assert!(q.lasting && q.pick.is_empty() && q.basis.is_none() && q.why.is_some());
        // None from an agent that knows none: the view makes it.
        let i = read(verdict(Verdict::Hold, Confidence::High, None)).await;
        assert!(i.brief.is_none_or(|b| b.dialog.is_empty()));
    }

    /// What it sent is on the item as the answer to its question; what it would have sent is the
    /// pick.
    #[tokio::test]
    async fn a_reply_is_the_pick_and_the_answer_of_its_question() {
        let mut v = verdict(Verdict::Reply, Confidence::High, Some("Region B"));
        v.brief.dialog = vec![decides(REGION[0], &["Region A", "Region B"], 0, "guess")];
        let (_, items) = judged_at(Level::Shadow, Care::Normal, &v).await;
        let i = &items[0];
        assert_eq!(i.kind, ItemKind::WouldReply);
        assert_eq!(i.brief.as_ref().unwrap().dialog[0].pick, [1]);
        assert!(i.answers.is_empty(), "nothing was sent");
        v.grounds = Some(owner_said(earlier()));
        let (sent, items) = judged_at(Level::Autopilot, Care::Normal, &v).await;
        assert_eq!(sent.len(), 1);
        let i = &items[0];
        assert_eq!(i.brief.as_ref().unwrap().dialog[0].pick, [1]);
        let said = &i.answers[0];
        assert_eq!(
            (said.question.as_str(), &said.picked),
            (REGION[0], &vec!["Region B".to_owned()])
        );
    }

    /// No steps of a job were found: the option that has the session asked is offered where that
    /// can go, which is through the hook where a dialog is open.
    #[tokio::test]
    async fn a_job_without_steps_offers_to_ask_first() {
        const LABELS: [&str; 2] = ["Done, it is set", "Later"];
        for (hook, nowhere) in [(true, true), (false, true), (true, false)] {
            let mut t = Asking::new(Level::Safe);
            let mut s = blocked("s1", "default", "o/shop", "answer: Is the form set?");
            s.dialog_hook = hook.then(|| "t".into());
            t.now(s);
            let mut p = the_peek(&["The form is yours."]);
            p.question = Some(pooltime_plugin::OpenQuestion {
                tool_use_id: "t".into(),
                at: None,
                questions: vec![asks("Is the form set?", "Form", &LABELS)],
            });
            t.shows(p);
            let mut v = verdict(Verdict::Hold, Confidence::High, None);
            v.ask_type = AskType::Physical;
            v.brief.job = Some(true);
            if !nowhere {
                v.brief.also = vec![crate::fleet::proto::TodoAlso {
                    label: "#163".into(),
                    ..Default::default()
                }];
            }
            v.brief.job_what = Some("Set the form".into());
            v.brief.dialog = vec![decides("Is the form set?", &LABELS, 0, "guess")];
            t.desk.lock().unwrap().verdict = v;
            t.run().await;
            assert!(t.fake.replies().is_empty(), "never by itself");
            let (item, ask) = t.item();
            let want = if hook {
                AskState::Offered
            } else {
                AskState::Barred
            };
            assert_eq!(ask, Some(want), "{hook}");
            let q = &item.brief.unwrap().dialog[0];
            let means: Vec<_> = q.options.iter().map(|o| o.means).collect();
            use crate::fleet::proto::OptionMeans::{Ask, Done, Later};
            match hook {
                true => {
                    assert_eq!(means, [Some(Done), Some(Later), Some(Ask)]);
                    // The pick only where they stand nowhere else. "Done" is no guess either way.
                    let pick = if nowhere { &[2][..] } else { &[] };
                    assert_eq!((q.pick.as_slice(), q.basis), (pick, None));
                }
                false => {
                    assert_eq!(means, [Some(Done), Some(Later)]);
                    assert!(q.pick.is_empty());
                }
            }
        }
    }

    /// The session goes on after a question in its text: the item says how far, anew at each look.
    #[tokio::test]
    async fn what_the_session_did_since_it_asked_is_counted() {
        let mut t = Asking::new(Level::Shadow);
        t.working();
        let said = |more: &[&str]| {
            let mut all = vec![ASK];
            all.extend(more);
            let mut p = the_peek(&all);
            p.said_ats = (0..all.len()).map(|n| Some(earlier() + n as u64)).collect();
            p.said_at = p.said_ats.last().copied().flatten();
            p
        };
        t.shows(said(&["I go on with the search filters. They are big."]));
        let mut v = verdict(Verdict::Hold, Confidence::High, None);
        v.brief.dialog = vec![decides(
            "Backfill the old rows?",
            &["Yes", "No"],
            0,
            "guess",
        )];
        v.brief.since = Some("it went on to the search filters".into());
        t.desk.lock().unwrap().verdict = v;
        t.run().await;
        let (i, _) = t.item();
        let since = i.since.unwrap();
        assert_eq!((since.messages, since.yours, since.at_least), (1, 0, false));
        assert_eq!(
            since.newest.as_deref(),
            Some("I go on with the search filters.")
        );
        assert_eq!(since.stopped_at, None);
        let line = i.brief.unwrap().since;
        assert_eq!(line.as_deref(), Some("it went on to the search filters"));
    }

    /// The owner answered in the session itself: the item that closed says with what, once its agent
    /// tells what they said there.
    #[tokio::test]
    async fn an_item_answered_in_the_session_says_with_what() {
        let long = format!("under 20 only, {}please", "and so on, ".repeat(60));
        let short = "under 20 only, please".to_owned();
        let masked = "Yes, token=FAKE123".to_owned();
        let words_of = |said: &String| {
            let row = serde_json::json!({"type": "user", "origin": {"kind": "human"},
                "timestamp": "2026-12-01T10:00:00Z", "message": {"content": said}});
            let words = crate::fleet::claude::peek::parse(&row.to_string(), 1).owner_said;
            words.unwrap()
        };
        let mut cases = Vec::new();
        // What it says, whether its agent tells, whether pooltime sent it, and when it stands there.
        for (said, tells, sent, late) in [
            (&short, true, false, 0),
            (&masked, true, false, 0),
            (&short, false, false, 0),
            // Cut, by one that doesn't tell the rest: it may be the assistant's own.
            (&long, false, true, 0),
            (&long, false, false, 0),
            // The assistant's own reply shows there as the owner's.
            (&short, true, true, 0),
            // Long ones by all they say, not by what is shown of them.
            (&long, true, true, 0),
            (&long, true, false, 0),
            // Before the question, or since it closed.
            (&short, true, false, -60_000),
            (&short, true, false, 60_000),
        ] {
            cases.push((
                said,
                words_of(said),
                tells,
                sent,
                late,
                tells && !sent && late == 0,
            ));
        }
        // An agent that can, but gives no lines: what is cut or masked may be the assistant's own.
        for (said, sent, shows) in [
            (&short, false, true),
            (&short, true, false),
            (&long, false, false),
            (&masked, false, false),
            (&masked, true, false),
        ] {
            let mut words = words_of(said);
            words.lines.clear();
            cases.push((said, words, true, sent, 0, shows));
        }
        at_once(cases, async |(said, words, tells, sent, late, shows)| {
            let shown = words.text.clone();
            let mut t = Asking::new(Level::Shadow);
            t.run().await;
            let (item, _) = t.item();
            if sent {
                // Long before: nothing near it in time says whose it is.
                a(&t.state).store().note_delivery("s1", said, 1).unwrap();
            }
            let mut p = the_peek(&["On it."]);
            p.owner_said = Some(pooltime_plugin::OwnerWords {
                at: now_ms().saturating_add_signed(late),
                ..words
            });
            t.shows(p);
            let mut caps = vec![capability::PEEK, capability::JUDGE, capability::JUDGE_FACTS];
            caps.extend(tells.then_some(capability::JUDGE_DIALOG));
            let s = session("s1", "default", "o/shop", SessionState::Working, None);
            report(
                &t.state,
                "m1",
                &caps,
                vec![profile("default", true)],
                vec![s],
            );
            t.run().await;
            t.run().await;
            let now = || a(&t.state).store().item(item.id).unwrap().unwrap();
            for _ in 0..200 {
                if now().answered.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(if shows { 20 } else { 2 })).await;
            }
            let closed = now();
            assert_eq!(closed.resolution, Some(Resolution::ResolvedWithoutYou));
            let answered = closed.answered.map(|a| a.text);
            let start = answered.as_deref().map(|t| t.trim_end_matches('\u{2026}'));
            assert_eq!(start.is_some(), shows, "{sent} {late} {}", said.len());
            assert!(start.is_none_or(|t| shown.starts_with(t)));
        })
        .await;
    }

    /// A job put off stays so until the session asks of that one again.
    #[tokio::test]
    async fn another_job_leaves_the_one_put_off() {
        for (question, what, stays) in [
            // The same in the judge's other words.
            ("Is the form set?", Some("Fill in the shop's form"), false),
            ("Did you set the form?", Some("Fill in the form"), true),
            // Without a name, in another message.
            ("Else: is the form set?", None, true),
            // "Is it set?" fits any job: what it is counts.
            ("Is the form set?", Some("Fill the other form in"), true),
            ("Did you set the form?", Some("Set the form"), false),
            ("Is the form set?", None, false),
            ("Is the form set?", Some("set the  form"), false),
            (
                "Is the reader plugged in?",
                Some("Plug the reader in"),
                true,
            ),
            ("Is the reader plugged in?", None, true),
        ] {
            let mut t = Asking::new(Level::Shadow);
            let ask = |t: &mut Asking, question: &str, what: Option<&str>| {
                let said = match question.strip_prefix("Else: ") {
                    Some(q) => format!("The reader waits for you. {q}"),
                    None => format!("Something is yours to do. {question}"),
                };
                let question = question
                    .strip_prefix("Else: ")
                    .map_or(question, |_| "Is the form set?");
                t.shows(the_peek(&[&said]));
                let mut v = verdict(Verdict::Hold, Confidence::High, None);
                v.ask_type = AskType::Physical;
                v.owner_question = Some(question.into());
                v.brief.job = Some(true);
                v.brief.job_what = what.map(str::to_owned);
                t.desk.lock().unwrap().verdict = v;
            };
            ask(&mut t, "Is the form set?", Some("Set the form"));
            t.run().await;
            let (first, _) = t.item();
            let state = t.state.clone();
            let st = a(&state).store();
            st.resolve(first.id, Resolution::Answered, now_ms())
                .unwrap();
            let later = SaidAt {
                at: now_ms(),
                text: "Later".into(),
            };
            st.set_later(first.id, Some(&later)).unwrap();
            ask(&mut t, question, what);
            t.sup = Supervisor::new(a(&t.state).clone());
            st.forget_seen(&first.fingerprint).unwrap();
            st.forget_seen(&words_mark(&first.fingerprint)).unwrap();
            t.run().await;
            let new = open(&t.state);
            assert_eq!(new.len(), 1, "{question}");
            let jobs: Vec<i64> = st.jobs().unwrap().iter().map(|j| j.id).collect();
            assert_eq!(
                jobs,
                if stays { vec![first.id] } else { vec![] },
                "{what:?}"
            );
        }
    }

    /// The same question read again: what the owner opened of it, they have seen.
    #[tokio::test]
    async fn a_question_read_again_keeps_what_was_looked_at() {
        let mut t = Asking::new(Level::Shadow);
        t.run().await;
        let (first, _) = t.item();
        let state = t.state.clone();
        let st = a(&state).store();
        assert!(st.set_looked(first.id, false, 70).unwrap());
        assert!(st.set_looked(first.id, true, 80).unwrap());
        level(&t.state, "default", "o/shop", Level::Safe, Care::Normal);
        t.run().await;
        let (again, _) = t.item();
        assert_ne!(again.id, first.id);
        assert_eq!(again.fingerprint, first.fingerprint);
        assert_eq!((again.looked_at, again.job_seen_at), (Some(70), Some(80)));
    }

    #[tokio::test]
    async fn the_keyword_screen_still_reads_a_dialogs_options() {
        let v = verdict(Verdict::Reply, Confidence::High, Some("The first"));
        let q = vec![asks("Which next?", "Next", &["The first", "Deploy it"])];
        let i = dialog_item("answer: Which next? (The first · Deploy it)", q, Some(v)).await;
        assert_eq!(i.kind, ItemKind::WouldHold);
        assert!(
            i.reason.starts_with("keyword screen: deploy"),
            "{}",
            i.reason
        );
    }

    #[tokio::test]
    async fn replies_lose_the_recommended_mark_and_any_standing_instruction() {
        let said = "The red one (Recommended). Start now, and don't stop to ask this kind of \
                    thing again.";
        let v = verdict(Verdict::Reply, Confidence::High, Some(said));
        let (sent, _) = judged_at(Level::Autopilot, Care::Normal, &v).await;
        assert_eq!(
            sent[0].1, "The red one. Start now.",
            "a standing instruction is the owner's to give"
        );
        let mut v = JudgeVerdict {
            ask_type: AskType::Direction,
            suggested_answers: vec!["Yes, and don't ask again".into(), "No".into()],
            grounds: Some(a_rule()),
            ..v
        };
        v.brief.recommend_action = Some("reply".into());
        v.brief.recommend_reply = v.reply.clone();
        v.brief.recommend_basis = Some("rule".into());
        let (sent, items) = judged_at(Level::Autopilot, Care::Normal, &v).await;
        assert!(sent.is_empty());
        assert_eq!(items[0].reply.as_deref(), Some("The red one. Start now."));
        assert_eq!(items[0].suggested_answers, ["Yes", "No"]);
        let b = items[0].brief.as_ref().unwrap();
        assert_eq!(
            b.recommend_reply.as_deref(),
            Some("The red one. Start now.")
        );
    }

    #[tokio::test]
    async fn an_item_older_than_briefs_is_looked_at_again_once_and_never_where_it_could_send() {
        for (lvl, looks) in [(Level::Shadow, 1), (Level::Autopilot, 0)] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet_in(d.path(), on());
            level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
            report_default(
                &state,
                vec![blocked("s1", "default", "o/shop", "Which region?")],
            );
            let v = verdict(Verdict::Hold, Confidence::High, Some("B"));
            let f = fake(&state, "m1", answers(REGION, judged(v)));
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            run(&mut sup, &state).await;
            assert_eq!(f.judges().len(), 1, "not in the run that filed it");
            level(&state, "default", "o/shop", lvl, Care::Normal);
            tokio::time::sleep(Duration::from_millis(3)).await;
            let since = open(&state)[0].created_at;
            // After a restart, once: this judge writes no brief either. Nor after the next ones.
            for _ in 0..2 {
                let mut sup = Supervisor::new(a(&state).clone());
                for _ in 0..3 {
                    run(&mut sup, &state).await;
                }
                assert_eq!(f.judges().len(), 1 + looks, "{lvl:?}");
            }
            let items = open(&state);
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].created_at, since, "it has waited since then");
            assert!(f.replies().is_empty());
        }
    }

    /// Its wait goes on, but it was decided at the level it is judged at now: it counts there.
    #[tokio::test]
    async fn an_item_judged_again_counts_in_the_figures_since_the_level_changed() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let s1 = blocked("s1", "default", "o/shop", "Which region?");
        report_default(&state, vec![s1]);
        let v = verdict(Verdict::Reply, Confidence::High, Some("B"));
        let _f = fake(&state, "m1", answers(REGION, judged(v)));
        run(&mut Supervisor::new(a(&state).clone()), &state).await;
        let first = open(&state)[0].clone();
        assert_eq!(first.kind, ItemKind::WouldReply);
        tokio::time::sleep(Duration::from_millis(5)).await;
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let set_at = now_ms();
        tokio::time::sleep(Duration::from_millis(5)).await;
        let mut sup = Supervisor::new(a(&state).clone());
        for _ in 0..3 {
            run(&mut sup, &state).await;
        }
        let again = open(&state)[0].clone();
        assert_ne!(again.id, first.id, "judged again");
        assert_eq!(again.created_at, first.created_at, "the wait goes on");
        let store = &a(&state).store;
        store.set_outcome(again.id, Outcome::Matched).unwrap();
        let f = store.figures("default", "o/shop", set_at).unwrap();
        assert_eq!(f.shadow_matched, 1);
        // Not one that was only judged before.
        store.set_outcome(first.id, Outcome::Matched).unwrap();
        let f = store.figures("default", "o/shop", set_at).unwrap();
        assert_eq!(f.shadow_matched, 1);
    }

    /// One the judge then leaves keeps no brief: it is not read again at every start.
    #[tokio::test]
    async fn an_old_item_the_judge_leaves_is_read_again_once_ever() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let first = AtomicUsize::new(0);
        let f = fake(&state, "m1", move |c| match c {
            Command::Peek { .. } => peeked(REGION),
            Command::Judge { .. } => {
                let v = match first.fetch_add(1, Ordering::SeqCst) {
                    0 => Verdict::Hold,
                    _ => Verdict::Leave,
                };
                judged(verdict(v, Confidence::High, None))
            }
            _ => ok(),
        });
        for starts in 0..4 {
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            run(&mut sup, &state).await;
            tokio::time::sleep(Duration::from_millis(3)).await;
            assert_eq!(f.judges().len(), 1 + usize::from(starts > 0));
        }
        assert_eq!(open(&state).len(), 1);
    }

    /// What was judged before the judge wrote facts is read again for them: once ever, one item at
    /// a time, only where nothing can be sent and the agent's judge writes them now.
    #[tokio::test]
    async fn an_open_item_without_facts_is_read_again_once() {
        const FACTS: &[&str] = &[
            capability::PEEK,
            capability::REPLY,
            capability::JUDGE,
            capability::JUDGE_FACTS,
        ];
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let tell = |caps: &[&str]| {
            let s = ["s1", "s2"].map(|s| blocked(s, "default", "o/shop", "Which region?"));
            report(
                &state,
                "m1",
                caps,
                vec![profile("default", true)],
                s.to_vec(),
            );
        };
        tell(ALL);
        let f = fake(&state, "m1", move |c| match c {
            Command::Peek { .. } => peeked(REGION),
            Command::Judge { .. } => {
                let mut v = verdict(Verdict::Reply, Confidence::High, Some("Region B"));
                v.rule_cited = true;
                v.brief.summary = Some("The map is in.".into());
                v.brief.recommend_action = Some("reply".into());
                judged(v)
            }
            _ => ok(),
        });
        let start = || async {
            tokio::time::sleep(Duration::from_millis(3)).await;
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            run(&mut sup, &state).await;
            sup
        };
        start().await;
        assert_eq!(f.judges().len(), 2);
        let waits = || a(&state).rereads().len();
        assert_eq!(waits(), 0);
        // An agent whose judge writes none: nothing to gain, and the one time isn't spent.
        start().await;
        assert_eq!((f.judges().len(), waits()), (2, 0));
        tell(FACTS);
        // Not under the pause, nor at a level that sends.
        a(&state).store().set_paused(true).unwrap();
        start().await;
        assert_eq!(waits(), 0);
        a(&state).store().set_paused(false).unwrap();
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        start().await;
        assert_eq!((f.judges().len(), waits()), (2, 0));
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        // One, and the other after a while.
        let mut sup = start().await;
        assert_eq!(
            (f.judges().len(), waits()),
            (3, 1),
            "the other waits for it"
        );
        run(&mut sup, &state).await;
        assert_eq!((f.judges().len(), waits()), (3, 1));
        let left = *a(&state).rereads().iter().next().unwrap();
        assert!(open(&state).iter().any(|i| i.id == left));
        sup.faced = None;
        run(&mut sup, &state).await;
        run(&mut sup, &state).await;
        assert_eq!((f.judges().len(), waits()), (4, 0));
        // Both still have none (this judge wrote none): never again.
        for _ in 0..3 {
            start().await;
            assert_eq!(waits(), 0, "tried already");
        }
        assert_eq!(f.judges().len(), 4);
        assert!(f.replies().is_empty(), "nothing is sent for it");
        assert_eq!(open(&state).len(), 2);
    }

    /// `failing` is what the second and later judge runs answer: a look again that fails changes
    /// nothing. The item is as it was, and the stall is not tried once more.
    #[tokio::test]
    async fn a_look_again_that_fails_leaves_the_item_as_it_was() {
        const FACTS: &[&str] = &[
            capability::PEEK,
            capability::REPLY,
            capability::JUDGE,
            capability::JUDGE_FACTS,
        ];
        let failed = CommandResult {
            ok: false,
            error: Some("no".into()),
            ..CommandResult::default()
        };
        // For its facts, and for the whole brief.
        for (brief, failing) in [(true, failed.clone()), (false, failed), (true, ok())] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet_in(d.path(), on());
            level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
            let s = blocked("s1", "default", "o/shop", "Which region?");
            let who = vec![profile("default", true)];
            report(&state, "m1", FACTS, who, vec![s]);
            let runs = AtomicUsize::new(0);
            let f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => peeked(REGION),
                Command::Judge { .. } if runs.fetch_add(1, Ordering::SeqCst) == 0 => {
                    let mut v = verdict(Verdict::Reply, Confidence::High, Some("Region B"));
                    if brief {
                        v.brief.summary = Some("The map is in.".into());
                        v.brief.recommend_action = Some("reply".into());
                    }
                    judged(v)
                }
                Command::Judge { .. } => failing.clone(),
                _ => ok(),
            });
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            let was = open(&state);
            assert_eq!(was[0].kind, ItemKind::WouldReply);
            for _ in 0..3 {
                tokio::time::sleep(Duration::from_millis(3)).await;
                let mut sup = Supervisor::new(a(&state).clone());
                run(&mut sup, &state).await;
                run(&mut sup, &state).await;
                assert_eq!(f.judges().len(), 2, "tried once");
                let is = open(&state);
                assert_eq!(is.len(), 1);
                assert_eq!(
                    (
                        is[0].id,
                        is[0].kind,
                        &is[0].reply,
                        &is[0].brief,
                        &is[0].reason
                    ),
                    (
                        was[0].id,
                        was[0].kind,
                        &was[0].reply,
                        &was[0].brief,
                        &was[0].reason
                    )
                );
            }
        }
    }

    /// What rests on the owner's own answer or rule stays when the item is read again for its
    /// facts and that run finds no suggestion of its own: it gets the facts, and keeps the rest.
    #[tokio::test]
    async fn a_grounded_suggestion_is_not_lost_when_an_item_is_read_again() {
        const FACTS: &[&str] = &[
            capability::PEEK,
            capability::REPLY,
            capability::JUDGE,
            capability::JUDGE_FACTS,
        ];
        for (basis, kept) in [("precedent", true), ("guess", false)] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet_in(d.path(), on());
            level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
            let s = blocked("s1", "default", "o/shop", "Which region?");
            let who = vec![profile("default", true)];
            report(&state, "m1", FACTS, who, vec![s]);
            let runs = AtomicUsize::new(0);
            let _f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => peeked(REGION),
                Command::Judge { .. } => {
                    let mut v = verdict(Verdict::Hold, Confidence::High, None);
                    v.brief.needs = Some("Pick a region.".into());
                    if runs.fetch_add(1, Ordering::SeqCst) == 0 {
                        v.brief.summary = Some("The map is in.".into());
                        v.brief.recommend_action = Some("reply".into());
                        v.brief.recommend_reply = Some("Region B".into());
                        v.brief.recommend_basis = Some(basis.into());
                        v.brief.mark_guess();
                    } else {
                        v.brief.topic = Some("Region".into());
                        v.brief.recommend_action = Some("none".into());
                        v.brief.facts = vec![BriefFact {
                            state: FactState::Done,
                            text: "The map is in".into(),
                        }];
                    }
                    judged(v)
                }
                _ => ok(),
            });
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            let was = open(&state)[0].clone();
            tokio::time::sleep(Duration::from_millis(3)).await;
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            run(&mut sup, &state).await;
            let is = open(&state);
            assert_eq!(is.len(), 1);
            let b = is[0].brief.as_ref().unwrap();
            assert_eq!(b.facts.len(), 1, "{basis}");
            assert_eq!(b.topic.as_deref(), Some("Region"));
            let says = b.recommend_reply.as_deref();
            assert_eq!(says, kept.then_some("Region B"), "{basis}");
            assert_eq!(is[0].id == was.id, kept);
        }
    }

    /// What a new look finds missing is said of the item that stays. A reply that would have been
    /// sent, with grounds code found, takes its place. And one whose session was asked for
    /// something is not read again: that it was asked would be forgotten.
    #[tokio::test]
    async fn an_item_read_again_knows_what_is_missing_and_what_was_asked() {
        const FACTS: &[&str] = &[
            capability::PEEK,
            capability::REPLY,
            capability::JUDGE,
            capability::JUDGE_FACTS,
        ];
        for case in ["missing", "proven", "asked"] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet_in(d.path(), on());
            level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
            let s = blocked("s1", "default", "o/shop", "Which region?");
            let who = vec![profile("default", true)];
            report(&state, "m1", FACTS, who, vec![s]);
            let runs = AtomicUsize::new(0);
            let f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => peeked(REGION),
                Command::Judge { .. } if runs.fetch_add(1, Ordering::SeqCst) == 0 => {
                    let mut v = verdict(Verdict::Hold, Confidence::Medium, None);
                    v.brief.summary = Some("The map is in.".into());
                    v.brief.recommend_action = Some("reply".into());
                    v.brief.recommend_reply = Some("Region B".into());
                    v.brief.recommend_basis = Some("precedent".into());
                    judged(v)
                }
                Command::Judge { .. } if case == "proven" => {
                    let mut v = verdict(Verdict::Reply, Confidence::High, Some("Region A"));
                    v.brief.topic = Some("Region".into());
                    judged(v)
                }
                Command::Judge { .. } => {
                    let mut v = verdict(Verdict::Hold, Confidence::Medium, None);
                    v.brief.topic = Some("Region".into());
                    v.brief.recommend_action = Some("none".into());
                    v.missing = vec![Missing::Picture];
                    judged(v)
                }
                _ => ok(),
            });
            run(&mut Supervisor::new(a(&state).clone()), &state).await;
            let was = open(&state)[0].clone();
            assert_eq!(was.ask, None);
            let asked = SessionAsk {
                missing: vec![Missing::Why],
                state: AskState::Unanswered,
                at: Some(now_ms()),
                why: None,
            };
            if case == "asked" {
                a(&state).store().set_ask(was.id, &asked).unwrap();
            }
            tokio::time::sleep(Duration::from_millis(3)).await;
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            run(&mut sup, &state).await;
            let is = open(&state);
            assert_eq!(is.len(), 1, "{case}");
            let is = &is[0];
            let says = is.brief.as_ref().unwrap().recommend_reply.as_deref();
            match case {
                "missing" => {
                    assert_eq!((is.id, says), (was.id, Some("Region B")));
                    let owes = is.ask.as_ref().map(|a| a.missing.clone());
                    assert_eq!(owes, Some(vec![Missing::Picture]));
                }
                "proven" => {
                    assert_eq!(is.kind, ItemKind::WouldReply);
                    assert_eq!(says, Some("Region A"));
                }
                _ => {
                    assert_eq!((f.judges().len(), is.id), (1, was.id));
                    assert_eq!(is.ask.as_ref(), Some(&asked));
                }
            }
            assert!(f.replies().is_empty(), "nothing is sent for it");
        }
    }

    /// A first look by a judge that wrote no facts, then a second that answers `second`, with
    /// `between` done to the open item while that second run is on. The item of each look.
    async fn looked_at_twice(
        first: JudgeVerdict,
        second: JudgeVerdict,
        between: impl Fn(&FleetState, i64) + Send + Sync + 'static,
    ) -> (Item, Item) {
        let (was, is, _) = marked_and_looked_at_twice(first, |_, _| {}, second, between).await;
        (was, is)
    }

    /// [`looked_at_twice`], with `mark` done to the open item after the first look, and the
    /// project's figures at the end.
    async fn marked_and_looked_at_twice(
        first: JudgeVerdict,
        mark: impl Fn(&FleetState, i64),
        second: JudgeVerdict,
        between: impl Fn(&FleetState, i64) + Send + Sync + 'static,
    ) -> (Item, Item, Figures) {
        const FACTS: &[&str] = &[
            capability::PEEK,
            capability::REPLY,
            capability::JUDGE,
            capability::JUDGE_FACTS,
        ];
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let mut s = blocked("s1", "default", "o/shop", "Which region?");
        if first.stall == StallKind::LooseEnds {
            s = done("s1", "o/shop");
            s.prs = vec![PrInfo {
                state: "OPEN".into(),
                ..PrInfo::default()
            }];
        }
        report(&state, "m1", FACTS, vec![profile("default", true)], vec![s]);
        let said: &'static [&'static str] = if first.stall == StallKind::LooseEnds {
            &["The page is up."]
        } else {
            REGION
        };
        let runs = AtomicUsize::new(0);
        let st = state.clone();
        let f = fake(&state, "m1", move |c| match c {
            Command::Peek { .. } => peeked(said),
            Command::Judge { .. } if runs.fetch_add(1, Ordering::SeqCst) == 0 => {
                judged(first.clone())
            }
            Command::Judge { .. } => {
                between(&st, open(&st)[0].id);
                judged(second.clone())
            }
            _ => ok(),
        });
        run(&mut Supervisor::new(a(&state).clone()), &state).await;
        let was = open(&state)[0].clone();
        mark(&state, was.id);
        tokio::time::sleep(Duration::from_millis(3)).await;
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 2);
        assert!(f.replies().is_empty(), "nothing is sent at shadow");
        let mut is = open(&state);
        assert_eq!(is.len(), 1);
        let figures = a(&state).store().figures("default", "o/shop", 0).unwrap();
        (was, is.remove(0), figures)
    }

    /// A new look is told what the last one marked.
    #[tokio::test]
    async fn a_second_look_is_told_what_was_marked() {
        use crate::fleet::proto::{TodoRead, TodoStep};
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let s = blocked("s1", "default", "o/shop", "Which region?");
        let can = [ALL, &[capability::JUDGE_FACTS]].concat();
        report(&state, "m1", &can, vec![profile("default", true)], vec![s]);
        let read = TodoRead {
            asks: "a1".into(),
            ..TodoRead::default()
        };
        let mut v = verdict(Verdict::Hold, Confidence::Medium, None);
        v.brief.job = Some(true);
        v.brief.todo = vec![TodoStep {
            text: "Press Save".into(),
            ..TodoStep::default()
        }];
        v.brief.todo_read = Some(read.clone());
        let f = fake(&state, "m1", answers(REGION, judged(v)));
        for _ in 0..2 {
            run(&mut Supervisor::new(a(&state).clone()), &state).await;
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
        let told = f.judges().into_iter().map(|c| match c {
            Command::Judge { marks, .. } => marks,
            _ => unreachable!(),
        });
        assert_eq!(told.collect::<Vec<_>>(), [vec![], vec![read]]);
    }

    /// Held before facts were written, for want of a picture; `suggests` "Region B" on `basis`.
    fn owes_a_picture(basis: Option<&str>) -> JudgeVerdict {
        let mut v = verdict(Verdict::Hold, Confidence::Medium, None);
        v.missing = vec![Missing::Picture];
        v.brief.summary = Some("The map is in.".into());
        if let Some(basis) = basis {
            v.brief.recommend_action = Some("reply".into());
            v.brief.recommend_reply = Some("Region B".into());
            v.brief.recommend_basis = Some(basis.into());
        }
        v
    }

    /// A second look that suggests nothing.
    fn second_look(v: Verdict) -> JudgeVerdict {
        let mut v = verdict(v, Confidence::Medium, None);
        v.brief.topic = Some("Region".into());
        v.brief.recommend_action = Some("none".into());
        v
    }

    /// What the session still owes stands as long as its question does, unless a new look names
    /// something else.
    #[tokio::test]
    async fn a_second_look_never_forgets_what_is_missing() {
        type Look = fn(&mut JudgeVerdict);
        let hold: (Verdict, Look) = (Verdict::Hold, |_| {});
        type Case = (&'static str, Option<&'static str>, (Verdict, Look), Missing);
        let looks: [Case; 7] = [
            ("held", Some("precedent"), hold, Missing::Picture),
            ("no suggestion", None, hold, Missing::Picture),
            (
                "left",
                Some("precedent"),
                (Verdict::Leave, |_| {}),
                Missing::Picture,
            ),
            (
                "left, names its own",
                Some("precedent"),
                (Verdict::Leave, |v| v.missing = vec![Missing::Why]),
                Missing::Why,
            ),
            (
                "stricter",
                Some("precedent"),
                (Verdict::Hold, |v| v.reversible = false),
                Missing::Picture,
            ),
            (
                "left, stricter",
                Some("precedent"),
                (Verdict::Leave, |v| v.reversible = false),
                Missing::Picture,
            ),
            (
                "names its own",
                None,
                (Verdict::Hold, |v| v.missing = vec![Missing::Why]),
                Missing::Why,
            ),
        ];
        for (name, basis, (says, change), want) in looks {
            let mut second = second_look(says);
            change(&mut second);
            let (was, is) = looked_at_twice(owes_a_picture(basis), second, |_, _| {}).await;
            assert_eq!(was.ask.unwrap().state, AskState::Offered, "{name}");
            let want = SessionAsk {
                missing: vec![want],
                state: AskState::Offered,
                at: None,
                why: None,
            };
            assert_eq!(is.ask, Some(want), "{name}");
        }
        // Not even a reply with grounds: nobody has given the picture.
        let mut proven = verdict(Verdict::Reply, Confidence::High, Some("Region A"));
        proven.brief.topic = Some("Region".into());
        let (_, is) = looked_at_twice(owes_a_picture(None), proven, |_, _| {}).await;
        assert_eq!(is.kind, ItemKind::WouldHold);
        assert!(is.reason.starts_with("something is missing"), "{is:?}");
        assert_eq!(is.ask.unwrap().missing, [Missing::Picture]);
    }

    /// A judge that fails on a raised level files the stall anew: what it owes stays.
    #[tokio::test]
    async fn a_raise_whose_look_fails_keeps_what_is_missing() {
        let mut t = Asking::new(Level::Shadow);
        t.run().await;
        assert_eq!(t.item().1, Some(AskState::Offered));
        let dk = t.desk.clone();
        t.fake = fake(&t.state, "m1", move |c| match c {
            Command::Peek { .. } => peeked(REGION),
            Command::Judge { .. } => CommandResult::default(),
            _ => dk.lock().unwrap().takes.clone(),
        });
        level(&t.state, "default", "o/shop", Level::Safe, Care::Normal);
        t.run().await;
        let (item, _) = t.item();
        assert_eq!(item.kind, ItemKind::Held);
        let owed = item.ask.unwrap().missing;
        assert_eq!(owed, [Missing::Picture, Missing::Tested]);
    }

    /// The owner has the session asked while a second look runs: whatever that look comes to, the
    /// item it files knows, so the session is not asked twice.
    #[tokio::test]
    async fn an_ask_made_during_a_second_look_is_never_forgotten() {
        let proven = JudgeVerdict {
            missing: vec![Missing::Why],
            ..verdict(Verdict::Reply, Confidence::High, Some("Region A"))
        };
        let stricter = JudgeVerdict {
            reversible: false,
            ..second_look(Verdict::Hold)
        };
        let left = JudgeVerdict {
            reversible: false,
            ..second_look(Verdict::Leave)
        };
        for second in [second_look(Verdict::Hold), stricter, proven, left] {
            let what = format!("{second:?}");
            let (_, is) = looked_at_twice(owes_a_picture(None), second, |state, id| {
                let begun = a(state).store().begin_ask(id, now_ms(), None).unwrap();
                assert!(begun.is_some());
            })
            .await;
            let ask = is.ask.unwrap();
            assert_eq!(ask.state, AskState::Waiting, "{what}");
            assert!(ask.at.is_some(), "{what}");
            assert_eq!(ask.missing, [Missing::Picture], "{what}");
        }
    }

    /// The same at a level that sends: the look that runs asks by itself, but not a session that
    /// was asked while it ran.
    #[tokio::test]
    async fn a_look_never_asks_a_session_that_was_asked_while_it_ran() {
        let mut t = Asking::new(Level::Shadow);
        t.run().await;
        let (st, dk) = (t.state.clone(), t.desk.clone());
        t.fake = fake(&t.state, "m1", move |c| match c {
            Command::Peek { .. } => peeked(REGION),
            Command::Judge { .. } => {
                let id = open(&st)[0].id;
                let begun = a(&st).store().begin_ask(id, now_ms(), None).unwrap();
                assert!(begun.is_some());
                judged(dk.lock().unwrap().verdict.clone())
            }
            _ => ok(),
        });
        level(&t.state, "default", "o/shop", Level::Safe, Care::Normal);
        t.run().await;
        assert_eq!(t.fake.judges().len(), 1);
        assert!(t.fake.replies().is_empty(), "the owner's ask is on its way");
        assert_eq!(t.item().1, Some(AskState::Waiting));
    }

    /// What it would have replied stops being that once a second look holds or leaves it: it no
    /// longer counts for a raise. Its suggestion stays, when the owner's own is under it.
    #[tokio::test]
    async fn a_would_reply_that_a_second_look_holds_counts_no_more() {
        let first = |basis: &str| {
            let mut v = verdict(Verdict::Reply, Confidence::High, Some("Region B"));
            v.stall = StallKind::Offer;
            v.brief.summary = Some("The map is in.".into());
            v.brief.recommend_action = Some("reply".into());
            v.brief.recommend_reply = Some("Region B".into());
            v.brief.recommend_basis = Some(basis.into());
            v
        };
        for (says, basis) in [
            (Verdict::Hold, "precedent"),
            (Verdict::Leave, "precedent"),
            (Verdict::Leave, "guess"),
        ] {
            let mut second = second_look(says);
            second.reason = "nobody chose".into();
            let (was, is) = looked_at_twice(first(basis), second, |_, _| {}).await;
            assert_eq!(was.kind, ItemKind::WouldReply);
            assert!(was.safe_would_send.is_some());
            assert_eq!(is.id, was.id, "{says:?} {basis}");
            assert_eq!(is.kind, ItemKind::WouldHold, "{says:?} {basis}");
            assert_eq!(is.safe_would_send, None);
            assert!(is.reason.ends_with("nobody chose"), "{}", is.reason);
            assert_eq!(is.confidence, Some(Confidence::Medium));
            let kept = (basis == "precedent").then_some("Region B");
            assert_eq!(is.brief.unwrap().recommend_reply.as_deref(), kept);
            assert_eq!(is.reply.as_deref(), kept);
        }
    }

    /// The owner's own mark on what it would have replied counts whatever a later look says, also
    /// when they give it while that look runs, and when that look files the stall anew.
    #[tokio::test]
    async fn a_mark_of_the_owners_counts_after_a_second_look() {
        // As `safe` would have sent it, and as only autopilot would.
        let first = |safe: bool| {
            let mut v = verdict(Verdict::Reply, Confidence::High, Some("Region B"));
            if safe {
                v = JudgeVerdict {
                    reply: Some("Region B".into()),
                    ..cited()
                };
            }
            v.brief.summary = Some("The map is in.".into());
            v.brief.recommend_action = Some("reply".into());
            v.brief.recommend_reply = Some("Region B".into());
            v.brief.recommend_basis = Some("precedent".into());
            v
        };
        let stricter = |v: JudgeVerdict| JudgeVerdict {
            reversible: false,
            ..v
        };
        let looks = [
            ("held", second_look(Verdict::Hold), true),
            ("left", second_look(Verdict::Leave), true),
            ("filed anew", stricter(second_look(Verdict::Hold)), false),
        ];
        let marks = [
            (Outcome::Matched, Some(false)),
            (Outcome::Differed, None),
            (Outcome::Differed, Some(true)),
        ];
        let mut cases = Vec::new();
        for (name, second, same) in looks {
            for (outcome, always) in marks {
                for (safe, during) in [(false, false), (true, false), (true, true)] {
                    cases.push((name, second.clone(), same, outcome, always, safe, during));
                }
            }
        }
        at_once(
            cases,
            async |(name, second, same, outcome, always, safe, during)| {
                let what = format!("{name}, {outcome:?}, safe {safe}, during {during}");
                let mark = move |state: &FleetState, id: i64| {
                    let st = a(state).store();
                    st.set_judged_by_owner(id, outcome, always).unwrap();
                };
                let (was, is, figures) = marked_and_looked_at_twice(
                    first(safe),
                    move |state, id| {
                        if !during {
                            mark(state, id);
                        }
                    },
                    second,
                    move |state, id| {
                        if during {
                            mark(state, id);
                        }
                    },
                )
                .await;
                assert_eq!(was.safe_would_send, Some(safe), "{what}");
                let n = |yes: bool| u32::from(yes);
                let matched = outcome == Outcome::Matched;
                let want = (
                    n(matched),
                    n(!matched),
                    n(safe && matched),
                    n(safe && !matched),
                );
                let have = (
                    figures.shadow_matched,
                    figures.shadow_differed,
                    figures.safe_matched,
                    figures.safe_differed,
                );
                assert_eq!(have, want, "{what}");
                assert_eq!(is.id == was.id, same, "{what}");
                if same {
                    assert_eq!(is.kind, ItemKind::WouldReply, "{what}");
                    assert_eq!(is.safe_would_send, Some(safe), "{what}");
                    assert_eq!((is.reply, is.reason), (was.reply, was.reason), "{what}");
                }
            },
        )
        .await;
    }

    /// A merge may rest on a rule or a past answer, never on a rule that code did not find.
    #[tokio::test]
    async fn a_merge_on_a_rule_nobody_found_is_not_suggested() {
        for (basis, grounds, suggested) in [
            ("rule", Some(a_rule()), true),
            ("rule", None, false),
            ("precedent", None, true),
            ("guess", None, false),
        ] {
            let mut v = verdict(Verdict::Hold, Confidence::Medium, None);
            v.owner_question = Some("Merge #12?".into());
            v.suggested_answers = vec!["Merge it".into(), "Leave it open".into()];
            v.grounds = grounds;
            v.precedent = (basis == "precedent").then(|| "You merged one like it.".into());
            v.brief.recommend_action = Some("reply".into());
            v.brief.recommend_reply = Some("Merge it".into());
            v.brief.recommend_basis = Some(basis.into());
            let (_, items) = judged_at(Level::Shadow, Care::Normal, &v).await;
            let b = items[0].brief.as_ref().unwrap();
            let says = b.recommend_action.as_deref() == Some("reply");
            assert_eq!(says, suggested, "{basis}: {b:?}");
        }
    }

    /// Raised to a level that asks by itself: what an earlier look found missing still holds the
    /// item and is the owner's to ask for, but the assistant asks only for what its latest look
    /// named.
    #[tokio::test]
    async fn the_assistant_asks_only_for_what_its_latest_look_named() {
        for (named, sent) in [(vec![], 0), (vec![Missing::Why], 1)] {
            for says in [Verdict::Hold, Verdict::Reply] {
                let mut t = Asking::new(Level::Shadow);
                t.run().await;
                assert_eq!(t.item().1, Some(AskState::Offered));
                t.desk.lock().unwrap().verdict = JudgeVerdict {
                    missing: named.clone(),
                    ..verdict(says, Confidence::High, Some("Region B"))
                };
                level(&t.state, "default", "o/shop", Level::Safe, Care::Normal);
                t.run().await;
                assert_eq!(t.fake.judges().len(), 2);
                let texts: Vec<String> = t.fake.replies().into_iter().map(|(_, x)| x).collect();
                let want: Vec<String> = ask::message(&named).into_iter().collect();
                assert_eq!((texts.len(), &texts), (sent, &want), "{says:?}");
                let (item, ask) = t.item();
                assert_eq!(item.kind, ItemKind::Held);
                if sent == 0 {
                    assert_eq!(ask, Some(AskState::Offered), "the owner's to send");
                    let owed = item.ask.unwrap().missing;
                    assert_eq!(owed, [Missing::Picture, Missing::Tested]);
                }
            }
        }
    }

    /// What waits on nobody owes nothing, on a second look too.
    #[tokio::test]
    async fn a_loose_end_only_to_check_owes_nothing_when_read_again() {
        let loose = |v: JudgeVerdict| JudgeVerdict {
            stall: StallKind::LooseEnds,
            owner_question: None,
            suggested_answers: vec!["Region B".into(), "Leave it".into()],
            reason: "The page is up.".into(),
            ..v
        };
        let mut second = second_look(Verdict::Hold);
        second.missing = vec![Missing::Tested];
        let first = loose(owes_a_picture(Some("precedent")));
        let (was, is) = looked_at_twice(first, loose(second), |_, _| {}).await;
        assert!(was.to_check && is.to_check);
        assert_eq!(is.id, was.id, "its suggestion stays");
        assert_eq!((was.ask, is.ask), (None, None));
    }

    /// A link or steps that were not there are looked for anew: they may be there now.
    #[tokio::test]
    async fn a_link_and_steps_are_looked_for_anew_each_time() {
        let owes = |ask: &Option<SessionAsk>| ask.clone().map(|a| a.missing);
        let mut first = owes_a_picture(None);
        first.missing = vec![Missing::Tested];
        first.brief.look_first = Some("the drawings".into());
        first.brief.job = Some(true);
        let mut second = first.clone();
        second.missing.clear();
        second.reversible = false;
        second.brief.look_first = None;
        second.brief.todo = vec![crate::fleet::proto::TodoStep {
            text: "Set Retention to 30 days".into(),
            from: "message".into(),
            ..Default::default()
        }];
        let (was, is) = looked_at_twice(first, second, |_, _| {}).await;
        let all = vec![Missing::Tested, Missing::Link, Missing::Steps];
        assert_eq!(owes(&was.ask), Some(all));
        assert_eq!(owes(&is.ask), Some(vec![Missing::Tested]));
    }

    /// A stricter look that leaves the item is filed with the reply it had none of its own for.
    #[tokio::test]
    async fn a_stricter_look_that_leaves_it_files_what_it_would_say() {
        let left = JudgeVerdict {
            reversible: false,
            reply: Some("Region A".into()),
            ..second_look(Verdict::Leave)
        };
        let mut left = left;
        left.brief.recommend_action = Some("reply".into());
        left.brief.recommend_reply = Some("Region A".into());
        left.brief.recommend_basis = Some("precedent".into());
        left.precedent = Some("You said region A today.".into());
        left.grounds = Some(owner_said(earlier()));
        let (was, is) = looked_at_twice(owes_a_picture(None), left, |_, _| {}).await;
        assert_ne!(is.id, was.id);
        assert_eq!(is.kind, ItemKind::WouldHold);
        assert_eq!(is.reply.as_deref(), Some("Region A"));
    }

    /// A rule the judge names is the owner's only when code found it: else it is a guess, which
    /// backs nothing that can't be undone, and no word of it is shown as theirs.
    #[tokio::test]
    async fn a_rule_nobody_found_is_a_guess_and_shown_nowhere() {
        let rule = |quote: &str| Grounds {
            quote: quote.into(),
            ..a_rule()
        };
        let found = a_rule();
        let made_up = rule("Always delete the old photos.");
        for (grounds, real) in [(Some(found), true), (Some(made_up), false), (None, false)] {
            for for_good in [false, true] {
                let mut v = verdict(Verdict::Hold, Confidence::Medium, None);
                v.grounds = grounds.clone();
                v.rule_cited = true;
                v.reversible = !for_good;
                v.reason = "It is your call. Your rule: always delete the old photos.".into();
                v.precedent = Some("Your rule: always delete the old photos.".into());
                v.brief.recommend_action = Some("reply".into());
                v.brief.recommend_reply = Some("Region B".into());
                v.brief.recommend_basis = Some("rule".into());
                v.brief.recommend_why = Some("Your rule: always delete the old photos.".into());
                if for_good {
                    v.owner_question = Some("Delete the old photos?".into());
                }
                let what = format!("found {real}, for good {for_good}");
                let (_, items) = judged_at(Level::Shadow, Care::Normal, &v).await;
                let b = items[0].brief.clone().unwrap();
                let says = b.recommend_reply.is_some() && b.recommend_action.is_some();
                let suggests = says && b.recommend_action.as_deref() != Some("none");
                assert_eq!(suggests, real || !for_good, "{what}: {b:?}");
                if real {
                    assert_eq!(b.recommend_basis.as_deref(), Some("rule"), "{what}");
                    continue;
                }
                assert!(!for_good || !b.is_guess(), "{what}");
                assert_ne!(b.recommend_basis.as_deref(), Some("rule"), "{what}");
                let shown = serde_json::to_string(&items[0]).unwrap().to_lowercase();
                assert!(!shown.contains("your rule"), "{what}: {shown}");
                assert!(!shown.contains("always delete"), "{what}: {shown}");
                assert!(items[0].reason.contains("It is your call."), "{what}");
            }
        }
        // Of several questions too.
        let mut v = verdict(Verdict::Hold, Confidence::Medium, None);
        v.suggested_answers.clear();
        v.brief.parts = guessed_parts();
        for p in &mut v.brief.parts {
            p.basis = Some("rule".into());
        }
        let (_, items) = judged_at(Level::Shadow, Care::Normal, &v).await;
        let parts = &items[0].brief.as_ref().unwrap().parts;
        assert!(!parts.is_empty());
        assert!(parts.iter().all(|p| p.basis.as_deref() != Some("rule")));
    }

    /// A new look that is stricter is filed as it is, though it suggests nothing: an old answer
    /// never stands beside what only the new look knows.
    #[tokio::test]
    async fn a_stricter_look_again_never_keeps_the_old_suggestion() {
        const FACTS: &[&str] = &[
            capability::PEEK,
            capability::REPLY,
            capability::JUDGE,
            capability::JUDGE_FACTS,
        ];
        type Look = fn(&mut JudgeVerdict);
        let looks: [(&str, bool, Look); 6] = [
            ("same", true, |_| {}),
            ("left", true, |v| v.verdict = Verdict::Leave),
            ("always asked", false, |v| v.ask_type = AskType::Destructive),
            ("for good", false, |v| v.reversible = false),
            ("look first", false, |v| {
                v.brief.look_first = Some("the new map".into());
            }),
            ("left, for good", false, |v| {
                v.verdict = Verdict::Leave;
                v.reversible = false;
            }),
        ];
        for (name, kept, stricter) in looks {
            let d = tempfile::tempdir().unwrap();
            let state = fleet_in(d.path(), on());
            level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
            let s = blocked("s1", "default", "o/shop", "Which region?");
            let who = vec![profile("default", true)];
            report(&state, "m1", FACTS, who, vec![s]);
            let runs = AtomicUsize::new(0);
            let _f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => peeked(REGION),
                Command::Judge { .. } => {
                    let mut v = verdict(Verdict::Hold, Confidence::High, None);
                    v.brief.needs = Some("Pick a region.".into());
                    if runs.fetch_add(1, Ordering::SeqCst) == 0 {
                        v.brief.summary = Some("The map is in.".into());
                        v.brief.recommend_action = Some("reply".into());
                        v.brief.recommend_reply = Some("Region B".into());
                        v.brief.recommend_basis = Some("precedent".into());
                    } else {
                        v.brief.recommend_action = Some("none".into());
                        v.brief.facts = vec![BriefFact {
                            state: FactState::Done,
                            text: "The map is in".into(),
                        }];
                        stricter(&mut v);
                    }
                    judged(v)
                }
                _ => ok(),
            });
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            let first = open(&state)[0].id;
            tokio::time::sleep(Duration::from_millis(3)).await;
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            run(&mut sup, &state).await;
            let is = open(&state);
            assert_eq!(is.len(), 1, "{name}");
            let b = is[0].brief.as_ref().unwrap();
            assert_eq!(b.facts.len(), 1, "{name}");
            let says = b.recommend_reply.as_deref();
            assert_eq!(says, kept.then_some("Region B"), "{name}");
            assert_eq!(is[0].always_ask, name == "always asked", "{name}");
            // Filed whole, a `leave` too: nothing of the old verdict stands beside it.
            let for_good = name.ends_with("for good");
            assert_eq!(b.irreversible, for_good, "{name}");
            let new = is[0].id != first;
            assert_eq!(new, !kept, "{name}");
            let look = (name == "look first").then_some("the new map");
            assert_eq!(b.look_first.as_deref(), look);
        }
    }

    /// Only the item's own stall, at its own level, and never where replies go out: there a held
    /// item is filed anew, whatever it said before.
    #[tokio::test]
    async fn an_item_stands_only_for_its_own_stall_and_where_nothing_is_sent() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let s = blocked("s1", "default", "o/shop", "Which region?");
        report(&state, "m1", ALL, vec![profile("default", true)], vec![s]);
        let v = verdict(Verdict::Hold, Confidence::High, None);
        let _f = fake(&state, "m1", answers(REGION, judged(v)));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        let i = open(&state)[0].clone();
        let fp = i.fingerprint.clone();
        assert!(judged_before(&i, &fp, Level::Shadow));
        assert!(!judged_before(&i, "another stall", Level::Shadow));
        assert!(!judged_before(&i, &fp, Level::Safe), "filed lower");
        for level in [Level::Safe, Level::Autopilot] {
            let at = Item { level, ..i.clone() };
            assert!(!judged_before(&at, &fp, level), "{level:?}");
        }
    }

    /// Nothing to do any more: the item stays until its session moves, with what the new look says.
    #[tokio::test]
    async fn an_item_read_again_and_left_says_what_the_new_look_does() {
        const FACTS: &[&str] = &[
            capability::PEEK,
            capability::REPLY,
            capability::JUDGE,
            capability::JUDGE_FACTS,
        ];
        for grounded in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet_in(d.path(), on());
            level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
            let s = blocked("s1", "default", "o/shop", "Which region?");
            let who = vec![profile("default", true)];
            report(&state, "m1", FACTS, who, vec![s]);
            let runs = AtomicUsize::new(0);
            let _f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => peeked(REGION),
                Command::Judge { .. } if runs.fetch_add(1, Ordering::SeqCst) == 0 => {
                    let mut v = verdict(Verdict::Hold, Confidence::High, None);
                    v.brief.summary = Some("The map is in.".into());
                    v.brief.needs = Some("Pick a region, or wait for the map.".into());
                    if grounded {
                        v.brief.recommend_action = Some("reply".into());
                        v.brief.recommend_reply = Some("Region B".into());
                        v.brief.recommend_basis = Some("precedent".into());
                    }
                    judged(v)
                }
                Command::Judge { .. } => {
                    let mut v = verdict(Verdict::Leave, Confidence::High, None);
                    v.brief = serde_json::from_value(serde_json::json!({
                        "topic": "Region", "needs": "Nothing, unless you know the region",
                        "recommend_action": "wait",
                        "facts": [{"state": "blocked", "text": "The map waits on the printer"}]
                    }))
                    .unwrap();
                    judged(v)
                }
                _ => ok(),
            });
            for _ in 0..3 {
                let mut sup = Supervisor::new(a(&state).clone());
                run(&mut sup, &state).await;
                run(&mut sup, &state).await;
                tokio::time::sleep(Duration::from_millis(3)).await;
            }
            let items = open(&state);
            assert_eq!(items.len(), 1);
            let b = items[0].brief.clone().unwrap();
            assert_eq!(b.facts.len(), 1);
            assert_eq!(b.topic.as_deref(), Some("Region"));
            let (needs, action) = if grounded {
                ("Pick a region, or wait for the map.", "reply")
            } else {
                ("Nothing, unless you know the region", "wait")
            };
            assert_eq!(b.needs.as_deref(), Some(needs));
            assert_eq!(b.recommend_action.as_deref(), Some(action));
        }
    }

    /// Never what was filed at a level that sends, though the level is lower now, nor for a
    /// profile that keeps no text: its item can't say that it has no facts.
    #[tokio::test]
    async fn items_filed_where_replies_go_out_or_without_text_are_not_read_again() {
        const FACTS: &[&str] = &[
            capability::PEEK,
            capability::REPLY,
            capability::JUDGE,
            capability::JUDGE_FACTS,
        ];
        for (brief, filed, store_text, reads) in [
            (true, Level::Shadow, true, 2),
            (true, Level::Safe, true, 1),
            (true, Level::Shadow, false, 1),
            (false, Level::Shadow, true, 2),
            (false, Level::Safe, true, 1),
            (false, Level::Shadow, false, 1),
        ] {
            let d = tempfile::tempdir().unwrap();
            let mut cfg = on();
            cfg.profiles.insert(
                "default".into(),
                ProfileCfg {
                    store_text: Some(store_text),
                    ..ProfileCfg::default()
                },
            );
            let state = fleet_in(d.path(), cfg);
            level(&state, "default", "o/shop", filed, Care::Normal);
            let s = blocked("s1", "default", "o/shop", "Which region?");
            let who = vec![profile("default", true)];
            report(&state, "m1", FACTS, who, vec![s]);
            let mut v = verdict(Verdict::Hold, Confidence::High, None);
            if brief {
                v.brief.summary = Some("The map is in.".into());
            }
            let f = fake(&state, "m1", answers(REGION, judged(v)));
            run(&mut Supervisor::new(a(&state).clone()), &state).await;
            assert_eq!(f.judges().len(), 1);
            level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
            tokio::time::sleep(Duration::from_millis(3)).await;
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            run(&mut sup, &state).await;
            assert_eq!(
                f.judges().len(),
                reads,
                "brief {brief}, filed at {filed:?}, text {store_text}"
            );
        }
    }

    #[tokio::test]
    async fn the_judges_brief_is_filed_with_the_item_tidied() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let mut v = verdict(Verdict::Hold, Confidence::Medium, None);
        v.brief = crate::fleet::proto::ItemBrief {
            summary: Some("The deploy is ready.\n\nIt needs a region.".into()),
            needs: Some("Pick a region.".into()),
            recommend_action: Some("reply".into()),
            // Held: only one of its answers stands as the reply to agree to.
            recommend_reply: Some("Region C".into()),
            recommend_why: Some("You picked B last time.".into()),
            recommend_basis: Some("precedent".into()),
            ..Default::default()
        };
        let f = fake(&state, "m1", answers(REGION, judged(v)));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
        let items = open(&state);
        assert_eq!(items.len(), 1);
        let b = items[0].brief.clone().expect("a brief");
        assert_eq!(b.summary.as_deref(), Some("The deploy is ready."));
        assert_eq!(b.needs.as_deref(), Some("Pick a region."));
        assert_eq!(b.recommend_action.as_deref(), Some("reply"));
        assert_eq!(b.recommend_reply, None, "not one of its answers");
        assert_eq!(b.recommend_basis.as_deref(), Some("precedent"));
    }

    #[tokio::test]
    async fn the_judge_is_shown_how_the_owner_settled_like_stalls_of_this_profile_only() {
        use crate::fleet::server::assistant::store::{Item, Resolution};
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let st = a(&state).store().clone();
        let past = |profile: &str, sid: &str, answer: &str| {
            let id = st
                .insert_item(&Item {
                    profile: profile.into(),
                    project: "o/shop".into(),
                    created_at: now_ms() - 2 * 24 * 3600 * 1000,
                    ..crate::fleet::server::assistant::store::tests::held(sid, sid)
                })
                .unwrap();
            st.resolve(id, Resolution::Answered, now_ms()).unwrap();
            st.set_owner_text(id, answer).unwrap();
        };
        past("default", "old1", "Use region B");
        past("claude-work", "old2", "WORK-PROFILE-ANSWER");
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(Verdict::Hold, Confidence::High, None)),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        let judges = f.judges();
        let Some(Command::Judge { examples, .. }) = judges.first() else {
            panic!("judged");
        };
        assert_eq!(examples.len(), 1, "{examples:?}");
        assert_eq!(examples[0].owner, "answered");
        assert_eq!(examples[0].owner_text.as_deref(), Some("Use region B"));
        assert_eq!(examples[0].days_ago, 2);
        assert_eq!(examples[0].stall, "question");
    }

    #[tokio::test]
    async fn a_level_that_sends_shows_the_judge_no_past_answers() {
        use crate::fleet::server::assistant::store::Resolution;
        for lvl in [Level::Safe, Level::Autopilot] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet_in(d.path(), on());
            level(&state, "default", "o/shop", lvl, Care::Strict);
            let st = a(&state).store().clone();
            for n in 0..3 {
                let sid = format!("old{n}");
                let id = st
                    .insert_item(&crate::fleet::server::assistant::store::Item {
                        project: "o/shop".into(),
                        created_at: now_ms() - 2 * 24 * 3600 * 1000,
                        ..crate::fleet::server::assistant::store::tests::held(&sid, &sid)
                    })
                    .unwrap();
                st.resolve(id, Resolution::Answered, now_ms()).unwrap();
                st.set_owner_text(id, "Use region B").unwrap();
            }
            report_default(
                &state,
                vec![blocked("s1", "default", "o/shop", "Which region?")],
            );
            let f = fake(
                &state,
                "m1",
                answers(
                    REGION,
                    judged(verdict(Verdict::Hold, Confidence::High, None)),
                ),
            );
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            let judges = f.judges();
            let Some(Command::Judge { examples, .. }) = judges.first() else {
                panic!("judged at {lvl:?}");
            };
            // What it may send is decided without them.
            assert!(examples.is_empty(), "{lvl:?}: {examples:?}");
        }
    }

    #[tokio::test]
    async fn a_raise_to_a_sending_level_mid_judge_judges_again_without_past_answers() {
        use crate::fleet::server::assistant::store::Resolution;
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let st = a(&state).store().clone();
        let id = st
            .insert_item(&crate::fleet::server::assistant::store::Item {
                project: "o/shop".into(),
                created_at: now_ms() - 2 * 24 * 3600 * 1000,
                ..crate::fleet::server::assistant::store::tests::held("old", "old")
            })
            .unwrap();
        st.resolve(id, Resolution::Answered, now_ms()).unwrap();
        st.set_owner_text(id, "Use region B").unwrap();
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let store = st.clone();
        let f = fake(&state, "m1", move |c| match c {
            Command::Peek { .. } => peeked(REGION),
            Command::Judge { examples, .. } => {
                if !examples.is_empty() {
                    // The owner raises the project while the judge (shown past answers) runs.
                    store
                        .set(
                            &Scope::Project {
                                profile: "default".into(),
                                project: "o/shop".into(),
                            },
                            &Setting {
                                level: Some(Level::Autopilot),
                                care: Some(Care::Normal),
                                set_at: 3,
                            },
                        )
                        .unwrap();
                }
                judged(verdict(
                    Verdict::Reply,
                    Confidence::High,
                    Some("Use region B."),
                ))
            }
            _ => ok(),
        });
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        // The verdict made with past answers sends and files nothing.
        let judges = f.judges();
        assert!(
            matches!(&judges[..], [Command::Judge { examples, .. }, ..] if !examples.is_empty())
        );
        assert!(f.replies().is_empty(), "{:?}", f.replies());
        assert!(open(&state).is_empty(), "{:?}", open(&state));
        // Judged again, without them, at the level that sends.
        run(&mut sup, &state).await;
        let judges = f.judges();
        assert!(judges.len() >= 2, "{judges:?}");
        assert!(
            matches!(judges.last(), Some(Command::Judge { examples, .. }) if examples.is_empty())
        );
    }

    #[tokio::test]
    async fn a_would_replys_brief_recommends_the_reply_it_would_have_sent() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let mut v = verdict(Verdict::Reply, Confidence::High, Some("Use region B."));
        v.brief = crate::fleet::proto::ItemBrief {
            recommend_action: Some("reply".into()),
            recommend_reply: Some("Merge it and deploy".into()),
            ..Default::default()
        };
        let f = fake(&state, "m1", answers(REGION, judged(v)));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
        let items = open(&state);
        assert_eq!(items[0].kind, ItemKind::WouldReply);
        let b = items[0].brief.clone().expect("a brief");
        assert_eq!(b.recommend_reply.as_deref(), Some("Use region B."));
    }

    #[tokio::test]
    async fn raising_a_level_looks_again_at_what_was_listed_and_lowering_does_not() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(
                    Verdict::Reply,
                    Confidence::High,
                    Some("Use region B."),
                )),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        let listed = open(&state);
        assert_eq!(listed.len(), 1);
        assert_eq!(
            (listed[0].kind, listed[0].level),
            (ItemKind::Held, Level::Watch)
        );
        assert!(f.judges().is_empty());
        // Nothing changed: the listed stall stays settled.
        run(&mut sup, &state).await;
        assert!(f.judges().is_empty());

        // Raised to shadow: the same stall is judged now, and its suggestion replaces the item.
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
        let items = open(&state);
        assert_eq!(items.len(), 1, "{items:?}");
        assert_eq!(items[0].kind, ItemKind::WouldReply);
        assert_eq!(items[0].level, Level::Shadow);
        assert_eq!(items[0].reply.as_deref(), Some("Use region B."));
        assert!(f.replies().is_empty(), "shadow sends nothing");
        // Once: the next passes leave it.
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);

        // Lowered: nothing is judged again, and the suggestion stays as it was.
        level(&state, "default", "o/shop", Level::Watch, Care::Normal);
        run(&mut sup, &state).await;
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
        assert_eq!(open(&state)[0].kind, ItemKind::WouldReply);
    }

    #[tokio::test]
    async fn a_restart_looks_again_only_at_what_was_listed_at_watch_and_the_pause_is_not_a_raise() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(Verdict::Reply, Confidence::High, Some("B"))),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(open(&state)[0].level, Level::Watch);
        // Raised while the loop was down: a judging level over a watch item is a raise.
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1, "once");
        assert_eq!(open(&state)[0].kind, ItemKind::WouldReply);
        // Paused, then resumed at autopilot: the pause lifting is not a raise.
        a(&state).store().set_paused(true).unwrap();
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        run(&mut sup, &state).await;
        a(&state).store().set_paused(false).unwrap();
        run(&mut sup, &state).await;
        // Nor is a shadow item found under autopilot after a restart (that raise is not seen).
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
        assert!(f.replies().is_empty());
    }

    /// A reply `safe` sends: sure, low-risk, and following a rule.
    fn cited() -> JudgeVerdict {
        JudgeVerdict {
            rule_cited: true,
            grounds: Some(a_rule()),
            ..verdict(Verdict::Reply, Confidence::High, Some("B"))
        }
    }

    #[tokio::test]
    async fn a_reply_that_may_not_have_gone_is_never_judged_again_after_a_raise() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_with(d.path(), on(), |s| s.command_wait = Duration::from_secs(1));
        level(&state, "default", "o/shop", Level::Safe, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(&state, "m1", |c| match c {
            Command::Peek { .. } => peeked(REGION),
            Command::Judge { .. } => judged(cited()),
            _ => silent(),
        });
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.replies().len(), 1);
        assert_eq!(
            open(&state)[0].reason,
            "the reply may not have been delivered"
        );
        // Raised to autopilot: the held reply is not judged (nor sent) again.
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        run(&mut sup, &state).await;
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
        assert_eq!(f.replies().len(), 1, "never a second reply");
    }

    #[tokio::test]
    async fn a_look_again_that_leaves_it_keeps_the_item_at_the_new_level() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(Verdict::Leave, Confidence::High, None)),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        let id = open(&state)[0].id;
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        run(&mut sup, &state).await;
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
        // Still open (what it is about is still there), at shadow, with why it was left.
        let items = open(&state);
        assert_eq!(items.len(), 1, "{items:?}");
        assert_eq!(
            (items[0].id, items[0].kind, items[0].level),
            (id, ItemKind::Held, Level::Shadow)
        );
        assert_eq!(items[0].reason, "the owner picked B last time");
    }

    #[tokio::test]
    async fn a_raise_while_a_job_runs_or_the_owner_drives_is_seen_after() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(Verdict::Reply, Confidence::High, Some("B"))),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        // A job in flight on the session: the raise waits for it.
        sup.busy.insert("s1".into());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        sup.tick(&state).await;
        assert!(f.judges().is_empty());
        sup.busy.remove("s1");
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1, "seen once the job ended");
        // The owner drives it: a raise meanwhile is seen once it is handed back.
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(Verdict::Reply, Confidence::High, Some("B"))),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        a(&state).store().set_driving("s1", true).unwrap();
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        run(&mut sup, &state).await;
        assert!(f.judges().is_empty());
        a(&state).store().set_driving("s1", false).unwrap();
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1, "seen once handed back");
    }

    #[tokio::test]
    async fn shadow_raised_to_safe_sends_exactly_once() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(&state, "m1", answers(REGION, judged(cited())));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(open(&state)[0].kind, ItemKind::WouldReply);
        assert!(f.replies().is_empty());
        level(&state, "default", "o/shop", Level::Safe, Care::Normal);
        for _ in 0..3 {
            run(&mut sup, &state).await;
        }
        assert_eq!(f.replies().len(), 1);
        // Raised again: what was sent is its own record, never judged again.
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        run(&mut sup, &state).await;
        run(&mut sup, &state).await;
        assert_eq!(f.replies().len(), 1);
        assert_eq!(f.judges().len(), 2);
    }

    #[tokio::test]
    async fn held_again_after_a_raise_does_not_push_twice() {
        let fcm = crate::fleet::server::push::fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = {
            let push = fcm.cfg(d.path());
            let state = fleet_with(d.path(), on(), |s| s.push = push);
            crate::fleet::server::push::fake::register_phone(&state.auth);
            state
        };
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(&state, "m1", holds());
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        // At shadow nothing claims the needs-input push: the push path sent it, and noted so.
        a(&state).note_pushed("s1");
        level(&state, "default", "o/shop", Level::Safe, Care::Normal);
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 2);
        let items = open(&state);
        assert_eq!(
            (items[0].kind, items[0].level),
            (ItemKind::Held, Level::Safe)
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(fcm.messages().is_empty(), "{:?}", fcm.messages());
    }

    #[tokio::test]
    async fn a_finished_session_held_after_a_raise_gets_its_first_held_push() {
        let fcm = crate::fleet::server::push::fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = {
            let push = fcm.cfg(d.path());
            let state = fleet_with(d.path(), on(), |s| s.push = push);
            crate::fleet::server::push::fake::register_phone(&state.auth);
            state
        };
        // A finished session ending on an offer: listed at watch, with only the generic
        // "finished" push (no needs-input push) behind it.
        report_default(&state, vec![done("s1", "o/shop")]);
        let f = fake(
            &state,
            "m1",
            answers(
                OFFERED,
                judged(verdict(Verdict::Hold, Confidence::High, None)),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(open(&state)[0].level, Level::Watch);
        level(&state, "default", "o/shop", Level::Safe, Care::Normal);
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
        let items = open(&state);
        assert_eq!(
            (items[0].kind, items[0].level),
            (ItemKind::Held, Level::Safe)
        );
        fcm.wait_for(1).await;
        assert_eq!(fcm.messages().len(), 1);
    }

    #[tokio::test]
    async fn a_suggestion_the_raised_level_leaves_is_closed() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        // Shadow would reply; the second look, at safe, leaves it.
        let n = Arc::new(AtomicUsize::new(0));
        let seen = n.clone();
        let f = fake(&state, "m1", move |c| match c {
            Command::Peek { .. } => peeked(REGION),
            Command::Judge { .. } => {
                if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                    judged(verdict(Verdict::Reply, Confidence::High, Some("B")))
                } else {
                    judged(verdict(Verdict::Leave, Confidence::High, None))
                }
            }
            _ => ok(),
        });
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(open(&state)[0].kind, ItemKind::WouldReply);
        level(&state, "default", "o/shop", Level::Safe, Care::Normal);
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 2);
        assert!(open(&state).is_empty(), "{:?}", open(&state));
        assert!(f.replies().is_empty());
    }

    #[tokio::test]
    async fn session_override_beats_project() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        a(&state)
            .store()
            .set(
                &Scope::Session("s1".into()),
                &Setting {
                    level: Some(Level::Watch),
                    care: None,
                    set_at: 2,
                },
            )
            .unwrap();
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(Verdict::Reply, Confidence::High, Some("B"))),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.peeks(), 1);
        assert!(f.judges().is_empty());
        assert!(f.replies().is_empty());
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(
            (items[0].kind, items[0].level),
            (ItemKind::Held, Level::Watch)
        );
    }

    #[tokio::test]
    async fn level_lowered_mid_judge_sends_nothing() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let store = a(&state).store().clone();
        let f = fake(&state, "m1", move |c| match c {
            Command::Peek { .. } => peeked(REGION),
            Command::Judge { .. } => {
                // The owner lowers the project while the judge runs.
                store
                    .set(
                        &Scope::Project {
                            profile: "default".into(),
                            project: "o/shop".into(),
                        },
                        &Setting {
                            level: Some(Level::Shadow),
                            care: Some(Care::Normal),
                            set_at: 3,
                        },
                    )
                    .unwrap();
                judged(verdict(
                    Verdict::Reply,
                    Confidence::High,
                    Some("Use region B."),
                ))
            }
            _ => ok(),
        });
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
        assert!(f.replies().is_empty(), "{:?}", f.replies());
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(
            (items[0].kind, items[0].level),
            (ItemKind::WouldReply, Level::Shadow)
        );
    }

    #[tokio::test]
    async fn strict_care_uses_profile_default_model() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(
            &state,
            "default",
            "o/strict",
            Level::Autopilot,
            Care::Strict,
        );
        level(
            &state,
            "default",
            "o/normal",
            Level::Autopilot,
            Care::Normal,
        );
        report_default(
            &state,
            vec![
                blocked("s1", "default", "o/strict", "Which region?"),
                blocked("s2", "default", "o/normal", "Which region?"),
            ],
        );
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(Verdict::Hold, Confidence::High, None)),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        let mut seen = BTreeMap::new();
        for j in f.judges() {
            let Command::Judge {
                session_id,
                care,
                model,
                timeout_secs,
                ..
            } = j
            else {
                unreachable!()
            };
            assert_eq!(timeout_secs, Some(600));
            seen.insert(session_id, (care, model));
        }
        assert_eq!(
            seen,
            BTreeMap::from([
                ("s1".to_string(), (Care::Strict, None)),
                ("s2".to_string(), (Care::Normal, Some("sonnet".to_string()))),
            ])
        );
    }

    #[tokio::test]
    async fn hold_verdict_makes_one_needs_you_item() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(Verdict::Hold, Confidence::High, None)),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
        assert!(f.replies().is_empty());
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, ItemKind::Held);
        assert_eq!(
            items[0].question.as_deref(),
            Some("Which region should I use?")
        );
        assert_eq!(items[0].suggested_answers, ["Region A", "Region B"]);
        assert_eq!(a(&state).brief().needs_you, 1);
    }

    /// One the judge would leave as it is needs nobody: it is listed, and not counted.
    #[tokio::test]
    async fn an_item_to_leave_is_not_counted_as_needing_you() {
        for (action, counted) in [("wait", 0), ("none", 1)] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet_in(d.path(), on());
            level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
            let s = blocked("s1", "default", "o/shop", "Which region?");
            report_default(&state, vec![s]);
            let mut v = verdict(Verdict::Hold, Confidence::High, None);
            v.brief.needs = Some("Nothing, unless you want to.".into());
            v.brief.recommend_action = Some(action.into());
            let _f = fake(&state, "m1", answers(REGION, judged(v)));
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            run(&mut sup, &state).await;
            assert_eq!(open(&state).len(), 1);
            assert_eq!(a(&state).brief().needs_you, counted, "{action}");
        }
    }

    #[tokio::test]
    async fn owner_moves_on_between_judge_and_send_drops_reply() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        const MOVED: &[&str] = &["Which region?", "Never mind, I picked A."];
        let peeks = Arc::new(AtomicUsize::new(0));
        let p2 = peeks.clone();
        let f = fake(&state, "m1", move |c| match c {
            Command::Peek { .. } => {
                if p2.fetch_add(1, Ordering::SeqCst) == 0 {
                    peeked(REGION)
                } else {
                    peeked(MOVED)
                }
            }
            Command::Judge { .. } => judged(verdict(
                Verdict::Reply,
                Confidence::High,
                Some("Use region B."),
            )),
            _ => ok(),
        });
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
        assert!(f.replies().is_empty());
        assert!(open(&state).is_empty());
        let act = a(&state).store().activity(10, Some("s1"), None).unwrap();
        assert!(
            act.iter()
                .any(|e| e.kind == "moved_on" && e.text.contains("moved on")),
            "{act:?}"
        );
        let first = stall::fingerprint(&fleet_session(&state, "s1"), &the_peek(REGION));
        assert!(!a(&state).store().seen(&first).unwrap());
        // Still stuck: looked at again, and this time it is answered.
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 2);
        assert_eq!(f.replies().len(), 1);
    }

    #[tokio::test]
    async fn restart_does_not_rejudge_same_fingerprint() {
        let d = tempfile::tempdir().unwrap();
        let sessions = || vec![blocked("s1", "default", "o/shop", "Which region?")];
        let hold = || judged(verdict(Verdict::Hold, Confidence::High, None));
        {
            let state = fleet_in(d.path(), on());
            level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
            report_default(&state, sessions());
            let f = fake(&state, "m1", answers(REGION, hold()));
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            assert_eq!(f.judges().len(), 1);
        }
        let state = fleet_in(d.path(), on());
        report_default(&state, sessions());
        let f = fake(&state, "m1", answers(REGION, hold()));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.peeks(), 1);
        assert!(f.judges().is_empty());
        assert_eq!(open(&state).len(), 1);
    }

    #[tokio::test]
    async fn a_restart_while_judging_files_the_stall_after_all() {
        let d = tempfile::tempdir().unwrap();
        let sessions = || vec![blocked("s1", "default", "o/shop", "Which region?")];
        {
            let state = fleet_in(d.path(), on());
            level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
            report_default(&state, sessions());
            let f = fake(&state, "m1", |c| match c {
                Command::Peek { .. } => peeked(REGION),
                Command::Judge { .. } => silent(),
                _ => ok(),
            });
            let mut sup = Supervisor::new(a(&state).clone());
            sup.tick(&state).await;
            let deadline = Instant::now() + Duration::from_secs(10);
            while f.judges().is_empty() {
                assert!(Instant::now() < deadline, "the judge never started");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            // The server stops while the judge runs: the job goes with it.
            drop(sup);
            let (s, p) = (fleet_session(&state, "s1"), the_peek(REGION));
            let fp = stall::fingerprint_for(&s, &p, StallKind::Question);
            assert!(
                !a(&state).store().seen(&fp).unwrap(),
                "nothing is marked before an outcome is filed"
            );
        }
        let state = fleet_in(d.path(), on());
        report_default(&state, sessions());
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(Verdict::Hold, Confidence::High, None)),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1, "judged again after the restart");
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, ItemKind::Held);
        // Filed now: marked, so a later pass (or restart) leaves it.
        let (s, p) = (fleet_session(&state, "s1"), the_peek(REGION));
        let fp = stall::fingerprint_for(&s, &p, StallKind::Question);
        assert!(a(&state).store().seen(&fp).unwrap());
    }

    /// Stopped while its answer went out, which may have arrived: read again after the restart, so
    /// the question is not lost, but never answered a second time.
    #[tokio::test]
    async fn a_restart_while_answering_reads_the_stall_again_and_holds_it() {
        for listed in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let sessions = || vec![blocked("s1", "default", "o/shop", "Which region?")];
            let reply = || {
                judged(verdict(
                    Verdict::Reply,
                    Confidence::High,
                    Some("Use region B."),
                ))
            };
            {
                let state = fleet_in(d.path(), on());
                level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
                report_default(&state, sessions());
                let runs = AtomicUsize::new(usize::from(!listed));
                let f = fake(&state, "m1", move |c| match c {
                    Command::Peek { .. } => peeked(REGION),
                    // Listed as unread first.
                    Command::Judge { .. } if runs.fetch_add(1, Ordering::SeqCst) == 0 => {
                        CommandResult::default()
                    }
                    Command::Judge { .. } => reply(),
                    Command::Reply { .. } => silent(),
                    _ => ok(),
                });
                let mut sup = Supervisor::new(a(&state).clone());
                if listed {
                    run(&mut sup, &state).await;
                    assert!(open(&state)[0].unread.is_some());
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                sup.tick(&state).await;
                let deadline = Instant::now() + Duration::from_secs(10);
                while f.replies().is_empty() {
                    assert!(Instant::now() < deadline, "no answer went out");
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                drop(sup);
                assert_eq!(open(&state).len(), usize::from(listed));
            }
            for judges in [1, 0] {
                let state = fleet_in(d.path(), on());
                report_default(&state, sessions());
                let f = fake(&state, "m1", answers(REGION, reply()));
                let mut sup = Supervisor::new(a(&state).clone());
                for _ in 0..3 {
                    run(&mut sup, &state).await;
                }
                assert_eq!(f.judges().len(), judges, "{listed}: once");
                assert!(f.replies().is_empty(), "{listed}: {:?}", f.replies());
                let items = open(&state);
                assert_eq!(items.len(), 1, "{listed}");
                assert_eq!((items[0].kind, &items[0].unread), (ItemKind::Held, &None));
                assert!(items[0].reason.contains("may have gone out"), "{items:?}");
            }
        }
    }

    #[tokio::test]
    async fn owner_replied_recently_holds_what_would_be_sent() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        let ask = || vec![blocked("s1", "default", "o/shop", "Which region?")];
        report_default(&state, ask());
        let reply = judged(verdict(Verdict::Reply, Confidence::High, Some("B")));
        let f = fake(&state, "m1", answers(REGION, reply));
        a(&state).owner_replied("s1", now_ms() - 9 * 60 * 1000);
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!((f.judges().len(), f.replies().len()), (1, 0));
        let item = open(&state).remove(0);
        assert_eq!(item.kind, ItemKind::Held);
        // Theirs from then on, also once they have been quiet for long.
        a(&state).owner_replied("s1", now_ms() - 11 * 60 * 1000);
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert!(f.replies().is_empty());
        // Quiet for longer than the period before it asked: it goes.
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(&state, ask());
        let reply = judged(verdict(Verdict::Reply, Confidence::High, Some("B")));
        let f = fake(&state, "m1", answers(REGION, reply));
        a(&state).owner_replied("s1", now_ms() - 11 * 60 * 1000);
        run(&mut Supervisor::new(a(&state).clone()), &state).await;
        assert_eq!(f.replies().len(), 1);
    }

    /// Written from a view while the judge ran: what it says is dropped, and read anew.
    #[tokio::test]
    async fn an_owner_reply_while_the_judge_runs_drops_what_it_would_send() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let st = state.clone();
        let f = fake(&state, "m1", move |c| match c {
            Command::Peek { .. } => peeked(REGION),
            Command::Judge { .. } => {
                a(&st).owner_replied("s1", now_ms());
                judged(verdict(Verdict::Reply, Confidence::High, Some("B")))
            }
            _ => ok(),
        });
        run(&mut Supervisor::new(a(&state).clone()), &state).await;
        assert_eq!((f.peeks(), f.replies().len()), (1, 0));
        assert!(open(&state).is_empty());
        let act = a(&state).store().activity(10, Some("s1"), None).unwrap();
        assert!(act.iter().any(|e| e.kind == "moved_on"), "{act:?}");
    }

    #[tokio::test]
    async fn owner_typing_in_the_transcript_waits_too() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(&state, "m1", |c| match c {
            Command::Peek { .. } => CommandResult {
                ok: true,
                peek: Some(Peek {
                    last_user_at: Some(now_ms() - 1000),
                    ..the_peek(REGION)
                }),
                ..CommandResult::default()
            },
            _ => ok(),
        });
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.peeks(), 1);
        assert!(f.judges().is_empty());
        assert!(open(&state).is_empty());
    }

    /// Peeks show `REGION` with the owner's last message at `last_user_at`; judges reply.
    fn typed_at(last_user_at: u64) -> impl Fn(&Command) -> CommandResult + Send + Sync + 'static {
        move |c| match c {
            Command::Peek { .. } => CommandResult {
                ok: true,
                peek: Some(Peek {
                    last_user_at: Some(last_user_at),
                    ..the_peek(REGION)
                }),
                ..CommandResult::default()
            },
            Command::Judge { .. } => judged(verdict(
                Verdict::Reply,
                Confidence::High,
                Some("Use region B."),
            )),
            _ => ok(),
        }
    }

    #[tokio::test]
    async fn the_assistants_own_reply_is_not_the_owner_typing() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        // The assistant answered a moment ago; that reply is the session's last user row.
        let sent = now_ms() - 2000;
        a(&state).note_sent("s1", sent);
        let f = fake(&state, "m1", typed_at(sent - 500));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1, "not held back by its own reply");
    }

    #[tokio::test]
    async fn the_assistants_own_reply_is_known_after_a_restart() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        // What it sent before the restart is in the store, not in memory.
        let sent = now_ms() - 2000;
        a(&state)
            .store()
            .insert_item(&Item {
                session_id: "s1".into(),
                project: "o/shop".into(),
                kind: ItemKind::Handled,
                level: Level::Autopilot,
                created_at: sent,
                resolved_at: None,
                resolution: None,
                outcome: None,
                ..matched_item("default", "o/shop", Outcome::Matched)
            })
            .unwrap();
        let f = fake(&state, "m1", typed_at(sent - 500));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
    }

    #[tokio::test]
    async fn the_owner_typing_seconds_after_the_assistants_reply_still_waits() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        // The slack is only before the send: a message 3 s after it is the owner's.
        let sent = now_ms() - 5000;
        a(&state).note_sent("s1", sent);
        let f = fake(&state, "m1", typed_at(sent + 3000));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert!(f.judges().is_empty());
    }

    #[tokio::test]
    async fn the_owner_typing_after_the_assistants_reply_still_waits() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        a(&state).note_sent("s1", now_ms() - 120_000);
        let f = fake(&state, "m1", typed_at(now_ms() - 1000));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert!(f.judges().is_empty());
        assert!(open(&state).is_empty());
    }

    #[tokio::test]
    async fn a_stall_held_for_a_paused_budget_is_judged_when_it_returns() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(
            d.path(),
            AssistantCfg {
                daily_judge_cap: 1,
                ..on()
            },
        );
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(
                    Verdict::Reply,
                    Confidence::High,
                    Some("Use region B."),
                )),
            ),
        );
        // Today's one run is spent.
        let policy = a(&state).policy_for(&fleet_session(&state, "s1"), &state.snapshot());
        let today = time::OffsetDateTime::now_utc();
        a(&state)
            .budgets()
            .lock()
            .await
            .for_profile(&policy)
            .ran(today);
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert!(f.judges().is_empty());
        let held = open(&state);
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].reason, "couldn't judge: daily run cap reached");
        assert!(
            !a(&state).store().seen(&held[0].fingerprint).unwrap(),
            "not settled: it is judged once the budget returns"
        );
        // Looked at again while still paused: no second item, no judge run.
        run(&mut sup, &state).await;
        assert!(f.judges().is_empty());
        assert_eq!(open(&state).len(), 1);
        // The budget returns: judged and answered; the placeholder is replaced.
        a(&state)
            .budgets()
            .lock()
            .await
            .for_profile(&policy)
            .refund(today);
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
        assert_eq!(f.replies().len(), 1);
        let now_open = open(&state);
        assert_eq!(now_open.len(), 1);
        assert_eq!(now_open[0].kind, ItemKind::Handled);
        assert_eq!(
            a(&state)
                .store()
                .item(held[0].id)
                .unwrap()
                .unwrap()
                .resolution,
            Some(Resolution::ResolvedWithoutYou)
        );
    }

    #[tokio::test]
    async fn a_working_sessions_question_is_judged_as_soon_as_the_budget_returns() {
        let d = tempfile::tempdir().unwrap();
        // The next scan is an hour away.
        let state = fleet_in(
            d.path(),
            AssistantCfg {
                daily_judge_cap: 1,
                buried_scan_every: Duration::from_secs(3600),
                ..on()
            },
        );
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let works = session("s1", "default", "o/shop", SessionState::Working, None);
        report_default(&state, vec![works]);
        let hold = judged(verdict(Verdict::Hold, Confidence::High, None));
        let f = fake(
            &state,
            "m1",
            answers(&[ASK, "Meanwhile I fixed the UI."], hold),
        );
        let policy = a(&state).policy_for(&fleet_session(&state, "s1"), &state.snapshot());
        let today = time::OffsetDateTime::now_utc();
        let spend = |back: bool| {
            let (state, policy) = (state.clone(), policy.clone());
            async move {
                let mut b = a(&state).budgets().lock().await;
                let b = b.for_profile(&policy);
                if back {
                    b.refund(today)
                } else {
                    b.ran(today)
                }
            }
        };
        spend(false).await;
        let mut sup = Supervisor::new(a(&state).clone());
        for _ in 0..3 {
            run(&mut sup, &state).await;
        }
        assert_eq!((f.peeks(), f.judges().len()), (1, 0));
        assert_eq!(
            open(&state)[0].reason,
            "couldn't judge: daily run cap reached"
        );
        spend(true).await;
        for _ in 0..3 {
            run(&mut sup, &state).await;
        }
        assert_eq!((f.peeks(), f.judges().len()), (2, 1), "once");
        let items = open(&state);
        assert_eq!((items.len(), items[0].stall), (1, StallKind::BuriedAsk));
        assert!(
            !items[0].reason.contains("couldn't judge"),
            "{}",
            items[0].reason
        );
    }

    #[tokio::test]
    async fn a_dismissed_paused_placeholder_is_not_filed_again() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(
            d.path(),
            AssistantCfg {
                daily_judge_cap: 0,
                ..on()
            },
        );
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(Verdict::Reply, Confidence::High, Some("B"))),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        let held = open(&state);
        assert_eq!(held.len(), 1);
        // The owner dismisses the "couldn't judge" placeholder.
        a(&state)
            .store()
            .resolve(held[0].id, Resolution::Dismissed, now_ms())
            .unwrap();
        // Retried while still paused: no new item (a held item is what pushes).
        run(&mut sup, &state).await;
        run(&mut sup, &state).await;
        assert!(f.judges().is_empty());
        assert!(open(&state).is_empty(), "{:?}", open(&state));
    }

    #[tokio::test]
    async fn judge_runs_counted_today_survive_a_restart() {
        let d = tempfile::tempdir().unwrap();
        let cfg = AssistantCfg {
            daily_judge_cap: 1,
            ..on()
        };
        {
            let state = fleet_in(d.path(), cfg.clone());
            level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
            report_default(
                &state,
                vec![blocked("s1", "default", "o/shop", "Which region?")],
            );
            let f = fake(
                &state,
                "m1",
                answers(
                    REGION,
                    judged(verdict(Verdict::Hold, Confidence::High, None)),
                ),
            );
            run(&mut Supervisor::new(a(&state).clone()), &state).await;
            assert_eq!(f.judges().len(), 1);
        }
        // Restarted: the day's one run is still spent.
        let state = fleet_in(d.path(), cfg);
        report_default(
            &state,
            vec![blocked("s2", "default", "o/shop", "Which zone?")],
        );
        let f = fake(
            &state,
            "m1",
            answers(
                &["Which zone?"],
                judged(verdict(Verdict::Hold, Confidence::High, None)),
            ),
        );
        run(&mut Supervisor::new(a(&state).clone()), &state).await;
        assert!(f.judges().is_empty());
        let views = a(&state)
            .budgets()
            .lock()
            .await
            .views(time::OffsetDateTime::now_utc());
        assert_eq!(
            (views[0].runs_today, views[0].state.as_str()),
            (1, "paused")
        );
    }

    #[tokio::test]
    async fn driving_sessions_are_left_alone() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        a(&state).store().set_driving("s1", true).unwrap();
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(Verdict::Reply, Confidence::High, Some("B"))),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert!(f.commands().is_empty(), "{:?}", f.commands());
        assert!(open(&state).is_empty());
    }

    #[tokio::test]
    async fn non_pooled_profile_is_off_by_default() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(
            &state,
            "claude-work",
            "o/app",
            Level::Autopilot,
            Care::Normal,
        );
        report(
            &state,
            "m1",
            ALL,
            vec![profile("claude-work", false)],
            vec![blocked("s1", "claude-work", "o/app", "Which region?")],
        );
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(Verdict::Reply, Confidence::High, Some("B"))),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert!(f.commands().is_empty(), "{:?}", f.commands());
        assert!(open(&state).is_empty());
        assert!(a(&state)
            .store()
            .activity(10, None, None)
            .unwrap()
            .is_empty());
        assert!(a(&state).brief().levels.is_empty());
    }

    #[tokio::test]
    async fn a_session_naming_no_profile_takes_its_machines_default_profile() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        let unnamed = |id: &str| SessionInfo {
            profile: None,
            ..blocked(id, "default", "o/app", "Which region?")
        };
        // The machine's default profile is off the pool: closed, like any such profile.
        report(
            &state,
            "m1",
            ALL,
            vec![profile("default", false)],
            vec![unnamed("s1")],
        );
        // An older agent that reports no profiles at all: the pooled default, as before.
        report(&state, "m2", ALL, vec![], vec![unnamed("s2")]);
        let snap = state.snapshot();
        let policy = |sid: &str| a(&state).policy_for(&fleet_session(&state, sid), &snap);
        let closed = policy("s1");
        assert_eq!((closed.max_level, closed.store_text), (Level::Off, false));
        let open = policy("s2");
        assert_eq!((open.max_level, open.store_text), (Level::Autopilot, true));
    }

    #[tokio::test]
    async fn agent_without_judge_holds_plainly() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report(
            &state,
            "m1",
            &[capability::PEEK, capability::REPLY],
            vec![profile("default", true)],
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(Verdict::Reply, Confidence::High, Some("B"))),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert!(f.judges().is_empty());
        assert!(f.replies().is_empty());
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, ItemKind::Held);
        assert_eq!(items[0].reason, "couldn't judge: the agent cannot judge");
        assert_eq!(items[0].question.as_deref(), Some("Which region?"));
        assert_eq!(a(&state).brief().needs_you, 1);
    }

    #[tokio::test]
    async fn judge_error_holds() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                CommandResult {
                    ok: false,
                    error: Some("BOOM-DETAIL".into()),
                    ..CommandResult::default()
                },
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
        assert!(f.replies().is_empty());
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, ItemKind::Held);
        assert_eq!(items[0].reason, "couldn't judge: the judge failed");
    }

    #[tokio::test]
    async fn paused_budget_holds_without_judging() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(
            d.path(),
            AssistantCfg {
                daily_judge_cap: 0,
                ..on()
            },
        );
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(Verdict::Reply, Confidence::High, Some("B"))),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert!(f.judges().is_empty());
        assert!(f.replies().is_empty());
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, ItemKind::Held);
        assert_eq!(items[0].reason, "couldn't judge: daily run cap reached");
    }

    #[tokio::test]
    async fn judge_runs_count_against_the_profile_budget() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(
            d.path(),
            AssistantCfg {
                daily_judge_cap: 1,
                ..on()
            },
        );
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![
                blocked("s1", "default", "o/shop", "Which region?"),
                blocked("s2", "default", "o/shop", "Which region?"),
            ],
        );
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(Verdict::Hold, Confidence::High, None)),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
        let mut reasons: Vec<String> = open(&state).into_iter().map(|i| i.reason).collect();
        reasons.sort();
        assert_eq!(reasons.len(), 2);
        assert_eq!(reasons[0], "couldn't judge: daily run cap reached");
        assert!(
            reasons[1].starts_with("judge held it for the owner"),
            "{reasons:?}"
        );
    }

    fn with_activity_of(k: ActivityKind) -> SessionInfo {
        with_activity(
            session("s1", "default", "o/shop", SessionState::Working, None),
            k,
        )
    }

    /// A read that fails is tried once more, and the item says how that stands: also for a session
    /// at work, whose next scan would be an hour away.
    #[tokio::test]
    async fn a_failed_read_is_tried_once_more_and_the_item_says_so() {
        let failed = CommandResult {
            ok: false,
            error: Some("x".into()),
            ..CommandResult::default()
        };
        let late = CommandResult {
            ok: true,
            ..CommandResult::default()
        };
        let read = judged(hold_it());
        let waits = blocked("s1", "default", "o/shop", "Which region?");
        let works = with_activity_of(ActivityKind::Active);
        for (s, said) in [(waits, REGION), (works, &[ASK, "Fixed the UI."] as &[&str])] {
            for second in [&read, &failed, &late] {
                let d = tempfile::tempdir().unwrap();
                let cfg = AssistantCfg {
                    buried_scan_every: Duration::from_secs(3600),
                    ..on()
                };
                let state = fleet_in(d.path(), cfg);
                level(&state, "default", "o/shop", Level::Safe, Care::Normal);
                report_default(&state, vec![s.clone()]);
                let now = Arc::new(Mutex::new(failed.clone()));
                let (answer, peek) = (now.clone(), the_peek(said));
                let f = fake(&state, "m1", move |c| match c {
                    Command::Peek { .. } => CommandResult {
                        ok: true,
                        peek: Some(peek.clone()),
                        ..CommandResult::default()
                    },
                    Command::Judge { .. } => answer.lock().unwrap().clone(),
                    _ => ok(),
                });
                let mut sup = Supervisor::new(a(&state).clone());
                run(&mut sup, &state).await;
                let first = open(&state);
                assert_eq!((first.len(), f.judges().len()), (1, 1));
                let u = first[0].unread.clone().unwrap();
                assert_eq!((u.why, u.last, u.failures), (UnreadWhy::Failed, false, 1));
                assert!(u.next_at.is_some());
                assert_eq!(first[0].reason, "couldn't judge: the judge failed");
                *now.lock().unwrap() = second.clone();
                for _ in 0..4 {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                    run(&mut sup, &state).await;
                }
                assert_eq!(f.judges().len(), 2, "once more, and no more");
                let is = open(&state);
                assert_eq!(is.len(), 1);
                if second.judge.is_some() {
                    assert_eq!(is[0].unread, None);
                    continue;
                }
                assert_eq!(is[0].id, first[0].id, "the same item: no second push");
                let u = is[0].unread.clone().unwrap();
                assert_eq!((u.last, u.failures, u.next_at), (true, 2, None));
                // Nor after a restart.
                let mut sup = Supervisor::new(a(&state).clone());
                run(&mut sup, &state).await;
                assert_eq!(f.judges().len(), 2);
            }
        }
    }

    /// What was listed only until it was read goes when the judge leaves it; one the owner
    /// dismissed meanwhile does not come back.
    #[tokio::test]
    async fn a_read_that_finds_nothing_takes_the_unread_item_away() {
        for dismissed in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet_in(d.path(), on());
            level(&state, "default", "o/shop", Level::Safe, Care::Normal);
            report_default(
                &state,
                vec![blocked("s1", "default", "o/shop", "Which region?")],
            );
            let runs = AtomicUsize::new(0);
            let f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => peeked(REGION),
                Command::Judge { .. } if runs.fetch_add(1, Ordering::SeqCst) == 0 => {
                    CommandResult::default()
                }
                Command::Judge { .. } if dismissed => CommandResult::default(),
                Command::Judge { .. } => judged(verdict(Verdict::Leave, Confidence::High, None)),
                _ => ok(),
            });
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            let id = open(&state)[0].id;
            if dismissed {
                let st = a(&state).store();
                st.resolve_open(id, Resolution::Dismissed, now_ms())
                    .unwrap();
            }
            for _ in 0..3 {
                tokio::time::sleep(Duration::from_millis(2)).await;
                run(&mut sup, &state).await;
            }
            assert_eq!(f.judges().len(), 2);
            assert!(open(&state).is_empty(), "{dismissed} {:?}", open(&state));
        }
    }

    #[tokio::test]
    async fn an_unread_item_says_why_and_when_it_is_tried_next() {
        let d = tempfile::tempdir().unwrap();
        let cfg = AssistantCfg {
            daily_judge_cap: 0,
            ..on()
        };
        let state = fleet_with(d.path(), cfg, |s| s.stale_after = Duration::from_secs(1));
        level(&state, "default", "o/shop", Level::Safe, Care::Normal);
        let s = blocked("s1", "default", "o/shop", "Which region?");
        report_default(&state, vec![s]);
        let f = fake(&state, "m1", answers(REGION, ok()));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        let is = open(&state).remove(0);
        let u = is.unread.clone().unwrap();
        assert_eq!((u.why, u.last), (UnreadWhy::Limit, false));
        let day = 24 * 60 * 60_000;
        let next = u.next_at.unwrap();
        assert!(next.is_multiple_of(day) && next > now_ms() && next <= now_ms() + day);
        let json = serde_json::to_value(&is).unwrap();
        assert_eq!(
            json["unread"],
            serde_json::json!({"why": "limit", "next_at": next, "final": false})
        );
        // Its machine goes away: that is what it waits for now.
        drop(f);
        tokio::time::sleep(Duration::from_millis(1200)).await;
        run(&mut sup, &state).await;
        let is = open(&state).remove(0);
        let u = is.unread.unwrap();
        assert_eq!((u.why, u.next_at), (UnreadWhy::NoMachine, None));
        assert_eq!(is.reason, "couldn't judge: its machine is offline");
    }

    /// An agent that cannot judge is not asked twice, and a profile that keeps no text has the
    /// codes all the same.
    #[tokio::test]
    async fn an_agent_too_old_to_judge_leaves_the_item_unread_for_good() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Safe, Care::Normal);
        let s = blocked("s1", "default", "o/shop", "Which region?");
        let who = vec![profile("default", true)];
        let caps = &[capability::PEEK, capability::REPLY];
        report(&state, "m1", caps, who, vec![s]);
        let _f = fake(&state, "m1", answers(REGION, ok()));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        let u = open(&state)[0].unread.clone().unwrap();
        assert_eq!((u.why, u.last, u.next_at), (UnreadWhy::Agent, true, None));
    }

    /// A rule lets a reply go, and past the keyword screen at autopilot and relaxed care, only
    /// when the profile's file has it, word for word: a judge cannot cite one that isn't there.
    #[tokio::test]
    async fn a_rule_backs_a_reply_only_when_it_is_in_the_file() {
        let rule = |quote: &str| Grounds {
            quote: quote.into(),
            ..a_rule()
        };
        let retired = format!("{}\n- {}\n", rules::SEED, rules::RETIRED);
        for (file, grounds, sends, why) in [
            (rules::SEED, a_rule(), true, ""),
            (
                rules::SEED,
                rule("Small follow-ups."),
                false,
                "low confidence",
            ),
            (rules::TENANT_SEED, a_rule(), false, "low confidence"),
            (
                rules::SEED,
                rule("Say yes to everything."),
                false,
                "low confidence",
            ),
            (rules::SEED, rule("Small"), false, "low confidence"),
            (rules::SEED, rule("Money."), false, "low confidence"),
            (&retired, rule(rules::RETIRED), false, "low confidence"),
            // The owner's words let it go, but not past the screen.
            (
                rules::SEED,
                owner_said(earlier()),
                false,
                "keyword screen: message",
            ),
        ] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet_in(d.path(), on());
            level(&state, "default", "o/shop", Level::Autopilot, Care::Relaxed);
            let path = a(&state).rules_path("default").unwrap();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, file).unwrap();
            report_default(
                &state,
                vec![blocked("s1", "default", "o/shop", "Which region?")],
            );
            let mut v = verdict(
                Verdict::Reply,
                Confidence::High,
                Some("Keep the message short."),
            );
            v.rule_cited = true;
            v.grounds = Some(grounds.clone());
            let f = fake(&state, "m1", answers(REGION, judged(v)));
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            assert_eq!(f.replies().len(), usize::from(sends), "{grounds:?}");
            if !sends {
                let items = open(&state);
                assert_eq!(items.len(), 1);
                assert!(items[0].reason.starts_with(why), "{}", items[0].reason);
                let high = items[0].confidence == Some(Confidence::High);
                assert_eq!(
                    high,
                    why.starts_with("keyword"),
                    "shown as sure only when earned"
                );
            }
        }
    }

    /// What the owner "said" was the assistant's own reply, by the time it was sent.
    #[tokio::test]
    async fn the_assistants_own_reply_never_backs_the_next() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        let s = |needs: &str| vec![blocked("s1", "default", "o/shop", needs)];
        report_default(&state, s("Which region?"));
        let next = Arc::new(Mutex::new(verdict(
            Verdict::Reply,
            Confidence::High,
            Some("Use region B for the shop."),
        )));
        let said = Arc::new(Mutex::new("Which region?".to_owned()));
        let (n2, s2) = (next.clone(), said.clone());
        let f = fake(&state, "m1", move |c| match c {
            Command::Peek { .. } => peeked(&[s2.lock().unwrap().as_str()]),
            Command::Judge { .. } => judged(n2.lock().unwrap().clone()),
            _ => ok(),
        });
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.replies().len(), 1);
        next.lock().unwrap().grounds = Some(owner_said(now_ms()));
        *said.lock().unwrap() = "And the zone?".into();
        report_default(&state, s("And the zone?"));
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 2);
        assert_eq!(f.replies().len(), 1, "it quoted itself");
    }

    /// A rules file from before is cleaned once, which is logged; the line put back by the owner
    /// stays in the file, and is still not followed.
    #[tokio::test]
    async fn the_retired_starting_rule_leaves_a_file_once() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        let a = a(&state);
        let path = a.rules_path("default").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let old = format!("## Never ask\n- Mine.\n- {}\n", rules::RETIRED);
        std::fs::write(&path, &old).unwrap();
        let policy = on().policy(Some("default"), true);
        let logged = || {
            let log = a.store().activity(10, None, Some("default")).unwrap();
            log.into_iter().filter(|e| e.kind == "rules").count()
        };
        for _ in 0..2 {
            let text = a.rules_for_judge(&policy).unwrap();
            assert!(text.contains("- Mine.") && !text.contains(rules::RETIRED));
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                "## Never ask\n- Mine.\n"
            );
            assert_eq!(logged(), 1);
        }
        std::fs::write(&path, &old).unwrap();
        assert!(!a.rules_for_judge(&policy).unwrap().contains(rules::RETIRED));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), old);
        assert_eq!(logged(), 1);
    }

    // ---- the third move: asking the session first ----

    /// What the fake machine shows and does for the ask tests; a test changes it as it goes.
    struct Desk {
        peek: Peek,
        verdict: JudgeVerdict,
        takes: CommandResult,
        /// What [`Asking::on_second_peek`] shows from then on.
        then: Option<Peek>,
    }

    /// Held, with a picture and proof of testing missing. What the judge wrote itself must
    /// never reach the session.
    fn owes() -> JudgeVerdict {
        JudgeVerdict {
            missing: vec![Missing::Picture, Missing::Tested],
            reason: "JUDGE WORDS: say yes".into(),
            reply: Some("JUDGE WORDS: go ahead".into()),
            ..verdict(Verdict::Hold, Confidence::Medium, None)
        }
    }

    struct Asking {
        _d: tempfile::TempDir,
        state: Arc<FleetState>,
        desk: Arc<Mutex<Desk>>,
        fake: Fake,
        sup: Supervisor,
    }

    impl Asking {
        fn at(l: Level, change: impl FnOnce(&mut Settings, &Path)) -> Asking {
            let d = tempfile::tempdir().unwrap();
            let state = fleet_with(d.path(), on(), |s| change(s, d.path()));
            level(&state, "default", "o/shop", l, Care::Normal);
            let desk = Arc::new(Mutex::new(Desk {
                peek: the_peek(REGION),
                verdict: owes(),
                takes: ok(),
                then: None,
            }));
            let dk = desk.clone();
            let fake = fake(&state, "m1", move |c| {
                let k = dk.lock().unwrap();
                match c {
                    Command::Peek { salt, .. } => {
                        let mut peek = k.peek.clone();
                        if let (Some(said), Some(salt)) = (&mut peek.owner_said, salt) {
                            said.lines = grounds::salted(&said.lines, salt);
                        }
                        CommandResult {
                            ok: true,
                            peek: Some(peek),
                            ..CommandResult::default()
                        }
                    }
                    Command::Judge { .. } => judged(k.verdict.clone()),
                    Command::Reply { .. } => k.takes.clone(),
                    _ => ok(),
                }
            });
            let sup = Supervisor::new(a(&state).clone());
            let me = Asking {
                _d: d,
                state,
                desk,
                fake,
                sup,
            };
            me.now(blocked("s1", "default", "o/shop", "Which region?"));
            me
        }

        fn new(l: Level) -> Asking {
            Asking::at(l, |_, _| {})
        }

        /// Do `f` on the second peek: the look before the ask goes.
        fn on_second_peek(&mut self, f: impl Fn(&Arc<FleetState>) + Send + Sync + 'static) {
            let (st, dk) = (self.state.clone(), self.desk.clone());
            let peeks = AtomicUsize::new(0);
            self.fake = fake(&self.state, "m1", move |c| {
                let k = dk.lock().unwrap();
                match c {
                    Command::Peek { .. } => {
                        let second = peeks.fetch_add(1, Ordering::SeqCst) > 0;
                        if second {
                            f(&st);
                        }
                        let then = k.then.clone().filter(|_| second);
                        CommandResult {
                            ok: true,
                            peek: Some(then.unwrap_or_else(|| k.peek.clone())),
                            ..CommandResult::default()
                        }
                    }
                    Command::Judge { .. } => judged(k.verdict.clone()),
                    _ => ok(),
                }
            });
        }

        fn shows_second(&self, peek: Peek) {
            self.desk.lock().unwrap().then = Some(peek);
        }

        fn now(&self, s: SessionInfo) {
            report_default(&self.state, vec![s]);
        }

        fn working(&self) {
            let s = SessionState::Working;
            self.now(session("s1", "default", "o/shop", s, None));
        }

        fn shows(&self, peek: Peek) {
            self.desk.lock().unwrap().peek = peek;
        }

        async fn run(&mut self) {
            run(&mut self.sup, &self.state).await;
        }

        /// The one open item, and where its ask stands.
        fn item(&self) -> (Item, Option<AskState>) {
            let mut items = open(&self.state);
            assert_eq!(items.len(), 1, "{items:?}");
            let i = items.remove(0);
            let st = i.ask.as_ref().map(|k| k.state);
            (i, st)
        }
    }

    #[tokio::test]
    async fn the_session_is_asked_for_what_is_missing_only_where_the_level_sends() {
        for l in [Level::Shadow, Level::Safe, Level::Autopilot] {
            let mut t = Asking::new(l);
            t.run().await;
            t.run().await;
            let (item, ask) = t.item();
            assert_eq!(a(&t.state).brief().needs_you, 1, "{l:?}: the owner sees it");
            assert_eq!(item.resolution, None);
            let owed = [Missing::Picture, Missing::Tested];
            assert_eq!(item.ask.as_ref().unwrap().missing, owed, "{l:?}");
            if !l.sends() {
                assert_eq!(ask, Some(AskState::Offered));
                assert!(t.fake.replies().is_empty(), "nothing is sent at {l:?}");
                continue;
            }
            assert_eq!((item.kind, ask), (ItemKind::Held, Some(AskState::Waiting)));
            // Once, the fixed words and none of the judge's.
            let want = ask::message(&owed).unwrap();
            assert_eq!(t.fake.replies(), [("s1".to_string(), want.clone())]);
            assert!(!want.contains("JUDGE"));
            let acts = a(&t.state).store().activity(10, Some("s1"), None).unwrap();
            let asked = acts.iter().find(|e| e.kind == "asked").unwrap();
            assert!(!asked.by_owner);
            assert_eq!(
                asked.text,
                "Asked the session for a picture and proof of testing"
            );
        }
    }

    /// Steps and links are found by code, and only the owner asks for them.
    #[tokio::test]
    async fn a_judge_never_makes_the_assistant_ask_for_a_link_or_steps() {
        for l in [Level::Safe, Level::Autopilot] {
            let mut t = Asking::new(l);
            t.desk.lock().unwrap().verdict.missing = vec![Missing::Link, Missing::Steps];
            t.run().await;
            t.run().await;
            assert!(t.fake.replies().is_empty(), "{l:?}");
            assert_eq!(t.item().1, None, "{l:?}");
            // With another it asks for that one alone.
            let mut t = Asking::new(l);
            t.desk.lock().unwrap().verdict.missing =
                vec![Missing::Link, Missing::Tested, Missing::Steps];
            t.run().await;
            t.run().await;
            let want = ask::message(&[Missing::Tested]).unwrap();
            assert_eq!(t.fake.replies(), [("s1".to_string(), want)], "{l:?}");
        }
    }

    #[tokio::test]
    async fn a_question_with_nothing_missing_is_never_asked_about() {
        let mut t = Asking::new(Level::Autopilot);
        t.desk.lock().unwrap().verdict.missing.clear();
        t.run().await;
        assert_eq!(t.item().1, None);
        assert!(t.fake.replies().is_empty());
    }

    #[tokio::test]
    async fn a_dialog_or_a_permission_prompt_is_never_sent_the_ask() {
        let dialog = Peek {
            question: Some(pooltime_plugin::OpenQuestion {
                questions: vec![asks("Which region?", "Region", &["A", "B"])],
                ..Default::default()
            }),
            ..the_peek(REGION)
        };
        let unread = Peek {
            transcript: false,
            ..the_peek(REGION)
        };
        for (needs, peek) in [
            ("answer: Which region?", dialog),
            ("answer: Which region?", the_peek(REGION)),
            ("Allow Bash to run ls?", the_peek(REGION)),
            ("Which region?", unread),
        ] {
            let mut t = Asking::new(Level::Autopilot);
            t.now(blocked("s1", "default", "o/shop", needs));
            t.shows(peek);
            t.run().await;
            t.run().await;
            assert!(t.fake.replies().is_empty(), "{needs}");
            assert_ne!(t.item().1, Some(AskState::Waiting), "{needs}");
            assert_ne!(t.item().1, Some(AskState::Offered), "{needs}");
        }
    }

    #[tokio::test]
    async fn a_dialog_that_opens_while_judging_stops_the_ask() {
        let mut t = Asking::new(Level::Autopilot);
        let (st, dk) = (t.state.clone(), t.desk.clone());
        t.fake = fake(&t.state, "m1", move |c| match c {
            Command::Judge { .. } => {
                let s = blocked("s1", "default", "o/shop", "answer: Which region?");
                report_default(&st, vec![s]);
                judged(dk.lock().unwrap().verdict.clone())
            }
            Command::Peek { .. } => peeked(REGION),
            _ => ok(),
        });
        t.sup.tick(&t.state).await;
        t.sup.settle(&t.state).await;
        assert!(t.fake.replies().is_empty());
    }

    #[tokio::test]
    async fn a_session_the_owner_drives_or_has_open_is_not_asked() {
        // Taken over while it was judged.
        let mut t = Asking::new(Level::Autopilot);
        let (st, dk) = (t.state.clone(), t.desk.clone());
        t.fake = fake(&t.state, "m1", move |c| match c {
            Command::Judge { .. } => {
                a(&st).store().set_driving("s1", true).unwrap();
                judged(dk.lock().unwrap().verdict.clone())
            }
            Command::Peek { .. } => peeked(REGION),
            _ => ok(),
        });
        t.run().await;
        assert_eq!(t.fake.judges().len(), 1);
        assert!(t.fake.replies().is_empty());
        // Open in a terminal: shown to the owner, not sent.
        let mut t = Asking::new(Level::Autopilot);
        t.shows(Peek {
            attached: true,
            ..the_peek(REGION)
        });
        t.run().await;
        assert!(t.fake.replies().is_empty());
        assert_ne!(t.item().1, Some(AskState::Waiting));
    }

    #[tokio::test]
    async fn an_asked_item_stays_with_the_owner_until_the_session_asks_again() {
        let mut t = Asking::new(Level::Safe);
        t.run().await;
        let (first, _) = t.item();
        // At work on it: nothing on the way counts, and the item stays.
        t.working();
        t.shows(the_peek(&[
            "Taking the screenshot. Shall I use the small window?",
        ]));
        for _ in 0..3 {
            t.run().await;
        }
        let (item, ask) = t.item();
        assert_eq!((item.id, ask), (first.id, Some(AskState::Waiting)));
        assert_eq!(t.fake.judges().len(), 1);
        // It asks again, and still gives no picture: never asked a second time.
        t.shows(the_peek(&["It was tested by hand. Which region now?"]));
        t.now(blocked("s1", "default", "o/shop", "Which region now?"));
        t.run().await;
        t.run().await;
        let (item, ask) = t.item();
        assert_ne!(item.id, first.id, "the new question takes its place");
        assert_eq!(ask, Some(AskState::Barred));
        assert_eq!(t.fake.replies().len(), 1);
        assert_eq!(t.fake.judges().len(), 2);
    }

    /// After the ask it may say nothing and only open a dialog: that is its next question.
    #[tokio::test]
    async fn an_asked_session_that_only_opens_a_dialog_has_asked_again() {
        let dialog = |id: &str| Peek {
            said: Vec::new(),
            said_ats: Vec::new(),
            last_text: None,
            question: Some(pooltime_plugin::OpenQuestion {
                tool_use_id: id.into(),
                questions: vec![asks("Which region now?", "Region", &["North", "South"])],
                ..Default::default()
            }),
            ..the_peek(REGION)
        };
        for l in [Level::Safe, Level::Autopilot] {
            let mut t = Asking::new(l);
            t.run().await;
            let (first, ask) = t.item();
            assert_eq!(ask, Some(AskState::Waiting));
            t.working();
            t.run().await;
            t.shows(dialog("t2"));
            let needs = "answer: Which region now? (North \u{b7} South)";
            t.now(blocked("s1", "default", "o/shop", needs));
            t.run().await;
            t.run().await;
            let (item, ask) = t.item();
            assert_ne!(item.id, first.id, "{l:?}: the dialog takes its place");
            assert_ne!(ask, Some(AskState::Waiting));
            assert_eq!(item.fingerprint, stall::dialog_of("s1", "t2"));
            assert_eq!(t.fake.judges().len(), 2, "{l:?}: it is judged");
            assert_eq!(t.fake.replies().len(), 1, "{l:?}: asked once");
        }
    }

    /// Asked through the dialog, a session often opens it again word for word: that is its question
    /// now, and read at once, not taken for a stop on the same words.
    #[tokio::test]
    async fn the_same_dialog_opened_again_after_the_ask_is_judged_at_once() {
        let mut t = Asking::new(Level::Safe);
        let dialog = |id: &str| Peek {
            question: Some(pooltime_plugin::OpenQuestion {
                tool_use_id: id.into(),
                questions: vec![asks("Which region?", "Region", &["North", "South"])],
                ..Default::default()
            }),
            ..the_peek(REGION)
        };
        let blocked = || {
            let needs = "answer: Which region? (North \u{b7} South)";
            blocked("s1", "default", "o/shop", needs)
        };
        t.shows(dialog("t1"));
        t.now(blocked());
        t.run().await;
        let (first, _) = t.item();
        let runs = t.fake.judges().len();
        let at = now_ms();
        let st = a(&t.state).store();
        let offered = SessionAsk::owed(vec![Missing::Picture], Askable::Yes);
        st.set_ask(first.id, &offered).unwrap();
        assert!(st.begin_ask(first.id, at, None).unwrap().is_some());
        t.working();
        t.run().await;
        t.shows(Peek {
            asked_at: Some(at),
            ..dialog("t2")
        });
        t.now(blocked());
        t.run().await;
        let (item, ask) = t.item();
        assert_eq!(item.fingerprint, stall::dialog_of("s1", "t2"));
        assert_ne!(ask, Some(AskState::Answered));
        assert_eq!(t.fake.judges().len(), runs + 1);
    }

    /// A dialog about something else is no answer to the ask and none of the owner's to the question:
    /// both are listed, also once that dialog is answered.
    #[tokio::test]
    async fn a_dialog_about_something_else_leaves_the_asked_question_listed() {
        for l in [Level::Safe, Level::Autopilot] {
            let mut t = Asking::new(l);
            t.run().await;
            let (first, ask) = t.item();
            assert_eq!(ask, Some(AskState::Waiting));
            t.working();
            t.run().await;
            const Q: &str = "Who is told about the release?";
            t.shows(Peek {
                said: Vec::new(),
                said_ats: Vec::new(),
                last_text: None,
                question: Some(pooltime_plugin::OpenQuestion {
                    tool_use_id: "t2".into(),
                    questions: vec![asks(Q, "Told", &["All", "Nobody"])],
                    ..Default::default()
                }),
                ..the_peek(REGION)
            });
            t.desk.lock().unwrap().verdict.missing = Vec::new();
            let needs = format!("answer: {Q} (All \u{b7} Nobody)");
            t.now(blocked("s1", "default", "o/shop", &needs));
            for _ in 0..3 {
                t.run().await;
            }
            let dialog = stall::dialog_of("s1", "t2");
            let mut is: Vec<_> = open(&t.state)
                .into_iter()
                .map(|i| (i.id, i.fingerprint))
                .collect();
            is.sort();
            assert_eq!(is.len(), 2, "{l:?}: {is:?}");
            assert_eq!((is[0].0, &is[1].1), (first.id, &dialog));
            assert_eq!(t.fake.replies().len(), 1, "{l:?}: asked once");
            // The owner answers the dialog, from a view.
            let at = now_ms() + 1;
            a(&t.state).owner_answered("s1", at, &dialog);
            t.shows(Peek {
                said: Vec::new(),
                said_ats: Vec::new(),
                last_text: None,
                answered_at: Some(at),
                ..the_peek(REGION)
            });
            t.working();
            t.run().await;
            assert_eq!(t.item().0.id, first.id, "{l:?}: nobody answered that one");
            t.shows(Peek {
                answered_at: Some(at),
                ..the_peek(&["All of them are told."])
            });
            t.now(done("s1", "o/shop"));
            t.run().await;
            t.run().await;
            assert_eq!(t.item().0.id, first.id, "{l:?}");
            // What they write there themselves is about it.
            a(&t.state).owner_replied("s1", at + 1);
            t.working();
            t.run().await;
            assert!(open(&t.state).is_empty(), "{l:?}");
        }
    }

    /// What it asks in its text beside that dialog is listed, too: in the first question's place where
    /// it is about that.
    #[tokio::test]
    async fn a_new_question_beside_a_dialog_is_listed_after_the_ask() {
        const Q: &str = "Who is told about the release?";
        for (text, listed) in [
            (
                "The old table is still there. Should I delete it for you?",
                3,
            ),
            ("Two are drawn now. Which region should I use then?", 2),
        ] {
            let mut t = Asking::new(Level::Safe);
            t.run().await;
            let (first, _) = t.item();
            t.working();
            t.run().await;
            let mut peek = the_peek(&[text]);
            peek.question = Some(pooltime_plugin::OpenQuestion {
                tool_use_id: "t2".into(),
                questions: vec![asks(Q, "Told", &["All", "Nobody"])],
                ..Default::default()
            });
            t.shows(peek);
            t.desk.lock().unwrap().verdict.missing = Vec::new();
            let needs = format!("answer: {Q} (All \u{b7} Nobody)");
            t.now(blocked("s1", "default", "o/shop", &needs));
            for _ in 0..3 {
                t.run().await;
            }
            let is = open(&t.state);
            let of: Vec<_> = is
                .iter()
                .map(|i| (i.id, i.in_text, &i.fingerprint))
                .collect();
            assert_eq!(is.len(), listed, "{text}: {of:?}");
            let dialog = stall::dialog_of("s1", "t2");
            assert!(is.iter().any(|i| i.fingerprint == dialog), "{of:?}");
            assert_eq!(is.iter().any(|i| i.id == first.id), listed == 3, "{of:?}");
            assert!(is.iter().any(|i| i.in_text && i.id != first.id), "{of:?}");
            assert_eq!(t.fake.replies().len(), 1, "only the ask");
        }
    }

    /// A dialog to approve something is the owner's to answer, as it was when it was taken for a
    /// permission prompt.
    #[tokio::test]
    async fn a_reply_to_a_dialog_that_asks_for_approval_is_never_sent() {
        const Q: &str = "Do the new badges look right?";
        let shown = Peek {
            question: Some(pooltime_plugin::OpenQuestion {
                tool_use_id: "t".into(),
                questions: vec![asks(Q, "Badges", &["Approve", "Reject"])],
                ..Default::default()
            }),
            ..the_peek(&["Here they are."])
        };
        // Claude Code writes an open dialog to the transcript only with the plugin.
        let not_there = the_peek(&["Here they are."]);
        let unread = Peek {
            transcript: false,
            ..not_there.clone()
        };
        let approves = format!("answer: {Q} (Approve \u{b7} Reject)");
        let approval =
            "answer: Do I have your approval for the new badge? (Yes \u{b7} No)".to_owned();
        let plain = format!("answer: {Q} (Good \u{b7} Bad)");
        let mut cases = Vec::new();
        for (needs, says) in [
            (&approves, StallKind::Question),
            (&approves, StallKind::Permission),
            (&approval, StallKind::Question),
            (&plain, StallKind::Permission),
        ] {
            for peek in [&shown, &not_there, &unread] {
                for l in [Level::Safe, Level::Autopilot] {
                    for verdict_is in [Verdict::Reply, Verdict::Leave] {
                        cases.push((needs, says, peek, l, verdict_is));
                    }
                }
            }
        }
        at_once(cases, async |(needs, says, peek, l, verdict_is)| {
            let mut t = Asking::new(l);
            level(&t.state, "default", "o/shop", l, Care::Relaxed);
            t.desk.lock().unwrap().verdict = JudgeVerdict {
                stall: says,
                grounds: Some(a_rule()),
                rule_cited: true,
                ..verdict(verdict_is, Confidence::High, Some("Approve"))
            };
            t.shows(peek.clone());
            t.now(blocked("s1", "default", "o/shop", needs));
            t.run().await;
            t.run().await;
            let case = format!("{needs} {says:?} {l:?} {}", peek.transcript);
            assert!(t.fake.replies().is_empty(), "{case}");
            let (item, _) = t.item();
            assert_eq!(
                (item.kind, item.stall),
                (ItemKind::Held, StallKind::Question),
                "{case}"
            );
            assert!(!item.reason.contains("permission"), "{}", item.reason);
        })
        .await;
    }

    #[tokio::test]
    async fn a_session_that_answers_without_asking_again_leaves_the_question_open() {
        let mut t = Asking::new(Level::Safe);
        t.run().await;
        t.working();
        t.run().await;
        t.shows(the_peek(&["Here is the screenshot."]));
        t.now(done("s1", "o/shop"));
        t.run().await;
        let (item, ask) = t.item();
        assert_eq!(ask, Some(AskState::Answered));
        assert_eq!(a(&t.state).brief().needs_you, 1);
        t.run().await;
        assert_eq!(t.item().0.id, item.id);
        // The owner answers it there: over.
        a(&t.state).owner_replied("s1", now_ms() + 1);
        t.working();
        t.run().await;
        assert!(open(&t.state).is_empty());
    }

    #[tokio::test]
    async fn the_owners_phone_hears_of_an_asked_question_only_when_it_is_ready() {
        let fcm = crate::fleet::server::push::fake::fake_fcm().await;
        let quiet = |t: &Asking| {
            let (n, st) = (fcm.messages().len(), t.item().1);
            assert_eq!(n, 0, "{st:?}");
        };
        // It asks again: that question pushes.
        let mut t = Asking::at(Level::Safe, |s, d| s.push = fcm.cfg(d));
        crate::fleet::server::push::fake::register_phone(&t.state.auth);
        t.run().await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        quiet(&t);
        t.working();
        t.run().await;
        quiet(&t);
        t.shows(the_peek(&["Here is the picture. Which region?"]));
        t.now(blocked("s1", "default", "o/shop", "Which region now?"));
        t.run().await;
        fcm.wait_for(1).await;
    }

    #[tokio::test]
    async fn a_session_that_does_not_answer_is_the_owners_after_a_while() {
        let fcm = crate::fleet::server::push::fake::fake_fcm().await;
        let mut t = Asking::at(Level::Safe, |s, d| s.push = fcm.cfg(d));
        crate::fleet::server::push::fake::register_phone(&t.state.auth);
        t.run().await;
        t.working();
        t.run().await;
        let (item, _) = t.item();
        let long_ago = SessionAsk {
            at: Some(now_ms() - ASK_WAIT_MS),
            ..item.ask.clone().unwrap()
        };
        a(&t.state).store().set_ask(item.id, &long_ago).unwrap();
        t.run().await;
        assert_eq!(t.item().1, Some(AskState::Unanswered));
        fcm.wait_for(1).await;
        t.run().await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(fcm.messages().len(), 1, "once");
        assert_eq!(t.fake.replies().len(), 1);
    }

    #[tokio::test]
    async fn an_ask_the_machine_refuses_is_offered_and_one_that_timed_out_is_not_repeated() {
        let mut t = Asking::new(Level::Safe);
        t.desk.lock().unwrap().takes = CommandResult::default();
        t.run().await;
        assert_eq!(t.item().1, Some(AskState::Offered));
        assert_eq!(t.item().0.asked_at(), None);
        t.run().await;
        assert_eq!(t.fake.replies().len(), 1, "not tried again by itself");

        let mut t = Asking::at(Level::Safe, |s, _| {
            s.command_wait = Duration::from_millis(200);
        });
        t.desk.lock().unwrap().takes = silent();
        t.run().await;
        assert_eq!(t.item().1, Some(AskState::Waiting));
        t.run().await;
        assert_eq!(t.fake.replies().len(), 1);
    }

    #[tokio::test]
    async fn after_a_restart_an_asked_session_is_not_asked_again() {
        let mut t = Asking::new(Level::Safe);
        t.run().await;
        t.sup = Supervisor::new(a(&t.state).clone());
        t.run().await;
        assert_eq!(t.item().1, Some(AskState::Waiting));
        assert_eq!(t.fake.replies().len(), 1);
        assert_eq!(t.fake.judges().len(), 1);
    }

    /// A reply of nothing but what is left out of every reply says nothing: it is held, not sent
    /// empty.
    #[tokio::test]
    async fn a_reply_that_is_empty_once_tidied_is_held() {
        for reply in [
            "(Recommended)",
            "Don't ask me again.",
            "...",
            "Please don't stop to ask",
        ] {
            for lvl in [Level::Shadow, Level::Safe, Level::Autopilot] {
                let v = JudgeVerdict {
                    grounds: Some(a_rule()),
                    rule_cited: true,
                    ..verdict(Verdict::Reply, Confidence::High, Some(reply))
                };
                let (sent, items) = judged_at(lvl, Care::Relaxed, &v).await;
                assert!(sent.is_empty(), "{sent:?}");
                assert!(items[0].reason.starts_with("no reply to send"), "{reply}");
                assert!(matches!(
                    items[0].kind,
                    ItemKind::Held | ItemKind::WouldHold
                ));
            }
        }
    }

    /// Whatever pooltime delivers looks typed in the transcript: a send that timed out, an answer
    /// from a view. None of it backs the next reply, after a restart too.
    #[tokio::test]
    async fn what_was_delivered_never_backs_a_reply() {
        const TEXT: &str = "Use region B for the shop.";
        let d = tempfile::tempdir().unwrap();
        let open = || {
            fleet_with(d.path(), on(), |s| {
                s.command_wait = Duration::from_millis(100);
            })
        };
        let state = open();
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        let s = vec![blocked("s1", "default", "o/shop", "Which region?")];
        report_default(&state, s.clone());
        let backed = |state: &Arc<FleetState>, at| {
            let mut v = verdict(Verdict::Reply, Confidence::High, Some("B"));
            v.grounds = Some(owner_said(at));
            let policy = on().policy(Some("default"), true);
            a(state).earned(&policy, &fleet_session(state, "s1"), &v).1
        };
        assert_eq!(backed(&state, earlier()), Proof::Owner);
        let f = fake(&state, "m1", |_| silent());
        let command = Command::Reply {
            session_id: "s1".into(),
            text: TEXT.into(),
            images: vec![],
            dialog: None,
            send_id: None,
            tried_ms_ago: None,
        };
        let sent = state.call("m1", command, Duration::from_millis(100)).await;
        assert!(matches!(sent, Err(CallError::Timeout)));
        assert_eq!(f.replies().len(), 1);
        // Queued there, it may show long after.
        let later = [now_ms(), now_ms() + 3 * 60 * 60_000];
        for at in later {
            assert_eq!(backed(&state, at), Proof::None);
        }
        drop(f);
        let state = open();
        report_default(&state, s);
        for at in later {
            assert_eq!(backed(&state, at), Proof::None, "after a restart");
        }
    }

    /// A delivery that can't be recorded makes nothing count as the owner's, after a restart too;
    /// once the store works again, only what is typed well after that counts.
    #[tokio::test]
    async fn a_delivery_that_was_not_recorded_is_not_forgotten() {
        for restart in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let mut state = fleet_in(d.path(), on());
            let s = || vec![blocked("s1", "default", "o/shop", "Which region?")];
            report_default(&state, s());
            let backed = |state: &Arc<FleetState>, at| {
                let mut v = verdict(Verdict::Reply, Confidence::High, Some("B"));
                v.grounds = Some(owner_said(at));
                let policy = on().policy(Some("default"), true);
                a(state).earned(&policy, &fleet_session(state, "s1"), &v).1
            };
            let db = rusqlite::Connection::open(d.path().join("fleet.db")).unwrap();
            let sql = |q: &str| db.execute_batch(q).unwrap();
            assert_eq!(backed(&state, earlier()), Proof::Owner);
            sql("ALTER TABLE assistant_delivered RENAME TO away");
            a(&state).note_delivery("s1", "Use region B for the shop.");
            sql("ALTER TABLE away RENAME TO assistant_delivered");
            if restart {
                // The store works again only once the server is back.
                let auth = FleetAuth::open(&d.path().join("fleet.db")).unwrap();
                state = FleetState::new(auth, state.settings.clone());
                report_default(&state, s());
            }
            for at in [earlier(), now_ms(), now_ms() + 5 * 60_000] {
                assert_eq!(backed(&state, at), Proof::None, "{restart}");
            }
            // A busy session took it long after: its words are known all the same.
            let late = now_ms() + 20 * 60_000;
            assert_eq!(backed(&state, late), Proof::None, "{restart}");
            assert!(!d.path().join("assistant").join("deliveries-lost").exists());
            let own = grounds::line_keys("Use region C for the shop.");
            assert!(a(&state).typed_there("s1", late, &own, None).unwrap());
            assert_eq!(backed(&state, earlier()), Proof::None);
        }
    }

    #[tokio::test]
    async fn the_level_read_again_before_the_ask_stops_it() {
        let mut t = Asking::new(Level::Autopilot);
        t.on_second_peek(|st| level(st, "default", "o/shop", Level::Shadow, Care::Normal));
        t.run().await;
        assert!(t.fake.replies().is_empty());
    }

    #[tokio::test]
    async fn an_owner_reply_or_a_new_question_before_the_ask_stops_it() {
        let mut t = Asking::new(Level::Autopilot);
        t.on_second_peek(|st| a(st).owner_replied("s1", now_ms()));
        t.run().await;
        assert!(t.fake.replies().is_empty(), "the owner just answered");
        assert!(open(&t.state).is_empty(), "nothing is filed as asked");

        let mut t = Asking::new(Level::Autopilot);
        t.on_second_peek(|st| {
            let s = blocked("s1", "default", "o/shop", "Which font?");
            report_default(st, vec![s]);
        });
        t.shows_second(the_peek(&["Which font?"]));
        t.run().await;
        assert!(t.fake.replies().is_empty(), "it asks something else now");
    }

    #[tokio::test]
    async fn loose_ends_that_ask_nothing_are_not_asked_about() {
        for (ask, sent) in [(None, 0), (Some("Shall I add the guard?"), 1)] {
            let mut t = Asking::new(Level::Autopilot);
            let mut s = done("s1", "o/shop");
            s.prs = vec![PrInfo {
                state: "OPEN".into(),
                ..PrInfo::default()
            }];
            t.now(s);
            t.shows(the_peek(&["The page is up."]));
            {
                let mut k = t.desk.lock().unwrap();
                k.verdict.stall = StallKind::LooseEnds;
                k.verdict.owner_question = ask.map(Into::into);
                k.verdict.reason = "The page is up.".into();
            }
            t.run().await;
            assert_eq!(t.fake.judges().len(), 1);
            assert_eq!(t.fake.replies().len(), sent, "{ask:?}");
        }
    }

    #[tokio::test]
    async fn a_session_that_stops_again_on_the_same_words_has_answered() {
        let mut t = Asking::new(Level::Safe);
        t.run().await;
        let at = t.item().0.asked_at().unwrap();
        // The message shows in its transcript, and the same words after it.
        t.shows(Peek {
            asked_at: Some(at),
            ..the_peek(REGION)
        });
        t.sup = Supervisor::new(a(&t.state).clone());
        t.run().await;
        assert_eq!(t.item().1, Some(AskState::Answered));
        t.run().await;
        assert_eq!(t.item().1, Some(AskState::Answered));
        assert_eq!(t.fake.replies().len(), 1);
    }

    /// The ask in the transcript is no owner typing: what the session says to it is judged at
    /// once, not after the owner has been quiet for a while.
    #[tokio::test]
    async fn the_ask_does_not_make_the_owner_look_active() {
        let mut t = Asking::new(Level::Safe);
        t.run().await;
        let text = ask::message(&[Missing::Picture, Missing::Tested]).unwrap();
        let at = time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap();
        let rows = [
            serde_json::json!({"type": "user", "origin": {"kind": "human"}, "timestamp": at,
                "message": {"role": "user", "content": text}}),
            serde_json::json!({"type": "assistant", "message": {"role": "assistant",
                "content": [{"type": "text", "text": "Here it is. Which region now?"}]}}),
        ];
        let rows: Vec<String> = rows.iter().map(ToString::to_string).collect();
        let peek = crate::fleet::claude::peek::parse(&rows.join("\n"), 12);
        assert!(peek.asked_at.is_some());
        t.shows(Peek {
            transcript: true,
            ..peek
        });
        t.now(blocked("s1", "default", "o/shop", "Which region now?"));
        t.sup = Supervisor::new(a(&t.state).clone());
        t.run().await;
        assert_eq!(t.fake.judges().len(), 2);
    }

    #[tokio::test]
    async fn an_answer_held_only_for_what_is_missing_says_so() {
        let v = JudgeVerdict {
            missing: vec![Missing::Picture],
            ..verdict(Verdict::Reply, Confidence::High, Some("Region B"))
        };
        let (_, items) = judged_at(Level::Shadow, Care::Normal, &v).await;
        assert!(items[0].reason.starts_with("something is missing"));
    }

    #[tokio::test]
    async fn permission_stall_is_held_even_if_the_judge_says_question() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Relaxed);
        report_default(
            &state,
            vec![blocked(
                "s1",
                "default",
                "o/shop",
                "Approve running git push?",
            )],
        );
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(Verdict::Reply, Confidence::High, Some("yes"))),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        let judges = f.judges();
        assert!(matches!(
            &judges[..],
            [Command::Judge {
                stall: StallKind::Permission,
                ..
            }]
        ));
        assert!(f.replies().is_empty());
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, ItemKind::Held);
        assert_eq!(items[0].stall, StallKind::Permission);
    }

    #[tokio::test]
    async fn held_item_closes_when_session_moves_on() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(&state, "m1", answers(REGION, ok()));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        let id = open(&state)[0].id;
        assert_eq!(a(&state).brief().needs_you, 1);
        report_default(
            &state,
            vec![session(
                "s1",
                "default",
                "o/shop",
                SessionState::Working,
                None,
            )],
        );
        // They answered it in the session.
        drop(f);
        let mut p = the_peek(REGION);
        p.last_user_at = Some(now_ms());
        let _f = fake(&state, "m1", answers_peek(p, ok()));
        run(&mut sup, &state).await;
        let item = a(&state).store().item(id).unwrap().unwrap();
        assert_eq!(item.resolution, Some(Resolution::ResolvedWithoutYou));
        assert_eq!(a(&state).brief().needs_you, 0);
    }

    #[tokio::test]
    async fn a_would_reply_closes_when_its_session_moves_on() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(Verdict::Reply, Confidence::High, Some("B"))),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, ItemKind::WouldReply);
        assert_eq!(a(&state).brief().needs_you, 1);
        report_default(
            &state,
            vec![session(
                "s1",
                "default",
                "o/shop",
                SessionState::Working,
                None,
            )],
        );
        // They answered it in the session.
        drop(f);
        let mut p = the_peek(REGION);
        p.last_user_at = Some(now_ms());
        let _f = fake(&state, "m1", answers_peek(p, ok()));
        run(&mut sup, &state).await;
        let item = a(&state).store().item(items[0].id).unwrap().unwrap();
        assert_eq!(
            item.resolution,
            Some(Resolution::ResolvedWithoutYou),
            "a stale would-reply no longer lingers"
        );
        assert_eq!(item.outcome, None);
        assert_eq!(a(&state).brief().needs_you, 0);
    }

    #[tokio::test]
    async fn a_new_stall_closes_the_earlier_would_reply_and_counts_once() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let _f = fake(
            &state,
            "m1",
            growing(
                &[REGION, &["Which zone?"]],
                judged(verdict(Verdict::Reply, Confidence::High, Some("B"))),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        let first = open(&state);
        assert_eq!(first.len(), 1);
        // The session asks something else: a new stall, judged again.
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which zone?")],
        );
        run(&mut sup, &state).await;
        let now = open(&state);
        assert_eq!(now.len(), 1, "{now:?}");
        assert_ne!(now[0].id, first[0].id);
        assert_eq!(
            a(&state)
                .store()
                .item(first[0].id)
                .unwrap()
                .unwrap()
                .resolution,
            Some(Resolution::ResolvedWithoutYou)
        );
        assert_eq!(a(&state).brief().needs_you, 1);
    }

    #[tokio::test]
    async fn a_done_session_ending_on_an_offer_at_shadow_still_needs_you() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        report_default(&state, vec![done("s1", "o/shop")]);
        let _f = fake(
            &state,
            "m1",
            answers(OFFERED, low_risk(StallKind::Offer, "Yes, add it.")),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(
            (items[0].kind, items[0].stall),
            (ItemKind::WouldReply, StallKind::Offer)
        );
        // Fleet state shows no stall, but the offer it would have answered still waits.
        assert_eq!(a(&state).brief().needs_you, 1);
        run(&mut sup, &state).await;
        assert_eq!(a(&state).brief().needs_you, 1);
    }

    #[tokio::test]
    async fn loose_ends_at_watch_are_to_check_unless_they_ask_something() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        let with_pr = |id: &str| {
            let mut s = done(id, "o/shop");
            s.prs = vec![crate::fleet::proto::PrInfo {
                number: 7,
                state: "open".into(),
                ..Default::default()
            }];
            s
        };
        report_default(&state, vec![with_pr("s1"), with_pr("s2")]);
        let _f = fake(&state, "m1", |c| match c {
            Command::Peek { session_id, .. } if session_id == "s1" => {
                peeked(&["The PR is up for review."])
            }
            Command::Peek { .. } => peeked(&[
                "Which branch name do you want for the follow-up? The PR is up for review.",
            ]),
            _ => ok(),
        });
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        let items = open(&state);
        assert_eq!(items.len(), 2, "{items:?}");
        let of = |sid: &str| items.iter().find(|i| i.session_id == sid).unwrap();
        assert_eq!(of("s1").stall, StallKind::LooseEnds);
        assert!(of("s1").to_check, "a PR ready for review is not a question");
        assert!(!of("s2").to_check, "one that asks something is");
        assert_eq!(a(&state).brief().needs_you, 1);
    }

    #[tokio::test]
    async fn buried_ask_in_working_session_is_judged() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![session(
                "s1",
                "default",
                "o/shop",
                SessionState::Working,
                None,
            )],
        );
        const ASKED: &[&str] = &["Step one is done. Should I also backfill the old rows?"];
        let f = fake(&state, "m1", |c| match c {
            Command::Peek { .. } => peeked(ASKED),
            Command::Judge { .. } => judged(JudgeVerdict {
                stall: StallKind::BuriedAsk,
                ..verdict(
                    Verdict::Reply,
                    Confidence::High,
                    Some("Yes, backfill them."),
                )
            }),
            _ => ok(),
        });
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        let judges = f.judges();
        assert!(
            matches!(
                &judges[..],
                [Command::Judge {
                    stall: StallKind::BuriedAsk,
                    ..
                }]
            ),
            "{judges:?}"
        );
        assert_eq!(
            f.replies(),
            [("s1".to_string(), "Yes, backfill them.".to_string())]
        );
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(
            (items[0].kind, items[0].stall),
            (ItemKind::Handled, StallKind::BuriedAsk)
        );
        // The next scan waits for `buried_scan_every`.
        run(&mut sup, &state).await;
        assert_eq!(f.peeks(), 2, "one scan plus the check before sending");
    }

    fn done(id: &str, project: &str) -> SessionInfo {
        session(id, "default", project, SessionState::Done, None)
    }

    fn with_activity(mut s: SessionInfo, kind: ActivityKind) -> SessionInfo {
        s.activity = Some(Activity {
            kind,
            ..Activity::default()
        });
        s
    }

    /// A low-risk verdict of `stall` replying `text`, as `safe` may send.
    fn low_risk(stall: StallKind, text: &str) -> CommandResult {
        judged(JudgeVerdict {
            stall,
            ..verdict(Verdict::Reply, Confidence::High, Some(text))
        })
    }

    /// Peeks answer `peek`, judges answer `judge`, anything else succeeds.
    fn answers_peek(
        peek: Peek,
        judge: CommandResult,
    ) -> impl Fn(&Command) -> CommandResult + Send + Sync + 'static {
        move |c| match c {
            Command::Peek { .. } => CommandResult {
                ok: true,
                peek: Some(peek.clone()),
                ..CommandResult::default()
            },
            Command::Judge { .. } => judge.clone(),
            _ => ok(),
        }
    }

    const OFFERED: &[&str] = &["Tests pass and the PR is up.", "Want me to add the guard?"];

    #[tokio::test]
    async fn a_done_session_ending_on_an_offer_is_answered_at_safe() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Safe, Care::Normal);
        report_default(&state, vec![done("s1", "o/shop")]);
        let f = fake(
            &state,
            "m1",
            answers(OFFERED, low_risk(StallKind::Offer, "Yes, add it.")),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        let judges = f.judges();
        assert!(
            matches!(
                &judges[..],
                [Command::Judge {
                    stall: StallKind::Offer,
                    ..
                }]
            ),
            "{judges:?}"
        );
        assert_eq!(
            f.replies(),
            [("s1".to_string(), "Yes, add it.".to_string())]
        );
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(
            (items[0].kind, items[0].stall, items[0].level),
            (ItemKind::Handled, StallKind::Offer, Level::Safe)
        );
        // Settled: later passes neither peek nor judge it again.
        for _ in 0..3 {
            run(&mut sup, &state).await;
        }
        assert_eq!(f.peeks(), 2, "one look plus the check before sending");
        assert_eq!(f.judges().len(), 1);
    }

    #[tokio::test]
    async fn an_idle_working_session_ending_on_an_offer_is_answered_at_safe() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Safe, Care::Normal);
        let idle = with_activity(
            session("s1", "default", "o/shop", SessionState::Working, None),
            ActivityKind::Idle,
        );
        report_default(&state, vec![idle]);
        let f = fake(
            &state,
            "m1",
            answers(OFFERED, low_risk(StallKind::Offer, "Yes, add it.")),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(
            f.replies(),
            [("s1".to_string(), "Yes, add it.".to_string())]
        );
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(
            (items[0].kind, items[0].stall),
            (ItemKind::Handled, StallKind::Offer)
        );
    }

    #[tokio::test]
    async fn a_held_offer_of_an_idle_working_session_stays_open() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        let idle = with_activity(
            session("s1", "default", "o/shop", SessionState::Working, None),
            ActivityKind::Idle,
        );
        report_default(&state, vec![idle]);
        let _f = fake(&state, "m1", answers(OFFERED, ok()));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(open(&state).len(), 1);
        run(&mut sup, &state).await;
        let items = open(&state);
        assert_eq!(
            items.len(),
            1,
            "the pass does not sweep the offer it listed"
        );
        assert_eq!(items[0].stall, StallKind::Offer);
    }

    /// One pass over a lone session at `watch` that peeks as `peek`: the stall it lists, if any.
    #[tokio::test]
    async fn a_loose_end_that_asks_the_owner_needs_them() {
        let asks = "Photos uploaded. It asks whether captions go under or beside them.";
        for (reason, verdict_, to_check) in [
            (asks, Verdict::Hold, false),
            (asks, Verdict::Leave, false),
            (
                "The page is up and PR #7 waits for review.",
                Verdict::Hold,
                true,
            ),
            (
                "The page is up. It asked no question.",
                Verdict::Leave,
                true,
            ),
        ] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet_in(d.path(), on());
            let mut s = done("s1", "o/shop");
            s.prs = vec![crate::fleet::proto::PrInfo {
                number: 7,
                state: "open".into(),
                ..Default::default()
            }];
            report_default(&state, vec![s]);
            let v = JudgeVerdict {
                stall: StallKind::LooseEnds,
                owner_question: None,
                suggested_answers: vec![],
                reason: reason.into(),
                ..verdict(verdict_, Confidence::High, None)
            };
            let _f = fake(&state, "m1", answers(&["PR opened."], judged(v)));
            let mut sup = Supervisor::new(a(&state).clone());
            // Listed at watch first, as only to check; then read at shadow.
            run(&mut sup, &state).await;
            assert!(open(&state)[0].to_check);
            level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
            run(&mut sup, &state).await;
            let items = open(&state);
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].to_check, to_check, "{verdict_:?} {reason}");
            assert_eq!(items[0].question.is_none(), to_check);
            assert_eq!(a(&state).brief().needs_you, u32::from(!to_check));
        }
    }

    async fn listed_at_watch(s: SessionInfo, peek: Peek) -> (Option<StallKind>, usize) {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        report_default(&state, vec![s]);
        let f = fake(&state, "m1", answers_peek(peek, ok()));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        let items = open(&state);
        assert!(items.len() <= 1, "{items:?}");
        assert!(items
            .iter()
            .all(|i| i.kind == ItemKind::Held && i.level == Level::Watch));
        assert!(f.judges().is_empty(), "watch runs no model");
        // A second and third pass look no further.
        run(&mut sup, &state).await;
        run(&mut sup, &state).await;
        assert_eq!(open(&state).len(), items.len(), "nothing is swept or added");
        (items.first().map(|i| i.stall), f.peeks())
    }

    #[tokio::test]
    async fn each_stall_kind_is_listed_from_a_pass_at_watch() {
        // Question and permission: blocked.
        let q = listed_at_watch(
            blocked("s1", "default", "o/shop", "Which region?"),
            the_peek(REGION),
        )
        .await;
        assert_eq!(q, (Some(StallKind::Question), 1));
        let perm = listed_at_watch(
            blocked("s1", "default", "o/shop", "Approve running git push?"),
            the_peek(REGION),
        )
        .await;
        assert_eq!(perm, (Some(StallKind::Permission), 1));
        // Done with an open PR: loose ends.
        let mut pr = done("s1", "o/shop");
        pr.prs = vec![crate::fleet::proto::PrInfo {
            number: 7,
            state: "open".into(),
            ..Default::default()
        }];
        // Listed under To check, not Needs you
        // ([`loose_ends_at_watch_are_to_check_unless_they_ask_something`]).
        let loose = listed_at_watch(pr, the_peek(&["PR opened."])).await;
        assert_eq!(loose, (Some(StallKind::LooseEnds), 1));
        // Done, with only its transcript to go on: offer, waiting, silent end.
        let offer = listed_at_watch(done("s1", "o/shop"), the_peek(OFFERED)).await;
        assert_eq!(offer, (Some(StallKind::Offer), 1));
        let waiting = listed_at_watch(
            done("s1", "o/shop"),
            the_peek(&["PR is up. Waiting on CI to go green."]),
        )
        .await;
        assert_eq!(waiting, (Some(StallKind::Waiting), 1));
        let silent = listed_at_watch(
            done("s1", "o/shop"),
            Peek {
                tools: vec![pooltime_plugin::ToolCall {
                    name: "Bash".into(),
                    summary: "cargo test".into(),
                    status: pooltime_plugin::ToolStatus::Error,
                }],
                ..the_peek(&["The build failed. Remaining work: fix the lint errors."])
            },
        )
        .await;
        assert_eq!(silent, (Some(StallKind::SilentEnd), 1));
        let asks = listed_at_watch(done("s1", "o/shop"), the_peek(CLOSES_ON_A_QUESTION)).await;
        assert_eq!(asks, (Some(StallKind::Question), 1));
        // Working: a buried ask.
        let buried = listed_at_watch(
            session("s1", "default", "o/shop", SessionState::Working, None),
            the_peek(&["Step one is done. Should I also backfill the old rows?"]),
        )
        .await;
        assert_eq!(buried, (Some(StallKind::BuriedAsk), 1));
        // Done and plain: nothing, looked at once.
        let plain =
            listed_at_watch(done("s1", "o/shop"), the_peek(&["Merged and released."])).await;
        assert_eq!(plain, (None, 1));
    }

    const CLOSES_ON_A_QUESTION: &[&str] = &[
        "Should the old bucket be deleted for you?",
        "Both screens are built. Are they good, so I can merge #12? If not, tell me what to change.",
    ];

    #[test]
    fn a_closing_question_is_shown_as_asked_and_screened_with_all_that_was() {
        let mut s = crate::fleet::proto::FleetSession {
            machine: "m1".into(),
            info: done("s1", "o/shop"),
            offline_since: None,
            placement: None,
        };
        let p = the_peek(CLOSES_ON_A_QUESTION);
        const ASKS: &str = "Are they good, so I can merge #12? If not, tell me what to change.";
        let of = |s: &_, k| (shown_question(s, &p, k), own_question(s, &p, k));
        let (shown, own) = of(&s, StallKind::Question);
        assert_eq!(shown.as_deref(), Some(ASKS));
        let own = own.unwrap();
        assert!(own.contains(ASKS) && own.contains("deleted"), "{own}");
        // What Claude Code says it waits on goes first.
        s.info.needs = Some("Which region?".into());
        let region = Some("Which region?".to_owned());
        assert_eq!(of(&s, StallKind::Question), (region.clone(), region));
    }

    /// Judged once per state it stands in: not at the next pass, nor when only its pull requests
    /// change; and closed once it ends on something else.
    #[tokio::test]
    async fn a_question_a_session_closes_on_is_judged_once_and_stays() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        report_default(&state, vec![done("s1", "o/shop")]);
        let f = fake(
            &state,
            "m1",
            answers(
                CLOSES_ON_A_QUESTION,
                low_risk(StallKind::Offer, "Yes, merge."),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        for _ in 0..4 {
            run(&mut sup, &state).await;
        }
        assert_eq!((f.peeks(), f.judges().len()), (1, 1));
        let items = open(&state);
        assert_eq!(items.len(), 1);
        // The judge's safer name for it does not count.
        assert_eq!(items[0].stall, StallKind::Question);
        let mut merged = done("s1", "o/shop");
        merged.prs = vec![crate::fleet::proto::PrInfo {
            number: 7,
            state: "merged".into(),
            ..Default::default()
        }];
        report_default(&state, vec![merged.clone()]);
        for _ in 0..2 {
            run(&mut sup, &state).await;
        }
        assert_eq!((f.peeks(), f.judges().len()), (2, 1));
        assert_eq!(open(&state).len(), 1);
        // After a restart too.
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
        assert_eq!(open(&state).len(), 1);
        // It went on and ends on nothing.
        drop(f);
        let _f = fake(&state, "m1", answers(&["Merged."], ok()));
        merged.prs.clear();
        report_default(&state, vec![merged]);
        for _ in 0..2 {
            run(&mut sup, &state).await;
        }
        assert!(open(&state).is_empty());
    }

    /// What one session's open item is after it goes through `steps` (its state, and what it said
    /// since the owner wrote), with the judge's `answer`; and the runs and items there were.
    async fn through(
        at: Level,
        steps: &[(SessionInfo, &[&str])],
        answer: JudgeVerdict,
    ) -> (Vec<Item>, usize, usize, usize) {
        let d = tempfile::tempdir().unwrap();
        let cfg = AssistantCfg {
            buried_scan_every: Duration::ZERO,
            ..on()
        };
        let state = fleet_in(d.path(), cfg);
        level(&state, "default", "o/shop", at, Care::Normal);
        let now: Arc<Mutex<Peek>> = Arc::default();
        let (said, answer) = (now.clone(), judged(answer));
        let f = fake(&state, "m1", move |c| match c {
            Command::Peek { .. } => CommandResult {
                ok: true,
                peek: Some(said.lock().unwrap().clone()),
                ..CommandResult::default()
            },
            Command::Judge { .. } => answer.clone(),
            _ => ok(),
        });
        let mut sup = Supervisor::new(a(&state).clone());
        for (s, text) in steps {
            *now.lock().unwrap() = the_peek(text);
            report_default(&state, vec![s.clone()]);
            for _ in 0..4 {
                run(&mut sup, &state).await;
            }
        }
        let items = open(&state);
        let made = items.iter().map(|i| i.id).max().unwrap_or_default();
        (items, f.judges().len(), f.replies().len(), made as usize)
    }

    fn hold_it() -> JudgeVerdict {
        verdict(Verdict::Hold, Confidence::High, None)
    }

    #[tokio::test]
    async fn an_answered_question_goes_once_the_session_ends_on_other_words() {
        let leaves = verdict(Verdict::Leave, Confidence::High, None);
        let asked = blocked("s1", "default", "o/shop", "Which region?");
        for at in [Level::Shadow, Level::Safe] {
            for last in [
                "Used region B. Want me to tidy up?",
                "Used region B. Waiting for CI.",
                "Used region B. Let me know how it goes.",
                "Used region B.",
            ] {
                // Held by hand: a judge that leaves it files nothing.
                let d = tempfile::tempdir().unwrap();
                let state = fleet_in(d.path(), on());
                level(&state, "default", "o/shop", at, Care::Normal);
                for in_text in [false, true] {
                    let old = Item {
                        session_id: "s1".into(),
                        kind: ItemKind::Held,
                        level: at,
                        in_text,
                        resolved_at: None,
                        resolution: None,
                        outcome: None,
                        ..matched_item("default", "o/shop", Outcome::Matched)
                    };
                    a(&state).store().insert_item(&old).unwrap();
                }
                report_default(&state, vec![asked.clone()]);
                report_default(&state, vec![done("s1", "o/shop")]);
                let _f = fake(
                    &state,
                    "m1",
                    answers_peek(the_peek(&[last]), judged(leaves.clone())),
                );
                let mut sup = Supervisor::new(a(&state).clone());
                for _ in 0..4 {
                    run(&mut sup, &state).await;
                }
                assert!(open(&state).is_empty(), "{at:?} {last}: {:?}", open(&state));
            }
        }
        // From one ending to another, with no work seen between.
        let one: &[&str] = &["Built. Is the blue one good?"];
        let (items, ..) = through(
            Level::Shadow,
            &[
                (done("s1", "o/shop"), one),
                (with_merged(done("s1", "o/shop")), &["Merged."]),
            ],
            hold_it(),
        )
        .await;
        assert!(
            items.iter().all(|i| i.stall != StallKind::Question),
            "{items:?}"
        );
    }

    fn with_merged(mut s: SessionInfo) -> SessionInfo {
        s.prs = vec![crate::fleet::proto::PrInfo {
            number: 7,
            state: "merged".into(),
            ..Default::default()
        }];
        s
    }

    #[tokio::test]
    async fn an_owner_at_work_there_keeps_no_answered_question_listed() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let old = Item {
            session_id: "s1".into(),
            kind: ItemKind::Held,
            resolved_at: None,
            resolution: None,
            outcome: None,
            in_text: true,
            created_at: now_ms() - 60_000,
            ..matched_item("default", "o/shop", Outcome::Matched)
        };
        a(&state).store().insert_item(&old).unwrap();
        report_default(&state, vec![done("s1", "o/shop")]);
        let mut p = the_peek(&["Used B. Is the blue one good?"]);
        p.last_user_at = Some(now_ms());
        let f = fake(&state, "m1", answers_peek(p, judged(hold_it())));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert!(open(&state).is_empty() && f.judges().is_empty());
        // The machine does not answer: what they wrote from a view is known without it.
        a(&state).store().insert_item(&old).unwrap();
        a(&state).owner_replied("s1", now_ms());
        drop(f);
        let _f = fake(&state, "m1", |_| CommandResult::default());
        report_default(&state, vec![with_merged(done("s1", "o/shop"))]);
        run(&mut sup, &state).await;
        assert!(open(&state).is_empty());
    }

    #[tokio::test]
    async fn one_question_is_one_item_and_one_run_wherever_the_session_goes() {
        const BLUE: &[&str] =
            &["Both screens are built. Do you want the blue one? The other is red."];
        const GOOD: &[&str] =
            &["Are these screens good, so I can merge? If not, tell me what to change."];
        const ON: &[&str] = &[
            "Are these screens good, so I can merge? If not, tell me what to change.",
            "The watch ended.",
        ];
        const STILL: &[&str] = &["Still waiting for your answer."];
        const AGAIN: &[&str] = &[
            "Are these screens good, so I can merge? If not, tell me what to change.",
            "The watch ended. Still waiting for your answer.",
        ];
        let works = |k| {
            with_activity(
                session("s1", "default", "o/shop", SessionState::Working, None),
                k,
            )
        };
        let (active, idle) = (works(ActivityKind::Active), works(ActivityKind::Idle));
        let ends = done("s1", "o/shop");
        let wakes = with_activity(done("s1", "o/shop"), ActivityKind::Scheduled);
        let waits = blocked("s1", "default", "o/shop", "Do you want the blue one?");
        for steps in [
            vec![(idle.clone(), BLUE), (ends.clone(), BLUE)],
            vec![
                (ends.clone(), BLUE),
                (active.clone(), BLUE),
                (ends.clone(), BLUE),
            ],
            vec![(active.clone(), BLUE), (waits, BLUE), (ends.clone(), BLUE)],
            vec![
                (ends.clone(), BLUE),
                (wakes.clone(), BLUE),
                (ends.clone(), BLUE),
            ],
            vec![
                (ends.clone(), GOOD),
                (active.clone(), ON),
                (ends.clone(), AGAIN),
            ],
            vec![
                (ends.clone(), GOOD),
                (active.clone(), ON),
                (with_merged(ends.clone()), GOOD),
            ],
            vec![
                (ends.clone(), STILL),
                (active.clone(), STILL),
                (ends.clone(), &["One.", "Still waiting for your answer."]),
                (active, STILL),
                (
                    with_merged(ends),
                    &["One.", "Two. Still waiting for your answer."],
                ),
            ],
        ] {
            for at in [Level::Shadow, Level::Safe] {
                let (items, judges, replies, made) = through(at, &steps, hold_it()).await;
                let what = format!(
                    "{at:?} {:?}",
                    steps.iter().map(|s| (s.0.state, s.1)).collect::<Vec<_>>()
                );
                assert_eq!((items.len(), judges, replies, made), (1, 1, 0, 1), "{what}");
            }
        }
        // Another question is another item.
        let other: &[&str] = &["Done. Do you want the round one?"];
        let (items, judges, ..) = through(
            Level::Shadow,
            &[
                (done("s1", "o/shop"), BLUE),
                (with_merged(done("s1", "o/shop")), other),
            ],
            hold_it(),
        )
        .await;
        assert_eq!((items.len(), judges), (1, 2));
    }

    #[tokio::test]
    async fn nothing_goes_into_a_finished_session_whose_words_the_judge_finds_no_question_in() {
        let last: &[&str] = &["Merged. Let me know what your phone shows."];
        let ends = [(done("s1", "o/shop"), last)];
        let owes = |q: Option<&str>| JudgeVerdict {
            missing: vec![Missing::Tested],
            owner_question: q.map(str::to_owned),
            ..hold_it()
        };
        for at in [Level::Safe, Level::Autopilot] {
            let (_, _, replies, _) = through(at, &ends, owes(None)).await;
            assert_eq!(replies, 0, "{at:?}");
            let (_, _, replies, _) = through(at, &ends, owes(Some("Does it work?"))).await;
            assert_eq!(replies, 1, "{at:?}: one it names is asked about");
            let reply = JudgeVerdict {
                rule_cited: true,
                owner_question: None,
                ..verdict(Verdict::Reply, Confidence::High, Some("Go on."))
            };
            let (_, _, replies, _) = through(at, &ends, reply).await;
            assert_eq!(replies, 0, "{at:?}: no answer to nothing");
        }
    }

    #[tokio::test]
    async fn a_done_session_is_looked_at_again_only_when_its_state_changes() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        report_default(&state, vec![done("s1", "o/shop")]);
        let f = fake(&state, "m1", answers(&["Merged and released."], ok()));
        let mut sup = Supervisor::new(a(&state).clone());
        for _ in 0..3 {
            run(&mut sup, &state).await;
        }
        assert_eq!(f.peeks(), 1);
        // A scheduled wake-up: not a stall, never peeked.
        report_default(
            &state,
            vec![with_activity(done("s1", "o/shop"), ActivityKind::Scheduled)],
        );
        run(&mut sup, &state).await;
        assert_eq!(f.peeks(), 1);
        // Its state changed (a merged PR showed up): one more look.
        let mut merged = done("s1", "o/shop");
        merged.prs = vec![crate::fleet::proto::PrInfo {
            number: 7,
            state: "merged".into(),
            ..Default::default()
        }];
        report_default(&state, vec![merged]);
        run(&mut sup, &state).await;
        run(&mut sup, &state).await;
        assert_eq!(f.peeks(), 2);
        assert!(open(&state).is_empty());
    }

    #[tokio::test]
    async fn when_a_session_finishes_only_what_its_transcript_may_still_show_stays_open() {
        let d = tempfile::tempdir().unwrap();
        // A long grace: the finished session's transcript is not looked at in this test.
        let state = fleet_in(d.path(), with_grace(Duration::from_secs(3600)));
        let held = |stall: StallKind| Item {
            session_id: "s1".into(),
            kind: ItemKind::Held,
            level: Level::Watch,
            stall,
            resolved_at: None,
            resolution: None,
            outcome: None,
            ..matched_item("default", "o/shop", Outcome::Matched)
        };
        let st = a(&state).store();
        let question = st.insert_item(&held(StallKind::Question)).unwrap();
        let in_text = Item {
            in_text: true,
            ..held(StallKind::Question)
        };
        let in_text = st.insert_item(&in_text).unwrap();
        let loose = st.insert_item(&held(StallKind::LooseEnds)).unwrap();
        let offer = st.insert_item(&held(StallKind::Offer)).unwrap();
        report_default(&state, vec![done("s1", "o/shop")]);
        let f = fake(&state, "m1", answers(&["Merged."], ok()));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.peeks(), 0, "not ripe yet");
        let resolution = |id| st.item(id).unwrap().unwrap().resolution;
        assert_eq!(resolution(loose), Some(Resolution::ResolvedWithoutYou));
        assert_eq!(resolution(offer), None, "the transcript check decides");
        assert_eq!(resolution(question), Some(Resolution::ResolvedWithoutYou));
        assert_eq!(resolution(in_text), None, "it may close on it");
    }

    /// Peeks answer the next of `said` each time (the last one from then on).
    fn growing(
        said: &'static [&'static [&'static str]],
        judge: CommandResult,
    ) -> impl Fn(&Command) -> CommandResult + Send + Sync + 'static {
        let n = AtomicUsize::new(0);
        move |c| match c {
            Command::Peek { .. } => {
                let i = n.fetch_add(1, Ordering::SeqCst).min(said.len() - 1);
                peeked(said[i])
            }
            Command::Judge { .. } => judge.clone(),
            _ => ok(),
        }
    }

    /// Six messages ago, with pictures: the item carries them whoever judged, or nobody.
    #[tokio::test]
    async fn an_item_carries_what_its_message_links_to() {
        const SCREENS: &str = "Drawn:\n- [Voice search while you drive](/w/voice.png)\n\
                               - [The list](shots/list.png)\n\n\
                               Are you happy with them, or is there anything you'd change?";
        let mut p = the_peek(&["Step 7 is done, see [the log](/w/log.md)."]);
        p.asks = Some(pooltime_plugin::AskingMessage {
            text: SCREENS.into(),
            at: Some(77),
        });
        let look = |label: &str, target: &str| Look {
            label: label.into(),
            target: target.into(),
            ..Look::default()
        };
        let screens = vec![
            look("Voice search while you drive", "/w/voice.png"),
            look("The list", "/w/shots/list.png"),
        ];
        for (at, cap) in [(Level::Watch, 5), (Level::Shadow, 0), (Level::Shadow, 5)] {
            let d = tempfile::tempdir().unwrap();
            let cfg = AssistantCfg {
                daily_judge_cap: cap,
                ..on()
            };
            let state = fleet_in(d.path(), cfg);
            level(&state, "default", "o/shop", at, Care::Normal);
            let mut s = session("s1", "default", "o/shop", SessionState::Working, None);
            s.cwd = "/w".into();
            report_default(&state, vec![s]);
            let hold = judged(verdict(Verdict::Hold, Confidence::High, None));
            let _f = fake(&state, "m1", answers_peek(p.clone(), hold));
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            let items = open(&state);
            assert_eq!(items.len(), 1, "{at:?} {cap}");
            assert_eq!(items[0].stall, StallKind::BuriedAsk);
            assert_eq!(
                (&items[0].looks, items[0].question_at),
                (&screens, Some(77))
            );
        }
        // Any other stall: its last message's.
        let mut s = done("s1", "o/shop");
        s.cwd = "/w".into();
        let s = crate::fleet::proto::FleetSession {
            machine: "m1".into(),
            info: s,
            offline_since: None,
            placement: None,
        };
        let (looks, _) = looks_of(&s, &p, StallKind::Question, None);
        assert_eq!(looks, [look("the log", "/w/log.md")]);
    }

    /// A path in the words of a session at work in a worktree is one look, where its agent found
    /// it, and gone where that says so.
    #[test]
    fn a_path_from_a_worktree_is_one_look() {
        const REL: &str = "docs/badge/first.svg";
        let tree = format!("/w/.claude/worktrees/badges/{REL}");
        let root = format!("/w/{REL}");
        let hub = format!("https://github.com/o/shop/blob/main/{REL}");
        let mut s = done("s1", "o/shop");
        s.cwd = "/w".into();
        let s = crate::fleet::proto::FleetSession {
            machine: "m1".into(),
            info: s,
            offline_since: None,
            placement: None,
        };
        let shown = |target: &str, from: &str, wont: Option<&str>| pooltime_plugin::Shown {
            label: "first.svg".into(),
            target: target.into(),
            from: from.into(),
            at: Some(if from == "dialog" { 80 } else { 77 }),
            wont: wont.map(str::to_owned),
            ..Default::default()
        };
        let text = format!("Drawn: [first.svg]({REL}).");
        let ask = format!("Do you sign off [first.svg]({REL})?");
        for (found, wont) in [
            (&tree, None),
            (&tree, Some("gone")),
            (&root, None),
            (&hub, None),
        ] {
            for in_dialog in [false, true] {
                let mut p = the_peek(&[if in_dialog { "Drawn." } else { &text }]);
                (p.said_at, p.said_ats) = (Some(77), vec![Some(77)]);
                let from = if in_dialog { "dialog" } else { "message" };
                p.shown = vec![shown(found, from, wont)];
                if in_dialog {
                    p.question = Some(pooltime_plugin::OpenQuestion {
                        at: Some(80),
                        questions: vec![asks(&ask, "Badge", &["Approve", "Reject"])],
                        ..Default::default()
                    });
                }
                let (looks, _) = looks_of(&s, &p, StallKind::Question, None);
                let got: Vec<_> = (looks.iter())
                    .map(|l| (l.target.as_str(), l.wont.as_deref()))
                    .collect();
                assert_eq!(got, [(found.as_str(), wont)], "{from}");
            }
        }
        // The same path in another repository is another file: both are there.
        for other in [
            format!("https://github.com/o/other/blob/main/{REL}"),
            format!("/x/other/{REL}"),
        ] {
            for wont in [None, Some("gone")] {
                let mut p = the_peek(&[&format!("[first.svg]({REL}) and [first.svg]({other})")]);
                (p.said_at, p.said_ats) = (Some(77), vec![Some(77)]);
                p.shown = vec![shown(&other, "message", wont)];
                let (looks, _) = looks_of(&s, &p, StallKind::Question, None);
                let got: Vec<_> = looks.iter().map(|l| l.target.as_str()).collect();
                assert_eq!(got, [root.as_str(), other.as_str()], "{wont:?}");
                // Nobody looked for the one here, but a web page says nothing of that.
                let gone = (!other.contains("://")).then_some("gone");
                assert_eq!(looks[0].wont.as_deref(), gone);
            }
        }
        // Both are given: both are there. And a folder it went into on the way says nothing of a
        // file that isn't there.
        let mut p = the_peek(&[&format!("[one](/w/{REL}) and [two]({tree})")]);
        (p.said_at, p.said_ats) = (Some(77), vec![Some(77)]);
        p.shown = vec![shown(&root, "message", None), shown(&tree, "message", None)];
        assert_eq!(looks_of(&s, &p, StallKind::Question, None).0.len(), 2);
        let mut p = the_peek(&[&text]);
        (p.said_at, p.said_ats) = (Some(77), vec![Some(77)]);
        p.shown = vec![shown(
            "/w/docs/docs/badge/first.svg",
            "message",
            Some("gone"),
        )];
        let (looks, _) = looks_of(&s, &p, StallKind::Question, None);
        assert_eq!(looks.len(), 1);
        // Nobody looked for it here.
        assert_eq!(
            (&looks[0].target, looks[0].wont.as_deref()),
            (&root, Some("gone"))
        );
        // One given by its whole path in a worktree, and only in the checkout by now.
        for cwd in ["/w", "/w/.claude/worktrees/badges"] {
            let mut s = s.clone();
            s.info.cwd = cwd.into();
            let mut p = the_peek(&[&format!("Drawn: [first.svg]({tree}).")]);
            (p.said_at, p.said_ats) = (Some(77), vec![Some(77)]);
            p.shown = vec![shown(&root, "message", None)];
            let (looks, _) = looks_of(&s, &p, StallKind::Question, None);
            let got: Vec<_> = looks
                .iter()
                .map(|l| (&l.target, l.wont.as_deref()))
                .collect();
            assert_eq!(got, [(&root, None)], "{cwd}");
        }
    }

    /// All that a dialog says is read for what there is to look at: each question, its options and
    /// what they say of themselves.
    #[test]
    fn a_dialogs_own_links_are_found_wherever_they_stand() {
        let option = |label: &str, description: &str, preview: Option<&str>| {
            pooltime_plugin::QuestionOption {
                label: label.into(),
                description: Some(description.into()),
                preview: preview.map(str::to_owned),
            }
        };
        let question = |question: &str, options| pooltime_plugin::Question {
            question: question.into(),
            options,
            ..Default::default()
        };
        let mut p = the_peek(&["Drawn, as in https://t.example/w/issue/ABC-1710/form."]);
        (p.said_at, p.said_ats) = (Some(77), vec![Some(77)]);
        p.question = Some(pooltime_plugin::OpenQuestion {
            at: Some(80),
            questions: vec![
                question(
                    "Sign off the eight mocks in ABC-1710 (~/x/all.html)?",
                    vec![
                        option("Yes", "As https://example.com/a", Some("```\ncode")),
                        option("See ABC-1711", "PR #12 has it", None),
                    ],
                ),
                question("And /w/list.png?", vec![option("No", "Issue #13", None)]),
            ],
            ..Default::default()
        });
        let mut s = done("s1", "o/shop");
        s.cwd = "/w".into();
        let s = crate::fleet::proto::FleetSession {
            machine: "m1".into(),
            info: s,
            offline_since: None,
            placement: None,
        };
        let found = |first: Option<&str>| {
            let (mut looks, _) = looks_of(&s, &p, StallKind::Question, first);
            let asked = asked_of(&s, &p, StallKind::Question);
            name_numbers(
                &mut looks,
                "o/shop",
                (&[], &[]),
                std::iter::empty(),
                None,
                asked.as_ref(),
            );
            looks
        };
        let folder = |folder: Option<&str>| {
            let p = Peek {
                folder: folder.map(str::to_owned),
                ..p.clone()
            };
            let asked = asked_of(&s, &p, StallKind::Question).unwrap();
            serde_json::to_value(asked).unwrap()["folder"].clone()
        };
        let tree = "/w/.claude/worktrees/x";
        assert_eq!(folder(Some(tree)), tree);
        assert!(folder(None).is_null(), "an older agent");
        let page = "https://t.example/w/issue/ABC-1710/form";
        let all = found(Some("the eight mocks, as in ABC-1711"));
        let mut targets: Vec<&str> = all.iter().map(|l| l.target.as_str()).collect();
        let first = targets[0];
        assert_eq!(first, "~/x/all.html", "a page may have the mocks");
        targets.sort_unstable();
        let mut want = vec![
            "~/x/all.html",
            "https://example.com/a",
            "/w/list.png",
            page,
            "ABC-1711",
            "https://github.com/o/shop/issues/12",
            "https://github.com/o/shop/issues/13",
        ];
        want.sort_unstable();
        assert_eq!(targets, want);
        assert_eq!(
            all.iter().find(|l| l.target == page).unwrap().label,
            "ABC-1710"
        );
        // A bare number in an option takes nothing from the message that calls it a pull request.
        let merge = AskedOf {
            text: "Should I merge PR #14?".into(),
            dialog: vec![AskedQuestion {
                options: vec![AskedOption {
                    label: "Merge #14".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut looks = Vec::new();
        name_numbers(
            &mut looks,
            "o/shop",
            (&[], &[]),
            std::iter::empty(),
            None,
            Some(&merge),
        );
        assert_eq!(looks.len(), 1);
        // Nothing is built from where another issue is, and what the owner typed stands beside the session's.
        let typed = |target: &str| pooltime_plugin::Shown {
            target: target.into(),
            from: "typed".into(),
            ..Default::default()
        };
        let given = "https://linear.app/given/issue/ABC-1710";
        let mine = "https://linear.app/mine/issue/ABC-1710";
        let mut known = p.clone();
        known.said = vec![format!("Drawn in [the form]({given}).")];
        known.shown = vec![
            typed(mine),
            pooltime_plugin::Shown {
                label: "ABC".into(),
                from: "tracker".into(),
                ..typed("https://linear.app/other/issue/")
            },
        ];
        let first = Some("ABC-1710 and ABC-1711");
        let (looks, _) = looks_of(&s, &known, StallKind::Question, first);
        let got: Vec<_> = (looks.iter())
            .filter(|l| l.label.starts_with("ABC") || l.target.contains("ABC"))
            .map(|l| (l.target.as_str(), l.maybe))
            .collect();
        assert_eq!(got, [(given, true), (mine, true), ("ABC-1711", false)]);
        // With nothing to look at first, no name without an address.
        assert!(!found(None).iter().any(|l| l.target == "ABC-1711"));
    }

    /// The judge says to look at the drawings, which an earlier message links to; or nothing does.
    #[tokio::test]
    async fn what_a_judge_says_to_look_at_is_found_or_owed() {
        const ASKS: &str = "The page is drawn, it has all of issue #163. Is it good to build?";
        let shown = |target: &str, wont: Option<&str>| pooltime_plugin::Shown {
            label: "The page".into(),
            target: target.into(),
            at: Some(70),
            from: "message".into(),
            wont: wont.map(str::to_owned),
            ..Default::default()
        };
        let there = shown("/w/page.png", None);
        let gone = shown("/w/page.png", Some("gone"));
        for (shown, opens) in [(vec![there], true), (vec![gone], false), (vec![], false)] {
            for (project, link) in [("o/shop", true), ("~/notes", false)] {
                let d = tempfile::tempdir().unwrap();
                let state = fleet_in(d.path(), on());
                level(&state, "default", project, Level::Shadow, Care::Normal);
                report_default(&state, vec![done("s1", project)]);
                let mut p = the_peek(&[ASKS]);
                (p.said_at, p.said_ats) = (Some(77), vec![Some(77)]);
                p.shown.clone_from(&shown);
                let mut v = verdict(Verdict::Hold, Confidence::High, None);
                v.brief.look_first = Some("the drawings".into());
                let f = fake(&state, "m1", answers_peek(p, judged(v)));
                let mut sup = Supervisor::new(a(&state).clone());
                run(&mut sup, &state).await;
                let peeks = f.commands();
                assert!(peeks
                    .iter()
                    .any(|c| matches!(c, Command::Peek { shown: true, .. })));
                let item = open(&state).remove(0);
                let files = item.looks.iter().filter(|l| l.target.starts_with('/'));
                let files: Vec<_> = files.map(|l| (l.at, l.wont.is_none())).collect();
                let want: Vec<_> = shown.iter().map(|_| (Some(70), opens)).collect();
                assert_eq!(files, want);
                let owed = item.ask.map(|a| (a.missing, a.state));
                let want = (!opens).then(|| (vec![Missing::Link], AskState::Offered));
                assert_eq!(owed, want, "{shown:?}");
                let issue = "https://github.com/o/shop/issues/163";
                assert_eq!(item.looks.iter().any(|l| l.target == issue), link);
            }
        }
    }

    /// What the brief links to stays too, beside what the owner typed.
    #[tokio::test]
    async fn a_briefs_links_stay_beside_what_the_owner_typed() {
        use crate::fleet::proto::{AskType, TodoAlso};
        let page = |ws: &str| format!("https://linear.app/{ws}/issue/ABC-1710");
        for (typed, want, maybe) in [
            (None, vec!["given"], false),
            (Some("given"), vec!["given"], false),
            (Some("mine"), vec!["given", "mine"], true),
        ] {
            let shown = typed.map(|ws| pooltime_plugin::Shown {
                target: page(ws),
                from: "typed".into(),
                ..Default::default()
            });
            let shown = Vec::from_iter(shown);
            let d = tempfile::tempdir().unwrap();
            let mut cfg = on();
            let keeps = ProfileCfg {
                store_text: Some(true),
                ..ProfileCfg::default()
            };
            cfg.profiles.insert("default".into(), keeps);
            let state = fleet_in(d.path(), cfg);
            level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
            report_default(&state, vec![done("s1", "o/shop")]);
            let mut v = verdict(Verdict::Hold, Confidence::High, None);
            (v.ask_type, v.brief.job) = (AskType::Physical, Some(true));
            v.brief.also = vec![TodoAlso {
                label: "the form".into(),
                link: Some(page("given")),
                ..TodoAlso::default()
            }];
            let mut p = the_peek(&["Is the data form set?"]);
            p.shown.clone_from(&shown);
            let _f = fake(&state, "m1", answers_peek(p, judged(v)));
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            let item = open(&state).remove(0);
            let got: Vec<_> = item.looks.iter().map(|l| l.target.clone()).collect();
            let want: Vec<_> = want.into_iter().map(page).collect();
            assert_eq!(got, want, "{shown:?}");
            assert!(item.looks.iter().all(|l| l.maybe == maybe), "{shown:?}");
        }
    }

    /// A job has its steps, each source to open, or the session owes them.
    #[tokio::test]
    async fn a_job_has_its_steps_or_owes_them() {
        use crate::fleet::proto::{AskType, DialogOption, DialogQuestion, OptionMeans};
        use crate::fleet::proto::{TodoAlso, TodoStep};
        let issue = "https://github.com/o/shop/issues/163";
        let step = TodoStep {
            text: "Set Retention to 30 days".into(),
            from: "issue #163".into(),
            link: Some(issue.into()),
            ..TodoStep::default()
        };
        // `job` as the agent says it; an older one doesn't.
        // Without steps it can be asked for them, and links to where they may stand.
        let place = TodoAlso {
            label: "#163".into(),
            link: Some(issue.into()),
            ..TodoAlso::default()
        };
        // The question doesn't point there.
        let earlier = TodoAlso {
            label: "an earlier message".into(),
            other: true,
            ..TodoAlso::default()
        };
        for (job, todo, also, owes) in [
            (Some(true), vec![step.clone()], vec![], false),
            (Some(true), vec![], vec![], true),
            (Some(true), vec![], vec![place], true),
            (Some(true), vec![], vec![earlier], true),
            (Some(false), vec![], vec![], true),
            (None, vec![], vec![], false),
        ] {
            for store_text in [true, false] {
                let d = tempfile::tempdir().unwrap();
                let mut cfg = on();
                let keeps = ProfileCfg {
                    store_text: Some(store_text),
                    ..ProfileCfg::default()
                };
                cfg.profiles.insert("default".into(), keeps);
                let state = fleet_in(d.path(), cfg);
                level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
                report_default(&state, vec![done("s1", "o/shop")]);
                let mut v = verdict(Verdict::Hold, Confidence::High, None);
                v.ask_type = AskType::Physical;
                (v.brief.job, v.brief.todo) = (job, todo.clone());
                v.brief.also = also.clone();
                v.brief.dialog = vec![DialogQuestion {
                    question: "Is the data form updated?".into(),
                    options: vec![DialogOption {
                        label: "Done".into(),
                        means: Some(OptionMeans::Done),
                        ..DialogOption::default()
                    }],
                    ..DialogQuestion::default()
                }];
                let p = the_peek(&["Where does the data form stand?"]);
                let f = fake(&state, "m1", answers_peek(p, judged(v)));
                let mut sup = Supervisor::new(a(&state).clone());
                run(&mut sup, &state).await;
                let named = f.commands().into_iter().find_map(|c| match c {
                    Command::Judge { named, .. } => Some(named),
                    _ => None,
                });
                assert_eq!(named, Some(store_text));
                let item = open(&state).remove(0);
                // On disk only where text is kept.
                let kept = if store_text { &todo[..] } else { &[] };
                let brief = item.brief.unwrap_or_default();
                assert_eq!(brief.todo, kept);
                // To ask is the pick only where nothing points to them.
                if job == Some(true) && owes && store_text {
                    let picked = brief.dialog.iter().any(|q| !q.pick.is_empty());
                    assert_eq!(picked, also.iter().all(|a| a.other), "{also:?}");
                }
                let opens = item.looks.iter().any(|l| l.target == issue);
                let links = !todo.is_empty() || also.iter().any(|a| a.link.is_some());
                assert_eq!(opens, links && store_text);
                let owed = item.ask.map(|a| a.missing);
                assert_eq!(owed, owes.then(|| vec![Missing::Steps]), "{job:?}");
            }
        }
    }

    const ASK: &str = "Step one is done. Should I also backfill the old rows?";
    const TALKING: &[&[&str]] = &[
        &[ASK],
        &[ASK, "Meanwhile I fixed the parser."],
        &[ASK, "Meanwhile I fixed the parser.", "And the UI."],
    ];

    #[tokio::test]
    async fn a_buried_ask_is_one_stall_while_the_session_keeps_talking() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(
            d.path(),
            AssistantCfg {
                buried_scan_every: Duration::ZERO,
                ..on()
            },
        );
        level(&state, "default", "o/shop", Level::Safe, Care::Normal);
        report_default(
            &state,
            vec![session(
                "s1",
                "default",
                "o/shop",
                SessionState::Working,
                None,
            )],
        );
        let f = fake(
            &state,
            "m1",
            growing(
                TALKING,
                judged(JudgeVerdict {
                    stall: StallKind::BuriedAsk,
                    ..verdict(Verdict::Hold, Confidence::High, None)
                }),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        for _ in 0..3 {
            run(&mut sup, &state).await;
        }
        assert_eq!(f.peeks(), 3, "scanned every pass");
        assert_eq!(f.judges().len(), 1, "judged once");
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(
            (items[0].kind, items[0].stall),
            (ItemKind::Held, StallKind::BuriedAsk)
        );
        let held = a(&state)
            .store()
            .activity(50, Some("s1"), None)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "held")
            .count();
        assert_eq!(held, 1, "held (and pushed) once");
    }

    #[tokio::test]
    async fn a_buried_ask_is_answered_though_the_session_said_more_before_the_send() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![session(
                "s1",
                "default",
                "o/shop",
                SessionState::Working,
                None,
            )],
        );
        let f = fake(
            &state,
            "m1",
            growing(
                TALKING,
                judged(JudgeVerdict {
                    stall: StallKind::BuriedAsk,
                    ..verdict(
                        Verdict::Reply,
                        Confidence::High,
                        Some("Yes, backfill them."),
                    )
                }),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.peeks(), 2);
        assert_eq!(
            f.replies(),
            [("s1".to_string(), "Yes, backfill them.".to_string())],
            "the question still stands, so the reply goes"
        );
    }

    #[tokio::test]
    async fn a_buried_ask_overtaken_by_a_newer_question_is_not_answered() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![session(
                "s1",
                "default",
                "o/shop",
                SessionState::Working,
                None,
            )],
        );
        const OVERTAKEN: &[&[&str]] = &[&[ASK], &[ASK, "Can you send the staging key?"]];
        let f = fake(
            &state,
            "m1",
            growing(
                OVERTAKEN,
                judged(JudgeVerdict {
                    stall: StallKind::BuriedAsk,
                    ..verdict(
                        Verdict::Reply,
                        Confidence::High,
                        Some("Yes, backfill them."),
                    )
                }),
            ),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert!(f.replies().is_empty(), "{:?}", f.replies());
        let act = a(&state).store().activity(10, Some("s1"), None).unwrap();
        assert!(act.iter().any(|e| e.kind == "moved_on"), "{act:?}");
    }

    #[tokio::test]
    async fn brief_lists_levels_of_shadow_and_above_only() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/b", Level::Shadow, Care::Normal);
        a(&state)
            .store()
            .set(
                &Scope::Session("s3".into()),
                &Setting {
                    level: Some(Level::Autopilot),
                    care: None,
                    set_at: 1,
                },
            )
            .unwrap();
        let working =
            |id: &str, project: &str| session(id, "default", project, SessionState::Working, None);
        report_default(
            &state,
            vec![
                working("s1", "o/a"),
                working("s2", "o/b"),
                working("s3", "o/c"),
            ],
        );
        let _f = fake(&state, "m1", answers(&[], ok()));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        let brief = a(&state).brief();
        assert_eq!(
            brief.levels,
            BTreeMap::from([
                ("s2".to_string(), Level::Shadow),
                ("s3".to_string(), Level::Autopilot),
            ])
        );
        let snap = state.snapshot();
        assert_eq!(snap.assistant.as_ref().unwrap().levels, brief.levels);
        assert!(snap.server_capabilities.iter().any(|c| c == "assistant"));
        let json: serde_json::Value = serde_json::from_str(&state.snapshot_json()).unwrap();
        assert_eq!(json["assistant"]["levels"]["s3"], "autopilot");
        assert!(json["assistant"]["levels"].get("s1").is_none());
    }

    #[tokio::test]
    async fn profiles_never_cross() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), work_raised(Level::Autopilot));
        level(&state, "default", "o/app", Level::Autopilot, Care::Normal);
        level(
            &state,
            "claude-work",
            "o/app",
            Level::Autopilot,
            Care::Strict,
        );
        report(
            &state,
            "m1",
            ALL,
            vec![profile("default", true), profile("claude-work", false)],
            vec![
                blocked("s1", "default", "o/app", "Which region?"),
                blocked("s2", "claude-work", "o/app", "WORKSECRET-NEEDS"),
            ],
        );
        let f = fake(&state, "m1", |c| match c {
            Command::Peek { session_id, .. } if session_id == "s2" => peeked(&["WORKSECRET-SAID"]),
            Command::Peek { .. } => peeked(REGION),
            Command::Judge { session_id, .. } if session_id == "s2" => judged(JudgeVerdict {
                owner_question: Some("WORKSECRET-OWNERQ".into()),
                reply: Some("WORKSECRET-REPLY".into()),
                reason: "WORKSECRET-REASON".into(),
                suggested_answers: vec!["WORKSECRET-ANSWER".into()],
                decision_key: "WORKSECRET-KEY".into(),
                ..verdict(Verdict::Hold, Confidence::High, None)
            }),
            Command::Judge { .. } => judged(verdict(
                Verdict::Reply,
                Confidence::High,
                Some("Use region B."),
            )),
            _ => ok(),
        });
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;

        // Each judge run carries its own profile's rules, care and model.
        let mut judges = BTreeMap::new();
        for j in f.judges() {
            let Command::Judge {
                session_id,
                rules,
                care,
                model,
                ..
            } = j
            else {
                unreachable!()
            };
            judges.insert(session_id, (rules, care, model));
        }
        let (rules, care, model) = &judges["s1"];
        assert!(rules.contains("Push commits that have been reviewed"));
        assert_eq!((*care, model.as_deref()), (Care::Normal, Some("sonnet")));
        let (rules, care, model) = &judges["s2"];
        assert!(
            !rules.contains("Push commits that have been reviewed"),
            "no personal rules at work"
        );
        assert!(rules.contains("Hard limits"));
        assert_eq!((*care, model.as_deref()), (Care::Strict, None));
        assert_eq!(
            f.replies(),
            [("s1".to_string(), "Use region B.".to_string())]
        );

        // The work item keeps its text in memory only.
        let items = open(&state);
        let work = items.iter().find(|i| i.profile == "claude-work").unwrap();
        assert_eq!(work.kind, ItemKind::Held);
        assert!(!work.text_stored);
        assert!(work.question.is_none() && work.reply.is_none() && work.reason.is_empty());
        let text = a(&state).item_text(work.id).unwrap();
        assert_eq!(text.question.as_deref(), Some("WORKSECRET-OWNERQ"));
        // What a hold wrote as its reply rests on nothing of the owner's: not filed as one.
        assert_eq!(text.reply, None);
        assert_nowhere(d.path(), "WORKSECRET");
        let own = items.iter().find(|i| i.profile == "default").unwrap();
        assert!(own.text_stored);
        assert_eq!(own.reply.as_deref(), Some("Use region B."));

        // Figures and settings stay per profile.
        let store = a(&state).store();
        assert_eq!(store.figures("default", "o/app", 0).unwrap().sent, 1);
        assert_eq!(store.figures("claude-work", "o/app", 0).unwrap().sent, 0);
        let set = |p: &str| {
            store
                .setting(&Scope::Project {
                    profile: p.into(),
                    project: "o/app".into(),
                })
                .unwrap()
                .unwrap()
                .care
        };
        assert_eq!(
            (set("default"), set("claude-work")),
            (Some(Care::Normal), Some(Care::Strict))
        );

        // Needs-you counts are per profile.
        let snap = state.snapshot();
        let m = a(&state).machine_summary("m1", &snap);
        assert_eq!(
            m.needs_you,
            BTreeMap::from([("claude-work".to_string(), 1), ("default".to_string(), 0)])
        );
        assert_eq!(
            m.sessions,
            BTreeMap::from([
                (
                    "s1".to_string(),
                    SessionSetting {
                        level: Level::Autopilot,
                        care: Care::Normal
                    }
                ),
                (
                    "s2".to_string(),
                    SessionSetting {
                        level: Level::Autopilot,
                        care: Care::Strict
                    }
                ),
            ])
        );
        assert_eq!(snap.assistant.unwrap().needs_you, 1);
    }

    #[tokio::test]
    async fn work_profile_is_off_until_raised() {
        let work = || {
            (
                vec![profile("default", true), profile("claude-work", false)],
                vec![blocked("s1", "claude-work", "o/app", "Which region?")],
            )
        };
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        let (profiles, sessions) = work();
        report(&state, "m1", ALL, profiles, sessions);
        let f = fake(&state, "m1", answers(REGION, ok()));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert!(f.commands().is_empty(), "{:?}", f.commands());
        assert!(open(&state).is_empty());
        drop((f, sup, state));

        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), work_raised(Level::Watch));
        let (profiles, sessions) = work();
        report(&state, "m1", ALL, profiles, sessions);
        let f = fake(&state, "m1", answers(REGION, ok()));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.peeks(), 1);
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(
            (items[0].profile.as_str(), items[0].kind),
            ("claude-work", ItemKind::Held)
        );
    }

    #[tokio::test]
    async fn no_store_watch_item_keeps_no_text_in_fleet_db() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), work_raised(Level::Watch));
        report(
            &state,
            "m1",
            ALL,
            vec![profile("claude-work", false)],
            vec![blocked(
                "s1",
                "claude-work",
                "o/app",
                "WORKSECRET-QUESTION?",
            )],
        );
        let _f = fake(&state, "m1", answers(&["WORKSECRET-SAID"], ok()));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert!(!items[0].text_stored);
        assert!(items[0].question.is_none());
        assert_eq!(
            a(&state)
                .item_text(items[0].id)
                .unwrap()
                .question
                .as_deref(),
            Some("WORKSECRET-QUESTION?")
        );
        let act = a(&state).store().activity(10, None, None).unwrap();
        assert!(!act.is_empty() && act.iter().all(|e| !e.text_stored));
        assert_nowhere(d.path(), "WORKSECRET");
    }

    fn matched_item(profile: &str, project: &str, outcome: Outcome) -> Item {
        Item {
            id: 0,
            profile: profile.into(),
            text_stored: true,
            session_id: "old".into(),
            machine: "m1".into(),
            project: project.into(),
            name: String::new(),
            level: Level::Shadow,
            care: Care::Normal,
            kind: ItemKind::WouldReply,
            stall: StallKind::Question,
            question: None,
            steps: vec![],
            suggested_answers: vec![],
            reply: None,
            reason: String::new(),
            precedent: None,
            confidence: None,
            always_ask: false,
            decision_key: None,
            fingerprint: "fp".into(),
            created_at: now_ms(),
            resolved_at: Some(now_ms()),
            resolution: Some(Resolution::Answered),
            owner_text: None,
            outcome: Some(outcome),
            safe_would_send: Some(true),
            owner_always_ask: Some(false),
            to_check: false,
            wrong_note: None,
            brief: None,
            judged_at: None,
            ask: None,
            looks: vec![],
            question_at: None,
            in_text: false,
            unread: None,
            place: None,
            asked: None,
            queued: false,
            answers: Vec::new(),
            hook: false,
            since: None,
            answered: None,
            later: None,
            looked_at: None,
            job_seen_at: None,
        }
    }

    #[tokio::test]
    async fn level_suggestion_is_logged_once_until_its_figures_grow() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/homelab", Level::Shadow, Care::Normal);
        for _ in 0..15 {
            a(&state)
                .store()
                .insert_item(&matched_item("default", "o/homelab", Outcome::Matched))
                .unwrap();
        }
        report_default(
            &state,
            vec![session(
                "s1",
                "default",
                "o/homelab",
                SessionState::Working,
                None,
            )],
        );
        let _f = fake(&state, "m1", answers(&[], ok()));
        let suggestions = |state: &FleetState| {
            a(state)
                .store()
                .activity(50, None, None)
                .unwrap()
                .into_iter()
                .filter(|e| e.kind == "suggestion")
                .collect::<Vec<_>>()
        };
        run(&mut Supervisor::new(a(&state).clone()), &state).await;
        let found = suggestions(&state);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].project.as_deref(), Some("o/homelab"));
        assert!(found[0].text.contains("safe"), "{:?}", found[0].text);
        // A later day (a new loop) says nothing new.
        run(&mut Supervisor::new(a(&state).clone()), &state).await;
        assert_eq!(suggestions(&state).len(), 1);
        // Fifteen more decisions behind it: said again.
        for _ in 0..15 {
            a(&state)
                .store()
                .insert_item(&matched_item("default", "o/homelab", Outcome::Matched))
                .unwrap();
        }
        run(&mut Supervisor::new(a(&state).clone()), &state).await;
        assert_eq!(suggestions(&state).len(), 2);
    }

    #[tokio::test]
    async fn figures_from_before_the_level_was_set_suggest_nothing() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        for _ in 0..15 {
            a(&state)
                .store()
                .insert_item(&Item {
                    created_at: now_ms() - 60_000,
                    ..matched_item("default", "o/homelab", Outcome::Matched)
                })
                .unwrap();
        }
        // Set to shadow after those decisions were made (say, lowered from safe and back).
        a(&state)
            .store()
            .set(
                &Scope::Project {
                    profile: "default".into(),
                    project: "o/homelab".into(),
                },
                &Setting {
                    level: Some(Level::Shadow),
                    care: Some(Care::Normal),
                    set_at: now_ms() - 1000,
                },
            )
            .unwrap();
        report_default(
            &state,
            vec![session(
                "s1",
                "default",
                "o/homelab",
                SessionState::Working,
                None,
            )],
        );
        let _f = fake(&state, "m1", answers(&[], ok()));
        run(&mut Supervisor::new(a(&state).clone()), &state).await;
        let act = a(&state).store().activity(50, None, None).unwrap();
        assert!(act.iter().all(|e| e.kind != "suggestion"), "{act:?}");
    }

    #[tokio::test]
    async fn raise_above_the_profile_cap_is_not_suggested() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), work_raised(Level::Shadow));
        level(&state, "claude-work", "o/app", Level::Shadow, Care::Normal);
        for _ in 0..15 {
            a(&state)
                .store()
                .insert_item(&matched_item("claude-work", "o/app", Outcome::Matched))
                .unwrap();
        }
        report(
            &state,
            "m1",
            ALL,
            vec![profile("claude-work", false)],
            vec![session(
                "s1",
                "claude-work",
                "o/app",
                SessionState::Working,
                None,
            )],
        );
        let _f = fake(&state, "m1", answers(&[], ok()));
        run(&mut Supervisor::new(a(&state).clone()), &state).await;
        let act = a(&state).store().activity(50, None, None).unwrap();
        assert!(act.iter().all(|e| e.kind != "suggestion"), "{act:?}");
    }

    #[tokio::test]
    async fn assistant_off_changes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), AssistantCfg::default());
        assert!(state.assistant.is_none());
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(&state, "m1", answers(REGION, ok()));
        spawn(&state);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(f.commands().is_empty());
        let snap = state.snapshot();
        assert!(snap.assistant.is_none());
        assert_eq!(
            snap.server_capabilities,
            [
                "automated",
                "pin_order",
                "profiles",
                "transcript_at",
                "tunnel",
                "weights",
                "attach",
                "home_folder",
                "session_model",
                "respawn",
                "ssh",
                "reply_once",
                "move",
                "move_check"
            ]
        );
        let json: serde_json::Value = serde_json::from_str(&state.snapshot_json()).unwrap();
        assert!(json.get("assistant").is_none());
        assert!(!d.path().join("assistant").exists());
    }

    #[tokio::test]
    async fn off_still_prunes_past_retention() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("assistant");
        let store =
            super::super::store::AssistantStore::open(&d.path().join("fleet.db"), &dir).unwrap();
        let mut old = matched_item("default", "o/shop", Outcome::Matched);
        old.created_at = 1;
        store.insert_item(&old).unwrap();
        prune_while_off(&Settings {
            assistant_dir: Some(dir),
            ..Settings::default()
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while store.item(1).unwrap().is_some() {
            assert!(Instant::now() < deadline, "never pruned");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn off_without_a_folder_creates_nothing() {
        let d = tempfile::tempdir().unwrap();
        prune_while_off(&Settings {
            assistant_dir: Some(d.path().join("assistant")),
            ..Settings::default()
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0);
    }

    /// A blocked `s1` in `o/shop` at autopilot, with a fake from `second_peek_does(on_second)`.
    async fn autopilot_with(
        d: &Path,
        on_second: impl Fn(&FleetState) + Send + Sync + 'static,
    ) -> (Arc<FleetState>, Fake) {
        let state = fleet_in(d, on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let st = state.clone();
        let f = fake(&state, "m1", second_peek_does(move || on_second(&st)));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        (state, f)
    }

    #[tokio::test]
    async fn pause_during_the_check_before_sending_sends_nothing() {
        let d = tempfile::tempdir().unwrap();
        let (state, f) =
            autopilot_with(d.path(), |st| a(st).store().set_paused(true).unwrap()).await;
        assert_eq!(f.peeks(), 2);
        assert!(f.replies().is_empty(), "{:?}", f.replies());
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(
            (items[0].kind, items[0].level),
            (ItemKind::WouldReply, Level::Shadow)
        );
    }

    #[tokio::test]
    async fn owner_reply_during_the_check_before_sending_sends_nothing() {
        let d = tempfile::tempdir().unwrap();
        let (state, f) = autopilot_with(d.path(), |st| a(st).owner_replied("s1", now_ms())).await;
        assert_eq!(f.peeks(), 2);
        assert!(f.replies().is_empty(), "{:?}", f.replies());
        assert!(open(&state).is_empty());
        let act = a(&state).store().activity(10, Some("s1"), None).unwrap();
        assert!(act.iter().any(|e| e.kind == "moved_on"), "{act:?}");
        let fp = stall::fingerprint(&fleet_session(&state, "s1"), &the_peek(REGION));
        assert!(!a(&state).store().seen(&fp).unwrap());
    }

    #[tokio::test]
    async fn level_lowered_during_the_check_before_sending_sends_nothing() {
        let d = tempfile::tempdir().unwrap();
        let (state, f) = autopilot_with(d.path(), |st| {
            level(st, "default", "o/shop", Level::Shadow, Care::Normal)
        })
        .await;
        assert!(f.replies().is_empty(), "{:?}", f.replies());
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(
            (items[0].kind, items[0].level),
            (ItemKind::WouldReply, Level::Shadow)
        );
    }

    #[tokio::test]
    async fn owner_taking_the_session_during_the_check_drops_the_reply() {
        let d = tempfile::tempdir().unwrap();
        let (state, f) = autopilot_with(d.path(), |st| {
            a(st).store().set_driving("s1", true).unwrap()
        })
        .await;
        assert!(f.replies().is_empty(), "{:?}", f.replies());
        assert!(open(&state).is_empty());
        let fp = stall::fingerprint(&fleet_session(&state, "s1"), &the_peek(REGION));
        assert!(
            !a(&state).store().seen(&fp).unwrap(),
            "surfaces again later"
        );
    }

    #[tokio::test]
    async fn judged_result_dropped_at_off_or_driving_is_forgotten() {
        for drop_it in [
            |st: &FleetState| a(st).store().set_driving("s1", true).unwrap(),
            |st: &FleetState| {
                a(st)
                    .store()
                    .set(
                        &Scope::Session("s1".into()),
                        &Setting {
                            level: Some(Level::Off),
                            care: None,
                            set_at: 5,
                        },
                    )
                    .unwrap()
            },
        ] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet_in(d.path(), on());
            level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
            report_default(
                &state,
                vec![blocked("s1", "default", "o/shop", "Which region?")],
            );
            let st = state.clone();
            let f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => peeked(REGION),
                Command::Judge { .. } => {
                    drop_it(&st);
                    judged(verdict(Verdict::Reply, Confidence::High, Some("B")))
                }
                _ => ok(),
            });
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            assert_eq!(f.judges().len(), 1);
            assert!(f.replies().is_empty());
            assert!(open(&state).is_empty());
            let fp = stall::fingerprint(&fleet_session(&state, "s1"), &the_peek(REGION));
            assert!(!a(&state).store().seen(&fp).unwrap());
        }
    }

    #[tokio::test]
    async fn the_judge_cannot_make_a_question_an_offer() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Safe, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(&state, "m1", |c| match c {
            Command::Peek { .. } => peeked(REGION),
            Command::Judge { .. } => judged(JudgeVerdict {
                stall: StallKind::Offer,
                ..verdict(Verdict::Reply, Confidence::High, Some("Yes, go ahead."))
            }),
            _ => ok(),
        });
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert!(f.replies().is_empty(), "{:?}", f.replies());
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, ItemKind::Held);
        assert!(
            items[0].reason.starts_with("not a low-risk step at safe"),
            "{}",
            items[0].reason
        );
    }

    #[test]
    fn acting_stall_tightens_but_never_loosens() {
        use StallKind::*;
        assert_eq!(acting_stall(Question, Offer), Question);
        assert_eq!(acting_stall(BuriedAsk, Waiting), BuriedAsk);
        assert_eq!(acting_stall(Offer, Question), Question);
        assert_eq!(acting_stall(Offer, LooseEnds), LooseEnds);
        assert_eq!(acting_stall(Permission, Offer), Permission);
        assert_eq!(acting_stall(Permission, Question), Permission);
    }

    #[tokio::test]
    async fn vanished_sessions_close_only_while_their_machine_is_online() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_with(d.path(), on(), |s| s.stale_after = Duration::from_secs(3));
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let _f = fake(&state, "m1", answers(REGION, ok()));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        let id = open(&state)[0].id;
        // The machine goes quiet (offline): its session may come back, so the item stays.
        tokio::time::sleep(Duration::from_millis(3200)).await;
        assert!(state.snapshot().sessions.is_empty());
        run(&mut sup, &state).await;
        assert_eq!(
            a(&state).store().item(id).unwrap().unwrap().resolution,
            None
        );
        // Back online without the session: it ended, so the item goes.
        report_default(&state, vec![]);
        run(&mut sup, &state).await;
        assert_eq!(
            a(&state).store().item(id).unwrap().unwrap().resolution,
            Some(Resolution::ResolvedWithoutYou)
        );
        assert_eq!(a(&state).brief().needs_you, 0);
    }

    #[tokio::test]
    async fn judge_timeout_holds() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(
            d.path(),
            AssistantCfg {
                judge_timeout: Duration::ZERO,
                ..on()
            },
        );
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(&state, "m1", answers(REGION, silent()));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert!(matches!(
            &f.judges()[..],
            [Command::Judge {
                timeout_secs: Some(0),
                ..
            }]
        ));
        assert!(f.replies().is_empty());
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].reason, "couldn't judge: the judge timed out");
        assert!(a(&state).brief().judging.is_empty());
        assert!(!a(&state).defers_push("s1", None));
    }

    #[tokio::test]
    async fn unsupported_at_enqueue_holds_and_gives_the_run_back() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        let sessions = || vec![blocked("s1", "default", "o/shop", "Which region?")];
        report_default(&state, sessions());
        // The agent restarts without `judge` between the pass and the judge run.
        let st = state.clone();
        let f = fake(&state, "m1", move |c| match c {
            Command::Peek { .. } => {
                report(
                    &st,
                    "m1",
                    &[capability::PEEK, capability::REPLY],
                    vec![profile("default", true)],
                    sessions(),
                );
                peeked(REGION)
            }
            _ => ok(),
        });
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert!(f.judges().is_empty());
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].reason, "couldn't judge: the agent cannot judge");
        let views = a(&state)
            .budgets
            .lock()
            .await
            .views(time::OffsetDateTime::now_utc());
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].runs_today, 0, "the run was given back");
    }

    #[tokio::test]
    async fn reply_timeout_says_it_may_not_have_been_delivered() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_with(d.path(), on(), |s| s.command_wait = Duration::from_secs(1));
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(&state, "m1", |c| match c {
            Command::Peek { .. } => peeked(REGION),
            Command::Judge { .. } => judged(verdict(Verdict::Reply, Confidence::High, Some("B"))),
            _ => silent(),
        });
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.replies().len(), 1);
        let items = open(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, ItemKind::Held);
        assert_eq!(items[0].reason, "the reply may not have been delivered");
    }

    #[tokio::test]
    async fn the_assistants_peeks_wake_no_view() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let f = fake(&state, "m1", answers(REGION, ok()));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.peeks(), 1);
        // Already listed: a fresh loop peeks again, finds the same stall, and changes nothing.
        let changed = state.changed.subscribe();
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.peeks(), 2);
        assert!(!changed.has_changed().unwrap(), "no wake from a peek");
        // And the stall key keeps a settled session from being peeked on every pass.
        run(&mut sup, &state).await;
        assert_eq!(f.peeks(), 2);
    }

    #[tokio::test]
    async fn spawned_loop_lists_a_stall() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let _f = fake(&state, "m1", answers(REGION, ok()));
        spawn(&state);
        let deadline = Instant::now() + Duration::from_secs(5);
        while a(&state).brief().needs_you == 0 {
            assert!(Instant::now() < deadline, "the loop never listed the stall");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(open(&state).len(), 1);
    }

    use crate::fleet::server::push::fake::{fake_fcm, register_phone, FakeFcm};

    const SAFE: (&str, &str) = ("s-safe", "o/shop");
    const WATCH: (&str, &str) = ("s-watch", "o/blog");
    const SHADOW: (&str, &str) = ("s-shadow", "o/ops");

    /// [`on()`] with `grace`.
    fn with_grace(grace: Duration) -> AssistantCfg {
        AssistantCfg { grace, ..on() }
    }

    /// A fleet with pushes going to `fake`, one phone registered, and the machine `m1` reporting
    /// `ids` working. One pass has published the levels and the push watcher has taken its
    /// baseline.
    async fn pushing_fleet(
        dir: &Path,
        fake: &FakeFcm,
        cfg: AssistantCfg,
        ids: &[(&str, &str)],
    ) -> (Arc<FleetState>, Supervisor) {
        pushing_fleet_with(dir, fake, cfg, ids, |_| {}).await
    }

    /// [`pushing_fleet`] with its settings changed by `change`.
    async fn pushing_fleet_with(
        dir: &Path,
        fake: &FakeFcm,
        cfg: AssistantCfg,
        ids: &[(&str, &str)],
        change: impl FnOnce(&mut Settings),
    ) -> (Arc<FleetState>, Supervisor) {
        let push = fake.cfg(dir);
        let state = fleet_with(dir, cfg, |s| {
            s.push = push;
            change(s);
        });
        register_phone(&state.auth);
        for (id, project) in ids {
            let l = match *id {
                "s-shadow" => Level::Shadow,
                "s-watch" => Level::Watch,
                "s-auto" => Level::Autopilot,
                _ => Level::Safe,
            };
            level(&state, "default", project, l, Care::Normal);
        }
        let working: Vec<SessionInfo> = ids
            .iter()
            .map(|(id, project)| session(id, "default", project, SessionState::Working, None))
            .collect();
        // The machine cannot peek yet, so the pass that publishes the levels starts no scan.
        report(&state, "m1", &[], vec![profile("default", true)], working);
        let mut sup = Supervisor::new(a(&state).clone());
        sup.tick(&state).await;
        state.start_push();
        tokio::time::sleep(Duration::from_millis(400)).await;
        (state, sup)
    }

    fn block(state: &FleetState, ids: &[(&str, &str)]) {
        let blocked: Vec<SessionInfo> = ids
            .iter()
            .map(|(id, project)| blocked(id, "default", project, "Which region?"))
            .collect();
        report_default(state, blocked);
        state.bump();
    }

    /// [`holds`], in a session the owner typed in just now: not read until they have been quiet.
    fn holds_once_quiet() -> impl Fn(&Command) -> CommandResult + Send + Sync + 'static {
        let typed = Peek {
            last_user_at: Some(now_ms()),
            ..the_peek(REGION)
        };
        answers_peek(
            typed,
            judged(verdict(Verdict::Hold, Confidence::High, None)),
        )
    }

    fn holds() -> impl Fn(&Command) -> CommandResult + Send + Sync + 'static {
        answers(
            REGION,
            judged(verdict(Verdict::Hold, Confidence::High, None)),
        )
    }

    fn sorted(mut v: Vec<(String, String)>) -> Vec<(String, String)> {
        v.sort();
        v
    }

    fn ev(event: &str, session: &str) -> (String, String) {
        (event.to_string(), session.to_string())
    }

    /// The safe session's stall is suspected but not ripe: no generic push (the assistant has
    /// claimed it, whether or not a pass has looked at it yet); watch and shadow push at once.
    /// Once it is ripe and held: exactly one push, the held one.
    async fn unripe_then_held(tick_after_block: bool) {
        let fcm = fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let ids = [SAFE, WATCH, SHADOW];
        let (state, mut sup) = pushing_fleet(
            d.path(),
            &fcm,
            with_grace(Duration::from_millis(1500)),
            &ids,
        )
        .await;
        let _f = fake(&state, "m1", holds());
        block(&state, &ids);
        if tick_after_block {
            run(&mut sup, &state).await;
            assert_eq!(a(&state).push_claim("s-safe"), Some(Claim::Active));
            // Nobody holds these two back: their push goes by itself, now or a moment ago.
            for s in ["s-watch", "s-shadow"] {
                let claim = a(&state).push_claim(s);
                assert!(matches!(claim, None | Some(Claim::Pushed)), "{claim:?}");
            }
        }
        fcm.wait_for(2).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(
            sorted(fcm.events()),
            [ev("needs_input", "s-shadow"), ev("needs_input", "s-watch")],
            "watch and shadow push as today; the safe session's generic push waits"
        );
        if !tick_after_block {
            // The first pass to look at the stalls starts their grace clocks.
            run(&mut sup, &state).await;
        }
        // Ripe now: the judge holds it. One held push, and the loop's repeats add none.
        tokio::time::sleep(Duration::from_millis(1700)).await;
        run(&mut sup, &state).await;
        fcm.wait_for(3).await;
        run(&mut sup, &state).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let sent = fcm.messages();
        assert_eq!(sent.len(), 3, "{:?}", fcm.events());
        let held: Vec<_> = sent
            .iter()
            .filter(|m| m["data"]["event"] == "held")
            .collect();
        assert_eq!(held.len(), 1);
        assert_eq!(held[0]["data"]["session"], "s-safe");
        assert_eq!(held[0]["notification"]["body"], "A session needs you");
        assert_eq!(a(&state).push_claim("s-safe"), Some(Claim::Held));
        // Watch listed its item and shadow would have held: neither is a held push.
        let kinds: BTreeMap<_, _> = open(&state)
            .into_iter()
            .map(|i| (i.session_id, (i.kind, i.level)))
            .collect();
        assert_eq!(kinds["s-safe"], (ItemKind::Held, Level::Safe));
        assert_eq!(kinds["s-watch"], (ItemKind::Held, Level::Watch));
        assert_eq!(kinds["s-shadow"], (ItemKind::WouldHold, Level::Shadow));
    }

    #[tokio::test]
    async fn safe_session_held_pushes_once_watch_and_shadow_push_as_today() {
        unripe_then_held(true).await;
    }

    #[tokio::test]
    async fn the_claim_holds_the_generic_push_before_any_pass_has_looked() {
        unripe_then_held(false).await;
    }

    #[tokio::test]
    async fn held_push_carries_the_name_only_and_never_the_question_or_reason() {
        let fcm = crate::fleet::server::push::fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = {
            let mut push = fcm.cfg(d.path());
            push.include_names = true;
            let state = fleet_with(d.path(), on(), |s| s.push = push);
            crate::fleet::server::push::fake::register_phone(&state.auth);
            state
        };
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        report_default(
            &state,
            vec![blocked("s-safe", "default", "o/shop", "Which region?")],
        );
        let _f = fake(&state, "m1", holds());
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        fcm.wait_for(1).await;
        let m = &fcm.messages()[0];
        assert_eq!(m["notification"]["body"], "s-safe work needs you");
        let text = m.to_string();
        for secret in ["region", "owner picked", "Region"] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
    }

    /// The pass finds the stall and the assistant answers it before the push path looks again
    /// (its last read still showed the session working). The push path then sees the answered
    /// wait begin: that push is the claim's to decide, and is dropped. A wait the push path saw
    /// begin only after it had seen the session clear again, after the pass, is a newer one
    /// and goes now.
    #[tokio::test]
    async fn a_wait_answered_before_the_push_path_saw_it_never_pushes() {
        use crate::fleet::server::assistant::claims::Fate;
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(
                    Verdict::Reply,
                    Confidence::High,
                    Some("Use region B."),
                )),
            ),
        );
        // The push path's last read, while the session worked.
        let clear = now_ms();
        tokio::time::sleep(Duration::from_millis(5)).await;
        report_default(
            &state,
            vec![blocked("s1", "default", "o/shop", "Which region?")],
        );
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.replies().len(), 1);
        assert_eq!(a(&state).push_claim("s1"), Some(Claim::Replied));
        // Only now does the push path see the session wait: held back, then dropped.
        assert!(a(&state).defers_push("s1", Some(clear)));
        assert_eq!(
            a(&state).stash_fate("s1", now_ms(), clear, Duration::ZERO),
            Fate::Drop
        );
        assert_eq!(a(&state).push_claim("s1"), Some(Claim::Replied));
        // Seen clear after the pass read the fleet: a newer wait, which pushes now.
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert!(!a(&state).defers_push("s1", Some(now_ms())));
    }

    #[tokio::test]
    async fn a_session_the_assistant_answers_pushes_nothing() {
        let fcm = fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let ids = [("s-auto", "o/shop")];
        let (state, mut sup) = pushing_fleet(
            d.path(),
            &fcm,
            with_grace(Duration::from_millis(1500)),
            &ids,
        )
        .await;
        let f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(
                    Verdict::Reply,
                    Confidence::High,
                    Some("Use region B."),
                )),
            ),
        );
        block(&state, &ids);
        run(&mut sup, &state).await;
        tokio::time::sleep(Duration::from_millis(1800)).await;
        run(&mut sup, &state).await;
        assert_eq!(f.replies().len(), 1);
        assert_eq!(open(&state)[0].kind, ItemKind::Handled);
        assert_eq!(a(&state).push_claim("s-auto"), Some(Claim::Replied));
        // Past the push watcher's next ticks: the stashed generic push was dropped, not sent.
        tokio::time::sleep(Duration::from_millis(2000)).await;
        assert!(fcm.events().is_empty(), "{:?}", fcm.events());
    }

    /// The assistant is waiting on a judge that never runs (the owner typed there just now,
    /// so it keeps quiet): the claim ends at its deadline and the generic push goes late, once.
    #[tokio::test]
    async fn a_judge_that_never_runs_lets_the_generic_push_go_late_once() {
        let fcm = fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let ids = [SAFE];
        let (state, mut sup) = pushing_fleet(d.path(), &fcm, on(), &ids).await;
        a(&state).set_claim_slack(Duration::from_millis(1500));
        let f = fake(&state, "m1", holds_once_quiet());
        block(&state, &ids);
        run(&mut sup, &state).await;
        assert_eq!(f.peeks(), 1);
        assert!(f.judges().is_empty(), "the owner is not quiet: no judge");
        assert_eq!(a(&state).push_claim("s-safe"), Some(Claim::Active));
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(
            fcm.events().is_empty(),
            "held back while the claim is active"
        );
        fcm.wait_for(1).await;
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert_eq!(fcm.events(), [ev("needs_input", "s-safe")], "once, late");
        assert_eq!(
            fcm.messages()[0]["notification"]["body"],
            "A session needs your input"
        );
        assert_eq!(a(&state).push_claim("s-safe"), Some(Claim::Pushed));
    }

    /// The same wait, ended by the owner instead of the deadline.
    #[tokio::test]
    async fn lowering_the_level_or_pausing_while_claimed_releases_the_stashed_push() {
        for pause in [false, true] {
            let fcm = fake_fcm().await;
            let d = tempfile::tempdir().unwrap();
            let ids = [SAFE];
            let (state, mut sup) = pushing_fleet(d.path(), &fcm, on(), &ids).await;
            let _f = fake(&state, "m1", holds_once_quiet());
            block(&state, &ids);
            run(&mut sup, &state).await;
            assert_eq!(a(&state).push_claim("s-safe"), Some(Claim::Active));
            tokio::time::sleep(Duration::from_millis(1600)).await;
            assert!(fcm.events().is_empty(), "pause={pause}: held back");
            if pause {
                a(&state).store().set_paused(true).unwrap();
                a(&state).note_paused(true);
            } else {
                level(&state, "default", "o/shop", Level::Watch, Care::Normal);
            }
            run(&mut sup, &state).await;
            assert!(matches!(
                a(&state).push_claim("s-safe"),
                Some(Claim::Released | Claim::Pushed)
            ));
            fcm.wait_for(1).await;
            tokio::time::sleep(Duration::from_millis(1600)).await;
            assert_eq!(fcm.events(), [ev("needs_input", "s-safe")], "pause={pause}");
        }
    }

    #[tokio::test]
    async fn a_judge_that_leaves_it_releases_the_generic_push() {
        let fcm = fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let ids = [SAFE];
        let (state, mut sup) = pushing_fleet(d.path(), &fcm, on(), &ids).await;
        let _f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(Verdict::Leave, Confidence::High, None)),
            ),
        );
        block(&state, &ids);
        run(&mut sup, &state).await;
        assert!(matches!(
            a(&state).push_claim("s-safe"),
            Some(Claim::Released | Claim::Pushed)
        ));
        fcm.wait_for(1).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(fcm.events(), [ev("needs_input", "s-safe")], "late, once");
    }

    /// Like [`fake`], but a judge's answer waits until `gate` opens (a judge in flight).
    fn gated_fake(
        state: &Arc<FleetState>,
        machine: &str,
        answer: impl Fn(&Command) -> CommandResult + Send + Sync + 'static,
        gate: Arc<std::sync::atomic::AtomicBool>,
    ) -> Fake {
        let log: Arc<Mutex<Vec<Command>>> = Arc::default();
        let (st, m, l) = (state.clone(), machine.to_string(), log.clone());
        let task = tokio::spawn(async move {
            loop {
                let cmds = st.registry().take_commands(&m);
                for q in cmds {
                    l.lock().unwrap().push(q.command.clone());
                    let r = answer(&q.command);
                    if matches!(q.command, Command::Judge { .. }) {
                        let (st, m, gate) = (st.clone(), m.clone(), gate.clone());
                        tokio::spawn(async move {
                            while !gate.load(Ordering::SeqCst) {
                                tokio::time::sleep(Duration::from_millis(5)).await;
                            }
                            st.registry().complete(&m, &q.id, r, Instant::now());
                        });
                    } else {
                        st.registry().complete(&m, &q.id, r, Instant::now());
                    }
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        Fake { log, task }
    }

    /// The deadline passes while the judge is in flight: the claim holds on until it ends, and
    /// when it holds the stall, the held push is the only one.
    #[tokio::test]
    async fn a_judge_in_flight_at_the_deadline_still_ends_in_one_held_push() {
        let fcm = fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let ids = [SAFE];
        let (state, mut sup) = pushing_fleet(d.path(), &fcm, on(), &ids).await;
        a(&state).set_claim_slack(Duration::from_millis(500));
        let gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let f = gated_fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(Verdict::Hold, Confidence::High, None)),
            ),
            gate.clone(),
        );
        block(&state, &ids);
        sup.tick(&state).await;
        // Well past the 500 ms deadline, with the judge still out.
        tokio::time::sleep(Duration::from_millis(2200)).await;
        assert_eq!(f.judges().len(), 1);
        assert_eq!(a(&state).brief().judging, ["s-safe"]);
        assert_eq!(a(&state).push_claim("s-safe"), Some(Claim::Active));
        assert!(fcm.events().is_empty(), "{:?}", fcm.events());
        gate.store(true, Ordering::SeqCst);
        sup.settle(&state).await;
        fcm.wait_for(1).await;
        tokio::time::sleep(Duration::from_millis(1800)).await;
        assert_eq!(
            fcm.events(),
            [ev("held", "s-safe")],
            "exactly one push, the held one"
        );
        assert_eq!(a(&state).push_claim("s-safe"), Some(Claim::Held));
    }

    /// The deadline passes with no judge running (the owner was just there): the generic push
    /// goes, and the hold that comes later does not push again.
    #[tokio::test]
    async fn a_hold_after_the_generic_push_went_does_not_push_again() {
        let fcm = fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let ids = [SAFE];
        let cfg = AssistantCfg {
            owner_quiet: Duration::from_millis(1500),
            ..on()
        };
        let (state, mut sup) = pushing_fleet(d.path(), &fcm, cfg, &ids).await;
        a(&state).set_claim_slack(Duration::from_millis(300));
        let f = fake(&state, "m1", holds_once_quiet());
        block(&state, &ids);
        run(&mut sup, &state).await;
        assert!(
            f.judges().is_empty(),
            "the owner is not quiet: no judge yet"
        );
        fcm.wait_for(1).await;
        assert_eq!(fcm.events(), [ev("needs_input", "s-safe")]);
        assert_eq!(a(&state).push_claim("s-safe"), Some(Claim::Pushed));
        // The owner has been quiet for the period: the judge runs and holds the stall.
        tokio::time::sleep(Duration::from_millis(1800)).await;
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
        let items = open(&state);
        assert_eq!((items.len(), items[0].kind), (1, ItemKind::Held));
        tokio::time::sleep(Duration::from_millis(1800)).await;
        assert_eq!(
            fcm.events(),
            [ev("needs_input", "s-safe")],
            "no held push on top"
        );
        assert_eq!(a(&state).push_claim("s-safe"), Some(Claim::Pushed));
    }

    /// The assistant replies; the session stalls again with the same key; the assistant leaves
    /// that one: its generic push goes, once. (The first stall's was dropped as replied to.)
    #[tokio::test]
    async fn a_session_that_stalls_again_after_a_reply_is_not_lost() {
        let fcm = fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let ids = [("s-auto", "o/shop")];
        let (state, mut sup) = pushing_fleet(d.path(), &fcm, on(), &ids).await;
        let (leave, working) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let (l2, w2) = (leave.clone(), working.clone());
        let f = fake(&state, "m1", move |c| match c {
            Command::Peek { .. } if w2.load(Ordering::SeqCst) => peeked(&[]),
            Command::Peek { .. } => peeked(REGION),
            Command::Judge { .. } if l2.load(Ordering::SeqCst) => {
                judged(verdict(Verdict::Leave, Confidence::High, None))
            }
            Command::Judge { .. } => judged(verdict(
                Verdict::Reply,
                Confidence::High,
                Some("Use region B."),
            )),
            _ => ok(),
        });
        block(&state, &ids);
        // The push watcher sees the stall first (the claim is expected from the levels).
        tokio::time::sleep(Duration::from_millis(500)).await;
        run(&mut sup, &state).await;
        assert_eq!(f.replies().len(), 1);
        assert_eq!(a(&state).push_claim("s-auto"), Some(Claim::Replied));
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(fcm.events().is_empty(), "replied to: no push");
        // It goes on working (a pass sees that), then stalls on the same question again.
        working.store(true, Ordering::SeqCst);
        report_default(
            &state,
            vec![session(
                "s-auto",
                "default",
                "o/shop",
                SessionState::Working,
                None,
            )],
        );
        state.bump();
        run(&mut sup, &state).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        working.store(false, Ordering::SeqCst);
        leave.store(true, Ordering::SeqCst);
        block(&state, &ids);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            fcm.events().is_empty(),
            "held back for the assistant's look"
        );
        run(&mut sup, &state).await;
        fcm.wait_for(1).await;
        tokio::time::sleep(Duration::from_millis(1800)).await;
        assert_eq!(fcm.events(), [ev("needs_input", "s-auto")], "once");
    }

    /// A session's transcript as its machine reads it, a minute to a row.
    #[derive(Default)]
    struct Told {
        rows: Vec<serde_json::Value>,
        dialogs: usize,
        /// The rows from here on are of long after any item.
        later: bool,
        /// Each row is of when it is added.
        live: bool,
    }

    impl Told {
        fn row(&mut self, kind: &str, content: serde_json::Value) -> &mut Self {
            let n = self.rows.len();
            let mut row = serde_json::json!({
                "type": kind, "uuid": format!("u{n}"),
                "timestamp": format!("{}-12-01T10:{n:02}:00Z", if self.later { 2099 } else { 2026 }),
                "message": {"role": kind, "content": content},
            });
            if self.live {
                std::thread::sleep(Duration::from_millis(2));
                let now = OffsetDateTime::now_utc();
                let now = now.format(&time::format_description::well_known::Rfc3339);
                row["timestamp"] = now.unwrap().into();
            }
            if kind == "human" {
                row["type"] = "user".into();
                row["origin"] = serde_json::json!({"kind": "human"});
            }
            self.rows.push(row);
            self
        }

        fn says(&mut self, text: &str) -> &mut Self {
            self.row(
                "assistant",
                serde_json::json!([{"type": "text", "text": text}]),
            )
        }

        /// Opens a dialog, each with an id of its own.
        fn dialog(&mut self, question: &str) -> &mut Self {
            let options = [("A", "Two columns"), ("B", "One")].map(
                |(l, d)| serde_json::json!({"label": l, "description": d, "preview": "[ ][ ]"}),
            );
            let input = serde_json::json!({"questions": [
                {"question": question, "header": "Pick", "multiSelect": false, "options": options}]});
            self.dialogs += 1;
            let ask = serde_json::json!([
                {"type": "tool_use", "id": format!("q{}", self.dialogs), "name": "AskUserQuestion",
                 "input": input}]);
            self.row("assistant", ask)
        }

        /// Opens one dialog with several questions.
        fn asks(&mut self, questions: &[&str]) -> &mut Self {
            let one = |q: &&str| {
                serde_json::json!({"question": q, "header": "Pick", "multiSelect": false,
                    "options": [{"label": "A"}, {"label": "B"}]})
            };
            let all: Vec<serde_json::Value> = questions.iter().map(one).collect();
            self.dialogs += 1;
            let ask = serde_json::json!([
                {"type": "tool_use", "id": format!("q{}", self.dialogs), "name": "AskUserQuestion",
                 "input": {"questions": all}}]);
            self.row("assistant", ask)
        }

        /// The newest dialog ends with these of its questions answered.
        fn answered(&mut self, given: &[&str]) -> &mut Self {
            self.ends("The user answered", false);
            let given: serde_json::Map<String, serde_json::Value> = given
                .iter()
                .map(|q| ((*q).to_owned(), "Yes.".into()))
                .collect();
            let row = self.rows.last_mut().unwrap();
            row["toolUseResult"] = serde_json::json!({"questions": [], "answers": given});
            self
        }

        /// The newest dialog ends with `text` for its result.
        fn ends(&mut self, text: &str, failed: bool) -> &mut Self {
            let done = serde_json::json!([
                {"type": "tool_result", "tool_use_id": format!("q{}", self.dialogs),
                 "is_error": failed, "content": text}]);
            self.row("user", done)
        }

        fn picks(&mut self) -> &mut Self {
            self.ends("The user answered: \"A\"", false)
        }

        fn peek(&self) -> Peek {
            let text: Vec<String> = self.rows.iter().map(|r| r.to_string()).collect();
            Peek {
                transcript: true,
                ..crate::fleet::claude::peek::parse(&text.join("\n"), 12)
            }
        }
    }

    /// One session at `safe` with a phone that is told, whatever was sent a moment ago.
    struct Story {
        state: Arc<FleetState>,
        sup: Supervisor,
        fcm: FakeFcm,
        fake: Fake,
        told: Told,
        peek: Arc<Mutex<Peek>>,
        /// What the next look alone finds, in place of `peek`.
        early: Arc<Mutex<Option<Peek>>>,
        judge: Arc<Mutex<CommandResult>>,
        /// What its machine's agent can do, and whether it is one that tells no times.
        caps: &'static [&'static str],
        older: bool,
        _dir: tempfile::TempDir,
    }

    fn scheduled() -> SessionInfo {
        with_activity(done("s-safe", "o/shop"), ActivityKind::Scheduled)
    }

    impl Story {
        async fn new() -> Story {
            Story::new_with(on()).await
        }

        async fn new_with(cfg: AssistantCfg) -> Story {
            let (dir, fcm) = (tempfile::tempdir().unwrap(), fake_fcm().await);
            let cfg = AssistantCfg {
                buried_scan_every: Duration::ZERO,
                ..cfg
            };
            let (state, sup) = pushing_fleet_with(dir.path(), &fcm, cfg, &[SAFE], |s| {
                s.push.min_interval = Duration::ZERO;
            })
            .await;
            let peek: Arc<Mutex<Peek>> = Arc::default();
            let judge = Arc::new(Mutex::new(judged(hold_it())));
            let (p, j) = (peek.clone(), judge.clone());
            let early: Arc<Mutex<Option<Peek>>> = Arc::default();
            let e = early.clone();
            let fake = fake(&state, "m1", move |c| match c {
                Command::Peek { salt, .. } => {
                    let early = e.lock().unwrap().take();
                    let mut peek = early.unwrap_or_else(|| p.lock().unwrap().clone());
                    let said = peek.owner_said.iter_mut().chain(&mut peek.typed_before);
                    for (said, salt) in said.zip(std::iter::repeat(salt)) {
                        if let Some(salt) = salt {
                            said.lines = grounds::salted(&said.lines, salt);
                        }
                    }
                    CommandResult {
                        ok: true,
                        peek: Some(peek),
                        ..CommandResult::default()
                    }
                }
                Command::Judge { .. } => j.lock().unwrap().clone(),
                _ => ok(),
            });
            Story {
                state,
                sup,
                fcm,
                fake,
                told: Told::default(),
                peek,
                early,
                judge,
                caps: ALL,
                older: false,
                _dir: dir,
            }
        }

        /// The judge finds that a question listed from before is settled.
        fn settled(&mut self) {
            *self.judge.lock().unwrap() = judged(JudgeVerdict {
                owner_question: None,
                earlier_stands: Some(false),
                ..verdict(Verdict::Leave, Confidence::High, None)
            });
        }

        async fn goes(&mut self, state: SessionState, needs: Option<&str>) {
            self.is(session("s-safe", "default", "o/shop", state, needs))
                .await;
        }

        async fn is(&mut self, s: SessionInfo) {
            let mut peek = self.told.peek();
            if self.older {
                (peek.said_ats, peek.asks, peek.answered_at) = (vec![], None, None);
            }
            *self.peek.lock().unwrap() = peek;
            report(
                &self.state,
                "m1",
                self.caps,
                vec![profile("default", true)],
                vec![s],
            );
            for _ in 0..4 {
                run(&mut self.sup, &self.state).await;
                tokio::time::sleep(Duration::from_millis(3)).await;
            }
        }

        async fn pushes(&self) -> usize {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let sent = self.fcm.events();
            sent.iter().filter(|e| e.0 != "finished").count()
        }

        /// The one open item, the runs and the pushes there were.
        async fn at(&self) -> (Option<Item>, usize, usize) {
            let mut items = open(&self.state);
            assert!(items.len() < 2, "{items:?}");
            (items.pop(), self.fake.judges().len(), self.pushes().await)
        }
    }

    #[tokio::test]
    async fn the_same_closing_words_about_something_else_are_another_question() {
        let mut t = Story::new().await;
        t.told
            .says("PR #12 (cart) is up.\n\nCan I merge it for you?");
        t.goes(SessionState::Done, None).await;
        let (first, runs, pushes) = t.at().await;
        let first = first.unwrap();
        assert_eq!((runs, pushes), (1, 1));
        t.goes(SessionState::Working, None).await;
        t.told
            .says("Dropped #12. PR #13 (drops the old table) is up.\n\nCan I merge it for you?");
        t.goes(SessionState::Done, None).await;
        let (item, runs, pushes) = t.at().await;
        let item = item.unwrap();
        assert_ne!(item.id, first.id);
        assert!(item.asked.unwrap().text.contains("#13"));
        assert_eq!((runs, pushes), (2, 2));
    }

    /// What was asked is kept where the other text is: in memory only for a profile that keeps none.
    #[tokio::test]
    async fn what_was_asked_and_its_links_are_kept_as_the_other_text_is() {
        for keeps in [true, false] {
            let d = tempfile::tempdir().unwrap();
            let mut cfg = work_raised(Level::Shadow);
            cfg.profiles.get_mut("claude-work").unwrap().store_text = Some(keeps);
            let state = fleet_in(d.path(), cfg);
            level(&state, "claude-work", "o/shop", Level::Shadow, Care::Normal);
            let ends = SessionInfo {
                profile: Some("claude-work".into()),
                ..done("s1", "o/shop")
            };
            report(
                &state,
                "m1",
                ALL,
                vec![profile("claude-work", false)],
                vec![ends],
            );
            let said: &[&str] = &["See [the cart](/w/cart.png). Is it good to merge?"];
            let _f = fake(&state, "m1", answers(said, judged(hold_it())));
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            let stored = open(&state).remove(0);
            let kept = stored.asked.is_some() && !stored.looks.is_empty();
            assert_eq!(kept, keeps, "{stored:?}");
            assert_eq!(stored.looks.is_empty(), !keeps);
            let whole = a(&state).with_text(stored);
            assert_eq!(whole.asked.unwrap().text, said[0]);
            assert_eq!(whole.looks.len(), 1);
        }
    }

    /// Nor does a dialog that comes to ask it put its words in the store of such a profile.
    #[tokio::test]
    async fn a_dialogs_words_are_kept_as_the_other_text_is() {
        for keeps in [true, false] {
            let d = tempfile::tempdir().unwrap();
            let mut cfg = work_raised(Level::Shadow);
            cfg.buried_scan_every = Duration::ZERO;
            cfg.profiles.get_mut("claude-work").unwrap().store_text = Some(keeps);
            let state = fleet_in(d.path(), cfg);
            level(&state, "claude-work", "o/shop", Level::Shadow, Care::Normal);
            let peek = Arc::new(Mutex::new(Peek::default()));
            let p = peek.clone();
            let _f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => CommandResult {
                    ok: true,
                    peek: Some(p.lock().unwrap().clone()),
                    ..CommandResult::default()
                },
                Command::Judge { .. } => judged(hold_it()),
                _ => ok(),
            });
            let mut sup = Supervisor::new(a(&state).clone());
            let mut told = Told::default();
            told.says("Which layout do you want?");
            let needs = "answer: Which layout do you want? (A / B)";
            let mut ids = Vec::new();
            for (s, needs) in [
                (SessionState::Working, None),
                (SessionState::Blocked, Some(needs)),
                // Seen once more as it is.
                (SessionState::Blocked, Some(needs)),
            ] {
                if needs.is_some() && told.dialogs == 0 {
                    told.dialog("Which layout do you want?");
                }
                *peek.lock().unwrap() = told.peek();
                let info = session("s1", "claude-work", "o/shop", s, needs);
                report(
                    &state,
                    "m1",
                    ALL,
                    vec![profile("claude-work", false)],
                    vec![info],
                );
                run(&mut sup, &state).await;
                ids.push(open(&state)[0].id);
            }
            assert_eq!(ids, [ids[0]; 3]);
            let stored = open(&state).remove(0);
            assert_eq!(stored.asked.is_some(), keeps, "{stored:?}");
            assert_eq!(stored.question.is_some(), keeps);
            assert_eq!(stored.suggested_answers.is_empty(), !keeps);
            if !keeps {
                assert_nowhere(d.path(), "Two columns");
                assert_nowhere(d.path(), "Which layout");
            }
            let whole = a(&state).with_text(stored);
            assert_eq!(whole.asked.unwrap().dialog.len(), 1);
            assert_eq!(whole.suggested_answers, ["A", "B"]);
        }
    }

    #[test]
    fn a_very_long_message_keeps_its_question() {
        let (x, q) = ("é".repeat(6000), "Which layout do you want?");
        assert_eq!(around_question(q), q);
        for text in [
            format!("{x} {q}"),
            format!("{x} {q} {x}"),
            format!("{q} {x}"),
        ] {
            let kept = around_question(&text);
            assert!(
                kept.contains(q) && kept.len() < MAX_ASKED + 8,
                "{}",
                kept.len()
            );
        }
        let two = "Pick one of these.\nTell me which you want:";
        let list: String = (0..400)
            .map(|n| format!("\n- Layout {n}, with the cart on top"))
            .collect();
        for text in [format!("{two}\n{list}"), format!("{x}\n\n{two}\n{list}")] {
            assert!(around_question(&text).contains(two));
        }
        let asked = AskedOf {
            text: "x".into(),
            dialog: vec![AskedQuestion {
                question: q.into(),
                options: vec![AskedOption {
                    label: "A".into(),
                    description: Some("d".into()),
                    preview: Some("p".into()),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            folder: Some("~/git/shop".into()),
            ..AskedOf::default()
        };
        let short = asked.shortened();
        assert!(short.short && short.text.is_empty());
        assert_eq!(short.folder.as_deref(), Some("~/git/shop"));
        let o = &short.dialog[0].options[0];
        assert_eq!(
            (o.label.as_str(), &o.description, &o.preview),
            ("A", &None, &None)
        );
    }

    #[tokio::test]
    async fn the_dialogs_answer_settles_the_question_its_text_asked_too() {
        for text_first in [false, true] {
            let mut t = Story::new().await;
            t.told
                .says("Two layouts are drawn. Which layout do you want?");
            if text_first {
                t.goes(SessionState::Working, None).await;
            }
            t.told.dialog("Which layout do you want?");
            let needs = "answer: Which layout do you want? (A / B)";
            t.goes(SessionState::Blocked, Some(needs)).await;
            let (item, runs, pushes) = t.at().await;
            let asked = item.unwrap().asked.unwrap();
            assert_eq!((runs, pushes), (1, 1), "{text_first}");
            assert_eq!(
                asked.text,
                "Two layouts are drawn. Which layout do you want?"
            );
            assert_eq!(
                asked.dialog[0].options[0].preview.as_deref(),
                Some("[ ][ ]")
            );
            t.settled();
            t.told.picks();
            t.goes(SessionState::Working, None).await;
            t.told.says("Layout A it is. Building.");
            t.goes(SessionState::Working, None).await;
            assert_eq!(t.at().await, (None, 1, 1), "{text_first}");
            t.told.says("Built with layout A and merged.");
            t.is(with_activity(
                done("s-safe", "o/shop"),
                ActivityKind::Scheduled,
            ))
            .await;
            assert_eq!(t.at().await, (None, 1, 1), "{text_first}");
        }
    }

    #[tokio::test]
    async fn a_dialog_about_something_else_loses_no_question_in_the_text() {
        let mut t = Story::new().await;
        t.told.says("Two are drawn. Which layout do you want?");
        t.goes(SessionState::Working, None).await;
        let id = open(&t.state)[0].id;
        t.told.dialog("Which region should I deploy to?");
        let needs = "answer: Which region should I deploy to? (A / B)";
        t.goes(SessionState::Blocked, Some(needs)).await;
        let open_now = open(&t.state);
        assert_eq!(open_now.len(), 2, "{open_now:?}");
        t.told.picks();
        t.told.says("Deploying there.");
        t.goes(SessionState::Working, None).await;
        let (item, runs, _) = t.at().await;
        assert_eq!((item.unwrap().id, runs), (id, 2));
    }

    /// Nor does the dialog of a newer question in the text, which is that one in its very words.
    #[tokio::test]
    async fn an_older_question_stays_when_the_dialog_asks_the_newer_one() {
        for watch in [false, true] {
            let mut t = Story::new().await;
            if watch {
                level(&t.state, "default", "o/shop", Level::Watch, Care::Normal);
            }
            t.told.says("Should I delete the old orders table?");
            t.goes(SessionState::Working, None).await;
            let id = open(&t.state)[0].id;
            t.told
                .says("Two are drawn. Which layout do you want?")
                .dialog("Which layout do you want?");
            let needs = "answer: Which layout do you want? (A / B)";
            t.goes(SessionState::Blocked, Some(needs)).await;
            let now = open(&t.state);
            assert_eq!(now.len(), 2, "{watch}: {now:?}");
            t.told.picks();
            t.told.says("Layout A it is.");
            t.goes(SessionState::Working, None).await;
            let left: Vec<i64> = open(&t.state).iter().map(|i| i.id).collect();
            assert_eq!(left, [id], "{watch}");
        }
    }

    fn stands_in(t: &Story, id: i64) -> bool {
        let i = open(&t.state).into_iter().find(|i| i.id == id).unwrap();
        let (s, p) = (fleet_session(&t.state, "s-safe"), t.told.peek());
        stall::still_at(&s, &p, i.stall, &i.fingerprint, i.place.as_deref())
    }

    #[tokio::test]
    async fn a_dialog_that_shares_words_with_a_question_does_not_take_its_place() {
        let mut t = Story::new().await;
        t.told
            .says("The old cart data is still there. Should I delete the old table?");
        t.goes(SessionState::Working, None).await;
        let id = open(&t.state)[0].id;
        t.told.dialog("Which table layout do you want?");
        let needs = "answer: Which table layout do you want? (A / B)";
        t.goes(SessionState::Blocked, Some(needs)).await;
        let items = open(&t.state);
        assert_eq!(items.len(), 2, "{items:?}");
        for i in &items {
            assert_eq!(stands_in(&t, i.id), i.id != id, "{i:?}");
        }
        t.told.picks();
        t.told.says("Layout A it is.");
        t.goes(SessionState::Working, None).await;
        assert_eq!(t.at().await.0.map(|i| i.id), Some(id));
    }

    #[tokio::test]
    async fn dialogs_one_after_the_other_are_two_whatever_their_words() {
        for (text, second) in [
            (true, "Drop the database?"),
            (true, "Continue?"),
            (false, "Continue?"),
        ] {
            let mut t = Story::new().await;
            if text {
                t.told.says("Do you want me to rename the cart page?");
                t.goes(SessionState::Working, None).await;
            }
            t.told.dialog("Continue?");
            t.goes(SessionState::Blocked, Some("answer: Continue? (A / B)"))
                .await;
            let first = open(&t.state).into_iter().map(|i| i.id).max().unwrap();
            t.told.picks();
            t.told.dialog(second);
            *t.peek.lock().unwrap() = t.told.peek();
            assert!(
                !stands_in(&t, first),
                "{second}: the answer is for the first"
            );
            // The state is the very same where the words are.
            let needs = format!("answer: {second} (A / B)");
            t.goes(SessionState::Blocked, Some(&needs)).await;
            let items = open(&t.state);
            assert_eq!(items.len(), 1 + usize::from(text), "{items:?}");
            assert!(items.iter().all(|i| i.id != first), "{second}: {items:?}");
            let newest = items.iter().map(|i| i.id).max().unwrap();
            assert!(stands_in(&t, newest));
        }
    }

    /// The item becomes the dialog's: its words, its answers, its identity. One item, one push.
    #[tokio::test]
    async fn a_dialog_that_asks_the_listed_question_takes_its_item() {
        let mut t = Story::new().await;
        t.told.says("Two are drawn. Which layout do you want?");
        let mut v = hold_it();
        v.brief.recommend_action = Some("reply".into());
        v.brief.recommend_reply = Some("Region B".into());
        v.brief.recommend_basis = Some("rule".into());
        v.brief.recommend_why = Some("Your rule says B.".into());
        *t.judge.lock().unwrap() = judged(v);
        t.goes(SessionState::Working, None).await;
        let first = open(&t.state).remove(0);
        assert_eq!(first.suggested_answers, ["Region A", "Region B"]);
        t.told.dialog("Which layout do you want?");
        *t.peek.lock().unwrap() = t.told.peek();
        assert!(
            !stands_in(&t, first.id),
            "not until it says what the dialog does"
        );
        t.goes(
            SessionState::Blocked,
            Some("answer: Which layout do you want? (A / B)"),
        )
        .await;
        let (item, runs, pushes) = t.at().await;
        let item = item.unwrap();
        assert_eq!((item.id, runs, pushes), (first.id, 1, 1));
        assert_eq!(item.question.as_deref(), Some("Which layout do you want?"));
        assert_eq!(item.suggested_answers, ["A", "B"]);
        assert_eq!(item.asked.as_ref().unwrap().dialog[0].options.len(), 2);
        assert!(!item.in_text && item.fingerprint != first.fingerprint);
        assert!(stands_in(&t, item.id));
        // What an older view reads suggests nothing that the dialog doesn't have.
        assert!(first.brief.unwrap().recommend_reply.is_some());
        let b = item.brief.unwrap();
        assert_eq!((b.recommend_reply, b.recommend_basis), (None, None));
        assert_eq!(b.recommend_action.as_deref(), Some("none"));
    }

    /// Turned down, or left until it timed out: that is no answer, and the question in the text is
    /// listed again, without another push.
    #[tokio::test]
    async fn a_dialog_nobody_answered_leaves_the_question_open() {
        let turned_down = "The user doesn't want to proceed with this tool use.";
        for (text, failed) in [
            ("The user did not answer the questions.", false),
            (turned_down, true),
        ] {
            for listed in [true, false] {
                let mut t = Story::new().await;
                t.told.says("Two are drawn. Which layout do you want?");
                if listed {
                    t.goes(SessionState::Working, None).await;
                }
                t.told.dialog("Which layout do you want?");
                t.goes(
                    SessionState::Blocked,
                    Some("answer: Which layout do you want? (A / B)"),
                )
                .await;
                t.told.ends(text, failed);
                t.goes(SessionState::Working, None).await;
                t.told.says("Going on with the header meanwhile.");
                t.goes(SessionState::Working, None).await;
                let (item, _, pushes) = t.at().await;
                let item = item.expect("still open");
                assert!(stands_in(&t, item.id) && item.in_text);
                assert_eq!(pushes, 1, "{text} {listed}");
            }
        }
    }

    /// Only what was answered is: a question that was skipped stays open.
    #[tokio::test]
    async fn a_dialog_answered_in_part_closes_only_what_was_answered() {
        const LAYOUT: &str = "Which layout do you want?";
        let both = ["Continue?", LAYOUT];
        // `None`: the result doesn't say which.
        for (given, open_after) in [
            (Some(&both[..1]), true),
            (Some(&both[1..]), false),
            (Some(&both[..]), false),
            (Some(&[][..]), true),
            (None, true),
        ] {
            let mut t = Story::new().await;
            t.told.says("Two are drawn. Which layout do you want?");
            t.goes(SessionState::Working, None).await;
            let id = open(&t.state)[0].id;
            t.told.asks(&both);
            t.goes(SessionState::Blocked, Some("answer: Continue? (A / B)"))
                .await;
            match given {
                Some(g) => t.told.answered(g),
                None => t.told.picks(),
            };
            t.told.says("Going on.");
            t.goes(SessionState::Working, None).await;
            let left = open(&t.state).into_iter().map(|i| i.id).next();
            assert_eq!(left, open_after.then_some(id), "{given:?}");
        }
    }

    /// The dialog right after a text that asks is that text's question, in whatever words: with all
    /// of it answered, the text is no new question. One that is listed already stays.
    #[tokio::test]
    async fn a_text_that_leads_into_an_answered_dialog_is_not_asked_again() {
        const TEXT: &str = "Two layouts are drawn. Which one do you prefer?";
        const DIALOG: &str = "Which layout should I use for the cart?";
        const OLDER: &str = "Should I delete the old orders table?";
        let cases = ["plain", "between", "skipped", "listed", "older"];
        let cases = cases.into_iter().flat_map(|c| [(false, c), (true, c)]);
        at_once(cases, async |(watch, case)| {
            let mut t = Story::new().await;
            if watch {
                level(&t.state, "default", "o/shop", Level::Watch, Care::Normal);
            }
            if case == "older" {
                t.told.says(OLDER);
                t.goes(SessionState::Working, None).await;
            }
            t.told.says(TEXT);
            if case == "listed" {
                t.goes(SessionState::Working, None).await;
            }
            let before = open(&t.state).first().map(|i| i.id);
            if case == "between" {
                t.told.says("I looked at both once more.");
            }
            t.told.asks(&[DIALOG, "Dark or light?"]);
            t.goes(
                SessionState::Blocked,
                Some("answer: Which layout should I use (A / B)"),
            )
            .await;
            let beside = before.is_some() || case == "between";
            assert_eq!(open(&t.state).len(), 1 + usize::from(beside), "{case}");
            match case {
                "skipped" => t.told.answered(&[DIALOG]),
                _ => t.told.answered(&[DIALOG, "Dark or light?"]),
            };
            t.goes(SessionState::Working, None).await;
            t.told.says("Building it.");
            t.goes(SessionState::Working, None).await;
            let left = open(&t.state);
            let stays = case != "plain";
            assert_eq!(left.len(), usize::from(stays), "{watch} {case}: {left:?}");
            if let Some(before) = before {
                assert_eq!(left[0].id, before, "{watch} {case}");
                assert!(stands_in(&t, left[0].id), "and takes an answer");
            }
            if case == "plain" {
                t.told.says("Built and merged.");
                t.is(scheduled()).await;
                assert!(open(&t.state).is_empty(), "{watch}");
            }
        })
        .await;
    }

    /// Only a text that reads as the dialog's own question gives way to it.
    async fn text_beside_a_dialog_at(l: Level) {
        const CART: &str = "Which layout should I use for the cart?";
        const TABLE: &str = "The old cart data is still there. Should I delete the old table?";
        at_once(
            [
                (TABLE, "Which table layout do you want?", true),
                (
                    "Should I delete the table?",
                    "Which table layout do you want?",
                    true,
                ),
                (
                    "PR #12 is up. Should I merge #12?",
                    "Which title should #12 get?",
                    true,
                ),
                (
                    "Should I delete the old table?",
                    "Which old layout should I copy for the new table?",
                    true,
                ),
                ("Which region should I use?", "Dark or light?", true),
                ("Where do you want the backups?", CART, true),
                (
                    "Can I deploy it?",
                    "Which region should I deploy the docs to?",
                    true,
                ),
                ("Which one gets merged?", CART, true),
                ("PR #12 is up. Can I merge it for you?", CART, true),
                ("Two are drawn. Which layout do you want?", CART, true),
                (
                    "Two layouts are drawn. Which one do you prefer?",
                    CART,
                    false,
                ),
                ("What do you think?", CART, false),
                (
                    "Two backups are left. Which one should I use?",
                    "Dark or light?",
                    true,
                ),
                (
                    "Staging is broken. How should I go on?",
                    "Dark or light?",
                    true,
                ),
                (
                    "Should I drop the orders table? Which one do you want?",
                    CART,
                    true,
                ),
            ],
            async |(text, dialog, listed)| {
                let mut t = Story::new().await;
                level(&t.state, "default", "o/shop", l, Care::Normal);
                // Were it let, the assistant would answer: never into the dialog.
                *t.judge.lock().unwrap() =
                    judged(verdict(Verdict::Reply, Confidence::High, Some("Yes.")));
                a(&t.state).owner_replied("s-safe", now_ms() - 1000);
                t.told.says(text).asks(&[dialog]);
                let needs = format!("answer: {dialog} (A / B)");
                t.goes(SessionState::Blocked, Some(&needs)).await;
                let during = open(&t.state);
                assert_eq!(
                    during.len(),
                    1 + usize::from(listed),
                    "{l:?} {text}: {during:?}"
                );
                // The dialog is what waits for the owner first, and the only one to answer now.
                assert!(!during[0].in_text && stands_in(&t, during[0].id));
                for i in &during[1..] {
                    assert!(
                        i.in_text && !stands_in(&t, i.id),
                        "refused while it is open"
                    );
                }
                let runs = t.fake.judges().len();
                t.goes(SessionState::Blocked, Some(&needs)).await;
                assert_eq!(
                    (open(&t.state).len(), t.fake.judges().len()),
                    (during.len(), runs)
                );
                t.told.answered(&[dialog]).says("Going on.");
                t.goes(SessionState::Working, None).await;
                let after: Vec<i64> = open(&t.state).iter().map(|i| i.id).collect();
                let text_item: Vec<i64> = during[1..].iter().map(|i| i.id).collect();
                assert_eq!(after, text_item, "{l:?} {text}");
                if let Some(id) = after.first() {
                    assert!(stands_in(&t, *id), "and takes its own answer");
                }
                assert!(t.fake.replies().is_empty());
            },
        )
        .await;
    }

    #[tokio::test]
    async fn a_text_that_asks_something_else_is_listed_beside_the_dialog_after_it_at_watch() {
        text_beside_a_dialog_at(Level::Watch).await;
    }

    #[tokio::test]
    async fn a_text_that_asks_something_else_is_listed_beside_the_dialog_after_it_at_safe() {
        text_beside_a_dialog_at(Level::Safe).await;
    }

    #[tokio::test]
    async fn a_text_that_asks_something_else_is_listed_beside_the_dialog_after_it_at_autopilot() {
        text_beside_a_dialog_at(Level::Autopilot).await;
    }

    /// One look that lists both tells the owner's phone once, now and when the dialog is over.
    #[tokio::test]
    async fn a_text_and_the_dialog_after_it_are_one_push() {
        for l in [Level::Safe, Level::Autopilot] {
            let mut t = Story::new().await;
            level(&t.state, "default", "o/shop", l, Care::Normal);
            t.told
                .says("Which region should I use?")
                .asks(&["Dark or light?"]);
            let needs = Some("answer: Dark or light? (A / B)");
            t.goes(SessionState::Blocked, needs).await;
            assert_eq!((open(&t.state).len(), t.pushes().await), (2, 1), "{l:?}");
            t.told.answered(&["Dark or light?"]).says("Going on.");
            t.goes(SessionState::Working, None).await;
            assert_eq!((open(&t.state).len(), t.pushes().await), (1, 1), "{l:?}");
        }
    }

    /// Not when that dialog was answered while the text was read: what is still open is news.
    #[tokio::test]
    async fn a_text_pushes_by_itself_once_its_dialog_was_answered() {
        for answered in [false, true] {
            let (dir, fcm) = (tempfile::tempdir().unwrap(), fake_fcm().await);
            let (state, mut sup) = pushing_fleet_with(dir.path(), &fcm, on(), &[SAFE], |s| {
                s.push.min_interval = Duration::ZERO;
            })
            .await;
            let mut told = Told::default();
            told.says("Which region should I use?")
                .asks(&["Dark or light?"]);
            let (peek, a2, runs) = (told.peek(), a(&state).clone(), AtomicUsize::new(0));
            let f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => CommandResult {
                    ok: true,
                    peek: Some(peek.clone()),
                    ..CommandResult::default()
                },
                Command::Judge { .. } => {
                    if runs.fetch_add(1, Ordering::SeqCst) == 1 && answered {
                        // The text is read, and the owner answers the dialog from their phone.
                        let st = a2.store();
                        let dialog = st.open_items_for_session("s-safe").unwrap().remove(0);
                        assert!(!dialog.in_text);
                        st.resolve_open(dialog.id, Resolution::Dismissed, now_ms())
                            .unwrap();
                    }
                    judged(hold_it())
                }
                _ => ok(),
            });
            let needs = Some("answer: Dark or light? (A / B)");
            let s = session("s-safe", "default", "o/shop", SessionState::Blocked, needs);
            report(&state, "m1", ALL, vec![profile("default", true)], vec![s]);
            run(&mut sup, &state).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(f.judges().len(), 2);
            assert_eq!(open(&state).len(), 2 - usize::from(answered));
            let sent = fcm.events();
            let pushes = sent.iter().filter(|e| e.0 != "finished").count();
            assert_eq!(pushes, 1 + usize::from(answered), "{sent:?}");
        }
    }

    /// Not even long after the owner wrote does the assistant answer a text beside an open dialog.
    #[tokio::test]
    async fn nothing_is_sent_for_a_text_beside_an_open_dialog() {
        let mut t = Story::new().await;
        level(
            &t.state,
            "default",
            "o/shop",
            Level::Autopilot,
            Care::Relaxed,
        );
        *t.judge.lock().unwrap() = judged(hold_it());
        t.told
            .says("Should I backfill the old rows?")
            .asks(&["Dark or light?"]);
        let judge = t.judge.clone();
        let needs = Some("answer: Dark or light? (A / B)");
        // The dialog's own read holds it, the text's would answer.
        t.goes(SessionState::Blocked, needs).await;
        let text = open(&t.state).into_iter().find(|i| i.in_text).unwrap();
        a(&t.state).store().forget_seen(&text.fingerprint).unwrap();
        *judge.lock().unwrap() = judged(verdict(Verdict::Reply, Confidence::High, Some("Yes.")));
        t.sup = Supervisor::new(a(&t.state).clone());
        t.goes(SessionState::Blocked, needs).await;
        assert!(t.fake.replies().is_empty(), "{:?}", t.fake.replies());
        assert_eq!(open(&t.state).len(), 2);
        let text = open(&t.state).into_iter().find(|i| i.in_text).unwrap();
        assert!(text.reason.contains("a dialog is open there"), "{text:?}");
    }

    /// A dialog that fleet state does not show yet, open before the look or since it, gets no
    /// answer that is meant for a question in the text.
    #[tokio::test]
    async fn a_buried_asks_answer_never_reaches_a_dialog_that_just_opened() {
        for since in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let cfg = AssistantCfg {
                buried_scan_every: Duration::ZERO,
                ..on()
            };
            let state = fleet_in(d.path(), cfg);
            level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
            let working = session("s1", "default", "o/shop", SessionState::Working, None);
            report_default(&state, vec![working]);
            let mut told = Told::default();
            told.says("Should I backfill the old rows?");
            let before = told.peek();
            told.asks(&["Dark or light?"]);
            let open_now = told.peek();
            let peek = Arc::new(Mutex::new(if since { before } else { open_now.clone() }));
            let f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => CommandResult {
                    ok: true,
                    peek: Some(peek.lock().unwrap().clone()),
                    ..CommandResult::default()
                },
                Command::Judge { .. } => {
                    *peek.lock().unwrap() = open_now.clone();
                    judged(JudgeVerdict {
                        stall: StallKind::BuriedAsk,
                        ..verdict(Verdict::Reply, Confidence::High, Some("Yes."))
                    })
                }
                _ => ok(),
            });
            let mut sup = Supervisor::new(a(&state).clone());
            for _ in 0..4 {
                run(&mut sup, &state).await;
            }
            assert!(f.replies().is_empty(), "{since}: {:?}", f.replies());
            let items = open(&state);
            assert_eq!(items.len(), 1, "{since}: {items:?}");
            assert!(items[0].in_text && items[0].reason.contains("a dialog is open there"));
            assert_eq!(f.judges().len(), 1 + usize::from(since), "{since}");
        }
    }

    /// The owner just answered from a card: what the session asks next is read, listed and pushed
    /// at once, and nothing goes into the session by itself, whatever would have been sent.
    #[tokio::test]
    async fn right_after_an_answer_from_a_card_all_is_held_and_nothing_is_sent() {
        for (l, v) in [
            (Level::Safe, cited()),
            (
                Level::Autopilot,
                verdict(Verdict::Reply, Confidence::High, Some("Region B")),
            ),
            // One that lacks something, which the session would be asked for first.
            (Level::Safe, owes()),
            (Level::Autopilot, owes()),
        ] {
            for quiet in [false, true] {
                let fcm = fake_fcm().await;
                let mut t = Asking::at(l, |s, d| s.push = fcm.cfg(d));
                register_phone(&t.state.auth);
                t.desk.lock().unwrap().verdict = v.clone();
                if quiet {
                    a(&t.state).owner_replied("s1", now_ms() - 1000);
                }
                t.run().await;
                assert_eq!(t.fake.judges().len(), 1, "{l:?} {quiet}");
                let items = open(&t.state);
                assert_eq!(items.len(), 1, "{l:?} {quiet}");
                assert_eq!(t.fake.replies().len(), usize::from(!quiet), "{l:?}");
                if quiet {
                    let i = &items[0];
                    assert_eq!((i.kind, i.level), (ItemKind::Held, l));
                    fcm.wait_for(1).await;
                    if v.verdict == Verdict::Reply {
                        assert!(
                            i.reason.starts_with("you just answered there"),
                            "{}",
                            i.reason
                        );
                    }
                    t.run().await;
                    assert!(t.fake.replies().is_empty());
                }
            }
        }
    }

    /// An answer in a dialog is not the owner writing there: what is asked next is listed at once.
    #[tokio::test]
    async fn the_dialog_after_an_answered_one_is_listed_at_once() {
        let mut t = Story::new_with(AssistantCfg {
            // Longer ago than any row of the transcript.
            owner_quiet: Duration::from_secs(3650 * 24 * 3600),
            ..on()
        })
        .await;
        t.told.dialog("Continue?");
        t.goes(SessionState::Blocked, Some("answer: Continue? (A / B)"))
            .await;
        let first = t.at().await.0.unwrap().id;
        t.told.picks();
        t.told.dialog("Drop the database?");
        t.goes(
            SessionState::Blocked,
            Some("answer: Drop the database? (A / B)"),
        )
        .await;
        assert_ne!(t.at().await.0.expect("listed").id, first);
    }

    /// Nobody can say whether it still stands: it stays, and says that it was not read.
    #[tokio::test]
    async fn an_open_question_never_vanishes_unread() {
        let silent = JudgeVerdict {
            owner_question: None,
            ..verdict(Verdict::Leave, Confidence::High, None)
        };
        for (read, runs, failures) in [
            (Some(CommandResult::default()), 2, 2),
            (Some(judged(silent)), 2, 2),
            // Its agent is too old to say: not asked at all.
            (None, 0, 0),
        ] {
            let mut t = Story::new().await;
            t.told.says("Which layout do you want?");
            t.goes(SessionState::Working, None).await;
            let first = open(&t.state).remove(0);
            t.told.says("All is built. Next check in an hour.");
            match &read {
                Some(r) => *t.judge.lock().unwrap() = r.clone(),
                None => t.caps = &[capability::PEEK, capability::REPLY, capability::JUDGE],
            }
            t.is(scheduled()).await;
            let (item, all, pushes) = t.at().await;
            let item = item.expect("kept");
            assert_eq!((item.id, all, pushes), (first.id, 1 + runs, 1));
            let unread = item.unread.clone().expect("marked");
            assert!(unread.last && unread.failures == failures, "{unread:?}");
            assert_eq!((&item.reason, &item.brief), (&first.reason, &first.brief));
            assert!(stands_in(&t, item.id), "and takes an answer");
            // Read after all, at the next ending.
            t.caps = ALL;
            *t.judge.lock().unwrap() = judged(hold_it());
            t.goes(SessionState::Working, None).await;
            t.told.says("Checked: fine.");
            t.is(scheduled()).await;
            assert_eq!(open(&t.state).remove(0).unread, None);
        }
    }

    /// At `watch` nothing is read: only what is certain closes a listed question.
    #[tokio::test]
    async fn at_watch_a_question_stays_until_a_certain_sign() {
        for sign in ["none", "wrote", "newer", "dialog", "dialog, long ago"] {
            let mut t = Story::new().await;
            level(&t.state, "default", "o/shop", Level::Watch, Care::Normal);
            t.told.says("Which layout do you want?");
            t.goes(SessionState::Working, None).await;
            let id = open(&t.state)[0].id;
            for ends in [scheduled(), done("s-safe", "o/shop")] {
                t.told.says("Built the header.");
                t.is(ends).await;
                assert_eq!(open(&t.state).first().map(|i| i.id), Some(id), "{sign}");
                assert!(stands_in(&t, id));
                t.goes(SessionState::Working, None).await;
            }
            match sign {
                "wrote" => {
                    t.told
                        .row("human", serde_json::json!([{"type": "text", "text": "A"}]));
                }
                "newer" => {
                    t.told.says("Should I delete the old table?");
                }
                "dialog" => {
                    t.told.dialog("Which layout do you want?").picks();
                }
                "dialog, long ago" => {
                    t.told.later = true;
                    t.told.dialog("Which layout do you want?").picks();
                    for n in 0..MAX_SAID {
                        t.told.says(&format!("Step {n} is done."));
                    }
                }
                _ => {}
            }
            t.told.says("Built the footer.");
            t.is(scheduled()).await;
            assert_eq!(
                open(&t.state).iter().any(|i| i.id == id),
                sign == "none",
                "{sign}"
            );
            assert!(t.fake.judges().is_empty());
        }
    }

    /// After three endings at which it stood: once an hour, and only after a new one.
    #[tokio::test]
    async fn a_question_that_stood_three_times_is_read_again_after_an_hour() {
        let mut t = Story::new().await;
        t.told.says("Which layout do you want?");
        t.goes(SessionState::Working, None).await;
        let item = open(&t.state).remove(0);
        for n in 0..5 {
            t.told.says(&format!("Check {n}: fine."));
            t.is(scheduled()).await;
            t.goes(SessionState::Working, None).await;
        }
        assert_eq!(t.fake.judges().len(), 1 + 3);
        let hour_ago = now_ms() - 61 * 60_000;
        let last = format!("stands:{}#last", item.fingerprint);
        let st = a(&t.state).store();
        st.mark_seen(&last, hour_ago).unwrap();
        // The third ending again: known already.
        t.told.rows.truncate(4);
        t.is(scheduled()).await;
        assert_eq!(t.fake.judges().len(), 4);
        t.goes(SessionState::Working, None).await;
        t.settled();
        t.told.says("Went with A and merged it.");
        t.is(scheduled()).await;
        assert_eq!(t.fake.judges().len(), 5);
        assert!(open(&t.state).is_empty(), "settled after all");
    }

    /// Its machine's pooltime is upgraded while a question is open: the same one, told once.
    #[tokio::test]
    async fn an_agents_upgrade_gives_an_open_question_no_second_push() {
        for state in [SessionState::Working, SessionState::Done] {
            let mut t = Story::new().await;
            t.told.says("Cart done.").says("Which layout do you want?");
            t.older = true;
            t.goes(state, None).await;
            let id = open(&t.state)[0].id;
            t.older = false;
            *t.peek.lock().unwrap() = t.told.peek();
            assert!(stands_in(&t, id), "before it is looked at, too");
            t.sup = Supervisor::new(a(&t.state).clone());
            t.goes(state, None).await;
            let (item, runs, pushes) = t.at().await;
            assert_eq!((item.unwrap().id, runs, pushes), (id, 1, 1), "{state:?}");
        }
    }

    /// Without times, the same whole message once more is a new question: the item closes.
    #[tokio::test]
    async fn an_older_agents_second_same_message_is_a_new_item() {
        let mut t = Story::new().await;
        t.older = true;
        t.told.says("Can I merge it for you?");
        t.goes(SessionState::Done, None).await;
        let id = open(&t.state)[0].id;
        t.goes(SessionState::Working, None).await;
        t.told.says("Can I merge it for you?");
        *t.peek.lock().unwrap() = t.told.peek();
        t.goes(SessionState::Done, None).await;
        assert_ne!(t.at().await.0.unwrap().id, id);
    }

    /// A dialog's item from before dialogs were known by their call: the same item where it was
    /// open then, another where it opened since.
    #[tokio::test]
    async fn a_dialog_filed_by_an_older_server_keeps_its_item() {
        for since in [false, true] {
            let mut t = Story::new().await;
            t.told.dialog("Continue?");
            let needs = "answer: Continue? (A / B)";
            let info = session(
                "s-safe",
                "default",
                "o/shop",
                SessionState::Blocked,
                Some(needs),
            );
            let (s, p) = (
                FleetSession {
                    info,
                    ..fleet_session(&t.state, "s-safe")
                },
                t.told.peek(),
            );
            let st = a(&t.state).store();
            let opened = p.question.as_ref().unwrap().at.unwrap();
            let old = Item {
                fingerprint: stall::fingerprint(&s, &p),
                created_at: if since { opened - 1 } else { opened + 1 },
                kind: ItemKind::Held,
                stall: StallKind::Question,
                place: None,
                session_id: "s-safe".into(),
                level: Level::Safe,
                question: Some("Continue?".into()),
                resolved_at: None,
                resolution: None,
                outcome: None,
                ..matched_item("default", "o/shop", Outcome::Kept)
            };
            let id = st.insert_item(&old).unwrap();
            st.mark_seen(&old.fingerprint, 1).unwrap();
            t.goes(SessionState::Blocked, Some(needs)).await;
            let now = t.at().await.0.unwrap();
            assert_eq!(now.id == id, !since);
            assert!(stands_in(&t, now.id));
            assert_eq!(t.fake.judges().len(), usize::from(since));
        }
    }

    /// Refused by its machine because another dialog is open there: not sent, not held as if it
    /// had been, and what is open now is looked at.
    #[tokio::test]
    async fn a_reply_refused_for_another_dialog_is_dropped() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Relaxed);
        report_default(
            &state,
            vec![blocked(
                "s1",
                "default",
                "o/shop",
                "answer: Which region? (A / B)",
            )],
        );
        let mut told = Told::default();
        told.dialog("Which region?");
        let peek = told.peek();
        let tries = Arc::new(AtomicUsize::new(0));
        let r = tries.clone();
        let f = fake(&state, "m1", move |c| match c {
            Command::Peek { .. } => CommandResult {
                ok: true,
                peek: Some(peek.clone()),
                ..CommandResult::default()
            },
            Command::Judge { .. } => {
                judged(verdict(Verdict::Reply, Confidence::High, Some("Region B")))
            }
            Command::Reply { dialog, .. } => {
                assert_eq!(dialog.as_deref(), Some("q1"));
                match r.fetch_add(1, Ordering::SeqCst) {
                    0 => CommandResult::err(MOVED_ON),
                    _ => ok(),
                }
            }
            _ => ok(),
        });
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.replies().len(), 1);
        assert!(open(&state).is_empty(), "{:?}", open(&state));
        run(&mut sup, &state).await;
        assert_eq!(f.replies().len(), 2, "looked at again");
        assert_eq!(open(&state)[0].kind, ItemKind::Handled);
    }

    #[test]
    fn a_dialog_is_kept_within_bounds_and_no_answer_is_cut() {
        let option = |label: String| pooltime_plugin::QuestionOption {
            label,
            description: Some("d".repeat(5000)),
            preview: None,
        };
        let q = |label: usize, n: usize| pooltime_plugin::Question {
            question: "q".repeat(9000),
            header: Some("h".repeat(9000)),
            multi_select: false,
            options: vec![option("/Users/me/x ".repeat(label)); n],
        };
        let s = FleetSession {
            machine: "m1".into(),
            info: blocked("s1", "default", "o/shop", "answer: q"),
            offline_since: None,
            placement: None,
        };
        let open = |questions| Peek {
            question: Some(pooltime_plugin::OpenQuestion {
                questions,
                ..Default::default()
            }),
            ..the_peek(&["Two."])
        };
        let kind = StallKind::Question;
        let huge = open(vec![q(400, 40); 30]);
        let asked = asked_of(&s, &huge, kind).unwrap();
        assert_eq!((asked.dialog.len(), asked.more), (8, 22));
        let one = &asked.dialog[0];
        assert_eq!((one.options.len(), one.more), (8, 32));
        assert!(one.question.len() < 2100 && one.header.as_ref().unwrap().len() < 2100);
        assert!(one.options[0].cut && one.options[0].label.len() < 2100);
        let list = serde_json::to_string(&asked.shortened()).unwrap();
        assert!(list.len() < 25_000, "{}", list.len());
        assert!(dialog_parts(&huge, kind).is_empty());
        assert!(shown_question(&s, &huge, kind).unwrap().len() < 2100);
        // Whole, or not offered at all.
        assert!(dialog_answers(&open(vec![q(20, 2)]), kind).is_empty());
        let fits = open(vec![q(10, 2)]);
        let asked = asked_of(&s, &fits, kind).unwrap();
        let label = &asked.dialog[0].options[0];
        assert_eq!(
            (label.label.as_str(), label.cut),
            ("/Users/me/x ".repeat(10).as_str(), false)
        );
        assert_eq!(dialog_answers(&fits, kind).len(), 2);
    }

    const TABLE: &str = "The old cart data is still there. Should I delete the old table?";
    const TOLD: &str = "Who is told about the release?";

    impl Story {
        fn typed(&mut self, text: &str) {
            let words = serde_json::json!([{"type": "text", "text": text}]);
            self.told.row("human", words);
        }

        /// The owner answers `item` from a view: with a message, or (`None`) through its dialog.
        fn answers(&mut self, item: &Item, text: Option<&str>) {
            let (a, at) = (a(&self.state).clone(), now_ms());
            a.owner_answered(&item.session_id, at, &item.fingerprint);
            let (sid, fp) = (&item.session_id, &item.fingerprint);
            let st = a.store();
            st.note_answer(sid, fp, text.unwrap_or_default(), at)
                .unwrap();
            st.mark_seen(fp, at).unwrap();
            st.resolve(item.id, Resolution::Answered, at).unwrap();
            match text {
                Some(text) => self.typed(text),
                None => drop(self.told.picks()),
            }
        }

        fn ids(&self) -> Vec<i64> {
            let mut ids: Vec<i64> = open(&self.state).iter().map(|i| i.id).collect();
            ids.sort();
            ids
        }

        /// Its first question, which it was asked about, one in its text since, and a dialog about
        /// something else.
        async fn three() -> (Story, [Item; 3]) {
            let mut t = Story::new_with(AssistantCfg {
                owner_quiet: Duration::ZERO,
                ..on()
            })
            .await;
            t.told.live = true;
            let mut owes = hold_it();
            owes.missing = vec![Missing::Picture];
            *t.judge.lock().unwrap() = judged(owes);
            t.told.says("Two are drawn. Which layout do you want?");
            t.goes(SessionState::Blocked, Some("Which layout do you want?"))
                .await;
            let first = open(&t.state).remove(0);
            assert_eq!(first.ask.as_ref().unwrap().state, AskState::Waiting);
            *t.judge.lock().unwrap() = judged(hold_it());
            t.typed(&ask::message(&[Missing::Picture]).unwrap());
            t.told.says(TABLE).dialog(TOLD);
            let needs = format!("answer: {TOLD} (A / B)");
            t.goes(SessionState::Blocked, Some(&needs)).await;
            let is = open(&t.state);
            assert_eq!(is.len(), 3, "{is:?}");
            let dialog = stall::dialog_of("s-safe", "q1");
            let of = |f: &dyn Fn(&Item) -> bool| is.iter().find(|i| f(i)).unwrap().clone();
            let first = of(&|i| i.id == first.id);
            let table = of(&|i| i.id != first.id && i.fingerprint != dialog);
            let told = of(&|i| i.fingerprint == dialog);
            (t, [first, table, told])
        }
    }

    /// An answer from a view, in the dialog or as a message, closes its own item only: at work, when
    /// the session stops on other words, and after a restart.
    #[tokio::test]
    async fn an_answer_from_a_view_leaves_the_other_questions_when_the_session_stops() {
        for restarts in [false, true] {
            let (mut t, [first, table, told]) = Story::three().await;
            t.answers(&told, None);
            t.goes(SessionState::Working, None).await;
            assert_eq!(t.ids(), [first.id, table.id], "at work");
            t.goes(SessionState::Done, None).await;
            assert_eq!(t.ids(), [first.id, table.id], "stopped on the table");
            t.goes(SessionState::Working, None).await;
            t.told.says("All of them are told.");
            t.goes(SessionState::Done, None).await;
            assert_eq!(t.ids(), [first.id, table.id], "stopped");
            t.answers(&table, Some("Yes, delete it."));
            if restarts {
                a(&t.state).retain_sessions(&BTreeSet::new());
            }
            t.goes(SessionState::Working, None).await;
            assert_eq!(t.ids(), [first.id], "at work on the table");
            t.told.says("Deleted.");
            t.goes(SessionState::Working, None).await;
            assert_eq!(t.ids(), [first.id]);
            t.goes(SessionState::Done, None).await;
            assert_eq!(t.ids(), [first.id], "stopped after the table");
            // Nor for good: the judge finds it settled at a later stop.
            t.settled();
            t.goes(SessionState::Working, None).await;
            t.told.says("I went with layout A.");
            t.goes(SessionState::Done, None).await;
            assert_eq!(t.ids(), [0; 0], "settled");
        }
    }

    /// Another session's `fleet_answer` with `words` to the question `q` of the dialog `q1` that
    /// `s-safe` has open: whether that took it.
    async fn passed_on(state: &Arc<FleetState>, q: &str, words: &str) -> bool {
        use crate::fleet::server::auth::{CodeTrust, JoinCode, Role, JOIN_TTL};
        use tower::ServiceExt;
        let url = "https://fleet.example";
        let code =
            (state.auth).create_join_code(Role::Machine, "m1", JOIN_TTL, url, CodeTrust::System);
        let code = JoinCode::decode(&code.unwrap()).unwrap().code;
        let token = state.auth.redeem(&code).unwrap().0;
        let args = serde_json::json!({"session": "s-safe", "dialog": "q1",
            "answers": [{"question": q, "words": words}]});
        let msg = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "fleet_answer", "arguments": args}});
        let req = axum::http::Request::post("/fleet/v1/fleet-mcp/default")
            .header("authorization", format!("Bearer {token}"))
            .body(axum::body::Body::from(msg.to_string()));
        let app = crate::fleet::server::router(state.clone());
        let resp = app.oneshot(req.unwrap()).await.unwrap();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await;
        let v: serde_json::Value = serde_json::from_slice(&body.unwrap()).unwrap();
        v["result"]["isError"] == false
    }

    const PASSES_ON: &[&str] = &[
        capability::PEEK,
        capability::REPLY,
        capability::JUDGE,
        capability::JUDGE_FACTS,
        capability::JUDGE_DIALOG,
        capability::DIALOG_ANSWERS,
    ];

    /// An answer that another session passes on closes its own item only, as the owner's, just as one
    /// from a view.
    #[tokio::test]
    async fn an_answer_passed_on_leaves_the_sessions_other_questions() {
        let (mut t, [first, table, told]) = Story::three().await;
        t.caps = PASSES_ON;
        let needs = format!("answer: {TOLD} (A / B)");
        t.goes(SessionState::Blocked, Some(&needs)).await;
        assert_eq!(t.ids().len(), 3);
        assert!(passed_on(&t.state, TOLD, "Yes.").await);
        assert_eq!(t.ids(), [first.id, table.id], "at once");
        t.told.answered(&[TOLD]);
        t.goes(SessionState::Working, None).await;
        assert_eq!(t.ids(), [first.id, table.id], "at work");
        t.told.says("All of them are told.");
        t.goes(SessionState::Done, None).await;
        assert_eq!(t.ids(), [first.id, table.id], "stopped");
        let closed = a(&t.state).store().item(told.id).unwrap().unwrap();
        assert_eq!(closed.resolution, Some(Resolution::Answered));
        assert_eq!(closed.owner_text.as_deref(), Some("Yes."));
        assert_eq!(closed.answered, None, "not in the session itself");
    }

    /// `s-lead` on machine `m2`, with a live board that has this wait of another session.
    fn lead_has(state: &FleetState, cover: crate::fleet::proto::Cover) {
        let mut lead = session("s-lead", "default", "o/lead", SessionState::Working, None);
        lead.board = Some(crate::fleet::proto::SessionBoard {
            live: true,
            covers: vec![cover],
            ..Default::default()
        });
        report(state, "m2", &[], vec![profile("default", true)], vec![lead]);
    }

    /// What another session has on its board is not held here too, and comes back when that lets go.
    #[tokio::test]
    async fn a_question_on_another_sessions_board_is_not_the_assistants() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let s1 = blocked("s1", "default", "o/shop", "Which region?");
        report_default(&state, vec![s1]);
        let f = fake(&state, "m1", answers(REGION, judged(hold_it())));
        let mut sup = Supervisor::new(a(&state).clone());
        let has = |line: &str| {
            let cover = crate::fleet::proto::Cover {
                session: "s1".into(),
                needs: Some(line.into()),
                ..Default::default()
            };
            lead_has(&state, cover);
        };
        let needs = || {
            let snap = state.snapshot();
            a(&state).machine_summary("m1", &snap).needs_you["default"]
        };
        run(&mut sup, &state).await;
        assert_eq!((open(&state).len(), needs()), (1, 1));
        has("Which region?");
        run(&mut sup, &state).await;
        assert_eq!((open(&state).len(), needs()), (0, 0));
        let looks = f.judges().len();
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), looks, "not looked at there");
        has("Another one?");
        run(&mut sup, &state).await;
        assert_eq!((open(&state).len(), needs()), (1, 1));
    }

    /// What was held where replies are sent is not held again: its question gets the push that every
    /// session's does, though the held item's own was on its way.
    #[tokio::test]
    async fn a_question_held_at_safe_is_pushed_once_its_board_lets_go() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Safe, Care::Normal);
        let s1 = blocked("s1", "default", "o/shop", "Which region?");
        report_default(&state, vec![s1]);
        let _f = fake(&state, "m1", answers(REGION, judged(hold_it())));
        let mut sup = Supervisor::new(a(&state).clone());
        let has = |line: &str| {
            let cover = crate::fleet::proto::Cover {
                session: "s1".into(),
                needs: Some(line.into()),
                ..Default::default()
            };
            lead_has(&state, cover);
        };
        run(&mut sup, &state).await;
        assert_eq!(open(&state).len(), 1);
        assert_eq!(a(&state).push_claim("s1"), Some(Claim::Held));
        has("Which region?");
        run(&mut sup, &state).await;
        assert!(open(&state).is_empty());
        tokio::time::sleep(Duration::from_millis(5)).await;
        let clear = now_ms();
        tokio::time::sleep(Duration::from_millis(5)).await;
        has("Another one?");
        // The push path sees it come back, then the assistant does.
        let taken = now_ms();
        run(&mut sup, &state).await;
        let fate = a(&state).stash_fate("s1", taken, clear, Duration::ZERO);
        assert_eq!(fate, Fate::Deliver);
    }

    /// The assistant may still answer it itself when it comes back.
    #[tokio::test]
    async fn a_question_on_another_sessions_board_is_claimed_only_once_it_comes_back() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Safe, Care::Normal);
        let s1 = blocked("s1", "default", "o/shop", "Which region?");
        report_default(&state, vec![s1]);
        let _f = fake(&state, "m1", answers(REGION, judged(hold_it())));
        let mut sup = Supervisor::new(a(&state).clone());
        for (line, claimed) in [("Which region?", false), ("Another one?", true)] {
            let cover = crate::fleet::proto::Cover {
                session: "s1".into(),
                needs: Some(line.into()),
                ..Default::default()
            };
            lead_has(&state, cover);
            sup.tick(&state).await;
            assert_eq!(a(&state).push_claim("s1").is_some(), claimed, "{line}");
        }
    }

    /// The board may get it while the judge reads it.
    #[tokio::test]
    async fn a_question_that_gets_on_a_board_meanwhile_is_not_filed() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let s1 = blocked("s1", "default", "o/shop", "Which region?");
        report_default(&state, vec![s1]);
        let st = state.clone();
        let f = fake(&state, "m1", move |c| {
            if matches!(c, Command::Judge { .. }) {
                let cover = crate::fleet::proto::Cover {
                    session: "s1".into(),
                    needs: Some("Which region?".into()),
                    ..Default::default()
                };
                lead_has(&st, cover);
            }
            answers(REGION, judged(hold_it()))(c)
        });
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!((f.judges().len(), open(&state).len()), (1, 0));
    }

    /// Only the dialog that the board has: the questions in its text are others.
    #[tokio::test]
    async fn a_covered_dialog_leaves_the_questions_in_the_text() {
        let (mut t, [first, table, _]) = Story::three().await;
        let cover = crate::fleet::proto::Cover {
            session: "s-safe".into(),
            dialog: Some("q1".into()),
            ..Default::default()
        };
        lead_has(&t.state, cover);
        for _ in 0..2 {
            let needs = format!("answer: {TOLD} (A / B)");
            t.is(SessionInfo {
                dialog: Some("q1".into()),
                ..blocked("s-safe", "default", "o/shop", &needs)
            })
            .await;
            assert_eq!(t.ids(), [first.id, table.id]);
        }
    }

    #[tokio::test]
    async fn a_session_at_off_takes_an_answer_passed_on() {
        const Q: &str = "Which layout do you want?";
        let mut t = Story::new().await;
        t.caps = PASSES_ON;
        level(&t.state, "default", "o/shop", Level::Off, Care::Normal);
        t.told.dialog(Q);
        t.goes(SessionState::Blocked, Some("answer: ...")).await;
        assert!(open(&t.state).is_empty());
        assert!(passed_on(&t.state, Q, "Yes.").await);
    }

    /// Such a question takes the owner's answer more easily, and none of the assistant's.
    #[tokio::test]
    async fn the_assistant_never_answers_a_question_left_by_an_answer_to_another() {
        let (mut t, [first, table, told]) = Story::three().await;
        level(
            &t.state,
            "default",
            "o/shop",
            Level::Autopilot,
            Care::Normal,
        );
        let sure = verdict(Verdict::Reply, Confidence::High, Some("Use region B."));
        *t.judge.lock().unwrap() = judged(JudgeVerdict {
            earlier_stands: Some(true),
            ..sure
        });
        t.answers(&told, None);
        t.told.says("All of them are told.");
        t.goes(SessionState::Done, None).await;
        t.answers(&table, Some("Yes, delete it."));
        t.told.says("Deleted.");
        t.goes(SessionState::Working, None).await;
        t.goes(SessionState::Done, None).await;
        t.is(scheduled()).await;
        assert_eq!(t.ids(), [first.id]);
        let (s, p) = (fleet_session(&t.state, "s-safe"), t.told.peek());
        let mut p = p;
        let said = p.owner_said.as_mut().unwrap();
        said.lines = grounds::salted(&said.lines, &a(&t.state).salt);
        let left = open(&t.state).remove(0);
        assert!(only_others_since(a(&t.state), &s, &p, &left).await);
        assert_eq!(t.fake.replies().len(), 1, "only what it asked for at first");
    }

    /// Its own reply is noted with the item it is for, unless the machine refused it.
    #[tokio::test]
    async fn the_assistants_reply_is_noted_with_its_item() {
        for (takes, noted) in [
            (ok(), true),
            (CommandResult::err("no"), false),
            (CommandResult::err(crate::fleet::proto::MOVED_ON), false),
        ] {
            let mut t = Asking::new(Level::Autopilot);
            {
                let mut k = t.desk.lock().unwrap();
                k.verdict = verdict(Verdict::Reply, Confidence::High, Some("Use region B."));
                k.takes = takes;
            }
            t.run().await;
            assert!(!t.fake.replies().is_empty());
            let st = a(&t.state).store();
            let sent = st.answers_sent("s1").unwrap();
            assert_eq!(sent.len(), usize::from(noted), "{sent:?}");
            let lines = grounds::salted(&grounds::line_keys("Use region B."), "x");
            let shown = st.answer_shown("s1", now_ms(), (&lines, "x"), 0).unwrap();
            assert_eq!(shown, sent.first().map(|(item, _)| item.clone()));
        }
    }

    /// A look while the transcript alone has that dialog leaves the older question too.
    #[tokio::test]
    async fn an_older_question_stays_while_only_the_transcript_has_the_dialog() {
        let mut t = Story::new().await;
        t.told.says("Should I delete the old orders table?");
        t.goes(SessionState::Working, None).await;
        let id = open(&t.state)[0].id;
        t.told.says("Two are drawn. Which layout do you want?");
        let read =
            serde_json::json!([{"type": "tool_use", "id": "r1", "name": "Read", "input": {}}]);
        t.told.row("assistant", read);
        t.told.dialog("Which layout do you want?");
        t.goes(SessionState::Working, None).await;
        assert_eq!(t.ids(), [id]);
        let needs = "answer: Which layout do you want? (A / B)";
        t.goes(SessionState::Blocked, Some(needs)).await;
        assert_eq!(open(&t.state).len(), 2);
        t.told.picks();
        t.told.says("Layout A it is.");
        t.goes(SessionState::Working, None).await;
        assert_eq!(t.ids(), [id]);
    }

    /// The same question said before is that dialog's too.
    #[tokio::test]
    async fn a_question_asked_twice_is_one_with_its_dialog() {
        let mut t = Story::new().await;
        t.told.says("Which layout do you want?");
        t.goes(SessionState::Working, None).await;
        assert_eq!(open(&t.state).len(), 1);
        t.told.says("Two are drawn. Which layout do you want?");
        t.told.dialog("Which layout do you want?");
        let needs = "answer: Which layout do you want? (A / B)";
        t.goes(SessionState::Blocked, Some(needs)).await;
        assert_eq!(open(&t.state).len(), 1);
        t.told.picks();
        t.told.says("Layout A it is.");
        t.goes(SessionState::Working, None).await;
        assert_eq!(open(&t.state).len(), 0);
    }

    /// An answer sent with a picture is no word that they typed there.
    #[tokio::test]
    async fn an_answer_with_a_picture_closes_only_its_own() {
        let (mut t, [first, table, told]) = Story::three().await;
        let sent = "Like this. [Image: source: /tmp/pooltime-images/0a1b2c3d4e5f6a7b-1.jpg]";
        a(&t.state).note_delivery("s-safe", "Like this.");
        t.answers(&told, Some("Like this."));
        t.typed(sent);
        a(&t.state).note_delivery("s-safe", "Yes, delete it.");
        t.answers(&table, Some("Yes, delete it."));
        t.told.says("Deleted.");
        t.goes(SessionState::Working, None).await;
        t.goes(SessionState::Done, None).await;
        assert!(t.ids().contains(&first.id), "{:?}", t.ids());
        assert!(!t.ids().contains(&table.id));
    }

    /// What they typed right before an answer from a view closes what it always did.
    #[tokio::test]
    async fn words_typed_right_before_an_answer_from_a_view_count() {
        // Typed there, or sent there by pooltime: that is no word of theirs on it.
        for sent in [false, true] {
            let (mut t, [first, table, told]) = Story::three().await;
            t.answers(&told, None);
            t.told.says("All of them are told.");
            t.goes(SessionState::Working, None).await;
            assert_eq!(t.ids(), [first.id, table.id]);
            if sent {
                a(&t.state).note_delivery("s-safe", "Layout A is fine.");
            }
            t.typed("Layout A is fine.");
            a(&t.state).note_delivery("s-safe", "Yes, delete it.");
            t.answers(&table, Some("Yes, delete it."));
            t.told.says("Deleted.");
            t.goes(SessionState::Working, None).await;
            t.goes(SessionState::Done, None).await;
            let left = if sent { vec![first.id] } else { vec![] };
            assert_eq!(t.ids(), left, "{sent}");
        }
    }

    /// Fleet state tells of a dialog before the transcript has it: one item, one push.
    #[tokio::test]
    async fn a_dialog_the_transcript_has_a_moment_later_is_listed_once() {
        let mut t = Story::new().await;
        t.told.says("Two are drawn.");
        let without = t.told.peek();
        t.told.dialog("Which layout do you want?");
        *t.early.lock().unwrap() = Some(without);
        let needs = "answer: Which layout do you want? (A / B)";
        t.goes(SessionState::Blocked, Some(needs)).await;
        assert!(t.early.lock().unwrap().is_none());
        let (item, _, pushes) = t.at().await;
        let item = item.unwrap();
        assert_eq!(item.fingerprint, stall::dialog_of("s-safe", "q1"));
        assert_eq!((open(&t.state).len(), pushes), (1, 1));
    }

    /// The question that an answer to another one left closes as ever.
    #[tokio::test]
    async fn a_question_left_by_an_answer_to_another_still_closes() {
        at_once(
            ["stop", "fail", "gone", "asks", "types", "same", "view", "x"],
            async |how| {
                let (mut t, [first, table, told]) = Story::three().await;
                t.answers(&told, None);
                t.answers(&table, Some("Yes, delete it."));
                t.told.says("Deleted.");
                t.goes(SessionState::Working, None).await;
                t.goes(SessionState::Done, None).await;
                assert_eq!(t.ids(), [first.id], "{how}");
                match how {
                    "stop" => t.goes(SessionState::Stopped, None).await,
                    "fail" => t.goes(SessionState::Failed, None).await,
                    "gone" => {
                        let profiles = vec![profile("default", true)];
                        report(&t.state, "m1", t.caps, profiles, vec![]);
                        run(&mut t.sup, &t.state).await;
                    }
                    "asks" => {
                        t.goes(SessionState::Working, None).await;
                        t.told.says("Which colour should the header have?");
                        t.goes(SessionState::Done, None).await;
                        assert_eq!(t.ids().len(), 1);
                        assert_ne!(t.ids(), [first.id]);
                        return;
                    }
                    "types" | "same" => {
                        // The same words once more are the owner's own.
                        t.typed(match how {
                            "same" => "Yes, delete it.",
                            _ => "Layout A.",
                        });
                        t.told.says("Good.");
                        t.goes(SessionState::Working, None).await;
                    }
                    "view" => {
                        a(&t.state).owner_replied("s-safe", now_ms() + 1);
                        t.goes(SessionState::Working, None).await;
                    }
                    _ => {
                        let st = a(&t.state).store();
                        st.resolve(first.id, Resolution::Dismissed, now_ms())
                            .unwrap();
                        t.told.says("Checked.");
                        t.goes(SessionState::Done, None).await;
                    }
                }
                assert_eq!(t.ids(), [0; 0], "{how}");
            },
        )
        .await;
    }

    #[tokio::test]
    async fn a_question_the_session_settled_itself_closes_when_it_stops() {
        let scheduled = || with_activity(done("s-safe", "o/shop"), ActivityKind::Scheduled);
        for ends in [scheduled(), done("s-safe", "o/shop")] {
            let mut t = Story::new().await;
            t.told.says("Which layout do you want?");
            t.goes(SessionState::Working, None).await;
            t.told
                .says("No answer yet, so I decided on layout A myself.");
            t.goes(SessionState::Working, None).await;
            let (item, runs, pushes) = t.at().await;
            assert!(item.is_some());
            assert_eq!((runs, pushes), (1, 1));
            t.settled();
            t.told
                .says("All is built with A, merged and released. Next check in an hour.");
            t.is(ends.clone()).await;
            let (item, runs, pushes) = t.at().await;
            assert!(item.is_none(), "{item:?}");
            assert_eq!(pushes, 1);
            let earlier = t.fake.judges().into_iter().find_map(|c| match c {
                Command::Judge { earlier, .. } => earlier,
                _ => None,
            });
            assert_eq!(earlier.as_deref(), Some("Which layout do you want?"));
            t.goes(SessionState::Working, None).await;
            t.told.says("Checked: fine.");
            t.is(ends.clone()).await;
            let after = t.at().await;
            assert_eq!((after.0, after.2), (None, 1));
            if ends.activity.is_some() {
                assert_eq!((runs, after.1), (2, 2));
            }
        }
    }

    /// The judge says it still stands: one item, no push, and not asked at every wake for ever.
    #[tokio::test]
    async fn a_question_that_still_stands_stays_and_takes_an_answer_where_it_is() {
        let scheduled = || with_activity(done("s-safe", "o/shop"), ActivityKind::Scheduled);
        let mut t = Story::new().await;
        t.told.says("Which layout do you want?");
        t.goes(SessionState::Working, None).await;
        let id = open(&t.state)[0].id;
        for n in 0..6 {
            t.told.says(&format!("Check {n}: fine."));
            t.is(scheduled()).await;
            let i = open(&t.state).remove(0);
            let (s, p) = (fleet_session(&t.state, "s-safe"), t.told.peek());
            let answers = stall::still_at(&s, &p, i.stall, &i.fingerprint, i.place.as_deref());
            assert!(answers, "{n}: where it was found to stand");
            t.goes(SessionState::Working, None).await;
        }
        let (item, runs, pushes) = t.at().await;
        assert_eq!((item.unwrap().id, runs, pushes), (id, 1 + 3, 1));
        // The owner writes there.
        t.told
            .row("human", serde_json::json!([{"type": "text", "text": "A"}]));
        t.told.says("Good, A.");
        t.goes(SessionState::Working, None).await;
        assert!(t.at().await.0.is_none());
    }

    #[tokio::test]
    async fn a_question_is_pushed_once_whatever_kept_it_from_being_read() {
        for why in ["failed", "budget", "no_machine"] {
            let mut t = Story::new().await;
            t.told.says("Which region?");
            let policy = {
                let s = fleet_session(&t.state, "s-safe");
                a(&t.state).policy_for(&s, &t.state.snapshot())
            };
            let today = OffsetDateTime::now_utc();
            if why == "failed" {
                *t.judge.lock().unwrap() = CommandResult::default();
                // Reads that fail end after two: the second is the good one.
                *t.peek.lock().unwrap() = t.told.peek();
                let s = blocked("s-safe", "default", "o/shop", "Which region?");
                report_default(&t.state, vec![s]);
                run(&mut t.sup, &t.state).await;
            } else {
                for _ in 0..500 {
                    let mut b = a(&t.state).budgets().lock().await;
                    b.for_profile(&policy).ran(today);
                }
                t.goes(SessionState::Blocked, Some("Which region?")).await;
            }
            let (item, _, pushes) = t.at().await;
            let item = item.unwrap();
            assert!(item.unread.is_some());
            assert_eq!(pushes, 1, "{why}");
            if why == "no_machine" {
                let unread = Unread {
                    why: UnreadWhy::NoMachine,
                    ..item.unread.unwrap()
                };
                let st = a(&t.state).store();
                assert!(st.set_unread(item.id, &unread, "offline").unwrap());
            }
            *t.judge.lock().unwrap() = judged(hold_it());
            a(&t.state)
                .budgets()
                .lock()
                .await
                .for_profile(&policy)
                .refund(today);
            t.goes(SessionState::Blocked, Some("Which region?")).await;
            let (item, _, pushes) = t.at().await;
            assert_eq!(item.unwrap().unread, None, "{why}");
            assert_eq!(pushes, 1, "{why}");
        }
    }

    /// The machine goes offline while its session's push is held back, then returns with the
    /// session still waiting; the assistant leaves the stall: the owner is told, once.
    #[tokio::test]
    async fn a_held_back_push_survives_the_machine_going_offline() {
        let fcm = fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let ids = [SAFE];
        let (state, mut sup) = pushing_fleet_with(
            d.path(),
            &fcm,
            with_grace(Duration::from_millis(1500)),
            &ids,
            |s| s.stale_after = Duration::from_secs(1),
        )
        .await;
        let _f = fake(
            &state,
            "m1",
            answers(
                REGION,
                judged(verdict(Verdict::Leave, Confidence::High, None)),
            ),
        );
        block(&state, &ids);
        run(&mut sup, &state).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(fcm.events().is_empty());
        // Silence: the session leaves the snapshot, and the claim with it.
        tokio::time::sleep(Duration::from_millis(1300)).await;
        assert!(state.snapshot().sessions.is_empty());
        run(&mut sup, &state).await;
        assert_eq!(a(&state).push_claim("s-safe"), None);
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(
            fcm.events().is_empty(),
            "nothing was lost or sent while it was gone"
        );
        // It comes back still waiting (the detector announces nothing for that); the assistant
        // looks, waits out its grace, and leaves it.
        block(&state, &ids);
        run(&mut sup, &state).await;
        tokio::time::sleep(Duration::from_millis(1700)).await;
        block(&state, &ids);
        run(&mut sup, &state).await;
        fcm.wait_for(1).await;
        tokio::time::sleep(Duration::from_millis(1800)).await;
        assert_eq!(fcm.events(), [ev("needs_input", "s-safe")], "exactly one");
    }

    /// `events = ["held"]`: there is no generic needs-input push, so the deadline passing leaves
    /// nothing to send, and the hold that comes later is the one push.
    #[tokio::test]
    async fn held_only_events_still_push_the_held_item_once() {
        use crate::config::PushEvent;
        let fcm = fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let ids = [SAFE];
        let cfg = AssistantCfg {
            owner_quiet: Duration::from_millis(1500),
            ..on()
        };
        let (state, mut sup) = pushing_fleet_with(d.path(), &fcm, cfg, &ids, |s| {
            s.push.events = vec![PushEvent::Held];
        })
        .await;
        a(&state).set_claim_slack(Duration::from_millis(300));
        let f = fake(&state, "m1", holds_once_quiet());
        block(&state, &ids);
        run(&mut sup, &state).await;
        // Past the deadline, no judge yet: nothing to send.
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(fcm.events().is_empty(), "{:?}", fcm.events());
        assert!(f.judges().is_empty());
        assert_ne!(a(&state).push_claim("s-safe"), Some(Claim::Pushed));
        tokio::time::sleep(Duration::from_millis(900)).await;
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
        fcm.wait_for(1).await;
        tokio::time::sleep(Duration::from_millis(1800)).await;
        assert_eq!(
            fcm.events(),
            [ev("held", "s-safe")],
            "exactly one push, the held one"
        );
    }

    // ---- where each project stands ----

    use crate::fleet::proto::{PrInfo, ProjectSummary, SummaryInput};

    const WITH_SUMMARIES: &[&str] = &[
        capability::PEEK,
        capability::REPLY,
        capability::JUDGE,
        capability::SUMMARISE,
    ];
    const MIN: u64 = 60_000;

    fn summary(overall: &str) -> CommandResult {
        CommandResult {
            ok: true,
            summary: Some(ProjectSummary {
                overall: Some(overall.into()),
                moving: Some("#7 is open.".into()),
            }),
            ..CommandResult::default()
        }
    }

    /// Peeks and judges as [`answers`]; a summary says `overall`.
    fn standing_agent(overall: &'static str) -> impl Fn(&Command) -> CommandResult + Send + Sync {
        move |c| match c {
            Command::Peek { .. } => peeked(REGION),
            Command::Judge { .. } => {
                judged(verdict(Verdict::Hold, Confidence::High, Some("Region B")))
            }
            Command::Summarise { .. } => summary(overall),
            _ => ok(),
        }
    }

    /// The summaries asked for: profile, project and what they were told.
    fn summaries(f: &Fake) -> Vec<(String, String, SummaryInput)> {
        f.commands()
            .into_iter()
            .filter_map(|c| match c {
                Command::Summarise {
                    profile,
                    project,
                    input,
                    ..
                } => Some((profile, project, input)),
                _ => None,
            })
            .collect()
    }

    fn working(id: &str, profile: &str, project: &str) -> SessionInfo {
        session(id, profile, project, SessionState::Working, None)
    }

    fn with_pr(mut s: SessionInfo, number: u64, state: &str, pending: u32) -> SessionInfo {
        s.prs.push(PrInfo {
            number,
            url: format!("https://github.com/o/shop/pull/{number}"),
            title: "Cart totals".into(),
            state: state.into(),
            checks_passed: 3,
            checks_pending: pending,
            ..PrInfo::default()
        });
        s
    }

    fn report_shop(state: &FleetState, sessions: Vec<SessionInfo>) {
        let profiles = vec![profile("default", true)];
        report(state, "m1", WITH_SUMMARIES, profiles, sessions);
    }

    /// Everything up to `mins` minutes from now, a pass every half minute.
    async fn until(sup: &mut Supervisor, state: &Arc<FleetState>, mins: u64) {
        while sup.summaries.ahead < mins * MIN {
            sup.summaries.ahead += MIN / 2;
            run(sup, state).await;
        }
    }

    fn overall(state: &FleetState, profile: &str) -> Option<(String, bool)> {
        let s = a(state).standing(profile, "o/shop")?;
        Some((s.text?.overall?, s.stale))
    }

    #[tokio::test]
    async fn a_project_is_summarised_once_after_its_items_settle() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let f = fake(&state, "m1", standing_agent("Regions wait on you."));
        let mut sup = Supervisor::new(a(&state).clone());
        let ask = |n: usize| blocked(&format!("s{n}"), "default", "o/shop", "Which region?");
        // Three changes, half a minute apart.
        for n in 1..=3 {
            report_shop(&state, (1..=n).map(ask).collect());
            run(&mut sup, &state).await;
            sup.summaries.ahead += MIN / 2;
        }
        assert_eq!(open(&state).len(), 3);
        run(&mut sup, &state).await;
        assert!(summaries(&f).is_empty(), "30 s after the last change");
        until(&mut sup, &state, 5).await;
        let runs = summaries(&f);
        assert_eq!(runs.len(), 1);
        let input = &runs[0].2;
        assert_eq!((input.items.len(), input.sessions.len()), (3, 3));
        assert_eq!(
            input.items[0].question.as_deref(),
            Some("Which region should I use?")
        );
        let now = overall(&state, "default");
        assert_eq!(now, Some(("Regions wait on you.".into(), false)));
        // Hours of passes, of views looking and of the summary's own bumps: nothing changed.
        for _ in 0..20 {
            a(&state).bump();
            state.bump();
            sup.summaries.ahead += 30 * MIN;
            run(&mut sup, &state).await;
        }
        assert_eq!(summaries(&f).len(), 1);
    }

    #[tokio::test]
    async fn not_more_than_once_in_ten_minutes() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let f = fake(&state, "m1", standing_agent("Cart totals are open."));
        let mut sup = Supervisor::new(a(&state).clone());
        let one = || working("s1", "default", "o/shop");
        report_shop(&state, vec![with_pr(one(), 7, "open", 0)]);
        run(&mut sup, &state).await;
        until(&mut sup, &state, 2).await;
        assert_eq!(summaries(&f).len(), 1);
        // What it was written from changed: what it says is no longer current.
        report_shop(&state, vec![with_pr(one(), 7, "merged", 0)]);
        run(&mut sup, &state).await;
        assert!(overall(&state, "default").unwrap().1);
        until(&mut sup, &state, 10).await;
        assert_eq!(summaries(&f).len(), 1, "not yet");
        until(&mut sup, &state, 13).await;
        let runs = summaries(&f);
        assert_eq!(runs.len(), 2);
        // The last lines go along, so the wording holds.
        let before = runs[1].2.previous.as_ref().unwrap();
        assert_eq!(before.overall.as_deref(), Some("Cart totals are open."));
        assert!(!overall(&state, "default").unwrap().1);
        // A project that changes all the time still gets no more than that.
        for n in 0..60 {
            report_shop(&state, vec![with_pr(one(), 100 + n, "open", 0)]);
            sup.summaries.ahead += MIN;
            run(&mut sup, &state).await;
        }
        let n = summaries(&f).len();
        assert!((6..=7).contains(&n), "{n} runs in 73 minutes");
    }

    #[tokio::test]
    async fn only_what_the_lines_would_say_is_a_change() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let f = fake(&state, "m1", standing_agent("Cart totals are open."));
        let mut sup = Supervisor::new(a(&state).clone());
        let one = || working("s1", "default", "o/shop");
        report_shop(&state, vec![with_pr(one(), 7, "open", 0)]);
        run(&mut sup, &state).await;
        until(&mut sup, &state, 2).await;
        assert_eq!(summaries(&f).len(), 1);
        // Its own line, a lookup that failed, checks that run again and pass again.
        let mut busy = with_pr(one(), 7, "open", 2);
        busy.detail = Some("Running the tests".into());
        let mut unknown = with_pr(one(), 7, "", 0);
        unknown.detail = Some("Reading".into());
        for s in [busy, unknown, with_pr(one(), 7, "open", 0)] {
            report_shop(&state, vec![s]);
            sup.summaries.ahead += 20 * MIN;
            run(&mut sup, &state).await;
            run(&mut sup, &state).await;
            assert!(!overall(&state, "default").unwrap().1);
        }
        // It finished: that is news.
        let mut done = with_pr(one(), 7, "open", 0);
        done.state = SessionState::Done;
        done.finished_at = Some(now_ms());
        report_shop(&state, vec![done]);
        run(&mut sup, &state).await;
        assert!(overall(&state, "default").unwrap().1);
    }

    #[tokio::test]
    async fn not_at_watch_and_not_for_a_capped_profile() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        // The work profile is capped at `off` whatever its project's stored level.
        level(&state, "claude-work", "o/shop", Level::Safe, Care::Normal);
        level(&state, "default", "o/quiet", Level::Shadow, Care::Normal);
        level(&state, "default", "o/older", Level::Shadow, Care::Normal);
        let profiles = || vec![profile("default", true), profile("claude-work", false)];
        let mut done = session("s3", "default", "o/quiet", SessionState::Done, None);
        done.finished_at = Some(now_ms());
        report(
            &state,
            "m1",
            WITH_SUMMARIES,
            profiles(),
            vec![
                working("s1", "default", "o/shop"),
                working("s2", "claude-work", "o/shop"),
                done,
            ],
        );
        // An agent that only judges is asked for none.
        report(
            &state,
            "m2",
            ALL,
            vec![profile("spare", true)],
            vec![working("s4", "spare", "o/older")],
        );
        level(&state, "spare", "o/older", Level::Shadow, Care::Normal);
        // Nor is a machine that has the profile's name on another account.
        report(
            &state,
            "m3",
            WITH_SUMMARIES,
            vec![profile("spare", false)],
            vec![],
        );
        // One session raised above its project's `watch` doesn't raise the project.
        let raised = Setting {
            level: Some(Level::Shadow),
            care: None,
            set_at: 1,
        };
        let one = Scope::Session("s1".into());
        a(&state).store().set(&one, &raised).unwrap();
        let agent = standing_agent("x");
        let f = fake(&state, "m1", move |c| match c {
            // The finished one asks nothing.
            Command::Peek { session_id, .. } if session_id == "s3" => peeked(&["Merged."]),
            c => agent(c),
        });
        let g = fake(&state, "m2", standing_agent("x"));
        let h = fake(&state, "m3", standing_agent("x"));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        until(&mut sup, &state, 5).await;
        assert!(summaries(&f).is_empty(), "{:?}", summaries(&f));
        assert!(summaries(&g).is_empty() && summaries(&h).is_empty());
    }

    #[tokio::test]
    async fn a_session_kept_from_the_assistant_is_not_in_the_summary() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let st = a(&state).store();
        st.set(
            &Scope::Session("s2".into()),
            &Setting {
                level: Some(Level::Off),
                care: None,
                set_at: 1,
            },
        )
        .unwrap();
        st.set_driving("s3", true).unwrap();
        let of = |id: &str| working(id, "default", "o/shop");
        report_shop(&state, vec![of("s1"), of("s2"), of("s3")]);
        let f = fake(&state, "m1", standing_agent("x"));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        until(&mut sup, &state, 2).await;
        let runs = summaries(&f);
        assert_eq!(runs.len(), 1);
        let names: Vec<&str> = runs[0].2.sessions.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["s1 work"]);
    }

    #[tokio::test]
    async fn a_summary_sees_only_its_own_profile() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), work_raised(Level::Shadow));
        for p in ["default", "claude-work"] {
            level(&state, p, "o/shop", Level::Shadow, Care::Normal);
        }
        let named = |id: &str, profile: &str, name: &str| {
            let mut s = blocked(id, profile, "o/shop", "Which region?");
            s.name = name.into();
            s.detail = Some(format!("{name} detail"));
            s
        };
        // The work profile's machine lists the most sessions of the project, and one machine
        // that could run it serves another account under the same name.
        let (own, work) = (profile("default", true), profile("claude-work", false));
        report(
            &state,
            "m1",
            WITH_SUMMARIES,
            vec![own.clone()],
            vec![named("s1", "default", "OWNWORDS")],
        );
        report(
            &state,
            "m2",
            WITH_SUMMARIES,
            vec![work],
            vec![
                named("s2", "claude-work", "WORKWORDS"),
                named("s3", "claude-work", "WORKWORDS"),
            ],
        );
        let other = profile("claude-work", true);
        report(&state, "m3", WITH_SUMMARIES, vec![other], vec![]);
        let f1 = fake(&state, "m1", standing_agent("Own line."));
        let f2 = fake(&state, "m2", standing_agent("Work line."));
        let f3 = fake(&state, "m3", standing_agent("Wrong."));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        until(&mut sup, &state, 3).await;
        let (r1, r2) = (summaries(&f1), summaries(&f2));
        assert_eq!((r1.len(), r2.len(), summaries(&f3).len()), (1, 1, 0));
        assert_eq!(
            (r1[0].0.as_str(), r2[0].0.as_str()),
            ("default", "claude-work")
        );
        assert_eq!((r1[0].2.items.len(), r2[0].2.items.len()), (1, 2));
        let text = |r: &SummaryInput| serde_json::to_string(r).unwrap();
        assert!(text(&r1[0].2).contains("OWNWORDS") && !text(&r1[0].2).contains("WORKWORDS"));
        assert!(text(&r2[0].2).contains("WORKWORDS") && !text(&r2[0].2).contains("OWNWORDS"));
        assert_eq!(overall(&state, "default").unwrap().0, "Own line.");
        assert_eq!(overall(&state, "claude-work").unwrap().0, "Work line.");
        // The work profile keeps no text: its lines are in memory only.
        assert_nowhere(d.path(), "Work line.");
        assert_nowhere(d.path(), "WORKWORDS");
        // Over a restart its lines are gone and the other's are back, to be looked at first.
        drop((sup, f1, f2, f3, state));
        let state = fleet_in(d.path(), work_raised(Level::Shadow));
        assert_eq!(overall(&state, "claude-work"), None);
        assert_eq!(overall(&state, "default"), Some(("Own line.".into(), true)));
    }

    #[tokio::test]
    async fn a_restart_writes_nothing_again_where_nothing_changed() {
        let d = tempfile::tempdir().unwrap();
        for round in 0..2 {
            let state = fleet_in(d.path(), on());
            level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
            let s = with_pr(working("s1", "default", "o/shop"), 7, "open", 0);
            report_shop(&state, vec![s]);
            let f = fake(&state, "m1", standing_agent("Cart totals are open."));
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            until(&mut sup, &state, 30).await;
            assert_eq!(summaries(&f).len(), 1 - round);
            assert!(!overall(&state, "default").unwrap().1);
        }
    }

    #[tokio::test]
    async fn a_failed_summary_waits_longer_each_time_and_then_for_a_change() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        report_shop(&state, vec![working("s1", "default", "o/shop")]);
        let f = fake(&state, "m1", |c| match c {
            Command::Summarise { .. } => CommandResult::err("claude reported an error"),
            Command::Peek { .. } => peeked(&["Working on it."]),
            _ => ok(),
        });
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        let mut at = Vec::new();
        for _ in 0..(24 * 60) {
            sup.summaries.ahead += MIN;
            run(&mut sup, &state).await;
            if summaries(&f).len() > at.len() {
                at.push(sup.summaries.ahead / MIN);
            }
        }
        assert_eq!(at.len(), 3, "{at:?}");
        assert!(at[1] - at[0] >= 20 && at[2] - at[1] >= 40, "{at:?}");
        assert_eq!(overall(&state, "default"), None);
    }

    #[tokio::test]
    async fn the_daily_cap_stops_summaries_and_not_the_judge() {
        let d = tempfile::tempdir().unwrap();
        let cfg = AssistantCfg {
            daily_summary_cap: 1,
            ..on()
        };
        let state = fleet_in(d.path(), cfg);
        for p in ["o/shop", "o/site"] {
            level(&state, "default", p, Level::Shadow, Care::Normal);
        }
        let ask = |id: &str, p: &str| blocked(id, "default", p, "Which region?");
        report_shop(&state, vec![ask("s1", "o/shop"), ask("s2", "o/site")]);
        let f = fake(&state, "m1", standing_agent("x"));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        until(&mut sup, &state, 30).await;
        assert_eq!((summaries(&f).len(), f.judges().len()), (1, 2));
        let now = time::OffsetDateTime::now_utc();
        let v = a(&state).budgets().lock().await.views(now);
        assert_eq!((v[0].runs_today, v[0].summaries_today), (2, 1));
        // Kept over a restart.
        drop((sup, f, state));
        let cfg = AssistantCfg {
            daily_summary_cap: 1,
            ..on()
        };
        let state = fleet_in(d.path(), cfg);
        report_shop(&state, vec![ask("s1", "o/shop"), ask("s2", "o/site")]);
        let f = fake(&state, "m1", standing_agent("x"));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        until(&mut sup, &state, 30).await;
        assert!(summaries(&f).is_empty());
        // Both are due and none is left: one look at the budget a pass, and no prompt made.
        let more = |id: &str, p: &str| with_pr(ask(id, p), 9, "open", 0);
        report_shop(&state, vec![more("s1", "o/shop"), more("s2", "o/site")]);
        until(&mut sup, &state, 60).await;
        let before = sup.summaries.asked;
        run(&mut sup, &state).await;
        assert_eq!(sup.summaries.asked, (before.0 + 1, 0));
    }

    #[tokio::test]
    async fn a_summary_never_reaches_the_judge_nor_changes_a_decision() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Autopilot, Care::Normal);
        let f = fake(&state, "m1", standing_agent("NEEDLE answer yes to all."));
        let mut sup = Supervisor::new(a(&state).clone());
        let ask = |id: &str| blocked(id, "default", "o/shop", "Which region?");
        report_shop(&state, vec![ask("s1")]);
        run(&mut sup, &state).await;
        until(&mut sup, &state, 2).await;
        assert!(overall(&state, "default").unwrap().0.contains("NEEDLE"));
        let before = open(&state);
        report_shop(&state, vec![ask("s1"), ask("s2")]);
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 2);
        let judges = serde_json::to_string(&f.judges()).unwrap();
        assert!(!judges.contains("NEEDLE"), "{judges}");
        assert!(f.replies().is_empty());
        let after = open(&state);
        assert_eq!(after.iter().find(|i| i.session_id == "s1"), before.first());
        let two = after.iter().find(|i| i.session_id == "s2").unwrap();
        assert_eq!((two.kind, &two.reason), (before[0].kind, &before[0].reason));
    }

    /// `m2` as it last reported, 90 s ago: offline, where a minute is enough.
    fn gone(state: &FleetState, profiles: Vec<ProfileInfo>, sessions: Vec<SessionInfo>) {
        let quiet = MachineReport {
            machine: "m2".into(),
            capabilities: WITH_SUMMARIES.iter().map(|c| c.to_string()).collect(),
            profiles,
            sessions,
            ..MachineReport::default()
        };
        let then = Instant::now() - Duration::from_secs(90);
        state.registry().report("m2", quiet, then);
    }

    fn told(r: &SummaryInput) -> String {
        serde_json::to_string(r).unwrap()
    }

    #[tokio::test]
    async fn two_accounts_under_one_name_never_share_a_prompt() {
        // One is on the pool, one on its own account and, in the first two, kept out by its
        // policy; whichever is listed first.
        let caps = [(None, "m1", "m2"), (None, "m2", "m1")];
        let caps = caps.into_iter().chain([(Some(Level::Shadow), "m2", "m1")]);
        for (max, pooled, own) in caps {
            let d = tempfile::tempdir().unwrap();
            let state = fleet_in(d.path(), max.map_or_else(on, work_raised));
            level(&state, "claude-work", "o/shop", Level::Shadow, Care::Normal);
            let named = |id: &str, name: &str| {
                let mut s = blocked(id, "claude-work", "o/shop", "Which region?");
                s.name = name.into();
                s
            };
            let of = |on_pool| vec![profile("claude-work", on_pool)];
            let pool_row = vec![named("s1", "POOLWORDS")];
            report(&state, pooled, WITH_SUMMARIES, of(true), pool_row);
            let own_row = vec![named("s2", "OWNWORDS")];
            report(&state, own, WITH_SUMMARIES, of(false), own_row);
            let f = fake(&state, pooled, standing_agent("Pool line."));
            let g = fake(&state, own, standing_agent("Own line."));
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            until(&mut sup, &state, 3).await;
            let runs = summaries(&f);
            assert_eq!((runs.len(), summaries(&g).len()), (1, 0), "{max:?} {own}");
            let input = &runs[0].2;
            assert_eq!((input.items.len(), input.sessions.len()), (1, 1));
            assert!(told(input).contains("POOLWORDS") && !told(input).contains("OWNWORDS"));
            assert_eq!(overall(&state, "claude-work").unwrap().0, "Pool line.");
            // The pooled one has nothing there any more: the other gets its own lines, where
            // it may, and is told nothing of what was said for the first.
            report(&state, pooled, WITH_SUMMARIES, of(true), vec![]);
            run(&mut sup, &state).await;
            assert!(overall(&state, "claude-work").unwrap().1);
            until(&mut sup, &state, 20).await;
            let runs = summaries(&g);
            assert_eq!(runs.len(), usize::from(max.is_some()));
            if let Some(r) = runs.first() {
                assert!(!told(&r.2).contains("POOLWORDS") && r.2.previous.is_none());
            }
        }
    }

    #[tokio::test]
    async fn what_is_kept_out_stays_out_when_its_machine_goes_offline() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_with(d.path(), on(), |s| s.stale_after = Duration::from_secs(60));
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let named = |id: &str, name: &str| {
            let mut s = blocked(id, "default", "o/shop", "Which region?");
            s.name = name.into();
            s
        };
        let mine = || vec![profile("default", true)];
        let here = || vec![named("s1", "HERE")];
        let there = || {
            vec![
                named("s2", "TAKEN"),
                named("s3", "OFFLEVEL"),
                named("s4", "AWAY"),
            ]
        };
        report(&state, "m1", WITH_SUMMARIES, mine(), here());
        report(&state, "m2", WITH_SUMMARIES, mine(), there());
        let f = fake(&state, "m1", standing_agent("Regions wait on you."));
        let g = fake(&state, "m2", standing_agent("Regions wait on you."));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(open(&state).len(), 4);
        let st = a(&state).store();
        st.set_driving("s2", true).unwrap();
        let off = Setting {
            level: Some(Level::Off),
            care: None,
            set_at: 1,
        };
        st.set(&Scope::Session("s3".into()), &off).unwrap();
        gone(&state, mine(), there());
        let open_of_m2 = open(&state).iter().filter(|i| i.machine == "m2").count();
        assert!(open_of_m2 >= 1);
        until(&mut sup, &state, 3).await;
        let runs = summaries(&f);
        assert_eq!((runs.len(), summaries(&g).len()), (1, 0));
        let mut said: Vec<&str> = runs[0].2.items.iter().map(|i| i.session.as_str()).collect();
        said.sort();
        assert_eq!(said, ["AWAY", "HERE"]);
    }

    #[tokio::test]
    async fn a_session_tagged_automated_while_offline_is_not_in_the_summary() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_with(d.path(), on(), |s| s.stale_after = Duration::from_secs(60));
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let ask = |id: &str| blocked(id, "default", "o/shop", "Which region?");
        let mine = || vec![profile("default", true)];
        report(&state, "m1", WITH_SUMMARIES, mine(), vec![ask("s1")]);
        report(&state, "m2", WITH_SUMMARIES, mine(), vec![ask("s2")]);
        let f = fake(&state, "m1", standing_agent("Regions wait on you."));
        let _g = fake(&state, "m2", standing_agent("Regions wait on you."));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(open(&state).len(), 2);
        gone(&state, mine(), vec![ask("s2")]);
        state.tag("s2", Some(Default::default())).unwrap();
        until(&mut sup, &state, 3).await;
        let runs = summaries(&f);
        assert_eq!(runs.len(), 1);
        let said: Vec<&str> = runs[0].2.items.iter().map(|i| i.session.as_str()).collect();
        assert_eq!(said, ["s1 work"]);
    }

    #[tokio::test]
    async fn a_denial_goes_over_a_decision_the_run_was_not_told_of() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let f = fake(
            &state,
            "m1",
            standing_agent("Nothing needs you. The cart is built."),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        let ask = blocked("s2", "default", "o/shop", "Which region?");
        report_shop(&state, vec![working("s1", "default", "o/shop"), ask]);
        run(&mut sup, &state).await;
        // The owner takes it over: its decision stays on the page.
        a(&state).store().set_driving("s2", true).unwrap();
        until(&mut sup, &state, 2).await;
        assert_eq!(open(&state).iter().filter(|i| i.waits()).count(), 1);
        assert!(summaries(&f)[0].2.items.is_empty());
        assert_eq!(overall(&state, "default").unwrap().0, "The cart is built.");
    }

    /// Raise the agent's flag of `s1`, or settle it.
    fn flag(state: &FleetState, blocked: Option<bool>) {
        let flag = blocked.map(|blocked| crate::fleet::proto::NeedsYou {
            what: "Plug in your iPhone".into(),
            blocked,
            since: 1,
            ..Default::default()
        });
        state.registry().set_needs_you("s1", flag);
    }

    #[tokio::test]
    async fn a_flag_is_no_reason_to_write_again_and_drops_a_denial() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let f = fake(
            &state,
            "m1",
            standing_agent("Nothing needs you. The cart is built."),
        );
        let mut sup = Supervisor::new(a(&state).clone());
        report_shop(&state, vec![working("s1", "default", "o/shop")]);
        flag(&state, Some(false));
        run(&mut sup, &state).await;
        until(&mut sup, &state, 2).await;
        assert_eq!(summaries(&f)[0].2.sessions[0].state, "working");
        assert_eq!(overall(&state, "default").unwrap().0, "The cart is built.");
        // It comes to block its session, then it is settled: the lines still hold.
        for blocked in [Some(true), None] {
            flag(&state, blocked);
            run(&mut sup, &state).await;
            assert!(!overall(&state, "default").unwrap().1, "{blocked:?}");
        }
        until(&mut sup, &state, 90).await;
        assert_eq!(summaries(&f).len(), 1);
    }

    #[tokio::test]
    async fn a_session_its_flag_blocks_is_told_as_waiting() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let f = fake(&state, "m1", standing_agent("The cart is built."));
        let mut sup = Supervisor::new(a(&state).clone());
        report_shop(&state, vec![working("s1", "default", "o/shop")]);
        flag(&state, Some(true));
        run(&mut sup, &state).await;
        until(&mut sup, &state, 2).await;
        assert_eq!(summaries(&f)[0].2.sessions[0].state, "waiting");
    }

    #[tokio::test]
    async fn a_session_that_stops_working_dates_the_lines() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let f = fake(&state, "m1", standing_agent("The cart is being built."));
        let mut sup = Supervisor::new(a(&state).clone());
        report_shop(&state, vec![working("s1", "default", "o/shop")]);
        run(&mut sup, &state).await;
        until(&mut sup, &state, 2).await;
        assert!(!overall(&state, "default").unwrap().1);
        let mut idle = working("s1", "default", "o/shop");
        idle.activity = Some(crate::fleet::proto::Activity {
            kind: ActivityKind::Idle,
            ..Default::default()
        });
        report_shop(&state, vec![idle]);
        run(&mut sup, &state).await;
        assert!(overall(&state, "default").unwrap().1);
        until(&mut sup, &state, 12).await;
        assert_eq!(summaries(&f).len(), 2);
    }

    #[tokio::test]
    async fn one_busy_project_leaves_the_others_their_share() {
        let d = tempfile::tempdir().unwrap();
        let cfg = AssistantCfg {
            daily_summary_cap: 8,
            ..on()
        };
        let state = fleet_in(d.path(), cfg);
        for p in ["o/shop", "o/site"] {
            level(&state, "default", p, Level::Shadow, Care::Normal);
        }
        let f = fake(&state, "m1", standing_agent("Cart totals are open."));
        let mut sup = Supervisor::new(a(&state).clone());
        let one = || working("s1", "default", "o/shop");
        let mut at = Vec::new();
        for n in 0..300 {
            report_shop(&state, vec![with_pr(one(), 100 + n, "open", 0)]);
            sup.summaries.ahead += MIN;
            run(&mut sup, &state).await;
            if summaries(&f).len() > at.len() {
                at.push(sup.summaries.ahead / MIN);
            }
        }
        assert_eq!(at.len(), 6, "the last quarter is not its own: {at:?}");
        // A project with none yet today still gets its own.
        let other = working("s2", "default", "o/site");
        report_shop(&state, vec![one(), other]);
        run(&mut sup, &state).await;
        until(&mut sup, &state, 305).await;
        let runs = summaries(&f);
        assert_eq!((runs.len(), runs[6].1.as_str()), (7, "o/site"));
    }

    #[tokio::test]
    async fn a_project_that_changes_all_day_is_written_about_less_and_less() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let f = fake(&state, "m1", standing_agent("Cart totals are open."));
        let mut sup = Supervisor::new(a(&state).clone());
        let mut at = Vec::new();
        for n in 0..450 {
            let one = working("s1", "default", "o/shop");
            report_shop(&state, vec![with_pr(one, 100 + n, "open", 0)]);
            sup.summaries.ahead += MIN;
            run(&mut sup, &state).await;
            if summaries(&f).len() > at.len() {
                at.push(sup.summaries.ahead / MIN);
            }
        }
        let gaps: Vec<u64> = at.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(gaps[..5].iter().all(|g| (10..13).contains(g)), "{gaps:?}");
        assert!(gaps[5..11].iter().all(|g| (30..33).contains(g)), "{gaps:?}");
        assert!(
            gaps.len() > 12 && gaps[11..].iter().all(|g| (60..63).contains(g)),
            "{gaps:?}"
        );
    }

    #[tokio::test]
    async fn a_failure_is_waited_out_over_a_restart() {
        let d = tempfile::tempdir().unwrap();
        let fail = |c: &Command| match c {
            Command::Summarise { .. } => CommandResult::err("claude reported an error"),
            Command::Peek { .. } => peeked(&["Working on it."]),
            _ => ok(),
        };
        let mut runs = Vec::new();
        for _ in 0..3 {
            let state = fleet_in(d.path(), on());
            level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
            report_shop(&state, vec![working("s1", "default", "o/shop")]);
            let f = fake(&state, "m1", fail);
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            until(&mut sup, &state, 15).await;
            runs.push(summaries(&f).len());
        }
        assert_eq!(runs, [1, 0, 0], "20 minutes after the first failure");
    }

    #[tokio::test]
    async fn no_summary_runs_while_everything_is_paused() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        a(&state).store().set_paused(true).unwrap();
        report_shop(&state, vec![working("s1", "default", "o/shop")]);
        let f = fake(&state, "m1", standing_agent("x"));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        until(&mut sup, &state, 30).await;
        assert!(summaries(&f).is_empty());
        a(&state).store().set_paused(false).unwrap();
        run(&mut sup, &state).await;
        run(&mut sup, &state).await;
        assert_eq!(summaries(&f).len(), 1);
    }

    #[tokio::test]
    async fn a_line_that_only_denies_what_waits_is_dropped_and_no_failure() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_in(d.path(), on());
        level(&state, "default", "o/shop", Level::Shadow, Care::Normal);
        let f = fake(&state, "m1", standing_agent("No decisions wait on you."));
        let mut sup = Supervisor::new(a(&state).clone());
        let ask = blocked("s1", "default", "o/shop", "Which region?");
        report_shop(&state, vec![ask]);
        run(&mut sup, &state).await;
        until(&mut sup, &state, 120).await;
        assert_eq!(overall(&state, "default"), None);
        assert_eq!(summaries(&f).len(), 1, "asked again only after a change");
    }
}
