//! Flags of sessions that need their owner while they keep working
//! ([`crate::fleet::proto::SessionInfo::needs_you`]). An agent raises its session's and settles
//! it; that, which shells' flags the owner dismissed and which flags they were told of are the
//! server's, keyed by session id (which a move keeps). The shells that wait come with the machine's
//! reports, and the registry merges the two when it lists a session.

use std::collections::HashMap;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use anyhow::Context;
use rusqlite::{params, Connection};

use super::told_news::Told;
use super::FleetState;
use crate::fleet::proto::{FlagSource, NeedsYou};

/// Characters kept of what a session needs.
const WHAT_MAX: usize = 120;

/// How long the push of a shell's flag waits that came up when the agent's before it went: by then
/// the shell has ended, if it waited for the same.
const DELAY: Duration = Duration::from_secs(120);

/// How long what is known of a session no machine lists is kept.
const KEEP: Duration = Duration::from_secs(90 * 24 * 3600);

/// The tables of `fleet.db` that say something of a session's flags, or its news.
const TABLES: [&str; 4] = [
    "needs_you",
    "needs_you_dismissed",
    "needs_you_told",
    "session_news",
];

/// The agent's flag among those the owner was told of, which are else named by their shell.
pub(super) const AGENTS: &str = "";

/// The agents' flags, the dismissed shells and what the owner was told of, in `fleet.db`.
pub struct NeedsYouStore {
    conn: Mutex<Connection>,
}

impl NeedsYouStore {
    /// Open the flags in `db`, forgetting those of sessions not listed for [`KEEP`].
    pub fn open(db: &Path) -> anyhow::Result<NeedsYouStore> {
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
            "CREATE TABLE IF NOT EXISTS needs_you (
                 session_id TEXT PRIMARY KEY,
                 what TEXT NOT NULL,
                 blocked INTEGER NOT NULL,
                 since INTEGER NOT NULL,
                 at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS needs_you_dismissed (
                 session_id TEXT NOT NULL,
                 shell_id TEXT NOT NULL,
                 at INTEGER NOT NULL,
                 PRIMARY KEY (session_id, shell_id)
             );
             CREATE TABLE IF NOT EXISTS needs_you_told (
                 session_id TEXT NOT NULL,
                 shell_id TEXT NOT NULL,
                 at INTEGER NOT NULL,
                 PRIMARY KEY (session_id, shell_id)
             );
             CREATE TABLE IF NOT EXISTS session_news (
                 session_id TEXT PRIMARY KEY,
                 told TEXT NOT NULL,
                 at INTEGER NOT NULL
             );",
        )?;
        let cutoff = crate::util::now_ms().saturating_sub(KEEP.as_millis() as u64);
        for table in TABLES {
            conn.execute(
                &format!("DELETE FROM {table} WHERE at < ?1"),
                [cutoff as i64],
            )?;
        }
        Ok(NeedsYouStore {
            conn: Mutex::new(conn),
        })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Every flag an agent raised, by session id.
    pub fn all(&self) -> anyhow::Result<HashMap<String, NeedsYou>> {
        let conn = self.conn();
        let mut q = conn.prepare("SELECT session_id, what, blocked, since FROM needs_you")?;
        let rows = q.query_map([], |r| {
            let flag = NeedsYou {
                what: r.get(1)?,
                blocked: r.get(2)?,
                source: FlagSource::Agent,
                since: r.get::<_, i64>(3)? as u64,
                ..NeedsYou::default()
            };
            Ok((r.get(0)?, flag))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Keep the flag `id`'s agent raised.
    pub fn put(&self, id: &str, f: &NeedsYou) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO needs_you (session_id, what, blocked, since, at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                id,
                f.what,
                f.blocked,
                f.since as i64,
                crate::util::now_ms() as i64
            ],
        )?;
        Ok(())
    }

    pub fn delete(&self, id: &str) -> anyhow::Result<()> {
        self.conn()
            .execute("DELETE FROM needs_you WHERE session_id = ?1", [id])?;
        Ok(())
    }

    /// The owner was told of these flags of `id`: its shells', or [`AGENTS`].
    pub fn tell(&self, id: &str, flags: &[String]) -> anyhow::Result<()> {
        let conn = self.conn();
        for f in flags {
            conn.execute(
                "INSERT OR REPLACE INTO needs_you_told (session_id, shell_id, at)
                 VALUES (?1, ?2, ?3)",
                params![id, f, crate::util::now_ms() as i64],
            )?;
        }
        Ok(())
    }

    /// `id`'s agent has another flag, or none: nobody was told of that one.
    pub fn untell(&self, id: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "DELETE FROM needs_you_told WHERE session_id = ?1 AND shell_id = ?2",
            [id, AGENTS],
        )?;
        Ok(())
    }

    /// The flags the owner was told of: session id, and shell id or [`AGENTS`].
    pub fn told(&self) -> anyhow::Result<Vec<(String, String)>> {
        self.pairs("SELECT session_id, shell_id FROM needs_you_told")
    }

    fn pairs(&self, sql: &str) -> anyhow::Result<Vec<(String, String)>> {
        let conn = self.conn();
        let mut q = conn.prepare(sql)?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Forget all that is known of `id`.
    pub fn forget(&self, id: &str) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for table in TABLES {
            tx.execute(&format!("DELETE FROM {table} WHERE session_id = ?1"), [id])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// What the sessions told their owner, by session id.
    pub fn news(&self) -> anyhow::Result<HashMap<String, Told>> {
        let told = self.pairs("SELECT session_id, told FROM session_news")?;
        // One this build can't read is left out.
        let read = |(id, t): (String, String)| Some((id, serde_json::from_str(&t).ok()?));
        Ok(told.into_iter().filter_map(read).collect())
    }

    /// Keep what session `id` told its owner; `None`: nothing of it shows any more.
    pub fn put_news(&self, id: &str, told: Option<&Told>) -> anyhow::Result<()> {
        let conn = self.conn();
        match told {
            Some(t) => conn.execute(
                "INSERT OR REPLACE INTO session_news (session_id, told, at) VALUES (?1, ?2, ?3)",
                params![id, serde_json::to_string(t)?, crate::util::now_ms() as i64],
            )?,
            None => conn.execute("DELETE FROM session_news WHERE session_id = ?1", [id])?,
        };
        Ok(())
    }

    /// The shells whose flags the owner dismissed: session id and shell id.
    pub fn dismissed(&self) -> anyhow::Result<Vec<(String, String)>> {
        self.pairs("SELECT session_id, shell_id FROM needs_you_dismissed")
    }

    pub fn dismiss(&self, id: &str, shell_id: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO needs_you_dismissed (session_id, shell_id, at)
             VALUES (?1, ?2, ?3)",
            params![id, shell_id, crate::util::now_ms() as i64],
        )?;
        Ok(())
    }

    /// A machine listed `ids` at `now_ms`: what is known of them is kept [`KEEP`] from then.
    pub fn set_seen(&self, ids: &[&str], now_ms: u64) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for id in ids {
            for table in TABLES {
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

/// `what` on one line of at most [`WHAT_MAX`] characters; `None` when nothing is left.
pub(crate) fn one_line(what: &str) -> Option<String> {
    one_line_of(what, WHAT_MAX)
}

/// `text` on one line of at most `max` characters; `None` when nothing is left.
pub(super) fn one_line_of(text: &str, max: usize) -> Option<String> {
    let plain: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let one = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    (!one.is_empty()).then(|| crate::fleet::proto::cut(one, max))
}

impl FleetState {
    /// `session_id`'s agent needs its owner for `what`, and can't go on without if `blocked`. It
    /// replaces the flag it raised before; the same `what` again keeps its start, unless the owner
    /// answered that one on a list: then it needs something again.
    pub fn raise_flag(&self, session_id: &str, what: &str, blocked: bool) -> anyhow::Result<()> {
        let what = one_line(what).context("say what the session needs")?;
        let old = self.registry().needs_you(session_id).cloned();
        let same = old.filter(|f| f.what == what).map(|f| f.since);
        // In doubt it is a new one, which shows.
        let answered = same.zip(self.lists.as_ref());
        let answered = answered.is_some_and(|(at, l)| l.flag_answered(at).unwrap_or(true));
        self.update_flag(session_id, |old| {
            let since = old
                .filter(|f| f.what == what && !answered)
                .map_or_else(crate::util::now_ms, |f| f.since);
            Some(NeedsYou {
                what,
                blocked,
                source: FlagSource::Agent,
                since,
                ..NeedsYou::default()
            })
        })
    }

    /// `session_id`'s agent has what it raised its flag for. Fine without a flag.
    pub fn settle_flag(&self, session_id: &str) -> anyhow::Result<()> {
        self.update_flag(session_id, |_| None)
    }

    /// The owner dismisses the flag `session_id` shows now: the agent's, or else the shell's,
    /// which doesn't come back for that shell. With the agent's goes that of a shell behind it
    /// that says the same, or that has ended: they often say it in other words. Another that still
    /// runs shows next. The
    /// session's machine may be offline. `since`: when the flag it is for began; nothing changes
    /// unless that one shows.
    pub fn dismiss_flag(&self, session_id: &str, since: Option<u64>) -> anyhow::Result<()> {
        let store = self.needs_you();
        let row = self
            .registry()
            .listed(session_id, std::time::Instant::now());
        let flag = row.and_then(|s| s.info.needs_you);
        if since.is_some() && flag.as_ref().map(|f| f.since) != since {
            return Ok(());
        }
        let Some(flag) = flag else {
            return Ok(());
        };
        let shells = match flag.source {
            FlagSource::Shell => flag.shell_id.into_iter().collect(),
            _ => {
                let reg = self.registry();
                let mut shells = reg.waiting_shells(session_id, true);
                shells.extend(reg.shells_saying(session_id, &flag.what));
                shells
            }
        };
        for shell in &shells {
            if let Some(store) = store.as_ref() {
                store.dismiss(session_id, shell)?;
            }
            self.registry().dismiss_shell(session_id, shell);
        }
        if flag.source == FlagSource::Shell {
            self.bump();
            return Ok(());
        }
        self.update_flag_locked(store.as_ref(), session_id, |_| None)
    }

    /// The owner was told of the flag `what` of `session_id`: it is not pushed again, also after
    /// a restart.
    pub(super) fn flag_told(&self, session_id: &str, what: &str) -> anyhow::Result<()> {
        let store = self.needs_you();
        let flags = self.registry().untold(session_id, what);
        self.tell(store.as_ref(), session_id, &flags)
    }

    fn tell(
        &self,
        store: Option<&NeedsYouStore>,
        session_id: &str,
        flags: &[String],
    ) -> anyhow::Result<()> {
        self.registry().tell_flags(session_id, flags);
        store.map_or(Ok(()), |s| s.tell(session_id, flags))
    }

    /// `session_id` was removed: its flag goes, and what the owner dismissed of it.
    pub(super) fn forget_flag(&self, session_id: &str) -> anyhow::Result<()> {
        let store = self.needs_you();
        self.registry().forget_needs_you(session_id);
        self.bump();
        store.as_ref().map_or(Ok(()), |s| s.forget(session_id))
    }

    /// The store of flags. Its lock is held over every change of one.
    pub(super) fn needs_you(&self) -> MutexGuard<'_, Option<NeedsYouStore>> {
        self.needs_you.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Change the flag `session_id`'s agent raised to what `f` makes of it.
    fn update_flag(
        &self,
        session_id: &str,
        f: impl FnOnce(Option<NeedsYou>) -> Option<NeedsYou>,
    ) -> anyhow::Result<()> {
        self.update_flag_locked(self.needs_you().as_ref(), session_id, f)
    }

    fn update_flag_locked(
        &self,
        store: Option<&NeedsYouStore>,
        session_id: &str,
        f: impl FnOnce(Option<NeedsYou>) -> Option<NeedsYou>,
    ) -> anyhow::Result<()> {
        let old = self.registry().needs_you(session_id).cloned();
        let new = f(old.clone());
        if new == old {
            return Ok(());
        }
        let goes_on = |o: &NeedsYou| {
            let same = |n: &NeedsYou| (&n.what, n.since) == (&o.what, o.since);
            new.as_ref().is_some_and(same)
        };
        if let Some(old) = old.as_ref().filter(|o| !goes_on(o)) {
            // In the same words it is the same wait: told of with this one, or else still to be.
            let same = self.registry().shells_saying(session_id, &old.what);
            if self.registry().told_of(session_id, AGENTS) {
                self.tell(store, session_id, &same)?;
            }
            // A shell's flag behind it often says the same in other words, but may be of another
            // wait: it is told of unless its shell ends soon too. One that has just ended may be
            // started again by the very turn that settles this flag.
            let mut behind = self.registry().waiting_shells(session_id, false);
            behind.retain(|s| !same.contains(s));
            let until = std::time::Instant::now() + DELAY;
            self.registry().delay_shells(session_id, &behind, until);
            if let Some(store) = store {
                store.untell(session_id)?;
            }
            self.registry().untell_agents(session_id);
        }
        if let Some(store) = store {
            match &new {
                Some(f) => store.put(session_id, f)?,
                None => store.delete(session_id)?,
            }
        }
        self.registry().set_needs_you(session_id, new);
        self.write_news(store);
        self.bump();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    use super::*;
    use crate::fleet::proto::{MachineReport, SessionInfo, ShellWait};
    use crate::fleet::server::auth::{CodeTrust, FleetAuth, JoinCode, Role};
    use crate::fleet::server::Settings;

    fn open(dir: &Path) -> Arc<FleetState> {
        let db = dir.join("fleet.db");
        let state = FleetState::new(
            FleetAuth::open(&db).unwrap(),
            Settings {
                fleet_db: Some(db),
                stale_after: Duration::from_secs(3600),
                ..Settings::default()
            },
        );
        report(&state, &[]);
        state
    }

    /// `m1` reports `s1` (also known as `s1-now`) with `shells` waiting.
    fn report(state: &FleetState, shells: &[&str]) {
        report_ended(state, shells, &[]);
    }

    /// [`report`], those of `ended` having ended.
    fn report_ended(state: &FleetState, shells: &[&str], ended: &[&str]) {
        let r = MachineReport {
            sessions: vec![SessionInfo {
                session_id: "s1".into(),
                other_ids: vec!["s1-now".into()],
                shell_waits: shells
                    .iter()
                    .enumerate()
                    .map(|(i, id)| ShellWait {
                        shell_id: (*id).into(),
                        what: format!("Look at {id}"),
                        since: 100 + i as u64,
                        ended: ended.contains(id),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            }],
            capabilities: vec!["remove".into()],
            ..Default::default()
        };
        state.registry().report("m1", r, Instant::now());
    }

    fn listed(state: &FleetState) -> Option<NeedsYou> {
        state.snapshot().sessions[0].info.needs_you.clone()
    }

    fn what(state: &FleetState) -> Option<String> {
        listed(state).map(|f| f.what)
    }

    /// Give `s1`'s flag another start, so that a kept one shows.
    fn raised_at(state: &FleetState, since: u64) {
        let flag = NeedsYou {
            since,
            ..listed(state).unwrap()
        };
        state.registry().set_needs_you("s1", Some(flag));
    }

    #[test]
    fn an_agents_flag_is_listed_until_settled() {
        let d = tempfile::tempdir().unwrap();
        let st = open(d.path());
        assert_eq!(listed(&st), None);
        let before = crate::util::now_ms();
        let seen = *st.changed.borrow();
        st.raise_flag("s1", "Plug in your iPhone", true).unwrap();
        let flag = listed(&st).unwrap();
        assert_eq!(flag.what, "Plug in your iPhone");
        assert!(flag.blocked && flag.since >= before);
        assert_eq!((flag.source, flag.shell_id), (FlagSource::Agent, None));
        assert_eq!(*st.changed.borrow(), seen + 1, "views hear of it");
        st.settle_flag("s1").unwrap();
        assert_eq!(listed(&st), None);
        assert_eq!(*st.changed.borrow(), seen + 2);
    }

    #[test]
    fn a_newer_flag_replaces_the_older_and_the_same_one_keeps_its_since() {
        let d = tempfile::tempdir().unwrap();
        let st = open(d.path());
        st.raise_flag("s1", "Plug in your iPhone", false).unwrap();
        raised_at(&st, 5);
        let seen = *st.changed.borrow();
        st.raise_flag("s1", " Plug in  your iPhone", false).unwrap();
        assert_eq!(listed(&st).unwrap().since, 5);
        assert_eq!(*st.changed.borrow(), seen, "nothing changed");
        st.raise_flag("s1", "Plug in your iPhone", true).unwrap();
        let flag = listed(&st).unwrap();
        assert_eq!((flag.since, flag.blocked), (5, true));
        st.raise_flag("s1", "Add the key", false).unwrap();
        let flag = listed(&st).unwrap();
        assert_eq!((flag.what.as_str(), flag.blocked), ("Add the key", false));
        assert!(flag.since > 5);
    }

    #[test]
    fn settling_without_a_flag_is_fine() {
        let d = tempfile::tempdir().unwrap();
        let st = open(d.path());
        let seen = *st.changed.borrow();
        st.settle_flag("s1").unwrap();
        st.dismiss_flag("s1", None).unwrap();
        st.dismiss_flag("gone", None).unwrap();
        assert_eq!(*st.changed.borrow(), seen);
        // Settling is the agent's word on its own flag, not on a shell's.
        report(&st, &["b1"]);
        st.settle_flag("s1").unwrap();
        assert_eq!(what(&st).as_deref(), Some("Look at b1"));
    }

    #[test]
    fn a_dismissed_shell_stays_away_and_a_new_shell_flags_again() {
        let d = tempfile::tempdir().unwrap();
        let st = open(d.path());
        report(&st, &["b1"]);
        let seen = *st.changed.borrow();
        st.dismiss_flag("s1", None).unwrap();
        assert_eq!(listed(&st), None);
        assert_eq!(*st.changed.borrow(), seen + 1);
        report(&st, &["b1"]);
        assert_eq!(listed(&st), None);
        report(&st, &["b1", "b2"]);
        assert_eq!(what(&st).as_deref(), Some("Look at b2"));
    }

    #[test]
    fn dismissing_acts_on_the_flag_that_shows_and_what_ended_behind_it() {
        let d = tempfile::tempdir().unwrap();
        let st = open(d.path());
        report_ended(&st, &["b1", "b2"], &["b1"]);
        st.raise_flag("s1", "Add the key", false).unwrap();
        st.dismiss_flag("s1", None).unwrap();
        assert_eq!(what(&st).as_deref(), Some("Look at b2"), "it still runs");
        report(&st, &["b1", "b2"]);
        assert_eq!(what(&st).as_deref(), Some("Look at b2"), "b1 is dismissed");
        st.dismiss_flag("s1", None).unwrap();
        assert_eq!(listed(&st), None);
        // The agent's is deleted, not dismissed for good: it may ask again.
        st.raise_flag("s1", "Add the key", false).unwrap();
        assert_eq!(what(&st).as_deref(), Some("Add the key"));
    }

    #[test]
    fn flags_outlast_a_restart() {
        let d = tempfile::tempdir().unwrap();
        let st = open(d.path());
        st.raise_flag("s1", "Add the key", true).unwrap();
        let flag = listed(&st);
        drop(st);
        let st = open(d.path());
        assert_eq!(listed(&st), flag);
        st.settle_flag("s1").unwrap();
        report(&st, &["b1"]);
        st.dismiss_flag("s1", None).unwrap();
        drop(st);
        let st = open(d.path());
        report(&st, &["b1"]);
        assert_eq!(
            listed(&st),
            None,
            "settled, and the shell's stays dismissed"
        );
    }

    #[test]
    fn what_the_owner_was_told_of_outlasts_a_restart() {
        let d = tempfile::tempdir().unwrap();
        let told = |st: &FleetState| listed(st).unwrap().told;
        let st = open(d.path());
        report(&st, &["b1"]);
        assert!(!told(&st));
        st.flag_told("s1", "Look at something else").unwrap();
        assert!(!told(&st));
        st.flag_told("s1", "Look at b1").unwrap();
        assert!(told(&st));
        st.raise_flag("s1", "Add the key", false).unwrap();
        assert!(!told(&st));
        st.flag_told("s1", "Add the key").unwrap();
        drop(st);
        let st = open(d.path());
        assert!(told(&st));
        // The same one still, then another.
        st.raise_flag("s1", "Add the key", true).unwrap();
        assert!(told(&st));
        st.raise_flag("s1", "Plug in your iPhone", false).unwrap();
        assert!(!told(&st));
        st.settle_flag("s1").unwrap();
        report(&st, &["b1"]);
        assert!(told(&st), "the shell's");
        st.raise_flag("s1", "Plug in your iPhone", false).unwrap();
        assert!(!told(&st), "raised afresh");
    }

    #[test]
    fn what_runs_on_behind_a_flag_that_goes_is_told_of_later() {
        let d = tempfile::tempdir().unwrap();
        for way in ["settle", "dismiss", "replace"] {
            for ended in [false, true] {
                let st = open(d.path());
                st.raise_flag("s1", "Plug in your iPhone", false).unwrap();
                st.flag_told("s1", "Plug in your iPhone").unwrap();
                report_ended(&st, &["b1"], if ended { &["b1"] } else { &[] });
                let before = Instant::now();
                match way {
                    "settle" => st.settle_flag("s1").unwrap(),
                    "dismiss" => st.dismiss_flag("s1", None).unwrap(),
                    _ => {
                        st.raise_flag("s1", "Add the key", false).unwrap();
                        st.registry().set_needs_you("s1", None);
                    }
                }
                let now = listed(&st);
                assert_eq!(now.is_some(), !ended, "{way}: at once if it runs");
                report(&st, &["b1"]);
                // Started again, an ended one is still the wait the owner dismissed; else it may
                // be another than the one that went.
                let gone = ended && way == "dismiss";
                let f = listed(&st);
                assert_eq!(f.is_none(), gone, "{way} {ended}");
                if let Some(f) = f {
                    let at = f.not_before.unwrap();
                    assert!(!f.told && at >= before + DELAY, "{way} {ended}");
                    assert!(at <= Instant::now() + DELAY);
                }
                drop(st);
                // After a restart it is not lost.
                let st = open(d.path());
                report(&st, &["b1"]);
                st.registry().set_needs_you("s1", None);
                let f = listed(&st);
                assert_eq!(f.is_some_and(|f| !f.told), !gone, "{way} {ended}");
                st.forget_flag("s1").unwrap();
            }
        }
        // Told of itself before, it stays told.
        let st = open(d.path());
        report(&st, &["b1"]);
        st.flag_told("s1", "Look at b1").unwrap();
        st.raise_flag("s1", "Add the key", false).unwrap();
        st.settle_flag("s1").unwrap();
        assert!(listed(&st).unwrap().told);
    }

    #[test]
    fn a_shells_flag_in_the_same_words_is_the_same_wait() {
        let d = tempfile::tempdir().unwrap();
        for tell in [true, false] {
            let st = open(d.path());
            st.raise_flag("s1", "Look at b1", false).unwrap();
            if tell {
                st.flag_told("s1", "Look at b1").unwrap();
            }
            report(&st, &["b1"]);
            st.settle_flag("s1").unwrap();
            let f = listed(&st).unwrap();
            assert_eq!((f.told, f.not_before), (tell, None));
            drop(st);
            let st = open(d.path());
            report(&st, &["b1"]);
            assert_eq!(listed(&st).unwrap().told, tell, "after a restart");
            st.forget_flag("s1").unwrap();
        }
    }

    #[test]
    fn dismissing_a_flag_takes_only_the_shells_in_the_same_words() {
        let d = tempfile::tempdir().unwrap();
        for tell in [true, false] {
            let st = open(d.path());
            report(&st, &["b1", "b2"]);
            st.raise_flag("s1", "Look at b1", false).unwrap();
            if tell {
                st.flag_told("s1", "Look at b1").unwrap();
            }
            st.dismiss_flag("s1", None).unwrap();
            assert_eq!(what(&st).as_deref(), Some("Look at b2"), "{tell}");
            st.forget_flag("s1").unwrap();
        }
    }

    #[test]
    fn needs_you_of_a_session_not_seen_for_90_days_is_forgotten() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("fleet.db");
        let store = NeedsYouStore::open(&db).unwrap();
        for id in ["old", "seen"] {
            store.put(id, &NeedsYou::default()).unwrap();
            store.dismiss(id, "b1").unwrap();
            store.tell(id, &["b2".into()]).unwrap();
        }
        let long_ago = crate::util::now_ms() - KEEP.as_millis() as u64 - 1;
        store.set_seen(&["old", "seen"], long_ago).unwrap();
        store.set_seen(&["seen"], crate::util::now_ms()).unwrap();
        drop(store);
        let store = NeedsYouStore::open(&db).unwrap();
        assert_eq!(store.all().unwrap().keys().collect::<Vec<_>>(), ["seen"]);
        assert_eq!(
            store.dismissed().unwrap(),
            [("seen".to_owned(), "b1".to_owned())]
        );
        assert_eq!(
            store.told().unwrap(),
            [("seen".to_owned(), "b2".to_owned())]
        );
    }

    #[test]
    fn what_is_one_line_of_at_most_120_characters() {
        let d = tempfile::tempdir().unwrap();
        let st = open(d.path());
        st.raise_flag("s1", "  Plug in\n\tyour   iPhone\u{7} \n", false)
            .unwrap();
        assert_eq!(what(&st).as_deref(), Some("Plug in your iPhone"));
        for empty in ["", " \n\t"] {
            assert!(st.raise_flag("s1", empty, false).is_err());
        }
        assert_eq!(what(&st).as_deref(), Some("Plug in your iPhone"));
        let fits = "é".repeat(120);
        st.raise_flag("s1", &fits, false).unwrap();
        assert_eq!(what(&st), Some(fits));
        st.raise_flag("s1", &"é".repeat(121), false).unwrap();
        let cut = what(&st).unwrap();
        assert_eq!(cut.chars().count(), 120);
        assert!(cut.ends_with('…'));
    }

    fn token(st: &FleetState, role: Role, name: &str) -> String {
        let ttl = Duration::from_secs(60);
        let url = "https://fleet.example";
        let code = st
            .auth
            .create_join_code(role, name, ttl, url, CodeTrust::System)
            .unwrap();
        let code = JoinCode::decode(&code).unwrap().code;
        st.auth.redeem(&code).unwrap().0
    }

    async fn post(st: &Arc<FleetState>, token: &str, path: &str, body: &str) -> StatusCode {
        let req = Request::builder()
            .method("POST")
            .uri(format!("/fleet/v1/{path}"))
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .header(
                crate::fleet::proto::VERSION_HEADER,
                crate::fleet::proto::PROTOCOL_VERSION,
            )
            .body(Body::from(body.to_owned()))
            .unwrap();
        crate::fleet::server::router(st.clone())
            .oneshot(req)
            .await
            .unwrap()
            .status()
    }

    /// `m1` goes offline.
    fn offline(st: &FleetState) {
        let known = st.registry().known(Instant::now());
        st.registry().retain_machines(|_| false);
        st.registry().restore(known, Instant::now());
        assert!(st.snapshot().sessions.is_empty());
    }

    fn listed_offline(st: &FleetState) -> Option<NeedsYou> {
        st.snapshot().offline_sessions[0].info.needs_you.clone()
    }

    #[tokio::test]
    async fn an_offline_sessions_flags_are_dismissed_too() {
        let d = tempfile::tempdir().unwrap();
        let st = open(d.path());
        report(&st, &["b1"]);
        st.raise_flag("s1", "Add the key", false).unwrap();
        offline(&st);
        let view = token(&st, Role::View, "phone");
        let yes = r#"{"dismiss": true}"#;
        assert_eq!(
            listed_offline(&st).map(|f| f.source),
            Some(FlagSource::Agent)
        );
        let status = post(&st, &view, "sessions/s1/needs-you", yes).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            listed_offline(&st).map(|f| f.source),
            Some(FlagSource::Shell)
        );
        // By another of its ids.
        let status = post(&st, &view, "sessions/s1-now/needs-you", yes).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(listed_offline(&st), None);
        let status = post(&st, &view, "sessions/gone/needs-you", yes).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // The machine is back, the shell still waiting: it stays dismissed.
        report(&st, &["b1"]);
        assert_eq!(listed(&st), None);
    }

    #[tokio::test]
    async fn a_dismissal_that_names_its_flag_leaves_another() {
        let d = tempfile::tempdir().unwrap();
        let st = open(d.path());
        let view = token(&st, Role::View, "phone");
        let dismiss = async |since: u64| {
            let body = format!(r#"{{"dismiss": true, "since": {since}}}"#);
            post(&st, &view, "sessions/s1/needs-you", &body).await
        };
        report(&st, &["b1"]);
        st.raise_flag("s1", "Add the key", false).unwrap();
        let agents = listed(&st).unwrap().since;
        let seen = *st.changed.borrow();
        assert_eq!(dismiss(agents - 1).await, StatusCode::OK);
        assert_eq!(what(&st).as_deref(), Some("Add the key"));
        assert_eq!(*st.changed.borrow(), seen, "nothing changed");
        // Two views at once: the second doesn't take the script's behind it.
        for _ in 0..2 {
            assert_eq!(dismiss(agents).await, StatusCode::OK);
            assert_eq!(what(&st).as_deref(), Some("Look at b1"));
        }
        assert_eq!(dismiss(100).await, StatusCode::OK);
        assert_eq!(listed(&st), None);
        assert_eq!(dismiss(100).await, StatusCode::OK, "none shows");
    }

    /// Remove `s1` as a view does, `m1` answering `ok` or not.
    async fn removed(st: &Arc<FleetState>, ok: bool) {
        let (machine, view) = (
            token(st, Role::Machine, "m1"),
            token(st, Role::View, "phone"),
        );
        let answer = async {
            let id = loop {
                let next = st.registry().take_commands("m1").pop();
                match next {
                    Some(q) => break q.id,
                    None => tokio::task::yield_now().await,
                }
            };
            let body = format!(r#"{{"ok": {ok}}}"#);
            post(st, &machine, &format!("commands/{id}/result"), &body).await
        };
        let (asked, answered) = tokio::join!(post(st, &view, "sessions/s1/remove", ""), answer);
        assert_eq!((asked, answered), (StatusCode::OK, StatusCode::NO_CONTENT));
    }

    #[tokio::test]
    async fn a_removed_session_loses_its_flag_and_its_dismissed_shells() {
        let d = tempfile::tempdir().unwrap();
        let st = open(d.path());
        report(&st, &["b1"]);
        st.dismiss_flag("s1", None).unwrap();
        st.raise_flag("s1", "Add the key", false).unwrap();
        removed(&st, false).await;
        assert_eq!(what(&st).as_deref(), Some("Add the key"), "not removed");
        st.raise_flag("s2", "Look at the mock", false).unwrap();
        st.registry().dismiss_shell("s2", "b1");
        removed(&st, true).await;
        // Its last report still lists it: the shell dismissed before doesn't show again.
        assert_eq!(listed(&st), None);
        assert!(st.registry().needs_you("s2").is_some(), "another's stays");
        // Should the id come back, it starts afresh.
        report(&st, &["b1"]);
        assert_eq!(what(&st).as_deref(), Some("Look at b1"));
        drop(st);
        let st = open(d.path());
        assert_eq!(listed(&st), None);
        report(&st, &["b1"]);
        assert_eq!(what(&st).as_deref(), Some("Look at b1"));
    }

    #[test]
    fn a_moved_session_keeps_its_flag() {
        use crate::fleet::proto::{Command, CommandResult};
        use crate::fleet::server::registry::MoveOverlay;
        let d = tempfile::tempdir().unwrap();
        let st = open(d.path());
        st.raise_flag("s1", "Add the key", false).unwrap();
        let flag = listed(&st);
        let on = |machine: &str, ids: &[&str]| {
            let r = MachineReport {
                capabilities: vec!["move".into(), "remove".into()],
                sessions: ids
                    .iter()
                    .map(|id| SessionInfo {
                        session_id: (*id).into(),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            };
            st.registry().report(machine, r, Instant::now());
        };
        on("m1", &["s1"]);
        on("m2", &["s1"]);
        let overlay = MoveOverlay {
            holder: Some("m2".into()),
            ..Default::default()
        };
        st.registry().set_moves([("s1".to_owned(), overlay)].into());
        // The source ends its part and drops its copy, or is told to remove one left there.
        for command in [
            Command::MoveFinish {
                move_id: "1".into(),
            },
            Command::Remove {
                session_id: "s1".into(),
            },
        ] {
            let queued = st.registry().enqueue("m1", command, Instant::now());
            let (id, _rx) = queued.unwrap();
            let ok = CommandResult {
                ok: true,
                ..Default::default()
            };
            assert!(st.complete("m1", &id, ok));
        }
        on("m1", &[]);
        let row = st.snapshot().sessions.remove(0);
        assert_eq!((row.machine.as_str(), row.info.needs_you), ("m2", flag));
        let stored = NeedsYouStore::open(&d.path().join("fleet.db")).unwrap();
        assert!(stored.all().unwrap().contains_key("s1"));
    }

    #[tokio::test]
    async fn views_dismiss_needs_you_and_machines_cant_by_that_route() {
        let d = tempfile::tempdir().unwrap();
        let st = open(d.path());
        let (machine, view) = (
            token(&st, Role::Machine, "m1"),
            token(&st, Role::View, "phone"),
        );
        let post = async |token: &str, id: &str, body: &str| {
            post(&st, token, &format!("sessions/{id}/needs-you"), body).await
        };
        st.raise_flag("s1", "Add the key", false).unwrap();
        let yes = r#"{"dismiss": true}"#;
        assert_eq!(post(&machine, "s1", yes).await, StatusCode::FORBIDDEN);
        for bad in ["{}", r#"{"dismiss": false}"#] {
            assert_eq!(post(&view, "s1", bad).await, StatusCode::BAD_REQUEST);
        }
        assert_eq!(post(&view, "gone", yes).await, StatusCode::NOT_FOUND);
        assert!(listed(&st).is_some());
        // By another of its ids: the flag is kept under the one it is reported by.
        assert_eq!(post(&view, "s1-now", yes).await, StatusCode::OK);
        assert_eq!(listed(&st), None);
        assert!(st.registry().take_commands("m1").is_empty());
    }
}
