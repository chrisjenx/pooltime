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
use super::levels::{self, Suggestion};
use super::stall::{self, Gate};
use super::store::{ActivityEntry, AssistantStore, Item, ItemKind, Resolution};
use super::{db_path, Assistant, ItemText, Lookup};
use crate::config::{Care, Level, ProfilePolicy};
use crate::fleet::proto::{
    capability, ActivityKind, Command, FleetSession, JudgeVerdict, SessionState, StallKind,
};
use crate::fleet::server::push::{self, watch::display_name};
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
/// An owner message in the transcript up to this long before the assistant's own send was noted
/// is that reply (the send is noted once the machine confirms it). Never after the send: that is
/// the owner typing.
const SENT_SLACK_MS: u64 = 10_000;
/// The gate key of a working session (its buried-ask scans).
const WORKING: &str = "working";

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// Run `f` on the store off the async threads.
async fn db<T: Send + 'static>(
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
                AssistantStore::open(&db_path(&d), &d)?.prune(now_ms().saturating_sub(retention))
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
struct Row {
    session: FleetSession,
    policy: ProfilePolicy,
    level: Level,
    care: Care,
    driving: bool,
    /// Its machine answers peeks.
    peeks: bool,
    /// Its machine answers judge runs.
    judges: bool,
}

/// What a pass reads up front: the fleet, the settings and the open items.
struct Survey {
    rows: Vec<Row>,
    lookup: Lookup,
    open: Vec<Item>,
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

/// An item about a stall that is still there or not: held, would-hold and would-reply (a sent
/// reply is its own record and stays).
fn about_a_stall(kind: ItemKind) -> bool {
    matches!(
        kind,
        ItemKind::Held | ItemKind::WouldHold | ItemKind::WouldReply
    )
}

/// How a session's job ended, for when to look at it again.
#[derive(Debug)]
enum End {
    /// Done with this stall: not again until the session's state changes.
    Settled,
    /// Look again at this stall after the wait.
    Retry(Duration),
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
    last_daily: Option<Instant>,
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
            last_daily: None,
        }
    }

    /// One pass: start jobs for ripe stalls, close items of stalls that cleared, and publish the
    /// summary.
    pub(crate) async fn tick(&mut self, state: &Arc<FleetState>) {
        let Some(survey) = self.survey(state).await else {
            return;
        };
        {
            // Every profile seen has a budget before the refresh, so the pool's figures reach
            // the first judge runs after a start.
            let mut budgets = self.a.budgets.lock().await;
            for row in &survey.rows {
                budgets.for_profile(&row.policy);
            }
            budgets.refresh(state.pool.get()).await;
        }
        self.sync_push_claims(&survey);
        self.look_again(&survey).await;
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
                            })
                            .into_iter()
                            .map(|i| (i, row.policy.store_text)),
                    );
                    self.done.remove(sid);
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
                    // Finished, and fleet state shows no stall: only its transcript can show an
                    // offer, a wait on CI or a silent end. What was held for any other stall is
                    // over; those three wait for the look.
                    sweeps.extend(
                        survey
                            .held_of(sid, |i| !DONE_STALLS.contains(&i.stall))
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
                None => {
                    sweeps.extend(
                        survey
                            .held_of(sid, |_| true)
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
    /// untagged while it still waits is listed again. As in [`Supervisor::look_again`], never an
    /// item filed at a level that sends.
    async fn forget_automated(&self, survey: &Survey) {
        let fps: Vec<String> = survey
            .open
            .iter()
            .filter(|i| {
                survey.automated.contains(&i.session_id)
                    && about_a_stall(i.kind)
                    && !i.level.sends()
            })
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
        // A job that ended with nothing held or sent lets go of the session's claim, so its
        // generic push is not kept waiting.
        if matches!(end, End::Settled | End::Cleared) {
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
            End::Retry(wait) => {
                let retry_at = Some(Instant::now() + wait);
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
        let sids: Vec<String> = snap
            .sessions
            .iter()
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
        let rows = snap
            .sessions
            .iter()
            .map(|s| {
                let policy = self.a.policy_for(s, &snap);
                let (level, care) = lookup.resolve(s, &policy);
                Row {
                    driving: driving.contains(&s.info.session_id),
                    peeks: caps(&s.machine, capability::PEEK),
                    judges: caps(&s.machine, capability::JUDGE),
                    session: s.clone(),
                    policy,
                    level,
                    care,
                }
            })
            .collect();
        let online = snap
            .machines
            .iter()
            .filter(|m| m.online)
            .map(|m| m.name.clone())
            .collect();
        Some(Survey {
            rows,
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
        let closed = db(&self.a, move |st| {
            let mut closed = 0;
            for (item, store_text) in &sweeps {
                if resolve_without_you(st, item, *store_text, now)? {
                    closed += 1;
                }
            }
            Ok((closed, st.open_items()?))
        })
        .await;
        let (closed, open) = match closed {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "assistant: store unwritable; summary not updated");
                return;
            }
        };
        if closed > 0 {
            tracing::info!(count = closed, "assistant: stalls resolved without you");
            self.a.changed();
        }
        // One per session: its open items are all about the one stall it stands at.
        let waiting: BTreeSet<(&str, &str)> = open
            .iter()
            .filter(|i| i.waits())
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
        if self.a.publish(needs_you, levels, survey.lookup.paused()) || closed > 0 {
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

/// The stalls only a finished session's transcript shows ([`stall::confirm`]).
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
struct Job {
    session: FleetSession,
    policy: ProfilePolicy,
    level: Level,
    care: Care,
    /// A buried-ask scan of a working session.
    scan: bool,
    judges: bool,
}

impl Job {
    fn sid(&self) -> &str {
        &self.session.info.session_id
    }
    fn machine(&self) -> &str {
        &self.session.machine
    }
}

async fn peek(state: &FleetState, job: &Job) -> Option<Peek> {
    let command = Command::Peek {
        session_id: job.sid().to_string(),
        tools: None,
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

/// Peek, confirm, gate, then list, or judge and act.
async fn run_job(state: Arc<FleetState>, a: Arc<Assistant>, job: Job) -> End {
    // An owner reply from a view after this moment is one the judge may not have seen.
    let started = now_ms();
    let Some(peek) = peek(&state, &job).await else {
        return End::Retry(RETRY);
    };
    let rec = Recorder {
        state: &state,
        a: &a,
        job: &job,
        stall: StallKind::Question,
        fp: String::new(),
        own: None,
        standing: false,
        examples: false,
    };
    let Some(stall) = stall::confirm(&job.session, &peek) else {
        rec.sweep().await;
        return End::Cleared;
    };
    let fp = stall::fingerprint_for(&job.session, &peek, stall);
    // What it would have said to an earlier stall no longer stands.
    rec.moved_on_from(&fp).await;
    let now = now_ms();
    let replied = a.owner_replied_at(job.sid());
    let typed = owner_typed_at(&a, job.sid(), peek.last_user_at).await;
    if !a.owner_quiet(typed, replied, now) {
        let latest = typed.max(replied).unwrap_or(now);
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
    let mark = fp.clone();
    match db(&a, move |st| st.seen(&mark)).await {
        Ok(false) => {}
        Ok(true) => return End::Settled,
        Err(e) => {
            tracing::warn!(error = %e, "assistant: fingerprint store failed");
            return End::Retry(RETRY);
        }
    }
    let rec = Recorder {
        stall,
        fp: fp.clone(),
        own: own_question(&job.session, &peek, stall),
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
    // `_judging` keeps the session marked (and its pushes deferred) until the job ends,
    // through the send.
    let (mut verdict, standing, examples, _judging) = match judge(&state, &a, &job, stall).await {
        Ok(v) => v,
        Err(Fail::Offline) => return End::Retry(RETRY),
        Err(Fail::Paused(why)) => {
            // Held for the owner meanwhile, but not settled: judged when the budget returns.
            tracing::info!(session = job.sid(), why = %why, "assistant: budget paused");
            rec.held_for_now(&format!("couldn't judge: {why}"), job.level, job.care)
                .await;
            return End::Retry(BUDGET_RETRY);
        }
        Err(Fail::Why(why)) => {
            tracing::info!(session = job.sid(), why = %why, "assistant: couldn't judge");
            rec.couldnt(&format!("couldn't judge: {why}"), job.level, job.care)
                .await;
            return End::Settled;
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
        standing,
        examples,
        ..rec
    };
    // The owner may have changed the level (or taken the session) while the judge ran.
    match rec.decide_now(&verdict).await {
        Decided::Send {
            level, care, text, ..
        } => rec.send(level, care, &verdict, text, started).await,
        Decided::Done(end) => end,
    }
}

/// When the owner last typed in the session: the transcript's last message from a person,
/// unless it is the assistant's own reply (in the transcript at most [`SENT_SLACK_MS`] before
/// the send was noted, never after). Its sends are known
/// from memory, or after a restart from its sent items.
async fn owner_typed_at(a: &Arc<Assistant>, sid: &str, last_user_at: Option<u64>) -> Option<u64> {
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
        Some(sent) if (sent.saturating_sub(SENT_SLACK_MS)..=sent).contains(&at) => None,
        _ => Some(at),
    }
}

/// The stall `decide` acts on. A permission prompt is never answered, whatever the judge took it
/// for; and the judge may make a stall riskier than the detector found but never safer: a
/// low-risk kind (an offer, loose ends, a silent end, waiting) it names over a riskier one the
/// detector confirmed is ignored.
fn acting_stall(detected: StallKind, judged: StallKind) -> StallKind {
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
    /// Send `text` at this level and care, filed as `kind`.
    Send {
        level: Level,
        care: Care,
        kind: ItemKind,
        text: String,
    },
    /// Filed (or dropped) already.
    Done(End),
}

/// The session's level and care now, or `None` when it is the owner's (driving) or the store
/// cannot say.
async fn current(state: &FleetState, a: &Arc<Assistant>, job: &Job) -> Option<(Level, Care)> {
    let snap = state.snapshot();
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
    /// Fixed text, never the agent's error.
    Why(String),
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

/// How far back the judge's examples look.
const EXAMPLES_DAYS_MS: u64 = 60 * 24 * 3600 * 1000;

/// Run the judge in the session's own profile: its budget, rules and model.
async fn judge<'a>(
    state: &'a FleetState,
    a: &'a Arc<Assistant>,
    job: &'a Job,
    stall: StallKind,
) -> Result<(JudgeVerdict, bool, bool, Judging<'a>), Fail> {
    if !job.judges {
        return Err(Fail::Why("the agent cannot judge".into()));
    }
    let (a2, policy) = (a.clone(), job.policy.clone());
    let (rules, standing) =
        match tokio::task::spawn_blocking(move || a2.rules_for_judge(&policy)).await {
            Ok(Ok(rules)) => rules,
            _ => {
                tracing::warn!(profile = %job.policy.profile, "assistant: rules file unreadable");
                return Err(Fail::Why("the rules file is unreadable".into()));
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
    let examples_sent = !examples.is_empty();
    let timeout = a.cfg.judge_timeout;
    let command = Command::Judge {
        session_id: job.sid().to_string(),
        stall,
        rules,
        care: job.care,
        model: job.policy.model_for(job.care).map(str::to_owned),
        timeout_secs: Some(u32::try_from(timeout.as_secs()).unwrap_or(u32::MAX)),
        examples,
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
    let verdict = match result {
        Err(CallError::Enqueue(EnqueueError::Offline(_))) => Err(Fail::Offline),
        Err(CallError::Enqueue(EnqueueError::Unsupported(_))) => {
            Err(Fail::Why("the agent cannot judge".into()))
        }
        Err(CallError::Timeout) => Err(Fail::Why("the judge timed out".into())),
        Ok(r) if !r.ok => Err(Fail::Why("the judge failed".into())),
        Ok(r) => r
            .judge
            .ok_or_else(|| Fail::Why("the judge gave no verdict".into())),
    }?;
    Ok((verdict, standing, examples_sent, judging))
}

/// The session's own question: its `needs`, else its open question prompt, else the last
/// question it put to the owner in its text.
pub(crate) fn own_question(s: &FleetSession, peek: &Peek, stall: StallKind) -> Option<String> {
    let buried = || stall::owner_questions(&peek.said).pop();
    if stall == StallKind::BuriedAsk {
        return buried();
    }
    let nonblank = |t: &String| !t.trim().is_empty();
    s.info
        .needs
        .clone()
        .filter(nonblank)
        .or_else(|| {
            peek.question
                .as_ref()
                .and_then(|q| q.questions.first())
                .map(|q| q.question.clone())
                .filter(nonblank)
        })
        .or_else(buried)
}

/// Files a job's outcome as items and activity, in the session's own profile.
struct Recorder<'a> {
    state: &'a Arc<FleetState>,
    a: &'a Arc<Assistant>,
    job: &'a Job,
    stall: StallKind,
    fp: String,
    own: Option<String>,
    /// Whether the profile's rules file has a standing rule to cite: only then may a cited rule
    /// let a reply past the keyword screen.
    standing: bool,
    /// The judge was shown the owner's past answers: its verdict may lean on them, so it is
    /// never acted on at a level that sends.
    examples: bool,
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
    confidence: Option<crate::fleet::proto::Confidence>,
    always_ask: bool,
    decision_key: Option<String>,
    /// A would-reply: whether `safe` would have sent it too.
    safe_would_send: Option<bool>,
    /// The judge's brief for the owner, tidied.
    brief: Option<crate::fleet::proto::ItemBrief>,
}

impl Recorder<'_> {
    fn plain(&self, level: Level, care: Care, reason: &str) -> Draft {
        Draft {
            kind: ItemKind::Held,
            level,
            care,
            question: self.own.clone(),
            steps: Vec::new(),
            suggested_answers: Vec::new(),
            reply: None,
            reason: reason.to_string(),
            precedent: None,
            confidence: None,
            always_ask: self.stall == StallKind::Permission,
            decision_key: None,
            safe_would_send: None,
            brief: None,
        }
    }

    /// `watch` (or lowered to it): listed with the session's own question, nothing judged.
    async fn listed(&self, level: Level, care: Care) {
        self.record(self.plain(level, care, "listed for you")).await;
    }

    /// Held without a verdict (`reason` is fixed text).
    async fn couldnt(&self, reason: &str, level: Level, care: Care) {
        self.record(self.plain(level, care, reason)).await;
    }

    /// Held without a verdict for now (`reason` is fixed text), once per stall, and not marked
    /// seen: the stall is judged when it can be. Once means once: a placeholder the owner
    /// dismissed is not filed (nor pushed) again on the next retry.
    async fn held_for_now(&self, reason: &str, level: Level, care: Care) {
        let (sid, fp) = (self.job.sid().to_string(), self.fp.clone());
        let filed = db(self.a, move |st| st.has_item_for(&sid, &fp)).await;
        if !matches!(filed, Ok(true)) {
            self.file(self.plain(level, care, reason), false).await;
        }
    }

    async fn judged(
        &self,
        kind: ItemKind,
        level: Level,
        care: Care,
        v: &JudgeVerdict,
        reason: String,
        reply: Option<String>,
    ) {
        self.record(Draft {
            kind,
            question: v.owner_question.clone().or_else(|| self.own.clone()),
            steps: v.steps.clone(),
            suggested_answers: v.suggested_answers.clone(),
            reason,
            precedent: v.precedent.clone(),
            confidence: Some(v.confidence),
            always_ask: v.ask_type.always_ask() || self.stall == StallKind::Permission,
            decision_key: Some(v.decision_key.clone()),
            safe_would_send: (kind == ItemKind::WouldReply)
                .then(|| act::safe_would_send(v, care, self.own.as_deref())),
            brief: v
                .brief
                .clone()
                .tidy(
                    matches!(kind, ItemKind::Held | ItemKind::WouldHold),
                    &v.suggested_answers,
                )
                .map(|mut b| {
                    // A would-reply recommends the reply it would have sent, word for word:
                    // the one that passed the screen.
                    if kind == ItemKind::WouldReply {
                        b.recommend_reply.clone_from(&reply);
                    }
                    b
                }),
            reply,
            ..self.plain(level, care, "")
        })
        .await;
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
        let (action, kind) = act::decide_with(v, level, care, self.own.as_deref(), self.standing);
        match action {
            Action::Send { text } => {
                return Decided::Send {
                    level,
                    care,
                    kind,
                    text,
                }
            }
            Action::Hold { reason } => {
                let reason = format!("{reason}: {}", v.reason);
                self.judged(kind, level, care, v, reason, v.reply.clone())
                    .await;
            }
            Action::Nothing if kind == ItemKind::WouldReply => {
                self.judged(kind, level, care, v, v.reason.clone(), v.reply.clone())
                    .await;
            }
            Action::Nothing => {
                // Looked at again after a raise: the item stays (what it is about is still
                // there), at the new level and with why it is left, so the look shows.
                self.relevel(level, &v.reason).await;
                self.note("left", format!("Nothing to do: {}", v.reason), true)
                    .await;
            }
        }
        Decided::Done(End::Settled)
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
    async fn send(
        &self,
        level: Level,
        care: Care,
        v: &JudgeVerdict,
        text: String,
        started: u64,
    ) -> End {
        let sid = self.job.sid();
        let fresh = self
            .state
            .snapshot()
            .sessions
            .into_iter()
            .find(|s| s.info.session_id == sid && s.info.automated.is_none());
        let same = match fresh {
            None => Some(false),
            Some(s) => peek(self.state, self.job)
                .await
                .map(|p| stall::fingerprint_for(&s, &p, self.stall) == self.fp),
        };
        match same {
            Some(true) => {}
            Some(false) => return self.moved_on().await,
            None => {
                let reason = "couldn't check the session before sending".to_string();
                self.judged(ItemKind::Held, level, care, v, reason, Some(text))
                    .await;
                return End::Settled;
            }
        }
        let (level, care, kind, text) = match self.decide_now(v).await {
            Decided::Send {
                level,
                care,
                kind,
                text,
            } => (level, care, kind, text),
            Decided::Done(end) => return end,
        };
        // Last, right before sending: an owner reply from a view since the job began, even one
        // made while the level was read again, wins.
        if self.a.owner_replied_at(sid).is_some_and(|at| at >= started) {
            return self.moved_on().await;
        }
        // Marked before it goes, so a restart can never send it twice.
        let fp = self.fp.clone();
        if let Err(e) = db(self.a, move |st| st.mark_seen(&fp, now_ms())).await {
            tracing::warn!(error = %e, "assistant: fingerprint store failed; not sent");
            return End::Retry(RETRY);
        }
        let command = Command::Reply {
            session_id: sid.to_string(),
            text: text.clone(),
            images: Vec::new(),
        };
        let sent = self
            .state
            .call(
                self.job.machine(),
                command,
                self.state.settings.command_wait,
            )
            .await;
        let failed = match &sent {
            Ok(r) if r.ok => None,
            Err(CallError::Timeout) => Some("the reply may not have been delivered"),
            _ => Some("couldn't send the reply"),
        };
        if let Some(reason) = failed {
            tracing::warn!(session = sid, "assistant: reply not confirmed; held");
            self.judged(ItemKind::Held, level, care, v, reason.into(), Some(text))
                .await;
            return End::Settled;
        }
        self.a.note_sent(sid, now_ms());
        tracing::info!(session = sid, kind = ?kind, level = level.as_str(), "assistant: replied");
        self.judged(kind, level, care, v, v.reason.clone(), Some(text))
            .await;
        End::Settled
    }

    /// This stall's open items filed below `level`, left to the owner at it: one held for the
    /// owner stands at `level` now, with `reason`; what it would have said at the lower level
    /// no longer stands and is closed.
    async fn relevel(&self, level: Level, reason: &str) {
        let (sid, fp) = (self.job.sid().to_string(), self.fp.clone());
        let why = reason.to_string();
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

    /// Close the session's open would-replies made for a stall other than `fp`: the session
    /// moved on from it (an owner who answered through a view had it compared first).
    async fn moved_on_from(&self, fp: &str) {
        let fp = fp.to_string();
        self.close_where(move |i| i.kind == ItemKind::WouldReply && i.fingerprint != fp)
            .await;
    }

    /// Close the session's open items about a stall that `pick` keeps.
    async fn close_where(&self, pick: impl Fn(&Item) -> bool + Send + 'static) {
        let sid = self.job.sid().to_string();
        let store_text = self.job.policy.store_text;
        let now = now_ms();
        let closed = db(self.a, move |st| {
            let mut closed = 0;
            for item in st.open_items_for_session(&sid)? {
                if about_a_stall(item.kind)
                    && pick(&item)
                    && resolve_without_you(st, &item, store_text, now)?
                {
                    closed += 1;
                }
            }
            Ok(closed)
        })
        .await;
        match closed {
            Ok(0) => {}
            Ok(_) => {
                self.a.changed();
                self.state.bump();
            }
            Err(e) => tracing::warn!(error = %e, "assistant: sweep failed"),
        }
    }

    /// An activity entry with no item; `settles` when it is the stall's outcome (marked seen).
    async fn note(&self, kind: &'static str, text: String, settles: bool) {
        let s = &self.job.session.info;
        let entry = ActivityEntry {
            at: now_ms(),
            profile: self.job.policy.profile.clone(),
            session_id: Some(s.session_id.clone()),
            project: Some(super::repo_project(&s.project)),
            kind: kind.into(),
            text,
            item_id: None,
            by_owner: false,
            text_stored: self.job.policy.store_text,
        };
        let fp = settles.then(|| self.fp.clone());
        let at = entry.at;
        if let Err(e) = db(self.a, move |st| {
            if let Some(fp) = fp {
                st.mark_seen(&fp, at)?;
            }
            st.log(&entry)
        })
        .await
        {
            tracing::warn!(error = %e, "assistant: activity not stored");
        }
        self.a.changed();
        self.state.bump();
    }

    /// Store the item (its text in memory only when the profile keeps none), replacing the
    /// session's older open held items, and log it. The stall is marked seen: filed for good.
    async fn record(&self, d: Draft) {
        self.file(d, true).await;
    }

    /// [`Recorder::record`]; `settles` marks the stall seen.
    async fn file(&self, d: Draft, settles: bool) {
        let s = &self.job.session;
        let store_text = self.job.policy.store_text;
        let now = now_ms();
        // Loose ends that ask nothing (a PR up for review) are to check, not a question.
        let to_check = matches!(d.kind, ItemKind::Held | ItemKind::WouldHold)
            && self.stall == StallKind::LooseEnds
            && d.question.as_deref().is_none_or(|q| q.trim().is_empty());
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
            stall: self.stall,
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
            created_at: now,
        });
        let (label, line) = activity_of(&item);
        let (kind, level) = (item.kind, item.level);
        // A new held item at `safe` or above is the push that needs the owner (the generic one
        // was deferred); a watch or shadow item never is, nor one only to check.
        let pushes = kind == ItemKind::Held && level.sends() && !item.to_check;
        let stored = db(self.a, move |st| {
            // The session's newest stall replaces what was held, or would have been said, for
            // an earlier one: one item per session stands for where it is now.
            for old in st.open_items_for_session(&item.session_id)? {
                if about_a_stall(old.kind) {
                    resolve_without_you(st, &old, store_text, now)?;
                }
            }
            let id = st.insert_item(&item)?;
            // Filed: this stall is not looked at again (not after a restart either).
            if settles {
                st.mark_seen(&item.fingerprint, now)?;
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
            Ok(id)
        })
        .await;
        match stored {
            Ok(id) => {
                if let Some(text) = text {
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
                // went for this stall. The claim on the session's generic push ends here; the
                // push is sent off the job's path, so a slow FCM never holds the loop.
                // Held again after a raise, the claim says whether this stall had its needs-input
                // push already (the push path notes every one it sends).
                if pushes && self.a.note_held(self.job.sid()) {
                    let state = self.state.clone();
                    let (sid, name) = (self.job.sid().to_string(), display_name(&self.job.session));
                    tokio::spawn(async move { push::held(&state, &sid, &name).await });
                }
            }
            Err(e) => tracing::warn!(error = %e, "assistant: item not stored"),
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
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use pooltime_plugin::Peek;

    use crate::config::{AssistantCfg, Care, Level, ProfileCfg};
    use crate::fleet::proto::{
        capability, Activity, ActivityKind, AskType, Command, CommandResult, Confidence,
        FleetSession, JudgeVerdict, MachineReport, ProfileInfo, SessionInfo, SessionSetting,
        SessionState, StallKind, Verdict,
    };
    use crate::fleet::server::assistant::claims::Claim;
    use crate::fleet::server::assistant::store::{
        Item, ItemKind, Outcome, Resolution, Scope, Setting,
    };
    use crate::fleet::server::assistant::{rules, stall, Assistant};
    use crate::fleet::server::auth::FleetAuth;
    use crate::fleet::server::{FleetState, Settings};
    use crate::util::now_ms;

    const ALL: &[&str] = &[capability::PEEK, capability::REPLY, capability::JUDGE];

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
        FleetState::new(auth, settings)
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
            brief: Default::default(),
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
            let fp = stall::fingerprint(&fleet_session(&state, "s1"), &the_peek(REGION));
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
        let fp = stall::fingerprint(&fleet_session(&state, "s1"), &the_peek(REGION));
        assert!(a(&state).store().seen(&fp).unwrap());
    }

    #[tokio::test]
    async fn owner_replied_recently_waits() {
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
                judged(verdict(Verdict::Reply, Confidence::High, Some("B"))),
            ),
        );
        a(&state).owner_replied("s1", now_ms());
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.peeks(), 1);
        assert!(f.judges().is_empty());
        assert!(open(&state).is_empty());
        let fp = stall::fingerprint(&fleet_session(&state, "s1"), &the_peek(REGION));
        assert!(
            !a(&state).store().seen(&fp).unwrap(),
            "not marked while waiting"
        );
        // Nothing new is looked at until the quiet period is over.
        run(&mut sup, &state).await;
        assert_eq!(f.peeks(), 1);
        // Quiet for longer than the period: it goes ahead.
        a(&state).owner_replied("s1", now_ms() - 11 * 60 * 1000);
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.judges().len(), 1);
        assert_eq!(f.replies().len(), 1);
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

    /// A cited rule lets autopilot at relaxed care past the keyword screen only when the profile
    /// has standing rules the server can see: a judge cannot cite a rule that isn't there.
    #[tokio::test]
    async fn a_cited_rule_passes_the_keyword_screen_only_with_standing_rules() {
        for (rules, sends) in [(rules::TENANT_SEED, false), (rules::SEED, true)] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet_in(d.path(), on());
            level(&state, "default", "o/shop", Level::Autopilot, Care::Relaxed);
            let path = a(&state).rules_path("default").unwrap();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, rules).unwrap();
            report_default(
                &state,
                vec![blocked("s1", "default", "o/shop", "Which region?")],
            );
            let mut v = verdict(Verdict::Reply, Confidence::High, Some("Merge it."));
            v.rule_cited = true;
            let f = fake(&state, "m1", answers(REGION, judged(v)));
            let mut sup = Supervisor::new(a(&state).clone());
            run(&mut sup, &state).await;
            assert_eq!(f.replies().len(), usize::from(sends), "sends: {sends}");
            if !sends {
                let items = open(&state);
                assert_eq!(items.len(), 1);
                assert!(items[0].reason.starts_with("keyword screen: merge"));
            }
        }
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
        let _f = fake(&state, "m1", answers(REGION, ok()));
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
        let _f = fake(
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
        let offer = st.insert_item(&held(StallKind::Offer)).unwrap();
        report_default(&state, vec![done("s1", "o/shop")]);
        let f = fake(&state, "m1", answers(&["Merged."], ok()));
        let mut sup = Supervisor::new(a(&state).clone());
        run(&mut sup, &state).await;
        assert_eq!(f.peeks(), 0, "not ripe yet");
        let resolution = |id| st.item(id).unwrap().unwrap().resolution;
        assert_eq!(resolution(question), Some(Resolution::ResolvedWithoutYou));
        assert_eq!(resolution(offer), None, "the transcript check decides");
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
        assert!(rules.contains("Merge my own PRs"));
        assert_eq!((*care, model.as_deref()), (Care::Normal, Some("sonnet")));
        let (rules, care, model) = &judges["s2"];
        assert!(
            !rules.contains("Merge my own PRs"),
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
        assert_eq!(text.reply.as_deref(), Some("WORKSECRET-REPLY"));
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
                "profiles",
                "tunnel",
                "weights",
                "attach",
                "home_folder",
                "session_model",
                "respawn",
                "ssh",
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
            assert_eq!(a(&state).push_claim("s-watch"), None);
            assert_eq!(a(&state).push_claim("s-shadow"), None);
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

    /// The assistant is waiting on a judge that never runs (the owner just replied from a view,
    /// so it keeps quiet): the claim ends at its deadline and the generic push goes late, once.
    #[tokio::test]
    async fn a_judge_that_never_runs_lets_the_generic_push_go_late_once() {
        let fcm = fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let ids = [SAFE];
        let (state, mut sup) = pushing_fleet(d.path(), &fcm, on(), &ids).await;
        a(&state).set_claim_slack(Duration::from_millis(1500));
        let f = fake(&state, "m1", holds());
        a(&state).owner_replied("s-safe", now_ms());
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
            let _f = fake(&state, "m1", holds());
            a(&state).owner_replied("s-safe", now_ms());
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
        let f = fake(&state, "m1", holds());
        a(&state).owner_replied("s-safe", now_ms());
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
        let f = fake(&state, "m1", holds());
        a(&state).owner_replied("s-safe", now_ms());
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
}
