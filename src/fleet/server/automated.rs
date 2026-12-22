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

use crate::fleet::proto::Automated;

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
