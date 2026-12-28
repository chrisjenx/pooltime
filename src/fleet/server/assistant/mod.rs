//! The assistant that supervises sessions: its persistence, levels, stall detection, acting
//! rules, rules files, budgets, and the loop ([`run`]) that ties them together. [`Assistant`] is
//! the handle the fleet server holds while the assistant is on.

pub mod act;
pub mod budget;
pub mod claims;
pub mod closing;
pub mod dialogs;
pub mod grounds;
pub mod levels;
pub mod rules;
pub mod run;
pub mod sent;
pub mod stall;
pub mod store;
pub mod summary;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use self::budget::Budgets;
use self::claims::{Claim, Claims, Fate};
use self::grounds::Proof;
use self::rules::{Rules, RulesSet};
use self::stall::Gate;
use self::store::{ActivityEntry, AssistantStore, Scope, Setting};
use super::Settings;
use crate::config::{AssistantCfg, Care, Level, ProfilePolicy};
use crate::fleet::proto::{
    server_capability, AssistantBrief, FleetSession, JudgeVerdict, MachineAssistant,
    ProjectSummary, SessionSetting, Snapshot,
};
use crate::util::now_ms;

/// The text of an item whose profile keeps none in `fleet.db` (`store_text` off). Held in memory
/// only, so it is gone after a restart; the routes then fetch the question live with a peek.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ItemText {
    pub name: String,
    pub question: Option<String>,
    pub steps: Vec<String>,
    pub suggested_answers: Vec<String>,
    pub reply: Option<String>,
    pub reason: String,
    pub precedent: Option<String>,
    pub decision_key: Option<String>,
    pub brief: Option<crate::fleet::proto::ItemBrief>,
    pub looks: Vec<crate::fleet::looks::Look>,
    pub asked: Option<store::AskedOf>,
    /// The session's newest message since ([`SinceAsked::newest`](crate::fleet::proto::SinceAsked)).
    pub newest: Option<String>,
    /// Unix milliseconds the item was made (texts go with the retention).
    pub created_at: u64,
}

/// Where a project was last said to stand.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Standing {
    /// `None` after a restart for a profile that keeps no text.
    pub text: Option<ProjectSummary>,
    /// When what it was written from was read (Unix ms).
    pub at: u64,
    /// Something it would say changed since.
    pub stale: bool,
}

/// What the loop last worked out, plus the live state the routes and pushes read.
#[derive(Default)]
struct Shared {
    /// Bumps on every change a view would refetch for.
    version: u64,
    /// Open items waiting on the owner, per profile.
    needs_you: BTreeMap<String, u32>,
    /// Sessions at `shadow` or above, with their level.
    levels: BTreeMap<String, Level>,
    paused: bool,
    /// The open items that will be read again for what they lack.
    rereads: BTreeSet<i64>,
    /// Sessions being judged now, with the level they were judged at.
    judging: BTreeMap<String, Level>,
    /// When the owner last replied to a session from a view (Unix ms).
    owner_replied: HashMap<String, u64>,
    /// The last of those that was no answer to an item.
    owner_wrote: HashMap<String, u64>,
    /// When they last answered each item of a session from a view, by the item's fingerprint.
    owner_answered: HashMap<String, HashMap<String, u64>>,
    /// When the assistant last sent a reply to a session (Unix ms).
    sent: HashMap<String, u64>,
    texts: HashMap<i64, ItemText>,
    /// Items that closed because their session went on, and what the owner said there is to be read
    /// ([`Assistant::went_on`]).
    went_on: Vec<i64>,
    /// By profile and project.
    standings: BTreeMap<(String, String), Standing>,
    /// Items an owner action is sending a reply for now ([`Assistant::claim`]).
    acting: HashSet<i64>,
    /// Sessions whose generic needs-input push is held back ([`claims`]).
    push_claims: Claims,
    /// A claim lasts `grace` plus this long from the first suspicion (60 s), unless a judge is
    /// in flight for the session then.
    claim_slack_ms: u64,
}

/// The store notes the day's run count of each profile is kept under (`runs/<profile>`).
const RUNS_NOTE: &str = "runs/";
/// The same for its project summaries.
const SUMMARIES_NOTE: &str = "summaries/";

/// How much longer than `grace` a claim holds a push back.
const CLAIM_SLACK_MS: u64 = 60_000;

/// The supervising assistant's handle: its store, per-profile rules and budgets, and the summary
/// the loop keeps for snapshots and agents.
pub struct Assistant {
    dir: PathBuf,
    cfg: AssistantCfg,
    store: AssistantStore,
    rules: Mutex<RulesSet>,
    /// Behind an async lock: a refresh reads the pool across an await.
    budgets: tokio::sync::Mutex<Budgets>,
    /// Only its `owner_quiet` is used (the loop keeps the grace clocks).
    quiet: Gate,
    shared: Mutex<Shared>,
    /// What the loop has the lines of the owner's messages hashed with: made at each start, kept
    /// nowhere.
    pub(crate) salt: String,
    /// The deliveries that could not be recorded ([`Assistant::recovered`]); `None` when all were.
    /// [`LOST`] in the folder has them across a restart.
    deliveries_lost: Mutex<Option<Vec<LostDelivery>>>,
    /// Wakes the loop ([`Assistant::bump`]).
    wake: tokio::sync::Notify,
}

/// When the owner had last replied to a session, and to one item of it, before an answer was noted
/// ([`Assistant::owner_answered`]).
#[derive(Clone, Copy, Debug)]
pub struct RepliedBefore {
    session: Option<u64>,
    item: Option<u64>,
}

/// The file with the deliveries that were not recorded.
const LOST: &str = "deliveries-lost";

/// A delivery the store could not take: what it would have kept of it, never the words.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct LostDelivery {
    session_id: String,
    at: u64,
    lines: Vec<String>,
}

/// The deliveries in the file at `path`: `None` without one. One that doesn't read (an older
/// version's is empty) still says that some were lost.
fn lost_deliveries(path: &Path) -> Option<Vec<LostDelivery>> {
    match std::fs::read(path) {
        Ok(b) => Some(serde_json::from_slice(&b).unwrap_or_default()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => Some(Vec::new()),
    }
}

/// Why a project gets no summary now.
pub(crate) enum NoSummary {
    /// None of the profile's do (fixed text).
    Profile(String),
    /// Those left today are kept for projects that had fewer.
    Project,
}

/// The stored settings a level is resolved from.
pub(crate) struct Lookup {
    settings: HashMap<Scope, Setting>,
    paused: bool,
}

impl Lookup {
    /// Every setting and the pause flag.
    pub(crate) fn all(store: &AssistantStore) -> anyhow::Result<Lookup> {
        Ok(Lookup {
            settings: store.settings()?.into_iter().collect(),
            paused: store.paused()?,
        })
    }

    /// Only what `s` under `policy` needs.
    fn of(
        store: &AssistantStore,
        s: &FleetSession,
        policy: &ProfilePolicy,
    ) -> anyhow::Result<Self> {
        let mut settings = HashMap::new();
        for scope in [session_scope(s), project_scope(s, policy)] {
            if let Some(v) = store.setting(&scope)? {
                settings.insert(scope, v);
            }
        }
        Ok(Lookup {
            settings,
            paused: store.paused()?,
        })
    }

    pub(crate) fn paused(&self) -> bool {
        self.paused
    }

    /// The session's level and care ([`levels::resolve`]).
    pub(crate) fn resolve(&self, s: &FleetSession, policy: &ProfilePolicy) -> (Level, Care) {
        levels::resolve(
            self.settings.get(&session_scope(s)),
            self.settings.get(&project_scope(s, policy)),
            policy,
            self.paused,
        )
    }

    /// Whether the owner set this session to `off`, themselves or by its project or its profile's
    /// default. Not when only the profile's cap makes it so: a profile whose settings can't be
    /// read for one report counts as not pooled in it, and is capped at `off`.
    pub(crate) fn switched_off(&self, s: &FleetSession, policy: &ProfilePolicy) -> bool {
        let session = self.settings.get(&session_scope(s));
        let project = self.settings.get(&project_scope(s, policy));
        levels::chosen(session, project, policy) == Level::Off
    }

    /// The project's own level, without a session override or the pause: what a suggestion is
    /// about.
    pub(crate) fn project_level(
        &self,
        profile: &str,
        project: &str,
        policy: &ProfilePolicy,
    ) -> Level {
        let scope = Scope::Project {
            profile: profile.to_string(),
            project: project.to_string(),
        };
        levels::resolve(None, self.settings.get(&scope), policy, false).0
    }

    /// When the project's own setting was last changed (0 when it has none).
    pub(crate) fn project_set_at(&self, profile: &str, project: &str) -> u64 {
        let scope = Scope::Project {
            profile: profile.to_string(),
            project: project.to_string(),
        };
        self.settings.get(&scope).map_or(0, |s| s.set_at)
    }
}

fn session_scope(s: &FleetSession) -> Scope {
    Scope::Session(s.info.session_id.clone())
}

fn project_scope(s: &FleetSession, policy: &ProfilePolicy) -> Scope {
    Scope::Project {
        profile: policy.profile.clone(),
        project: repo_project(&s.info.project),
    }
}

/// The project the assistant files a session under: `owner/repo` for a GitHub checkout, so a
/// session in a worktree, on another branch or in a folder of the repo shares its repo's level,
/// figures and suggestions. A folder outside GitHub (`~/…` or `/…`) is its own project.
pub(crate) fn repo_project(project: &str) -> String {
    if project.starts_with('~') || project.starts_with('/') {
        return project.to_string();
    }
    let mut parts = project.splitn(3, '/');
    match (parts.next(), parts.next()) {
        (Some(owner), Some(repo)) if !owner.is_empty() && !repo.is_empty() => {
            format!("{owner}/{repo}")
        }
        _ => project.to_string(),
    }
}

/// Whether `project` is a folder of a session's own: one started with no project runs in
/// `<sessions_root>/<yyyy-mm-dd>-<name>-<8 hex>` (`[cleanup] sessions_root`), which says nothing of
/// what it works on.
pub(crate) fn own_folder(project: &str) -> bool {
    if !project.starts_with(['~', '/']) {
        return false;
    }
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    let made = |name: &str| {
        let mut p = name.splitn(4, '-');
        let mut next = || p.next().unwrap_or_default();
        let dated = digits(next(), 4) && digits(next(), 2) && digits(next(), 2);
        let id = next().rsplit_once('-').map_or("", |(_, id)| id);
        dated && id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit())
    };
    let parts: Vec<&str> = project.split('/').collect();
    let under = |w: &[&str]| w[0] == "pooltime-sessions" && !w[1].is_empty();
    parts.windows(2).any(under) || parts.iter().any(|p| made(p))
}

impl Assistant {
    /// The assistant with its tables in the `fleet.db` beside `dir` and its files under `dir`.
    pub fn open(cfg: &AssistantCfg, dir: &Path) -> anyhow::Result<Assistant> {
        let store = AssistantStore::open(&db_path(dir), dir)?;
        store.deliveries_from(now_ms())?;
        // Today's judge and compare runs, so a restart does not reset the daily cap.
        let counts = store.notes_under(RUNS_NOTE)?.into_iter().collect();
        let summaries = store.notes_under(SUMMARIES_NOTE)?.into_iter().collect();
        // Not current until the loop has looked.
        let standings = store.summaries()?.into_iter().map(|s| {
            let standing = Standing {
                text: s.text,
                at: s.at,
                stale: true,
            };
            ((s.profile, s.project), standing)
        });
        let standings = standings.collect();
        Ok(Assistant {
            dir: dir.to_path_buf(),
            cfg: cfg.clone(),
            store,
            rules: Mutex::new(RulesSet::new(dir)),
            budgets: tokio::sync::Mutex::new(Budgets::with_counts(cfg, counts, summaries)),
            quiet: Gate::new(cfg.grace, cfg.owner_quiet),
            salt: format!(
                "{:016x}{:016x}",
                rand::random::<u64>(),
                rand::random::<u64>()
            ),
            shared: Mutex::new(Shared {
                claim_slack_ms: CLAIM_SLACK_MS,
                standings,
                ..Shared::default()
            }),
            deliveries_lost: Mutex::new(lost_deliveries(&dir.join(LOST))),
            wake: tokio::sync::Notify::new(),
        })
    }

    /// The assistant the server's settings ask for: `None` when it is off, has no folder, or
    /// cannot open its store (logged; the server runs on without it).
    pub(crate) fn from_settings(settings: &Settings) -> Option<Assistant> {
        if !settings.assistant.enabled {
            return None;
        }
        let Some(dir) = &settings.assistant_dir else {
            tracing::warn!("assistant enabled but the fleet server has no folder for it; off");
            return None;
        };
        match Assistant::open(&settings.assistant, dir) {
            Ok(a) => Some(a),
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "assistant store unavailable; off");
                None
            }
        }
    }

    fn shared(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn cfg(&self) -> &AssistantCfg {
        &self.cfg
    }

    pub fn store(&self) -> &AssistantStore {
        &self.store
    }

    /// Every profile's judge and compare budget, as the loop keeps it.
    pub(crate) fn budgets(&self) -> &tokio::sync::Mutex<Budgets> {
        &self.budgets
    }

    /// Check and count one judge or compare run of `policy`'s profile at `now`, in one step (so
    /// runs side by side cannot both take the last one), and keep the day's count in the store.
    /// `Err` with fixed text when the budget is paused.
    pub(crate) async fn take_run(
        &self,
        policy: &ProfilePolicy,
        now: time::OffsetDateTime,
    ) -> Result<(), String> {
        let mut budgets = self.budgets.lock().await;
        let budget = budgets.for_profile(policy);
        if let budget::Allowance::Paused { why } = budget.check(now) {
            return Err(why);
        }
        let count = budget.ran(now);
        // Written under the lock, so the counts reach the store in order.
        self.keep_count(RUNS_NOTE, &policy.profile, count).await;
        Ok(())
    }

    /// Give back a run [`Assistant::take_run`] counted at `now` that never went out.
    pub(crate) async fn refund_run(&self, policy: &ProfilePolicy, now: time::OffsetDateTime) {
        let mut budgets = self.budgets.lock().await;
        let count = budgets.for_profile(policy).refund(now);
        self.keep_count(RUNS_NOTE, &policy.profile, count).await;
    }

    /// [`Assistant::take_run`] for a project summary, by its own cap; the project had `own` today.
    pub(crate) async fn take_summary(
        &self,
        policy: &ProfilePolicy,
        own: u32,
        now: time::OffsetDateTime,
    ) -> Result<(), NoSummary> {
        let mut budgets = self.budgets.lock().await;
        let budget = budgets.for_profile(policy);
        if let budget::Allowance::Paused { why } = budget.check_summary(now) {
            return Err(NoSummary::Profile(why));
        }
        if budget.kept_for_others(now, own) {
            return Err(NoSummary::Project);
        }
        let count = budget.summarised(now);
        self.keep_count(SUMMARIES_NOTE, &policy.profile, count)
            .await;
        Ok(())
    }

    /// Give back a run [`Assistant::take_summary`] counted at `now` that never went out.
    pub(crate) async fn refund_summary(&self, policy: &ProfilePolicy, now: time::OffsetDateTime) {
        let mut budgets = self.budgets.lock().await;
        let count = budgets.for_profile(policy).refund_summary(now);
        self.keep_count(SUMMARIES_NOTE, &policy.profile, count)
            .await;
    }

    async fn keep_count(&self, note: &str, profile: &str, count: String) {
        let (store, key) = (self.store.clone(), format!("{note}{profile}"));
        let kept = tokio::task::spawn_blocking(move || store.set_note(&key, &count)).await;
        if !matches!(kept, Ok(Ok(()))) {
            tracing::warn!("assistant: the day's run count was not kept");
        }
    }

    /// Where the profile's rules file is (or will be, once a judge run seeds it); `None` for a
    /// profile id that can have none.
    pub(crate) fn rules_path(&self, profile: &str) -> Option<PathBuf> {
        self.rules
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .path_for(profile)
    }

    /// Mark item `id` as having an owner action under way; false when one already is.
    pub(crate) fn claim(&self, id: i64) -> bool {
        self.shared().acting.insert(id)
    }

    pub(crate) fn release(&self, id: i64) {
        self.shared().acting.remove(&id);
    }

    /// The owner paused or resumed: the brief and agents' summaries say so at once, before the
    /// loop's next pass.
    pub(crate) fn note_paused(&self, paused: bool) {
        let mut sh = self.shared();
        if sh.paused != paused {
            sh.paused = paused;
            sh.version = sh.version.wrapping_add(1);
        }
    }

    /// The policy of the session's profile, pooled when its machine says that profile runs on
    /// the pool. A session that names no profile is of its machine's default profile; only an
    /// older agent that reports no profiles at all gets the open policy of `None`.
    pub fn policy_for(&self, s: &FleetSession, snap: &Snapshot) -> ProfilePolicy {
        let profiles = snap
            .machines
            .iter()
            .find(|m| m.name == s.machine)
            .map_or(&[][..], |m| &m.profiles[..]);
        match s.info.profile.as_deref() {
            Some(id) => {
                let pooled = profiles.iter().any(|p| p.id == id && p.pooled);
                self.cfg.policy(Some(id), pooled)
            }
            None if profiles.is_empty() => self.cfg.policy(None, false),
            None => match profiles.iter().find(|p| p.default) {
                Some(p) => self.cfg.policy(Some(&p.id), p.pooled),
                // Profiles but none marked default: closed rather than guessed open.
                None => self.cfg.policy(Some("default"), false),
            },
        }
    }

    /// The session's level and care now. A store that cannot be read gives `off`: nothing is
    /// read or sent on a guess.
    pub fn setting_for(&self, s: &FleetSession, snap: &Snapshot) -> (Level, Care) {
        let policy = self.policy_for(s, snap);
        match Lookup::of(&self.store, s, &policy) {
            Ok(l) => l.resolve(s, &policy),
            Err(e) => {
                tracing::warn!(error = %e, "assistant settings unreadable; treating as off");
                (Level::Off, policy.default_care)
            }
        }
    }

    /// The owner replied to the session from a view at `at_ms`: the assistant keeps quiet there
    /// for the quiet period.
    pub fn owner_replied(&self, session_id: &str, at_ms: u64) {
        let mut sh = self.shared();
        sh.owner_replied.insert(session_id.to_string(), at_ms);
        sh.owner_wrote.insert(session_id.to_string(), at_ms);
    }

    /// [`Assistant::owner_replied`], as the answer to the item with the fingerprint `item`. Says what
    /// was noted before, for [`Assistant::take_back_reply`].
    pub fn owner_answered(&self, session_id: &str, at_ms: u64, item: &str) -> RepliedBefore {
        let mut sh = self.shared();
        let session = sh.owner_replied.insert(session_id.to_string(), at_ms);
        let answers = sh.owner_answered.entry(session_id.to_string());
        let item = answers.or_default().insert(item.to_string(), at_ms);
        RepliedBefore { session, item }
    }

    /// When the owner last replied to the session, but for an answer to another item than the
    /// question `about`: that says nothing of it.
    pub(crate) fn owner_replied_on(&self, session_id: &str, about: &str) -> Option<u64> {
        let sh = self.shared();
        let its = sh.owner_answered.get(session_id).and_then(|a| a.get(about));
        its.max(sh.owner_wrote.get(session_id)).copied()
    }

    /// When the owner last answered another item of the session than `about`, from a view.
    pub(crate) fn owner_answered_another(&self, session_id: &str, about: &str) -> Option<u64> {
        let sh = self.shared();
        let all = sh.owner_answered.get(session_id)?.iter();
        all.filter(|(item, _)| *item != about)
            .map(|(_, at)| *at)
            .max()
    }

    /// What the open item `i` asks, in the words there are for it.
    pub(crate) fn asks_of(&self, i: &store::Item) -> Vec<String> {
        let i = self.with_text(i.clone());
        let its = i.asked.as_ref();
        let text = its.and_then(|k| stall::question_of(&k.text));
        let dialog = its.into_iter().flat_map(|k| &k.dialog);
        let dialog = dialog.map(|q| q.question.clone());
        i.question
            .clone()
            .into_iter()
            .chain(text)
            .chain(dialog)
            .collect()
    }

    /// The answer to `item` noted at `at_ms` was refused before it went anywhere: as it was
    /// `before`. An answer to it from before that may have arrived.
    pub(crate) fn take_back_reply(
        &self,
        session_id: &str,
        item: &str,
        at_ms: u64,
        before: RepliedBefore,
    ) {
        let back = |all: &mut HashMap<String, u64>, key: &str, before: Option<u64>| {
            if all.get(key) == Some(&at_ms) {
                match before {
                    Some(b) => all.insert(key.to_owned(), b),
                    None => all.remove(key),
                };
            }
        };
        let mut sh = self.shared();
        if let Some(answers) = sh.owner_answered.get_mut(session_id) {
            back(answers, item, before.item);
        }
        back(&mut sh.owner_replied, session_id, before.session);
    }

    pub(crate) fn owner_replied_at(&self, session_id: &str) -> Option<u64> {
        self.shared().owner_replied.get(session_id).copied()
    }

    /// When the assistant last sent the session a reply, as this run of the server knows it.
    pub(crate) fn sent_at(&self, session_id: &str) -> Option<u64> {
        self.shared().sent.get(session_id).copied()
    }

    /// How long a judge in flight for `session_id` may still run past a claim's deadline.
    fn judge_extension(&self, judging: &BTreeMap<String, Level>, session_id: &str) -> Option<u64> {
        judging.contains_key(session_id).then(|| {
            let ext = self.cfg.judge_timeout + run::JUDGE_SLACK;
            u64::try_from(ext.as_millis()).unwrap_or(u64::MAX)
        })
    }

    fn claim_view(&self, sh: &Shared, session_id: &str, now: u64) -> Option<claims::View> {
        sh.push_claims.state(
            session_id,
            now,
            self.judge_extension(&sh.judging, session_id),
        )
    }

    /// The assistant may answer this session itself, so a generic "needs input" push would be
    /// early. True while its claim is active (from the first pass that suspects a stall at
    /// `safe` or above, until it holds or replies, lets go, or its deadline passes; a judge in
    /// flight at the deadline keeps it until it ends). Before a pass has looked at a session, or
    /// when its claim is about an older stall, the levels of the last pass stand in: at `safe`
    /// or above, the claim is expected. Also true while the session is being judged, and within
    /// the grace after a reply.
    ///
    /// `clear_ms`, for the push of a wait the push path just saw begin, is when it last saw the
    /// session not waiting (stamped at or after that read). A claim that [`claims::View::covers`]
    /// that wait decides the push even when it ended before the push path got to it: the pass
    /// may find the stall and the assistant answer it before the push path looks again. `None`
    /// asks about no wait in particular (reminders).
    pub fn defers_push(&self, session_id: &str, clear_ms: Option<u64>) -> bool {
        let sh = self.shared();
        self.defers(&sh, session_id, now_ms(), clear_ms)
    }

    /// Whether session `session_id` has an open item (not yet resolved): its held push still
    /// matters, even when the session no longer waits for input (a finished session's stall).
    /// True when the store cannot be read, so a push is kept rather than dropped.
    pub fn has_open_item(&self, session_id: &str) -> bool {
        self.store
            .open_items_for_session(session_id)
            .map_or(true, |items| !items.is_empty())
    }

    fn defers(&self, sh: &Shared, session_id: &str, now: u64, clear_ms: Option<u64>) -> bool {
        let view = self.claim_view(sh, session_id, now);
        let covers = |v: &claims::View| clear_ms.is_some_and(|c| v.covers(c));
        // Its claim is about this stall unless a pass saw the session not stalled since.
        let expected = match view {
            Some(v) if v.claim == Claim::Active => return true,
            // Held, replied or pushed for this very wait already: the push is held back for
            // `stash_fate` to drop (or, released, to send at once).
            Some(v) if covers(&v) => return true,
            Some(v) if !v.gap && v.claim == Claim::Released => return false,
            Some(v) if !v.gap => false,
            _ => sh.levels.get(session_id).is_some_and(|l| l.sends()),
        };
        let judging = sh.judging.get(session_id).is_some_and(|l| l.sends());
        let grace = u64::try_from(self.cfg.grace.as_millis()).unwrap_or(u64::MAX);
        let sent = sh
            .sent
            .get(session_id)
            .is_some_and(|at| now.saturating_sub(*at) < grace);
        expected || judging || sent
    }

    /// What to do with a generic push that [`Assistant::defers_push`] held back, taken at
    /// `taken_ms` for a wait the push path saw begin after it last saw the session not waiting
    /// at `clear_ms`, and waiting `age` (since it was taken, or since its session came back), for
    /// a session that still needs input.
    ///
    /// - Wait while its claim is active.
    /// - Drop it when its claim held or replied (or already pushed): one that ended after it was
    ///   taken, or one that covers its wait (the assistant got there first).
    /// - Send it late when that claim was released; the claim becomes `Pushed`.
    /// - Any other claim that ended before it was taken is about an older stall, and no claim at
    ///   all means no pass has looked yet (or the session was gone): wait [`claims::SETTLE`],
    ///   then send it, and mark `Pushed` too.
    pub fn stash_fate(
        &self,
        session_id: &str,
        taken_ms: u64,
        clear_ms: u64,
        age: Duration,
    ) -> Fate {
        let mut sh = self.shared();
        let now = now_ms();
        let owned = self
            .claim_view(&sh, session_id, now)
            .filter(|v| v.claim == Claim::Active || v.ended >= taken_ms || v.covers(clear_ms));
        match owned.map(|v| v.claim) {
            Some(Claim::Active) => return Fate::Wait,
            Some(Claim::Held | Claim::Replied | Claim::Pushed) => return Fate::Drop,
            Some(Claim::Released) => {}
            None if age < claims::SETTLE && self.defers(&sh, session_id, now, Some(clear_ms)) => {
                return Fate::Wait
            }
            None => {}
        }
        sh.push_claims.pushed(session_id, now);
        Fate::Deliver
    }

    /// One pass's claims (see [`Claims::sync`]): `claimable` sessions with their stall keys,
    /// `stalled` the sessions with a suspected stall, as the pass found them in the fleet it read
    /// at `seen` (Unix ms, taken before the read).
    pub(crate) fn sync_push_claims(
        &self,
        claimable: &HashMap<String, String>,
        stalled: &HashSet<String>,
        seen: u64,
    ) {
        let mut sh = self.shared();
        let window = self.cfg.grace + Duration::from_millis(sh.claim_slack_ms);
        let sh = &mut *sh;
        let ext = |sid: &str| self.judge_extension(&sh.judging, sid);
        sh.push_claims
            .sync(claimable, stalled, seen, now_ms(), window, ext);
    }

    /// A job for stall `key` came to nothing the owner needs to hear of: the claim lets go.
    pub(crate) fn release_push_claim(&self, session_id: &str, key: &str) {
        self.shared()
            .push_claims
            .released(session_id, key, now_ms());
    }

    /// The push path sent a generic needs-input push for the session without waiting for a
    /// claim (none was asked for, or the stash was full): a held item for this stall must not
    /// push again.
    pub(crate) fn note_pushed(&self, session_id: &str) {
        self.shared().push_claims.pushed(session_id, now_ms());
    }

    /// A held item was made at `safe` or above: its push is the one that needs the owner.
    /// False when the generic push already went for this stall, so the held one must not.
    pub(crate) fn note_held(&self, session_id: &str) -> bool {
        self.shared().push_claims.held(session_id, now_ms())
    }

    #[cfg(test)]
    pub(crate) fn push_claim(&self, session_id: &str) -> Option<Claim> {
        let sh = self.shared();
        self.claim_view(&sh, session_id, now_ms()).map(|v| v.claim)
    }

    #[cfg(test)]
    pub(crate) fn set_claim_slack(&self, slack: Duration) {
        self.shared().claim_slack_ms = u64::try_from(slack.as_millis()).unwrap_or(u64::MAX);
    }

    pub fn brief(&self) -> AssistantBrief {
        let sh = self.shared();
        AssistantBrief {
            version: sh.version,
            needs_you: sh.needs_you.values().sum(),
            judging: sh.judging.keys().cloned().collect(),
            paused: sh.paused,
            levels: sh.levels.clone(),
        }
    }

    /// What `machine`'s agent is told: needs-you counts for each profile it serves, the pause,
    /// and the level and care of each of its sessions.
    pub fn machine_summary(&self, machine: &str, snap: &Snapshot) -> MachineAssistant {
        let mine: Vec<&FleetSession> = snap
            .sessions
            .iter()
            .filter(|s| s.machine == machine)
            .collect();
        let mut profiles: BTreeSet<String> = snap
            .machines
            .iter()
            .filter(|m| m.name == machine)
            .flat_map(|m| m.profiles.iter().map(|p| p.id.clone()))
            .collect();
        profiles.extend(
            mine.iter()
                .map(|s| s.info.profile.clone().unwrap_or_else(|| "default".into())),
        );
        let lookup = Lookup::all(&self.store);
        let sessions = mine
            .iter()
            .map(|s| {
                let policy = self.policy_for(s, snap);
                let (level, care) = match &lookup {
                    Ok(l) => l.resolve(s, &policy),
                    Err(_) => (Level::Off, policy.default_care),
                };
                (s.info.session_id.clone(), SessionSetting { level, care })
            })
            .collect();
        let sh = self.shared();
        MachineAssistant {
            needs_you: profiles
                .into_iter()
                .map(|p| {
                    let n = sh.needs_you.get(&p).copied().unwrap_or(0);
                    (p, n)
                })
                .collect(),
            paused: sh.paused,
            sessions,
        }
    }

    /// Something changed that views should refetch for; also wakes the loop to look again.
    pub fn bump(&self) {
        self.changed();
        self.wake.notify_one();
    }

    pub(crate) fn version(&self) -> u64 {
        self.shared().version
    }

    /// Bump the version only (the loop's own changes).
    pub(crate) fn changed(&self) {
        let mut sh = self.shared();
        sh.version = sh.version.wrapping_add(1);
    }

    /// The in-memory text of a no-store item, when the server still has it.
    pub fn item_text(&self, id: i64) -> Option<ItemText> {
        self.shared().texts.get(&id).cloned()
    }

    /// Item `id` is held for `reason` now, where only the server's memory has its text.
    pub(crate) fn set_reason(&self, id: i64, reason: &str) {
        if let Some(t) = self.shared().texts.get_mut(&id) {
            t.reason = reason.to_owned();
        }
    }

    /// The item with its in-memory text when its profile keeps none in the db.
    pub(crate) fn with_text(&self, mut item: store::Item) -> store::Item {
        if item.text_stored {
            return item;
        }
        if let Some(t) = self.item_text(item.id) {
            item.name = t.name;
            item.question = t.question;
            item.steps = t.steps;
            item.suggested_answers = t.suggested_answers;
            item.reply = t.reply;
            item.reason = t.reason;
            item.precedent = t.precedent;
            item.decision_key = t.decision_key;
            item.brief = t.brief;
            item.looks = t.looks;
            item.asked = t.asked;
            if let Some(since) = &mut item.since {
                since.newest = t.newest;
            }
        }
        item
    }

    /// Where a project was last said to stand.
    pub(crate) fn standing(&self, profile: &str, project: &str) -> Option<Standing> {
        let key = (profile.to_owned(), project.to_owned());
        self.shared().standings.get(&key).cloned()
    }

    pub(crate) fn keep_standing(&self, key: (String, String), s: Standing) {
        let mut sh = self.shared();
        sh.standings.insert(key, s);
        sh.version = sh.version.wrapping_add(1);
    }

    /// Mark which standings no longer hold; true when that changed for any (the version bumps).
    pub(crate) fn mark_standings(&self, stale: impl Fn(&(String, String)) -> bool) -> bool {
        let mut sh = self.shared();
        let mut changed = false;
        for (key, s) in &mut sh.standings {
            let now = stale(key);
            changed |= s.stale != now;
            s.stale = now;
        }
        if changed {
            sh.version = sh.version.wrapping_add(1);
        }
        changed
    }

    /// These items closed, their sessions having gone on: the loop reads whether the owner answered
    /// them there.
    pub(crate) fn went_on(&self, ids: impl IntoIterator<Item = i64>) {
        self.shared().went_on.extend(ids);
    }

    /// Those noted since the last time.
    pub(crate) fn take_went_on(&self) -> Vec<i64> {
        std::mem::take(&mut self.shared().went_on)
    }

    pub(crate) fn keep_text(&self, id: i64, text: ItemText) {
        self.shared().texts.insert(id, text);
    }

    /// Drop in-memory texts made before `before_ms`, as the store prunes its rows.
    pub(crate) fn forget_texts_before(&self, before_ms: u64) {
        let mut sh = self.shared();
        sh.texts.retain(|_, t| t.created_at >= before_ms);
        sh.standings.retain(|_, s| s.at >= before_ms);
    }

    pub(crate) fn set_judging(&self, session_id: &str, level: Option<Level>) {
        let mut sh = self.shared();
        match level {
            Some(l) => sh.judging.insert(session_id.to_string(), l),
            None => sh.judging.remove(session_id),
        };
        sh.version = sh.version.wrapping_add(1);
    }

    /// The assistant sent the session a reply: it never pushes for that stall.
    pub(crate) fn note_sent(&self, session_id: &str, at_ms: u64) {
        let mut sh = self.shared();
        sh.sent.insert(session_id.to_string(), at_ms);
        sh.push_claims.replied(session_id, at_ms);
    }

    /// Publish the loop's summary; true when it differs from the last one (the version bumps).
    pub(crate) fn publish(
        &self,
        needs_you: BTreeMap<String, u32>,
        levels: BTreeMap<String, Level>,
        paused: bool,
        rereads: BTreeSet<i64>,
    ) -> bool {
        let mut sh = self.shared();
        let same = sh.needs_you == needs_you && sh.levels == levels && sh.paused == paused;
        if same && sh.rereads == rereads {
            return false;
        }
        sh.rereads = rereads;
        sh.needs_you = needs_you;
        sh.levels = levels;
        sh.paused = paused;
        sh.version = sh.version.wrapping_add(1);
        true
    }

    /// The open items that wait to be read again, as last published.
    pub(crate) fn rereads(&self) -> BTreeSet<i64> {
        self.shared().rereads.clone()
    }

    /// Forget per-session memory of sessions no longer listed.
    pub(crate) fn retain_sessions(&self, present: &BTreeSet<String>) {
        let mut sh = self.shared();
        sh.owner_replied.retain(|k, _| present.contains(k));
        sh.owner_wrote.retain(|k, _| present.contains(k));
        sh.owner_answered.retain(|k, _| present.contains(k));
        sh.sent.retain(|k, _| present.contains(k));
        sh.push_claims.retain(present);
    }

    /// Run `f` on the profile's rules, re-read if the file changed. The first time a profile's
    /// are used, the starting rule that is followed no longer comes out of its file, once, and
    /// that is logged ([`rules::RETIRED`]); it backs nothing wherever it stands. Blocking file
    /// I/O.
    pub(crate) fn with_rules<T>(
        &self,
        policy: &ProfilePolicy,
        f: impl FnOnce(&mut Rules) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let mut set = self.rules.lock().unwrap_or_else(|e| e.into_inner());
        let rules = set.for_profile(policy)?;
        rules.refresh()?;
        let looked = format!("rules-retired/{}", policy.profile);
        if self.store.note(&looked)?.is_none() {
            let gone = rules.retire();
            let kept = if gone.is_some() { "removed" } else { "none" };
            let said = format!(
                "Removed a starting rule I no longer follow: {}",
                rules::RETIRED
            );
            // A file that can't be written is still read as if the rule were gone.
            match gone.map_or(Ok(()), |c| self.change_rules(policy, rules, c, false, said)) {
                Ok(()) => self.store.set_note(&looked, kept)?,
                Err(e) => tracing::warn!(error = %format!("{e:#}"), "assistant: rules not updated"),
            }
        }
        f(rules)
    }

    /// Make `change` in the profile's file and say so in the activity feed, or neither.
    pub(crate) fn change_rules(
        &self,
        policy: &ProfilePolicy,
        rules: &mut Rules,
        change: rules::Change,
        by_owner: bool,
        text: String,
    ) -> anyhow::Result<()> {
        let entry = ActivityEntry {
            at: now_ms(),
            profile: policy.profile.clone(),
            session_id: None,
            project: change.rule.project.clone(),
            kind: "rules".into(),
            text,
            item_id: None,
            by_owner,
            text_stored: policy.store_text,
        };
        let rules = std::cell::RefCell::new(rules);
        self.store.log_with(
            &entry,
            || rules.borrow_mut().apply(&change).map(|()| change),
            |change| rules.borrow_mut().apply(&change.back()),
        )?;
        tracing::info!(profile = %policy.profile, by_owner, "assistant: rules changed");
        Ok(())
    }

    /// Whether the profile's rules file is there. Its path is only a name otherwise.
    pub(crate) fn has_rules(&self, profile: &str) -> bool {
        self.rules_path(profile).is_some_and(|p| p.exists())
    }

    /// The profile's rules as a judge run gets them.
    pub(crate) fn rules_for_judge(&self, policy: &ProfilePolicy) -> anyhow::Result<String> {
        self.with_rules(policy, |r| Ok(r.for_judge()))
    }

    /// `v` as far as it is earned, and what was found under it ([`grounds`]), by the rules file
    /// and the deliveries as they are now. Where they can't be read, nothing was found. Blocking.
    pub(crate) fn earned(
        &self,
        policy: &ProfilePolicy,
        s: &FleetSession,
        v: &JudgeVerdict,
    ) -> (JudgeVerdict, Proof) {
        let look = || -> anyhow::Result<Proof> {
            let rules = self.with_rules(policy, |r| Ok(r.list()))?;
            let typed = match v.grounds.as_ref().map(|g| (g.found_at, &g.lines)) {
                Some((Some(at), lines)) => self.typed_there(&s.info.session_id, at, lines, None)?,
                _ => false,
            };
            let project = repo_project(&s.info.project);
            Ok(grounds::proof(v, &rules, &project, typed))
        };
        let proof = look().unwrap_or_else(|e| {
            tracing::warn!(error = %format!("{e:#}"), "assistant: grounds not checked");
            Proof::None
        });
        (grounds::earned(v, proof), proof)
    }

    /// Whether the message of these `lines` in session `sid` at `at` was typed there, not delivered
    /// by pooltime; not where that isn't known. `salt`: what they are hashed with. Blocking.
    pub(crate) fn typed_there(
        &self,
        sid: &str,
        at: u64,
        lines: &[String],
        salt: Option<&str>,
    ) -> anyhow::Result<bool> {
        Ok(self.recovered() && self.store.was_typed(sid, at, lines, salt)?)
    }

    /// Whether every delivery is on record from the time the store says. After one that was not,
    /// that starts anew, as soon as the store has those too; until then nothing is known. Blocking.
    fn recovered(&self) -> bool {
        // Held throughout: nobody reads the store as whole before it is.
        let mut lost = self.lost();
        let Some(all) = lost.as_ref() else {
            return true;
        };
        let taken = || -> anyhow::Result<()> {
            // First, so that a failure half way leaves nothing taken for whole.
            self.store.deliveries_missed(now_ms())?;
            // One that waits at a busy session may show much later: it is known by its lines.
            for d in all {
                (self.store).note_delivered_lines(&d.session_id, &d.lines, d.at)?;
            }
            Ok(())
        };
        if let Err(e) = taken() {
            tracing::warn!(error = %e, "assistant: deliveries still not recorded");
            return false;
        }
        let _ = std::fs::remove_file(self.dir.join(LOST));
        *lost = None;
        true
    }

    fn lost(&self) -> MutexGuard<'_, Option<Vec<LostDelivery>>> {
        self.deliveries_lost
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// `text` is about to go to the session, whoever wrote it: a message pooltime delivers looks
    /// typed there, and is never the owner's word. One that can't be recorded makes nothing count
    /// as theirs until [`Assistant::recovered`]. Blocking.
    pub(crate) fn note_delivery(&self, session_id: &str, text: &str) {
        let at = now_ms();
        if let Err(e) = self.store.note_delivery(session_id, text, at) {
            tracing::warn!(error = %e, "assistant: delivery not recorded");
            let mut lost = self.lost();
            let all = lost.get_or_insert_with(Vec::new);
            all.push(LostDelivery {
                session_id: session_id.to_owned(),
                at,
                lines: store::delivered_lines(text),
            });
            let kept = serde_json::to_vec(all).map_err(anyhow::Error::from);
            let kept = kept.and_then(|b| {
                Ok(crate::fsutil::atomic_write(
                    &self.dir.join(LOST),
                    &b,
                    0o600,
                )?)
            });
            if let Err(e) = kept {
                tracing::warn!(error = %format!("{e:#}"), "assistant: a restart will not know of it");
            }
        }
    }

    pub(crate) fn owner_quiet(
        &self,
        last_user_at: Option<u64>,
        replied: Option<u64>,
        now: u64,
    ) -> bool {
        self.quiet.owner_quiet(last_user_at, replied, now)
    }

    /// Add the brief and the server capability to a snapshot.
    pub(crate) fn annotate(&self, snap: &mut Snapshot) {
        snap.assistant = Some(self.brief());
        snap.server_capabilities.extend(
            [
                server_capability::ASSISTANT,
                server_capability::ASSISTANT_ASK,
                server_capability::ASSISTANT_RULES,
                server_capability::ASSISTANT_OWNERS,
                server_capability::ASSISTANT_LOOKS,
                server_capability::ASSISTANT_IMAGES,
                server_capability::ASSISTANT_ANSWERS,
                server_capability::ASSISTANT_DIALOG,
            ]
            .map(String::from),
        );
    }
}

/// The `fleet.db` the assistant's tables live in: beside its folder.
pub(crate) fn db_path(dir: &Path) -> PathBuf {
    dir.parent()
        .map(|p| p.join("fleet.db"))
        .unwrap_or_else(|| PathBuf::from("fleet.db"))
}

#[cfg(test)]
mod repo_project_tests {
    use super::repo_project;

    #[test]
    fn a_repo_folder_or_worktree_files_under_its_repo() {
        assert_eq!(repo_project("o/app"), "o/app");
        assert_eq!(repo_project("o/app/web"), "o/app");
        assert_eq!(repo_project("o/app/.claude/worktrees/x"), "o/app");
        assert_eq!(repo_project("~/notes/drafts"), "~/notes/drafts");
        assert_eq!(repo_project("/srv/tool"), "/srv/tool");
        assert_eq!(repo_project(""), "");
        // A session's own folder, wherever its machine keeps them.
        for own in [
            "~/pooltime-sessions/2026-03-04-sort-the-kettles-1a2b3c4d",
            "~/pooltime-sessions/2026-03-04-sort",
            "/srv/work/2026-03-04-sort-the-kettles-1a2b3c4d/notes",
        ] {
            assert!(super::own_folder(own), "{own}");
        }
        for not in [
            "",
            "o/app",
            "o/2026-03-04-sort-1a2b3c4d",
            "~/notes/2026-03-04-meeting",
            "~/pooltime-sessions",
            "~/notes",
        ] {
            assert!(!super::own_folder(not), "{not}");
        }
    }
}
