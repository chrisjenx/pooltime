//! The news that waits to reach the owner's phone ([`super::gate::Held`]), in `fleet.db`: it
//! outlasts a restart of the server. The messages are never logged.

use std::collections::HashSet;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Context;
use rusqlite::{params, Connection};

use super::gate::News;

/// News older than this at a start is forgotten.
const KEEP: Duration = Duration::from_secs(7 * 24 * 3600);

/// How long what was kept waits after a start: by then the views have said whether the owner is at
/// one ([`super::presence`] forgets them).
const SETTLE: Duration = Duration::from_secs(60);

pub struct NewsStore {
    conn: Connection,
}

impl NewsStore {
    pub fn open(db: &Path) -> anyhow::Result<NewsStore> {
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
            "CREATE TABLE IF NOT EXISTS push_news (
                 session_id TEXT PRIMARY KEY,
                 name TEXT NOT NULL,
                 profile_label TEXT,
                 message TEXT NOT NULL,
                 at INTEGER NOT NULL
             );",
        )?;
        let cutoff = News::now().saturating_sub(KEEP.as_micros() as u64);
        conn.execute("DELETE FROM push_news WHERE at < ?1", [cutoff as i64])?;
        Ok(NewsStore { conn })
    }

    /// What was waiting when the server stopped.
    pub fn load(&self) -> anyhow::Result<Vec<News>> {
        let mut q = self
            .conn
            .prepare("SELECT session_id, name, profile_label, message, at FROM push_news")?;
        let rows = q.query_map([], |r| {
            Ok(News {
                session_id: r.get(0)?,
                name: r.get(1)?,
                profile_label: r.get(2)?,
                message: r.get(3)?,
                at: r.get::<_, i64>(4)? as u64,
                done: HashSet::new(),
                not_before: Some(Instant::now() + SETTLE),
                behind_wait: None,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn put(&self, n: &News) -> anyhow::Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO push_news (session_id, name, profile_label, message, at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                n.session_id,
                n.name,
                n.profile_label,
                n.message,
                n.at as i64
            ],
        )?;
        Ok(())
    }

    pub fn delete(&self, session_id: &str) -> anyhow::Result<()> {
        self.conn
            .execute("DELETE FROM push_news WHERE session_id = ?1", [session_id])?;
        Ok(())
    }
}
