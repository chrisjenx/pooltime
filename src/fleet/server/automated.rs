//! Sessions tagged automated: started by a schedule or another session, not by the owner. The
//! tag is the server's, keyed by session id (which a move keeps), and the registry lists it on
//! the session ([`crate::fleet::proto::SessionInfo::automated`]).

use std::collections::{HashMap, HashSet};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::Context;
use rusqlite::{params, Connection};

use super::{CallError, FleetState};
use crate::fleet::proto::{
    ActivityKind, Automated, Command, CommandResult, FleetSession, NOT_FINISHED,
};

/// How long a finished automated session stays listed.
const SETTLE: Duration = Duration::from_secs(30 * 60);
/// How long after a removal that couldn't be tried it is tried again.
const RETRY: Duration = Duration::from_secs(3600);
const SWEEP_EVERY: Duration = Duration::from_secs(60);
/// Sweeps between two refreshes of the listed tags' [`KEEP`], and of the needs-you flags'.
const SEEN_EVERY: u64 = 60;
/// Characters kept of why a removal was refused.
const KEPT_MAX: usize = 200;

/// How long the tag of a session no machine lists is kept.
const KEEP: Duration = Duration::from_secs(90 * 24 * 3600);

/// The tags in `fleet.db`. Cheap to clone.
#[derive(Clone)]
pub struct AutomatedStore {
    conn: Arc<Mutex<Connection>>,
}

impl AutomatedStore {
    /// Open the tags in `db`, forgetting those of sessions not listed for [`KEEP`].
    pub fn open(db: &Path) -> anyhow::Result<AutomatedStore> {
        if let Some(parent) = db.parent() {
            crate::fsutil::create_private_dir(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(db)
            .with_context(|| format!("create {}", db.display()))?;
        let conn = Connection::open(db).with_context(|| format!("open {}", db.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS automated_sessions (
                 session_id TEXT PRIMARY KEY,
                 waiting_on TEXT,
                 kept TEXT,
                 repeats INTEGER NOT NULL,
                 at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS automated_owned (
                 session_id TEXT PRIMARY KEY,
                 at INTEGER NOT NULL
             );",
        )?;
        let cutoff = crate::util::now_ms().saturating_sub(KEEP.as_millis() as u64);
        for table in ["automated_sessions", "automated_owned"] {
            conn.execute(
                &format!("DELETE FROM {table} WHERE at < ?1"),
                [cutoff as i64],
            )?;
        }
        Ok(AutomatedStore {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Every tag, by session id.
    pub fn all(&self) -> anyhow::Result<HashMap<String, Automated>> {
        let conn = self.conn();
        let mut q =
            conn.prepare("SELECT session_id, waiting_on, kept, repeats FROM automated_sessions")?;
        let rows = q.query_map([], |r| {
            let tag = Automated {
                waiting_on: r.get(1)?,
                kept: r.get(2)?,
                repeats: r.get(3)?,
            };
            Ok((r.get(0)?, tag))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn put(&self, id: &str, a: &Automated) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO automated_sessions (session_id, waiting_on, kept, repeats, at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                id,
                a.waiting_on,
                a.kept,
                a.repeats,
                crate::util::now_ms() as i64
            ],
        )?;
        Ok(())
    }

    pub fn delete(&self, id: &str) -> anyhow::Result<()> {
        self.conn()
            .execute("DELETE FROM automated_sessions WHERE session_id = ?1", [id])?;
        Ok(())
    }

    /// The sessions the owner untagged, which no session may tag again.
    pub fn owned(&self) -> anyhow::Result<Vec<String>> {
        let conn = self.conn();
        let mut q = conn.prepare("SELECT session_id FROM automated_owned")?;
        let rows = q.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn set_owned(&self, id: &str, owned: bool) -> anyhow::Result<()> {
        let conn = self.conn();
        if owned {
            conn.execute(
                "INSERT OR REPLACE INTO automated_owned (session_id, at) VALUES (?1, ?2)",
                params![id, crate::util::now_ms() as i64],
            )?;
        } else {
            conn.execute("DELETE FROM automated_owned WHERE session_id = ?1", [id])?;
        }
        Ok(())
    }

    /// A machine listed `ids` at `now_ms`: what is known of them is kept [`KEEP`] from then.
    pub fn set_seen(&self, ids: &[&str], now_ms: u64) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for id in ids {
            for table in ["automated_sessions", "automated_owned"] {
                tx.execute(
                    &format!("UPDATE {table} SET at = ?2 WHERE session_id = ?1"),
                    params![id, now_ms as i64],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

/// When `s` finished, if it is an automated session with nothing that speaks for keeping it. An
/// unknown (a finish time, a pull request's state) keeps it.
fn ready(s: &FleetSession) -> Option<u64> {
    let i = &s.info;
    let tag = i.automated.as_ref()?;
    let goes = tag.waiting_on.is_none()
        && tag.kept.is_none()
        && !tag.repeats
        && i.finished()
        && !i.pinned
        && i.moving.is_none()
        && s.offline_since.is_none()
        && i.prs
            .iter()
            .all(|p| matches!(p.state.as_str(), "merged" | "closed"));
    i.finished_at.filter(|_| goes)
}

/// Whether a cron expression fires more than once: all but one pinned to a day and a month.
fn repeats(cron: &str) -> bool {
    let fields: Vec<&str> = cron.split_whitespace().collect();
    let pinned = |i: usize| fields.get(i).is_some_and(|f| f.parse::<u8>().is_ok());
    !(pinned(2) && pinned(3))
}

/// Removes the automated sessions that have been [`ready`] for [`SETTLE`], as it saw them: one
/// tagged, unpinned or let go of long after it finished stays that long too. What it saw is
/// kept in memory, so a restart of the server only makes them wait again.
pub struct Sweeper {
    /// How long an agent may take to answer.
    wait: Duration,
    /// The ready sessions: when each finished, and since when it was seen ready.
    ready: HashMap<String, (u64, u64)>,
    /// When a removal that couldn't be tried is tried again.
    retry: HashMap<String, u64>,
    /// The sessions last seen on a schedule nobody could name.
    unnamed: HashSet<String>,
}

impl Sweeper {
    pub fn new(wait: Duration) -> Sweeper {
        Sweeper {
            wait,
            ready: HashMap::new(),
            retry: HashMap::new(),
            unnamed: HashSet::new(),
        }
    }

    /// Look at the sessions as they are at `now_ms`.
    fn observe(&mut self, state: &FleetState, now_ms: u64) {
        self.refresh(state);
        let seen = std::mem::take(&mut self.ready);
        for s in state.snapshot().sessions {
            let Some(at) = ready(&s) else { continue };
            let id = s.info.session_id;
            let since = match seen.get(&id) {
                Some((was, since)) if *was == at => *since,
                _ => now_ms,
            };
            self.ready.insert(id, (at, since));
        }
        self.retry.retain(|id, _| self.ready.contains_key(id));
    }

    /// Bring the tags up to date with what their sessions do: one on a repeating schedule is
    /// marked as such, and one at work again may be removed the next time it finishes.
    fn refresh(&mut self, state: &FleetState) {
        let was_unnamed = std::mem::take(&mut self.unnamed);
        for s in state.snapshot().sessions {
            if s.info.automated.is_none() {
                continue;
            }
            let id = &s.info.session_id;
            let activity = s.info.activity.as_ref();
            let repeating = match activity.and_then(|a| a.wake.as_deref()) {
                Some(cron) => repeats(cron),
                // A loop that sets its own next wake-up has no cron to read. Once may be a cron
                // not read yet.
                None if activity.is_some_and(|a| a.kind == ActivityKind::Scheduled) => {
                    self.unnamed.insert(id.clone());
                    was_unnamed.contains(id)
                }
                None => false,
            };
            let working = !s.info.finished();
            save(state, id, |mut t| {
                t.repeats |= repeating;
                if working {
                    t.kept = None;
                }
                Some(t)
            });
        }
    }

    /// Whether `s` has been [`ready`] for [`SETTLE`]; when it finished.
    fn due(&self, s: &FleetSession, now_ms: u64) -> Option<u64> {
        let settled = |t: u64| now_ms.saturating_sub(t) >= SETTLE.as_millis() as u64;
        let id = &s.info.session_id;
        let at = ready(s)?;
        let (was, since) = self.ready.get(id)?;
        let waits = self.retry.get(id).is_some_and(|t| now_ms < *t);
        (*was == at && settled(at) && settled(*since) && !waits).then_some(at)
    }

    /// Remove the sessions that are [`Sweeper::due`], one at a time.
    pub async fn sweep(&mut self, state: &FleetState, now_ms: u64) {
        self.observe(state, now_ms);
        let Some(kept) = super::routes::setup::kept(state).await else {
            tracing::warn!("no automated session is removed: an assistant's list can't be read");
            return;
        };
        // Their time starts once nothing keeps them, as when a paused assistant goes on: it looks at
        // what they did first.
        self.ready.retain(|id, _| !kept.contains(id));
        let ids: Vec<String> = self.ready.keys().cloned().collect();
        for id in ids {
            // As it is now: the removals before it took a while.
            let row = state.snapshot().sessions.into_iter().find_map(|s| {
                let at = (s.info.session_id == id).then(|| self.due(&s, now_ms))??;
                Some((s.machine, at))
            });
            let Some((machine, finished_at)) = row else {
                continue;
            };
            let command = Command::RemoveFinished {
                session_id: id.clone(),
                finished_at,
            };
            let r = match state.call(&machine, command, self.wait).await {
                Ok(r) => r,
                Err(CallError::Enqueue(e)) => {
                    tracing::debug!(session = %id, "an automated session can't be removed now: {e}");
                    continue;
                }
                Err(CallError::Timeout) => CommandResult::err("its machine didn't answer"),
            };
            if r.ok {
                tracing::info!(session = %id, machine = %machine, "removed a finished automated session");
                save(state, &id, |_| None);
                continue;
            }
            let why = r.error.unwrap_or_default();
            if why == NOT_FINISHED {
                self.ready.insert(id, (finished_at, now_ms));
                continue;
            }
            let why = why.lines().map(str::trim).find(|l| !l.is_empty());
            let why: String = why
                .unwrap_or("no reason given")
                .chars()
                .take(KEPT_MAX)
                .collect();
            tracing::info!(session = %id, machine = %machine, "an automated session couldn't be removed: {why}");
            if r.refused {
                save(state, &id, |t| {
                    Some(Automated {
                        kept: Some(why),
                        ..t
                    })
                });
            } else {
                self.retry.insert(id, now_ms + RETRY.as_millis() as u64);
            }
        }
    }
}

/// Change the tag of `id`, unless it was untagged meanwhile.
fn save(state: &FleetState, id: &str, f: impl FnOnce(Automated) -> Option<Automated>) {
    if let Err(e) = state.update_tag(id, |tag, _| tag.and_then(f)) {
        tracing::warn!("automated session tag: {e:#}");
    }
}

/// Sweep every [`SWEEP_EVERY`] until the server goes. Needs a tokio runtime.
pub fn spawn(state: &Arc<FleetState>) {
    let weak = Arc::downgrade(state);
    let mut sweeper = Sweeper::new(state.settings.command_wait);
    tokio::spawn(async move {
        for n in 0u64.. {
            tokio::time::sleep(SWEEP_EVERY).await;
            let Some(state) = weak.upgrade() else { return };
            let now_ms = crate::util::now_ms();
            if n % SEEN_EVERY == 0 {
                let snap = state.snapshot();
                let ids: Vec<&str> = snap
                    .sessions
                    .iter()
                    .map(|s| s.info.session_id.as_str())
                    .collect();
                let tags = state.automated.as_ref();
                if let Some(Err(e)) = tags.map(|s| s.set_seen(&ids, now_ms)) {
                    tracing::warn!("automated session tags: {e:#}");
                }
                let flags = state.needs_you();
                if let Some(Err(e)) = flags.as_ref().map(|s| s.set_seen(&ids, now_ms)) {
                    tracing::warn!("needs-you flags: {e:#}");
                }
            }
            sweeper.sweep(&state, now_ms).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::fleet::proto::{
        capability, Activity, ActivityKind, Command, CommandResult, FleetSession, MachineReport,
        PrInfo, SessionInfo, SessionState, SessionStatus, NOT_FINISHED,
    };
    use crate::fleet::server::auth::FleetAuth;
    use crate::fleet::server::{FleetState, Settings};

    #[test]
    fn store_keeps_tags_across_a_reopen() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("fleet.db");
        let tag = Automated {
            waiting_on: Some("chat".into()),
            kept: None,
            repeats: true,
        };
        AutomatedStore::open(&db).unwrap().put("s1", &tag).unwrap();
        let again = AutomatedStore::open(&db).unwrap();
        assert_eq!(again.all().unwrap(), [("s1".to_owned(), tag)].into());
        again.delete("s1").unwrap();
        drop(again);
        assert!(AutomatedStore::open(&db).unwrap().all().unwrap().is_empty());
    }

    #[test]
    fn a_tag_not_seen_for_90_days_is_forgotten_and_a_seen_one_stays() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("fleet.db");
        let store = AutomatedStore::open(&db).unwrap();
        for id in ["old", "seen"] {
            store.put(id, &Automated::default()).unwrap();
        }
        let long_ago = crate::util::now_ms() - KEEP.as_millis() as u64 - 1;
        store.set_seen(&["old", "seen"], long_ago).unwrap();
        store.set_seen(&["seen"], crate::util::now_ms()).unwrap();
        drop(store);
        let left = AutomatedStore::open(&db).unwrap().all().unwrap();
        assert_eq!(left.keys().collect::<Vec<_>>(), ["seen"]);
    }

    const NOW: u64 = 1_800_000_000_000;
    const MIN: u64 = 60_000;

    fn finished_ago(ms: u64) -> FleetSession {
        FleetSession {
            machine: "m1".into(),
            info: SessionInfo {
                session_id: "s1".into(),
                state: SessionState::Done,
                finished_at: Some(NOW - ms),
                automated: Some(Automated::default()),
                ..Default::default()
            },
            placement: None,
            offline_since: None,
        }
    }

    #[test]
    fn automated_is_ready_to_go_once_done_or_stopped() {
        assert_eq!(ready(&finished_ago(MIN)), Some(NOW - MIN));
        let mut stopped = finished_ago(MIN);
        stopped.info.state = SessionState::Stopped;
        assert!(ready(&stopped).is_some());
    }

    #[test]
    fn automated_is_not_ready_while_anything_speaks_for_keeping_it() {
        let pr = |state: &str| {
            vec![PrInfo {
                number: 1,
                state: state.into(),
                ..Default::default()
            }]
        };
        let activity = |kind| {
            Some(Activity {
                kind,
                ..Default::default()
            })
        };
        type Change = Box<dyn Fn(&mut FleetSession)>;
        let kept: Vec<(&str, Change)> = vec![
            ("untagged", Box::new(|s| s.info.automated = None)),
            ("no finish time", Box::new(|s| s.info.finished_at = None)),
            ("failed", Box::new(|s| s.info.state = SessionState::Failed)),
            (
                "blocked",
                Box::new(|s| s.info.state = SessionState::Blocked),
            ),
            (
                "working",
                Box::new(|s| s.info.state = SessionState::Working),
            ),
            (
                "unknown",
                Box::new(|s| s.info.state = SessionState::Unknown),
            ),
            (
                "busy",
                Box::new(|s| s.info.status = Some(SessionStatus::Busy)),
            ),
            ("asks", Box::new(|s| s.info.needs = Some("which?".into()))),
            (
                "background work",
                Box::new(move |s| s.info.activity = activity(ActivityKind::Background)),
            ),
            (
                "scheduled",
                Box::new(move |s| s.info.activity = activity(ActivityKind::Scheduled)),
            ),
            ("pinned", Box::new(|s| s.info.pinned = true)),
            (
                "moving",
                Box::new(|s| {
                    s.info.moving = serde_json::from_value(serde_json::json!({
                        "move_id": "1", "to": "a", "from": "b", "step": "packing",
                        "started_at": ""
                    }))
                    .unwrap();
                    assert!(s.info.moving.is_some());
                }),
            ),
            ("offline", Box::new(|s| s.offline_since = Some(NOW))),
            (
                "waiting on",
                Box::new(|s| {
                    s.info.automated.as_mut().unwrap().waiting_on = Some("chat".into());
                }),
            ),
            (
                "refused before",
                Box::new(|s| s.info.automated.as_mut().unwrap().kept = Some("why".into())),
            ),
            (
                "repeats",
                Box::new(|s| s.info.automated.as_mut().unwrap().repeats = true),
            ),
            ("open PR", Box::new(move |s| s.info.prs = pr("open"))),
            ("draft PR", Box::new(move |s| s.info.prs = pr("draft"))),
            ("unknown PR", Box::new(move |s| s.info.prs = pr(""))),
        ];
        for (why, change) in kept {
            let mut s = finished_ago(60 * MIN);
            change(&mut s);
            assert_eq!(ready(&s), None, "{why}");
        }
        for state in ["merged", "closed"] {
            let mut s = finished_ago(60 * MIN);
            s.info.prs = pr(state);
            assert!(ready(&s).is_some(), "{state}");
        }
    }

    #[test]
    fn a_repeating_schedule_is_one_not_pinned_to_a_date() {
        for cron in ["7-59/10 * * * *", "0 9 * * 1-5", "0 9 1 * *", "odd"] {
            assert!(repeats(cron), "{cron}");
        }
        assert!(!repeats("30 14 21 12 *"));
    }

    fn state(caps: &[&str], sessions: Vec<SessionInfo>) -> (tempfile::TempDir, Arc<FleetState>) {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("fleet.db");
        let state = FleetState::new(
            FleetAuth::open(&db).unwrap(),
            Settings {
                fleet_db: Some(db),
                command_wait: Duration::from_millis(200),
                stale_after: Duration::from_secs(3600),
                ..Settings::default()
            },
        );
        report(&state, caps, sessions);
        state.tag("s1", Some(Automated::default())).unwrap();
        (d, state)
    }

    fn report(state: &FleetState, caps: &[&str], sessions: Vec<SessionInfo>) {
        let r = MachineReport {
            capabilities: caps.iter().map(|c| (*c).into()).collect(),
            sessions,
            ..Default::default()
        };
        state.registry().report("m1", r, Instant::now());
    }

    /// A sweeper that saw the fleet as it is half an hour before [`NOW`].
    fn watched(state: &FleetState) -> Sweeper {
        let mut w = Sweeper::new(Duration::from_millis(200));
        w.observe(state, NOW - 30 * MIN);
        w
    }

    /// Sweep at `now` while `m1` answers each command with `answer` (`None`: silence); the
    /// commands.
    async fn sweep_at(
        w: &mut Sweeper,
        state: &Arc<FleetState>,
        now: u64,
        answer: Option<CommandResult>,
    ) -> Vec<Command> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (st, out) = (state.clone(), seen.clone());
        let task = tokio::spawn(async move {
            loop {
                let cmds = st.registry().take_commands("m1");
                for q in cmds {
                    out.lock().unwrap().push(q.command.clone());
                    if let Some(r) = answer.clone() {
                        st.complete("m1", &q.id, r);
                    }
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        w.sweep(state, now).await;
        task.abort();
        let seen = seen.lock().unwrap().clone();
        seen
    }

    fn ok() -> Option<CommandResult> {
        Some(CommandResult {
            ok: true,
            ..Default::default()
        })
    }

    const CAPS: &[&str] = &[capability::REMOVE_FINISHED];

    fn remove() -> Command {
        Command::RemoveFinished {
            session_id: "s1".into(),
            finished_at: NOW - 60 * MIN,
        }
    }

    fn done() -> SessionInfo {
        finished_ago(60 * MIN).info
    }

    fn tag_of(st: &FleetState) -> Option<Automated> {
        st.registry().automated("s1").cloned()
    }

    #[tokio::test]
    async fn automated_sweep_removes_a_due_session_and_its_tag() {
        let other = SessionInfo {
            session_id: "mine".into(),
            ..done()
        };
        let (_d, st) = state(CAPS, vec![done(), other]);
        let mut w = watched(&st);
        assert_eq!(sweep_at(&mut w, &st, NOW, ok()).await, [remove()]);
        assert_eq!(tag_of(&st), None);
    }

    #[tokio::test]
    async fn automated_sweep_removes_the_sessions_needs_you_flag_once_it_is_gone() {
        for (answer, kept) in [(ok(), false), (Some(CommandResult::err("no")), true)] {
            let (_d, st) = state(CAPS, vec![done()]);
            st.raise_flag("s1", "Add the key", false).unwrap();
            let mut w = watched(&st);
            assert_eq!(sweep_at(&mut w, &st, NOW, answer).await, [remove()]);
            assert_eq!(st.registry().needs_you("s1").is_some(), kept);
        }
    }

    #[tokio::test]
    async fn automated_waits_half_an_hour_from_when_nothing_kept_it() {
        // Tagged long after it finished: not gone at the next sweep.
        let (_d, st) = state(CAPS, vec![done()]);
        let mut w = Sweeper::new(Duration::from_millis(200));
        assert!(sweep_at(&mut w, &st, NOW, ok()).await.is_empty());
        let later = NOW + 29 * MIN;
        assert!(sweep_at(&mut w, &st, later, ok()).await.is_empty());
        // A hold set and cleared starts it again, and so does being pinned.
        let hold = |on: Option<&str>| {
            let tag = Automated {
                waiting_on: on.map(Into::into),
                ..Default::default()
            };
            st.tag("s1", Some(tag)).unwrap();
        };
        hold(Some("chat"));
        assert!(sweep_at(&mut w, &st, NOW + 31 * MIN, ok()).await.is_empty());
        hold(None);
        assert!(sweep_at(&mut w, &st, NOW + 32 * MIN, ok()).await.is_empty());
        let mut pinned = done();
        pinned.pinned = true;
        report(&st, CAPS, vec![pinned]);
        assert!(sweep_at(&mut w, &st, NOW + 40 * MIN, ok()).await.is_empty());
        report(&st, CAPS, vec![done()]);
        assert!(sweep_at(&mut w, &st, NOW + 41 * MIN, ok()).await.is_empty());
        assert!(sweep_at(&mut w, &st, NOW + 70 * MIN, ok()).await.is_empty());
        let at = NOW + 71 * MIN;
        assert_eq!(sweep_at(&mut w, &st, at, ok()).await, [remove()]);
    }

    #[tokio::test]
    async fn automated_that_worked_and_finished_again_starts_its_half_hour_again() {
        let (_d, st) = state(CAPS, vec![done()]);
        let mut w = watched(&st);
        let mut again = done();
        again.finished_at = Some(NOW - 40 * MIN);
        report(&st, CAPS, vec![again]);
        assert!(sweep_at(&mut w, &st, NOW, ok()).await.is_empty());
    }

    #[tokio::test]
    async fn automated_refused_removal_keeps_the_session_and_says_why_until_it_works_again() {
        let (_d, st) = state(CAPS, vec![done()]);
        let mut w = watched(&st);
        let refused = CommandResult {
            refused: true,
            ..CommandResult::err("commits on no remote\nmore")
        };
        assert_eq!(sweep_at(&mut w, &st, NOW, Some(refused)).await, [remove()]);
        let kept = |st: &FleetState| tag_of(st).unwrap().kept;
        assert_eq!(kept(&st).as_deref(), Some("commits on no remote"));
        let day = NOW + 24 * 60 * MIN;
        assert!(
            sweep_at(&mut w, &st, day, ok()).await.is_empty(),
            "not asked again"
        );
        let mut working = done();
        working.state = SessionState::Working;
        report(&st, CAPS, vec![working]);
        assert!(sweep_at(&mut w, &st, day, ok()).await.is_empty());
        assert_eq!(kept(&st), None);
    }

    #[tokio::test]
    async fn automated_other_failures_are_tried_again_an_hour_later() {
        for answer in [None, Some(CommandResult::err("claude agents timed out"))] {
            let (_d, st) = state(CAPS, vec![done()]);
            let mut w = watched(&st);
            assert_eq!(sweep_at(&mut w, &st, NOW, answer).await, [remove()]);
            assert_eq!(tag_of(&st), Some(Automated::default()), "no refusal shown");
            let soon = NOW + 59 * MIN;
            assert!(sweep_at(&mut w, &st, soon, ok()).await.is_empty());
            let later = NOW + 60 * MIN;
            assert_eq!(sweep_at(&mut w, &st, later, ok()).await, [remove()]);
        }
    }

    #[tokio::test]
    async fn automated_found_awake_by_its_machine_starts_its_half_hour_again() {
        let (_d, st) = state(CAPS, vec![done()]);
        let mut w = watched(&st);
        let woke = Some(CommandResult::err(NOT_FINISHED));
        assert_eq!(sweep_at(&mut w, &st, NOW, woke).await, [remove()]);
        assert_eq!(tag_of(&st), Some(Automated::default()));
        assert!(sweep_at(&mut w, &st, NOW + 29 * MIN, ok()).await.is_empty());
    }

    #[tokio::test]
    async fn automated_agent_without_remove_finished_is_never_asked() {
        let (_d, st) = state(&["remove"], vec![done()]);
        let mut w = watched(&st);
        assert!(sweep_at(&mut w, &st, NOW, ok()).await.is_empty());
        assert_eq!(tag_of(&st), Some(Automated::default()));
    }

    fn scheduled(wake: Option<&str>) -> SessionInfo {
        let mut s = done();
        s.activity = Some(Activity {
            kind: ActivityKind::Scheduled,
            wake: wake.map(Into::into),
            ..Default::default()
        });
        s
    }

    #[tokio::test]
    async fn automated_with_a_repeating_schedule_is_never_removed_even_once_it_is_gone() {
        let (_d, st) = state(CAPS, vec![scheduled(Some("7-59/10 * * * *"))]);
        let mut w = watched(&st);
        assert!(tag_of(&st).unwrap().repeats);
        report(&st, CAPS, vec![done()]);
        let later = NOW + 60 * MIN;
        assert!(sweep_at(&mut w, &st, NOW, ok()).await.is_empty());
        assert!(sweep_at(&mut w, &st, later, ok()).await.is_empty());
        let stored = st.automated.as_ref().unwrap().all().unwrap();
        assert!(stored["s1"].repeats);
    }

    #[test]
    fn automated_on_a_schedule_nobody_can_name_counts_as_repeating_once_seen_twice() {
        // A self-paced loop: no cron to read. Once may be a cron not read yet.
        let (_d, st) = state(CAPS, vec![scheduled(None)]);
        let mut w = Sweeper::new(Duration::from_millis(200));
        w.observe(&st, NOW);
        assert!(!tag_of(&st).unwrap().repeats);
        w.observe(&st, NOW + MIN);
        assert!(tag_of(&st).unwrap().repeats);
        // One known to fire once doesn't.
        let (_d, st) = state(CAPS, vec![scheduled(Some("30 14 21 12 *"))]);
        w.observe(&st, NOW);
        w.observe(&st, NOW + MIN);
        assert!(!tag_of(&st).unwrap().repeats);
    }

    #[test]
    fn store_keeps_which_sessions_the_owner_made_theirs() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("fleet.db");
        AutomatedStore::open(&db)
            .unwrap()
            .set_owned("s1", true)
            .unwrap();
        let again = AutomatedStore::open(&db).unwrap();
        assert_eq!(again.owned().unwrap(), ["s1"]);
        again.set_owned("s1", false).unwrap();
        assert!(again.owned().unwrap().is_empty());
    }
}
