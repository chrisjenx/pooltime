//! Sessions tagged automated: started by a schedule or another session, not by the owner. The
//! tag is the server's, keyed by session id (which a move keeps), and the registry lists it on
//! the session ([`crate::fleet::proto::SessionInfo::automated`]).

use std::collections::HashMap;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::Context;
use rusqlite::{params, Connection};

use super::{CallError, FleetState};
use crate::fleet::proto::{Automated, Command, FleetSession, NOT_FINISHED};

/// How long a finished automated session stays listed.
const SETTLE: Duration = Duration::from_secs(30 * 60);
const SWEEP_EVERY: Duration = Duration::from_secs(60);
/// Sweeps between two refreshes of the listed tags' [`KEEP`].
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
             );",
        )?;
        let cutoff = crate::util::now_ms().saturating_sub(KEEP.as_millis() as u64);
        conn.execute(
            "DELETE FROM automated_sessions WHERE at < ?1",
            [cutoff as i64],
        )?;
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

    /// A machine listed `ids` at `now_ms`: their tags are kept [`KEEP`] from then.
    pub fn set_seen(&self, ids: &[&str], now_ms: u64) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for id in ids {
            tx.execute(
                "UPDATE automated_sessions SET at = ?2 WHERE session_id = ?1",
                params![id, now_ms as i64],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

/// Whether `s` is an automated session to remove now: finished for [`SETTLE`], with nothing that
/// speaks for keeping it. An unknown (a finish time, a pull request's state) keeps it.
pub fn due(s: &FleetSession, now_ms: u64) -> bool {
    let i = &s.info;
    let Some(tag) = &i.automated else {
        return false;
    };
    tag.waiting_on.is_none()
        && tag.kept.is_none()
        && !tag.repeats
        && i.finished()
        && !i.pinned
        && i.moving.is_none()
        && s.offline_since.is_none()
        && i.prs
            .iter()
            .all(|p| matches!(p.state.as_str(), "merged" | "closed"))
        && i.finished_at
            .is_some_and(|at| now_ms.saturating_sub(at) >= SETTLE.as_millis() as u64)
}

/// Whether a cron expression fires more than once: all but one pinned to a day and a month.
fn repeats(cron: &str) -> bool {
    let fields: Vec<&str> = cron.split_whitespace().collect();
    let pinned = |i: usize| fields.get(i).is_some_and(|f| f.parse::<u8>().is_ok());
    !(pinned(2) && pinned(3))
}

/// Bring the tags up to date with what their sessions do: one on a repeating schedule is marked
/// as such, and one at work again may be removed the next time it finishes.
fn refresh(state: &FleetState) {
    for s in state.snapshot().sessions {
        let Some(tag) = &s.info.automated else {
            continue;
        };
        let mut new = tag.clone();
        let wake = s.info.activity.as_ref().and_then(|a| a.wake.as_deref());
        new.repeats |= wake.is_some_and(repeats);
        if !s.info.finished() {
            new.kept = None;
        }
        if new != *tag {
            if let Err(e) = state.tag(&s.info.session_id, Some(new)) {
                tracing::warn!("automated session tag: {e:#}");
            }
        }
    }
}

/// Remove the automated sessions that are [`due`], one at a time.
pub async fn sweep(state: &FleetState, now_ms: u64) {
    refresh(state);
    let ids: Vec<String> = state
        .snapshot()
        .sessions
        .iter()
        .filter(|s| due(s, now_ms))
        .map(|s| s.info.session_id.clone())
        .collect();
    for id in ids {
        // As it is now: the removals before it took a while.
        let row = state
            .snapshot()
            .sessions
            .into_iter()
            .find(|s| s.info.session_id == id && due(s, now_ms));
        let Some(row) = row else { continue };
        let command = Command::RemoveFinished {
            session_id: id.clone(),
        };
        let wait = state.settings.command_wait;
        let new = match state.call(&row.machine, command, wait).await {
            Ok(r) if r.ok => {
                tracing::info!(session = %id, machine = %row.machine, "removed a finished automated session");
                None
            }
            Ok(r) => {
                let why = r.error.unwrap_or_default();
                if why == NOT_FINISHED {
                    continue;
                }
                let why = why.lines().map(str::trim).find(|l| !l.is_empty());
                let why: String = why
                    .unwrap_or("no reason given")
                    .chars()
                    .take(KEPT_MAX)
                    .collect();
                tracing::info!(session = %id, machine = %row.machine, "an automated session couldn't be removed: {why}");
                // Untagged meanwhile: it stays so.
                let Some(tag) = state.registry().automated(&id).cloned() else {
                    continue;
                };
                Some(Automated {
                    kept: Some(why),
                    ..tag
                })
            }
            Err(CallError::Enqueue(e)) => {
                tracing::debug!(session = %id, "an automated session can't be removed now: {e}");
                continue;
            }
            Err(CallError::Timeout) => continue,
        };
        if let Err(e) = state.tag(&id, new) {
            tracing::warn!("automated session tag: {e:#}");
        }
    }
}

/// Sweep every [`SWEEP_EVERY`] until the server goes. Needs a tokio runtime.
pub fn spawn(state: &Arc<FleetState>) {
    let weak = Arc::downgrade(state);
    tokio::spawn(async move {
        for n in 0u64.. {
            tokio::time::sleep(SWEEP_EVERY).await;
            let Some(state) = weak.upgrade() else { return };
            let now_ms = crate::util::now_ms();
            if let Some(store) = state.automated.as_ref().filter(|_| n % SEEN_EVERY == 0) {
                let snap = state.snapshot();
                let ids: Vec<&str> = snap
                    .sessions
                    .iter()
                    .filter(|s| s.info.automated.is_some())
                    .map(|s| s.info.session_id.as_str())
                    .collect();
                if let Err(e) = store.set_seen(&ids, now_ms) {
                    tracing::warn!("automated session tags: {e:#}");
                }
            }
            sweep(&state, now_ms).await;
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
    fn automated_is_due_once_finished_for_half_an_hour() {
        assert!(due(&finished_ago(30 * MIN), NOW));
        assert!(!due(&finished_ago(29 * MIN), NOW));
        let mut stopped = finished_ago(30 * MIN);
        stopped.info.state = SessionState::Stopped;
        assert!(due(&stopped, NOW));
    }

    #[test]
    fn automated_is_not_due_while_anything_speaks_for_keeping_it() {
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
            assert!(!due(&s, NOW), "{why}");
        }
        for state in ["merged", "closed"] {
            let mut s = finished_ago(60 * MIN);
            s.info.prs = pr(state);
            assert!(due(&s, NOW), "{state}");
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

    /// Sweep while `m1` answers each command with `answer` (`None`: silence); the commands.
    async fn sweep_with(state: &Arc<FleetState>, answer: Option<CommandResult>) -> Vec<Command> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (st, out) = (state.clone(), seen.clone());
        let task = tokio::spawn(async move {
            loop {
                let cmds = st.registry().take_commands("m1");
                for q in cmds {
                    out.lock().unwrap().push(q.command.clone());
                    if let Some(r) = answer.clone() {
                        st.registry().complete("m1", &q.id, r, Instant::now());
                    }
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        sweep(state, NOW).await;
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
        }
    }

    #[tokio::test]
    async fn automated_sweep_removes_a_due_session_and_its_tag() {
        let other = SessionInfo {
            session_id: "mine".into(),
            ..finished_ago(60 * MIN).info
        };
        let (_d, st) = state(CAPS, vec![finished_ago(60 * MIN).info, other]);
        assert_eq!(sweep_with(&st, ok()).await, [remove()]);
        assert_eq!(st.registry().automated("s1"), None);
    }

    #[tokio::test]
    async fn automated_refused_removal_keeps_the_session_and_says_why_until_it_works_again() {
        let (_d, st) = state(CAPS, vec![finished_ago(60 * MIN).info]);
        let refused = CommandResult::err("commits on no remote\nmore");
        assert_eq!(sweep_with(&st, Some(refused)).await, [remove()]);
        let kept = |st: &FleetState| st.registry().automated("s1").unwrap().kept.clone();
        assert_eq!(kept(&st).as_deref(), Some("commits on no remote"));
        assert!(sweep_with(&st, ok()).await.is_empty(), "not asked again");
        let mut working = finished_ago(60 * MIN).info;
        working.state = SessionState::Working;
        report(&st, CAPS, vec![working]);
        assert!(sweep_with(&st, ok()).await.is_empty());
        assert_eq!(kept(&st), None);
    }

    #[tokio::test]
    async fn automated_no_answer_or_woken_up_is_tried_again() {
        let (_d, st) = state(CAPS, vec![finished_ago(60 * MIN).info]);
        assert_eq!(sweep_with(&st, None).await, [remove()]);
        let woke = CommandResult::err(NOT_FINISHED);
        assert_eq!(sweep_with(&st, Some(woke)).await, [remove()]);
        assert_eq!(st.registry().automated("s1"), Some(&Automated::default()));
        assert_eq!(sweep_with(&st, ok()).await, [remove()]);
    }

    #[tokio::test]
    async fn automated_agent_without_remove_finished_is_never_asked() {
        let (_d, st) = state(&["remove"], vec![finished_ago(60 * MIN).info]);
        assert!(sweep_with(&st, ok()).await.is_empty());
        assert_eq!(st.registry().automated("s1"), Some(&Automated::default()));
    }

    #[tokio::test]
    async fn automated_with_a_repeating_schedule_is_never_removed_even_once_it_is_gone() {
        let mut watcher = finished_ago(60 * MIN).info;
        watcher.activity = Some(Activity {
            kind: ActivityKind::Scheduled,
            wake: Some("7-59/10 * * * *".into()),
            ..Default::default()
        });
        let (_d, st) = state(CAPS, vec![watcher]);
        assert!(sweep_with(&st, ok()).await.is_empty());
        assert!(st.registry().automated("s1").unwrap().repeats);
        report(&st, CAPS, vec![finished_ago(60 * MIN).info]);
        assert!(sweep_with(&st, ok()).await.is_empty());
        let stored = st.automated.as_ref().unwrap().all().unwrap();
        assert!(stored["s1"].repeats);
    }
}
